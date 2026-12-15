//! Chụp màn hình an toàn (Toàn màn hình / Cửa sổ game / Vùng tự chọn),
//! OCR PaddleOCR PP-OCRv5 tối ưu tốc độ và gom dòng/cụm chữ.

use std::{mem::size_of, path::Path};

use paddleocr_rs_onnx::{OcrEngine, TextRegion};
use windows::{
    core::Result,
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND, POINT, RECT},
        Graphics::Gdi::{
            BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC,
            DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, MonitorFromWindow, ReleaseDC,
            SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO,
            MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
        },
        UI::WindowsAndMessaging::{
            GetClientRect, GetForegroundWindow, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        },
    },
};

#[derive(Clone, Copy, Debug)]
pub struct OcrOpts {
    pub min_score: f32,
    pub min_box_h: f32,
    pub max_side: i32,
    pub strict_single_char: bool,
    pub max_lines: usize,
}

impl OcrOpts {
    pub fn region() -> Self {
        Self {
            min_score: 0.50,
            min_box_h: 2.0,
            max_side: 0,
            strict_single_char: false,
            max_lines: 60,
        }
    }

    pub fn fullscreen() -> Self {
        Self {
            min_score: 0.62,
            min_box_h: 12.0,
            max_side: 1440,
            strict_single_char: true,
            max_lines: 45,
        }
    }
}

/// Một cụm chữ (tọa độ trong vùng quét): một dòng hoặc vài dòng liền nhau như phụ đề 2 dòng.
#[derive(Clone, Debug)]
pub struct Para {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
    pub h: f32,
    pub text: String,
}

/// Nạp ONNX Runtime + model PP-OCRv5 (từ điển 18k chữ, đọc được chữ hiếm như 炁, 醮, 箓).
pub fn make_engine(dir: &Path) -> std::result::Result<OcrEngine, String> {
    let _ = ort::init_from(dir.join("onnxruntime.dll"))
        .map_err(|e| format!("thiếu onnxruntime.dll ({e})"))?;
    let read = |f: &str| {
        std::fs::read(dir.join("models").join(f))
            .map_err(|e| format!("thiếu models\\{f} ({e})"))
    };
    OcrEngine::new(&read("det.onnx")?, &read("rec.onnx")?, &read("dict.txt")?)
        .map_err(|e| e.to_string())
}

/// Lấy khung màn hình chứa cửa sổ đang thao tác (bỏ qua chính cửa sổ overlay/chọn vùng).
pub fn foreground_monitor_rect(own_overlay: HWND, own_select: HWND) -> RECT {
    unsafe {
        let fg = GetForegroundWindow();
        let target = if !fg.is_invalid() && fg != own_overlay && fg != own_select {
            fg
        } else {
            HWND::default()
        };
        let hmon = MonitorFromWindow(target, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }
}

/// Lấy vùng hiển thị (client rect) của cửa sổ game đang mở; trả về `None` nếu cửa sổ quá nhỏ hoặc không hợp lệ.
pub fn foreground_client_rect(own_overlay: HWND, own_select: HWND) -> Option<RECT> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == own_overlay || fg == own_select {
            return None;
        }
        let mut cr = RECT::default();
        if GetClientRect(fg, &mut cr).is_err() {
            return None;
        }
        let (w, h) = (cr.right - cr.left, cr.bottom - cr.top);
        if w < 200 || h < 150 {
            return None;
        }
        let mut tl = POINT { x: cr.left, y: cr.top };
        if !ClientToScreen(fg, &mut tl).as_bool() {
            return None;
        }
        let mon = foreground_monitor_rect(own_overlay, own_select);
        let r = RECT {
            left: tl.x.max(mon.left),
            top: tl.y.max(mon.top),
            right: (tl.x + w).min(mon.right),
            bottom: (tl.y + h).min(mon.bottom),
        };
        if r.right - r.left >= 200 && r.bottom - r.top >= 150 {
            Some(r)
        } else {
            None
        }
    }
}

/// Chụp vùng màn hình vào buffer BGRA dùng lại để tránh cấp phát mới mỗi nhịp.
pub fn capture_into(r: RECT, buf: &mut Vec<u8>) -> Result<()> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return Err(windows::core::Error::from(E_INVALIDARG));
    }
    let need = (w as usize) * (h as usize) * 4;
    if buf.len() != need {
        buf.resize(need, 0);
    }
    unsafe {
        let scr = GetDC(None);
        let mem = CreateCompatibleDC(Some(scr));
        let bmp = CreateCompatibleBitmap(scr, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(scr), r.left, r.top, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SelectObject(mem, old);
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, scr);
        ok?;
        if lines == 0 {
            return Err(windows::core::Error::from(E_FAIL));
        }
    }
    Ok(())
}

/// Hàm băm FNV-1a theo bước điểm ảnh (`pixel_stride = 1` cho vùng nhỏ, `8` cho toàn màn hình).
pub fn hash_frame_strided(px: &[u8], pixel_stride: usize) -> u64 {
    let stride = pixel_stride.max(1);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    if stride == 1 {
        for chunk in px.chunks_exact(8) {
            let v = u64::from_le_bytes(chunk.try_into().unwrap());
            h ^= v;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        for &b in px.chunks_exact(8).remainder() {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        return h;
    }
    let step_bytes = stride * 4;
    for chunk in px.chunks(step_bytes) {
        if chunk.len() >= 4 {
            let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as u64;
            h ^= v;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
    }
    h
}

/// Chuyển BGRA -> RGB và thu nhỏ nếu cạnh lớn vượt quá `max_side` (giúp toàn màn hình 1080p/4K nhẹ hơn nhiều lần).
pub fn bgra_to_rgb_scaled(px: &[u8], w: i32, h: i32, max_side: i32) -> (Vec<u8>, u32, u32, f32) {
    if max_side <= 0 || w.max(h) <= max_side {
        let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        return (rgb, w as u32, h as u32, 1.0);
    }
    let scale = max_side as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale).round() as i32).max(1);
    let nh = ((h as f32 * scale).round() as i32).max(1);
    let actual_scale = nw as f32 / w as f32;
    let mut rgb = Vec::with_capacity((nw as usize) * (nh as usize) * 3);
    let src_stride = (w as usize) * 4;

    for dy in 0..nh {
        let sy = ((dy as f32 + 0.5) / actual_scale) as i32;
        let sy = sy.clamp(0, h - 1) as usize;
        let row_off = sy * src_stride;
        for dx in 0..nw {
            let sx = ((dx as f32 + 0.5) / actual_scale) as i32;
            let sx = sx.clamp(0, w - 1) as usize;
            let p = row_off + sx * 4;
            rgb.push(px[p + 2]);
            rgb.push(px[p + 1]);
            rgb.push(px[p]);
        }
    }
    (rgb, nw as u32, nh as u32, actual_scale)
}

#[allow(dead_code)]
pub fn ocr(engine: &OcrEngine, px: &[u8], w: i32, h: i32) -> std::result::Result<Vec<Para>, String> {
    ocr_with_opts(engine, px, w, h, OcrOpts::region())
}

pub fn ocr_with_opts(
    engine: &OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    opts: OcrOpts,
) -> std::result::Result<Vec<Para>, String> {
    if w <= 0 || h <= 0 {
        return Err("kích thước vùng quét không hợp lệ".into());
    }
    let (rgb, sw, sh, scale) = bgra_to_rgb_scaled(px, w, h, opts.max_side);
    let img = image::RgbImage::from_raw(sw, sh, rgb).ok_or("ảnh sai kích thước")?;
    let img = image::DynamicImage::ImageRgb8(img);
    let (fw, fh) = (sw as f32, sh as f32);

    let boxes: Vec<Para> = engine
        .detect_text_regions(&img)
        .map_err(|e| e.to_string())?
        .iter()
        .filter_map(|r| {
            let (xs, ys) = (r.bbox.map(|p| p[0]), r.bbox.map(|p| p[1]));
            let l = xs.into_iter().fold(f32::MAX, f32::min).clamp(0.0, fw);
            let t = ys.into_iter().fold(f32::MAX, f32::min).clamp(0.0, fh);
            let rr = xs.into_iter().fold(f32::MIN, f32::max).clamp(0.0, fw);
            let b = ys.into_iter().fold(f32::MIN, f32::max).clamp(0.0, fh);
            if rr - l < 2.0 || (b - t) / scale < opts.min_box_h {
                return None;
            }
            Some(Para { l, t, r: rr, b, h: b - t, text: String::new() })
        })
        .collect();

    let mut lines = join_lines(boxes);
    if lines.len() > opts.max_lines {
        lines.truncate(opts.max_lines);
    }

    for ln in &mut lines {
        let region = TextRegion {
            bbox: [[ln.l, ln.t], [ln.r, ln.t], [ln.r, ln.b], [ln.l, ln.b]],
            confidence: 1.0,
        };
        if let Ok(d) = engine.recognize_text(&img, &region) {
            if d.score >= opts.min_score {
                let cleaned = clean(&d.text);
                let cjk_count = cleaned.chars().filter(|&c| is_cjk(c)).count();
                // Khi quét toàn màn hình, bỏ chữ Hán đơn lẻ kém tin cậy (nhiễu họa tiết nền 3D).
                if opts.strict_single_char && cjk_count == 1 && cleaned.chars().count() == 1 && d.score < 0.78 {
                    continue;
                }
                ln.text = cleaned;
            }
        }
    }
    lines.retain(|l| !l.text.is_empty());

    // Quy đổi ngược tọa độ về pixel màn hình gốc
    if (scale - 1.0).abs() > f32::EPSILON {
        let inv = 1.0 / scale;
        for ln in &mut lines {
            ln.l *= inv;
            ln.t *= inv;
            ln.r *= inv;
            ln.b *= inv;
            ln.h *= inv;
        }
    }
    Ok(join_paras(lines))
}

fn merge(a: Para, b: Para) -> Para {
    let sep = if a.text.ends_with(|c: char| c.is_ascii_alphanumeric())
        && b.text.starts_with(|c: char| c.is_ascii_alphanumeric())
    {
        " "
    } else {
        ""
    };
    Para {
        l: a.l.min(b.l),
        t: a.t.min(b.t),
        r: a.r.max(b.r),
        b: a.b.max(b.b),
        h: a.h.max(b.h),
        text: a.text + sep + &b.text,
    }
}

/// Cỡ chữ gần bằng nhau (đối xứng: 30/20 và 20/30 như nhau).
fn similar(a: f32, b: f32) -> bool {
    a.max(b) / a.min(b).max(1.0) < 1.35
}

/// Bước 1: các khối cùng hàng, sát nhau và cùng cỡ chữ -> một dòng.
pub fn join_lines(mut items: Vec<Para>) -> Vec<Para> {
    let cy = |p: &Para| (p.t + p.b) / 2.0;
    items.sort_by(|a, b| cy(a).total_cmp(&cy(b)));
    let mut rows: Vec<Vec<Para>> = vec![];
    for p in items {
        let hit = rows.iter_mut().rev().find(|r| {
            (cy(&p) - cy(&r[0])).abs() < p.h.min(r[0].h) / 2.0 && similar(p.h, r[0].h)
        });
        match hit {
            Some(r) => r.push(p),
            None => rows.push(vec![p]),
        }
    }
    let mut lines: Vec<Para> = vec![];
    for mut row in rows {
        row.sort_by(|a, b| a.l.total_cmp(&b.l));
        let mut cur: Option<Para> = None;
        for p in row {
            cur = Some(match cur {
                Some(c) if p.l - c.r < c.h.min(p.h) * 1.5 => merge(c, p),
                Some(c) => {
                    lines.push(c);
                    p
                }
                None => p,
            });
        }
        lines.extend(cur);
    }
    lines
}

/// Bước 2: dòng ngay bên dưới, chồng lấn theo chiều ngang và cùng cỡ chữ -> cùng cụm (phụ đề 2 dòng).
pub fn join_paras(mut lines: Vec<Para>) -> Vec<Para> {
    lines.sort_by(|a, b| a.t.total_cmp(&b.t));
    let mut paras: Vec<Para> = vec![];
    for ln in lines {
        let near = paras.iter_mut().find(|p| {
            let (gap, h) = (ln.t - p.b, ln.h.min(p.h));
            gap > -h / 2.0 && gap < h * 0.1 && ln.l < p.r && ln.r > p.l && similar(ln.h, p.h)
        });
        match near {
            Some(p) => *p = merge(p.clone(), ln),
            None => paras.push(ln),
        }
    }
    paras
}

pub fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

/// Chỉ bỏ dấu cách sát chữ Hán; vẫn giữ khoảng trắng giữa các từ Latin/số trong câu hỗn hợp.
pub fn clean(s: &str) -> String {
    if !s.chars().any(is_cjk) {
        return s.trim().to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            let prev = out.chars().next_back();
            let next = chars[i + 1..].iter().copied().find(|ch| !ch.is_whitespace());
            let (Some(p), Some(n)) = (prev, next) else { continue };
            if (p.is_ascii_alphanumeric() || is_ascii_sym(p))
                && (n.is_ascii_alphanumeric() || is_ascii_sym(n))
                && !out.ends_with(' ')
            {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_ascii_sym(c: char) -> bool {
    matches!(c, '+' | '-' | '/' | ':' | '.' | '%')
}

pub fn lev(a: &str, b: &str) -> usize {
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
