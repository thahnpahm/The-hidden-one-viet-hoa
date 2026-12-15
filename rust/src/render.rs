//! Kết xuất overlay 32-bit alpha bo góc + đổ bóng + font Việt hóa nhúng (`Be Vietnam Pro`),
//! tính bố cục chống tràn màn hình và chống đè khung.

use std::{ffi::c_void, mem::size_of, path::Path};

use windows::Win32::{
    Foundation::{COLORREF, HANDLE, HWND, POINT, RECT, SIZE},
    Graphics::Gdi::{
        AddFontMemResourceEx, AddFontResourceExW, CreateCompatibleDC, CreateDIBSection,
        CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush, GetDC, GetMonitorInfoW,
        MonitorFromRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA,
        AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
        CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_LEFT,
        DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, FR_PRIVATE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD,
        HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
    },
    UI::WindowsAndMessaging::{
        GetSystemMetrics, ShowWindow, UpdateLayeredWindow, HWND_TOPMOST,
        SetWindowDisplayAffinity, SetWindowPos, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
        SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE,
    },
};

use crate::config::{Config, FontChoice, Theme};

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

/// Tính kích thước hộp dịch:
/// - Cỡ chữ tỷ lệ theo `line_h * cfg.font_scale`, co dần tới `MIN_PX` nếu chưa vừa chiều cao gốc.
/// - Không ép nút ngắn phình 120px một cách mù quáng: đo độ rộng 1 dòng trước, chỉ nới vừa đủ chứa chữ.
/// - Giữ hộp luôn che kín chữ gốc và kẹp gọn trong màn hình chứa nó.
pub unsafe fn fit(hdc: windows::Win32::Graphics::Gdi::HDC, it: &Item, cfg: &Config, mon: RECT) -> Laid {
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

    // Đo độ rộng tự nhiên ở cỡ nhỏ hơn chút để nút ngắn (vd "Hủy", "Xác nhận") không bị phình to quá đà.
    let single_w = measure_single_line(hdc, &text, px, &cfg.font, bold);
    let max_narrow_w = (mon.right - mon.left - 2 * PAD_X - 16).max(rw);
    let w = if is_status {
        single_w.max(rw).min(max_narrow_w)
    } else if rw < 140 {
        single_w.min(240).max(rw)
    } else {
        rw
    };

    let (mut text_w, mut text_h, align_left) = loop {
        let f = make_font(px, &cfg.font, bold);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: w, bottom: 0 };
        DrawTextW(
            hdc,
            &mut text.clone(),
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_CENTER | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        let multi_dense = rc.bottom > px * 3;
        if rc.bottom <= rh || px == MIN_PX {
            break (rc.right.max(w), rc.bottom, multi_dense && !is_status);
        }
        px = (px - 2).max(MIN_PX);
    };

    if align_left {
        // Đo lại với DT_LEFT để text_h khớp y hệt lúc vẽ.
        let f = make_font(px, &cfg.font, bold);
        let old = SelectObject(hdc, f.into());
        let mut rc = RECT { left: 0, top: 0, right: text_w, bottom: 0 };
        DrawTextW(
            hdc,
            &mut text.clone(),
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_LEFT | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        text_w = rc.right.max(w);
        text_h = rc.bottom;
    }

    let pad_x = if is_status { PAD_X + 5 } else { PAD_X };
    let box_w = text_w.max(rw) + 2 * pad_x;
    let box_h = text_h.max(rh) + 2 * PAD_Y;
    let cx = (it.rect.left + it.rect.right) / 2;
    let mut left = cx - box_w / 2;
    let mut top = it.rect.top - PAD_Y;

    // Đảm bảo vẫn che kín chữ gốc (chỉ kẹp màn hình sau khi giữ tối đa phần che phủ)
    if left > it.rect.left - pad_x {
        left = it.rect.left - pad_x;
    }
    if left + box_w < it.rect.right + pad_x {
        left = it.rect.right + pad_x - box_w;
    }

    // Kẹp vào mép màn hình
    let min_l = mon.left + 4;
    let max_l = (mon.right - box_w - 4).max(min_l);
    left = left.clamp(min_l, max_l);

    let min_t = mon.top + 4;
    let max_t = (mon.bottom - box_h - 4).max(min_t);
    top = top.clamp(min_t, max_t);

    let boxr = RECT { left, top, right: left + box_w, bottom: top + box_h };
    Laid { boxr, px, text_h, align_left, kind: it.kind, text }
}

unsafe fn measure_single_line(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &[u16],
    px: i32,
    font: &FontChoice,
    bold: bool,
) -> i32 {
    let f = make_font(px, font, bold);
    let old = SelectObject(hdc, f.into());
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    DrawTextW(
        hdc,
        &mut text.to_vec(),
        &mut rc,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(hdc, old);
    let _ = DeleteObject(f.into());
    rc.right
}

/// Đẩy nhẹ các hộp dịch bị chồng lên nhau theo chiều dọc (thường gặp ở menu chữ dài) mà vẫn nằm trong màn hình.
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

/// Vẽ toàn bộ khung phủ lên cửa sổ phân lớp 32-bit alpha (`UpdateLayeredWindow`).
pub unsafe fn paint_overlay(h: HWND, items: &[Item], cfg: &Config) {
    if items.is_empty() {
        let _ = ShowWindow(h, SW_HIDE);
        return;
    }
    let hdc_screen = GetDC(None);
    let mon = monitor_rect_for(items[0].rect);
    let mut laid: Vec<Laid> = items.iter().map(|it| fit(hdc_screen, it, cfg, mon)).collect();
    resolve_overlaps(&mut laid, mon);

    let mut u = laid[0].boxr;
    for l in &laid[1..] {
        u.left = u.left.min(l.boxr.left);
        u.top = u.top.min(l.boxr.top);
        u.right = u.right.max(l.boxr.right);
        u.bottom = u.bottom.max(l.boxr.bottom);
    }
    // Mở rộng thêm lề đổ bóng ngoài
    let win_l = u.left - SHADOW_MARGIN;
    let win_t = u.top - SHADOW_MARGIN;
    let win_w = (u.right - u.left + 2 * SHADOW_MARGIN).max(1);
    let win_h = (u.bottom - u.top + 2 * SHADOW_MARGIN).max(1);

    let dib = create_32bit_dib(hdc_screen, win_w, win_h);
    if !dib.bits.is_null() {
        let len = (win_w as usize) * (win_h as usize) * 4;
        let canvas = std::slice::from_raw_parts_mut(dib.bits, len);
        canvas.fill(0);

        compose_cards(canvas, win_w, win_h, win_l, win_t, &laid, cfg);
        compose_texts(hdc_screen, canvas, win_w, win_h, win_l, win_t, &laid, cfg);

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
        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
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
    dib.destroy();
    ReleaseDC(None, hdc_screen);
}

struct Dib {
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
}

impl Dib {
    unsafe fn destroy(self) {
        SelectObject(self.mem_dc, self.old);
        let _ = DeleteObject(self.bmp.into());
        let _ = DeleteDC(self.mem_dc);
    }
}

unsafe fn create_32bit_dib(hdc_ref: windows::Win32::Graphics::Gdi::HDC, w: i32, h: i32) -> Dib {
    let mem_dc = CreateCompatibleDC(Some(hdc_ref));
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
    let bmp = CreateDIBSection(Some(hdc_ref), &bi, DIB_RGB_COLORS, &mut ptr, None, 0)
        .unwrap_or_default();
    let old = SelectObject(mem_dc, bmp.into());
    Dib { mem_dc, bmp, old, bits: ptr as *mut u8 }
}

/// Vẽ nền bo góc SDF khử răng cưa, bóng đổ ngoài và viền mảnh bằng alpha nhân sẵn (premultiplied BGRA).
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

        // Vùng lõi phẳng bên trong thẻ (cách góc bo và thanh nhấn) không cần tính SDF hay sqrt.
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

        for py in py_min..py_max {
            let in_flat_y = py >= iy0 && py < iy1;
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
                let fy = py as f32 + 0.5;

                let sd = sd_rounded_box(fx - cx, fy - cy, hx, hy, radius);
                let fill_cov = (0.5 - sd).clamp(0.0, 1.0);
                if fill_cov <= 0.0 {
                    continue;
                }

                // Viền 1px nằm ở mép trong [-1.2, 0.5]
                let border_cov = ((0.5 - sd).clamp(0.0, 1.0) - (-0.75 - sd).clamp(0.0, 1.0))
                    .clamp(0.0, 1.0);

                // Thanh nhấn dọc bên trái cho thẻ trạng thái (info/paused/error)
                let is_accent = l.kind != ItemKind::Translation && (fx - x0) < 4.2 && sd < -0.2;

                let mut r = fr_bg;
                let mut g = fg_bg;
                let mut b = fb_bg;
                let mut a = a_bg * fill_cov;

                if is_accent {
                    r = pal.border.0 as f32 / 255.0;
                    g = pal.border.1 as f32 / 255.0;
                    b = pal.border.2 as f32 / 255.0;
                    a = (a_bg.max(0.92)) * fill_cov;
                } else if border_cov > 0.0 {
                    let ba = a_bd * border_cov;
                    let br = pal.border.0 as f32 / 255.0;
                    let bgc = pal.border.1 as f32 / 255.0;
                    let bb = pal.border.2 as f32 / 255.0;
                    // Trộn màu viền vào nền thẻ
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

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let r = r.min(bx).min(by);
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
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

/// Vẽ chữ lên 1 DIB tạm nhỏ bằng đúng kích thước thẻ lớn nhất (tiết kiệm ~30x RAM/CPU khi toàn màn hình).
pub unsafe fn compose_texts(
    hdc_ref: windows::Win32::Graphics::Gdi::HDC,
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    origin_x: i32,
    origin_y: i32,
    laid: &[Laid],
    cfg: &Config,
) {
    if laid.is_empty() {
        return;
    }
    let max_w = laid
        .iter()
        .map(|l| (l.boxr.right - l.boxr.left).max(1))
        .max()
        .unwrap_or(1);
    let max_h = laid
        .iter()
        .map(|l| (l.boxr.bottom - l.boxr.top).max(1))
        .max()
        .unwrap_or(1);

    let scratch = create_32bit_dib(hdc_ref, max_w, max_h);
    if scratch.bits.is_null() {
        scratch.destroy();
        return;
    }
    let s_stride = max_w as usize;
    let sbuf = std::slice::from_raw_parts_mut(scratch.bits, s_stride * (max_h as usize) * 4);

    SetBkMode(scratch.mem_dc, TRANSPARENT);
    SetTextColor(scratch.mem_dc, COLORREF(0x00FF_FFFF));

    for l in laid {
        let bw = (l.boxr.right - l.boxr.left).max(1);
        let bh = (l.boxr.bottom - l.boxr.top).max(1);
        // Chỉ xóa đúng số dòng cần dùng của thẻ hiện tại thay vì toàn bộ DIB
        let clear_bytes = s_stride * (bh as usize) * 4;
        sbuf[..clear_bytes].fill(0);

        let f = make_font(l.px, &cfg.font, l.kind != ItemKind::Translation);
        let old = SelectObject(scratch.mem_dc, f.into());

        let pad_x = if l.kind != ItemKind::Translation { PAD_X + 5 } else { PAD_X };
        let local_top = ((bh - l.text_h) / 2).max(PAD_Y);
        let mut t = RECT {
            left: pad_x,
            top: local_top,
            right: (bw - pad_x).max(pad_x + 1),
            bottom: (local_top + l.text_h + 2).min(bh),
        };
        let align = if l.align_left { DT_LEFT } else { DT_CENTER };
        DrawTextW(
            scratch.mem_dc,
            &mut l.text.clone(),
            &mut t,
            DT_WORDBREAK | align | DT_NOPREFIX,
        );
        let _ = GdiFlush();
        SelectObject(scratch.mem_dc, old);
        let _ = DeleteObject(f.into());

        let pal = palette(cfg.theme, l.kind);
        let (fr, fg, fb) = (
            pal.fg.0 as f32 / 255.0,
            pal.fg.1 as f32 / 255.0,
            pal.fg.2 as f32 / 255.0,
        );
        let bx0 = l.boxr.left - origin_x;
        let by0 = l.boxr.top - origin_y;

        let lx0 = (t.left - 1).max(0);
        let lx1 = (t.right + 2).min(bw);
        let ly0 = (t.top - 1).max(0);
        let ly1 = (t.bottom + 2).min(bh);

        // Chữ chính sắc nét (màu phẳng, không đổ bóng)
        for ly in ly0..ly1 {
            let cy = by0 + ly;
            if cy < 0 || cy >= ch {
                continue;
            }
            for lx in lx0..lx1 {
                let cx = bx0 + lx;
                if cx < 0 || cx >= cw {
                    continue;
                }
                let sidx = ((ly as usize) * s_stride + (lx as usize)) * 4;
                let cov = sbuf[sidx + 1] as f32 / 255.0;
                if cov > 0.01 {
                    blend_over(canvas, cw, cx, cy, fr, fg, fb, cov);
                }
            }
        }
    }

    scratch.destroy();
}
