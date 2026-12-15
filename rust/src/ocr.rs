//! Chụp màn hình an toàn, OCR PaddleOCR PP-OCRv5 và gom dòng/cụm chữ.

use std::path::Path;

use paddleocr_rs_onnx::{OcrEngine, TextRegion};
use windows::{
    core::Result,
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, RECT},
        Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
            GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, SRCCOPY,
        },
    },
};

const MIN_SCORE: f32 = 0.5;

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

/// Chụp vùng màn hình vào buffer BGRA dùng lại để tránh cấp phát mới mỗi 120ms.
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

/// Hàm băm FNV-1a theo khối 8 byte (nhanh hơn SipHash trên ảnh lớn hàng chục lần).
pub fn hash_frame(px: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in px.chunks_exact(8) {
        let v = u64::from_le_bytes(chunk.try_into().unwrap());
        h ^= v;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    for &b in px.chunks_exact(8).remainder() {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

pub fn ocr(engine: &OcrEngine, px: &[u8], w: i32, h: i32) -> std::result::Result<Vec<Para>, String> {
    if w <= 0 || h <= 0 {
        return Err("kích thước vùng quét không hợp lệ".into());
    }
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let img = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or("ảnh sai kích thước")?;
    let img = image::DynamicImage::ImageRgb8(img);
    let (fw, fh) = (w as f32, h as f32);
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
            if rr - l < 2.0 || b - t < 2.0 {
                return None;
            }
            Some(Para { l, t, r: rr, b, h: b - t, text: String::new() })
        })
        .collect();

    let mut lines = join_lines(boxes);
    for ln in &mut lines {
        let region = TextRegion {
            bbox: [[ln.l, ln.t], [ln.r, ln.t], [ln.r, ln.b], [ln.l, ln.b]],
            confidence: 1.0,
        };
        if let Ok(d) = engine.recognize_text(&img, &region) {
            if d.score >= MIN_SCORE {
                ln.text = clean(&d.text);
            }
        }
    }
    lines.retain(|l| !l.text.is_empty());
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
/// Tìm trên các hàng đã tạo gần nhất (không chỉ `last_mut`) để số to xen giữa không phá hàng chữ nhỏ.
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

/// Chỉ bỏ dấu cách sát chữ Hán; vẫn giữ khoảng trắng giữa các từ Latin/số trong câu hỗn hợp
/// (vd `"按 Left Shift 闪避"` -> `"按Left Shift闪避"`).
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
