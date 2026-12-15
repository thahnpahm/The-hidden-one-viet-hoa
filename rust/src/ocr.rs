//! Chụp màn hình zero-copy (`ScreenCapturer` dùng lại DIBSection) và bộ OCR PP-OCRv5 trực tiếp qua `ort`
//! (không spin-wait, giới hạn 2 luồng nhẹ nhàng, cache từng dòng ở độ phân giải gốc).

use std::{collections::HashMap, ffi::c_void, mem::size_of, path::Path};

use ort::{
    environment::Environment,
    session::{builder::GraphOptimizationLevel, Session},
    value::TensorRef,
};
use windows::{
    core::Result,
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND, POINT, RECT},
        Graphics::Gdi::{
            BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
            GdiFlush, GetDC, GetMonitorInfoW, MonitorFromWindow, ReleaseDC, SelectObject,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
            MONITORINFO, MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
        },
        UI::WindowsAndMessaging::{
            GetClientRect, GetForegroundWindow, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        },
    },
};

const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const DET_THRESH: f32 = 0.30;
const DET_BOX_THRESH: f32 = 0.55;
const REC_H: usize = 48;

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
            max_side: 960,
            strict_single_char: false,
            max_lines: 60,
        }
    }

    pub fn fullscreen() -> Self {
        Self {
            min_score: 0.62,
            min_box_h: 12.0,
            // 640px chạy det.onnx ~60ms thay vì >140ms, vẫn bắt rõ chữ menu & phụ đề game.
            max_side: 640,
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

/// Động cơ OCR PP-OCRv5 chạy trực tiếp qua `ort`:
/// 1 session det + 1 session rec (tiết kiệm ~150 MB RAM), 2 luồng non-spinning để không giật game.
pub struct OcrEngine {
    _env: Environment,
    det_session: Session,
    rec_session: Session,
    det_input: String,
    det_output: String,
    rec_input: String,
    rec_output: String,
    keys: Vec<String>,
    det_buf: Vec<f32>,
    rec_buf: Vec<f32>,
    visited: Vec<u8>,
    bfs_queue: Vec<(usize, usize)>,
}

/// Nạp ONNX Runtime + model PP-OCRv5 (từ điển 18k chữ, đọc được chữ hiếm như 炁, 醮, 箓).
pub fn make_engine(dir: &Path) -> std::result::Result<OcrEngine, String> {
    let _ = ort::init_from(dir.join("onnxruntime.dll"))
        .map_err(|e| format!("thiếu onnxruntime.dll ({e})"))?;
    let env = ort::init().build().map_err(|e| e.to_string())?;
    let read = |f: &str| {
        std::fs::read(dir.join("models").join(f))
            .map_err(|e| format!("thiếu models\\{f} ({e})"))
    };
    let det_bytes = read("det.onnx")?;
    let rec_bytes = read("rec.onnx")?;
    let dict_bytes = read("dict.txt")?;
    let keys_str = std::str::from_utf8(&dict_bytes).map_err(|e| e.to_string())?;
    let keys: Vec<String> = keys_str.lines().map(|s| s.to_string()).collect();

    let build_sess = |bytes: &[u8]| -> std::result::Result<Session, String> {
        Session::builder(&env)
            .map_err(|e| e.to_string())?
            .with_intra_threads(2)
            .map_err(|e| e.to_string())?
            .with_inter_threads(1)
            .map_err(|e| e.to_string())?
            .with_intra_op_spinning(false)
            .map_err(|e| e.to_string())?
            .with_inter_op_spinning(false)
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .commit_from_memory(bytes)
            .map_err(|e| e.to_string())
    };

    let det_session = build_sess(&det_bytes)?;
    let rec_session = build_sess(&rec_bytes)?;
    let det_input = det_session.inputs()[0].name().to_string();
    let det_output = det_session.outputs()[0].name().to_string();
    let rec_input = rec_session.inputs()[0].name().to_string();
    let rec_output = rec_session.outputs()[0].name().to_string();

    Ok(OcrEngine {
        _env: env,
        det_session,
        rec_session,
        det_input,
        det_output,
        rec_input,
        rec_output,
        keys,
        det_buf: Vec::new(),
        rec_buf: Vec::new(),
        visited: Vec::new(),
        bfs_queue: Vec::new(),
    })
}

/// Bộ chụp màn hình dùng lại `DIBSection` 32-bit, không cấp phát/xóa bitmap GDI mỗi nhịp và bỏ copy kép `GetDIBits`.
pub struct ScreenCapturer {
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl ScreenCapturer {
    pub fn new() -> Self {
        Self {
            mem_dc: HDC::default(),
            bmp: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
        }
    }

    pub fn capture(&mut self, r: RECT) -> Result<&[u8]> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        unsafe {
            let scr = GetDC(None);
            if self.mem_dc.is_invalid() {
                self.mem_dc = CreateCompatibleDC(Some(scr));
                if self.mem_dc.is_invalid() {
                    ReleaseDC(None, scr);
                    return Err(windows::core::Error::from(E_FAIL));
                }
            }
            if self.w != w || self.h != h || self.bits.is_null() {
                self.free_bmp();
                let bi = BITMAPINFO {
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
                let mut ptr: *mut c_void = std::ptr::null_mut();
                let bmp = CreateDIBSection(Some(scr), &bi, DIB_RGB_COLORS, &mut ptr, None, 0)?;
                self.old = SelectObject(self.mem_dc, bmp.into());
                self.bmp = bmp;
                self.bits = ptr as *mut u8;
                self.w = w;
                self.h = h;
            }
            let ok = BitBlt(self.mem_dc, 0, 0, w, h, Some(scr), r.left, r.top, SRCCOPY);
            let _ = GdiFlush();
            ReleaseDC(None, scr);
            ok?;
            let len = (w as usize) * (h as usize) * 4;
            Ok(std::slice::from_raw_parts(self.bits, len))
        }
    }

    unsafe fn free_bmp(&mut self) {
        if !self.bmp.is_invalid() {
            if !self.mem_dc.is_invalid() && !self.old.is_invalid() {
                SelectObject(self.mem_dc, self.old);
            }
            let _ = DeleteObject(self.bmp.into());
            self.bmp = HBITMAP::default();
            self.old = HGDIOBJ::default();
            self.bits = std::ptr::null_mut();
            self.w = 0;
            self.h = 0;
        }
    }
}

impl Drop for ScreenCapturer {
    fn drop(&mut self) {
        unsafe {
            self.free_bmp();
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
        }
    }
}

/// Cache nhận dạng từng dòng theo vùng cắt & hash pixel gốc -> bỏ qua `rec.onnx` cho các dòng HUD/menu không đổi.
#[derive(Default)]
pub struct LineRecCache {
    map: HashMap<(i32, i32, i32, i32, u64), (String, f32)>,
}

impl LineRecCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&self, x0: i32, y0: i32, x1: i32, y1: i32, hash: u64) -> Option<&(String, f32)> {
        self.map.get(&(x0 / 8, y0 / 8, x1 / 8, y1 / 8, hash))
    }

    pub fn insert(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, hash: u64, text: String, score: f32) {
        if self.map.len() >= 256 {
            self.map.clear();
        }
        self.map.insert((x0 / 8, y0 / 8, x1 / 8, y1 / 8, hash), (text, score));
    }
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

/// Băm nhanh mọi pixel trong vùng chữ cắt `[x0..x1, y0..y1]` trên ảnh BGRA gốc (bỏ kênh alpha).
pub fn hash_bgra_crop(px: &[u8], w: i32, h: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> u64 {
    let x0 = x0.clamp(0, w);
    let x1 = x1.clamp(x0, w);
    let y0 = y0.clamp(0, h);
    let y1 = y1.clamp(y0, h);
    let stride = (w as usize) * 4;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for y in y0..y1 {
        let row = &px[(y as usize) * stride..];
        for x in x0..x1 {
            let i = (x as usize) * 4;
            let rgb = (row[i] as u64) | ((row[i + 1] as u64) << 8) | ((row[i + 2] as u64) << 16);
            hash ^= rgb;
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
    }
    hash
}

/// Cắt dải chữ nhỏ `[x0..x1, y0..y1]` từ ảnh BGRA gốc sang RGB độ phân giải đầy đủ.
#[cfg(test)]
pub fn crop_bgra_to_rgb(px: &[u8], w: i32, h: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> (Vec<u8>, u32, u32) {
    let x0 = x0.clamp(0, w);
    let x1 = x1.clamp(x0, w);
    let y0 = y0.clamp(0, h);
    let y1 = y1.clamp(y0, h);
    let cw = (x1 - x0) as u32;
    let ch = (y1 - y0) as u32;
    let mut rgb = Vec::with_capacity((cw as usize) * (ch as usize) * 3);
    let stride = (w as usize) * 4;
    for y in y0..y1 {
        let row_off = (y as usize) * stride + (x0 as usize) * 4;
        for x in 0..(cw as usize) {
            let p = row_off + x * 4;
            rgb.push(px[p + 2]);
            rgb.push(px[p + 1]);
            rgb.push(px[p]);
        }
    }
    (rgb, cw, ch)
}

/// Tính kích thước sau khi thu nhỏ sao cho cạnh dài <= `max_side`.
pub fn scaled_dims(w: i32, h: i32, max_side: i32) -> (u32, u32, f32) {
    if max_side <= 0 || w.max(h) <= max_side {
        return (w as u32, h as u32, 1.0);
    }
    let scale = max_side as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale).round() as i32).max(1);
    let nh = ((h as f32 * scale).round() as i32).max(1);
    (nw as u32, nh as u32, nw as f32 / w as f32)
}

pub fn ocr_with_cache(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    opts: OcrOpts,
    cache: &mut LineRecCache,
) -> std::result::Result<Vec<Para>, String> {
    if w <= 0 || h <= 0 {
        return Err("kích thước vùng quét không hợp lệ".into());
    }

    let boxes = detect_boxes(engine, px, w, h, opts)?;
    let mut lines = join_lines(boxes);
    if lines.len() > opts.max_lines {
        lines.truncate(opts.max_lines);
    }

    for ln in &mut lines {
        let x0 = (ln.l.floor() as i32 - 2).max(0);
        let y0 = (ln.t.floor() as i32 - 2).max(0);
        let x1 = (ln.r.ceil() as i32 + 2).min(w);
        let y1 = (ln.b.ceil() as i32 + 2).min(h);
        if x1 - x0 < 4 || y1 - y0 < 4 {
            continue;
        }

        let chash = hash_bgra_crop(px, w, h, x0, y0, x1, y1);
        let (cleaned, score) = if let Some((cached_t, cached_s)) = cache.get(x0, y0, x1, y1, chash) {
            (cached_t.clone(), *cached_s)
        } else {
            let (t, s) = match recognize_crop(engine, px, w, h, x0, y0, x1, y1) {
                Ok((raw_t, s)) if s >= opts.min_score => (clean(&raw_t), s),
                Ok((_, s)) => (String::new(), s),
                Err(_) => (String::new(), 0.0),
            };
            cache.insert(x0, y0, x1, y1, chash, t.clone(), s);
            (t, s)
        };

        if score >= opts.min_score && !cleaned.is_empty() {
            let cjk_count = cleaned.chars().filter(|&c| is_cjk(c)).count();
            if opts.strict_single_char && cjk_count == 1 && cleaned.chars().count() == 1 && score < 0.78 {
                continue;
            }
            ln.text = cleaned;
        }
    }
    lines.retain(|l| !l.text.is_empty());
    Ok(join_paras(lines))
}

fn detect_boxes(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    opts: OcrOpts,
) -> std::result::Result<Vec<Para>, String> {
    let (nw_u, nh_u, scale) = scaled_dims(w, h, opts.max_side);
    let (nw, nh) = (nw_u as usize, nh_u as usize);
    let pad_w = nw.div_ceil(32).max(1) * 32;
    let pad_h = nh.div_ceil(32).max(1) * 32;
    let plane = pad_w * pad_h;

    engine.det_buf.resize(3 * plane, 0.0);
    for c in 0..3 {
        let fill = -DET_MEAN[c] / DET_STD[c];
        engine.det_buf[c * plane..(c + 1) * plane].fill(fill);
    }

    let src_stride = (w as usize) * 4;
    let inv_sx = w as f32 / nw as f32;
    let inv_sy = h as f32 / nh as f32;
    for dy in 0..nh {
        let sy = ((dy as f32 + 0.5) * inv_sy) as i32;
        let sy = sy.clamp(0, h - 1) as usize;
        let src_row = sy * src_stride;
        let dst_row = dy * pad_w;
        for dx in 0..nw {
            let sx = ((dx as f32 + 0.5) * inv_sx) as i32;
            let sx = sx.clamp(0, w - 1) as usize;
            let sp = src_row + sx * 4;
            let di = dst_row + dx;
            engine.det_buf[di] = (px[sp + 2] as f32 / 255.0 - DET_MEAN[0]) / DET_STD[0];
            engine.det_buf[plane + di] = (px[sp + 1] as f32 / 255.0 - DET_MEAN[1]) / DET_STD[1];
            engine.det_buf[2 * plane + di] = (px[sp] as f32 / 255.0 - DET_MEAN[2]) / DET_STD[2];
        }
    }

    let input_tensor = TensorRef::from_array_view(([1usize, 3, pad_h, pad_w], &engine.det_buf[..]))
        .map_err(|e| e.to_string())?;
    let outputs = engine
        .det_session
        .run(ort::inputs![engine.det_input.as_str() => input_tensor])
        .map_err(|e| e.to_string())?;
    let (shape, probs) = outputs[engine.det_output.as_str()]
        .try_extract_tensor::<f32>()
        .map_err(|e| e.to_string())?;
    if shape.len() < 4 {
        return Err("shape đầu ra det không hợp lệ".into());
    }
    let out_h = shape[2] as usize;
    let out_w = shape[3] as usize;

    // Connected components 4 hướng trên bản đồ xác suất (nhanh hơn find_contours + geo::Buffer hàng chục lần).
    engine.visited.resize(out_h * out_w, 0);
    engine.visited.fill(0);
    engine.bfs_queue.clear();

    let mut boxes = Vec::new();
    let (fw, fh) = (w as f32, h as f32);
    let scale_x = scale;
    let scale_y = nh as f32 / h as f32;

    for y in 0..nh.min(out_h) {
        let row = y * out_w;
        for x in 0..nw.min(out_w) {
            let idx = row + x;
            if engine.visited[idx] != 0 || probs[idx] <= DET_THRESH {
                continue;
            }
            engine.visited[idx] = 1;
            engine.bfs_queue.clear();
            engine.bfs_queue.push((x, y));

            let (mut min_x, mut min_y, mut max_x, mut max_y) = (x, y, x, y);
            let mut prob_sum = 0.0f32;
            let mut count = 0usize;
            let mut q_idx = 0usize;

            while q_idx < engine.bfs_queue.len() {
                let (cx, cy) = engine.bfs_queue[q_idx];
                q_idx += 1;
                let cidx = cy * out_w + cx;
                prob_sum += probs[cidx];
                count += 1;
                min_x = min_x.min(cx);
                min_y = min_y.min(cy);
                max_x = max_x.max(cx);
                max_y = max_y.max(cy);

                if cx > 0 {
                    let ni = cidx - 1;
                    if engine.visited[ni] == 0 && probs[ni] > DET_THRESH {
                        engine.visited[ni] = 1;
                        engine.bfs_queue.push((cx - 1, cy));
                    }
                }
                if cx + 1 < out_w {
                    let ni = cidx + 1;
                    if engine.visited[ni] == 0 && probs[ni] > DET_THRESH {
                        engine.visited[ni] = 1;
                        engine.bfs_queue.push((cx + 1, cy));
                    }
                }
                if cy > 0 {
                    let ni = cidx - out_w;
                    if engine.visited[ni] == 0 && probs[ni] > DET_THRESH {
                        engine.visited[ni] = 1;
                        engine.bfs_queue.push((cx, cy - 1));
                    }
                }
                if cy + 1 < out_h {
                    let ni = cidx + out_w;
                    if engine.visited[ni] == 0 && probs[ni] > DET_THRESH {
                        engine.visited[ni] = 1;
                        engine.bfs_queue.push((cx, cy + 1));
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 3.0 || bh < 3.0 || (prob_sum / count as f32) < DET_BOX_THRESH {
                continue;
            }

            // Mở rộng vùng chữ (unclip DBNet)
            let d = (bw * bh * 1.6) / (2.0 * (bw + bh));
            let pad_x = d;
            let pad_y = d * 0.85;
            let l = (((min_x as f32 - pad_x) / scale_x)).clamp(0.0, fw);
            let t = (((min_y as f32 - pad_y) / scale_y)).clamp(0.0, fh);
            let rr = (((max_x as f32 + 1.0 + pad_x) / scale_x)).clamp(0.0, fw);
            let b = (((max_y as f32 + 1.0 + pad_y) / scale_y)).clamp(0.0, fh);

            if rr - l < 4.0 || b - t < opts.min_box_h {
                continue;
            }
            boxes.push(Para { l, t, r: rr, b, h: b - t, text: String::new() });
            if boxes.len() >= 500 {
                break;
            }
        }
        if boxes.len() >= 500 {
            break;
        }
    }

    Ok(boxes)
}

fn recognize_crop(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> std::result::Result<(String, f32), String> {
    let cw = (x1 - x0).max(1) as f32;
    let ch = (y1 - y0).max(1) as f32;
    let rec_w = ((REC_H as f32 * cw / ch).ceil() as usize).clamp(16, 1024);
    let plane = REC_H * rec_w;
    engine.rec_buf.resize(3 * plane, 0.0);

    let stride = (w as usize) * 4;
    let sx_scale = cw / rec_w as f32;
    let sy_scale = ch / REC_H as f32;

    // Lấy mẫu song tuyến trực tiếp từ BGRA gốc -> NCHW chuẩn hóa [-1, 1] không cần tạo RgbImage trung gian.
    for dy in 0..REC_H {
        let fy = (y0 as f32 + (dy as f32 + 0.5) * sy_scale - 0.5)
            .clamp(y0 as f32, (y1 - 1).min(h - 1) as f32);
        let y_lo = (fy.floor() as i32).clamp(0, h - 1) as usize;
        let y_hi = (y_lo + 1).min((h - 1) as usize);
        let wy = fy - y_lo as f32;
        let wy0 = 1.0 - wy;

        let row0 = y_lo * stride;
        let row1 = y_hi * stride;
        let dst_row = dy * rec_w;

        for dx in 0..rec_w {
            let fx = (x0 as f32 + (dx as f32 + 0.5) * sx_scale - 0.5)
                .clamp(x0 as f32, (x1 - 1).min(w - 1) as f32);
            let x_lo = (fx.floor() as i32).clamp(0, w - 1) as usize;
            let x_hi = (x_lo + 1).min((w - 1) as usize);
            let wx = fx - x_lo as f32;
            let wx0 = 1.0 - wx;

            let p00 = row0 + x_lo * 4;
            let p10 = row0 + x_hi * 4;
            let p01 = row1 + x_lo * 4;
            let p11 = row1 + x_hi * 4;

            let w00 = wy0 * wx0;
            let w10 = wy0 * wx;
            let w01 = wy * wx0;
            let w11 = wy * wx;

            let r = px[p00 + 2] as f32 * w00 + px[p10 + 2] as f32 * w10 + px[p01 + 2] as f32 * w01 + px[p11 + 2] as f32 * w11;
            let g = px[p00 + 1] as f32 * w00 + px[p10 + 1] as f32 * w10 + px[p01 + 1] as f32 * w01 + px[p11 + 1] as f32 * w11;
            let b = px[p00] as f32 * w00 + px[p10] as f32 * w10 + px[p01] as f32 * w01 + px[p11] as f32 * w11;

            let di = dst_row + dx;
            engine.rec_buf[di] = (r / 255.0 - 0.5) * 2.0;
            engine.rec_buf[plane + di] = (g / 255.0 - 0.5) * 2.0;
            engine.rec_buf[2 * plane + di] = (b / 255.0 - 0.5) * 2.0;
        }
    }

    let input_tensor = TensorRef::from_array_view(([1usize, 3, REC_H, rec_w], &engine.rec_buf[..]))
        .map_err(|e| e.to_string())?;
    let outputs = engine
        .rec_session
        .run(ort::inputs![engine.rec_input.as_str() => input_tensor])
        .map_err(|e| e.to_string())?;
    let (shape, slice) = outputs[engine.rec_output.as_str()]
        .try_extract_tensor::<f32>()
        .map_err(|e| e.to_string())?;
    if shape.len() < 3 {
        return Err("shape đầu ra rec không hợp lệ".into());
    }
    Ok(ctc_decode_slice(slice, shape[1] as usize, shape[2] as usize, &engine.keys))
}

/// Giải mã CTC trực tiếp trên slice đầu ra (zero-copy).
pub fn ctc_decode_slice(
    probs: &[f32],
    timesteps: usize,
    num_classes: usize,
    keys: &[String],
) -> (String, f32) {
    let mut text = String::new();
    let mut prev = 0usize;
    let mut sum_prob = 0.0f32;
    let mut count = 0usize;

    for t in 0..timesteps {
        let base = t * num_classes;
        if base + num_classes > probs.len() {
            break;
        }
        let row = &probs[base..base + num_classes];
        let mut best_i = 0usize;
        let mut best_p = f32::NEG_INFINITY;
        for (i, &p) in row.iter().enumerate() {
            if p > best_p {
                best_p = p;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != prev {
            if let Some(tok) = keys.get(best_i - 1) {
                text.push_str(tok);
                sum_prob += best_p;
                count += 1;
            }
        }
        prev = best_i;
    }
    let score = if count == 0 { 0.0 } else { sum_prob / count as f32 };
    (text, score)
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
