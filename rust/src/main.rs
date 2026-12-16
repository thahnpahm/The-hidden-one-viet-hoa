//! Overlay dịch màn hình Trung -> Việt cho The Hidden One (异人之下).
//! F7: bật/tắt toàn màn hình (tránh lag combat)   F8: chọn vùng chữ   F9: tạm dừng   F10: thoát
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod glossary;
mod ocr;
mod render;
mod translate;
mod tray;

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering::Relaxed},
        Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::{w, Result},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{
                CreateMutexW, GetCurrentProcess, GetCurrentThread, SetPriorityClass,
                SetThreadPriority, BELOW_NORMAL_PRIORITY_CLASS, THREAD_PRIORITY_BELOW_NORMAL,
            },
        },
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

use capture::{foreground_capture_hwnd, foreground_monitor_rect, foreground_window_bounds, ScreenCapturer};
use config::{
    is_region_valid_in, virtual_screen_rect, CaptureBackend, CaptureMode, Config, FontChoice,
    OverlayMode, RenderBackend, Theme, TranslateEngine,
};
use ocr::{
    hash_frame_strided, is_cjk, lev, make_engine, ocr_with_tiles, LineRecCache, OcrOpts,
    TileGridTracker,
};
use render::{probe_dcomp_supported, register_fonts, Item, ItemKind, OverlayRenderer, STATUS_PX};
use translate::{LinePlan, LlmConfig, MissEntry, NetTranslateClient, Translator};
use tray::{
    open_file_in_shell, show_context_menu, TrayIcon, ID_CAP_AUTO, ID_CAP_BITBLT, ID_CAP_DXGI,
    ID_CAP_WGC, ID_CLEAR_CACHE, ID_ENG_AUTO, ID_ENG_GOOGLE, ID_ENG_LLM, ID_ENG_MYMEMORY,
    ID_FONT_ARIAL, ID_FONT_BVP, ID_FONT_SEGOE, ID_FONT_TAHOMA, ID_MODE_ACTIVE_WIN,
    ID_MODE_FULLSCREEN, ID_MODE_REGION, ID_OPACITY_72, ID_OPACITY_88, ID_OPACITY_97,
    ID_OPEN_CONFIG, ID_OPEN_GLOSS, ID_OVERLAY_BAR, ID_OVERLAY_INLINE, ID_PAUSE, ID_QUIT,
    ID_SCALE_LARGE, ID_SCALE_MED, ID_SCALE_SMALL, ID_SELECT, ID_THEME_DARK_MIN, ID_THEME_INK_GOLD,
    ID_THEME_SOLID_DARK, ID_TOGGLE_FS, WM_TRAY,
};

const POLL_REGION: Duration = Duration::from_millis(140);
const POLL_FULL_IDLE: Duration = Duration::from_millis(340);
const POLL_FULL_COMBAT: Duration = Duration::from_millis(620);
const FORCE_REGION: Duration = Duration::from_millis(520);
const FORCE_FULL_COMBAT: Duration = Duration::from_millis(1500);
const TOAST_TTL: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_secs(5);
const WM_ITEMS: u32 = WM_APP + 1;
const HK_SELECT: i32 = 1;
const HK_PAUSE: i32 = 2;
const HK_QUIT: i32 = 3;
const HK_FULLSCREEN: i32 = 4;
const HINT: &str = "F7: bật/tắt toàn màn hình · F8: chọn vùng · F9: tạm dừng · F10: thoát";

struct TranslateJob {
    gen: u64,
    frame_rect: RECT,
    paras: Vec<ocr::Para>,
    plan: Vec<LinePlan>,
    misses: Vec<MissEntry>,
    engine: TranslateEngine,
    llm: LlmConfig,
    matched_glossary: Vec<(String, String)>,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
static DRAG: Mutex<Option<(POINT, POINT)>> = Mutex::new(None);
static STATUS_INFO_AT: Mutex<Option<Instant>> = Mutex::new(None);
static SHARED_TR: Mutex<Option<Translator>> = Mutex::new(None);
static WAKE_SIG: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
static TRANSLATE_JOB: (Mutex<Option<TranslateJob>>, Condvar) = (Mutex::new(None), Condvar::new());

static PAUSED: AtomicBool = AtomicBool::new(false);
static CLEAR_CACHE_REQ: AtomicBool = AtomicBool::new(false);
static RETRY_TRANSLATE: AtomicBool = AtomicBool::new(false);
static CAPTURE_EXCLUDES_OVERLAY: AtomicBool = AtomicBool::new(false);
static OVERLAY_USES_NOREDIR: AtomicBool = AtomicBool::new(false);
static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static SELECT: AtomicIsize = AtomicIsize::new(0);
static GEN: AtomicU64 = AtomicU64::new(0);
static TRAY: Mutex<Option<TrayPtr>> = Mutex::new(None);

thread_local! {
    static RENDERER: RefCell<OverlayRenderer> = RefCell::new(OverlayRenderer::new());
}

fn notify_workers() {
    let mut seq = WAKE_SIG.0.lock().unwrap();
    *seq = seq.wrapping_add(1);
    WAKE_SIG.1.notify_all();
}

struct TrayPtr(TrayIcon);
unsafe impl Send for TrayPtr {}

fn overlay() -> HWND {
    HWND(OVERLAY.load(Relaxed) as *mut _)
}

fn select_hwnd() -> HWND {
    HWND(SELECT.load(Relaxed) as *mut _)
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn current_config() -> Config {
    CONFIG.lock().unwrap().clone().unwrap_or_default()
}

fn update_config(f: impl FnOnce(&mut Config)) {
    let mut guard = CONFIG.lock().unwrap();
    let cfg = guard.get_or_insert_with(Config::default);
    f(cfg);
    cfg.save(&exe_dir());
}

fn set_items(items: Vec<Item>) {
    *STATUS_INFO_AT.lock().unwrap() = None;
    *ITEMS.lock().unwrap() = items;
    unsafe {
        let _ = PostMessageW(Some(overlay()), WM_ITEMS, WPARAM(0), LPARAM(0));
    }
}

/// Hiển thị dòng trạng thái ở mép trên vùng quét, hoặc giữa dưới màn hình.
fn set_status(s: &str, kind: ItemKind) {
    if s.is_empty() {
        return set_items(vec![]);
    }
    let cfg = current_config();
    let rect = match cfg.mode {
        CaptureMode::Region => match cfg.region {
            Some(r) => RECT {
                left: r.left,
                top: r.top,
                right: r.right.max(r.left + 420),
                bottom: r.top + STATUS_PX + 10,
            },
            None => default_status_rect(),
        },
        CaptureMode::FullScreen | CaptureMode::ActiveWindow => default_status_rect(),
    };
    *ITEMS.lock().unwrap() = vec![Item { rect, line_h: STATUS_PX, text: s.to_string(), kind }];
    *STATUS_INFO_AT.lock().unwrap() =
        if kind == ItemKind::StatusInfo { Some(Instant::now()) } else { None };
    unsafe {
        let _ = PostMessageW(Some(overlay()), WM_ITEMS, WPARAM(0), LPARAM(0));
    }
}

fn default_status_rect() -> RECT {
    unsafe {
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        RECT {
            left: (sw - 860) / 2,
            top: sh - 120,
            right: (sw + 860) / 2,
            bottom: sh - 120 + STATUS_PX + 10,
        }
    }
}

/// Hạ mức ưu tiên tiến trình để game luôn được Windows ưu tiên CPU (kết hợp ORT giới hạn 2 luồng không spin-wait).
unsafe fn configure_low_impact_scheduling() {
    let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        configure_low_impact_scheduling();

        // Chống mở 2 bản song song gây đụng phím tắt & file cache.
        let _instance_mutex = CreateMutexW(None, false, w!("Local\\TheHiddenOneVietHoa_SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            MessageBoxW(
                None,
                w!("The Hidden One - Việt hóa đang chạy rồi.\nNhấn F8 để chọn vùng dịch hoặc chuột phải biểu tượng ở khay hệ thống."),
                w!("The Hidden One - Việt hóa"),
                MB_OK | MB_ICONINFORMATION,
            );
            return Ok(());
        }

        let dir = exe_dir();
        let _font_handle = register_fonts(&dir);
        let cfg = Config::load(&dir);
        let start_mode = cfg.mode;
        let has_saved_region = cfg.region.is_some();
        let want_dcomp = cfg.render_backend == RenderBackend::DirectComposition && probe_dcomp_supported();
        OVERLAY_USES_NOREDIR.store(want_dcomp, Relaxed);
        *CONFIG.lock().unwrap() = Some(cfg);

        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let app_icon = LoadIconW(Some(inst), windows::core::PCWSTR(1 as *const u16)).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: inst,
            lpszClassName: w!("DichOverlay"),
            hIcon: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(select_proc),
            hInstance: inst,
            lpszClassName: w!("DichSelect"),
            hCursor: LoadCursorW(None, IDC_CROSS)?,
            ..Default::default()
        });

        let ex_style = if want_dcomp {
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        } else {
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        };
        let ov = CreateWindowExW(
            ex_style,
            w!("DichOverlay"),
            w!("The Hidden One - Việt hóa"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(inst),
            None,
        )?;
        OVERLAY.store(ov.0 as isize, Relaxed);
        *TRAY.lock().unwrap() = Some(TrayPtr(TrayIcon::new(ov)));

        let mut failed_keys = Vec::new();
        for (id, vk, label) in [
            (HK_FULLSCREEN, VK_F7, "F7"),
            (HK_SELECT, VK_F8, "F8"),
            (HK_PAUSE, VK_F9, "F9"),
            (HK_QUIT, VK_F10, "F10"),
        ] {
            if RegisterHotKey(Some(ov), id, HOT_KEY_MODIFIERS(0), vk.0 as u32).is_err() {
                failed_keys.push(label);
            }
        }
        if !failed_keys.is_empty() {
            set_status(
                &format!(
                    "Phím {} đang bị app khác chiếm · Dùng menu khay hệ thống hoặc tắt app chiếm phím",
                    failed_keys.join(", ")
                ),
                ItemKind::StatusError,
            );
        } else {
            let msg = match start_mode {
                CaptureMode::FullScreen => {
                    "Đang dịch toàn màn hình · F7 tắt khi combat · F8 chọn vùng · F9 tạm dừng"
                }
                CaptureMode::ActiveWindow => {
                    "Đang dịch theo cửa sổ game · F7 tắt khi combat · F8 chọn vùng"
                }
                CaptureMode::Region if has_saved_region => {
                    "Đã khôi phục vùng dịch cũ · F7 bật toàn màn hình · F8 chọn lại"
                }
                CaptureMode::Region => HINT,
            };
            set_status(msg, ItemKind::StatusInfo);
        }

        thread::spawn(ocr_worker);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

// ---------------- khung phủ & khay hệ thống ----------------

fn toggle_pause() {
    let p = !PAUSED.load(Relaxed);
    PAUSED.store(p, Relaxed);
    GEN.fetch_add(1, Relaxed);
    notify_workers();
    if p {
        set_status("Tạm dừng · Nhấn F9 để tiếp tục", ItemKind::StatusPaused);
    } else {
        let cfg = current_config();
        if cfg.mode == CaptureMode::Region && cfg.region.is_none() {
            set_status(HINT, ItemKind::StatusInfo);
        } else {
            set_status("", ItemKind::StatusInfo);
        }
    }
}

/// Bật / tắt nhanh chế độ tự dịch toàn màn hình bằng phím F7 để tránh lag khi vào combat.
fn toggle_fullscreen() {
    let cfg = current_config();
    let is_auto_active = !PAUSED.load(Relaxed)
        && matches!(cfg.mode, CaptureMode::FullScreen | CaptureMode::ActiveWindow);
    if is_auto_active {
        if cfg.region.is_some() {
            update_config(|c| c.mode = CaptureMode::Region);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
            set_status(
                "Đã tắt toàn màn hình -> dùng vùng chọn (nhẹ cho combat) · F7 bật lại",
                ItemKind::StatusInfo,
            );
        } else {
            PAUSED.store(true, Relaxed);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
            set_status(
                "Đã tắt dịch toàn màn hình (chống lag combat) · F7 bật lại",
                ItemKind::StatusPaused,
            );
        }
    } else {
        let target = cfg.preferred_auto_mode;
        update_config(|c| c.mode = target);
        PAUSED.store(false, Relaxed);
        GEN.fetch_add(1, Relaxed);
        notify_workers();
        set_status(
            "Đã bật dịch toàn màn hình · F7 tắt nhanh khi vào combat",
            ItemKind::StatusInfo,
        );
    }
}

fn switch_mode(mode: CaptureMode) {
    if mode == CaptureMode::Region && current_config().region.is_none() {
        unsafe {
            if SELECT.load(Relaxed) == 0 {
                open_select();
            }
        }
        return;
    }
    update_config(|c| {
        c.mode = mode;
        if matches!(mode, CaptureMode::FullScreen | CaptureMode::ActiveWindow) {
            c.preferred_auto_mode = mode;
        }
    });
    PAUSED.store(false, Relaxed);
    GEN.fetch_add(1, Relaxed);
    notify_workers();
    let msg = match mode {
        CaptureMode::FullScreen => "Chế độ: Toàn màn hình · F7 tắt khi combat",
        CaptureMode::ActiveWindow => "Chế độ: Theo cửa sổ game · F7 tắt khi combat",
        CaptureMode::Region => "Chế độ: Vùng tự chọn (nhẹ) · F7 bật lại toàn màn hình",
    };
    set_status(msg, ItemKind::StatusInfo);
}

unsafe fn handle_tray_command(h: HWND, cmd: u32) {
    let mut repaint = false;
    match cmd {
        ID_TOGGLE_FS => toggle_fullscreen(),
        ID_MODE_FULLSCREEN => switch_mode(CaptureMode::FullScreen),
        ID_MODE_ACTIVE_WIN => switch_mode(CaptureMode::ActiveWindow),
        ID_MODE_REGION => switch_mode(CaptureMode::Region),
        ID_OVERLAY_INLINE => {
            update_config(|c| c.overlay_mode = OverlayMode::Inline);
            repaint = true;
        }
        ID_OVERLAY_BAR => {
            update_config(|c| c.overlay_mode = OverlayMode::DetachedBar);
            repaint = true;
        }
        ID_CAP_AUTO => {
            update_config(|c| c.capture_backend = CaptureBackend::Auto);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_CAP_WGC => {
            update_config(|c| c.capture_backend = CaptureBackend::Wgc);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_CAP_DXGI => {
            update_config(|c| c.capture_backend = CaptureBackend::Dxgi);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_CAP_BITBLT => {
            update_config(|c| c.capture_backend = CaptureBackend::BitBlt);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_SELECT if SELECT.load(Relaxed) == 0 => open_select(),
        ID_PAUSE => toggle_pause(),
        ID_THEME_INK_GOLD => {
            update_config(|c| c.theme = Theme::InkGold);
            repaint = true;
        }
        ID_THEME_DARK_MIN => {
            update_config(|c| c.theme = Theme::DarkMinimal);
            repaint = true;
        }
        ID_THEME_SOLID_DARK => {
            update_config(|c| c.theme = Theme::SolidDark);
            repaint = true;
        }
        ID_OPACITY_72 => {
            update_config(|c| c.opacity = 200);
            repaint = true;
        }
        ID_OPACITY_88 => {
            update_config(|c| c.opacity = 230);
            repaint = true;
        }
        ID_OPACITY_97 => {
            update_config(|c| c.opacity = 255);
            repaint = true;
        }
        ID_FONT_BVP => {
            update_config(|c| c.font = FontChoice::BeVietnamPro);
            repaint = true;
        }
        ID_FONT_SEGOE => {
            update_config(|c| c.font = FontChoice::SegoeUI);
            repaint = true;
        }
        ID_FONT_TAHOMA => {
            update_config(|c| c.font = FontChoice::Tahoma);
            repaint = true;
        }
        ID_FONT_ARIAL => {
            update_config(|c| c.font = FontChoice::Arial);
            repaint = true;
        }
        ID_SCALE_SMALL => {
            update_config(|c| c.font_scale = 0.85);
            repaint = true;
        }
        ID_SCALE_MED => {
            update_config(|c| c.font_scale = 1.0);
            repaint = true;
        }
        ID_SCALE_LARGE => {
            update_config(|c| c.font_scale = 1.18);
            repaint = true;
        }
        ID_ENG_AUTO => {
            update_config(|c| c.engine = TranslateEngine::Auto);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_ENG_GOOGLE => {
            update_config(|c| c.engine = TranslateEngine::GoogleOnly);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_ENG_MYMEMORY => {
            update_config(|c| c.engine = TranslateEngine::MyMemoryOnly);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_ENG_LLM => {
            update_config(|c| c.engine = TranslateEngine::LlmApi);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_OPEN_GLOSS => open_file_in_shell(&exe_dir().join("thuat_ngu.txt")),
        ID_OPEN_CONFIG => {
            let p = exe_dir().join(config::CONFIG_FILE);
            if !p.exists() {
                current_config().save(&exe_dir());
            }
            open_file_in_shell(&p);
        }
        ID_CLEAR_CACHE => {
            CLEAR_CACHE_REQ.store(true, Relaxed);
            GEN.fetch_add(1, Relaxed);
            notify_workers();
        }
        ID_QUIT => PostQuitMessage(0),
        _ => {}
    }
    if repaint {
        let _ = PostMessageW(Some(h), WM_ITEMS, WPARAM(0), LPARAM(0));
    }
}

extern "system" fn overlay_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_ITEMS => {
                let items = ITEMS.lock().unwrap().clone();
                let cfg = current_config();
                let noredir = OVERLAY_USES_NOREDIR.load(Relaxed);
                let cap_excl = CAPTURE_EXCLUDES_OVERLAY.load(Relaxed);
                RENDERER.with(|r| r.borrow_mut().paint(h, &items, &cfg, noredir, cap_excl));
                LRESULT(0)
            }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_FULLSCREEN => toggle_fullscreen(),
                    HK_SELECT if SELECT.load(Relaxed) == 0 => open_select(),
                    HK_PAUSE => toggle_pause(),
                    HK_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY => {
                let ev = (lp.0 as u32) & 0xFFFF;
                if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    show_context_menu(h, PAUSED.load(Relaxed), &current_config());
                } else if ev == WM_LBUTTONDBLCLK && SELECT.load(Relaxed) == 0 {
                    open_select();
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd = (wp.0 & 0xFFFF) as u32;
                handle_tray_command(h, cmd);
                LRESULT(0)
            }
            WM_DESTROY => {
                for id in [HK_FULLSCREEN, HK_SELECT, HK_PAUSE, HK_QUIT] {
                    let _ = UnregisterHotKey(Some(h), id);
                }
                if let Some(mut tray) = TRAY.lock().unwrap().take() {
                    tray.0.remove();
                }
                RENDERER.with(|r| {
                    *r.borrow_mut() = OverlayRenderer::new();
                });
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }
}

// ---------------- chọn vùng (chống nhấp nháy) ----------------

unsafe fn open_select() {
    let Ok(inst) = GetModuleHandleW(None) else { return };
    let v = virtual_screen_rect();
    if let Ok(s) = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("DichSelect"),
        w!(""),
        WS_POPUP | WS_VISIBLE,
        v.left,
        v.top,
        v.right - v.left,
        v.bottom - v.top,
        None,
        None,
        Some(inst.into()),
        None,
    ) {
        SELECT.store(s.0 as isize, Relaxed);
        let _ = SetLayeredWindowAttributes(s, COLORREF(0), 145, LWA_ALPHA);
        let _ = SetWindowDisplayAffinity(s, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetForegroundWindow(s);
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

extern "system" fn select_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_ERASEBKGND => LRESULT(1),
            WM_LBUTTONDOWN => {
                let p = cursor();
                *DRAG.lock().unwrap() = Some((p, p));
                SetCapture(h);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(d) = DRAG.lock().unwrap().as_mut() {
                    d.1 = cursor();
                    let _ = InvalidateRect(Some(h), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let drag = DRAG.lock().unwrap().take();
                let _ = ReleaseCapture();
                if let Some((a, b)) = drag {
                    let r = RECT {
                        left: a.x.min(b.x),
                        top: a.y.min(b.y),
                        right: a.x.max(b.x),
                        bottom: a.y.max(b.y),
                    };
                    if is_region_valid_in(r, virtual_screen_rect()) {
                        update_config(|c| {
                            c.region = Some(r);
                            c.mode = CaptureMode::Region;
                        });
                        PAUSED.store(false, Relaxed);
                        GEN.fetch_add(1, Relaxed);
                        notify_workers();
                        set_status("", ItemKind::StatusInfo);
                    }
                }
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                DRAG.lock().unwrap().take();
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if DRAG.lock().unwrap().take().is_some() {
                    let _ = InvalidateRect(Some(h), None, false);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                SELECT.store(0, Relaxed);
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                DRAG.lock().unwrap().take();
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(h, &mut ps);
                let (mut rc, mut wr) = (RECT::default(), RECT::default());
                let _ = GetClientRect(h, &mut rc);
                let _ = GetWindowRect(h, &mut wr);
                let (w, ht) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));

                // Vẽ ra bộ đệm kép (memDC) để kéo chuột mượt hoàn toàn, không chớp đen.
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w, ht);
                let old_bmp = SelectObject(mem, bmp.into());

                let bg_brush = CreateSolidBrush(COLORREF(0x0014_100E));
                FillRect(mem, &rc, bg_brush);
                let _ = DeleteObject(bg_brush.into());

                // Vẽ mờ khung vùng chọn cũ (nếu có) để dễ căn chỉnh lại
                if let Some(prev) = current_config().region {
                    let pr = RECT {
                        left: prev.left - wr.left,
                        top: prev.top - wr.top,
                        right: prev.right - wr.left,
                        bottom: prev.bottom - wr.top,
                    };
                    let dim_gold = CreateSolidBrush(COLORREF(0x0045_5570));
                    FrameRect(mem, &pr, dim_gold);
                    let _ = DeleteObject(dim_gold.into());
                }

                // Thanh hướng dẫn trên đỉnh màn hình chính
                let cfg = current_config();
                let banner_font = render::make_font(18, &cfg.font, true);
                let old_font = SelectObject(mem, banner_font.into());
                SetBkMode(mem, TRANSPARENT);
                SetTextColor(mem, COLORREF(0x00EC_F4F7));
                let mut guide_rc = RECT { left: 0, top: 24, right: w, bottom: 56 };
                let mut guide: Vec<u16> =
                    "Kéo chuột chọn vùng chữ cần dịch · Chuột phải hoặc Esc để hủy"
                        .encode_utf16()
                        .collect();
                DrawTextW(mem, &mut guide, &mut guide_rc, DT_CENTER | DT_SINGLELINE | DT_NOPREFIX);

                // Vẽ vùng đang kéo: viền vàng kim 2px + nhãn kích thước W × H px
                if let Some((a, b)) = *DRAG.lock().unwrap() {
                    let sel = RECT {
                        left: a.x.min(b.x) - wr.left,
                        top: a.y.min(b.y) - wr.top,
                        right: a.x.max(b.x) - wr.left,
                        bottom: a.y.max(b.y) - wr.top,
                    };
                    let sw = (sel.right - sel.left).max(0);
                    let sh = (sel.bottom - sel.top).max(0);
                    let gold = CreateSolidBrush(COLORREF(0x006A_AFD4));
                    let mut border = sel;
                    for _ in 0..2 {
                        FrameRect(mem, &border, gold);
                        border = RECT {
                            left: border.left - 1,
                            top: border.top - 1,
                            right: border.right + 1,
                            bottom: border.bottom + 1,
                        };
                    }
                    let _ = DeleteObject(gold.into());

                    if sw > 20 && sh > 16 {
                        let badge_text = format!(" {sw} × {sh} px ");
                        let mut badge_u16: Vec<u16> = badge_text.encode_utf16().collect();
                        let mut brc = RECT {
                            left: sel.left,
                            top: (sel.top - 26).max(4),
                            right: sel.left + 200,
                            bottom: (sel.top - 4).max(26),
                        };
                        DrawTextW(mem, &mut badge_u16, &mut brc, DT_CALCRECT | DT_SINGLELINE);
                        let badge_bg = CreateSolidBrush(COLORREF(0x0016_120E));
                        FillRect(mem, &brc, badge_bg);
                        let _ = DeleteObject(badge_bg.into());
                        SetTextColor(mem, COLORREF(0x006A_AFD4));
                        DrawTextW(mem, &mut badge_u16, &mut brc, DT_LEFT | DT_SINGLELINE);
                    }
                }

                SelectObject(mem, old_font);
                let _ = DeleteObject(banner_font.into());

                let _ = BitBlt(hdc, 0, 0, w, ht, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }
}

// ---------------- luồng chụp + OCR + dịch ----------------

fn same_items_rendered(a: &[Item], b: &[Item]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.kind == y.kind
                && x.text == y.text
                && (x.rect.left - y.rect.left).abs() <= 4
                && (x.rect.top - y.rect.top).abs() <= 4
                && (x.rect.right - y.rect.right).abs() <= 4
                && (x.rect.bottom - y.rect.bottom).abs() <= 4
        })
}

fn make_translation_items(
    paras: &[ocr::Para],
    vi: Vec<Option<String>>,
    frame_rect: RECT,
) -> Vec<Item> {
    paras
        .iter()
        .zip(vi)
        .filter_map(|(p, v)| {
            v.map(|text| Item {
                rect: RECT {
                    left: frame_rect.left + p.l as i32,
                    top: frame_rect.top + p.t as i32,
                    right: frame_rect.left + p.r.ceil() as i32,
                    bottom: frame_rect.top + p.b.ceil() as i32,
                },
                line_h: p.h as i32,
                text,
                kind: ItemKind::Translation,
            })
        })
        .collect()
}

fn translate_worker() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut net = NetTranslateClient::new();
    loop {
        let job = {
            let (lock, cv) = &TRANSLATE_JOB;
            let mut guard = lock.lock().unwrap();
            while guard.is_none() {
                guard = cv.wait(guard).unwrap();
            }
            guard.take().unwrap()
        };

        if job.gen != GEN.load(Relaxed) || PAUSED.load(Relaxed) {
            continue;
        }

        let keys: Vec<String> = job.misses.iter().map(|m| m.key.clone()).collect();
        let (done, ferr) =
            net.fetch_all(&keys, job.engine, &job.llm, &job.matched_glossary);
        let err_msg = ferr.unwrap_or_default();

        if job.gen != GEN.load(Relaxed) || PAUSED.load(Relaxed) {
            continue;
        }

        let (vi_vec, ok) = {
            let mut guard = SHARED_TR.lock().unwrap();
            let Some(tr) = guard.as_mut() else { continue };
            tr.store_batch(&done);
            tr.apply_resolved(&job.plan, &err_msg)
        };

        if job.gen != GEN.load(Relaxed) || PAUSED.load(Relaxed) {
            continue;
        }
        if !ok {
            RETRY_TRANSLATE.store(true, Relaxed);
        }

        let opts: Vec<Option<String>> = vi_vec.into_iter().map(Some).collect();
        let new_items = make_translation_items(&job.paras, opts, job.frame_rect);
        set_items(new_items);
    }
}

fn ocr_worker() {
    let dir = exe_dir();
    let mut engine = match make_engine(&dir) {
        Ok(e) => e,
        Err(e) => {
            set_status(&format!("Không khởi động được OCR: {e}"), ItemKind::StatusError);
            return;
        }
    };
    {
        let cfg = current_config();
        let mut tr = Translator::new(&dir, cfg.engine);
        tr.llm = LlmConfig {
            url: cfg.llm_url.clone(),
            model: cfg.llm_model.clone(),
            api_key: cfg.effective_llm_api_key(),
        };
        *SHARED_TR.lock().unwrap() = Some(tr);
    }
    thread::spawn(translate_worker);

    // Chỉ hạ ưu tiên luồng sau khi đã nạp xong model để lúc khởi động nhanh nhất.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }

    let mut capturer = ScreenCapturer::new();
    let mut line_cache = LineRecCache::new();
    let mut tracker = TileGridTracker::new();
    let (mut prev, mut last_ocr, mut last_at, mut gen) = (0u64, 0u64, Instant::now(), u64::MAX);
    let (mut last_text, mut last_pos, mut last_para_cnt, mut retry_at) =
        (String::new(), String::new(), 0usize, None::<Instant>);
    let mut last_rendered: Vec<Item> = Vec::new();
    let mut empty_streak: u8 = 0;
    let mut motion_streak: u32 = 0;
    let mut first_tick = true;

    loop {
        let cfg = current_config();
        let is_full = matches!(cfg.mode, CaptureMode::FullScreen | CaptureMode::ActiveWindow);
        let sleep_dur = if !is_full {
            POLL_REGION
        } else if motion_streak >= 3 {
            POLL_FULL_COMBAT
        } else {
            POLL_FULL_IDLE
        };
        if !first_tick {
            let guard = WAKE_SIG.0.lock().unwrap();
            let _ = WAKE_SIG.1.wait_timeout(guard, sleep_dur);
        }
        first_tick = false;

        if CLEAR_CACHE_REQ.swap(false, Relaxed) {
            if let Some(tr) = SHARED_TR.lock().unwrap().as_mut() {
                tr.clear_cache();
            }
            line_cache.clear();
            tracker.invalidate();
        }
        if RETRY_TRANSLATE.swap(false, Relaxed) {
            retry_at = Some(Instant::now() + RETRY);
        }

        let cfg = current_config();
        let gloss_reloaded = {
            let mut guard = SHARED_TR.lock().unwrap();
            if let Some(tr) = guard.as_mut() {
                tr.engine = cfg.engine;
                tr.llm = LlmConfig {
                    url: cfg.llm_url.clone(),
                    model: cfg.llm_model.clone(),
                    api_key: cfg.effective_llm_api_key(),
                };
                if !PAUSED.load(Relaxed) {
                    tr.reload_glossary()
                } else {
                    false
                }
            } else {
                false
            }
        };

        let g = GEN.load(Relaxed);
        if g != gen || gloss_reloaded {
            if g != gen {
                line_cache.clear();
                tracker.invalidate();
                last_rendered.clear();
            }
            (gen, last_ocr, retry_at, empty_streak, motion_streak, last_para_cnt) =
                (g, 0, None, 0, 0, 0);
            last_text.clear();
            last_pos.clear();
        }
        if PAUSED.load(Relaxed) {
            capturer.release_buffers();
            tracker.invalidate();
            continue;
        }

        if last_text.is_empty() {
            let expired = STATUS_INFO_AT
                .lock()
                .unwrap()
                .is_some_and(|at| at.elapsed() >= TOAST_TTL);
            if expired {
                last_rendered.clear();
                set_items(vec![]);
            }
        }

        let (target_rect, target_hwnd, is_full_mode) = match cfg.mode {
            CaptureMode::FullScreen => {
                let mr = foreground_monitor_rect(overlay(), select_hwnd());
                let hw = foreground_capture_hwnd(overlay(), select_hwnd(), mr);
                (Some(mr), hw, true)
            }
            CaptureMode::ActiveWindow => {
                match foreground_window_bounds(overlay(), select_hwnd()) {
                    Some((hw, wr)) => (Some(wr), Some(hw), true),
                    None => (None, None, true),
                }
            }
            CaptureMode::Region => (cfg.region, None, false),
        };
        let Some(r) = target_rect else { continue };
        let Ok(cap) = capturer.capture_target(cfg.capture_backend, r, target_hwnd) else { continue };
        CAPTURE_EXCLUDES_OVERLAY.store(cap.excludes_overlay_natively, Relaxed);

        let stride = if is_full_mode { 8 } else { 1 };
        let (hsh, stable) = if cap.unchanged {
            motion_streak = 0;
            (prev, true)
        } else {
            let h = hash_frame_strided(cap.pixels, stride);
            let st = h == prev;
            prev = h;
            if st {
                motion_streak = 0;
            } else {
                motion_streak = motion_streak.saturating_add(1);
            }
            (h, st)
        };

        let force_after = if is_full_mode { FORCE_FULL_COMBAT } else { FORCE_REGION };
        let retry = retry_at.is_some_and(|t| Instant::now() >= t);
        if (hsh == last_ocr && !retry) || !(stable || last_at.elapsed() >= force_after) {
            continue;
        }
        (last_ocr, last_at, retry_at) = (hsh, Instant::now(), None);

        let opts = if is_full_mode { OcrOpts::fullscreen() } else { OcrOpts::region() };
        let paras = match ocr_with_tiles(
            &mut engine,
            cap.pixels,
            cap.w,
            cap.h,
            opts,
            &mut line_cache,
            &mut tracker,
            is_full_mode,
        ) {
            Ok(p) => p,
            Err(e) => {
                retry_at = Some(Instant::now() + RETRY);
                last_rendered.clear();
                set_status(&format!("Lỗi OCR: {e}"), ItemKind::StatusError);
                continue;
            }
        };

        let paras: Vec<_> = paras.into_iter().filter(|p| p.text.chars().any(is_cjk)).collect();
        if paras.is_empty() && !last_text.is_empty() && !stable {
            empty_streak = empty_streak.saturating_add(1);
            if empty_streak < 2 {
                continue;
            }
        }
        empty_streak = 0;

        let text = paras.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("|");
        let pos: String = paras
            .iter()
            .map(|p| {
                format!(
                    "{},{},{},{};",
                    p.l as i32 / 16,
                    p.t as i32 / 16,
                    p.r as i32 / 16,
                    p.b as i32 / 16
                )
            })
            .collect();

        let same = text == last_text && pos == last_pos;
        // Chỉ lọc nhiễu nhẹ khi cùng số lượng cụm chữ; không bao giờ chặn phụ đề mới xuất hiện.
        let noisy = !stable
            && !last_text.is_empty()
            && !text.is_empty()
            && paras.len() == last_para_cnt
            && text.chars().count() >= 4
            && lev(&text, &last_text) <= 2;
        if same || noisy {
            continue;
        }

        if paras.is_empty() {
            last_text.clear();
            last_pos.clear();
            last_para_cnt = 0;
            if !last_rendered.is_empty() {
                last_rendered.clear();
                set_items(vec![]);
            }
            continue;
        }

        let texts: Vec<String> = paras.iter().map(|p| p.text.clone()).collect();
        let resolved = {
            let guard = SHARED_TR.lock().unwrap();
            let Some(tr) = guard.as_ref() else { continue };
            tr.resolve_local(&texts)
        };
        if GEN.load(Relaxed) != gen || PAUSED.load(Relaxed) {
            continue;
        }

        last_text = text;
        last_pos = pos;
        last_para_cnt = paras.len();

        let immediate_items = make_translation_items(&paras, resolved.items, r);
        if resolved.misses.is_empty() {
            if !same_items_rendered(&last_rendered, &immediate_items) {
                last_rendered = immediate_items.clone();
                set_items(immediate_items);
            }
        } else {
            if !immediate_items.is_empty() && !same_items_rendered(&last_rendered, &immediate_items) {
                last_rendered = immediate_items.clone();
                set_items(immediate_items);
            }
            let api_key = cfg.effective_llm_api_key();
            let job = TranslateJob {
                gen,
                frame_rect: r,
                paras,
                plan: resolved.plan,
                misses: resolved.misses,
                engine: cfg.engine,
                llm: LlmConfig {
                    url: cfg.llm_url,
                    model: cfg.llm_model,
                    api_key,
                },
                matched_glossary: resolved.matched_glossary,
            };
            let (lock, cv) = &TRANSLATE_JOB;
            *lock.lock().unwrap() = Some(job);
            cv.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::tonemap_fp16_to_bgra8;
    use crate::glossary::{
        lookup_exact, needs_translation, parse_glossary, postprocess_vi, protect, restore, token,
    };
    use crate::ocr::{
        clean, crop_bgra_to_rgb, ctc_decode_slice, hash_bgra_crop, join_lines, join_paras,
        rec_width_bucket, scaled_dims, truncate_prioritizing_subtitles, Para, TileDiff,
    };
    use crate::render::{
        compose_cards, compose_texts, fit, layout_detached_bar, make_font, resolve_overlaps,
        FontCache, Laid, MIN_PX,
    };
    use crate::translate::{
        build_http_agent, chunks, google_clients5_post, load_cache, mymemory_translate,
        normalize_llm_endpoint, parse_llm_translations, sanitize_tsv, split_translate, BATCH_CHARS,
    };
    use std::fs;

    struct TestBlk {
        text: String,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    }

    fn group(blocks: Vec<TestBlk>) -> Vec<Para> {
        join_paras(join_lines(
            blocks
                .into_iter()
                .map(|b| Para {
                    l: b.x,
                    t: b.y,
                    r: b.x + b.width,
                    b: b.y + b.height,
                    h: b.height,
                    text: clean(&b.text),
                })
                .collect(),
        ))
    }

    #[test]
    fn glossary_and_postprocess() {
        let g = parse_glossary(
            "# ghi chú\n\
             开始游戏==Bắt đầu trò chơi\n\
             设置==Cài đặt\n\
             张楚岚=Trương Sở Lam\n\
             张楚=SAI\n\
             金光咒=Kim Quang Chú\n\
             A=SAI\n\
             ZX=SAI\n",
        );
        assert_eq!(lookup_exact("开始游戏", &g).as_deref(), Some("Bắt đầu trò chơi"));
        assert_eq!(lookup_exact("设置：", &g).as_deref(), Some("Cài đặt"));
        assert_eq!(g.inline[0].0, "张楚岚");

        // Hai thuật ngữ ghép sát nhau phải có khoảng trắng tách mã để Google/Edge không dính chữ.
        let (p, vals) = protect("张楚岚金光咒", &g.inline);
        assert_eq!(p, "ZX0X ZX1X");
        assert!(!needs_translation(&p));
        // Khôi phục không phân biệt hoa/thường & xử lý khoảng trắng lạc.
        assert_eq!(restore("zx0x zx1x", &vals), "Trương Sở Lam Kim Quang Chú");
        assert_eq!(restore("ZX 0X và zx1x", &vals), "Trương Sở Lam và Kim Quang Chú");

        // 30 mã giữ chỗ không đè tiền tố của nhau (`ZX0X` vs `ZX26X`).
        let many: Vec<String> = (0..30).map(|i| format!("T{i}")).collect();
        assert_eq!(restore(&format!("{} {}", token(0), token(26)), &many), "T0 T26");

        // Hậu xử lý tiếng Việt: dấu câu, khoảng trắng thừa, viết hoa đầu câu.
        assert_eq!(
            postprocess_vi("  chị Bảo Nhi ： nhanh lên ， đừng đứng đó nữa 。 "),
            "Chị Bảo Nhi: nhanh lên, đừng đứng đó nữa."
        );
        assert_eq!(postprocess_vi("（ đây là gì ）……"), "(Đây là gì)...");
    }

    #[test]
    fn ocr_clean_and_grouping() {
        assert_eq!(clean("你 小子 是 谁"), "你小子是谁");
        assert_eq!(clean("HP 100"), "HP 100");
        assert_eq!(clean("按 Left Shift 闪避"), "按Left Shift闪避");
        assert_eq!(lev("张楚岚来了", "张楚岚来了"), 0);
        assert_eq!(lev("张楚岚来了", "张楚风来了"), 1);

        // Số liệu đo thật từ PP-OCRv5.
        let p = group(vec![
            blk("你的炁又乱了。", 203., 33., 276., 57.),
            blk("张楚岚，", 30., 28., 191., 66.),
            blk("快走吧，宝儿姐在等你", 31., 80., 449., 64.),
            blk("开始游戏", 31., 177., 188., 60.),
            blk("退出游戏", 562., 177., 188., 60.),
            blk("设置", 31., 246., 102., 60.),
        ]);
        let t: Vec<&str> = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t, ["张楚岚，你的炁又乱了。快走吧，宝儿姐在等你", "开始游戏", "退出游戏", "设置"]);
        assert_eq!((p[0].l, p[0].t, p[0].r, p[0].b), (30., 28., 480., 144.));

        // Số to đứng xen giữa 2 chữ nhỏ cùng hàng (khoảng cách < 1.5*h): 2 chữ nhỏ vẫn nối đúng hàng, số to đứng riêng.
        let p = group(vec![
            blk("连击", 20., 30., 50., 28.),
            blk("9", 74., 0., 26., 88.),
            blk("次", 104., 30., 30., 28.),
        ]);
        let t: Vec<&str> = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t.len(), 2);
        assert!(t.contains(&"连击次") && t.contains(&"9"));
    }

    fn blk(text: &str, x: f32, y: f32, width: f32, height: f32) -> TestBlk {
        TestBlk { text: text.into(), x, y, width, height }
    }

    #[test]
    fn config_and_cache() {
        // Mặc định khi mở lần đầu là FullScreen; nếu có `region=` cũ mà không ghi `mode=` thì giữ Region.
        let fresh = Config::parse("");
        assert_eq!(fresh.mode, CaptureMode::FullScreen);
        let legacy = Config::parse("region=10,20,300,200\n");
        assert_eq!(legacy.mode, CaptureMode::Region);

        let mut cfg = Config::default();
        cfg.mode = CaptureMode::ActiveWindow;
        cfg.preferred_auto_mode = CaptureMode::ActiveWindow;
        cfg.region = Some(RECT { left: 100, top: 800, right: 1800, bottom: 1020 });
        cfg.theme = Theme::DarkMinimal;
        cfg.opacity = 185;
        cfg.font = FontChoice::SegoeUI;
        cfg.font_scale = 1.18;
        cfg.engine = TranslateEngine::MyMemoryOnly;

        let parsed = Config::parse(&cfg.serialize());
        assert_eq!(parsed.mode, CaptureMode::ActiveWindow);
        assert_eq!(parsed.preferred_auto_mode, CaptureMode::ActiveWindow);
        assert_eq!(parsed.theme, Theme::DarkMinimal);
        assert_eq!(parsed.opacity, 185);
        assert_eq!(parsed.font, FontChoice::SegoeUI);
        assert!((parsed.font_scale - 1.18).abs() < 0.01);
        assert_eq!(parsed.engine, TranslateEngine::MyMemoryOnly);
        let r = parsed.region.unwrap();
        assert_eq!((r.left, r.top, r.right, r.bottom), (100, 800, 1800, 1020));

        // Kiểm thử thu nhỏ kích thước ảnh toàn màn hình & băm strided
        let (sw, sh, sc) = scaled_dims(1920, 1080, 640);
        assert_eq!((sw, sh), (640, 360));
        assert!((sc - 1.0 / 3.0).abs() < 0.01);

        let (sw2, sh2, sc2) = scaled_dims(800, 90, 960);
        assert_eq!((sw2, sh2), (800, 90));
        assert_eq!(sc2, 1.0);

        // Kiểm thử giải mã CTC trực tiếp không sao chép
        let keys = vec!["张".into(), "楚".into(), "岚".into()];
        let probs = vec![
            0.1, 0.9, 0.0, 0.0, // t=0 -> 张 (idx 1)
            0.1, 0.85, 0.0, 0.0, // t=1 -> lặp idx 1 (gộp)
            0.95, 0.0, 0.0, 0.0, // t=2 -> blank (idx 0)
            0.05, 0.0, 0.8, 0.0, // t=3 -> 楚 (idx 2)
            0.05, 0.0, 0.0, 0.9, // t=4 -> 岚 (idx 3)
        ];
        let (decoded, dscore) = ctc_decode_slice(&probs, 5, 4, &keys);
        assert_eq!(decoded, "张楚岚");
        assert!((dscore - (0.9 + 0.8 + 0.9) / 3.0).abs() < 0.001);

        let mut f1 = vec![0u8; 64 * 4];
        let h1 = hash_frame_strided(&f1, 8);
        f1[0] = 255;
        let h2 = hash_frame_strided(&f1, 8);
        assert_ne!(h1, h2);

        // Kiểm thử crop BGRA -> RGB & hash crop
        let mut frame = vec![0u8; 10 * 10 * 4];
        // Pixel (2, 3) = BGRA(10, 20, 30, 255) -> RGB(30, 20, 10)
        let idx = (3 * 10 + 2) * 4;
        frame[idx] = 10;
        frame[idx + 1] = 20;
        frame[idx + 2] = 30;
        frame[idx + 3] = 255;
        let (crop_rgb, cw, ch) = crop_bgra_to_rgb(&frame, 10, 10, 1, 2, 4, 5);
        assert_eq!((cw, ch), (3, 3));
        // Pixel (2, 3) nằm ở vị trí (1, 1) trong crop
        assert_eq!(&crop_rgb[(1 * 3 + 1) * 3..(1 * 3 + 1) * 3 + 3], &[30, 20, 10]);
        let ch1 = hash_bgra_crop(&frame, 10, 10, 1, 2, 4, 5);
        frame[idx + 2] = 99;
        let ch2 = hash_bgra_crop(&frame, 10, 10, 1, 2, 4, 5);
        assert_ne!(ch1, ch2);

        // Kiểm thử LineRecCache LRU hit/miss và giới hạn kích thước
        let mut lc = LineRecCache::new();
        lc.insert(10, 20, 100, 48, 0x1234, "张楚岚".into(), 0.95);
        assert_eq!(lc.get(10, 20, 100, 48, 0x1234).map(|x| x.0), Some("张楚岚".to_string()));
        for i in 0..600 {
            lc.insert(i * 16, 0, i * 16 + 20, 20, i as u64, "x".into(), 0.9);
        }
        assert!(lc.len() <= 512 && lc.len() >= 384);

        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!is_region_valid_in(RECT { left: 2500, top: 100, right: 2900, bottom: 300 }, mon));
        assert!(is_region_valid_in(RECT { left: -500, top: 100, right: -100, bottom: 300 }, RECT { left: -1920, top: 0, right: 1920, bottom: 1080 }));

        // Cache sanitization
        assert_eq!(sanitize_tsv("a\tb\r\nc "), "a b  c");
        let tmp = std::env::temp_dir().join("dichgame_test_cache");
        let _ = fs::create_dir_all(&tmp);
        let mut tr = Translator::new(&tmp, TranslateEngine::Auto);
        tr.clear_cache();
        tr.store("k1\tline\n2", "v1\r\n");
        tr.store("empty_val", "   ");
        let loaded = load_cache(&tmp.join("cache.tsv"));
        assert_eq!(loaded.get("k1 line 2").map(String::as_str), Some("v1"));
        assert!(!loaded.contains_key("empty_val"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn batching_and_chunks() {
        assert!(BATCH_CHARS >= 800);
        let b: Vec<String> = ["一", "二", "三", "四", "五"].map(String::from).to_vec();
        let vi = |d: &[(String, String)]| d.iter().map(|(s, v)| format!("{s}={v}")).collect::<Vec<_>>();
        let mut calls = 0;
        let mut done = vec![];
        split_translate(&b, &mut done, &mut |q: &str| {
            calls += 1;
            let mut l: Vec<String> = q.split('\n').map(|s| format!("v{s}")).collect();
            if l.len() > 2 {
                let x = l.remove(1);
                l[0] += &x;
            }
            Ok(l.join("\n"))
        })
        .unwrap();
        assert_eq!(vi(&done), ["一=v一", "二=v二", "三=v三", "四=v四", "五=v五"]);
        assert_eq!(calls, 5);

        let c = chunks(&["一二三".into(), "四五".into(), "六".into()], 5);
        assert_eq!(c, vec![vec!["一二三".to_string()], vec!["四五".into(), "六".into()]]);
    }

    #[test]
    fn layout_and_render_invariants() {
        let _h = register_fonts(&PathBuf::from("."));
        let cfg = Config::default();
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        unsafe {
            let hdc = GetDC(None);

            // Kiểm tra font nhúng Be Vietnam Pro thực sự nhận diện trong Windows GDI
            let f = make_font(24, &FontChoice::BeVietnamPro, false);
            let old = SelectObject(hdc, f.into());
            let mut face = [0u16; 64];
            let n = GetTextFaceW(hdc, Some(&mut face)) as usize;
            let loaded_name = String::from_utf16_lossy(&face[..n.saturating_sub(1)]);
            SelectObject(hdc, old);
            let _ = DeleteObject(f.into());
            assert!(
                loaded_name.contains("Be Vietnam Pro"),
                "Font nhúng chưa nạp vào GDI, nhận được: {loaded_name}"
            );

            // 1. Nút ngắn không bị phình 120px một cách vô lý
            let btn = fit(
                hdc,
                &Item {
                    rect: RECT { left: 500, top: 900, right: 540, bottom: 932 },
                    line_h: 28,
                    text: "Hủy".into(),
                    kind: ItemKind::Translation,
                },
                &cfg,
                mon,
            );
            assert!(btn.boxr.right - btn.boxr.left < 100, "nút 'Hủy' phải gọn: {:?}", btn.boxr);

            // 2. Kẹp biên màn hình
            let edge = fit(
                hdc,
                &Item {
                    rect: RECT { left: 1850, top: 1040, right: 1915, bottom: 1075 },
                    line_h: 28,
                    text: "Xác nhận cài đặt".into(),
                    kind: ItemKind::Translation,
                },
                &cfg,
                mon,
            );
            assert!(edge.boxr.right <= 1916 && edge.boxr.bottom <= 1076);

            // 3. Đoạn dài -> tự co cỡ chữ, căn trái nếu >3 dòng
            let long = fit(
                hdc,
                &Item {
                    rect: RECT { left: 200, top: 300, right: 480, bottom: 380 },
                    line_h: 28,
                    text: "Vương Dã: Lần La Thiên Đại Tiếu này tôi thật sự không muốn đi chút nào nữa, để Trương Sở Lam đi một mình đi, dù sao cậu ta cũng quen rồi.".into(),
                    kind: ItemKind::Translation,
                },
                &cfg,
                mon,
            );
            assert!(long.px >= MIN_PX);

            ReleaseDC(None, hdc);

            // 4. Tránh đè khung khi dịch menu dọc sát nhau
            let mut stacked = vec![
                Laid {
                    boxr: RECT { left: 100, top: 100, right: 260, bottom: 145 },
                    px: 20,
                    text_h: 24,
                    align_left: false,
                    kind: ItemKind::Translation,
                    text: vec![],
                },
                Laid {
                    boxr: RECT { left: 100, top: 138, right: 260, bottom: 180 },
                    px: 20,
                    text_h: 24,
                    align_left: false,
                    kind: ItemKind::Translation,
                    text: vec![],
                },
            ];
            resolve_overlaps(&mut stacked, mon);
            assert!(stacked[1].boxr.top >= stacked[0].boxr.bottom);

            // 5. Premultiplied BGRA invariant (B, G, R <= A cho mọi pixel)
            let mut buf = vec![0u8; 220 * 80 * 4];
            let cards = vec![Laid {
                boxr: RECT { left: 10, top: 10, right: 210, bottom: 70 },
                px: 20,
                text_h: 24,
                align_left: false,
                kind: ItemKind::Translation,
                text: vec![],
            }];
            compose_cards(&mut buf, 220, 80, 0, 0, &cards, &cfg);
            for p in buf.chunks_exact(4) {
                let (b, g, r, a) = (p[0], p[1], p[2], p[3]);
                assert!(b <= a && g <= a && r <= a, "Sai premultiplied BGRA: {:?}", p);
            }
        }
    }

    #[test]
    fn ac_leftmost_longest_and_matched_terms() {
        let g = parse_glossary(
            "异人=Dị nhân\n\
             异人之下=The Hidden One\n\
             金光=SAI\n\
             金光咒=Kim Quang Chú\n\
             张三=Trương Tam\n",
        );
        // Phải chọn `异人之下` thay vì `异人`, `金光咒` thay vì `金光`, và tái sử dụng token nếu trùng từ
        let (p, vals) = g.protect_text("欢迎来到异人之下！张三施展金光咒，张三真强。");
        assert_eq!(p, "欢迎来到 ZX0X！ ZX1X 施展 ZX2X， ZX1X 真强。");
        assert_eq!(vals, vec!["The Hidden One", "Trương Tam", "Kim Quang Chú"]);
        assert_eq!(
            postprocess_vi(&restore(&p, &vals)),
            "欢迎来到 The Hidden One! Trương Tam 施展 Kim Quang Chú, Trương Tam 真强."
        );

        let batch = vec!["异人之下测试".to_string(), "施展金光咒".to_string()];
        let matched = g.matched_terms_for_batch(&batch);
        assert_eq!(
            matched,
            vec![
                ("异人之下".to_string(), "The Hidden One".to_string()),
                ("金光咒".to_string(), "Kim Quang Chú".to_string()),
            ]
        );
    }

    #[test]
    fn dirty_tile_grid_and_bottom_priority() {
        let (w, h) = (320i32, 180i32);
        let mut frame = vec![24u8; (w * h * 4) as usize];
        let mut tracker = TileGridTracker::new();
        assert_eq!(tracker.diff_and_update(&frame, w, h), TileDiff::Full);

        // Nhiễu nhẹ ±3 LSB (dither/TAA) -> Clean
        for p in frame.chunks_exact_mut(4) {
            p[0] = 27;
            p[1] = 25;
        }
        assert_eq!(tracker.diff_and_update(&frame, w, h), TileDiff::Clean);

        // Đổi 1 ô góc dưới phải (ô subtitle) -> Partial chỉ bao quanh góc dưới phải
        for y in 150..172 {
            for x in 140..200 {
                let i = ((y * w + x) * 4) as usize;
                frame[i] = 220;
                frame[i + 1] = 220;
                frame[i + 2] = 220;
            }
        }
        match tracker.diff_and_update(&frame, w, h) {
            TileDiff::Partial(r) => {
                assert!(
                    r.left >= 100 && r.top >= 100 && r.right <= 240 && r.bottom <= h,
                    "rect: {:?}",
                    r
                );
            }
            other => panic!("kỳ vọng Partial, nhận được {:?}", other),
        }

        // Kiểm tra ưu tiên giữ dòng phụ đề vùng đáy khi cắt `max_lines`
        let mut lines = vec![
            Para { l: 10.0, t: 20.0, r: 100.0, b: 40.0, h: 20.0, text: "top".into() },
            Para { l: 10.0, t: 500.0, r: 200.0, b: 530.0, h: 30.0, text: "mid".into() },
            Para { l: 10.0, t: 900.0, r: 600.0, b: 940.0, h: 40.0, text: "bottom_sub".into() },
        ];
        truncate_prioritizing_subtitles(&mut lines, 1080.0, 2);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["mid", "bottom_sub"]);
    }

    #[test]
    fn hdr_tonemap_and_rec_bucketing() {
        assert_eq!(rec_width_bucket(10), 64);
        assert_eq!(rec_width_bucket(64), 64);
        assert_eq!(rec_width_bucket(130), 192);
        assert_eq!(rec_width_bucket(900), 1024);

        // FP16 pixels: [0.0, 1.0, 2.5 (200 nits SDR white), 10.0 (800 nits HDR highlight)]
        let f16_0: u16 = 0x0000;
        let f16_2_5: u16 = 0x4100; // 2.5 in IEEE754 f16
        let f16_10: u16 = 0x4900; // 10.0 in IEEE754 f16
        let src = [
            f16_0, f16_0, f16_0, 0x3C00,
            f16_2_5, f16_2_5, f16_2_5, 0x3C00,
            f16_10, f16_10, f16_10, 0x3C00,
        ];
        let mut dst = vec![0u8; 12];
        tonemap_fp16_to_bgra8(&src, &mut dst, 200.0);
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);
        assert!(dst[4] >= 250 && dst[5] >= 250 && dst[6] >= 250, "SDR white phải gần 255: {:?}", &dst[4..8]);
        assert!(dst[8] >= 245 && dst[11] == 255, "HDR highlight không được tràn hay tối: {:?}", &dst[8..12]);
    }

    #[test]
    fn llm_json_parsing_and_config_v140() {
        assert_eq!(
            normalize_llm_endpoint("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        let raw = "<think>suy nghĩ...</think>\n```json\n{\"t\": [\"Xin chào\", \"Chiêu thứ nhất\"]}\n```";
        assert_eq!(
            parse_llm_translations(raw, 2),
            Some(vec!["Xin chào".to_string(), "Chiêu thứ nhất".to_string()])
        );
        assert_eq!(parse_llm_translations("{\"t\":[\"Một\"]}", 2), None);

        let mut cfg = Config::default();
        cfg.engine = TranslateEngine::LlmApi;
        cfg.capture_backend = CaptureBackend::Wgc;
        cfg.overlay_mode = OverlayMode::DetachedBar;
        cfg.render_backend = RenderBackend::GdiLayered;
        cfg.ace_safe = true;
        cfg.llm_url = "https://generativelanguage.googleapis.com/v1beta/openai".into();
        cfg.llm_model = "gemini-2.5-flash-lite".into();
        let reparsed = Config::parse(&cfg.serialize());
        assert_eq!(reparsed.engine, TranslateEngine::LlmApi);
        assert_eq!(reparsed.capture_backend, CaptureBackend::Wgc);
        assert_eq!(reparsed.overlay_mode, OverlayMode::DetachedBar);
        assert_eq!(reparsed.render_backend, RenderBackend::GdiLayered);
        assert!(reparsed.ace_safe);
        assert_eq!(reparsed.llm_model, "gemini-2.5-flash-lite");
    }

    /// Kiểm thử gọi mạng thật cả 3 tầng: Google gtx POST (đoạn dài), Google clients5 POST và MyMemory.
    #[test]
    #[ignore]
    fn live_translate_smoke() {
        let tmp = std::env::temp_dir().join("dichgame_live_smoke");
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(&tmp);

        let mut tr = Translator::new(&tmp, TranslateEngine::GoogleOnly);
        tr.gloss_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../thuat_ngu.txt");
        tr.reload_glossary();

        let long_lore = "张楚岚和冯宝宝在龙虎山参加罗天大醮，面对全性与十佬的暗中角力，他必须在众人面前隐藏炁体源流的秘密，同时施展金光咒与阳五雷应对各路高手，稍有不慎便会陷入万劫不复之境，这也是老天师特意安排的一场试炼，用来考验他的心性与胆识。与此同时，王也与诸葛青也在赛场外暗中观察局势变化，只待关键时刻出手相助，共同揭开甲申之乱尘封已久的真相。";
        assert!(long_lore.chars().count() > 160);

        let inputs = vec![
            "开始游戏".to_string(),
            "按 Left Shift 闪避".to_string(),
            long_lore.to_string(),
        ];
        let (vi_google, ok_g) = tr.translate_all(&inputs);
        println!("=== GOOGLE GTX POST ===");
        for (s, v) in inputs.iter().zip(&vi_google) {
            println!("  {s}\n  => {v}");
            assert!(!v.to_lowercase().contains("zx"), "Rò rỉ token giữ chỗ: {v}");
        }
        assert!(ok_g);

        let agent = build_http_agent();
        let c5 = google_clients5_post(
            &agent,
            "ZX0X đang thi triển ZX1X.\n按 Left Shift 闪避",
        )
        .unwrap();
        println!("=== GOOGLE CLIENTS5 POST ===\n  {c5}");
        assert!(c5.contains("ZX0X") && c5.contains("ZX1X"));

        let mm = mymemory_translate(&agent, "ZX0X和ZX1X在ZX2X见面。").unwrap();
        println!("=== MYMEMORY ===\n  {mm}");
        assert!(mm.to_lowercase().contains("zx0x"));

        let _ = fs::remove_dir_all(&tmp);
    }

    /// Đo thực tế tốc độ chụp zero-copy + OCR toàn màn hình (lần đầu vs lần sau có LineRecCache).
    #[test]
    #[ignore]
    fn bench_fullscreen_ocr() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            configure_low_impact_scheduling();
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let t_init = Instant::now();
        let mut engine = make_engine(&dir).unwrap();
        let init_ms = t_init.elapsed().as_millis();

        let mut cap = ScreenCapturer::new();
        let r = foreground_monitor_rect(HWND::default(), HWND::default());

        let t_cap = Instant::now();
        let out = cap.capture_target(CaptureBackend::Auto, r, None).unwrap();
        let cap_us = t_cap.elapsed().as_micros();
        let px_vec = out.pixels.to_vec();
        let (w, h, is_hdr) = (out.w, out.h, out.is_hdr);
        let backend = cap.last_backend;

        let t_hash = Instant::now();
        let _ = hash_frame_strided(&px_vec, 8);
        let hash_us = t_hash.elapsed().as_micros();

        let mut cache = LineRecCache::new();
        let mut tracker = TileGridTracker::new();
        let t_cold = Instant::now();
        let p_cold = ocr_with_tiles(
            &mut engine,
            &px_vec,
            w,
            h,
            OcrOpts::fullscreen(),
            &mut cache,
            &mut tracker,
            true,
        )
        .unwrap();
        let cold_ms = t_cold.elapsed().as_millis();

        let t_warm = Instant::now();
        let p_warm = ocr_with_tiles(
            &mut engine,
            &px_vec,
            w,
            h,
            OcrOpts::fullscreen(),
            &mut cache,
            &mut tracker,
            true,
        )
        .unwrap();
        let warm_ms = t_warm.elapsed().as_millis();

        let mut px_dirty = px_vec.clone();
        for y in (h - 90).max(0)..(h - 30).max(0) {
            for x in (w / 3)..((w * 2) / 3) {
                let i = ((y as usize * w as usize) + x as usize) * 4;
                px_dirty[i] ^= 0x40;
            }
        }
        let t_dirty = Instant::now();
        let _ = ocr_with_tiles(
            &mut engine,
            &px_dirty,
            w,
            h,
            OcrOpts::fullscreen(),
            &mut cache,
            &mut tracker,
            true,
        )
        .unwrap();
        let dirty_ms = t_dirty.elapsed().as_millis();

        println!(
            "Screen {}x{} ({:?}, hdr={}): init={}ms, capture={}us, hash8={}us, cold_ocr={}ms ({} paras, {} cached), warm_clean={}ms ({} paras), dirty_tile={}ms",
            w, h, backend, is_hdr, init_ms, cap_us, hash_us, cold_ms, p_cold.len(), cache.len(), warm_ms, p_warm.len(), dirty_ms
        );
        for p in p_warm.iter().take(5) {
            println!("  sample: {}", p.text);
        }
    }

    /// Xuất 4 ảnh PNG xem trước giao diện (phụ đề, menu nút ngắn, mô tả chiêu dài, trạng thái) để kiểm tra mắt thường.
    #[test]
    #[ignore]
    fn render_visual_preview() {
        let out_dir = PathBuf::from(
            std::env::var("DICH_PREVIEW_DIR").unwrap_or_else(|_| ".".to_string()),
        );
        let _ = fs::create_dir_all(&out_dir);
        let _h = register_fonts(&PathBuf::from("."));

        // 1. Cutscene phụ đề 2 dòng + tên nhân vật (Thủy mặc Kim)
        save_scene_preview(
            &out_dir.join("preview_subtitle_inkgold.png"),
            900,
            280,
            &Config::default(),
            &[
                Item {
                    rect: RECT { left: 60, top: 45, right: 200, bottom: 76 },
                    line_h: 26,
                    text: "Phùng Bảo Bảo".into(),
                    kind: ItemKind::Translation,
                },
                Item {
                    rect: RECT { left: 150, top: 150, right: 750, bottom: 222 },
                    line_h: 28,
                    text: "Trương Sở Lam, khí của cậu lại rối loạn rồi. Mau lên, chúng ta phải tới Long Hổ Sơn trước khi La Thiên Đại Tiếu khai mạc!".into(),
                    kind: ItemKind::Translation,
                },
            ],
        );

        // 2. Menu + các nút nhỏ cạnh nhau (kiểm tra nút ngắn không đè nhau)
        save_scene_preview(
            &out_dir.join("preview_menu_buttons.png"),
            900,
            320,
            &Config::default(),
            &[
                Item { rect: RECT { left: 70, top: 40, right: 250, bottom: 82 }, line_h: 28, text: "Bắt đầu trò chơi".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 70, top: 96, right: 250, bottom: 138 }, line_h: 28, text: "Chế độ cốt truyện".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 70, top: 152, right: 250, bottom: 194 }, line_h: 28, text: "Phòng tập".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 70, top: 208, right: 250, bottom: 250 }, line_h: 28, text: "Cài đặt".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 520, top: 220, right: 590, bottom: 256 }, line_h: 24, text: "Xác nhận".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 650, top: 220, right: 700, bottom: 256 }, line_h: 24, text: "Hủy".into(), kind: ItemKind::Translation },
            ],
        );

        // 3. Mô tả chiêu thức dài + DarkMinimal
        let mut dark_cfg = Config::default();
        dark_cfg.theme = Theme::DarkMinimal;
        save_scene_preview(
            &out_dir.join("preview_skill_lore.png"),
            900,
            300,
            &dark_cfg,
            &[Item {
                rect: RECT { left: 100, top: 40, right: 540, bottom: 190 },
                line_h: 24,
                text: "Kim Quang Chú: Ngưng tụ tiên thiên nhất khí thành lớp hộ thể kim quang rực rỡ, vừa giảm 35% sát thương nhận vào, vừa có thể hóa thành roi vàng tấn công tầm trung và phản đòn đúng thời điểm.".into(),
                kind: ItemKind::Translation,
            }],
        );

        // 4. Các thẻ trạng thái (Gợi ý / Tạm dừng / Lỗi)
        save_scene_preview(
            &out_dir.join("preview_status_pills.png"),
            900,
            260,
            &Config::default(),
            &[
                Item { rect: RECT { left: 60, top: 30, right: 700, bottom: 60 }, line_h: STATUS_PX, text: HINT.into(), kind: ItemKind::StatusInfo },
                Item { rect: RECT { left: 60, top: 95, right: 420, bottom: 125 }, line_h: STATUS_PX, text: "Tạm dừng · Nhấn F9 để tiếp tục".into(), kind: ItemKind::StatusPaused },
                Item { rect: RECT { left: 60, top: 160, right: 560, bottom: 190 }, line_h: STATUS_PX, text: "Lỗi OCR: Đang thử lại sau 5 giây".into(), kind: ItemKind::StatusError },
            ],
        );

        // 5. Mô phỏng Toàn màn hình (HUD trên, menu trái, phụ đề dưới) kiểm tra DIB nén
        save_scene_preview(
            &out_dir.join("preview_fullscreen_layout.png"),
            1280,
            720,
            &Config::default(),
            &[
                Item { rect: RECT { left: 40, top: 28, right: 200, bottom: 58 }, line_h: 24, text: "Trương Sở Lam".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 1080, top: 28, right: 1230, bottom: 58 }, line_h: 22, text: "Chế độ cốt truyện".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 60, top: 180, right: 240, bottom: 218 }, line_h: 26, text: "Kim Quang Chú".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 60, top: 230, right: 240, bottom: 268 }, line_h: 26, text: "Dương Ngũ Lôi".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 60, top: 280, right: 240, bottom: 318 }, line_h: 26, text: "Khí Thể Nguyên Lưu".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 260, top: 585, right: 1020, bottom: 655 }, line_h: 28, text: "Lão Thiên Sư: Đừng giữ sức nữa, cứ thi triển toàn bộ bản lĩnh ở La Thiên Đại Tiếu đi!".into(), kind: ItemKind::Translation },
            ],
        );

        // 6. Chế độ Thanh phụ đề rời an toàn ACE (`DetachedBar`)
        let mut bar_cfg = Config::default();
        bar_cfg.overlay_mode = OverlayMode::DetachedBar;
        save_scene_preview(
            &out_dir.join("preview_detached_bar.png"),
            1280,
            720,
            &bar_cfg,
            &[
                Item { rect: RECT { left: 80, top: 80, right: 200, bottom: 110 }, line_h: 24, text: "Phùng Bảo Bảo".into(), kind: ItemKind::Translation },
                Item { rect: RECT { left: 260, top: 585, right: 1020, bottom: 655 }, line_h: 28, text: "Trương Sở Lam, khí của cậu lại rối loạn rồi! Mau vào trận đi.".into(), kind: ItemKind::Translation },
            ],
        );
    }

    fn save_scene_preview(path: &Path, w: i32, h: i32, cfg: &Config, items: &[Item]) {
        // Tạo nền giả lập game (gradient sáng/tối + đường lưới nhẹ để kiểm tra độ tách chữ & độ mờ).
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let gx = (x as f32 / w as f32) * 120.0;
                let gy = (y as f32 / h as f32) * 70.0;
                let grid = if x % 40 == 0 || y % 40 == 0 { 16.0 } else { 0.0 };
                rgba[i] = (45.0 + gx + grid).min(220.0) as u8;
                rgba[i + 1] = (58.0 + gy + grid).min(220.0) as u8;
                rgba[i + 2] = (74.0 + gx * 0.5 + grid).min(220.0) as u8;
                rgba[i + 3] = 255;
            }
        }

        unsafe {
            let hdc = GetDC(None);
            let mon = RECT { left: 0, top: 0, right: w, bottom: h };
            let laid: Vec<Laid> = if cfg.overlay_mode == OverlayMode::DetachedBar {
                let mut fc = FontCache::default();
                layout_detached_bar(hdc, items, cfg, mon, &mut fc)
            } else {
                let mut l: Vec<Laid> = items.iter().map(|it| fit(hdc, it, cfg, mon)).collect();
                resolve_overlaps(&mut l, mon);
                l
            };

            let mut overlay_bgra = vec![0u8; (w * h * 4) as usize];
            compose_cards(&mut overlay_bgra, w, h, 0, 0, &laid, cfg);
            compose_texts(hdc, &mut overlay_bgra, w, h, 0, 0, &laid, cfg);
            ReleaseDC(None, hdc);

            // Trộn overlay premultiplied BGRA lên nền game RGBA giả lập
            for i in 0..(w * h) as usize {
                let p = i * 4;
                let (ob, og, or, oa) = (
                    overlay_bgra[p] as f32 / 255.0,
                    overlay_bgra[p + 1] as f32 / 255.0,
                    overlay_bgra[p + 2] as f32 / 255.0,
                    overlay_bgra[p + 3] as f32 / 255.0,
                );
                let inv = 1.0 - oa;
                let dr = rgba[p] as f32 / 255.0;
                let dg = rgba[p + 1] as f32 / 255.0;
                let db = rgba[p + 2] as f32 / 255.0;
                rgba[p] = ((or + dr * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[p + 1] = ((og + dg * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[p + 2] = ((ob + db * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[p + 3] = 255;
            }
        }
        write_png(path, w as u32, h as u32, &rgba);
    }

    fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
        let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
        for row in rgba.chunks_exact((w * 4) as usize) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        // Zlib header (0x78, 0x01) + stored deflate blocks + Adler32
        let mut zlib = vec![0x78u8, 0x01];
        let mut pos = 0;
        while pos < raw.len() {
            let end = (pos + 65535).min(raw.len());
            let bfinal = if end == raw.len() { 1 } else { 0 };
            let len = (end - pos) as u16;
            zlib.push(bfinal);
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(&raw[pos..end]);
            pos = end;
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let mut png = Vec::from(*b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push_chunk(&mut png, b"IHDR", &ihdr);
        push_chunk(&mut png, b"IDAT", &zlib);
        push_chunk(&mut png, b"IEND", &[]);
        fs::write(path, png).unwrap();
    }

    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in tag.iter().chain(data.iter()) {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        out.extend_from_slice(&(!crc).to_be_bytes());
    }
}
