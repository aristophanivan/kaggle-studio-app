use crate::config::{AuthKind, EnrichedAccount};
use crate::models::{
    is_standard_accelerator, parse_iso8601, parse_seconds, short_accelerator_label,
    AcceleratorQuota, AccountSnapshot, ActiveKernel, CompetitionAcceleratorInfo,
    KernelSessionStatus, PublicScoredKernel, QuotaSnapshot,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{Duration, Utc};
use futures::future::join_all;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use tokio::sync::Semaphore;

const KERNELS_BASE: &str = "https://api.kaggle.com/v1/kernels.KernelsApiService";
const DATASETS_BASE: &str = "https://api.kaggle.com/v1/datasets.DatasetApiService";
const COMP_BASE: &str = "https://api.kaggle.com/v1/competitions.CompetitionApiService";
const MODELS_BASE: &str = "https://api.kaggle.com/v1/models.ModelApiService";
const GROUPS_BASE: &str = "https://api.kaggle.com/v1/users.GroupApiService";
const SEARCH_BASE: &str = "https://api.kaggle.com/v1/search.SearchApiService";

#[derive(Debug, Clone)]
struct CachedKernelMeta {
    title: String,
    enable_gpu: bool,
    enable_tpu: bool,
    machine_shape: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQuotaResponse {
    quota_refresh_time: Option<String>,
    gpu_quota: Option<RawAccelQuota>,
    tpu_quota: Option<RawAccelQuota>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAccelQuota {
    time_used: Option<String>,
    time_reserved: Option<String>,
    total_time_allowed: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListKernelsResponse {
    kernels: Option<Vec<RawKernelMeta>>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct RawKernelMeta {
    #[serde(rename = "ref")]
    kernel_ref: Option<String>,
    title: Option<String>,
    last_run_time: Option<String>,
    enable_gpu: Option<bool>,
    enable_tpu: Option<bool>,
    machine_shape: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawKernelStatusResponse {
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawGetKernelResponse {
    metadata: Option<RawKernelMeta>,
}

pub struct KaggleApiClient {
    http: Client,
    meta_cache: RwLock<HashMap<(String, String), CachedKernelMeta>>,
    terminal_cache: RwLock<HashSet<(String, String)>>,
}

impl Default for KaggleApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl KaggleApiClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .user_agent("kaggle-api/v1.7.0")
            .http1_only()
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .gzip(true)
            .connect_timeout(std::time::Duration::from_secs(6))
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self {
            http,
            meta_cache: RwLock::new(HashMap::new()),
            terminal_cache: RwLock::new(HashSet::new()),
        }
    }

    fn apply_auth(req: RequestBuilder, auth: &AuthKind) -> RequestBuilder {
        match auth {
            AuthKind::Basic { username, key } => {
                let encoded = B64.encode(format!("{username}:{key}"));
                req.header("Authorization", format!("Basic {encoded}"))
            }
            AuthKind::Bearer { token, .. } => req.header("Authorization", format!("Bearer {token}")),
        }
    }

    async fn send_post_with_retry(
        &self,
        auth: &AuthKind,
        url: &str,
        body: &Value,
    ) -> Result<String, (StatusCode, String)> {
        let mut last_err = String::new();
        for attempt in 0..3u32 {
            let res = Self::apply_auth(self.http.post(url), auth)
                .header("Content-Type", "application/json")
                .json(body)
                .send()
                .await;
            match res {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        return Ok(text);
                    }
                    if status == StatusCode::TOO_MANY_REQUESTS && attempt < 2 {
                        last_err = "HTTP 429: Too many requests".to_string();
                        tokio::time::sleep(std::time::Duration::from_millis(800 * (attempt + 1) as u64)).await;
                        continue;
                    }
                    if matches!(status.as_u16(), 502 | 503 | 504) && attempt < 2 {
                        last_err = format!("HTTP {}", status.as_u16());
                        tokio::time::sleep(std::time::Duration::from_millis(150 * (attempt + 1) as u64)).await;
                        continue;
                    }
                    let msg = serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|v| {
                            v.get("error")
                                .and_then(|e| e.get("message"))
                                .or_else(|| v.get("message"))
                                .and_then(|m| m.as_str())
                                .map(|s| s.to_string())
                        })
                        .unwrap_or_default();
                    let err = if msg.is_empty() {
                        format!("HTTP {}", status.as_u16())
                    } else {
                        format!("HTTP {}: {msg}", status.as_u16())
                    };
                    return Err((status, err));
                }
                Err(e) => {
                    last_err = format!("{e}");
                    if attempt < 2 {
                        tokio::time::sleep(std::time::Duration::from_millis(150 * (attempt + 1) as u64)).await;
                        continue;
                    }
                }
            }
        }
        Err((StatusCode::BAD_GATEWAY, last_err))
    }

    pub async fn post_json(&self, auth: &AuthKind, url: &str, body: Value) -> Result<Value, String> {
        let text = self
            .send_post_with_retry(auth, url, &body)
            .await
            .map_err(|(_, e)| e)?;
        serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
    }

    async fn post_typed<T: for<'de> Deserialize<'de>>(
        &self,
        auth: &AuthKind,
        url: &str,
        body: Value,
    ) -> Result<T, (StatusCode, String)> {
        let text = self.send_post_with_retry(auth, url, &body).await?;
        serde_json::from_str::<T>(&text).map_err(|e| (StatusCode::OK, e.to_string()))
    }

    pub async fn fetch_all_snapshots(&self, accounts: &[EnrichedAccount]) -> Vec<AccountSnapshot> {
        let futs = accounts.iter().map(|acc| self.fetch_snapshot(acc));
        join_all(futs).await
    }

    pub async fn fetch_snapshot(&self, acc: &EnrichedAccount) -> AccountSnapshot {
        let now = Utc::now();
        let auth = match &acc.auth {
            Ok(a) => a,
            Err(err) => {
                return AccountSnapshot {
                    index: acc.index,
                    label: acc.config.label.clone(),
                    path: acc.config.path.clone(),
                    username: acc.username.clone(),
                    quota: None,
                    active_kernels: vec![],
                    error: Some(err.clone()),
                    fetched_at: now,
                };
            }
        };

        let quota_fut = self.fetch_quota(auth);
        let kernels_fut = self.fetch_active_kernels_best(acc, auth);
        let (quota_res, kernels_res) = tokio::join!(quota_fut, kernels_fut);

        let error = match (&quota_res, &kernels_res) {
            (Err(e), _) => Some(e.clone()),
            (_, Err(e)) => Some(e.clone()),
            _ => None,
        };

        AccountSnapshot {
            index: acc.index,
            label: acc.config.label.clone(),
            path: acc.config.path.clone(),
            username: acc.username.clone(),
            quota: quota_res.ok(),
            active_kernels: kernels_res.unwrap_or_default(),
            error,
            fetched_at: now,
        }
    }

    pub async fn fetch_quota(&self, auth: &AuthKind) -> Result<QuotaSnapshot, String> {
        let raw: RawQuotaResponse = self
            .post_typed(auth, &format!("{KERNELS_BASE}/GetAcceleratorQuotaStatistics"), json!({}))
            .await
            .map_err(|(_, e)| e)?;

        let map_q = |q: Option<RawAccelQuota>| {
            q.map(|x| AcceleratorQuota {
                used_seconds: parse_seconds(x.time_used.as_deref()),
                reserved_seconds: parse_seconds(x.time_reserved.as_deref()),
                total_seconds: parse_seconds(x.total_time_allowed.as_deref()),
            })
        };

        Ok(QuotaSnapshot {
            refresh_time: parse_iso8601(raw.quota_refresh_time.as_deref()),
            gpu: map_q(raw.gpu_quota),
            tpu: map_q(raw.tpu_quota),
        })
    }

    async fn fetch_active_kernels_best(
        &self,
        acc: &EnrichedAccount,
        auth: &AuthKind,
    ) -> Result<Vec<ActiveKernel>, String> {
        // Fast, zero-WebKit, zero-429 primary path: 1 single HTTP request using the saved
        // web cookie vault (~/.config/kaggle-bar/cookies/<profile_uuid>.json).
        if let Some(list) = self.fetch_active_kernels_via_cookies(acc, auth).await {
            return Ok(list);
        }
        // Fallback for accounts that haven't signed into web yet
        self.fetch_active_kernels(auth).await
    }

    async fn fetch_active_kernels_via_cookies(
        &self,
        acc: &EnrichedAccount,
        auth: &AuthKind,
    ) -> Option<Vec<ActiveKernel>> {
        #[derive(Deserialize)]
        struct VaultCookie {
            name: String,
            value: String,
            #[serde(default)]
            domain: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WebSessionItem {
            title: Option<String>,
            date_created: Option<String>,
            accelerator: Option<String>,
        }
        #[derive(Deserialize)]
        struct WebSessionsResp {
            sessions: Option<Vec<WebSessionItem>>,
        }

        let uuid = acc.config.profile_uuid();
        let path = crate::config::cookies_dir()
            .join(format!("{}.json", uuid.to_string().to_lowercase()));
        let raw = std::fs::read_to_string(&path).ok()?;
        let cookies: Vec<VaultCookie> = serde_json::from_str(&raw).ok()?;
        let has_auth = cookies.iter().any(|c| c.name == "__Host-KAGGLEID" && !c.value.is_empty());
        if !has_auth {
            return None;
        }
        let mut xsrf = cookies
            .iter()
            .find(|c| c.name == "XSRF-TOKEN" && !c.value.is_empty())
            .map(|c| c.value.clone())
            .unwrap_or_default();
        let mut cookie_pairs: Vec<String> = cookies
            .iter()
            .filter(|c| c.domain.to_lowercase().contains("kaggle.com"))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();

        // If XSRF-TOKEN wasn't persisted yet, fetch it once from www.kaggle.com/code
        if xsrf.is_empty() {
            let init_hdr = cookie_pairs.join("; ");
            if let Ok(r) = self
                .http
                .get("https://www.kaggle.com/code")
                .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
                .header("Cookie", init_hdr)
                .send()
                .await
            {
                for val in r.headers().get_all(reqwest::header::SET_COOKIE) {
                    if let Ok(s) = val.to_str() {
                        if let Some(kv) = s.split(';').next() {
                            if let Some(tok) = kv.trim().strip_prefix("XSRF-TOKEN=") {
                                xsrf = tok.to_string();
                                cookie_pairs.push(kv.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
        if xsrf.is_empty() {
            return None;
        }

        let resp = self
            .http
            .post("https://www.kaggle.com/api/i/kernels.KernelsService/ListKernelSessions")
            .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
            .header("Content-Type", "application/json")
            .header("Cookie", cookie_pairs.join("; "))
            .header("x-xsrf-token", xsrf)
            .body("{}")
            .send()
            .await
            .ok()?;

        if !resp.status().is_success() {
            return None;
        }
        let body = resp.text().await.ok()?;
        let parsed: WebSessionsResp = serde_json::from_str(&body).ok()?;
        let items = parsed.sessions.unwrap_or_default();
        if items.is_empty() {
            return Some(Vec::new());
        }

        // Map title -> exact kernel_ref via a single ListKernels call (not rate-limited)
        let mut title_to_ref: HashMap<String, String> = HashMap::new();
        if let Ok(raw_list) = self
            .post_typed::<RawListKernelsResponse>(
                auth,
                &format!("{KERNELS_BASE}/ListKernels"),
                json!({
                    "group": "PROFILE",
                    "sortBy": "DATE_RUN",
                    "pageSize": 30
                }),
            )
            .await
        {
            for k in raw_list.kernels.unwrap_or_default() {
                if let (Some(r), Some(t)) = (k.kernel_ref, k.title) {
                    title_to_ref.entry(t.to_lowercase()).or_insert(r);
                }
            }
        }

        let mut active: Vec<ActiveKernel> = items
            .into_iter()
            .map(|s| {
                let title = s.title.unwrap_or_else(|| "Kaggle Notebook".to_string());
                let kernel_ref = title_to_ref
                    .get(&title.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| {
                        let slug: String = title
                            .to_lowercase()
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                            .collect();
                        let slug = slug
                            .split('-')
                            .filter(|p| !p.is_empty())
                            .collect::<Vec<_>>()
                            .join("-");
                        format!("{}/{slug}", acc.username)
                    });
                let accel = s.accelerator.filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("none"));
                let accel_low = accel.as_deref().unwrap_or("").to_lowercase();
                let enable_tpu = accel_low.contains("tpu");
                let enable_gpu = !enable_tpu && accel.is_some();
                ActiveKernel {
                    kernel_ref,
                    title,
                    status: KernelSessionStatus::Running,
                    started_at: parse_iso8601(s.date_created.as_deref()),
                    enable_gpu,
                    enable_tpu,
                    machine_shape: accel,
                }
            })
            .collect();
        active.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        Some(active)
    }

    async fn fetch_active_kernels(&self, auth: &AuthKind) -> Result<Vec<ActiveKernel>, String> {
        let list_url = format!("{KERNELS_BASE}/ListKernels");
        let (by_run_res, by_created_res) = tokio::join!(
            self.post_typed::<RawListKernelsResponse>(
                auth,
                &list_url,
                json!({
                    "group": "PROFILE",
                    "sortBy": "DATE_RUN",
                    "pageSize": 20
                }),
            ),
            self.post_typed::<RawListKernelsResponse>(
                auth,
                &list_url,
                json!({
                    "group": "PROFILE",
                    "sortBy": "DATE_CREATED",
                    "pageSize": 8
                }),
            )
        );
        let raw_list = by_run_res.map_err(|(_, e)| e)?;

        let cutoff = Utc::now() - Duration::hours(14);
        let mut seen = HashSet::new();
        let mut candidates: Vec<RawKernelMeta> = Vec::new();

        for (idx, item) in raw_list.kernels.unwrap_or_default().into_iter().enumerate() {
            let Some(ref_str) = item.kernel_ref.as_deref() else {
                continue;
            };
            if !ref_str.contains('/') {
                continue;
            }
            let recent = idx < 5
                || parse_iso8601(item.last_run_time.as_deref())
                    .map(|dt| dt >= cutoff)
                    .unwrap_or(false);
            if recent && seen.insert(ref_str.to_string()) {
                candidates.push(item);
            }
        }
        if let Ok(created_list) = by_created_res {
            for item in created_list.kernels.unwrap_or_default() {
                let Some(ref_str) = item.kernel_ref.as_deref() else {
                    continue;
                };
                if ref_str.contains('/') && seen.insert(ref_str.to_string()) {
                    candidates.push(item);
                }
            }
        }

        // Skip runs already known to be in an immutable terminal state for this (ref, lastRunTime)
        candidates.retain(|item| {
            let Some(ref_str) = item.kernel_ref.as_deref() else {
                return false;
            };
            let last_run = item.last_run_time.as_deref().unwrap_or("");
            if last_run.is_empty() {
                return true;
            }
            !self
                .terminal_cache
                .read()
                .map(|c| c.contains(&(ref_str.to_string(), last_run.to_string())))
                .unwrap_or(false)
        });
        candidates.truncate(14);

        let sem = Arc::new(Semaphore::new(3));
        let futs = candidates.into_iter().map(|item| {
            let sem_c = sem.clone();
            async move {
                let _permit = sem_c.acquire().await.ok()?;
                Some(self.inspect_kernel_if_active(auth, item).await)
            }
        });
        let results = join_all(futs).await;
        let mut active: Vec<ActiveKernel> = Vec::new();
        let mut rate_limited = false;
        for res in results.into_iter().flatten() {
            match res {
                Ok(Some(k)) => active.push(k),
                Ok(None) => {}
                Err(StatusCode::TOO_MANY_REQUESTS) => rate_limited = true,
                Err(_) => {}
            }
        }
        if active.is_empty() && rate_limited {
            return Err("Rate limited by Kaggle API (HTTP 429)".to_string());
        }
        active.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        Ok(active)
    }

    async fn inspect_kernel_if_active(
        &self,
        auth: &AuthKind,
        item: RawKernelMeta,
    ) -> Result<Option<ActiveKernel>, StatusCode> {
        let Some(ref_str) = item.kernel_ref else {
            return Ok(None);
        };
        let Some((owner, slug)) = ref_str.split_once('/') else {
            return Ok(None);
        };

        let status_resp: RawKernelStatusResponse = self
            .post_typed(
                auth,
                &format!("{KERNELS_BASE}/GetKernelSessionStatus"),
                json!({ "userName": owner, "kernelSlug": slug }),
            )
            .await
            .map_err(|(code, _)| code)?;

        let raw_st = status_resp.status.as_deref().unwrap_or("");
        let status = match raw_st {
            "RUNNING" => KernelSessionStatus::Running,
            "QUEUED" => KernelSessionStatus::Queued,
            "CANCEL_REQUESTED" => KernelSessionStatus::CancelRequested,
            "COMPLETE" | "ERROR" | "CANCELLED" | "CANCEL_ACKNOWLEDGED" => {
                if let Some(lr) = item.last_run_time.as_deref().filter(|s| !s.is_empty()) {
                    if let Ok(mut tc) = self.terminal_cache.write() {
                        if tc.len() > 500 {
                            tc.clear();
                        }
                        tc.insert((ref_str.clone(), lr.to_string()));
                    }
                }
                return Ok(None);
            }
            _ => return Ok(None),
        };

        let last_run_key = item.last_run_time.clone().unwrap_or_default();
        let cache_key = (ref_str.clone(), last_run_key);

        let cached = self
            .meta_cache
            .read()
            .ok()
            .and_then(|map| map.get(&cache_key).cloned());

        let meta = if let Some(c) = cached {
            c
        } else {
            let fetched: Option<RawGetKernelResponse> = self
                .post_typed(
                    auth,
                    &format!("{KERNELS_BASE}/GetKernel"),
                    json!({ "userName": owner, "kernelSlug": slug }),
                )
                .await
                .ok();

            let m = fetched.and_then(|r| r.metadata);
            let title = m
                .as_ref()
                .and_then(|x| x.title.clone())
                .filter(|s| !s.is_empty())
                .or(item.title.clone())
                .unwrap_or_else(|| slug.to_string());
            let enable_gpu = m.as_ref().and_then(|x| x.enable_gpu).or(item.enable_gpu).unwrap_or(false);
            let enable_tpu = m.as_ref().and_then(|x| x.enable_tpu).or(item.enable_tpu).unwrap_or(false);
            let machine_shape = m
                .as_ref()
                .and_then(|x| x.machine_shape.clone())
                .or(item.machine_shape.clone());

            let fetched_ok = m.is_some();
            let built = CachedKernelMeta {
                title,
                enable_gpu,
                enable_tpu,
                machine_shape,
            };
            if fetched_ok {
                if let Ok(mut map) = self.meta_cache.write() {
                    map.insert(cache_key, built.clone());
                }
            }
            built
        };

        Ok(Some(ActiveKernel {
            kernel_ref: ref_str,
            title: meta.title,
            status,
            started_at: parse_iso8601(item.last_run_time.as_deref()),
            enable_gpu: meta.enable_gpu,
            enable_tpu: meta.enable_tpu,
            machine_shape: meta.machine_shape,
        }))
    }

    // --- CLI High-Speed Native Operations ---

    pub async fn list_kernels(
        &self,
        auth: &AuthKind,
        group: &str,
        sort_by: &str,
        page_size: u32,
        search: Option<&str>,
        user: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({
            "group": group,
            "sortBy": sort_by,
            "pageSize": page_size,
        });
        if let Some(s) = search {
            body["search"] = json!(s);
        }
        if let Some(u) = user {
            body["user"] = json!(u);
        }
        self.post_json(auth, &format!("{KERNELS_BASE}/ListKernels"), body)
            .await
    }

    pub async fn get_kernel_status(&self, auth: &AuthKind, owner: &str, slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{KERNELS_BASE}/GetKernelSessionStatus"),
            json!({ "userName": owner, "kernelSlug": slug }),
        )
        .await
    }

    pub async fn get_kernel(&self, auth: &AuthKind, owner: &str, slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{KERNELS_BASE}/GetKernel"),
            json!({ "userName": owner, "kernelSlug": slug }),
        )
        .await
    }

    pub async fn list_kernel_output(&self, auth: &AuthKind, owner: &str, slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{KERNELS_BASE}/ListKernelSessionOutput"),
            json!({ "userName": owner, "kernelSlug": slug }),
        )
        .await
    }

    pub async fn save_kernel(&self, auth: &AuthKind, payload: Value) -> Result<Value, String> {
        self.post_json(auth, &format!("{KERNELS_BASE}/SaveKernel"), payload)
            .await
    }

    pub async fn delete_kernel(&self, auth: &AuthKind, owner: &str, slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{KERNELS_BASE}/DeleteKernel"),
            json!({ "userName": owner, "kernelSlug": slug }),
        )
        .await
    }

    /// Inspect recent public/accessible kernels in a competition to discover
    /// available accelerators (especially competition-exclusive ones like NvidiaRtxPro6000 / NvidiaH100 / NvidiaL4x4).
    pub async fn detect_competition_accelerators(
        &self,
        auth: &AuthKind,
        competition: &str,
        sample_limit: usize,
    ) -> Result<Vec<CompetitionAcceleratorInfo>, String> {
        let comp_slug = competition
            .trim()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(competition)
            .to_string();

        let list_url = format!("{KERNELS_BASE}/ListKernels");
        let (by_run, by_votes) = tokio::join!(
            self.post_json(
                auth,
                &list_url,
                json!({
                    "competition": comp_slug,
                    "sortBy": "DATE_RUN",
                    "pageSize": sample_limit.clamp(10, 40)
                }),
            ),
            self.post_json(
                auth,
                &list_url,
                json!({
                    "competition": comp_slug,
                    "sortBy": "VOTE_COUNT",
                    "pageSize": 10
                }),
            )
        );

        let mut refs: Vec<String> = Vec::new();
        for res in [by_run, by_votes] {
            if let Ok(v) = res {
                if let Some(arr) = v.get("kernels").and_then(|k| k.as_array()) {
                    for item in arr {
                        if let Some(r) = item.get("ref").and_then(|x| x.as_str()) {
                            if r.contains('/') && !refs.iter().any(|e| e == r) {
                                refs.push(r.to_string());
                            }
                        }
                    }
                }
            }
        }
        refs.truncate(sample_limit.clamp(10, 30));

        let futs = refs.into_iter().map(|r| async move {
            let (owner, slug) = r.split_once('/')?;
            let det = self.get_kernel(auth, owner, slug).await.ok()?;
            let meta = det.get("metadata")?;
            let shape = meta
                .get("machineShape")
                .and_then(|s| s.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))?;
            let docker = meta
                .get("dockerImage")
                .and_then(|s| s.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            Some((r, shape, docker))
        });

        let found: Vec<(String, String, Option<String>)> =
            join_all(futs).await.into_iter().flatten().collect();

        let mut grouped: HashMap<String, CompetitionAcceleratorInfo> = HashMap::new();
        for (sample_ref, shape, docker) in found {
            grouped
                .entry(shape.clone())
                .and_modify(|entry| {
                    entry.count += 1;
                    if entry.docker_image.is_none() && docker.is_some() {
                        entry.docker_image = docker.clone();
                    }
                })
                .or_insert_with(|| CompetitionAcceleratorInfo {
                    is_exclusive: !is_standard_accelerator(&shape),
                    label: short_accelerator_label(&shape),
                    machine_shape: shape,
                    count: 1,
                    sample_kernel: sample_ref,
                    docker_image: docker,
                });
        }

        let mut out: Vec<CompetitionAcceleratorInfo> = grouped.into_values().collect();
        out.sort_by(|a, b| {
            b.is_exclusive
                .cmp(&a.is_exclusive)
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a.machine_shape.cmp(&b.machine_shape))
        });
        Ok(out)
    }

    pub async fn cancel_kernel_session(&self, auth: &AuthKind, session_id: i64) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{KERNELS_BASE}/CancelKernelSession"),
            json!({ "kernelSessionId": session_id }),
        )
        .await
    }

    pub async fn search_kernel_session_id(&self, auth: &AuthKind, slug: &str) -> Option<i64> {
        let v = self
            .post_json(
                auth,
                &format!("{SEARCH_BASE}/ListEntities"),
                json!({
                    "filters": {
                        "query": slug,
                        "documentTypes": ["KERNEL"],
                        "ownerType": "OWNER_TYPE_OWNS"
                    },
                    "pageSize": 10
                }),
            )
            .await
            .ok()?;
        let docs = v.get("documents")?.as_array()?;
        for doc in docs {
            if doc.get("slug").and_then(|s| s.as_str()) == Some(slug) {
                if let Some(sid) = doc
                    .get("kernelDocument")
                    .and_then(|k| k.get("sessionId"))
                    .and_then(|id| id.as_i64())
                {
                    return Some(sid);
                }
            }
        }
        None
    }

    pub async fn list_group_memberships(&self, auth: &AuthKind, group_slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{GROUPS_BASE}/ListUserManagedGroupMemberships"),
            json!({ "groupSlug": group_slug, "pageSize": 50 }),
        )
        .await
    }

    pub async fn get_dataset_metadata(&self, auth: &AuthKind, owner: &str, slug: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{DATASETS_BASE}/GetDatasetMetadata"),
            json!({ "ownerSlug": owner, "datasetSlug": slug }),
        )
        .await
    }

    pub async fn update_dataset_metadata(
        &self,
        auth: &AuthKind,
        owner: &str,
        slug: &str,
        settings: Value,
    ) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{DATASETS_BASE}/UpdateDatasetMetadata"),
            json!({ "ownerSlug": owner, "datasetSlug": slug, "settings": settings }),
        )
        .await
    }

    pub async fn list_datasets(&self, auth: &AuthKind, mine: bool, search: Option<&str>, page_size: u32) -> Result<Value, String> {
        let mut body = json!({
            "group": if mine { "DATASET_SELECTION_GROUP_MY" } else { "DATASET_SELECTION_GROUP_PUBLIC" },
            "pageSize": page_size,
        });
        if let Some(s) = search {
            body["search"] = json!(s);
        }
        self.post_json(auth, &format!("{DATASETS_BASE}/ListDatasets"), body)
            .await
    }

    pub async fn list_competitions(&self, auth: &AuthKind, search: Option<&str>, page_size: u32) -> Result<Value, String> {
        let mut body = json!({ "pageSize": page_size });
        if let Some(s) = search {
            body["search"] = json!(s);
        }
        self.post_json(auth, &format!("{COMP_BASE}/ListCompetitions"), body)
            .await
    }

    pub async fn list_entered_competitions(&self, auth: &AuthKind, page_size: u32) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{COMP_BASE}/ListCompetitions"),
            json!({
                "group": "COMPETITION_LIST_TAB_ENTERED",
                "pageSize": page_size,
            }),
        )
        .await
    }

    pub async fn get_submission_limits(&self, auth: &AuthKind, competition: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{COMP_BASE}/GetSubmissionLimits"),
            json!({ "competitionName": competition }),
        )
        .await
    }

    pub async fn create_code_submission(
        &self,
        auth: &AuthKind,
        competition: &str,
        kernel_owner: &str,
        kernel_slug: &str,
        kernel_version: i64,
        file_name: &str,
        description: &str,
    ) -> Result<Value, String> {
        let url = format!(
            "https://www.kaggle.com/api/v1/competitions/submissions/submit-notebook/{competition}"
        );
        self.post_json(
            auth,
            &url,
            json!({
                "competitionName": competition,
                "kernelOwner": kernel_owner,
                "kernelSlug": kernel_slug,
                "kernelVersion": kernel_version,
                "fileName": file_name,
                "submissionDescription": description,
            }),
        )
        .await
    }

    /// Fetch public kernels for a competition with their exact `bestPublicScore` via
    /// Kaggle's public web `ListKernels` RPC (no browser or login required).
    pub async fn list_public_scored_kernels(
        &self,
        competition_slug: &str,
        competition_id_hint: Option<i64>,
        higher_is_better: bool,
        page_size: u32,
    ) -> Result<Vec<PublicScoredKernel>, String> {
        let page_url = format!("https://www.kaggle.com/competitions/{competition_slug}/code");
        let init_resp = self
            .http
            .get(&page_url)
            .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
            .send()
            .await
            .map_err(|e| format!("Failed to reach Kaggle competition page: {e}"))?;

        let mut cookies: Vec<String> = Vec::new();
        let mut xsrf = String::new();
        for val in init_resp.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Ok(s) = val.to_str() {
                if let Some(kv) = s.split(';').next() {
                    let kv = kv.trim();
                    if !kv.is_empty() {
                        cookies.push(kv.to_string());
                        if let Some(tok) = kv.strip_prefix("XSRF-TOKEN=") {
                            xsrf = tok.to_string();
                        }
                    }
                }
            }
        }
        let html = init_resp.text().await.unwrap_or_default();
        if xsrf.is_empty() {
            return Err("Could not obtain XSRF-TOKEN from Kaggle web page.".to_string());
        }

        let comp_id = competition_id_hint.or_else(|| {
            let needle = "\"competitionId\":";
            let pos = html.find(needle)?;
            let rest = &html[pos + needle.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<i64>().ok()
        });
        let Some(cid) = comp_id else {
            return Err(format!(
                "Could not determine numeric competitionId for '{competition_slug}'."
            ));
        };

        let sort_by = if higher_is_better {
            "SCORE_DESCENDING"
        } else {
            "SCORE_ASCENDING"
        };
        let body = json!({
            "kernelFilterCriteria": {
                "listRequest": {
                    "competitionId": cid,
                    "sortBy": sort_by,
                    "pageSize": page_size,
                }
            }
        });

        let cookie_header = cookies.join("; ");
        let resp = self
            .http
            .post("https://www.kaggle.com/api/i/kernels.KernelsService/ListKernels")
            .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
            .header("Content-Type", "application/json")
            .header("Cookie", cookie_header)
            .header("x-xsrf-token", xsrf)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("ListKernels web RPC failed: {e}"))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "ListKernels web RPC HTTP {}: {}",
                status.as_u16(),
                text.chars().take(240).collect::<String>()
            ));
        }
        let val: Value = serde_json::from_str(&text)
            .map_err(|e| format!("Invalid ListKernels JSON: {e}"))?;

        let mut out = Vec::new();
        if let Some(arr) = val.get("kernels").and_then(|x| x.as_array()) {
            for item in arr {
                let score = item
                    .get("bestPublicScore")
                    .and_then(|v| {
                        v.as_f64()
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    });
                let Some(best_public_score) = score else {
                    continue;
                };
                if !best_public_score.is_finite() {
                    continue;
                }
                let raw_url = item
                    .get("scriptUrl")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let kernel_ref = raw_url
                    .trim_start_matches('/')
                    .strip_prefix("code/")
                    .unwrap_or(raw_url.trim_start_matches('/'))
                    .to_string();
                if !kernel_ref.contains('/') {
                    continue;
                }
                let title = item
                    .get("title")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let script_version_id = item.get("scriptVersionId").and_then(|x| x.as_i64());
                let has_linked_submission = item
                    .get("hasLinkedSubmission")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let has_data_output_files = item
                    .get("hasDataOutputFiles")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let is_gpu_enabled = item
                    .get("isGpuEnabled")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let total_votes = item
                    .get("totalVotes")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);

                out.push(PublicScoredKernel {
                    kernel_ref,
                    title,
                    best_public_score,
                    script_version_id,
                    has_linked_submission,
                    has_data_output_files,
                    is_gpu_enabled,
                    total_votes,
                });
            }
        }
        Ok(out)
    }

    pub async fn list_submissions(&self, auth: &AuthKind, competition: &str) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{COMP_BASE}/ListSubmissions"),
            json!({ "competitionName": competition }),
        )
        .await
    }

    pub async fn list_leaderboard(&self, auth: &AuthKind, competition: &str, page_size: u32) -> Result<Value, String> {
        self.post_json(
            auth,
            &format!("{COMP_BASE}/GetLeaderboard"),
            json!({ "competitionName": competition, "pageSize": page_size }),
        )
        .await
    }

    pub async fn list_models(&self, auth: &AuthKind, owner: Option<&str>, search: Option<&str>, page_size: u32) -> Result<Value, String> {
        let mut body = json!({ "pageSize": page_size });
        if let Some(o) = owner {
            body["owner"] = json!(o);
        }
        if let Some(s) = search {
            body["search"] = json!(s);
        }
        self.post_json(auth, &format!("{MODELS_BASE}/ListModels"), body)
            .await
    }

    pub async fn download_url_to_file(&self, auth: &AuthKind, url: &str, dest: &Path) -> Result<u64, String> {
        let resp = Self::apply_auth(self.http.get(url), auth)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("Download HTTP {}", status.as_u16()));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let len = bytes.len() as u64;
        std::fs::write(dest, &bytes).map_err(|e| e.to_string())?;
        Ok(len)
    }
}
