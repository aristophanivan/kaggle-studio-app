use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorTheme {
    Obsidian,
    KaggleDark,
    Light,
}

impl Default for MonitorTheme {
    fn default() -> Self {
        Self::KaggleDark
    }
}

impl MonitorTheme {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Obsidian => "Obsidian",
            Self::KaggleDark => "Kaggle Dark",
            Self::Light => "Light",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::KaggleDark => Self::Obsidian,
            Self::Obsidian => Self::Light,
            Self::Light => Self::KaggleDark,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Obsidian => ThemePalette::obsidian(),
            Self::KaggleDark => ThemePalette::kaggle_dark(),
            Self::Light => ThemePalette::kaggle_light(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioTheme {
    KaggleDark,
    Light,
}

impl Default for StudioTheme {
    fn default() -> Self {
        Self::KaggleDark
    }
}

impl StudioTheme {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::KaggleDark => "Kaggle Dark",
            Self::Light => "Light",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::KaggleDark => Self::Light,
            Self::Light => Self::KaggleDark,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::KaggleDark => ThemePalette::kaggle_dark(),
            Self::Light => ThemePalette::kaggle_light(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Rgba {
    pub const fn hex(rgb: u32, a: f64) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as f64 / 255.0,
            g: ((rgb >> 8) & 0xFF) as f64 / 255.0,
            b: (rgb & 0xFF) as f64 / 255.0,
            a,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub canvas: Rgba,
    pub sidebar: Rgba,
    pub card: Rgba,
    pub card_active: Rgba,
    pub row: Rgba,
    pub row_hover: Rgba,
    pub pill: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub track: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub green: Rgba,
    pub amber: Rgba,
    pub red: Rgba,
    pub badge_fg: Rgba,
}

impl ThemePalette {
    /// Original Antigravity-inspired Obsidian theme (Monitor optional).
    pub const fn obsidian() -> Self {
        Self {
            is_dark: true,
            canvas: Rgba::hex(0x0B0D12, 1.0),
            sidebar: Rgba::hex(0x0F1218, 1.0),
            card: Rgba::hex(0x141820, 1.0),
            card_active: Rgba::hex(0x1A202C, 1.0),
            row: Rgba::hex(0x1B202A, 1.0),
            row_hover: Rgba::hex(0x252C3B, 1.0),
            pill: Rgba::hex(0xFFFFFF, 0.07),
            border: Rgba::hex(0xFFFFFF, 0.08),
            border_strong: Rgba::hex(0xFFFFFF, 0.16),
            track: Rgba::hex(0xFFFFFF, 0.10),
            text_primary: Rgba::hex(0xFFFFFF, 0.93),
            text_secondary: Rgba::hex(0xFFFFFF, 0.58),
            text_muted: Rgba::hex(0xFFFFFF, 0.36),
            accent: Rgba::hex(0x38BDF8, 1.0),
            green: Rgba::hex(0x34D38A, 1.0),
            amber: Rgba::hex(0xF5AD38, 1.0),
            red: Rgba::hex(0xF55C61, 1.0),
            badge_fg: Rgba::hex(0x0B0D12, 1.0),
        }
    }

    /// Official Kaggle Dark aesthetic (#202124 charcoal + #20BEFF Kaggle Cyan).
    pub const fn kaggle_dark() -> Self {
        Self {
            is_dark: true,
            canvas: Rgba::hex(0x181A1F, 1.0),
            sidebar: Rgba::hex(0x202124, 1.0),
            card: Rgba::hex(0x27292E, 1.0),
            card_active: Rgba::hex(0x2E333B, 1.0),
            row: Rgba::hex(0x2F3238, 1.0),
            row_hover: Rgba::hex(0x393D45, 1.0),
            pill: Rgba::hex(0xFFFFFF, 0.08),
            border: Rgba::hex(0x3C4043, 1.0),
            border_strong: Rgba::hex(0x5F6368, 1.0),
            track: Rgba::hex(0x3C4043, 1.0),
            text_primary: Rgba::hex(0xF1F3F4, 1.0),
            text_secondary: Rgba::hex(0x9AA0A6, 1.0),
            text_muted: Rgba::hex(0x757B82, 1.0),
            accent: Rgba::hex(0x20BEFF, 1.0),
            green: Rgba::hex(0x34A853, 1.0),
            amber: Rgba::hex(0xFBBC04, 1.0),
            red: Rgba::hex(0xEA4335, 1.0),
            badge_fg: Rgba::hex(0x181A1F, 1.0),
        }
    }

    /// Official Kaggle Light aesthetic (#FFFFFF / #F8F9FA + #008ABC / #20BEFF).
    pub const fn kaggle_light() -> Self {
        Self {
            is_dark: false,
            canvas: Rgba::hex(0xFFFFFF, 1.0),
            sidebar: Rgba::hex(0xF8F9FA, 1.0),
            card: Rgba::hex(0xFFFFFF, 1.0),
            card_active: Rgba::hex(0xE8F7FE, 1.0),
            row: Rgba::hex(0xF1F3F4, 1.0),
            row_hover: Rgba::hex(0xE6EAEF, 1.0),
            pill: Rgba::hex(0x000000, 0.055),
            border: Rgba::hex(0xDADCE0, 1.0),
            border_strong: Rgba::hex(0xBDC1C6, 1.0),
            track: Rgba::hex(0xE0E3E7, 1.0),
            text_primary: Rgba::hex(0x202124, 1.0),
            text_secondary: Rgba::hex(0x5F6368, 1.0),
            text_muted: Rgba::hex(0x80868B, 1.0),
            accent: Rgba::hex(0x008ABC, 1.0),
            green: Rgba::hex(0x1E8E3E, 1.0),
            amber: Rgba::hex(0xE37400, 1.0),
            red: Rgba::hex(0xD93025, 1.0),
            badge_fg: Rgba::hex(0xFFFFFF, 1.0),
        }
    }
}
