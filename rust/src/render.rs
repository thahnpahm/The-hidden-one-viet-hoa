//! Bộ kết xuất overlay màu đục phẳng 32-bit alpha + font Việt hóa nhúng (`Be Vietnam Pro`):
//! - Hỗ trợ **DirectComposition + DXGI Flip SwapChain** (`WS_EX_NOREDIRECTIONBITMAP`) tránh rớt MPO/FPS game DX12
//! - Dự phòng `UpdateLayeredWindow` dùng lại `DIBSection` (không cấp phát lại mỗi khung hình)
//! - Cache `HFONT`, gom vẽ chữ 1 lần `GdiFlush()` mỗi khung, SDF chỉ tính ở 4 góc bo
//! - Hỗ trợ chế độ **Thanh phụ đề rời (`DetachedBar`)** và cập nhật `SetWindowDisplayAffinity` thông minh (an toàn ACE)

use std::{collections::HashMap, ffi::c_void, mem::size_of, path::Path};

use windows::{
    core::Interface,
    Win32::{
        Foundation::{COLORREF, HANDLE, HWND, POINT, RECT, SIZE},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource,
                ID3D11Texture2D, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
            },
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
                IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
                },
                IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                DXGI_USAGE_RENDER_TARGET_OUTPUT,
            },
            Gdi::{
                AddFontMemResourceEx, AddFontResourceExW, CreateCompatibleDC, CreateDIBSection,
                CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush, GetDC, GetMonitorInfoW,
                MonitorFromRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA,
                AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
                BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CALCRECT,
                DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, FR_PRIVATE, FW_BOLD,
                FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, MONITORINFO,
                MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
            },
        },
        UI::WindowsAndMessaging::{
            GetSystemMetrics, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
            UpdateLayeredWindow, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
            SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
        },
    },
};

use crate::config::{Config, FontChoice, OverlayMode, RenderBackend, Theme};

const EMBEDDED_FONT: &[u8] = include_bytes!("../assets/BeVietnamPro-SemiBold.ttf");

pub const STATUS_PX: i32 = 18;
pub const MIN_PX: i32 = 14;
pub const MAX_PX: i32 = 44;
pub const PAD_X: i32 = 11;
pub const PAD_Y: i32 = 6;
const SHADOW_MARGIN: i32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Translation,
    StatusInfo,
    StatusPaused,
    StatusError,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub rect: RECT,
    pub line_h: i32,
    pub text: String,
    pub kind: ItemKind,
}

#[derive(Clone, Debug)]
pub struct Laid {
    pub boxr: RECT,
    pub px: i32,
    pub text_h: i32,
    pub align_left: bool,
    pub kind: ItemKind,
    pub text: Vec<u16>,
}

struct Palette {
    bg: (u8, u8, u8),
    border: (u8, u8, u8, u8),
    fg: (u8, u8, u8),
}

fn palette(theme: Theme, kind: ItemKind) -> Palette {
    match kind {
        ItemKind::Translation => match theme {
            Theme::InkGold => Palette {
                bg: (22, 24, 31),
                border: (200, 164, 93, 255),
                fg: (245, 242, 235),
            },
            Theme::DarkMinimal => Palette {
                bg: (24, 26, 31),
                border: (69, 74, 86, 255),
                fg: (255, 255, 255),
            },
            Theme::SolidDark => Palette {
                bg: (16, 17, 21),
                border: (46, 50, 60, 255),
                fg: (255, 255, 255),
            },
        },
        ItemKind::StatusInfo => Palette {
            bg: (18, 26, 38),
            border: (96, 165, 235, 255),
            fg: (240, 247, 255),
        },
        ItemKind::StatusPaused => Palette {
            bg: (32, 24, 15),
            border: (224, 174, 82, 255),
            fg: (255, 246, 224),
        },
        ItemKind::StatusError => Palette {
            bg: (42, 17, 19),
            border: (230, 96, 96, 255),
            fg: (255, 235, 235),
        },
    }
}

/// Nạp font nhúng `Be Vietnam Pro SemiBold` và `font.ttf` tùy chọn cạnh file chạy.
pub fn register_fonts(dir: &Path) -> HANDLE {
    unsafe {
        let mut count: u32 = 0;
        let h = AddFontMemResourceEx(
            EMBEDDED_FONT.as_ptr() as *const c_void,
            EMBEDDED_FONT.len() as u32,
            None,
            &mut count,
        );
        let custom = dir.join("font.ttf");
        if custom.exists() {
            let wide: Vec<u16> = custom.to_string_lossy().encode_utf16().chain([0]).collect();
            let _ = AddFontResourceExW(
                windows::core::PCWSTR(wide.as_ptr()),
                FR_PRIVATE,
                None,
            );
        }
        h
    }
}

/// Tạo HFONT với chiều cao âm (khớp đúng pixel thực) và `ANTIALIASED_QUALITY` (grayscale mượt, không lem RGB).
pub unsafe fn make_font(px: i32, choice: &FontChoice, bold: bool) -> HFONT {
    let weight = if choice.is_prebuilt_semibold() {
        if bold { FW_BOLD.0 } else { FW_NORMAL.0 }
    } else if bold {
        FW_BOLD.0
    } else {
        FW_SEMIBOLD.0
    };
    let name: Vec<u16> = choice.gdi_family().encode_utf16().chain([0]).collect();
    CreateFontW(
        -px,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        0,
        windows::core::PCWSTR(name.as_ptr()),
    )
}

/// Bộ đệm `HFONT` theo `(họ font, cỡ px, đậm)` tránh gọi `CreateFontW`/`DeleteObject` hàng trăm lần mỗi khung.
#[derive(Default)]
pub struct FontCache {
    map: HashMap<(String, i32, bool), HFONT>,
}

impl FontCache {
    pub fn get(&mut self, px: i32, choice: &FontChoice, bold: bool) -> HFONT {
        let fam = choice.gdi_family();
        if let Some(&f) = self.map.get(&(fam.to_string(), px, bold)) {
            return f;
        }
        if self.map.len() >= 64 {
            self.clear();
        }
        let f = unsafe { make_font(px, choice, bold) };
        self.map.insert((fam.to_string(), px, bold), f);
        f
    }

    pub fn clear(&mut self) {
        unsafe {
            for (_, f) in self.map.drain() {
                if !f.is_invalid() {
                    let _ = DeleteObject(f.into());
                }
            }
        }
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        self.clear();
    }
}

pub unsafe fn monitor_rect_for(r: RECT) -> RECT {
    let hmon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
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

/// Tính kích thước hộp dịch dùng `FontCache`.
pub unsafe fn fit_cached(
    hdc: HDC,
    it: &Item,
    cfg: &Config,
    mon: RECT,
    fonts: &mut FontCache,
) -> Laid {
    let text: Vec<u16> = it.text.encode_utf16().collect();
    let (rw, rh) = ((it.rect.right - it.rect.left).max(1), (it.rect.bottom - it.rect.top).max(1));
    let is_status = it.kind != ItemKind::Translation;
    let base_px = if is_status {
        STATUS_PX
    } else {
        ((it.line_h as f32) * cfg.font_scale).round() as i32
    };
    let mut px = base_px.clamp(MIN_PX, MAX_PX);
    let bold = is_status;

    let single_w = measure_single_line_cached(hdc, &text, px, &cfg.font, bold, fonts);
    let max_narrow_w = (mon.right - mon.left - 2 * PAD_X - 16).max(rw);
    let w = if is_status {
        single_w.max(rw).min(max_narrow_w)
    } else if rw < 140 {
        single_w.min(240).max(rw)
    } else {
        rw
    };

    let mut scratch_text = text.clone();
    let (mut text_w, mut text_h, align_left) = loop {
        let f = fonts.get(px, &cfg.font, bold);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: w, bottom: 0 };
        scratch_text.copy_from_slice(&text);
        DrawTextW(
            hdc,
            &mut scratch_text,
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_CENTER | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        let multi_dense = rc.bottom > px * 3;
        if rc.bottom <= rh || px == MIN_PX {
            break (rc.right.max(w), rc.bottom, multi_dense && !is_status);
        }
        px = (px - 2).max(MIN_PX);
    };

    if align_left {
        let f = fonts.get(px, &cfg.font, bold);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: text_w, bottom: 0 };
        scratch_text.copy_from_slice(&text);
        DrawTextW(
            hdc,
            &mut scratch_text,
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_LEFT | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        text_w = rc.right.max(w);
        text_h = rc.bottom;
    }

    let pad_x = if is_status { PAD_X + 5 } else { PAD_X };
    let box_w = text_w.max(rw) + 2 * pad_x;
    let box_h = text_h.max(rh) + 2 * PAD_Y;
    let cx = (it.rect.left + it.rect.right) / 2;
    let mut left = cx - box_w / 2;
    let mut top = it.rect.top - PAD_Y;

    if left > it.rect.left - pad_x {
        left = it.rect.left - pad_x;
    }
    if left + box_w < it.rect.right + pad_x {
        left = it.rect.right + pad_x - box_w;
    }

    let min_l = mon.left + 4;
    let max_l = (mon.right - box_w - 4).max(min_l);
    left = left.clamp(min_l, max_l);

    let min_t = mon.top + 4;
    let max_t = (mon.bottom - box_h - 4).max(min_t);
    top = top.clamp(min_t, max_t);

    let boxr = RECT { left, top, right: left + box_w, bottom: top + box_h };
    Laid { boxr, px, text_h, align_left, kind: it.kind, text }
}

#[cfg(test)]
pub unsafe fn fit(hdc: HDC, it: &Item, cfg: &Config, mon: RECT) -> Laid {
    let mut fonts = FontCache::default();
    fit_cached(hdc, it, cfg, mon, &mut fonts)
}

unsafe fn measure_single_line_cached(
    hdc: HDC,
    text: &[u16],
    px: i32,
    font: &FontChoice,
    bold: bool,
    fonts: &mut FontCache,
) -> i32 {
    let f = fonts.get(px, font, bold);
    let old = SelectObject(hdc, f.into());
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut buf = text.to_vec();
    DrawTextW(hdc, &mut buf, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(hdc, old);
    rc.right
}

/// Xếp phụ đề vào thanh gọn dưới đáy màn hình (chế độ an toàn ACE `DetachedBar`, không bao giờ phủ kín rect game).
pub unsafe fn layout_detached_bar(
    hdc: HDC,
    items: &[Item],
    cfg: &Config,
    mon: RECT,
    fonts: &mut FontCache,
) -> Vec<Laid> {
    let mut out = Vec::new();
    let max_bar_w = ((mon.right - mon.left) * 46 / 100).clamp(420, 920);
    let bar_cx = (mon.left + mon.right) / 2;
    let mut cur_bottom = mon.bottom - 34;

    let trans_items: Vec<&Item> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Translation)
        .collect();
    let status_items: Vec<&Item> = items
        .iter()
        .filter(|i| i.kind != ItemKind::Translation)
        .collect();

    for it in trans_items.into_iter().rev() {
        let px = ((18.0 * cfg.font_scale).round() as i32).clamp(MIN_PX, 28);
        let text: Vec<u16> = it.text.encode_utf16().collect();
        let single_w = measure_single_line_cached(hdc, &text, px, &cfg.font, false, fonts);
        let target_w = single_w.clamp(160, max_bar_w - 2 * PAD_X);
        let f = fonts.get(px, &cfg.font, false);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: target_w, bottom: 0 };
        let mut scratch = text.clone();
        DrawTextW(
            hdc,
            &mut scratch,
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_CENTER | DT_NOPREFIX,
        );
        SelectObject(hdc, old);

        let box_w = rc.right.max(target_w.min(single_w + 4)) + 2 * PAD_X;
        let box_h = rc.bottom.max(px + 2) + 2 * PAD_Y;
        let left = (bar_cx - box_w / 2).clamp(mon.left + 8, (mon.right - box_w - 8).max(mon.left + 8));
        let top = (cur_bottom - box_h).max(mon.top + 8);
        out.push(Laid {
            boxr: RECT { left, top, right: left + box_w, bottom: top + box_h },
            px,
            text_h: rc.bottom,
            align_left: false,
            kind: ItemKind::Translation,
            text,
        });
        cur_bottom = top - 6;
        if cur_bottom <= mon.top + 80 {
            break;
        }
    }

    for st in status_items {
        out.push(fit_cached(hdc, st, cfg, mon, fonts));
    }
    out
}

/// Đẩy nhẹ các hộp dịch bị chồng lên nhau theo chiều dọc mà vẫn nằm trong màn hình.
pub fn resolve_overlaps(laid: &mut [Laid], mon: RECT) {
    laid.sort_by_key(|l| l.boxr.top);
    for i in 1..laid.len() {
        if laid[i].kind != ItemKind::Translation {
            continue;
        }
        let mut new_top = laid[i].boxr.top;
        for j in 0..i {
            if laid[j].kind != ItemKind::Translation {
                continue;
            }
            let a = laid[j].boxr;
            let b = RECT {
                left: laid[i].boxr.left,
                top: new_top,
                right: laid[i].boxr.right,
                bottom: new_top + (laid[i].boxr.bottom - laid[i].boxr.top),
            };
            let h_overlap = a.right.min(b.right) - a.left.max(b.left);
            let min_w = (a.right - a.left).min(b.right - b.left).max(1);
            if h_overlap * 10 >= min_w * 3 && b.top < a.bottom + 3 && b.bottom > a.top {
                new_top = a.bottom + 4;
            }
        }
        let h = laid[i].boxr.bottom - laid[i].boxr.top;
        let max_t = (mon.bottom - h - 4).max(mon.top + 4);
        new_top = new_top.min(max_t);
        if new_top != laid[i].boxr.top {
            laid[i].boxr.top = new_top;
            laid[i].boxr.bottom = new_top + h;
        }
    }
}

// ---------------- Bộ kết xuất tái sử dụng DIB + DirectComposition ----------------

struct Dib {
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Dib {
    unsafe fn destroy(self) {
        if !self.mem_dc.is_invalid() {
            if !self.old.is_invalid() {
                SelectObject(self.mem_dc, self.old);
            }
            if !self.bmp.is_invalid() {
                let _ = DeleteObject(self.bmp.into());
            }
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

unsafe fn ensure_32bit_dib(slot: &mut Option<Dib>, hdc_ref: HDC, w: i32, h: i32) -> Option<&mut Dib> {
    let w = w.max(1);
    let h = h.max(1);
    let need_recreate = match slot {
        None => true,
        Some(d) => {
            d.bits.is_null()
                || d.w < w
                || d.h < h
                || (d.w as i64 * d.h as i64) > (w as i64 * h as i64) * 3 + 65536
        }
    };
    if need_recreate {
        if let Some(old) = slot.take() {
            old.destroy();
        }
        let mem_dc = CreateCompatibleDC(Some(hdc_ref));
        if mem_dc.is_invalid() {
            return None;
        }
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
        let Ok(bmp) = CreateDIBSection(Some(hdc_ref), &bi, DIB_RGB_COLORS, &mut ptr, None, 0) else {
            let _ = DeleteDC(mem_dc);
            return None;
        };
        let old = SelectObject(mem_dc, bmp.into());
        *slot = Some(Dib {
            mem_dc,
            bmp,
            old,
            bits: ptr as *mut u8,
            w,
            h,
        });
    }
    slot.as_mut()
}

struct DCompTarget {
    _dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    swap: IDXGISwapChain1,
    sw_w: u32,
    sw_h: u32,
}

impl DCompTarget {
    unsafe fn try_init(hwnd: HWND) -> Option<Self> {
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .ok()?;
        let dev = dev?;
        let ctx = ctx?;
        let dxgi_dev: IDXGIDevice = dev.cast().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let factory: IDXGIFactory2 = adapter.GetParent().ok()?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev).ok()?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true).ok()?;
        let visual = dcomp.CreateVisual().ok()?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 32,
            Height: 32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: Default::default(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap = factory.CreateSwapChainForComposition(&dev, &desc, None).ok()?;
        visual.SetContent(&swap).ok()?;
        target.SetRoot(&visual).ok()?;
        dcomp.Commit().ok()?;

        Some(Self {
            _dev: dev,
            ctx,
            dcomp,
            _target: target,
            _visual: visual,
            swap,
            sw_w: 32,
            sw_h: 32,
        })
    }

    unsafe fn present(&mut self, w: u32, h: u32, premul_bgra: &[u8], pitch_bytes: u32) -> bool {
        let w = w.max(1);
        let h = h.max(1);
        if self.sw_w != w || self.sw_h != h {
            if self
                .swap
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                .is_err()
            {
                return false;
            }
            self.sw_w = w;
            self.sw_h = h;
        }
        let Ok(back) = self.swap.GetBuffer::<ID3D11Texture2D>(0) else {
            return false;
        };
        let res: ID3D11Resource = back.cast().unwrap();
        self.ctx.UpdateSubresource(
            &res,
            0,
            None,
            premul_bgra.as_ptr() as *const _,
            pitch_bytes,
            0,
        );
        let hr = self.swap.Present(0, DXGI_PRESENT(0));
        if hr.is_err() {
            return false;
        }
        self.dcomp.Commit().is_ok()
    }
}

/// Kiểm tra nhanh máy có hỗ trợ DirectComposition trước khi tạo HWND overlay (`WS_EX_NOREDIRECTIONBITMAP`).
pub fn probe_dcomp_supported() -> bool {
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        if D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )
        .is_err()
        {
            return false;
        }
        let Some(dev) = dev else { return false };
        let Ok(dxgi_dev) = dev.cast::<IDXGIDevice>() else { return false };
        DCompositionCreateDevice::<_, IDCompositionDevice>(&dxgi_dev).is_ok()
    }
}

/// Bộ quản lý kết xuất bền vững trên luồng UI: giữ cache font, DIB tái sử dụng, DirectComposition & trạng thái affinity.
pub struct OverlayRenderer {
    fonts: FontCache,
    canvas_dib: Option<Dib>,
    scratch_dib: Option<Dib>,
    cpu_canvas: Vec<u8>,
    dcomp: Option<DCompTarget>,
    dcomp_failed: bool,
    current_affinity: u32,
}

impl Default for OverlayRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayRenderer {
    pub fn new() -> Self {
        Self {
            fonts: FontCache::default(),
            canvas_dib: None,
            scratch_dib: None,
            cpu_canvas: Vec::new(),
            dcomp: None,
            dcomp_failed: false,
            current_affinity: u32::MAX,
        }
    }

    pub unsafe fn paint(
        &mut self,
        h: HWND,
        items: &[Item],
        cfg: &Config,
        uses_noredirection: bool,
        capture_excludes_overlay: bool,
    ) {
        if items.is_empty() {
            let _ = ShowWindow(h, SW_HIDE);
            return;
        }

        // An toàn ACE: tắt `WDA_EXCLUDEFROMCAPTURE` bất cứ khi nào capture tự bỏ qua overlay (WGC HWND) hoặc dùng thanh phụ đề rời.
        let need_exclude = cfg.overlay_mode == OverlayMode::Inline && !capture_excludes_overlay;
        let desired_aff = if need_exclude || !cfg.ace_safe {
            WDA_EXCLUDEFROMCAPTURE.0
        } else {
            WDA_NONE.0
        };
        if desired_aff != self.current_affinity {
            let _ = SetWindowDisplayAffinity(
                h,
                if desired_aff == WDA_EXCLUDEFROMCAPTURE.0 {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            );
            self.current_affinity = desired_aff;
        }

        let hdc_screen = GetDC(None);
        let mon = monitor_rect_for(items[0].rect);
        let mut laid = if cfg.overlay_mode == OverlayMode::DetachedBar {
            layout_detached_bar(hdc_screen, items, cfg, mon, &mut self.fonts)
        } else {
            let mut l: Vec<Laid> = items
                .iter()
                .map(|it| fit_cached(hdc_screen, it, cfg, mon, &mut self.fonts))
                .collect();
            resolve_overlaps(&mut l, mon);
            l
        };
        if laid.is_empty() {
            ReleaseDC(None, hdc_screen);
            let _ = ShowWindow(h, SW_HIDE);
            return;
        }

        let mut u = laid[0].boxr;
        for l in &laid[1..] {
            u.left = u.left.min(l.boxr.left);
            u.top = u.top.min(l.boxr.top);
            u.right = u.right.max(l.boxr.right);
            u.bottom = u.bottom.max(l.boxr.bottom);
        }

        // Đảm bảo kích thước cửa sổ overlay không bao giờ trùng khít rect toàn màn hình (giảm dấu hiệu heuristic overlay toàn màn).
        let mut win_l = u.left - SHADOW_MARGIN;
        let mut win_t = u.top - SHADOW_MARGIN;
        let mut win_r = u.right + SHADOW_MARGIN;
        let mut win_b = u.bottom + SHADOW_MARGIN;
        if win_l <= mon.left && win_t <= mon.top && win_r >= mon.right && win_b >= mon.bottom {
            win_l = win_l.max(mon.left + 2);
            win_t = win_t.max(mon.top + 2);
            win_r = win_r.min(mon.right - 2);
            win_b = win_b.min(mon.bottom - 2);
            for l in &mut laid {
                l.boxr.left = l.boxr.left.max(win_l + SHADOW_MARGIN);
                l.boxr.top = l.boxr.top.max(win_t + SHADOW_MARGIN);
                l.boxr.right = l.boxr.right.min(win_r - SHADOW_MARGIN);
                l.boxr.bottom = l.boxr.bottom.min(win_b - SHADOW_MARGIN);
            }
        }
        let win_w = (win_r - win_l).max(1);
        let win_h = (win_b - win_t).max(1);

        let use_dcomp = uses_noredirection
            && cfg.render_backend == RenderBackend::DirectComposition
            && !self.dcomp_failed;

        if use_dcomp {
            if self.dcomp.is_none() {
                self.dcomp = DCompTarget::try_init(h);
                if self.dcomp.is_none() {
                    self.dcomp_failed = true;
                }
            }
            if let Some(dc) = self.dcomp.as_mut() {
                let len = (win_w as usize) * (win_h as usize) * 4;
                self.cpu_canvas.resize(len, 0);
                self.cpu_canvas.fill(0);
                compose_cards(&mut self.cpu_canvas, win_w, win_h, win_l, win_t, &laid, cfg);
                compose_texts_cached(
                    hdc_screen,
                    &mut self.cpu_canvas,
                    win_w,
                    win_h,
                    win_l,
                    win_t,
                    &laid,
                    cfg,
                    &mut self.fonts,
                    &mut self.scratch_dib,
                );
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    win_l,
                    win_t,
                    win_w,
                    win_h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = dc.present(win_w as u32, win_h as u32, &self.cpu_canvas, (win_w as u32) * 4);
                ReleaseDC(None, hdc_screen);
                return;
            }
        }

        // Nhánh dự phòng `UpdateLayeredWindow` dùng lại DIBSection
        if let Some(dib) = ensure_32bit_dib(&mut self.canvas_dib, hdc_screen, win_w, win_h) {
            let stride_bytes = (dib.w as usize) * 4;
            let total_bytes = stride_bytes * (dib.h as usize);
            let dib_slice = std::slice::from_raw_parts_mut(dib.bits, total_bytes);
            for row in 0..(win_h as usize) {
                dib_slice[row * stride_bytes..row * stride_bytes + (win_w as usize) * 4].fill(0);
            }
            // Vẽ trực tiếp nếu dib.w == win_w, hoặc vẽ qua buf chặt khít nếu dib rộng hơn từ khung trước.
            if dib.w == win_w {
                let canvas = &mut dib_slice[..(win_w as usize) * (win_h as usize) * 4];
                compose_cards(canvas, win_w, win_h, win_l, win_t, &laid, cfg);
                compose_texts_cached(
                    hdc_screen,
                    canvas,
                    win_w,
                    win_h,
                    win_l,
                    win_t,
                    &laid,
                    cfg,
                    &mut self.fonts,
                    &mut self.scratch_dib,
                );
            } else {
                self.cpu_canvas.resize((win_w as usize) * (win_h as usize) * 4, 0);
                self.cpu_canvas.fill(0);
                compose_cards(&mut self.cpu_canvas, win_w, win_h, win_l, win_t, &laid, cfg);
                compose_texts_cached(
                    hdc_screen,
                    &mut self.cpu_canvas,
                    win_w,
                    win_h,
                    win_l,
                    win_t,
                    &laid,
                    cfg,
                    &mut self.fonts,
                    &mut self.scratch_dib,
                );
                let row_b = (win_w as usize) * 4;
                for row in 0..(win_h as usize) {
                    dib_slice[row * stride_bytes..row * stride_bytes + row_b]
                        .copy_from_slice(&self.cpu_canvas[row * row_b..(row + 1) * row_b]);
                }
            }

            let pt_dst = POINT { x: win_l, y: win_t };
            let sz = SIZE { cx: win_w, cy: win_h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                win_l,
                win_t,
                win_w,
                win_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = UpdateLayeredWindow(
                h,
                Some(hdc_screen),
                Some(&pt_dst),
                Some(&sz),
                Some(dib.mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
        ReleaseDC(None, hdc_screen);
    }
}

impl Drop for OverlayRenderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(d) = self.canvas_dib.take() {
                d.destroy();
            }
            if let Some(d) = self.scratch_dib.take() {
                d.destroy();
            }
        }
    }
}

/// Vẽ nền bo góc màu đục phẳng: lõi không SDF, cạnh thẳng tính khoảng cách trực tiếp (0 `sqrt`), chỉ tính SDF tại 4 góc bo.
pub fn compose_cards(
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    origin_x: i32,
    origin_y: i32,
    laid: &[Laid],
    cfg: &Config,
) {
    let bg_alpha = if cfg.theme == Theme::SolidDark {
        cfg.opacity.max(242)
    } else {
        cfg.opacity
    };
    for l in laid {
        let pal = palette(cfg.theme, l.kind);
        let radius = 6.0f32;
        let x0 = (l.boxr.left - origin_x) as f32;
        let y0 = (l.boxr.top - origin_y) as f32;
        let x1 = (l.boxr.right - origin_x) as f32;
        let y1 = (l.boxr.bottom - origin_y) as f32;
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = (x1 - x0) * 0.5;
        let hy = (y1 - y0) * 0.5;

        let py_min = ((y0 - 1.0).floor() as i32).max(0);
        let py_max = ((y1 + 1.0).ceil() as i32).min(ch);
        let px_min = ((x0 - 1.0).floor() as i32).max(0);
        let px_max = ((x1 + 1.0).ceil() as i32).min(cw);

        let a_bg = bg_alpha as f32 / 255.0;
        let a_bd = pal.border.3 as f32 / 255.0;

        let inset = radius + 1.5;
        let left_inset = if l.kind != ItemKind::Translation { inset.max(5.0) } else { inset };
        let ix0 = ((x0 + left_inset).ceil() as i32).max(px_min);
        let ix1 = ((x1 - inset).floor() as i32).min(px_max);
        let iy0 = ((y0 + inset).ceil() as i32).max(py_min);
        let iy1 = ((y1 - inset).floor() as i32).min(py_max);
        let flat_a = (a_bg * 255.0).round().clamp(0.0, 255.0) as u8;
        let flat_bgra = [
            ((pal.bg.2 as f32 * a_bg).round() as u8).min(flat_a),
            ((pal.bg.1 as f32 * a_bg).round() as u8).min(flat_a),
            ((pal.bg.0 as f32 * a_bg).round() as u8).min(flat_a),
            flat_a,
        ];
        let (fr_bg, fg_bg, fb_bg) = (
            pal.bg.0 as f32 / 255.0,
            pal.bg.1 as f32 / 255.0,
            pal.bg.2 as f32 / 255.0,
        );
        let (br, bgc, bb) = (
            pal.border.0 as f32 / 255.0,
            pal.border.1 as f32 / 255.0,
            pal.border.2 as f32 / 255.0,
        );

        let r_corner = radius.min(hx).min(hy);
        let x_straight_limit = (hx - r_corner).max(0.0);
        let y_straight_limit = (hy - r_corner).max(0.0);

        for py in py_min..py_max {
            let in_flat_y = py >= iy0 && py < iy1;
            let fy = py as f32 + 0.5;
            let qy_abs = (fy - cy).abs();
            for px in px_min..px_max {
                if in_flat_y && px >= ix0 && px < ix1 {
                    let idx = ((py as usize) * (cw as usize) + (px as usize)) * 4;
                    if canvas[idx + 3] == 0 {
                        canvas[idx..idx + 4].copy_from_slice(&flat_bgra);
                    } else {
                        blend_over(canvas, cw, px, py, fr_bg, fg_bg, fb_bg, a_bg);
                    }
                    continue;
                }

                let fx = px as f32 + 0.5;
                let qx_abs = (fx - cx).abs();

                // Chỉ tính `sqrt` đúng ở 4 góc bo tròn; các cạnh thẳng tính khoảng cách tuyến tính.
                let sd = if qx_abs <= x_straight_limit || qy_abs <= y_straight_limit {
                    (qx_abs - hx).max(qy_abs - hy)
                } else {
                    let ox = qx_abs - x_straight_limit;
                    let oy = qy_abs - y_straight_limit;
                    (ox * ox + oy * oy).sqrt() - r_corner
                };

                let fill_cov = (0.5 - sd).clamp(0.0, 1.0);
                if fill_cov <= 0.0 {
                    continue;
                }

                let border_cov = (fill_cov - (-0.75 - sd).clamp(0.0, 1.0)).clamp(0.0, 1.0);
                let is_accent = l.kind != ItemKind::Translation && (fx - x0) < 4.2 && sd < -0.2;

                let mut r = fr_bg;
                let mut g = fg_bg;
                let mut b = fb_bg;
                let mut a = a_bg * fill_cov;

                if is_accent {
                    r = br;
                    g = bgc;
                    b = bb;
                    a = (a_bg.max(0.92)) * fill_cov;
                } else if border_cov > 0.0 {
                    let ba = a_bd * border_cov;
                    let out_a = ba + a * (1.0 - ba);
                    if out_a > 0.0001 {
                        r = (br * ba + r * a * (1.0 - ba)) / out_a;
                        g = (bgc * ba + g * a * (1.0 - ba)) / out_a;
                        b = (bb * ba + b * a * (1.0 - ba)) / out_a;
                        a = out_a;
                    }
                }
                blend_over(canvas, cw, px, py, r, g, b, a);
            }
        }
    }
}

#[inline]
fn blend_over(canvas: &mut [u8], cw: i32, x: i32, y: i32, sr: f32, sg: f32, sb: f32, sa: f32) {
    let idx = ((y as usize) * (cw as usize) + (x as usize)) * 4;
    let db = canvas[idx] as f32 / 255.0;
    let dg = canvas[idx + 1] as f32 / 255.0;
    let dr = canvas[idx + 2] as f32 / 255.0;
    let da = canvas[idx + 3] as f32 / 255.0;

    let inv = 1.0 - sa;
    let oa = (sa + da * inv).clamp(0.0, 1.0);
    let ob = (sb * sa + db * inv).clamp(0.0, oa);
    let og = (sg * sa + dg * inv).clamp(0.0, oa);
    let or = (sr * sa + dr * inv).clamp(0.0, oa);

    canvas[idx] = (ob * 255.0).round() as u8;
    canvas[idx + 1] = (og * 255.0).round() as u8;
    canvas[idx + 2] = (or * 255.0).round() as u8;
    canvas[idx + 3] = (oa * 255.0).round() as u8;
}

/// Gom toàn bộ chữ của các thẻ vào 1 scratch DIB xếp dọc, chỉ gọi `GdiFlush()` **1 lần** mỗi khung hình.
unsafe fn compose_texts_cached(
    hdc_ref: HDC,
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    origin_x: i32,
    origin_y: i32,
    laid: &[Laid],
    cfg: &Config,
    fonts: &mut FontCache,
    scratch_slot: &mut Option<Dib>,
) {
    if laid.is_empty() {
        return;
    }
    let max_w = laid
        .iter()
        .map(|l| (l.boxr.right - l.boxr.left).max(1))
        .max()
        .unwrap_or(1);
    let total_h: i32 = laid
        .iter()
        .map(|l| (l.boxr.bottom - l.boxr.top).max(1))
        .sum::<i32>()
        .clamp(1, 16384);

    let Some(scratch) = ensure_32bit_dib(scratch_slot, hdc_ref, max_w, total_h) else {
        return;
    };
    let s_stride = scratch.w as usize;
    let sbuf = std::slice::from_raw_parts_mut(scratch.bits, s_stride * (scratch.h as usize) * 4);
    let used_bytes = s_stride * (total_h as usize) * 4;
    sbuf[..used_bytes].fill(0);

    SetBkMode(scratch.mem_dc, TRANSPARENT);
    SetTextColor(scratch.mem_dc, COLORREF(0x00FF_FFFF));

    struct DrawnSlot {
        y_off: i32,
        lx0: i32,
        lx1: i32,
        ly0: i32,
        ly1: i32,
        bx0: i32,
        by0: i32,
        kind: ItemKind,
    }
    let mut slots = Vec::with_capacity(laid.len());
    let mut cur_y = 0i32;

    for l in laid {
        let bw = (l.boxr.right - l.boxr.left).max(1);
        let bh = (l.boxr.bottom - l.boxr.top).max(1);
        if cur_y + bh > total_h {
            break;
        }
        let f = fonts.get(l.px, &cfg.font, l.kind != ItemKind::Translation);
        let old = SelectObject(scratch.mem_dc, f.into());

        let pad_x = if l.kind != ItemKind::Translation { PAD_X + 5 } else { PAD_X };
        let local_top = ((bh - l.text_h) / 2).max(PAD_Y);
        let mut t = RECT {
            left: pad_x,
            top: cur_y + local_top,
            right: (bw - pad_x).max(pad_x + 1),
            bottom: (cur_y + local_top + l.text_h + 2).min(cur_y + bh),
        };
        let align = if l.align_left { DT_LEFT } else { DT_CENTER };
        let mut txt = l.text.clone();
        DrawTextW(
            scratch.mem_dc,
            &mut txt,
            &mut t,
            DT_WORDBREAK | align | DT_NOPREFIX,
        );
        SelectObject(scratch.mem_dc, old);

        slots.push(DrawnSlot {
            y_off: cur_y,
            lx0: (t.left - 1).max(0),
            lx1: (t.right + 2).min(bw),
            ly0: (t.top - cur_y - 1).max(0),
            ly1: (t.bottom - cur_y + 2).min(bh),
            bx0: l.boxr.left - origin_x,
            by0: l.boxr.top - origin_y,
            kind: l.kind,
        });
        cur_y += bh;
    }

    let _ = GdiFlush();

    for sl in slots {
        let pal = palette(cfg.theme, sl.kind);
        let (fr, fg, fb) = (
            pal.fg.0 as f32 / 255.0,
            pal.fg.1 as f32 / 255.0,
            pal.fg.2 as f32 / 255.0,
        );
        for ly in sl.ly0..sl.ly1 {
            let cy = sl.by0 + ly;
            if cy < 0 || cy >= ch {
                continue;
            }
            let sy = (sl.y_off + ly) as usize;
            for lx in sl.lx0..sl.lx1 {
                let cx = sl.bx0 + lx;
                if cx < 0 || cx >= cw {
                    continue;
                }
                let sidx = (sy * s_stride + (lx as usize)) * 4;
                let cov = sbuf[sidx + 1] as f32 / 255.0;
                if cov > 0.01 {
                    blend_over(canvas, cw, cx, cy, fr, fg, fb, cov);
                }
            }
        }
    }
}

#[cfg(test)]
pub unsafe fn compose_texts(
    hdc_ref: HDC,
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    origin_x: i32,
    origin_y: i32,
    laid: &[Laid],
    cfg: &Config,
) {
    let mut fonts = FontCache::default();
    let mut scratch = None;
    compose_texts_cached(
        hdc_ref,
        canvas,
        cw,
        ch,
        origin_x,
        origin_y,
        laid,
        cfg,
        &mut fonts,
        &mut scratch,
    );
    if let Some(d) = scratch.take() {
        d.destroy();
    }
}
