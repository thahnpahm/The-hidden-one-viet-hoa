//! Cấu hình bền vững lưu tại `cau_hinh.ini` cạnh file chạy.

use std::{fs, path::Path};
use windows::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    },
};

pub const CONFIG_FILE: &str = "cau_hinh.ini";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    InkGold,
    DarkMinimal,
    SolidDark,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InkGold => "ink_gold",
            Self::DarkMinimal => "dark_minimal",
            Self::SolidDark => "solid_dark",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark_minimal" => Self::DarkMinimal,
            "solid_dark" => Self::SolidDark,
            _ => Self::InkGold,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontChoice {
    BeVietnamPro,
    SegoeUI,
    Tahoma,
    Arial,
    Custom(String),
}

impl FontChoice {
    pub fn as_str(&self) -> &str {
        match self {
            Self::BeVietnamPro => "be_vietnam_pro",
            Self::SegoeUI => "segoe_ui",
            Self::Tahoma => "tahoma",
            Self::Arial => "arial",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn from_str(s: &str) -> Self {
        let t = s.trim();
        match t.to_ascii_lowercase().as_str() {
            "" | "be_vietnam_pro" | "be vietnam pro" => Self::BeVietnamPro,
            "segoe_ui" | "segoe ui" => Self::SegoeUI,
            "tahoma" => Self::Tahoma,
            "arial" => Self::Arial,
            _ => Self::Custom(t.to_string()),
        }
    }

    /// Tên họ font dùng cho `CreateFontW` của Windows GDI.
    pub fn gdi_family(&self) -> &str {
        match self {
            Self::BeVietnamPro => "Be Vietnam Pro SemiBold",
            Self::SegoeUI => "Segoe UI",
            Self::Tahoma => "Tahoma",
            Self::Arial => "Arial",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Font đã mang sẵn nét đậm SemiBold trong file TTF nên không cần tổng hợp đậm thêm.
    pub fn is_prebuilt_semibold(&self) -> bool {
        matches!(self, Self::BeVietnamPro)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranslateEngine {
    Auto,
    GoogleOnly,
    MyMemoryOnly,
    LlmApi,
}

impl TranslateEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::GoogleOnly => "google",
            Self::MyMemoryOnly => "mymemory",
            Self::LlmApi => "llm",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "google" => Self::GoogleOnly,
            "mymemory" => Self::MyMemoryOnly,
            "llm" | "llm_api" | "openai" | "gemini" | "deepseek" => Self::LlmApi,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureBackend {
    Auto,
    Wgc,
    Dxgi,
    BitBlt,
}

impl CaptureBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wgc => "wgc",
            Self::Dxgi => "dxgi",
            Self::BitBlt => "bitblt",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "wgc" => Self::Wgc,
            "dxgi" => Self::Dxgi,
            "bitblt" | "gdi" => Self::BitBlt,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    Inline,
    DetachedBar,
}

impl OverlayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::DetachedBar => "detached_bar",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "detached" | "detached_bar" | "bar" => Self::DetachedBar,
            _ => Self::Inline,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderBackend {
    DirectComposition,
    GdiLayered,
}

impl RenderBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectComposition => "dcomp",
            Self::GdiLayered => "gdi",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gdi" | "gdi_layered" | "layered" => Self::GdiLayered,
            _ => Self::DirectComposition,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    FullScreen,
    ActiveWindow,
    Region,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullScreen => "fullscreen",
            Self::ActiveWindow => "active_window",
            Self::Region => "region",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "active_window" => Self::ActiveWindow,
            "region" => Self::Region,
            _ => Self::FullScreen,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: CaptureMode,
    pub preferred_auto_mode: CaptureMode,
    pub region: Option<RECT>,
    pub theme: Theme,
    pub opacity: u8,
    pub font: FontChoice,
    pub font_scale: f32,
    pub engine: TranslateEngine,
    pub capture_backend: CaptureBackend,
    pub overlay_mode: OverlayMode,
    pub render_backend: RenderBackend,
    pub ace_safe: bool,
    pub llm_url: String,
    pub llm_model: String,
    pub llm_api_key: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: CaptureMode::FullScreen,
            preferred_auto_mode: CaptureMode::FullScreen,
            region: None,
            theme: Theme::InkGold,
            opacity: 255,
            font: FontChoice::BeVietnamPro,
            font_scale: 1.0,
            engine: TranslateEngine::Auto,
            capture_backend: CaptureBackend::Auto,
            overlay_mode: OverlayMode::Inline,
            render_backend: RenderBackend::DirectComposition,
            ace_safe: true,
            llm_url: String::new(),
            llm_model: String::new(),
            llm_api_key: String::new(),
        }
    }
}

impl Config {
    pub fn effective_llm_api_key(&self) -> String {
        if !self.llm_api_key.trim().is_empty() {
            return self.llm_api_key.trim().to_string();
        }
        std::env::var("DICHGAME_LLM_API_KEY").unwrap_or_default().trim().to_string()
    }
    pub fn load(dir: &Path) -> Self {
        let content = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap_or_default();
        let mut cfg = Self::parse(&content);
        if let Some(r) = cfg.region {
            let v = virtual_screen_rect();
            if !is_region_valid_in(r, v) {
                cfg.region = None;
            }
        }
        cfg
    }

    pub fn save(&self, dir: &Path) {
        let _ = fs::write(dir.join(CONFIG_FILE), self.serialize());
    }

    pub fn parse(content: &str) -> Self {
        let mut cfg = Self::default();
        let mut has_mode = false;
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "mode" => {
                    cfg.mode = CaptureMode::from_str(v);
                    has_mode = true;
                }
                "preferred_auto_mode" => {
                    let m = CaptureMode::from_str(v);
                    if matches!(m, CaptureMode::FullScreen | CaptureMode::ActiveWindow) {
                        cfg.preferred_auto_mode = m;
                    }
                }
                "region" => cfg.region = parse_rect(v),
                "theme" => cfg.theme = Theme::from_str(v),
                "opacity" => {
                    if let Ok(a) = v.parse::<u8>() {
                        cfg.opacity = a.clamp(120, 255);
                    }
                }
                "font" => cfg.font = FontChoice::from_str(v),
                "font_scale" => {
                    if let Ok(s) = v.parse::<f32>() {
                        if s.is_finite() {
                            cfg.font_scale = s.clamp(0.75, 1.40);
                        }
                    }
                }
                "engine" => cfg.engine = TranslateEngine::from_str(v),
                "capture_backend" => cfg.capture_backend = CaptureBackend::from_str(v),
                "overlay_mode" => cfg.overlay_mode = OverlayMode::from_str(v),
                "render_backend" => cfg.render_backend = RenderBackend::from_str(v),
                "ace_safe" => {
                    cfg.ace_safe = !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
                }
                "llm_url" => cfg.llm_url = v.to_string(),
                "llm_model" => cfg.llm_model = v.to_string(),
                "llm_api_key" => cfg.llm_api_key = v.to_string(),
                _ => {}
            }
        }
        // Tương thích bản 1.2.0: nếu có sẵn `region=` mà chưa có `mode=`, giữ nguyên chế độ vùng chọn.
        if !has_mode && cfg.region.is_some() {
            cfg.mode = CaptureMode::Region;
        }
        if matches!(cfg.mode, CaptureMode::FullScreen | CaptureMode::ActiveWindow) {
            cfg.preferred_auto_mode = cfg.mode;
        }
        cfg
    }

    pub fn serialize(&self) -> String {
        let region_line = match self.region {
            Some(r) => format!("{},{},{},{}", r.left, r.top, r.right, r.bottom),
            None => String::new(),
        };
        format!(
            "# Cấu hình The Hidden One - Việt hóa\n\
             mode={}\n\
             preferred_auto_mode={}\n\
             region={region_line}\n\
             theme={}\n\
             opacity={}\n\
             font={}\n\
             font_scale={:.2}\n\
             engine={}\n\
             capture_backend={}\n\
             overlay_mode={}\n\
             render_backend={}\n\
             ace_safe={}\n\
             llm_url={}\n\
             llm_model={}\n\
             llm_api_key={}\n",
            self.mode.as_str(),
            self.preferred_auto_mode.as_str(),
            self.theme.as_str(),
            self.opacity,
            self.font.as_str(),
            self.font_scale,
            self.engine.as_str(),
            self.capture_backend.as_str(),
            self.overlay_mode.as_str(),
            self.render_backend.as_str(),
            if self.ace_safe { "true" } else { "false" },
            self.llm_url.trim(),
            self.llm_model.trim(),
            self.llm_api_key.trim()
        )
    }
}

fn parse_rect(s: &str) -> Option<RECT> {
    if s.is_empty() {
        return None;
    }
    let parts: Vec<i32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    if parts.len() != 4 {
        return None;
    }
    let r = RECT { left: parts[0], top: parts[1], right: parts[2], bottom: parts[3] };
    if r.right - r.left > 10 && r.bottom - r.top > 10 {
        Some(r)
    } else {
        None
    }
}

pub fn virtual_screen_rect() -> RECT {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

/// Kiểm tra vùng chọn có hợp lệ và còn giao với màn hình ảo hiện tại (tránh màn hình đã rút dây).
pub fn is_region_valid_in(r: RECT, vscreen: RECT) -> bool {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 10 || h <= 10 {
        return false;
    }
    let ix_l = r.left.max(vscreen.left);
    let ix_t = r.top.max(vscreen.top);
    let ix_r = r.right.min(vscreen.right);
    let ix_b = r.bottom.min(vscreen.bottom);
    (ix_r - ix_l) > 10 && (ix_b - ix_t) > 10
}
