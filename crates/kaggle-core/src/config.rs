use crate::theme::{MonitorTheme, StudioTheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountConfig {
    pub label: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

impl AccountConfig {
    /// Returns the persistent WebKit profile UUID.
    /// Uses `profile_id` when present (preserving existing sessions across credential moves),
    /// otherwise falls back to deterministic `SHA256("kagglebar:" + path)` v4-masked.
    pub fn profile_uuid(&self) -> Uuid {
        if let Some(pid) = self.profile_id.as_deref() {
            if let Ok(u) = Uuid::parse_str(pid) {
                return u;
            }
        }
        let mut hasher = Sha256::new();
        hasher.update(format!("kagglebar:{}", self.path).as_bytes());
        let hash = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash[..16]);
        bytes[6] = (bytes[6] & 0x0F) | 0x40;
        bytes[8] = (bytes[8] & 0x3F) | 0x80;
        Uuid::from_bytes(bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialFile {
    pub username: Option<String>,
    pub key: Option<String>,
    pub token: Option<String>,
}

#[derive(Debug, Clone)]
pub enum AuthKind {
    Basic { username: String, key: String },
    Bearer { token: String, username: Option<String> },
}

#[derive(Debug, Clone)]
pub struct EnrichedAccount {
    pub index: usize,
    pub config: AccountConfig,
    pub username: String,
    pub auth: Result<AuthKind, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppSettings {
    #[serde(default)]
    pub monitor_theme: MonitorTheme,
    #[serde(default)]
    pub studio_theme: StudioTheme,
    #[serde(default)]
    pub default_account: Option<String>,
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_dir() -> PathBuf {
    home_dir().join(".config").join("kaggle-bar")
}

pub fn accounts_file() -> PathBuf {
    config_dir().join("accounts.json")
}

pub fn settings_file() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn legacy_default_account_file() -> PathBuf {
    config_dir().join("default_account")
}

pub fn studio_socket_path() -> PathBuf {
    config_dir().join("studio.sock")
}

pub fn cookies_dir() -> PathBuf {
    config_dir().join("cookies")
}

pub fn credentials_dir() -> PathBuf {
    config_dir().join("credentials")
}

pub fn launch_agent_path() -> PathBuf {
    home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join("com.ivan.kagglebar.plist")
}

fn sanitize_cred_stem(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "kaggle".to_string()
    } else {
        s
    }
}

fn copy_credential_to_vault(src: &Path, preferred_stem: &str) -> Result<PathBuf, String> {
    let dir = credentials_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create credentials dir: {e}"))?;
    #[cfg(unix)]
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

    let base = sanitize_cred_stem(preferred_stem);
    let mut dest = dir.join(format!("{base}.json"));
    let mut n = 2usize;
    while dest.exists() {
        // Avoid colliding with another credential file
        dest = dir.join(format!("{base}-{n}.json"));
        n += 1;
    }

    let raw = fs::read(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
    fs::write(&dest, raw).map_err(|e| format!("Cannot write {}: {e}", dest.display()))?;
    #[cfg(unix)]
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    Ok(dest)
}

fn migrate_external_credentials(accounts: &mut [AccountConfig]) -> bool {
    let vault_dir = credentials_dir();
    let mut changed = false;
    for acc in accounts.iter_mut() {
        let cur = expand_tilde(&acc.path);
        if cur.starts_with(&vault_dir) {
            continue;
        }
        if !cur.exists() {
            continue;
        }
        // Preserve existing profile UUID so WebKit sessions & cookies stay intact
        let old_uuid = acc.profile_uuid();
        let preferred = match read_credential(&cur) {
            Ok(AuthKind::Basic { username, .. }) => username,
            Ok(AuthKind::Bearer { username: Some(u), .. }) => u,
            _ => cur
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("kaggle")
                .to_string(),
        };
        if let Ok(dest) = copy_credential_to_vault(&cur, &preferred) {
            if acc.profile_id.is_none() {
                acc.profile_id = Some(old_uuid.to_string());
            }
            acc.path = dest.to_string_lossy().into_owned();
            changed = true;
        }
    }
    changed
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(raw)
    }
}

pub fn load_accounts() -> Vec<AccountConfig> {
    let file = accounts_file();
    if !file.exists() {
        return Vec::new();
    }
    let mut accounts: Vec<AccountConfig> = match fs::read_to_string(&file) {
        Ok(raw) => serde_json::from_str::<Vec<AccountConfig>>(&raw).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    if migrate_external_credentials(&mut accounts) {
        let _ = save_accounts(&accounts);
    }
    accounts
}

pub fn save_accounts(accounts: &[AccountConfig]) -> Result<(), String> {
    let dir = config_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(accounts).map_err(|e| e.to_string())?;
    fs::write(accounts_file(), format!("{json}\n")).map_err(|e| e.to_string())
}

pub fn load_settings() -> AppSettings {
    let mut settings = fs::read_to_string(settings_file())
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
        .unwrap_or_default();

    if settings.default_account.is_none() {
        if let Ok(legacy) = fs::read_to_string(legacy_default_account_file()) {
            let trimmed = legacy.trim();
            if !trimmed.is_empty() {
                settings.default_account = Some(trimmed.to_string());
            }
        }
    }
    settings
}

pub fn save_settings(settings: &AppSettings) -> Result<(), String> {
    fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    fs::write(settings_file(), format!("{json}\n")).map_err(|e| e.to_string())
}

pub fn read_credential(path: &Path) -> Result<AuthKind, String> {
    let raw = fs::read_to_string(path)
        .map_err(|_| format!("Cannot read {}", path.file_name().and_then(|n| n.to_str()).unwrap_or("file")))?;
    let parsed: CredentialFile = serde_json::from_str(&raw)
        .map_err(|_| format!("Invalid JSON in {}", path.file_name().and_then(|n| n.to_str()).unwrap_or("file")))?;
    if let (Some(u), Some(k)) = (parsed.username.as_ref(), parsed.key.as_ref()) {
        if !u.is_empty() && !k.is_empty() {
            return Ok(AuthKind::Basic {
                username: u.clone(),
                key: k.clone(),
            });
        }
    }
    if let Some(tok) = parsed.token {
        if !tok.is_empty() {
            return Ok(AuthKind::Bearer {
                token: tok,
                username: parsed.username,
            });
        }
    }
    Err("Missing 'username'/'key' or 'token'".to_string())
}

pub fn load_enriched_accounts() -> Vec<EnrichedAccount> {
    load_accounts()
        .into_iter()
        .enumerate()
        .map(|(i, cfg)| {
            let p = expand_tilde(&cfg.path);
            let auth = read_credential(&p);
            let username = match &auth {
                Ok(AuthKind::Basic { username, .. }) => username.clone(),
                Ok(AuthKind::Bearer { username: Some(u), .. }) => u.clone(),
                _ => cfg.label.clone(),
            };
            EnrichedAccount {
                index: i + 1,
                config: cfg,
                username,
                auth,
            }
        })
        .collect()
}

pub fn add_account_file(path: &Path, custom_label: Option<&str>) -> Result<AccountConfig, String> {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let auth = read_credential(&abs)?;
    let detected_user = match &auth {
        AuthKind::Basic { username, .. } => Some(username.clone()),
        AuthKind::Bearer { username, .. } => username.clone(),
    };

    let mut accounts = load_accounts();
    if let Some(ref u) = detected_user {
        let already = accounts.iter().any(|a| {
            let p = expand_tilde(&a.path);
            match read_credential(&p) {
                Ok(AuthKind::Basic { username, .. }) => username.eq_ignore_ascii_case(u),
                Ok(AuthKind::Bearer { username: Some(bu), .. }) => bu.eq_ignore_ascii_case(u),
                _ => false,
            }
        });
        if already {
            return Err(format!("Account '{u}' is already added."));
        }
    }

    let preferred_stem = detected_user
        .as_deref()
        .or_else(|| abs.file_stem().and_then(|n| n.to_str()))
        .unwrap_or("kaggle");
    let dest = copy_credential_to_vault(&abs, preferred_stem)?;
    let dest_str = dest.to_string_lossy().into_owned();

    let label = custom_label
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            abs.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("kaggle.json")
                .to_string()
        });
    let new_acc = AccountConfig {
        label,
        path: dest_str,
        profile_id: Some(Uuid::new_v4().to_string()),
    };
    accounts.push(new_acc.clone());
    save_accounts(&accounts)?;
    Ok(new_acc)
}

pub fn remove_account_by_path(path: &str) -> Result<(), String> {
    let target = expand_tilde(path);
    let mut accounts = load_accounts();
    accounts.retain(|a| expand_tilde(&a.path) != target);
    save_accounts(&accounts)?;
    let vault_dir = credentials_dir();
    if target.starts_with(&vault_dir) && target.exists() {
        let _ = fs::remove_file(&target);
    }
    Ok(())
}

pub fn reorder_accounts(from_idx: usize, to_idx: usize) -> Result<Vec<AccountConfig>, String> {
    let mut accounts = load_accounts();
    if from_idx >= accounts.len() || to_idx >= accounts.len() || from_idx == to_idx {
        return Ok(accounts);
    }
    let item = accounts.remove(from_idx);
    accounts.insert(to_idx, item);
    save_accounts(&accounts)?;
    Ok(accounts)
}

pub fn resolve_account<'a>(accounts: &'a [EnrichedAccount], query: Option<&str>) -> Result<&'a EnrichedAccount, String> {
    if accounts.is_empty() {
        return Err("No Kaggle accounts configured. Add one in Kaggle Studio or `kag accounts add <path>`.".to_string());
    }
    let q_owned;
    let q = match query {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => {
            if let Some(def) = load_settings().default_account {
                q_owned = def;
                if let Ok(found) = resolve_account(accounts, Some(q_owned.as_str())) {
                    return Ok(found);
                }
            }
            return Ok(&accounts[0]);
        }
    };

    if let Ok(idx) = q.parse::<usize>() {
        if let Some(found) = accounts.iter().find(|a| a.index == idx) {
            return Ok(found);
        }
        return Err(format!("Account index {idx} out of range (1..{}).", accounts.len()));
    }

    let ql = q.to_lowercase();
    for acc in accounts {
        let stem = Path::new(&acc.config.label)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if acc.username.to_lowercase() == ql
            || acc.config.label.to_lowercase() == ql
            || stem == ql
            || acc.config.path.to_lowercase() == ql
        {
            return Ok(acc);
        }
    }

    let matches: Vec<&EnrichedAccount> = accounts
        .iter()
        .filter(|a| a.username.to_lowercase().starts_with(&ql) || a.config.label.to_lowercase().starts_with(&ql))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    if matches.len() > 1 {
        let names = matches.iter().map(|a| a.username.as_str()).collect::<Vec<_>>().join(", ");
        return Err(format!("Ambiguous account '{q}', matches: {names}"));
    }

    let available = accounts
        .iter()
        .map(|a| format!("{}:{} ({})", a.index, a.username, a.config.label))
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!("Account '{q}' not found. Available: {available}"))
}

pub fn resolve_owner_account<'a>(
    accounts: &'a [EnrichedAccount],
    query: Option<&str>,
    owner_hint: Option<&str>,
) -> Result<&'a EnrichedAccount, String> {
    if let Some(q) = query {
        return resolve_account(accounts, Some(q));
    }
    if let Some(owner) = owner_hint {
        let ol = owner.to_lowercase();
        if let Some(found) = accounts.iter().find(|a| a.username.to_lowercase() == ol) {
            return Ok(found);
        }
    }
    resolve_account(accounts, None)
}

// --- Per-Profile Persistent Browser Tabs (saved on disk, unloaded from RAM on switch) ---

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TabRecord {
    pub id: String,
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileTabsState {
    pub active_tab_id: String,
    pub tabs: Vec<TabRecord>,
}

impl ProfileTabsState {
    pub fn default_single() -> Self {
        let id = Uuid::new_v4().to_string();
        Self {
            active_tab_id: id.clone(),
            tabs: vec![TabRecord {
                id,
                url: "https://www.kaggle.com/code".to_string(),
                title: "Kaggle".to_string(),
            }],
        }
    }
}

pub fn tabs_dir() -> PathBuf {
    config_dir().join("tabs")
}

pub fn profile_tabs_file(profile_uuid: Uuid) -> PathBuf {
    tabs_dir().join(format!("{}.json", profile_uuid.to_string().to_lowercase()))
}

pub fn load_profile_tabs(profile_uuid: Uuid) -> ProfileTabsState {
    let path = profile_tabs_file(profile_uuid);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut st) = serde_json::from_str::<ProfileTabsState>(&raw) {
            st.tabs.retain(|t| !t.id.is_empty() && !t.url.is_empty());
            if !st.tabs.is_empty() {
                if !st.tabs.iter().any(|t| t.id == st.active_tab_id) {
                    st.active_tab_id = st.tabs[0].id.clone();
                }
                return st;
            }
        }
    }
    ProfileTabsState::default_single()
}

pub fn save_profile_tabs(profile_uuid: Uuid, state: &ProfileTabsState) -> Result<(), String> {
    let dir = tabs_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = profile_tabs_file(profile_uuid);
    let tmp = dir.join(format!("{}.tmp", profile_uuid.to_string().to_lowercase()));
    let json = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    fs::write(&tmp, format!("{json}\n")).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

pub fn delete_profile_tabs(profile_uuid: Uuid) {
    let _ = fs::remove_file(profile_tabs_file(profile_uuid));
}
