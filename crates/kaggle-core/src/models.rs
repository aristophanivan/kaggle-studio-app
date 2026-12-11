use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum KernelSessionStatus {
    Running,
    Queued,
    #[serde(rename = "CANCEL_REQUESTED")]
    CancelRequested,
    #[serde(other)]
    Unknown,
}

impl KernelSessionStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Queued | Self::CancelRequested)
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Running => "RUNNING",
            Self::Queued => "QUEUED",
            Self::CancelRequested => "STOPPING",
            Self::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceleratorQuota {
    pub used_seconds: f64,
    pub reserved_seconds: f64,
    pub total_seconds: f64,
}

impl AcceleratorQuota {
    pub fn remaining_seconds(&self) -> f64 {
        (self.total_seconds - self.used_seconds - self.reserved_seconds).max(0.0)
    }

    pub fn remaining_fraction(&self) -> f64 {
        if self.total_seconds <= 0.0 {
            return 0.0;
        }
        (self.remaining_seconds() / self.total_seconds).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub refresh_time: Option<DateTime<Utc>>,
    pub gpu: Option<AcceleratorQuota>,
    pub tpu: Option<AcceleratorQuota>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveKernel {
    pub kernel_ref: String,
    pub title: String,
    pub status: KernelSessionStatus,
    pub started_at: Option<DateTime<Utc>>,
    pub enable_gpu: bool,
    pub enable_tpu: bool,
    pub machine_shape: Option<String>,
}

impl ActiveKernel {
    pub fn web_url(&self) -> String {
        format!("https://www.kaggle.com/code/{}", self.kernel_ref)
    }

    pub fn hardware_label(&self) -> String {
        if let Some(shape) = &self.machine_shape {
            if !shape.is_empty() {
                return match shape.as_str() {
                    "NvidiaTeslaT4" => "T4".to_string(),
                    "NvidiaTeslaT4x2" => "T4 x2".to_string(),
                    "NvidiaTeslaP100" => "P100".to_string(),
                    "NvidiaL4" | "NvidiaTeslaL4" => "L4".to_string(),
                    "NvidiaL4x4" => "L4 x4".to_string(),
                    "NvidiaA100" => "A100".to_string(),
                    "NvidiaH100" => "H100".to_string(),
                    "NvidiaRtxPro6000" => "PRO 6000".to_string(),
                    "TpuV38" => "TPU v3-8".to_string(),
                    "TpuV5e8" => "TPU v5e-8".to_string(),
                    other => other
                        .replace("NvidiaTesla", "")
                        .replace("Nvidia", ""),
                };
            }
        }
        if self.enable_tpu {
            "TPU".to_string()
        } else if self.enable_gpu {
            "GPU".to_string()
        } else {
            "CPU".to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompetitionAcceleratorInfo {
    pub machine_shape: String,
    pub label: String,
    pub count: usize,
    pub is_exclusive: bool,
    pub sample_kernel: String,
    pub docker_image: Option<String>,
}

pub fn is_standard_accelerator(shape: &str) -> bool {
    matches!(
        shape.to_lowercase().as_str(),
        "nvidiateslat4" | "nvidiateslat4x2" | "nvidiateslap100" | "tpuv38" | "tpuv5e8"
    )
}

pub fn normalize_accelerator_alias(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_lowercase().replace(['-', '_', ' '], "").as_str() {
        "pro6000" | "rtxpro6000" | "nvidiartxpro6000" | "6000" => "NvidiaRtxPro6000".to_string(),
        "h100" | "nvidiah100" | "nvidiateslah100" => "NvidiaH100".to_string(),
        "a100" | "nvidiaa100" => "NvidiaA100".to_string(),
        "l4x4" | "nvidial4x4" => "NvidiaL4x4".to_string(),
        "l4" | "nvidial4" | "nvidiateslal4" => "NvidiaL4".to_string(),
        "t4" | "nvidiateslat4" => "NvidiaTeslaT4".to_string(),
        "t4x2" | "2xt4" | "nvidiateslat4x2" => "NvidiaTeslaT4x2".to_string(),
        "p100" | "nvidiateslap100" => "NvidiaTeslaP100".to_string(),
        "tpuv38" | "tpu3" => "TpuV38".to_string(),
        "tpuv5e8" | "tpu5" | "tpu" => "TpuV5e8".to_string(),
        _ => trimmed.to_string(),
    }
}

pub fn short_accelerator_label(shape: &str) -> String {
    match shape {
        "NvidiaTeslaT4" => "T4".to_string(),
        "NvidiaTeslaT4x2" => "T4 x2".to_string(),
        "NvidiaTeslaP100" => "P100".to_string(),
        "NvidiaL4" | "NvidiaTeslaL4" => "L4".to_string(),
        "NvidiaL4x4" => "L4 x4".to_string(),
        "NvidiaA100" => "A100".to_string(),
        "NvidiaH100" => "H100".to_string(),
        "NvidiaRtxPro6000" => "PRO 6000".to_string(),
        "TpuV38" => "TPU v3-8".to_string(),
        "TpuV5e8" => "TPU v5e-8".to_string(),
        other => other.replace("NvidiaTesla", "").replace("Nvidia", ""),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub index: usize,
    pub label: String,
    pub path: String,
    pub username: String,
    pub quota: Option<QuotaSnapshot>,
    pub active_kernels: Vec<ActiveKernel>,
    pub error: Option<String>,
    pub fetched_at: DateTime<Utc>,
}

pub fn parse_seconds(raw: Option<&str>) -> f64 {
    let Some(s) = raw else { return 0.0 };
    let trimmed = s.trim();
    let stripped = trimmed.strip_suffix('s').unwrap_or(trimmed);
    stripped.parse::<f64>().unwrap_or(0.0)
}

pub fn parse_iso8601(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn format_hours_minutes(seconds: f64) -> String {
    let clamped = seconds.max(0.0).round() as i64;
    let hours = clamped / 3600;
    let mins = (clamped % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

pub fn format_elapsed(started_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(start) = started_at else {
        return "—".to_string();
    };
    let elapsed = (now - start).num_seconds().max(0);
    let h = elapsed / 3600;
    let m = (elapsed % 3600) / 60;
    let s = elapsed % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

pub fn format_refresh_date(date: Option<DateTime<Utc>>) -> String {
    let Some(dt) = date else {
        return String::new();
    };
    let diff = (dt - Utc::now()).num_seconds();
    if diff > 0 && diff < 7 * 86400 {
        let days = diff / 86400;
        let hours = (diff % 86400) / 3600;
        if days > 0 {
            return format!("resets in {days}d {hours}h");
        }
        return format!("resets in {}h", hours.max(1));
    }
    format!("resets {}", dt.format("%a %d %b"))
}
