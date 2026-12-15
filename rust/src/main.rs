//! Overlay dịch màn hình Trung -> Việt.
//! F8: chọn vùng chữ   F9: tạm dừng/tiếp tục   F10: thoát
//! Chuột trái kéo khung dịch, chuột phải trả khung về chỗ cũ.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::HashMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use paddleocr_rs_onnx::{OcrBlock, OcrEngine, OrderBy};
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

const FONT_PX: i32 = 28;
const PAD: i32 = 12;
const POLL: Duration = Duration::from_millis(120); // tần suất chụp vùng
const FORCE_AFTER: Duration = Duration::from_millis(700); // nền động: vẫn OCR sau mỗi chừng này
const WM_TEXT: u32 = WM_APP + 1;
const HK_SELECT: i32 = 1;
const HK_PAUSE: i32 = 2;
const HK_QUIT: i32 = 3;
const HINT: &str = "F8: chọn vùng chữ · F9: tạm dừng · F10: thoát";

static REGION: Mutex<Option<RECT>> = Mutex::new(None);
static TEXT: Mutex<String> = Mutex::new(String::new());
static DRAG: Mutex<Option<(POINT, POINT)>> = Mutex::new(None);
static PAUSED: AtomicBool = AtomicBool::new(false);
static MOVED: AtomicBool = AtomicBool::new(false);
static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);

fn overlay() -> HWND {
    HWND(OVERLAY.load(Relaxed) as *mut _)
}
fn font() -> HGDIOBJ {
    HGDIOBJ(FONT.load(Relaxed) as *mut _)
}
fn set_text(s: &str) {
    *TEXT.lock().unwrap() = s.to_string();
    unsafe { let _ = PostMessageW(Some(overlay()), WM_TEXT, WPARAM(0), LPARAM(0)); }
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let f = CreateFontW(FONT_PX, 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        FONT.store(f.0 as isize, Relaxed);

        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(overlay_proc), hInstance: inst, lpszClassName: w!("DichOverlay"),
            hCursor: LoadCursorW(None, IDC_SIZEALL)?, ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(select_proc), hInstance: inst, lpszClassName: w!("DichSelect"),
            hCursor: LoadCursorW(None, IDC_CROSS)?, ..Default::default()
        });

        let ov = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("DichOverlay"), w!("Dich"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
        SetLayeredWindowAttributes(ov, COLORREF(0), 225, LWA_ALPHA)?;
        // Ẩn khung dịch khỏi mọi ảnh chụp màn hình -> OCR không bao giờ đọc lại chính nó.
        let _ = SetWindowDisplayAffinity(ov, WDA_EXCLUDEFROMCAPTURE);
        OVERLAY.store(ov.0 as isize, Relaxed);

        for (id, vk) in [(HK_SELECT, VK_F8), (HK_PAUSE, VK_F9), (HK_QUIT, VK_F10)] {
            if RegisterHotKey(Some(ov), id, HOT_KEY_MODIFIERS(0), vk.0 as u32).is_err() {
                set_text("Phím F8/F9/F10 đang bị app khác chiếm, hãy tắt app đó rồi mở lại.");
            }
        }
        if TEXT.lock().unwrap().is_empty() { set_text(HINT); }
        thread::spawn(worker);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

// ---------------- khung dịch ----------------

extern "system" fn overlay_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_NCHITTEST => LRESULT(HTCAPTION as isize), // kéo được bằng chuột trái
            WM_EXITSIZEMOVE => { MOVED.store(true, Relaxed); LRESULT(0) }
            WM_NCRBUTTONUP => { MOVED.store(false, Relaxed); layout(h); LRESULT(0) }
            WM_TEXT => { layout(h); LRESULT(0) }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_SELECT => open_select(),
                    HK_PAUSE => {
                        let p = !PAUSED.load(Relaxed);
                        PAUSED.store(p, Relaxed);
                        set_text(if p { "⏸ Tạm dừng · F9 để tiếp tục" } else { "" });
                    }
                    HK_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(h, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                let br = CreateSolidBrush(COLORREF(0x151515));
                FillRect(hdc, &rc, br);
                let _ = DeleteObject(br.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0xFFFFFF));
                let old = SelectObject(hdc, font());
                let mut txt: Vec<u16> = TEXT.lock().unwrap().encode_utf16().collect();
                let mut inner = RECT { left: PAD, top: PAD, right: rc.right - PAD, bottom: rc.bottom - PAD };
                DrawTextW(hdc, &mut txt, &mut inner, DT_WORDBREAK | DT_CENTER);
                SelectObject(hdc, old);
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }
}

/// Đo chữ, co giãn và đặt khung dịch ngay phía trên vùng quét.
unsafe fn layout(h: HWND) {
    let text = TEXT.lock().unwrap().clone();
    if text.is_empty() {
        let _ = ShowWindow(h, SW_HIDE);
        return;
    }
    let region = *REGION.lock().unwrap();
    let maxw = region.map_or(900, |r| (r.right - r.left).max(700));
    let hdc = GetDC(Some(h));
    let old = SelectObject(hdc, font());
    let mut txt: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT { left: 0, top: 0, right: maxw - 2 * PAD, bottom: 0 };
    DrawTextW(hdc, &mut txt, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_CENTER);
    SelectObject(hdc, old);
    ReleaseDC(Some(h), hdc);
    let (w, hh) = (rc.right + 2 * PAD, rc.bottom + 2 * PAD);
    let (x, y) = if MOVED.load(Relaxed) {
        let mut wr = RECT::default();
        let _ = GetWindowRect(h, &mut wr);
        (wr.left, wr.top)
    } else if let Some(r) = region {
        (r.left + (r.right - r.left - w) / 2, (r.top - hh - 6).max(0))
    } else {
        ((GetSystemMetrics(SM_CXSCREEN) - w) / 2, GetSystemMetrics(SM_CYSCREEN) * 3 / 4)
    };
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, w, hh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    let _ = InvalidateRect(Some(h), None, true);
}

// ---------------- chọn vùng ----------------

unsafe fn open_select() {
    let Ok(inst) = GetModuleHandleW(None) else { return };
    let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
    if let Ok(s) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, w!("DichSelect"),
        w!(""), WS_POPUP | WS_VISIBLE, x, y, w, h, None, None, Some(inst.into()), None)
    {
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
                let _ = ReleaseCapture();
                if let Some((a, b)) = DRAG.lock().unwrap().take() {
                    let r = RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) };
                    if r.right - r.left > 10 && r.bottom - r.top > 10 {
                        *REGION.lock().unwrap() = Some(r);
                        MOVED.store(false, Relaxed);
                        set_text("");
                    }
                }
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_RBUTTONUP => { DRAG.lock().unwrap().take(); let _ = DestroyWindow(h); LRESULT(0) }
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
    let engine = match make_engine(&exe_dir()) {
        Ok(e) => e,
        Err(e) => { set_text(&format!("Không khởi động được OCR: {e}")); return; }
    };
    let mut tr = Translator::new(&exe_dir());
    let (mut prev, mut last_ocr, mut last_at) = (0u64, 0u64, Instant::now());
    let (mut last_text, mut last_region) = (String::new(), None);
    loop {
        thread::sleep(POLL);
        if PAUSED.load(Relaxed) { last_ocr = 0; last_text.clear(); continue; }
        let Some(r) = *REGION.lock().unwrap() else { continue };
        if Some(r) != last_region { last_region = Some(r); last_ocr = 0; last_text.clear(); }
        let Ok(px) = capture(r) else { continue };
        let hsh = { let mut s = DefaultHasher::new(); px.hash(&mut s); s.finish() };
        // Chỉ OCR khi ảnh đổi, và đã đứng yên 1 nhịp (chữ hiện dần) hoặc đã quá FORCE_AFTER (nền động).
        let stable = hsh == prev;
        prev = hsh;
        if hsh == last_ocr || !(stable || last_at.elapsed() >= FORCE_AFTER) { continue; }
        last_ocr = hsh;
        last_at = Instant::now();
        let text = match ocr(&engine, &px, r.right - r.left, r.bottom - r.top) {
            Ok(t) => t,
            Err(e) => { set_text(&format!("[lỗi OCR: {e}]")); continue; }
        };
        // OCR nhiễu vài ký tự giữa các lần -> coi như cùng câu, khỏi dịch lại/nháy.
        if lev(&text, &last_text) * 10 <= text.chars().count().max(1) && !last_text.is_empty() { continue; }
        last_text = text.clone();
        set_text(&if text.chars().any(is_cjk) { tr.translate(&text) } else { String::new() });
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
        GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, scr);
        ok?;
    }
    Ok(buf)
}

fn ocr(engine: &OcrEngine, px: &[u8], w: i32, h: i32) -> std::result::Result<String, String> {
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect(); // BGRA -> RGB
    let img = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or("ảnh sai kích thước")?;
    let mut blocks = engine.recognize_all(&image::DynamicImage::ImageRgb8(img), OrderBy::Horizontal)
        .map_err(|e| e.to_string())?;
    blocks.retain(|b| b.confidence >= MIN_SCORE);
    Ok(join_rows(blocks))
}

/// Gom khối chữ thành hàng (tâm lệch < nửa chiều cao chữ), mỗi hàng đọc trái sang phải.
fn join_rows(mut blocks: Vec<OcrBlock>) -> String {
    let cy = |b: &OcrBlock| b.y + b.height / 2.0;
    blocks.sort_by(|a, b| cy(a).total_cmp(&cy(b)));
    let mut rows: Vec<Vec<OcrBlock>> = vec![];
    for b in blocks {
        match rows.last_mut() {
            Some(r) if (cy(&b) - cy(&r[0])).abs() < r[0].height / 2.0 => r.push(b),
            _ => rows.push(vec![b]),
        }
    }
    rows.into_iter()
        .flat_map(|mut r| { r.sort_by(|a, b| a.x.total_cmp(&b.x)); r })
        .map(|b| clean(&b.text))
        .collect()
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
        }
    }

    fn translate(&mut self, src: &str) -> String {
        // Sửa thuật ngữ.txt khi đang chơi là có hiệu lực ngay.
        let m = fs::metadata(&self.gloss_file).and_then(|m| m.modified()).ok();
        if m != self.gloss_mtime {
            self.gloss_mtime = m;
            self.gloss = parse_glossary(&fs::read_to_string(&self.gloss_file).unwrap_or_default());
        }
        // Cache lưu bản có mã giữ chỗ, nên sửa nghĩa thuật ngữ vẫn áp dụng cho câu đã cache.
        let (s, vals) = protect(src, &self.gloss);
        if let Some(v) = self.cache.get(&s) { return restore(v, &vals); }
        match google(&self.agent, &s) {
            Ok(v) => {
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&self.cache_file) {
                    let _ = writeln!(f, "{}\t{}", s.replace(['\t', '\n'], " "), v.replace(['\t', '\n'], " "));
                }
                let out = restore(&v, &vals);
                self.cache.insert(s, v);
                out
            }
            Err(e) => format!("[lỗi dịch: {e}]"),
        }
    }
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
    #[test]
    fn logic() {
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

    /// Trọn vòng OCR + thuật ngữ + dịch trên ảnh BGRA 800x90 (sub0..2.bgra) trong DICH_TEST_DIR.
    /// Cần models\ và onnxruntime.dll ở thư mục gốc repo: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn zh_pipeline_smoke() {
        let dir = PathBuf::from(std::env::var("DICH_TEST_DIR").unwrap());
        let engine = make_engine(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap();
        let mut tr = Translator::new(&dir);
        tr.gloss_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../thuat_ngu.txt");
        for i in 0..3 {
            let px = fs::read(dir.join(format!("sub{i}.bgra"))).unwrap();
            let t0 = Instant::now();
            let text = ocr(&engine, &px, 800, 90).unwrap();
            let t_ocr = t0.elapsed().as_millis();
            let t2 = Instant::now();
            let _ = ocr(&engine, &px, 800, 90).unwrap();
            println!("OCR lần 2 (đã nóng): {}ms", t2.elapsed().as_millis());
            let vi = tr.translate(&text);
            let t_all = t0.elapsed().as_millis();
            let t1 = Instant::now();
            let _ = tr.translate(&text);
            println!("OCR {t_ocr}ms | tổng {t_all}ms | cache {}µs\n  {text}\n  => {vi}", t1.elapsed().as_micros());
            assert!(text.chars().any(is_cjk));
        }
    }
}
