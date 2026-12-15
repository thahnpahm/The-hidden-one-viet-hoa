//! Overlay dịch màn hình Trung -> Việt: bản dịch đè lên đúng chỗ chữ gốc.
//! F8: chọn vùng chữ   F9: tạm dừng/tiếp tục   F10: thoát
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::HashMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering::Relaxed},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use paddleocr_rs_onnx::{OcrEngine, TextRegion};
use windows::{
    core::{w, Result},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

const MIN_SCORE: f32 = 0.5; // bỏ khối chữ OCR kém tin cậy
const STATUS_PX: i32 = 24; // cỡ chữ dòng trạng thái
const MIN_PX: i32 = 12; // cỡ chữ nhỏ nhất khi co bản dịch cho vừa chỗ chữ gốc
const MAX_PX: i32 = 40;
const PAD: i32 = 4; // viền nền quanh bản dịch
const KEY: COLORREF = COLORREF(0x010001); // màu được coi là trong suốt trên khung phủ
const BG: COLORREF = COLORREF(0x151515); // nền che chữ gốc
const POLL: Duration = Duration::from_millis(120); // tần suất chụp vùng
const FORCE_AFTER: Duration = Duration::from_millis(700); // nền động: vẫn OCR sau mỗi chừng này
const BLOCK_PAUSE: Duration = Duration::from_secs(60); // Google chặn -> ngừng gọi chừng này
const MIN_GAP: Duration = Duration::from_millis(800); // giãn cách tối thiểu giữa 2 lần gọi Google
// ponytail: GET, URL chỉ chứa an toàn ~180 chữ Hán; một cụm dài hơn thế sẽ báo lỗi dịch.
// Đổi google() sang POST nếu gặp đoạn dài thật (chưa thử được POST vì đang bị Google chặn).
const BATCH_CHARS: usize = 150;
const RETRY: Duration = Duration::from_secs(5); // OCR/dịch lỗi -> thử lại sau chừng này
const WM_ITEMS: u32 = WM_APP + 1;
const HK_SELECT: i32 = 1;
const HK_PAUSE: i32 = 2;
const HK_QUIT: i32 = 3;
const HINT: &str = "F8: chọn vùng chữ · F9: tạm dừng · F10: thoát";

/// Một bản dịch cần vẽ: chỗ chữ gốc (toạ độ màn hình), chiều cao dòng gốc, nội dung.
#[derive(Clone, Debug)]
struct Item {
    rect: RECT,
    line_h: i32,
    text: String,
}

/// Bản dịch đã đo: khung nền (toạ độ màn hình), cỡ chữ, chiều cao phần chữ.
struct Laid {
    boxr: RECT,
    px: i32,
    text_h: i32,
    text: Vec<u16>,
}

static REGION: Mutex<Option<RECT>> = Mutex::new(None);
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
static LAID: Mutex<Vec<Laid>> = Mutex::new(Vec::new());
static DRAG: Mutex<Option<(POINT, POINT)>> = Mutex::new(None);
static PAUSED: AtomicBool = AtomicBool::new(false);
static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static SELECT: AtomicIsize = AtomicIsize::new(0); // cửa sổ chọn vùng đang mở (0 = không)
// Tăng mỗi khi đổi vùng hoặc bật/tắt tạm dừng: worker bỏ kết quả đang làm dở của phiên cũ.
static GEN: AtomicU64 = AtomicU64::new(0);

fn overlay() -> HWND {
    HWND(OVERLAY.load(Relaxed) as *mut _)
}

fn set_items(items: Vec<Item>) {
    *ITEMS.lock().unwrap() = items;
    unsafe { let _ = PostMessageW(Some(overlay()), WM_ITEMS, WPARAM(0), LPARAM(0)); }
}

/// Dòng trạng thái (gợi ý, tạm dừng, lỗi): ở mép trên vùng quét, hoặc giữa dưới màn hình khi chưa chọn vùng.
fn set_status(s: &str) {
    if s.is_empty() {
        return set_items(vec![]);
    }
    let rect = match *REGION.lock().unwrap() {
        Some(r) => RECT { left: r.left, top: r.top, right: r.right.max(r.left + 500), bottom: r.top + STATUS_PX + 8 },
        None => unsafe {
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            RECT { left: (sw - 900) / 2, top: sh * 3 / 4, right: (sw + 900) / 2, bottom: sh * 3 / 4 + STATUS_PX + 8 }
        },
    };
    set_items(vec![Item { rect, line_h: STATUS_PX, text: s.to_string() }]);
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();

        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(overlay_proc), hInstance: inst, lpszClassName: w!("DichOverlay"),
            hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(select_proc), hInstance: inst, lpszClassName: w!("DichSelect"),
            hCursor: LoadCursorW(None, IDC_CROSS)?, ..Default::default()
        });

        // Khung phủ trong suốt (màu KEY) và bấm xuyên qua được: chỉ các ô bản dịch hiện ra.
        let ov = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("DichOverlay"), w!("Dich"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
        SetLayeredWindowAttributes(ov, KEY, 235, LWA_COLORKEY | LWA_ALPHA)?;
        // Ẩn khung phủ khỏi mọi ảnh chụp màn hình -> OCR không bao giờ đọc lại bản dịch.
        let _ = SetWindowDisplayAffinity(ov, WDA_EXCLUDEFROMCAPTURE);
        OVERLAY.store(ov.0 as isize, Relaxed);

        for (id, vk) in [(HK_SELECT, VK_F8), (HK_PAUSE, VK_F9), (HK_QUIT, VK_F10)] {
            if RegisterHotKey(Some(ov), id, HOT_KEY_MODIFIERS(0), vk.0 as u32).is_err() {
                set_status("Phím F8/F9/F10 đang bị app khác chiếm, hãy tắt app đó rồi mở lại.");
            }
        }
        if ITEMS.lock().unwrap().is_empty() { set_status(HINT); }
        thread::spawn(worker);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 { // -1 là lỗi, không phải "còn tin nhắn"
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

// ---------------- khung phủ ----------------

unsafe fn make_font(px: i32) -> HFONT {
    CreateFontW(px, 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
}

extern "system" fn overlay_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_ITEMS => { layout(h); LRESULT(0) }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_SELECT if SELECT.load(Relaxed) == 0 => open_select(),
                    HK_PAUSE => {
                        let p = !PAUSED.load(Relaxed);
                        PAUSED.store(p, Relaxed);
                        GEN.fetch_add(1, Relaxed);
                        set_status(if p { "⏸ Tạm dừng · F9 để tiếp tục" } else { "" });
                    }
                    HK_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(h, &mut ps);
                let (mut rc, mut wr) = (RECT::default(), RECT::default());
                let _ = GetClientRect(h, &mut rc);
                let _ = GetWindowRect(h, &mut wr);
                let key = CreateSolidBrush(KEY);
                FillRect(hdc, &rc, key);
                let _ = DeleteObject(key.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0xFFFFFF));
                let bg = CreateSolidBrush(BG);
                for l in LAID.lock().unwrap().iter() {
                    let b = RECT {
                        left: l.boxr.left - wr.left, top: l.boxr.top - wr.top,
                        right: l.boxr.right - wr.left, bottom: l.boxr.bottom - wr.top,
                    };
                    FillRect(hdc, &b, bg);
                    let f = make_font(l.px);
                    let old = SelectObject(hdc, f.into());
                    let top = b.top + (b.bottom - b.top - l.text_h) / 2; // chữ nằm giữa khung theo chiều dọc
                    let mut t = RECT { left: b.left + PAD, top, right: b.right - PAD, bottom: top + l.text_h };
                    DrawTextW(hdc, &mut l.text.clone(), &mut t, DT_WORDBREAK | DT_CENTER | DT_NOPREFIX);
                    SelectObject(hdc, old);
                    let _ = DeleteObject(f.into());
                }
                let _ = DeleteObject(bg.into());
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }
}

/// Đo từng bản dịch rồi co giãn khung phủ cho vừa đúng các ô cần vẽ.
unsafe fn layout(h: HWND) {
    let items = ITEMS.lock().unwrap().clone();
    if items.is_empty() {
        LAID.lock().unwrap().clear();
        let _ = ShowWindow(h, SW_HIDE);
        return;
    }
    let hdc = GetDC(Some(h));
    let laid: Vec<Laid> = items.iter().map(|it| fit(hdc, it)).collect();
    ReleaseDC(Some(h), hdc);
    let u = laid.iter().fold(laid[0].boxr, |u, l| RECT {
        left: u.left.min(l.boxr.left), top: u.top.min(l.boxr.top),
        right: u.right.max(l.boxr.right), bottom: u.bottom.max(l.boxr.bottom),
    });
    *LAID.lock().unwrap() = laid;
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), u.left, u.top, u.right - u.left, u.bottom - u.top,
        SWP_NOACTIVATE | SWP_SHOWWINDOW);
    // Cờ ẩn khỏi ảnh chụp có thể mất sau khi ẩn/hiện cửa sổ -> đặt lại mỗi lần hiện.
    let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
    let _ = InvalidateRect(Some(h), None, true);
}

/// Chọn cỡ chữ lớn nhất (không quá chiều cao dòng gốc) để bản dịch vừa chỗ chữ gốc.
/// Co tới MIN_PX vẫn không vừa thì cho khung dài xuống dưới.
unsafe fn fit(hdc: HDC, it: &Item) -> Laid {
    let text: Vec<u16> = it.text.encode_utf16().collect();
    let (rw, rh) = (it.rect.right - it.rect.left, it.rect.bottom - it.rect.top);
    let w = rw.max(120); // chữ gốc quá hẹp (vd 1-2 chữ Hán) thì nới ra cho tiếng Việt
    let mut px = it.line_h.clamp(MIN_PX, MAX_PX);
    let (text_w, text_h) = loop {
        let f = make_font(px);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: w, bottom: 0 };
        DrawTextW(hdc, &mut text.clone(), &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_CENTER | DT_NOPREFIX);
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        if rc.bottom <= rh || px == MIN_PX { break (rc.right.max(w), rc.bottom); } // từ quá dài -> rộng hơn w
        px = (px - 2).max(MIN_PX);
    };
    // Khung rộng đúng text_w (đo lúc nãy) để lúc vẽ chữ xuống dòng y hệt lúc đo.
    let left = (it.rect.left + it.rect.right) / 2 - text_w / 2 - PAD;
    let boxr = RECT {
        left, top: it.rect.top - PAD,
        right: left + text_w + 2 * PAD, bottom: it.rect.top + text_h.max(rh) + PAD,
    };
    Laid { boxr, px, text_h, text }
}

// ---------------- chọn vùng ----------------

unsafe fn open_select() {
    let Ok(inst) = GetModuleHandleW(None) else { return };
    let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
    if let Ok(s) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, w!("DichSelect"),
        w!(""), WS_POPUP | WS_VISIBLE, x, y, w, h, None, None, Some(inst.into()), None)
    {
        SELECT.store(s.0 as isize, Relaxed);
        let _ = SetLayeredWindowAttributes(s, COLORREF(0), 90, LWA_ALPHA);
        let _ = SetWindowDisplayAffinity(s, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetForegroundWindow(s);
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe { let _ = GetCursorPos(&mut p); }
    p
}

extern "system" fn select_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_LBUTTONDOWN => {
                let p = cursor();
                *DRAG.lock().unwrap() = Some((p, p));
                SetCapture(h);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(d) = DRAG.lock().unwrap().as_mut() {
                    d.1 = cursor();
                    let _ = InvalidateRect(Some(h), None, true);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // Lấy vùng kéo TRƯỚC khi nhả chuột: ReleaseCapture gửi ngay WM_CAPTURECHANGED,
                // mà nhánh đó huỷ kéo -> làm ngược thứ tự là mất vùng vừa chọn.
                let drag = DRAG.lock().unwrap().take();
                let _ = ReleaseCapture();
                if let Some((a, b)) = drag {
                    let r = RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) };
                    if r.right - r.left > 10 && r.bottom - r.top > 10 {
                        *REGION.lock().unwrap() = Some(r);
                        GEN.fetch_add(1, Relaxed); // kể cả chọn lại đúng vùng cũ: quét lại từ đầu
                        set_status("");
                    }
                }
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_RBUTTONUP => { DRAG.lock().unwrap().take(); let _ = DestroyWindow(h); LRESULT(0) }
            // Mất chuột giữa lúc kéo (Alt+Tab...) -> huỷ kéo, khỏi để khung đỏ dính theo chuột.
            WM_CAPTURECHANGED => {
                if DRAG.lock().unwrap().take().is_some() { let _ = InvalidateRect(Some(h), None, true); }
                LRESULT(0)
            }
            WM_DESTROY => { SELECT.store(0, Relaxed); LRESULT(0) }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                DRAG.lock().unwrap().take();
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(h, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                FillRect(hdc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                if let Some((a, b)) = *DRAG.lock().unwrap() {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(h, &mut wr);
                    let mut sel = RECT {
                        left: a.x.min(b.x) - wr.left, top: a.y.min(b.y) - wr.top,
                        right: a.x.max(b.x) - wr.left, bottom: a.y.max(b.y) - wr.top,
                    };
                    let red = CreateSolidBrush(COLORREF(0x0000FF));
                    for _ in 0..3 {
                        FrameRect(hdc, &sel, red);
                        sel = RECT { left: sel.left - 1, top: sel.top - 1, right: sel.right + 1, bottom: sel.bottom + 1 };
                    }
                    let _ = DeleteObject(red.into());
                }
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }
}

// ---------------- chụp + OCR + dịch ----------------

fn worker() {
    let dir = exe_dir();
    let engine = match make_engine(&dir) {
        Ok(e) => e,
        Err(e) => { set_status(&format!("Không khởi động được OCR: {e}")); return; }
    };
    let mut tr = Translator::new(&dir);
    let (mut prev, mut last_ocr, mut last_at, mut gen) = (0u64, 0u64, Instant::now(), u64::MAX);
    let (mut last_text, mut last_pos, mut retry_at) = (String::new(), String::new(), None::<Instant>);
    loop {
        thread::sleep(POLL);
        // Đổi vùng / bật tắt tạm dừng / sửa thuật ngữ -> quét và dịch lại từ đầu.
        let g = GEN.load(Relaxed);
        if g != gen || tr.reload_glossary() {
            (gen, last_ocr, retry_at) = (g, 0, None);
            last_text.clear();
            last_pos.clear();
        }
        if PAUSED.load(Relaxed) { continue; }
        let Some(r) = *REGION.lock().unwrap() else { continue };
        let Ok(px) = capture(r) else { continue };
        let hsh = { let mut s = DefaultHasher::new(); px.hash(&mut s); s.finish() };
        // Chỉ OCR khi ảnh đổi, và đã đứng yên 1 nhịp (chữ hiện dần) hoặc đã quá FORCE_AFTER (nền động).
        // Lần trước lỗi thì tới retry_at làm lại dù ảnh không đổi.
        let stable = hsh == prev;
        prev = hsh;
        let retry = retry_at.is_some_and(|t| Instant::now() >= t);
        if (hsh == last_ocr && !retry) || !(stable || last_at.elapsed() >= FORCE_AFTER) { continue; }
        (last_ocr, last_at, retry_at) = (hsh, Instant::now(), None);
        let paras = match ocr(&engine, &px, r.right - r.left, r.bottom - r.top) {
            Ok(p) => p,
            Err(e) => { retry_at = Some(Instant::now() + RETRY); set_status(&format!("[lỗi OCR: {e}]")); continue; }
        };
        let paras: Vec<Para> = paras.into_iter().filter(|p| p.text.chars().any(is_cjk)).collect();
        let text = paras.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("|");
        let pos: String = paras.iter()
            .map(|p| format!("{},{},{},{};", p.l as i32 / 16, p.t as i32 / 16, p.r as i32 / 16, p.b as i32 / 16))
            .collect();
        // Chữ đứng yên: chỉ bỏ qua khi y hệt lần trước (cả chữ lẫn vị trí), để chữ hiện dần hay
        // số đổi 1 ký tự vẫn được dịch lại. Nền đang động: OCR nhiễu vài ký tự thì coi như cũ, khỏi nháy.
        let same = text == last_text && pos == last_pos;
        let noisy = !stable && !last_text.is_empty() && lev(&text, &last_text) * 10 <= text.chars().count();
        if same || noisy { continue; }
        let texts: Vec<String> = paras.iter().map(|p| p.text.clone()).collect();
        let (vi, ok) = tr.translate_all(&texts);
        // Trong lúc dịch mà người dùng đổi vùng hoặc tạm dừng -> kết quả này đã cũ, bỏ.
        if GEN.load(Relaxed) != gen || PAUSED.load(Relaxed) { continue; }
        if ok { (last_text, last_pos) = (text, pos); } else { retry_at = Some(Instant::now() + RETRY); }
        set_items(paras.iter().zip(vi).map(|(p, v)| Item {
            rect: RECT {
                left: r.left + p.l as i32, top: r.top + p.t as i32,
                right: r.left + p.r.ceil() as i32, bottom: r.top + p.b.ceil() as i32,
            },
            line_h: p.h as i32,
            text: v,
        }).collect());
    }
}

/// PP-OCRv5: từ điển 18k chữ, đọc được chữ hiếm như 炁, 醮, 箓 mà Windows OCR bỏ sót.
fn make_engine(dir: &Path) -> std::result::Result<OcrEngine, String> {
    // Chỉ nạp DLL; môi trường ONNX do paddleocr_rs_onnx tự tạo.
    let _ = ort::init_from(dir.join("onnxruntime.dll")).map_err(|e| format!("thiếu onnxruntime.dll ({e})"))?;
    let read = |f: &str| fs::read(dir.join("models").join(f)).map_err(|e| format!("thiếu models\\{f} ({e})"));
    OcrEngine::new(&read("det.onnx")?, &read("rec.onnx")?, &read("dict.txt")?).map_err(|e| e.to_string())
}

fn capture(r: RECT) -> Result<Vec<u8>> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let scr = GetDC(None);
        let mem = CreateCompatibleDC(Some(scr));
        let bmp = CreateCompatibleBitmap(scr, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(scr), r.left, r.top, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        SelectObject(mem, old); // GetDIBits đòi bitmap không còn được chọn vào DC
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, scr);
        ok?;
        if lines == 0 { return Err(windows::core::Error::from(E_FAIL)); }
    }
    Ok(buf)
}

/// Tìm vùng chữ -> nối các khối cùng dòng -> nhận dạng CẢ DÒNG một lần -> gom dòng thành cụm.
/// Nhận dạng từng khối nhỏ thì chữ nằm ở chỗ bị cắt hay mất hoặc thành rác (đo thật: 炁 mất, ra "1", "•").
fn ocr(engine: &OcrEngine, px: &[u8], w: i32, h: i32) -> std::result::Result<Vec<Para>, String> {
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect(); // BGRA -> RGB
    let img = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or("ảnh sai kích thước")?;
    let img = image::DynamicImage::ImageRgb8(img);
    let boxes: Vec<Para> = engine.detect_text_regions(&img).map_err(|e| e.to_string())?.iter().map(|r| {
        let (xs, ys) = (r.bbox.map(|p| p[0]), r.bbox.map(|p| p[1]));
        let (l, t) = (xs.into_iter().fold(f32::MAX, f32::min), ys.into_iter().fold(f32::MAX, f32::min));
        let (rr, b) = (xs.into_iter().fold(f32::MIN, f32::max), ys.into_iter().fold(f32::MIN, f32::max));
        Para { l, t, r: rr, b, h: b - t, text: String::new() }
    }).collect();
    let mut lines = join_lines(boxes);
    for ln in &mut lines {
        let region = TextRegion { bbox: [[ln.l, ln.t], [ln.r, ln.t], [ln.r, ln.b], [ln.l, ln.b]], confidence: 1.0 };
        if let Ok(d) = engine.recognize_text(&img, &region) {
            if d.score >= MIN_SCORE { ln.text = clean(&d.text); }
        }
    }
    lines.retain(|l| !l.text.is_empty());
    Ok(join_paras(lines))
}

/// Một cụm chữ (toạ độ trong vùng quét): một dòng, hoặc vài dòng liền nhau như phụ đề 2 dòng.
/// `h` là chiều cao một dòng, dùng để chọn cỡ chữ cho bản dịch.
#[derive(Clone, Debug)]
struct Para {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    h: f32,
    text: String,
}

fn merge(a: Para, b: Para) -> Para {
    // chữ Latin ở chỗ nối thì cần dấu cách, chữ Hán thì không
    let sep = if a.text.ends_with(|c: char| c.is_ascii_alphanumeric())
        && b.text.starts_with(|c: char| c.is_ascii_alphanumeric()) { " " } else { "" };
    Para {
        l: a.l.min(b.l), t: a.t.min(b.t), r: a.r.max(b.r), b: a.b.max(b.b), h: a.h.max(b.h),
        text: a.text + sep + &b.text,
    }
}

/// Cỡ chữ gần bằng nhau (so tỉ lệ lớn/nhỏ nên đối xứng: 30/20 và 20/30 như nhau).
fn similar(a: f32, b: f32) -> bool {
    a.max(b) / a.min(b).max(1.0) < 1.35
}

/// Bước 1: các khối cùng hàng, sát nhau và cùng cỡ chữ -> một dòng.
fn join_lines(mut items: Vec<Para>) -> Vec<Para> {
    let cy = |p: &Para| (p.t + p.b) / 2.0;
    items.sort_by(|a, b| cy(a).total_cmp(&cy(b)));
    let mut rows: Vec<Vec<Para>> = vec![];
    for p in items {
        match rows.last_mut() {
            Some(r) if (cy(&p) - cy(&r[0])).abs() < p.h.min(r[0].h) / 2.0 && similar(p.h, r[0].h) => r.push(p),
            _ => rows.push(vec![p]),
        }
    }
    let mut lines: Vec<Para> = vec![];
    for mut row in rows {
        row.sort_by(|a, b| a.l.total_cmp(&b.l));
        let mut cur: Option<Para> = None;
        for p in row {
            cur = Some(match cur {
                Some(c) if p.l - c.r < c.h.min(p.h) * 1.5 => merge(c, p),
                Some(c) => { lines.push(c); p }
                None => p,
            });
        }
        lines.extend(cur);
    }
    lines
}

/// Bước 2: dòng ngay bên dưới, chồng lấn theo chiều ngang và cùng cỡ chữ -> cùng cụm (phụ đề 2 dòng).
/// Mục menu cách xa nhau thì để riêng.
fn join_paras(mut lines: Vec<Para>) -> Vec<Para> {
    lines.sort_by(|a, b| a.t.total_cmp(&b.t));
    let mut paras: Vec<Para> = vec![];
    for ln in lines {
        let near = paras.iter_mut().find(|p| {
            let (gap, h) = (ln.t - p.b, ln.h.min(p.h));
            // Khung OCR cao ~1.5 lần chữ thật, nên 2 dòng cùng phụ đề có khung chồng lên nhau,
            // còn mục menu xếp dọc có khung tách rời (đo thật: phụ đề -14px, menu +9px với h~60).
            gap > -h / 2.0 && gap < h * 0.1 && ln.l < p.r && ln.r > p.l && similar(ln.h, p.h)
        });
        match near {
            Some(p) => *p = merge(p.clone(), ln),
            None => paras.push(ln),
        }
    }
    paras
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

/// Bỏ dấu cách lạc giữa các chữ Hán.
fn clean(s: &str) -> String {
    if s.chars().any(is_cjk) { s.chars().filter(|c| !c.is_whitespace()).collect() } else { s.to_string() }
}

fn lev(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let up = row[j + 1];
            row[j + 1] = (up + 1).min(row[j] + 1).min(diag + (ca != b[j]) as usize);
            diag = up;
        }
    }
    row[b.len()]
}

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

// ---------------- dịch + thuật ngữ + cache ----------------

struct Translator {
    agent: ureq::Agent,
    cache: HashMap<String, String>,
    cache_file: PathBuf,
    gloss_file: PathBuf,
    gloss: Vec<(String, String)>,
    gloss_mtime: Option<SystemTime>,
    blocked_until: Option<Instant>,
    last_call: Option<Instant>,
}

impl Translator {
    fn new(dir: &Path) -> Self {
        let cache_file = dir.join("cache.tsv");
        let cache = fs::read_to_string(&cache_file).unwrap_or_default().lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        Self {
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(6)).build(),
            cache, cache_file, gloss_file: dir.join("thuat_ngu.txt"), gloss: vec![], gloss_mtime: None,
            blocked_until: None, last_call: None,
        }
    }

    /// Nạp lại thuat_ngu.txt nếu file vừa được sửa (sửa khi đang chơi là có hiệu lực ngay).
    fn reload_glossary(&mut self) -> bool {
        let m = fs::metadata(&self.gloss_file).and_then(|m| m.modified()).ok();
        if m == self.gloss_mtime { return false; }
        self.gloss_mtime = m;
        self.gloss = parse_glossary(&fs::read_to_string(&self.gloss_file).unwrap_or_default());
        true
    }

    /// Dịch nhiều cụm một lượt: câu đã cache lấy ngay, còn lại gộp thành ít lần gọi Google nhất.
    /// Trả thêm `false` nếu có cụm chưa dịch được, để worker thử lại sau.
    fn translate_all(&mut self, srcs: &[String]) -> (Vec<String>, bool) {
        // Cache lưu bản có mã giữ chỗ, nên sửa nghĩa thuật ngữ vẫn áp dụng cho câu đã cache.
        let prot: Vec<(String, Vec<String>)> = srcs.iter().map(|s| protect(s, &self.gloss)).collect();
        let mut miss: Vec<String> = prot.iter().map(|(s, _)| s.clone()).filter(|s| !self.cache.contains_key(s)).collect();
        miss.sort();
        miss.dedup();
        let mut err = String::new();
        if !miss.is_empty() {
            if self.blocked_until.is_some_and(|t| Instant::now() < t) {
                err = "Google đang tạm chặn, chờ chút".into();
            } else if let Err(e) = self.fetch(&miss) {
                // Chỉ nghỉ khi Google chặn thật; gọi tiếp lúc bị chặn chỉ làm bị chặn lâu hơn.
                if e.contains("429") || e.contains("403") {
                    self.blocked_until = Some(Instant::now() + BLOCK_PAUSE);
                }
                err = e;
            }
        }
        let mut ok = true;
        let out = prot.iter()
            .map(|(s, vals)| match self.cache.get(s) {
                Some(v) => restore(v, vals),
                None => { ok = false; format!("[lỗi dịch: {err}]") }
            })
            .collect();
        (out, ok)
    }

    fn fetch(&mut self, miss: &[String]) -> std::result::Result<(), String> {
        for chunk in chunks(miss, BATCH_CHARS) {
            let mut done = vec![];
            let res = {
                let (agent, last) = (&self.agent, &mut self.last_call);
                split_translate(&chunk, &mut done, &mut |q: &str| {
                    // Gọi dồn dập là cách nhanh nhất để bị Google chặn.
                    if let Some(t) = *last { thread::sleep(MIN_GAP.saturating_sub(t.elapsed())); }
                    *last = Some(Instant::now());
                    google(agent, q).map_err(|e| e.to_string())
                })
            };
            for (s, v) in done { self.store(&s, &v); } // giữ phần đã dịch xong kể cả khi phần sau lỗi
            res?;
        }
        Ok(())
    }

    fn store(&mut self, s: &str, v: &str) {
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&self.cache_file) {
            let _ = writeln!(f, "{}\t{}", s.replace(['\t', '\n'], " "), v.replace(['\t', '\n'], " "));
        }
        self.cache.insert(s.to_string(), v.to_string());
    }
}

/// Cắt danh sách câu thành các lô, mỗi lô tối đa `max` ký tự (tính cả dấu xuống dòng).
fn chunks(items: &[String], max: usize) -> Vec<Vec<String>> {
    let (mut out, mut cur, mut len) = (vec![], vec![], 0);
    for s in items {
        let n = s.chars().count() + 1;
        if !cur.is_empty() && len + n > max {
            out.push(std::mem::take(&mut cur));
            len = 0;
        }
        cur.push(s.clone());
        len += n;
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

/// Dịch một lô bằng một lần gọi, mỗi câu một dòng; cặp (câu, bản dịch) khớp được đưa ngay vào `done`.
/// Google đôi khi nuốt dấu xuống dòng (gộp 2 dòng ngắn thành 1 câu) -> số dòng lệch, hoặc có dòng
/// rỗng (dấu hiệu vừa gộp vừa tách trùng hợp ra đúng số dòng), thì chia đôi lô rồi gọi lại.
fn split_translate(
    batch: &[String],
    done: &mut Vec<(String, String)>,
    call: &mut impl FnMut(&str) -> std::result::Result<String, String>,
) -> std::result::Result<(), String> {
    if batch.is_empty() { return Ok(()); }
    let out = call(&batch.join("\n"))?;
    let lines: Vec<&str> = out.trim().split('\n').map(str::trim).collect();
    if lines.len() == batch.len() && lines.iter().all(|l| !l.is_empty()) {
        done.extend(batch.iter().cloned().zip(lines.iter().map(|l| l.to_string())));
        return Ok(());
    }
    if batch.len() == 1 {
        done.push((batch[0].clone(), lines.join(" ").trim().to_string()));
        return Ok(());
    }
    let (a, b) = batch.split_at(batch.len() / 2);
    split_translate(a, done, call)?;
    split_translate(b, done, call)
}

fn google(agent: &ureq::Agent, s: &str) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let v: serde_json::Value = agent.get("https://translate.googleapis.com/translate_a/single")
        .query("client", "gtx").query("sl", "zh-CN").query("tl", "vi").query("dt", "t").query("q", s)
        .call()?.into_json()?;
    Ok(v[0].as_array().ok_or("phản hồi lạ")?.iter().filter_map(|p| p[0].as_str()).collect())
}

/// Dòng `中文=Tiếng Việt`, bỏ qua dòng trống và dòng bắt đầu bằng #. Từ dài khớp trước.
fn parse_glossary(t: &str) -> Vec<(String, String)> {
    let mut g: Vec<(String, String)> = t.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .filter(|(a, _)| !a.is_empty())
        .collect();
    g.sort_by_key(|(a, _)| std::cmp::Reverse(a.chars().count()));
    g
}

/// Mã giữ chỗ thứ i: ZXA, ZXB, ... ZXZ, ZXAB, ... (Google dịch để nguyên các mã này).
fn token(i: usize) -> String {
    let (mut t, mut n) = ("ZX".to_string(), i);
    loop {
        t.push((b'A' + (n % 26) as u8) as char);
        n /= 26;
        if n == 0 { return t; }
    }
}

/// Thay thuật ngữ có trong câu bằng mã giữ chỗ, đánh số theo thứ tự gặp trong câu.
fn protect(s: &str, g: &[(String, String)]) -> (String, Vec<String>) {
    let (mut s, mut vals) = (s.to_string(), vec![]);
    for (k, v) in g {
        // Khoá toàn chữ Latin (vd "A", "ZX") có thể khớp vào chính mã ZXA.. đã chèn -> bỏ qua;
        // bảng thuật ngữ là chữ Hán -> Việt.
        if k.is_ascii() { continue; }
        if s.contains(k.as_str()) {
            s = s.replace(k.as_str(), &token(vals.len()));
            vals.push(v.clone());
        }
    }
    (s, vals)
}

fn restore(t: &str, vals: &[String]) -> String {
    // mã dài thay trước để ZXA không ăn mất phần đầu của ZXAB
    (0..vals.len()).rev().fold(t.to_string(), |t, i| t.replace(&token(i), &vals[i]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use paddleocr_rs_onnx::OcrBlock;

    /// Gom khối OCR (đã nhận dạng sẵn chữ) qua đúng 2 bước như ocr() dùng.
    fn group(blocks: Vec<OcrBlock>) -> Vec<Para> {
        join_paras(join_lines(blocks.into_iter().map(|b| Para {
            l: b.x, t: b.y, r: b.x + b.width, b: b.y + b.height, h: b.height, text: clean(&b.text),
        }).collect()))
    }

    #[test]
    fn logic() {
        // Khoá Latin trong bảng thuật ngữ không được phá mã giữ chỗ.
        let g2 = parse_glossary("张楚岚=Trương Sở Lam\nA=SAI\nZX=SAI");
        let (s2, v2) = protect("张楚岚来了", &g2);
        assert_eq!(restore(&s2, &v2), "Trương Sở Lam来了");
        assert_eq!(clean("你 小子 是 谁"), "你小子是谁");
        assert_eq!(clean("HP 100"), "HP 100");
        assert_eq!(lev("张楚岚来了", "张楚岚来了"), 0);
        assert_eq!(lev("张楚岚来了", "张楚风来了"), 1);
        let g = parse_glossary("# ghi chú\n张楚岚=Trương Sở Lam\n张楚=SAI\n炁 = Khí\n");
        assert_eq!(g[0].0, "张楚岚"); // dài hơn khớp trước
        let (s, vals) = protect("炁张楚岚运炁", &g);
        assert_eq!(s, "ZXBZXA运ZXB"); // 张楚岚 dài nên lấy mã trước, 张楚 không còn khớp
        assert_eq!(restore("ZXB của ZXA", &vals), "Khí của Trương Sở Lam");
        assert_eq!(token(26), "ZXAB");
        let many: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        assert_eq!(restore(&format!("{} {}", token(0), token(26)), &many), "0 26");
    }

    fn blk(text: &str, x: f32, y: f32, width: f32, height: f32) -> OcrBlock {
        OcrBlock { text: text.into(), confidence: 0.9, x, y, width, height }
    }

    #[test]
    fn grouping() {
        // Số liệu đo thật từ PP-OCRv5 trên màn hình (chữ Microsoft YaHei 26pt, màn hình 125%).
        let p = group(vec![
            // phụ đề 2 dòng, dòng đầu bị OCR cắt thành 2 khối
            blk("你的炁又乱了。", 203., 33., 276., 57.),
            blk("张楚岚，", 30., 28., 191., 66.),
            blk("快走吧，宝儿姐在等你", 31., 80., 449., 64.),
            // menu: 2 mục xếp dọc + 1 mục cột bên phải
            blk("开始游戏", 31., 177., 188., 60.),
            blk("退出游戏", 562., 177., 188., 60.),
            blk("设置", 31., 246., 102., 60.),
        ]);
        let t: Vec<&str> = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t, ["张楚岚，你的炁又乱了。快走吧，宝儿姐在等你", "开始游戏", "退出游戏", "设置"]);
        assert_eq!((p[0].l, p[0].t, p[0].r, p[0].b), (30., 28., 480., 144.));
        // Chữ to (tiêu đề) ngay trên chữ nhỏ -> không gộp.
        let p = group(vec![blk("第一章", 30., 0., 200., 90.), blk("张楚岚", 30., 80., 90., 50.)]);
        assert_eq!(p.len(), 2);
        // So cỡ chữ đối xứng: nhỏ trên to dưới cũng không gộp.
        let p = group(vec![blk("张楚岚", 30., 0., 90., 50.), blk("第一章", 30., 45., 200., 90.)]);
        assert_eq!(p.len(), 2);
        // Số to đứng cạnh chữ nhỏ cùng hàng -> không gộp thành một dòng.
        let p = group(vec![blk("99", 30., 0., 80., 90.), blk("金币", 120., 30., 60., 30.)]);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn batching() {
        let b: Vec<String> = ["一", "二", "三", "四", "五"].map(String::from).to_vec();
        let vi = |d: &[(String, String)]| d.iter().map(|(s, v)| format!("{s}={v}")).collect::<Vec<_>>();
        let mut calls = 0;
        let mut done = vec![];
        // Giả lập Google: lô có hơn 2 dòng thì nuốt dấu xuống dòng giữa dòng 1 và 2.
        split_translate(&b, &mut done, &mut |q: &str| {
            calls += 1;
            let mut l: Vec<String> = q.split('\n').map(|s| format!("v{s}")).collect();
            if l.len() > 2 { let x = l.remove(1); l[0] += &x; }
            Ok(l.join("\n"))
        }).unwrap();
        assert_eq!(vi(&done), ["一=v一", "二=v二", "三=v三", "四=v四", "五=v五"]); // khớp đúng từng câu
        assert_eq!(calls, 5); // chia đôi: 5 lần gọi cho 5 câu bị lệch, không phải 1 + 5
        // Vừa gộp vừa tách ra đúng số dòng nhưng có dòng rỗng -> không tin, chia lại.
        let mut done = vec![];
        let mut first = true;
        split_translate(&b[..3], &mut done, &mut |q: &str| {
            if std::mem::take(&mut first) { return Ok("v一v二\n\nv三".into()); }
            Ok(q.split('\n').map(|s| format!("v{s}")).collect::<Vec<_>>().join("\n"))
        }).unwrap();
        assert_eq!(vi(&done), ["一=v一", "二=v二", "三=v三"]);
        // Lỗi mạng thì dừng ngay, nhưng phần đã dịch xong trước đó vẫn được giữ.
        let (mut n, mut done) = (0, vec![]);
        let r = split_translate(&b, &mut done, &mut |q: &str| {
            n += 1;
            match n { 1 => Ok("lệch".into()), 2 => Ok(q.replace('一', "v一").replace('二', "v二")), _ => Err("429".into()) }
        });
        assert!(r.is_err());
        assert_eq!(vi(&done), ["一=v一", "二=v二"]);
        assert!(split_translate(&[], &mut vec![], &mut |_: &str| Ok("x".into())).is_ok()); // lô rỗng không lặp
        // Cắt lô theo độ dài.
        let c = chunks(&["一二三".into(), "四五".into(), "六".into()], 5);
        assert_eq!(c, vec![vec!["一二三".to_string()], vec!["四五".into(), "六".into()]]);
    }

    #[test]
    fn fit_covers_original() {
        unsafe {
            let hdc = GetDC(None);
            // Chỗ chữ gốc lấy từ OCR ảnh mẫu (356x46): câu ngắn giữ cỡ chữ lớn, nằm gọn trong 1 dòng.
            let rect = RECT { left: 24, top: 22, right: 380, bottom: 68 };
            let short = fit(hdc, &Item { rect, line_h: 46, text: "Trương Sở Lam, khí của cậu lại loạn rồi.".into() });
            // Câu dài phải co chữ nhỏ lại nhưng không dưới MIN_PX; vẫn không vừa thì khung dài xuống.
            let long = fit(hdc, &Item { rect, line_h: 46, text: "Vương Dã: Lần La Thiên Đại Tiếu này tôi thật sự không muốn đi chút nào nữa, để Trương Sở Lam đi một mình đi.".into() });
            // Chữ gốc rất hẹp (1-2 chữ Hán) -> khung nới ra ít nhất 120px.
            let narrow = fit(hdc, &Item { rect: RECT { left: 500, top: 10, right: 530, bottom: 40 }, line_h: 30, text: "Thiết lập".into() });
            ReleaseDC(None, hdc);
            for (n, l) in [("ngan", &short), ("dai", &long), ("hep", &narrow)] {
                println!("{n}: px={} chu_cao={} khung={:?}", l.px, l.text_h, (l.boxr.left, l.boxr.top, l.boxr.right, l.boxr.bottom));
            }
            for l in [&short, &long] { // khung luôn che kín chữ gốc
                assert!(l.boxr.left <= 24 && l.boxr.top <= 22 && l.boxr.right >= 380 && l.boxr.bottom >= 68);
            }
            assert!(short.px > long.px && long.px >= MIN_PX && short.px <= MAX_PX);
            assert!(short.text_h <= 46, "câu ngắn phải vừa chiều cao chữ gốc");
            assert!(narrow.boxr.right - narrow.boxr.left >= 120);
        }
    }

    /// In các cụm chữ OCR đọc được trong một vùng màn hình thật, DICH_RECT=x,y,w,h (toạ độ vật lý).
    #[test]
    #[ignore]
    fn screen_paras() {
        let Ok(v) = std::env::var("DICH_RECT") else { return };
        let n: Vec<i32> = v.split(',').map(|s| s.trim().parse().unwrap()).collect();
        unsafe { let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2); }
        let r = RECT { left: n[0], top: n[1], right: n[0] + n[2], bottom: n[1] + n[3] };
        let engine = make_engine(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap();
        let px = capture(r).unwrap();
        for p in ocr(&engine, &px, n[2], n[3]).unwrap() {
            println!("cum   {:>4.0},{:>4.0} -> {:>4.0},{:<4.0} h={:.0} {}", p.l, p.t, p.r, p.b, p.h, p.text);
        }
    }

    /// Trọn vòng OCR + thuật ngữ + dịch trên ảnh BGRA 800x90 (sub0..2.bgra) trong DICH_TEST_DIR.
    /// Cần models\ và onnxruntime.dll ở thư mục gốc repo: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn zh_pipeline_smoke() {
        let dir = PathBuf::from(std::env::var("DICH_TEST_DIR").unwrap());
        let engine = make_engine(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap();
        let mut tr = Translator::new(&dir);
        tr.gloss_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../thuat_ngu.txt");
        let mut texts = vec![];
        for i in 0..3 {
            let px = fs::read(dir.join(format!("sub{i}.bgra"))).unwrap();
            let t0 = Instant::now();
            let paras = ocr(&engine, &px, 800, 90).unwrap();
            println!("OCR {}ms: {:?}", t0.elapsed().as_millis(),
                paras.iter().map(|p| (p.text.as_str(), p.l as i32, p.t as i32, p.r as i32, p.b as i32)).collect::<Vec<_>>());
            assert_eq!(paras.len(), 1, "mỗi ảnh mẫu là một câu phụ đề");
            texts.push(paras[0].text.clone());
        }
        tr.reload_glossary();
        let t0 = Instant::now();
        let (vi, ok) = tr.translate_all(&texts); // 3 câu, 1 lần gọi
        println!("dịch 3 câu một lượt: {}ms", t0.elapsed().as_millis());
        for (s, v) in texts.iter().zip(&vi) { println!("  {s}\n  => {v}"); }
        assert!(ok);
    }
}
