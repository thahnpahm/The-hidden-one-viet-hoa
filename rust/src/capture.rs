//! Chụp màn hình hiệu năng cao & an toàn anti-cheat (ACE):
//! 1. Windows Graphics Capture (WGC) theo HWND/Monitor (bỏ qua overlay tự nhiên, không cần `WDA_EXCLUDEFROMCAPTURE`)
//! 2. DXGI Desktop Duplication (`IDXGIOutput5::DuplicateOutput1` + `GetFrameDirtyRects` + `CopySubresourceRegion` đúng ROI)
//! 3. GDI `BitBlt` dùng lại `DIBSection` làm dự phòng cuối cùng
//! Hỗ trợ HDR FP16 -> sRGB tone-mapping và lấy viền cửa sổ chính xác qua `DwmGetWindowAttribute` (không gọi `OpenProcess`).

use std::{ffi::c_void, mem::size_of, thread, time::{Duration, Instant}};

use windows::{
    core::{Interface, Result},
    Foundation::TimeSpan,
    Graphics::{
        Capture::{
            Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND, POINT, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource,
                ID3D11Texture2D, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING,
            },
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Dxgi::{
                Common::{
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5,
                IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
            },
            Gdi::{
                BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC,
                DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow,
                ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
                HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
                MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
            },
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RoInitialize, RO_INIT_MULTITHREADED,
        },
        UI::WindowsAndMessaging::{
            GetClientRect, GetForegroundWindow, GetSystemMetrics, GetWindowRect, IsIconic,
            IsWindowVisible, SM_CXSCREEN, SM_CYSCREEN,
        },
    },
};

use crate::config::CaptureBackend;

const DEFAULT_SDR_WHITE_NITS: f32 = 200.0;
const BACKEND_COOLDOWN: Duration = Duration::from_secs(15);

pub struct CaptureOutput<'a> {
    pub pixels: &'a [u8],
    pub w: i32,
    pub h: i32,
    /// `true` khi WGC/DXGI xác nhận khung hình / vùng ROI không đổi (bỏ qua băm & OCR).
    pub unchanged: bool,
    /// `true` khi nguồn chụp tách riêng HWND game nên không chụp nhầm cửa sổ overlay ngoài.
    pub excludes_overlay_natively: bool,
    #[allow(dead_code)]
    pub is_hdr: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveBackend {
    Wgc,
    Dxgi,
    BitBlt,
}

pub struct ScreenCapturer {
    wgc: Option<WgcCapturer>,
    dxgi: Option<DxgiCapturer>,
    bitblt: BitBltCapturer,
    wgc_fail_until: Option<Instant>,
    dxgi_fail_until: Option<Instant>,
    #[allow(dead_code)]
    pub last_backend: ActiveBackend,
}

impl ScreenCapturer {
    pub fn new() -> Self {
        Self {
            wgc: None,
            dxgi: None,
            bitblt: BitBltCapturer::new(),
            wgc_fail_until: None,
            dxgi_fail_until: None,
            last_backend: ActiveBackend::BitBlt,
        }
    }

    /// Giải phóng bộ đệm chụp khi tạm dừng (tiết kiệm 8–33 MB RAM/VRAM).
    pub fn release_buffers(&mut self) {
        self.wgc = None;
        self.dxgi = None;
        unsafe {
            self.bitblt.free_bmp();
        }
    }

    pub fn capture_target(
        &mut self,
        pref: CaptureBackend,
        r: RECT,
        target_hwnd: Option<HWND>,
    ) -> Result<CaptureOutput<'_>> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }

        let now = Instant::now();
        let try_wgc = matches!(pref, CaptureBackend::Wgc)
            || (pref == CaptureBackend::Auto && self.wgc_fail_until.is_none_or(|t| now >= t));
        if try_wgc {
            let wgc = self.wgc.get_or_insert_with(WgcCapturer::new);
            match wgc.capture(r, target_hwnd) {
                Ok((len, unchanged, excludes, is_hdr)) => {
                    self.last_backend = ActiveBackend::Wgc;
                    self.wgc_fail_until = None;
                    let pixels = &self.wgc.as_ref().unwrap().buf[..len];
                    return Ok(CaptureOutput {
                        pixels,
                        w,
                        h,
                        unchanged,
                        excludes_overlay_natively: excludes,
                        is_hdr,
                    });
                }
                Err(_) => {
                    self.wgc = None;
                    if pref == CaptureBackend::Auto {
                        self.wgc_fail_until = Some(now + BACKEND_COOLDOWN);
                    }
                }
            }
            if pref == CaptureBackend::Wgc {
                // Nếu user ép WGC mà lỗi tạm thời, vẫn rơi xuống dự phòng thay vì kẹt đen màn hình.
            }
        }

        let try_dxgi = matches!(pref, CaptureBackend::Dxgi | CaptureBackend::Wgc)
            || (pref == CaptureBackend::Auto && self.dxgi_fail_until.is_none_or(|t| now >= t));
        if try_dxgi {
            let dxgi = self.dxgi.get_or_insert_with(DxgiCapturer::new);
            match dxgi.capture(r) {
                Ok((len, unchanged, is_hdr)) => {
                    self.last_backend = ActiveBackend::Dxgi;
                    self.dxgi_fail_until = None;
                    let pixels = &self.dxgi.as_ref().unwrap().buf[..len];
                    return Ok(CaptureOutput {
                        pixels,
                        w,
                        h,
                        unchanged,
                        excludes_overlay_natively: false,
                        is_hdr,
                    });
                }
                Err(_) => {
                    self.dxgi = None;
                    if pref == CaptureBackend::Auto {
                        self.dxgi_fail_until = Some(now + BACKEND_COOLDOWN);
                    }
                }
            }
        }

        let px = self.bitblt.capture(r)?;
        self.last_backend = ActiveBackend::BitBlt;
        Ok(CaptureOutput {
            pixels: px,
            w,
            h,
            unchanged: false,
            excludes_overlay_natively: false,
            is_hdr: false,
        })
    }
}

// ---------------- Windows Graphics Capture (WGC) ----------------

struct WgcSession {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    origin: POINT,
    pool_size: SizeInt32,
    is_window: bool,
    is_hdr: bool,
    key_hwnd: isize,
    key_mon: isize,
}

impl Drop for WgcSession {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct WgcCapturer {
    d3d: Option<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)>,
    sess: Option<WgcSession>,
    staging: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    buf: Vec<u8>,
    last_rect: RECT,
    has_cached: bool,
}

impl WgcCapturer {
    fn new() -> Self {
        Self {
            d3d: None,
            sess: None,
            staging: None,
            buf: Vec::new(),
            last_rect: RECT::default(),
            has_cached: false,
        }
    }

    fn ensure_d3d(&mut self) -> Result<()> {
        if self.d3d.is_some() {
            return Ok(());
        }
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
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
            )?;
            let dev = dev.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let ctx = ctx.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let dxgi_dev: IDXGIDevice = dev.cast()?;
            let insp = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev)?;
            let rt_dev: IDirect3DDevice = insp.cast()?;
            self.d3d = Some((dev, ctx, rt_dev));
        }
        Ok(())
    }

    fn capture(&mut self, r: RECT, target_hwnd: Option<HWND>) -> Result<(usize, bool, bool, bool)> {
        self.ensure_d3d()?;
        let (dev, ctx, rt_dev) = self.d3d.as_ref().unwrap().clone();
        let hmon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
        let key_hwnd = target_hwnd.map(|h| h.0 as isize).unwrap_or(0);
        let key_mon = hmon.0 as isize;

        let need_rebuild = match self.sess {
            None => true,
            Some(ref s) => {
                if key_hwnd != 0 {
                    !s.is_window || s.key_hwnd != key_hwnd
                } else {
                    s.is_window || s.key_mon != key_mon
                }
            }
        };

        if need_rebuild {
            self.sess = None;
            self.has_cached = false;
            self.sess = Some(create_wgc_session(&rt_dev, target_hwnd, hmon)?);
        }

        let roi_w = (r.right - r.left).max(1) as u32;
        let roi_h = (r.bottom - r.top).max(1) as u32;
        let expected_len = (roi_w as usize) * (roi_h as usize) * 4;
        let same_rect = rects_eq(self.last_rect, r);
        if !same_rect {
            self.has_cached = false;
            self.last_rect = r;
        }

        // Làm mới gốc tọa độ cửa sổ (nếu người dùng kéo cửa sổ game)
        let (origin, is_window, is_hdr) = {
            let s = self.sess.as_mut().unwrap();
            if s.is_window {
                if let Some(hw) = target_hwnd {
                    let mut wr = RECT::default();
                    unsafe {
                        if GetWindowRect(hw, &mut wr).is_ok() {
                            s.origin = POINT { x: wr.left, y: wr.top };
                        }
                    }
                }
            }
            (s.origin, s.is_window, s.is_hdr)
        };

        // Rút hết hàng đợi khung hình để luôn lấy khung mới nhất (tránh trễ khung cũ).
        let mut latest_frame = None;
        let pool = &self.sess.as_ref().unwrap().pool;
        for _ in 0..8 {
            match pool.TryGetNextFrame() {
                Ok(f) => latest_frame = Some(f),
                Err(_) => break,
            }
        }
        if latest_frame.is_none() && !self.has_cached {
            for _ in 0..30 {
                thread::sleep(Duration::from_millis(5));
                if let Ok(f) = pool.TryGetNextFrame() {
                    latest_frame = Some(f);
                    break;
                }
            }
        }

        let Some(frame) = latest_frame else {
            if self.has_cached && self.buf.len() >= expected_len {
                return Ok((expected_len, true, is_window, is_hdr));
            }
            return Err(windows::core::Error::from(E_FAIL));
        };

        let content_sz = frame.ContentSize()?;
        if content_sz.Width > 0 && content_sz.Height > 0 {
            let s = self.sess.as_mut().unwrap();
            if content_sz.Width != s.pool_size.Width || content_sz.Height != s.pool_size.Height {
                let fmt = if s.is_hdr {
                    DirectXPixelFormat::R16G16B16A16Float
                } else {
                    DirectXPixelFormat::B8G8R8A8UIntNormalized
                };
                let _ = s.pool.Recreate(&rt_dev, fmt, 2, content_sz);
                s.pool_size = content_sz;
            }
        }

        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
        unsafe {
            copy_roi_texture_to_bgra(
                &dev,
                &ctx,
                &src_tex,
                origin,
                r,
                &mut self.staging,
                &mut self.buf,
            )?;
        }
        let _ = frame.Close();
        self.has_cached = true;
        Ok((expected_len, false, is_window, is_hdr))
    }
}

fn create_wgc_session(
    rt_dev: &IDirect3DDevice,
    target_hwnd: Option<HWND>,
    hmon: HMONITOR,
) -> Result<WgcSession> {
    unsafe {
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let (item, origin, is_window, key_hwnd) = if let Some(hw) = target_hwnd {
            let it: GraphicsCaptureItem = interop.CreateForWindow(hw)?;
            let mut wr = RECT::default();
            let _ = GetWindowRect(hw, &mut wr);
            (it, POINT { x: wr.left, y: wr.top }, true, hw.0 as isize)
        } else {
            let it: GraphicsCaptureItem = interop.CreateForMonitor(hmon)?;
            let mr = monitor_rect_from_hmon(hmon);
            (it, POINT { x: mr.left, y: mr.top }, false, 0)
        };

        let is_hdr = monitor_is_hdr(hmon);
        let pix_fmt = if is_hdr {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let mut sz = item.Size()?;
        if sz.Width <= 0 || sz.Height <= 0 {
            return Err(windows::core::Error::from(E_FAIL));
        }
        sz.Width = sz.Width.max(1);
        sz.Height = sz.Height.max(1);

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(rt_dev, pix_fmt, 2, sz)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 1_000_000 }); // 100ms
        let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);
        session.StartCapture()?;

        Ok(WgcSession {
            _item: item,
            pool,
            session,
            origin,
            pool_size: sz,
            is_window,
            is_hdr,
            key_hwnd,
            key_mon: hmon.0 as isize,
        })
    }
}

// ---------------- DXGI Desktop Duplication ----------------

struct DxgiCapturer {
    dev: Option<ID3D11Device>,
    ctx: Option<ID3D11DeviceContext>,
    dupl: Option<IDXGIOutputDuplication>,
    mon_rect: RECT,
    key_mon: isize,
    is_hdr: bool,
    staging: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    buf: Vec<u8>,
    dirty_rects: Vec<RECT>,
    last_rect: RECT,
    has_cached: bool,
}

impl DxgiCapturer {
    fn new() -> Self {
        Self {
            dev: None,
            ctx: None,
            dupl: None,
            mon_rect: RECT::default(),
            key_mon: 0,
            is_hdr: false,
            staging: None,
            buf: Vec::new(),
            dirty_rects: Vec::with_capacity(64),
            last_rect: RECT::default(),
            has_cached: false,
        }
    }

    fn ensure_dupl(&mut self, hmon: HMONITOR) -> Result<()> {
        let key = hmon.0 as isize;
        if self.dupl.is_some() && self.key_mon == key {
            return Ok(());
        }
        self.dupl = None;
        self.has_cached = false;
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut ai = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0u32;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let desc = output.GetDesc()?;
                    if desc.Monitor != hmon {
                        continue;
                    }
                    let mut dev: Option<ID3D11Device> = None;
                    let mut ctx: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        &adapter,
                        windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                        Default::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        Some(&[D3D_FEATURE_LEVEL_11_0]),
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        Some(&mut ctx),
                    )?;
                    let dev = dev.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                    let ctx = ctx.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                    let is_hdr = output
                        .cast::<IDXGIOutput6>()
                        .ok()
                        .and_then(|o6| o6.GetDesc1().ok())
                        .is_some_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
                    let dupl = if let Ok(o5) = output.cast::<IDXGIOutput5>() {
                        o5.DuplicateOutput1(
                            &dev,
                            0,
                            &[DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT],
                        )
                    } else {
                        let o1: IDXGIOutput1 = output.cast()?;
                        o1.DuplicateOutput(&dev)
                    }?;
                    self.dev = Some(dev);
                    self.ctx = Some(ctx);
                    self.dupl = Some(dupl);
                    self.mon_rect = desc.DesktopCoordinates;
                    self.key_mon = key;
                    self.is_hdr = is_hdr;
                    return Ok(());
                }
            }
        }
        Err(windows::core::Error::from(E_FAIL))
    }

    fn capture(&mut self, r: RECT) -> Result<(usize, bool, bool)> {
        let hmon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
        self.ensure_dupl(hmon)?;
        let (w, h) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
        let expected_len = (w as usize) * (h as usize) * 4;
        if !rects_eq(self.last_rect, r) {
            self.has_cached = false;
            self.last_rect = r;
        }

        let dupl = self.dupl.as_ref().unwrap().clone();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;

        unsafe {
            match dupl.AcquireNextFrame(16, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.has_cached && self.buf.len() >= expected_len {
                        return Ok((expected_len, true, self.is_hdr));
                    }
                    return Err(e);
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    self.dupl = None;
                    self.has_cached = false;
                    return Err(e);
                }
                Err(e) => return Err(e),
            }

            // Bỏ qua GPU->CPU readback nếu mọi dirty rect từ DXGI đều nằm ngoài vùng ROI đang quét.
            if self.has_cached && info.AccumulatedFrames > 0 && info.TotalMetadataBufferSize > 0 {
                let needed_rects =
                    (info.TotalMetadataBufferSize as usize) / size_of::<RECT>() + 4;
                if self.dirty_rects.len() < needed_rects {
                    self.dirty_rects.resize(needed_rects, RECT::default());
                }
                let mut bytes_req = 0u32;
                let buf_bytes = (self.dirty_rects.len() * size_of::<RECT>()) as u32;
                if dupl
                    .GetFrameDirtyRects(buf_bytes, self.dirty_rects.as_mut_ptr(), &mut bytes_req)
                    .is_ok()
                {
                    let n = (bytes_req as usize) / size_of::<RECT>();
                    let rel_roi = RECT {
                        left: r.left - self.mon_rect.left,
                        top: r.top - self.mon_rect.top,
                        right: r.right - self.mon_rect.left,
                        bottom: r.bottom - self.mon_rect.top,
                    };
                    let any_hit = self.dirty_rects[..n].iter().any(|d| {
                        d.left < rel_roi.right
                            && d.right > rel_roi.left
                            && d.top < rel_roi.bottom
                            && d.bottom > rel_roi.top
                    });
                    if n > 0 && !any_hit && self.buf.len() >= expected_len {
                        let _ = dupl.ReleaseFrame();
                        return Ok((expected_len, true, self.is_hdr));
                    }
                }
            }

            let src_res = res.ok_or_else(|| {
                let _ = dupl.ReleaseFrame();
                windows::core::Error::from(E_FAIL)
            })?;
            let src_tex: ID3D11Texture2D = match src_res.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = dupl.ReleaseFrame();
                    return Err(e);
                }
            };

            let copy_res = copy_roi_texture_to_bgra(
                self.dev.as_ref().unwrap(),
                self.ctx.as_ref().unwrap(),
                &src_tex,
                POINT {
                    x: self.mon_rect.left,
                    y: self.mon_rect.top,
                },
                r,
                &mut self.staging,
                &mut self.buf,
            );
            let _ = dupl.ReleaseFrame();
            copy_res?;
            self.has_cached = true;
            Ok((expected_len, false, self.is_hdr))
        }
    }
}

impl Drop for DxgiCapturer {
    fn drop(&mut self) {
        self.dupl = None;
    }
}

// ---------------- Shared GPU ROI Readback & HDR Tone-Mapping ----------------

unsafe fn copy_roi_texture_to_bgra(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    src_tex: &ID3D11Texture2D,
    src_origin: POINT,
    roi: RECT,
    staging_slot: &mut Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    out_buf: &mut Vec<u8>,
) -> Result<()> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    src_tex.GetDesc(&mut desc);
    if desc.Width == 0 || desc.Height == 0 {
        return Err(windows::core::Error::from(E_FAIL));
    }

    let roi_w = (roi.right - roi.left).max(1) as u32;
    let roi_h = (roi.bottom - roi.top).max(1) as u32;
    let out_len = (roi_w as usize) * (roi_h as usize) * 4;
    out_buf.resize(out_len, 0);

    let sx0 = (roi.left - src_origin.x).clamp(0, desc.Width as i32) as u32;
    let sy0 = (roi.top - src_origin.y).clamp(0, desc.Height as i32) as u32;
    let sx1 = (roi.right - src_origin.x).clamp(sx0 as i32, desc.Width as i32) as u32;
    let sy1 = (roi.bottom - src_origin.y).clamp(sy0 as i32, desc.Height as i32) as u32;
    let copy_w = sx1.saturating_sub(sx0);
    let copy_h = sy1.saturating_sub(sy0);
    if copy_w == 0 || copy_h == 0 {
        out_buf.fill(0);
        return Ok(());
    }

    let need_new = match staging_slot {
        Some((_, sw, sh, fmt)) => *sw != copy_w || *sh != copy_h || *fmt != desc.Format,
        None => true,
    };
    if need_new {
        let sdesc = D3D11_TEXTURE2D_DESC {
            Width: copy_w,
            Height: copy_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        dev.CreateTexture2D(&sdesc, None, Some(&mut tex))?;
        let tex = tex.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        *staging_slot = Some((tex, copy_w, copy_h, desc.Format));
    }

    let staging = &staging_slot.as_ref().unwrap().0;
    let src_box = D3D11_BOX {
        left: sx0,
        top: sy0,
        front: 0,
        right: sx1,
        bottom: sy1,
        back: 1,
    };
    let dst_res: ID3D11Resource = staging.cast()?;
    let src_res: ID3D11Resource = src_tex.cast()?;
    ctx.CopySubresourceRegion(&dst_res, 0, 0, 0, 0, &src_res, 0, Some(&src_box));

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    ctx.Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    let dst_stride = (roi_w as usize) * 4;
    let src_ptr = mapped.pData as *const u8;
    let pitch = mapped.RowPitch as usize;

    if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        if copy_w < roi_w || copy_h < roi_h {
            out_buf.fill(0);
        }
        for row in 0..(copy_h as usize) {
            let srow = std::slice::from_raw_parts(
                src_ptr.add(row * pitch) as *const u16,
                (copy_w as usize) * 4,
            );
            let drow = &mut out_buf[row * dst_stride..row * dst_stride + (copy_w as usize) * 4];
            tonemap_fp16_to_bgra8(srow, drow, DEFAULT_SDR_WHITE_NITS);
        }
    } else {
        let row_bytes = (copy_w as usize) * 4;
        if copy_w < roi_w || copy_h < roi_h {
            out_buf.fill(0);
        }
        for row in 0..(copy_h as usize) {
            let srow = std::slice::from_raw_parts(src_ptr.add(row * pitch), row_bytes);
            out_buf[row * dst_stride..row * dst_stride + row_bytes].copy_from_slice(srow);
        }
    }

    ctx.Unmap(&dst_res, 0);
    Ok(())
}

/// Chuyển đổi buffer scRGB FP16 (HDR) sang BGRA8 sRGB có tone-mapping để tránh cháy sáng chữ trắng khi bật Windows HDR.
pub fn tonemap_fp16_to_bgra8(src_fp16: &[u16], dst_bgra: &mut [u8], sdr_white_nits: f32) {
    let scale = 80.0 / sdr_white_nits.max(80.0);
    let n = (src_fp16.len() / 4).min(dst_bgra.len() / 4);
    for i in 0..n {
        let r_lin = (f16_to_f32(src_fp16[i * 4]) * scale).max(0.0);
        let g_lin = (f16_to_f32(src_fp16[i * 4 + 1]) * scale).max(0.0);
        let b_lin = (f16_to_f32(src_fp16[i * 4 + 2]) * scale).max(0.0);

        let r_tm = reinhard_hdr(r_lin);
        let g_tm = reinhard_hdr(g_lin);
        let b_tm = reinhard_hdr(b_lin);

        dst_bgra[i * 4] = linear_to_srgb_u8(b_tm);
        dst_bgra[i * 4 + 1] = linear_to_srgb_u8(g_tm);
        dst_bgra[i * 4 + 2] = linear_to_srgb_u8(r_tm);
        dst_bgra[i * 4 + 3] = 255;
    }
}

#[inline]
fn reinhard_hdr(v: f32) -> f32 {
    if v <= 1.0 {
        v
    } else {
        // Nén mềm phần siêu sáng > 1.0 mà giữ nguyên vùng chữ/UI SDR (<= 1.0)
        1.0 - 0.5 / (v * v)
    }
}

#[inline]
fn linear_to_srgb_u8(x: f32) -> u8 {
    let x = x.clamp(0.0, 1.0);
    let s = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Giải mã IEEE-754 half-precision (`u16`) sang `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mant = (bits & 0x03ff) as u32;
    let fbits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (e << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(fbits)
}

// ---------------- GDI BitBlt Dự phòng ----------------

struct BitBltCapturer {
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl BitBltCapturer {
    fn new() -> Self {
        Self {
            mem_dc: HDC::default(),
            bmp: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
        }
    }

    fn capture(&mut self, r: RECT) -> Result<&[u8]> {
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

impl Drop for BitBltCapturer {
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

// ---------------- Helpers hình học & cửa sổ (an toàn ACE: không gọi OpenProcess) ----------------

fn rects_eq(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

unsafe fn monitor_rect_from_hmon(hmon: HMONITOR) -> RECT {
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

unsafe fn monitor_is_hdr(hmon: HMONITOR) -> bool {
    let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return false };
    let mut ai = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(ai) {
        ai += 1;
        let mut oi = 0u32;
        while let Ok(output) = adapter.EnumOutputs(oi) {
            oi += 1;
            if let Ok(d) = output.GetDesc() {
                if d.Monitor == hmon {
                    return output
                        .cast::<IDXGIOutput6>()
                        .ok()
                        .and_then(|o6| o6.GetDesc1().ok())
                        .is_some_and(|d1| {
                            d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        });
                }
            }
        }
    }
    false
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
        monitor_rect_from_hmon(hmon)
    }
}

/// Lấy `(HWND, RECT)` cửa sổ đang thao tác bằng `DwmGetWindowAttribute` (loại viền bóng mờ Win10/11), không gọi `OpenProcess`.
pub fn foreground_window_bounds(own_overlay: HWND, own_select: HWND) -> Option<(HWND, RECT)> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == own_overlay || fg == own_select {
            return None;
        }
        if !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return None;
        }
        let mon = foreground_monitor_rect(own_overlay, own_select);
        let mut ext = RECT::default();
        if DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            let r = RECT {
                left: ext.left.max(mon.left),
                top: ext.top.max(mon.top),
                right: ext.right.min(mon.right),
                bottom: ext.bottom.min(mon.bottom),
            };
            if r.right - r.left >= 200 && r.bottom - r.top >= 150 {
                return Some((fg, r));
            }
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
        let r = RECT {
            left: tl.x.max(mon.left),
            top: tl.y.max(mon.top),
            right: (tl.x + w).min(mon.right),
            bottom: (tl.y + h).min(mon.bottom),
        };
        if r.right - r.left >= 200 && r.bottom - r.top >= 150 {
            Some((fg, r))
        } else {
            None
        }
    }
}

/// Tìm HWND phù hợp để WGC chụp trực tiếp cửa sổ game khi đang bật chế độ Toàn màn hình.
pub fn foreground_capture_hwnd(own_overlay: HWND, own_select: HWND, target_rect: RECT) -> Option<HWND> {
    let (fg, r) = foreground_window_bounds(own_overlay, own_select)?;
    let (tw, th) = ((target_rect.right - target_rect.left).max(1), (target_rect.bottom - target_rect.top).max(1));
    let (fw, fh) = (r.right - r.left, r.bottom - r.top);
    // Chỉ chụp theo HWND nếu cửa sổ foreground thực sự phủ >= 70% màn hình đang quét (tức game borderless/fullscreen).
    if fw * 10 >= tw * 7 && fh * 10 >= th * 7 {
        Some(fg)
    } else {
        None
    }
}
