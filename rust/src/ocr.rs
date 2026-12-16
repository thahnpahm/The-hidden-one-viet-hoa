//! Bộ OCR PP-OCRv5 trực tiếp qua `ort`:
//! - Tải model `.opt.onnx` tối ưu sẵn & tự nhận model `_int8.onnx` nếu có, từ điển `DictTable` 1 lần cấp phát
//! - Lưới ô thay đổi 16×9 (`TileGridTracker`) chỉ quét lại vùng biến đổi (bỏ qua nhiễu TAA/dither)
//! - Thu nhỏ box-filter (area average) + bảng tra LUT 256 phần tử cho nét chữ Hán sắc nét
//! - Nhận dạng theo lô (`REC_BATCH_MAX = 8`) chia xô chiều rộng cố định + `LineRecCache` LRU dung sai nhiễu
//! - Ưu tiên giữ phụ đề đáy màn hình khi nhiều cụm chữ vượt giới hạn dòng

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use ort::{
    environment::Environment,
    session::{builder::GraphOptimizationLevel, Session},
    value::TensorRef,
};
use windows::Win32::Foundation::RECT;

const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const DET_THRESH: f32 = 0.30;
const DET_BOX_THRESH: f32 = 0.55;
const REC_H: usize = 48;
const REC_BATCH_MAX: usize = 8;
const REC_BUCKETS: [usize; 8] = [64, 128, 192, 256, 384, 512, 768, 1024];

pub const TILE_COLS: usize = 16;
pub const TILE_ROWS: usize = 9;
const TILE_COUNT: usize = TILE_COLS * TILE_ROWS;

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

/// Bảng từ điển phẳng (1 vùng nhớ liên tục thay vì 18.385 `String` rời rạc).
pub struct DictTable {
    data: String,
    spans: Vec<(u32, u16)>,
}

impl DictTable {
    pub fn from_str(s: &str) -> Self {
        let mut data = String::with_capacity(s.len());
        let mut spans = Vec::with_capacity(18_500);
        for line in s.lines() {
            let start = data.len() as u32;
            let len = line.len().min(u16::MAX as usize) as u16;
            data.push_str(&line[..len as usize]);
            spans.push((start, len));
        }
        Self { data, spans }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&str> {
        let &(start, len) = self.spans.get(idx)?;
        let s = start as usize;
        Some(&self.data[s..s + len as usize])
    }

    #[cfg(test)]
    pub fn from_slice(keys: &[String]) -> Self {
        let joined = keys.join("\n");
        Self::from_str(&joined)
    }
}

/// Động cơ OCR PP-OCRv5 chạy trực tiếp qua `ort`: 2 luồng non-spinning, LUT chuẩn hóa & batch `rec`.
pub struct OcrEngine {
    _env: Environment,
    det_session: Session,
    rec_session: Session,
    det_input: String,
    det_output: String,
    rec_input: String,
    rec_output: String,
    keys: DictTable,
    det_lut: [[f32; 256]; 3],
    rec_lut: [f32; 256],
    det_buf: Vec<f32>,
    rec_buf: Vec<f32>,
    visited: Vec<u8>,
    bfs_queue: Vec<(usize, usize)>,
}

fn pick_model_path(models_dir: &Path, stem: &str) -> std::result::Result<(PathBuf, PathBuf), String> {
    let int8 = models_dir.join(format!("{stem}_int8.onnx"));
    if int8.is_file() {
        return Ok((int8, models_dir.join(format!("{stem}_int8.opt.onnx"))));
    }
    let fp32 = models_dir.join(format!("{stem}.onnx"));
    if fp32.is_file() {
        return Ok((fp32, models_dir.join(format!("{stem}.opt.onnx"))));
    }
    Err(format!("thiếu models\\{stem}.onnx"))
}

fn opt_cache_is_fresh(src: &Path, opt: &Path) -> bool {
    let (Ok(sm), Ok(om)) = (fs::metadata(src), fs::metadata(opt)) else { return false };
    if om.len() < 1024 {
        return false;
    }
    match (sm.modified(), om.modified()) {
        (Ok(st), Ok(ot)) => ot >= st,
        _ => false,
    }
}

fn build_session(env: &Environment, src: &Path, opt: &Path) -> std::result::Result<Session, String> {
    let make_base = |lvl: GraphOptimizationLevel| -> std::result::Result<_, String> {
        Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_intra_threads(2)
            .map_err(|e| e.to_string())?
            .with_inter_threads(1)
            .map_err(|e| e.to_string())?
            .with_intra_op_spinning(false)
            .map_err(|e| e.to_string())?
            .with_inter_op_spinning(false)
            .map_err(|e| e.to_string())?
            .with_optimization_level(lvl)
            .map_err(|e| e.to_string())
    };

    if opt_cache_is_fresh(src, opt) {
        if let Ok(mut b) = make_base(GraphOptimizationLevel::Disable) {
            if let Ok(sess) = b.commit_from_file(opt) {
                return Ok(sess);
            }
        }
        if let Ok(bytes) = fs::read(opt) {
            if let Ok(mut b) = make_base(GraphOptimizationLevel::Disable) {
                if let Ok(sess) = b.commit_from_memory(&bytes) {
                    return Ok(sess);
                }
            }
        }
    }

    // Chạy tối ưu Level3 và lưu lại `*.opt.onnx` cho các lần mở sau (bỏ qua lỗi nếu thư mục chỉ đọc).
    if let Ok(b) = make_base(GraphOptimizationLevel::Level3) {
        if let Ok(mut b_opt) = b.with_optimized_model_path(opt) {
            if let Ok(sess) = b_opt.commit_from_file(src) {
                return Ok(sess);
            }
        }
    }
    if let Ok(mut b) = make_base(GraphOptimizationLevel::Level3) {
        if let Ok(sess) = b.commit_from_file(src) {
            return Ok(sess);
        }
    }
    // Dự phòng cuối cùng khi đường dẫn chứa Unicode làm C++ loader từ chối: đọc qua Rust `fs::read`.
    let bytes = fs::read(src).map_err(|e| format!("không đọc được {} ({e})", src.display()))?;
    make_base(GraphOptimizationLevel::Level3)?
        .commit_from_memory(&bytes)
        .map_err(|e| e.to_string())
}

fn build_luts() -> ([[f32; 256]; 3], [f32; 256]) {
    let mut det_lut = [[0.0f32; 256]; 3];
    let mut rec_lut = [0.0f32; 256];
    for v in 0..256 {
        let f = v as f32 / 255.0;
        for c in 0..3 {
            det_lut[c][v] = (f - DET_MEAN[c]) / DET_STD[c];
        }
        rec_lut[v] = (f - 0.5) * 2.0;
    }
    (det_lut, rec_lut)
}

/// Nạp ONNX Runtime + model PP-OCRv5 (từ điển 18k chữ, đọc được chữ hiếm như 炁, 醮, 箓).
pub fn make_engine(dir: &Path) -> std::result::Result<OcrEngine, String> {
    let _ = ort::init_from(dir.join("onnxruntime.dll"))
        .map_err(|e| format!("thiếu onnxruntime.dll ({e})"))?;
    let env = ort::init().build().map_err(|e| e.to_string())?;
    let models_dir = dir.join("models");
    let (det_src, det_opt) = pick_model_path(&models_dir, "det")?;
    let (rec_src, rec_opt) = pick_model_path(&models_dir, "rec")?;
    let dict_str = fs::read_to_string(models_dir.join("dict.txt"))
        .map_err(|e| format!("thiếu models\\dict.txt ({e})"))?;
    let keys = DictTable::from_str(&dict_str);
    drop(dict_str);

    let det_session = build_session(&env, &det_src, &det_opt)?;
    let rec_session = build_session(&env, &rec_src, &rec_opt)?;
    let det_input = det_session.inputs()[0].name().to_string();
    let det_output = det_session.outputs()[0].name().to_string();
    let rec_input = rec_session.inputs()[0].name().to_string();
    let rec_output = rec_session.outputs()[0].name().to_string();
    let (det_lut, rec_lut) = build_luts();

    Ok(OcrEngine {
        _env: env,
        det_session,
        rec_session,
        det_input,
        det_output,
        rec_input,
        rec_output,
        keys,
        det_lut,
        rec_lut,
        det_buf: Vec::new(),
        rec_buf: Vec::new(),
        visited: Vec::new(),
        bfs_queue: Vec::new(),
    })
}

/// Chọn mốc chiều rộng cố định (`bucket`) gần nhất >= `raw_w` để giữ memory arena ORT gọn và chạy được theo lô.
pub fn rec_width_bucket(raw_w: usize) -> usize {
    let clamped = raw_w.clamp(16, 1024);
    for &b in &REC_BUCKETS {
        if clamped <= b {
            return b;
        }
    }
    1024
}

// ---------------- Lưới ô thay đổi 16×9 & Cache từng dòng LRU ----------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileDiff {
    Clean,
    Partial(RECT),
    Full,
}

/// Theo dõi 16×9 ô ảnh lượng tử hóa (±4 LSB không làm bẩn ô) để khoanh đúng vùng đổi chữ thay vì `det` toàn màn hình.
pub struct TileGridTracker {
    hashes: [u64; TILE_COUNT],
    w: i32,
    h: i32,
    valid: bool,
    pub cached_lines: Vec<Para>,
}

impl Default for TileGridTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl TileGridTracker {
    pub fn new() -> Self {
        Self {
            hashes: [0; TILE_COUNT],
            w: 0,
            h: 0,
            valid: false,
            cached_lines: Vec::new(),
        }
    }

    pub fn invalidate(&mut self) {
        self.valid = false;
        self.w = 0;
        self.h = 0;
        self.cached_lines.clear();
    }

    pub fn diff_and_update(&mut self, px: &[u8], w: i32, h: i32) -> TileDiff {
        if w <= 0 || h <= 0 || px.len() < (w as usize) * (h as usize) * 4 {
            self.invalidate();
            return TileDiff::Full;
        }

        let mut next = [0xcbf2_9ce4_8422_2325u64; TILE_COUNT];
        let stride = (w as usize) * 4;
        let step_x = (w / (TILE_COLS as i32 * 8)).max(1) as usize;
        let step_y = (h / (TILE_ROWS as i32 * 8)).max(1) as usize;

        for ty in 0..TILE_ROWS {
            let y0 = (ty as i32 * h) / TILE_ROWS as i32;
            let y1 = ((ty as i32 + 1) * h) / TILE_ROWS as i32;
            for tx in 0..TILE_COLS {
                let x0 = (tx as i32 * w) / TILE_COLS as i32;
                let x1 = ((tx as i32 + 1) * w) / TILE_COLS as i32;
                let mut hv: u64 = 0xcbf2_9ce4_8422_2325;
                let mut y = y0 as usize;
                while y < y1 as usize {
                    let row = &px[y * stride..];
                    let mut x = x0 as usize;
                    while x < x1 as usize {
                        let p = x * 4;
                        let q = ((row[p] >> 3) as u64)
                            | (((row[p + 1] >> 3) as u64) << 5)
                            | (((row[p + 2] >> 3) as u64) << 10);
                        hv ^= q;
                        hv = hv.wrapping_mul(0x1000_0000_01b3);
                        x += step_x;
                    }
                    y += step_y;
                }
                next[ty * TILE_COLS + tx] = hv;
            }
        }

        if !self.valid || self.w != w || self.h != h {
            self.hashes = next;
            self.w = w;
            self.h = h;
            self.valid = true;
            self.cached_lines.clear();
            return TileDiff::Full;
        }

        let mut dirty_cnt = 0usize;
        let (mut min_tx, mut min_ty, mut max_tx, mut max_ty) = (TILE_COLS, TILE_ROWS, 0usize, 0usize);
        for ty in 0..TILE_ROWS {
            for tx in 0..TILE_COLS {
                let i = ty * TILE_COLS + tx;
                if next[i] != self.hashes[i] {
                    dirty_cnt += 1;
                    min_tx = min_tx.min(tx);
                    min_ty = min_ty.min(ty);
                    max_tx = max_tx.max(tx);
                    max_ty = max_ty.max(ty);
                }
            }
        }
        self.hashes = next;

        if dirty_cnt == 0 {
            return TileDiff::Clean;
        }
        if dirty_cnt * 100 >= TILE_COUNT * 55 {
            return TileDiff::Full;
        }

        let mut r = RECT {
            left: ((min_tx as i32 * w) / TILE_COLS as i32 - 24).max(0),
            top: ((min_ty as i32 * h) / TILE_ROWS as i32 - 24).max(0),
            right: (((max_tx as i32 + 1) * w) / TILE_COLS as i32 + 24).min(w),
            bottom: (((max_ty as i32 + 1) * h) / TILE_ROWS as i32 + 24).min(h),
        };
        // Mở rộng để không cắt đôi dòng chữ cũ đang nằm vắt ngang mép ô thay đổi.
        for ln in &self.cached_lines {
            let lx0 = ln.l.floor() as i32;
            let ly0 = ln.t.floor() as i32;
            let lx1 = ln.r.ceil() as i32;
            let ly1 = ln.b.ceil() as i32;
            if lx1 > r.left && lx0 < r.right && ly1 > r.top && ly0 < r.bottom {
                r.left = r.left.min((lx0 - 16).max(0));
                r.top = r.top.min((ly0 - 16).max(0));
                r.right = r.right.max((lx1 + 16).min(w));
                r.bottom = r.bottom.max((ly1 + 16).min(h));
            }
        }

        // Bảo đảm crop đủ lớn (>= 64px) cho DBNet.
        if r.right - r.left < 64 && w >= 64 {
            let cx = (r.left + r.right) / 2;
            r.left = (cx - 32).clamp(0, w - 64);
            r.right = (r.left + 64).min(w);
        }
        if r.bottom - r.top < 64 && h >= 64 {
            let cy = (r.top + r.bottom) / 2;
            r.top = (cy - 32).clamp(0, h - 64);
            r.bottom = (r.top + 64).min(h);
        }

        let roi_area = ((r.right - r.left).max(0) as i64) * ((r.bottom - r.top).max(0) as i64);
        let full_area = (w as i64) * (h as i64);
        if roi_area * 100 >= full_area * 65 {
            TileDiff::Full
        } else {
            TileDiff::Partial(r)
        }
    }
}

/// Cache nhận dạng từng dòng LRU dung sai nhiễu (`LineRecCache`): chịu được rung 3D/±4 LSB & xê dịch nhẹ ±12px.
#[derive(Default)]
pub struct LineRecCache {
    map: HashMap<(i32, i32, i32, i32, u64), (String, f32, u64)>,
    tick: u64,
}

impl LineRecCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.tick = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, hash: u64) -> Option<(String, f32)> {
        let key = (x0 / 12, y0 / 12, x1 / 12, y1 / 12, hash);
        self.tick = self.tick.wrapping_add(1);
        let cur = self.tick;
        let entry = self.map.get_mut(&key)?;
        entry.2 = cur;
        Some((entry.0.clone(), entry.1))
    }

    pub fn insert(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, hash: u64, text: String, score: f32) {
        const CAP: usize = 512;
        if self.map.len() >= CAP {
            let mut entries: Vec<_> = self.map.iter().map(|(&k, v)| (k, v.2)).collect();
            entries.sort_unstable_by_key(|&(_, t)| t);
            for (k, _) in entries.into_iter().take(128) {
                self.map.remove(&k);
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.map.insert(
            (x0 / 12, y0 / 12, x1 / 12, y1 / 12, hash),
            (text, score, self.tick),
        );
    }
}

/// Hàm băm FNV-1a theo bước điểm ảnh (`pixel_stride = 1` cho vùng nhỏ, `8` cho toàn màn hình, bỏ kênh alpha).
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
        if chunk.len() >= 3 {
            let v = (chunk[0] as u64) | ((chunk[1] as u64) << 8) | ((chunk[2] as u64) << 16);
            h ^= v;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
    }
    h
}

/// Băm nhanh mọi pixel trong vùng chữ cắt `[x0..x1, y0..y1]` trên ảnh BGRA gốc (bỏ kênh alpha).
#[cfg(test)]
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

/// Băm lượng tử hóa (`>> 3`) cho `LineRecCache` để tránh miss khi nền 3D phía sau chữ bán trong suốt dao động nhẹ.
pub fn hash_bgra_crop_quantized(px: &[u8], w: i32, h: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> u64 {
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
            let rgb = ((row[i] >> 3) as u64)
                | (((row[i + 1] >> 3) as u64) << 5)
                | (((row[i + 2] >> 3) as u64) << 10);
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

/// Khi số dòng quá `max_lines`, ưu tiên giữ **phụ đề vùng đáy màn hình** (35% dưới) và chữ lớn trước thay vì cắt mất đuôi.
pub fn truncate_prioritizing_subtitles(lines: &mut Vec<Para>, frame_h: f32, max_lines: usize) {
    if lines.len() <= max_lines {
        return;
    }
    let bot_y = frame_h * 0.65;
    let mid_y = frame_h * 0.30;
    lines.sort_by(|a, b| {
        let tier = |p: &Para| -> u8 {
            let cy = (p.t + p.b) * 0.5;
            if cy >= bot_y { 0 } else if cy >= mid_y { 1 } else { 2 }
        };
        tier(a)
            .cmp(&tier(b))
            .then_with(|| b.h.total_cmp(&a.h))
            .then_with(|| (b.r - b.l).total_cmp(&(a.r - a.l)))
    });
    lines.truncate(max_lines);
    let cy = |p: &Para| (p.t + p.b) * 0.5;
    lines.sort_by(|a, b| cy(a).total_cmp(&cy(b)).then_with(|| a.l.total_cmp(&b.l)));
}

pub fn ocr_with_tiles(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    opts: OcrOpts,
    cache: &mut LineRecCache,
    tracker: &mut TileGridTracker,
    allow_partial: bool,
) -> std::result::Result<Vec<Para>, String> {
    if w <= 0 || h <= 0 {
        return Err("kích thước vùng quét không hợp lệ".into());
    }

    let diff = if allow_partial {
        tracker.diff_and_update(px, w, h)
    } else {
        tracker.invalidate();
        TileDiff::Full
    };

    let mut lines = match diff {
        TileDiff::Clean if !tracker.cached_lines.is_empty() => tracker.cached_lines.clone(),
        TileDiff::Partial(dirty_r) if !tracker.cached_lines.is_empty() => {
            let kept: Vec<Para> = tracker
                .cached_lines
                .iter()
                .filter(|ln| {
                    !(ln.r > dirty_r.left as f32
                        && ln.l < dirty_r.right as f32
                        && ln.b > dirty_r.top as f32
                        && ln.t < dirty_r.bottom as f32)
                })
                .cloned()
                .collect();

            let mut part_opts = opts;
            part_opts.max_side = opts.max_side.max(960);
            let boxes = detect_boxes_roi(
                engine,
                px,
                w,
                h,
                dirty_r.left,
                dirty_r.top,
                dirty_r.right,
                dirty_r.bottom,
                part_opts,
            )?;
            let mut new_lines = join_lines(boxes);
            recognize_lines(engine, px, w, h, opts, cache, &mut new_lines);
            let mut merged = kept;
            merged.extend(new_lines);
            truncate_prioritizing_subtitles(&mut merged, h as f32, opts.max_lines);
            merged
        }
        _ => {
            let boxes = detect_boxes_roi(engine, px, w, h, 0, 0, w, h, opts)?;
            let mut full_lines = join_lines(boxes);
            truncate_prioritizing_subtitles(&mut full_lines, h as f32, opts.max_lines);
            recognize_lines(engine, px, w, h, opts, cache, &mut full_lines);
            full_lines
        }
    };

    lines.retain(|l| !l.text.is_empty());
    if allow_partial {
        tracker.cached_lines = lines.clone();
    }
    Ok(join_paras(lines))
}

struct PendingRec {
    line_idx: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    qhash: u64,
    raw_w: usize,
    bucket_w: usize,
}

fn recognize_lines(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    opts: OcrOpts,
    cache: &mut LineRecCache,
    lines: &mut [Para],
) {
    let mut pending: Vec<PendingRec> = Vec::new();
    for (idx, ln) in lines.iter_mut().enumerate() {
        let x0 = (ln.l.floor() as i32 - 2).max(0);
        let y0 = (ln.t.floor() as i32 - 2).max(0);
        let x1 = (ln.r.ceil() as i32 + 2).min(w);
        let y1 = (ln.b.ceil() as i32 + 2).min(h);
        if x1 - x0 < 4 || y1 - y0 < 4 {
            continue;
        }
        let qhash = hash_bgra_crop_quantized(px, w, h, x0, y0, x1, y1);
        if let Some((cached_t, cached_s)) = cache.get(x0, y0, x1, y1, qhash) {
            apply_rec_result(ln, &cached_t, cached_s, opts);
        } else {
            let cw = (x1 - x0).max(1) as f32;
            let ch = (y1 - y0).max(1) as f32;
            let raw_w = ((REC_H as f32 * cw / ch).ceil() as usize).clamp(16, 1024);
            let bucket_w = rec_width_bucket(raw_w);
            pending.push(PendingRec {
                line_idx: idx,
                x0,
                y0,
                x1,
                y1,
                qhash,
                raw_w,
                bucket_w,
            });
        }
    }

    if pending.is_empty() {
        return;
    }

    // Gom các dòng chưa cache theo xô `bucket_w` để chạy nhiều dòng một lượt (`REC_BATCH_MAX = 8`).
    pending.sort_unstable_by_key(|p| p.bucket_w);
    let mut start = 0usize;
    while start < pending.len() {
        let bw = pending[start].bucket_w;
        let mut end = start + 1;
        while end < pending.len() && pending[end].bucket_w == bw && (end - start) < REC_BATCH_MAX {
            end += 1;
        }
        let batch = &pending[start..end];
        match recognize_batch_slice(engine, px, w, h, batch, bw) {
            Ok(results) => {
                for (item, (raw_t, score)) in batch.iter().zip(results) {
                    let cleaned = if score >= opts.min_score { clean(&raw_t) } else { String::new() };
                    cache.insert(item.x0, item.y0, item.x1, item.y1, item.qhash, cleaned.clone(), score);
                    apply_rec_result(&mut lines[item.line_idx], &cleaned, score, opts);
                }
            }
            Err(_) => {
                for item in batch {
                    cache.insert(item.x0, item.y0, item.x1, item.y1, item.qhash, String::new(), 0.0);
                }
            }
        }
        start = end;
    }
}

fn apply_rec_result(ln: &mut Para, cleaned: &str, score: f32, opts: OcrOpts) {
    if score >= opts.min_score && !cleaned.is_empty() {
        let cjk_count = cleaned.chars().filter(|&c| is_cjk(c)).count();
        if opts.strict_single_char && cjk_count == 1 && cleaned.chars().count() == 1 && score < 0.78 {
            return;
        }
        ln.text = cleaned.to_string();
    }
}

fn detect_boxes_roi(
    engine: &mut OcrEngine,
    px: &[u8],
    frame_w: i32,
    frame_h: i32,
    rx0: i32,
    ry0: i32,
    rx1: i32,
    ry1: i32,
    opts: OcrOpts,
) -> std::result::Result<Vec<Para>, String> {
    let rx0 = rx0.clamp(0, frame_w);
    let ry0 = ry0.clamp(0, frame_h);
    let rx1 = rx1.clamp(rx0 + 1, frame_w);
    let ry1 = ry1.clamp(ry0 + 1, frame_h);
    let roi_w = rx1 - rx0;
    let roi_h = ry1 - ry0;

    let (nw_u, nh_u, scale) = scaled_dims(roi_w, roi_h, opts.max_side);
    let (nw, nh) = (nw_u as usize, nh_u as usize);
    let pad_w = nw.div_ceil(32).max(1) * 32;
    let pad_h = nh.div_ceil(32).max(1) * 32;
    let plane = pad_w * pad_h;

    engine.det_buf.resize(3 * plane, 0.0);
    let pad_fills = [-DET_MEAN[0] / DET_STD[0], -DET_MEAN[1] / DET_STD[1], -DET_MEAN[2] / DET_STD[2]];

    // Chỉ tô viền padding phải & dưới thay vì ghi đè toàn bộ buffer.
    if pad_w > nw {
        for c in 0..3 {
            let pf = pad_fills[c];
            let base = c * plane;
            for dy in 0..nh {
                let row = base + dy * pad_w;
                engine.det_buf[row + nw..row + pad_w].fill(pf);
            }
        }
    }
    if pad_h > nh {
        for c in 0..3 {
            let base = c * plane;
            engine.det_buf[base + nh * pad_w..base + pad_h * pad_w].fill(pad_fills[c]);
        }
    }

    let src_stride = (frame_w as usize) * 4;
    let (lut_r, lut_g, lut_b) = (&engine.det_lut[0], &engine.det_lut[1], &engine.det_lut[2]);

    if nw == roi_w as usize && nh == roi_h as usize {
        for dy in 0..nh {
            let src_row = (ry0 as usize + dy) * src_stride + (rx0 as usize) * 4;
            let dst_row = dy * pad_w;
            for dx in 0..nw {
                let sp = src_row + dx * 4;
                let di = dst_row + dx;
                engine.det_buf[di] = lut_r[px[sp + 2] as usize];
                engine.det_buf[plane + di] = lut_g[px[sp + 1] as usize];
                engine.det_buf[2 * plane + di] = lut_b[px[sp] as usize];
            }
        }
    } else {
        // Box-filter (trung bình vùng) giữ nét mảnh Hán tự tốt hơn hẳn nearest-neighbor khi thu nhỏ.
        let sx_scale = roi_w as f32 / nw as f32;
        let sy_scale = roi_h as f32 / nh as f32;
        for dy in 0..nh {
            let fy0 = (dy as f32 * sy_scale).floor() as i32;
            let fy1 = ((dy as f32 + 1.0) * sy_scale).ceil() as i32;
            let sy0 = (ry0 + fy0).clamp(ry0, ry1 - 1) as usize;
            let sy1 = (ry0 + fy1.max(fy0 + 1)).clamp(sy0 as i32 + 1, ry1) as usize;
            let dst_row = dy * pad_w;
            for dx in 0..nw {
                let fx0 = (dx as f32 * sx_scale).floor() as i32;
                let fx1 = ((dx as f32 + 1.0) * sx_scale).ceil() as i32;
                let sx0 = (rx0 + fx0).clamp(rx0, rx1 - 1) as usize;
                let sx1 = (rx0 + fx1.max(fx0 + 1)).clamp(sx0 as i32 + 1, rx1) as usize;

                let (mut sr, mut sg, mut sb, mut cnt) = (0u32, 0u32, 0u32, 0u32);
                for sy in sy0..sy1 {
                    let row_off = sy * src_stride;
                    for sx in sx0..sx1 {
                        let sp = row_off + sx * 4;
                        sb += px[sp] as u32;
                        sg += px[sp + 1] as u32;
                        sr += px[sp + 2] as u32;
                        cnt += 1;
                    }
                }
                let half = cnt >> 1;
                let r = ((sr + half) / cnt) as usize;
                let g = ((sg + half) / cnt) as usize;
                let b = ((sb + half) / cnt) as usize;
                let di = dst_row + dx;
                engine.det_buf[di] = lut_r[r];
                engine.det_buf[plane + di] = lut_g[g];
                engine.det_buf[2 * plane + di] = lut_b[b];
            }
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

    engine.visited.resize(out_h * out_w, 0);
    engine.visited.fill(0);
    engine.bfs_queue.clear();

    let mut boxes = Vec::new();
    let (fw, fh) = (roi_w as f32, roi_h as f32);
    let scale_x = scale;
    let scale_y = nh as f32 / fh;
    let off_x = rx0 as f32;
    let off_y = ry0 as f32;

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

            let d = (bw * bh * 1.6) / (2.0 * (bw + bh));
            let pad_x = d;
            let pad_y = d * 0.85;
            let l = ((min_x as f32 - pad_x) / scale_x).clamp(0.0, fw) + off_x;
            let t = ((min_y as f32 - pad_y) / scale_y).clamp(0.0, fh) + off_y;
            let rr = ((max_x as f32 + 1.0 + pad_x) / scale_x).clamp(0.0, fw) + off_x;
            let b = ((max_y as f32 + 1.0 + pad_y) / scale_y).clamp(0.0, fh) + off_y;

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

fn recognize_batch_slice(
    engine: &mut OcrEngine,
    px: &[u8],
    w: i32,
    h: i32,
    batch: &[PendingRec],
    bucket_w: usize,
) -> std::result::Result<Vec<(String, f32)>, String> {
    let bsz = batch.len();
    let plane = REC_H * bucket_w;
    let item_floats = 3 * plane;
    engine.rec_buf.resize(bsz * item_floats, 0.0);

    let stride = (w as usize) * 4;
    let rec_lut = &engine.rec_lut;

    for (bi, item) in batch.iter().enumerate() {
        let base_item = bi * item_floats;
        let rw = item.raw_w.min(bucket_w);
        if bucket_w > rw {
            for c in 0..3 {
                let cbase = base_item + c * plane;
                for dy in 0..REC_H {
                    let row = cbase + dy * bucket_w;
                    engine.rec_buf[row + rw..row + bucket_w].fill(0.0);
                }
            }
        }

        let cw = (item.x1 - item.x0).max(1) as f32;
        let ch = (item.y1 - item.y0).max(1) as f32;
        let sx_scale = cw / rw as f32;
        let sy_scale = ch / REC_H as f32;

        for dy in 0..REC_H {
            let fy = (item.y0 as f32 + (dy as f32 + 0.5) * sy_scale - 0.5)
                .clamp(item.y0 as f32, (item.y1 - 1).min(h - 1) as f32);
            let y_lo = (fy.floor() as i32).clamp(0, h - 1) as usize;
            let y_hi = (y_lo + 1).min((h - 1) as usize);
            let wy = fy - y_lo as f32;
            let wy0 = 1.0 - wy;

            let row0 = y_lo * stride;
            let row1 = y_hi * stride;
            let dst_row = dy * bucket_w;

            for dx in 0..rw {
                let fx = (item.x0 as f32 + (dx as f32 + 0.5) * sx_scale - 0.5)
                    .clamp(item.x0 as f32, (item.x1 - 1).min(w - 1) as f32);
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

                let r = (px[p00 + 2] as f32 * w00
                    + px[p10 + 2] as f32 * w10
                    + px[p01 + 2] as f32 * w01
                    + px[p11 + 2] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as usize;
                let g = (px[p00 + 1] as f32 * w00
                    + px[p10 + 1] as f32 * w10
                    + px[p01 + 1] as f32 * w01
                    + px[p11 + 1] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as usize;
                let b = (px[p00] as f32 * w00
                    + px[p10] as f32 * w10
                    + px[p01] as f32 * w01
                    + px[p11] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as usize;

                let di = base_item + dst_row + dx;
                engine.rec_buf[di] = rec_lut[r];
                engine.rec_buf[plane + di] = rec_lut[g];
                engine.rec_buf[2 * plane + di] = rec_lut[b];
            }
        }
    }

    let input_tensor = TensorRef::from_array_view(([bsz, 3, REC_H, bucket_w], &engine.rec_buf[..]))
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
    let timesteps = shape[1] as usize;
    let num_classes = shape[2] as usize;
    let per_item = timesteps * num_classes;

    let mut out = Vec::with_capacity(bsz);
    for bi in 0..bsz {
        let off = bi * per_item;
        if off + per_item <= slice.len() {
            out.push(ctc_decode_table(&slice[off..off + per_item], timesteps, num_classes, &engine.keys));
        } else {
            out.push((String::new(), 0.0));
        }
    }
    Ok(out)
}

fn ctc_decode_table(
    probs: &[f32],
    timesteps: usize,
    num_classes: usize,
    keys: &DictTable,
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

/// Giải mã CTC trực tiếp trên slice đầu ra (zero-copy).
#[cfg(test)]
pub fn ctc_decode_slice(
    probs: &[f32],
    timesteps: usize,
    num_classes: usize,
    keys: &[String],
) -> (String, f32) {
    let tbl = DictTable::from_slice(keys);
    ctc_decode_table(probs, timesteps, num_classes, &tbl)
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
