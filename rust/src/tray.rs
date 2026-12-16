//! Biểu tượng khay hệ thống (System Tray) và menu chuột phải điều khiển giao diện, font, nguồn dịch.

use std::{mem::size_of, path::Path};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::{CreateBitmap, DeleteObject},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Shell::{
            ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
            NOTIFYICONDATAW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu,
            GetCursorPos, LoadImageW, PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON,
            ICONINFO, IMAGE_ICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING,
            MF_UNCHECKED, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_NULL,
        },
    },
};

use crate::config::{
    CaptureBackend, CaptureMode, Config, FontChoice, OverlayMode, Theme, TranslateEngine,
};

pub const WM_TRAY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;

pub const ID_SELECT: u32 = 1001;
pub const ID_PAUSE: u32 = 1002;
pub const ID_OPEN_GLOSS: u32 = 1003;
pub const ID_CLEAR_CACHE: u32 = 1004;
pub const ID_QUIT: u32 = 1005;
pub const ID_TOGGLE_FS: u32 = 1006;
pub const ID_OPEN_CONFIG: u32 = 1007;

pub const ID_MODE_FULLSCREEN: u32 = 1051;
pub const ID_MODE_ACTIVE_WIN: u32 = 1052;
pub const ID_MODE_REGION: u32 = 1053;

pub const ID_OVERLAY_INLINE: u32 = 1071;
pub const ID_OVERLAY_BAR: u32 = 1072;

pub const ID_CAP_AUTO: u32 = 1081;
pub const ID_CAP_WGC: u32 = 1082;
pub const ID_CAP_DXGI: u32 = 1083;
pub const ID_CAP_BITBLT: u32 = 1084;

pub const ID_THEME_INK_GOLD: u32 = 1101;
pub const ID_THEME_DARK_MIN: u32 = 1102;
pub const ID_THEME_SOLID_DARK: u32 = 1103;

pub const ID_OPACITY_72: u32 = 1201;
pub const ID_OPACITY_88: u32 = 1202;
pub const ID_OPACITY_97: u32 = 1203;

pub const ID_FONT_BVP: u32 = 1301;
pub const ID_FONT_SEGOE: u32 = 1302;
pub const ID_FONT_TAHOMA: u32 = 1303;
pub const ID_FONT_ARIAL: u32 = 1304;

pub const ID_SCALE_SMALL: u32 = 1401;
pub const ID_SCALE_MED: u32 = 1402;
pub const ID_SCALE_LARGE: u32 = 1403;

pub const ID_ENG_AUTO: u32 = 1501;
pub const ID_ENG_GOOGLE: u32 = 1502;
pub const ID_ENG_MYMEMORY: u32 = 1503;
pub const ID_ENG_LLM: u32 = 1504;

pub struct TrayIcon {
    hwnd: HWND,
    hicon: HICON,
    added: bool,
}

impl TrayIcon {
    pub unsafe fn new(hwnd: HWND) -> Self {
        let hicon = load_embedded_icon().unwrap_or_else(|| create_brand_icon());
        let mut nid = make_nid(hwnd, hicon);
        let added = Shell_NotifyIconW(NIM_ADD, &mut nid).as_bool();
        Self { hwnd, hicon, added }
    }

    pub unsafe fn remove(&mut self) {
        if self.added {
            let mut nid = make_nid(self.hwnd, self.hicon);
            let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
            self.added = false;
        }
        if !self.hicon.is_invalid() {
            let _ = DestroyIcon(self.hicon);
            self.hicon = HICON::default();
        }
    }
}

unsafe fn make_nid(hwnd: HWND, hicon: HICON) -> NOTIFYICONDATAW {
    let mut tip = [0u16; 128];
    let s: Vec<u16> = "The Hidden One - Việt hóa (F7 toàn màn hình · F8 chọn vùng · F9 tạm dừng · F10 thoát)".encode_utf16().collect();
    let n = s.len().min(127);
    tip[..n].copy_from_slice(&s[..n]);
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: hicon,
        szTip: tip,
        ..Default::default()
    }
}

unsafe fn load_embedded_icon() -> Option<HICON> {
    let inst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
    let h = LoadImageW(
        Some(inst),
        windows::core::PCWSTR(1 as *const u16),
        IMAGE_ICON,
        32,
        32,
        LR_DEFAULTCOLOR,
    )
    .ok()?;
    if h.is_invalid() { None } else { Some(HICON(h.0)) }
}

/// Dự phòng tạo biểu tượng khay hệ thống 32×32 ARGB khi chạy binary test không có resource.
unsafe fn create_brand_icon() -> HICON {
    const S: i32 = 32;
    let mut bgra = vec![0u8; (S * S * 4) as usize];
    for y in 0..S {
        for x in 0..S {
            let dx = (x as f32 + 0.5 - 16.0).abs() - 10.5;
            let dy = (y as f32 + 0.5 - 16.0).abs() - 10.5;
            let sd = (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - 4.0;
            if sd > 0.6 {
                continue;
            }
            let cov = (0.6 - sd).clamp(0.0, 1.0);
            let is_border = sd > -1.8;
            let (r, g, b) = if is_border { (212u8, 175u8, 106u8) } else { (18u8, 20u8, 28u8) };
            let i = ((y * S + x) * 4) as usize;
            let a = (cov * 255.0).round() as u8;
            bgra[i] = ((b as f32) * cov).round() as u8;
            bgra[i + 1] = ((g as f32) * cov).round() as u8;
            bgra[i + 2] = ((r as f32) * cov).round() as u8;
            bgra[i + 3] = a;
        }
    }
    // Vẽ chữ "V" vàng kim ở chính giữa
    for y in 9..23 {
        let t = (y - 9) as f32 / 13.0;
        let lx = 8.5 + t * 7.5;
        let rx = 23.5 - t * 7.5;
        for x in 7..25 {
            let d = (x as f32 - lx).abs().min((x as f32 - rx).abs());
            if d < 1.5 {
                let i = ((y * S + x) * 4) as usize;
                bgra[i] = 130;
                bgra[i + 1] = 215;
                bgra[i + 2] = 248;
                bgra[i + 3] = 255;
            }
        }
    }

    let hbm_color = CreateBitmap(S, S, 1, 32, Some(bgra.as_ptr() as *const _));
    let mask = vec![0u8; (S * S / 8) as usize];
    let hbm_mask = CreateBitmap(S, S, 1, 1, Some(mask.as_ptr() as *const _));
    let ii = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = CreateIconIndirect(&ii).unwrap_or_default();
    let _ = DeleteObject(hbm_color.into());
    let _ = DeleteObject(hbm_mask.into());
    hicon
}

fn w_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn add_item(menu: windows::Win32::UI::WindowsAndMessaging::HMENU, id: u32, text: &str, checked: bool) {
    let w = w_str(text);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, flags, id as usize, windows::core::PCWSTR(w.as_ptr()));
}

unsafe fn add_sub(
    parent: windows::Win32::UI::WindowsAndMessaging::HMENU,
    sub: windows::Win32::UI::WindowsAndMessaging::HMENU,
    text: &str,
) {
    let w = w_str(text);
    let _ = AppendMenuW(parent, MF_POPUP, sub.0 as usize, windows::core::PCWSTR(w.as_ptr()));
}

pub unsafe fn show_context_menu(hwnd: HWND, paused: bool, cfg: &Config) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let fs_active = !paused && matches!(cfg.mode, CaptureMode::FullScreen | CaptureMode::ActiveWindow);
    add_item(menu, ID_TOGGLE_FS, "Bật/Tắt dịch toàn màn hình (F7)", fs_active);
    add_item(menu, ID_SELECT, "Chọn vùng dịch (F8)", false);
    add_item(menu, ID_PAUSE, "Tạm dừng (F9)", paused);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    if let Ok(sub_mode) = CreatePopupMenu() {
        add_item(sub_mode, ID_MODE_FULLSCREEN, "Toàn màn hình (Mặc định)", cfg.mode == CaptureMode::FullScreen);
        add_item(sub_mode, ID_MODE_ACTIVE_WIN, "Theo cửa sổ game đang mở", cfg.mode == CaptureMode::ActiveWindow);
        add_item(sub_mode, ID_MODE_REGION, "Vùng tự chọn (F8 - nhẹ khi combat)", cfg.mode == CaptureMode::Region);
        add_sub(menu, sub_mode, "Chế độ quét");
    }
    if let Ok(sub_ov) = CreatePopupMenu() {
        add_item(sub_ov, ID_OVERLAY_INLINE, "Đè tại chỗ (Mặc định)", cfg.overlay_mode == OverlayMode::Inline);
        add_item(sub_ov, ID_OVERLAY_BAR, "Thanh phụ đề rời (An toàn ACE)", cfg.overlay_mode == OverlayMode::DetachedBar);
        add_sub(menu, sub_ov, "Chế độ hiển thị");
    }
    if let Ok(sub_cap) = CreatePopupMenu() {
        add_item(sub_cap, ID_CAP_AUTO, "Tự động (WGC -> DXGI -> GDI)", cfg.capture_backend == CaptureBackend::Auto);
        add_item(sub_cap, ID_CAP_WGC, "WGC (Khuyên dùng - An toàn ACE)", cfg.capture_backend == CaptureBackend::Wgc);
        add_item(sub_cap, ID_CAP_DXGI, "DXGI Desktop Duplication", cfg.capture_backend == CaptureBackend::Dxgi);
        add_item(sub_cap, ID_CAP_BITBLT, "GDI BitBlt (Dự phòng)", cfg.capture_backend == CaptureBackend::BitBlt);
        add_sub(menu, sub_cap, "Nguồn chụp");
    }

    if let Ok(sub_theme) = CreatePopupMenu() {
        add_item(sub_theme, ID_THEME_INK_GOLD, "Thủy mặc Kim (Mặc định)", cfg.theme == Theme::InkGold);
        add_item(sub_theme, ID_THEME_DARK_MIN, "Tối tối giản", cfg.theme == Theme::DarkMinimal);
        add_item(sub_theme, ID_THEME_SOLID_DARK, "Đen đặc (Che kín nền sáng)", cfg.theme == Theme::SolidDark);
        add_sub(menu, sub_theme, "Giao diện");
    }
    if let Ok(sub_op) = CreatePopupMenu() {
        add_item(sub_op, ID_OPACITY_72, "Trong vừa (78%)", cfg.opacity <= 215);
        add_item(sub_op, ID_OPACITY_88, "Hơi trong (90%)", (216..=245).contains(&cfg.opacity));
        add_item(sub_op, ID_OPACITY_97, "Đục hoàn toàn (100% - Mặc định)", cfg.opacity > 245);
        add_sub(menu, sub_op, "Độ mờ nền");
    }
    if let Ok(sub_font) = CreatePopupMenu() {
        add_item(sub_font, ID_FONT_BVP, "Be Vietnam Pro (Mặc định)", cfg.font == FontChoice::BeVietnamPro);
        add_item(sub_font, ID_FONT_SEGOE, "Segoe UI", cfg.font == FontChoice::SegoeUI);
        add_item(sub_font, ID_FONT_TAHOMA, "Tahoma", cfg.font == FontChoice::Tahoma);
        add_item(sub_font, ID_FONT_ARIAL, "Arial", cfg.font == FontChoice::Arial);
        add_sub(menu, sub_font, "Phông chữ");
    }
    if let Ok(sub_scale) = CreatePopupMenu() {
        add_item(sub_scale, ID_SCALE_SMALL, "Nhỏ (85%)", cfg.font_scale < 0.92);
        add_item(sub_scale, ID_SCALE_MED, "Vừa (100% - Mặc định)", (0.92..=1.08).contains(&cfg.font_scale));
        add_item(sub_scale, ID_SCALE_LARGE, "Lớn (118%)", cfg.font_scale > 1.08);
        add_sub(menu, sub_scale, "Cỡ chữ");
    }
    if let Ok(sub_eng) = CreatePopupMenu() {
        add_item(sub_eng, ID_ENG_AUTO, "Tự động (Google + Dự phòng)", cfg.engine == TranslateEngine::Auto);
        add_item(sub_eng, ID_ENG_GOOGLE, "Chỉ Google Translate", cfg.engine == TranslateEngine::GoogleOnly);
        add_item(sub_eng, ID_ENG_MYMEMORY, "Chỉ MyMemory (Dự phòng)", cfg.engine == TranslateEngine::MyMemoryOnly);
        add_item(sub_eng, ID_ENG_LLM, "LLM API (Gemini / DeepSeek / Ollama)", cfg.engine == TranslateEngine::LlmApi);
        add_sub(menu, sub_eng, "Nguồn dịch");
    }

    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    add_item(menu, ID_OPEN_GLOSS, "Mở bảng thuật ngữ (thuat_ngu.txt)", false);
    add_item(menu, ID_OPEN_CONFIG, "Mở cấu hình nâng cao (cau_hinh.ini)", false);
    add_item(menu, ID_CLEAR_CACHE, "Xóa cache dịch (cache.tsv)", false);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    add_item(menu, ID_QUIT, "Thoát (F10)", false);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    );
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

pub unsafe fn open_file_in_shell(path: &Path) {
    let op = w_str("open");
    let file = w_str(&path.to_string_lossy());
    ShellExecuteW(
        None,
        windows::core::PCWSTR(op.as_ptr()),
        windows::core::PCWSTR(file.as_ptr()),
        None,
        None,
        SW_SHOWNORMAL,
    );
}
