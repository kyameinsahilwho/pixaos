//! Screen capture: Windows.Graphics.Capture (primary) and DXGI Desktop Duplication (fallback).
//! Both are polled from the CFR pacing thread; a new frame is copied into the converter's BGRA
//! source texture, so the last picture stays available for repeats.

use crate::clock::{hns_to_us, qpc_ticks_to_us};
use crate::gpu::{tex_size, Converter, Gpu};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

pub enum Grab {
    /// a new picture was copied into the source texture; capture time on the sender clock
    New { ts_us: i64 },
    /// nothing new (static screen) -> the caller repeats the last picture
    Same,
    /// the source is gone (window closed / WGC item closed)
    Closed,
}

#[derive(Clone, Copy)]
pub enum Target {
    Monitor(HMONITOR),
    Window(HWND),
}
// plain handles, valid process-wide
unsafe impl Send for Target {}

pub fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

pub fn window_title(h: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

/// Exact title first, then a case-insensitive substring match over visible top-level windows.
pub fn find_window(title: &str) -> Option<HWND> {
    unsafe {
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        if let Ok(h) = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) {
            if !h.is_invalid() {
                return Some(h);
            }
        }
        struct Ctx {
            needle: String,
            found: Option<HWND>,
        }
        unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
            let ctx = &mut *(lp.0 as *mut Ctx);
            if IsWindowVisible(h).as_bool() {
                let t = window_title(h).to_lowercase();
                if !t.is_empty() && t.contains(&ctx.needle) {
                    ctx.found = Some(h);
                    return false.into();
                }
            }
            true.into()
        }
        let mut ctx = Ctx { needle: title.to_lowercase(), found: None };
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        ctx.found
    }
}

// ---------------------------------------------------------------------------------------------
// Windows.Graphics.Capture
// ---------------------------------------------------------------------------------------------

pub struct Wgc {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    d3d: IDirect3DDevice,
    pool_size: SizeInt32,
    closed: Arc<AtomicBool>,
    pub border_off: bool,
    pub item_size: (i32, i32),
    superseded: u64,
}

unsafe impl Send for Wgc {}

impl Wgc {
    pub fn new(gpu: &Gpu, target: Target, cursor: bool) -> Result<Wgc> {
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(Error::new(E_NOTIMPL, "WGC not supported"));
        }
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = match target {
                Target::Monitor(m) => interop.CreateForMonitor(m)?,
                Target::Window(h) => interop.CreateForWindow(h)?,
            };
            let dxgi: IDXGIDevice = gpu.device.cast()?;
            let d3d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            // Borderless capture (Win11 24H2+). Unpackaged apps may need to ask first.
            let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|op| op.get());
            let border_off = session.SetIsBorderRequired(false).is_ok();
            let closed = Arc::new(AtomicBool::new(false));
            let c2 = closed.clone();
            let _ = item.Closed(&TypedEventHandler::new(move |_, _| {
                c2.store(true, Ordering::SeqCst);
                Ok(())
            }));
            session.StartCapture()?;
            Ok(Wgc { item_size: (size.Width, size.Height), _item: item, pool, session, d3d, pool_size: size, closed, border_off, superseded: 0 })
        }
    }

    pub fn grab(&mut self, gpu: &Gpu, conv: &mut Converter) -> Result<Grab> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(Grab::Closed);
        }
        // drain: keep only the newest frame (older ones go straight back to the pool)
        let mut last: Option<Direct3D11CaptureFrame> = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            if let Some(old) = last.replace(f) {
                let _ = old.Close();
                self.superseded += 1;
            }
        }
        let Some(frame) = last else { return Ok(Grab::Same) };
        let ts_us = hns_to_us(frame.SystemRelativeTime()?.Duration);
        let content = frame.ContentSize()?;
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = access.GetInterface()?;
            let (tw, th) = tex_size(&tex);
            let cw = (content.Width.max(1) as u32).min(tw);
            let ch = (content.Height.max(1) as u32).min(th);
            let src = conv.source(tw, th)?;
            conv.set_content(cw, ch);
            let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: cw, bottom: ch, back: 1 };
            gpu.ctx.CopySubresourceRegion(&src, 0, 0, 0, 0, &tex, 0, Some(&bx));
        }
        let _ = frame.Close();
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            // window resized: future frames come in the new size
            self.pool_size = content;
            self.pool.Recreate(&self.d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content)?;
        }
        Ok(Grab::New { ts_us })
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

// ---------------------------------------------------------------------------------------------
// DXGI Desktop Duplication (fallback). Handles ACCESS_LOST / ACCESS_DENIED (lock screen, UAC,
// mode change) by re-creating the duplication every 500 ms; the last picture keeps repeating.
// Note: DDA does not composite the mouse pointer into the image (not drawn in this fallback).
// ---------------------------------------------------------------------------------------------

pub struct Dda {
    output: IDXGIOutput1,
    device: ID3D11Device,
    dup: Option<IDXGIOutputDuplication>,
    retry_at: Instant,
    pub lost_count: u32,
    pub last_err: String,
    superseded: u64,
}

unsafe impl Send for Dda {}

impl Dda {
    pub fn new(gpu: &Gpu, mon: HMONITOR) -> Result<Dda> {
        unsafe {
            let mut j = 0;
            let mut found = None;
            while let Ok(o) = gpu.adapter.EnumOutputs(j) {
                j += 1;
                let d = o.GetDesc()?;
                if d.Monitor == mon || found.is_none() && d.AttachedToDesktop.as_bool() {
                    let hit = d.Monitor == mon;
                    found = Some(o);
                    if hit {
                        break;
                    }
                }
            }
            let output: IDXGIOutput1 = found.ok_or_else(|| Error::new(E_FAIL, "no DXGI output for monitor"))?.cast()?;
            let mut d = Dda { output, device: gpu.device.clone(), dup: None, retry_at: Instant::now(), lost_count: 0, last_err: String::new(), superseded: 0 };
            d.try_open()?;
            Ok(d)
        }
    }

    fn try_open(&mut self) -> Result<()> {
        self.retry_at = Instant::now() + Duration::from_millis(500);
        match unsafe { self.output.DuplicateOutput(&self.device) } {
            Ok(dup) => {
                self.dup = Some(dup);
                Ok(())
            }
            Err(e) => {
                self.last_err = format!("{}", e);
                Err(e)
            }
        }
    }

    pub fn grab(&mut self, gpu: &Gpu, conv: &mut Converter) -> Result<Grab> {
        if self.dup.is_none() {
            if Instant::now() < self.retry_at || self.try_open().is_err() {
                return Ok(Grab::Same);
            }
        }
        let dup = self.dup.clone().unwrap();
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match dup.AcquireNextFrame(0, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Grab::Same),
                Err(e) => {
                    // DXGI_ERROR_ACCESS_LOST, E_ACCESSDENIED (secure desktop), device removed...
                    self.lost_count += 1;
                    self.last_err = format!("{}", e);
                    self.dup = None;
                    self.retry_at = Instant::now() + Duration::from_millis(500);
                    return Ok(Grab::Same);
                }
            }
            let mut out = Grab::Same;
            if info.AccumulatedFrames > 1 {
                self.superseded += (info.AccumulatedFrames - 1) as u64;
            }
            if info.LastPresentTime != 0 {
                if let Some(r) = res.as_ref() {
                    let tex: ID3D11Texture2D = r.cast()?;
                    let (w, h) = tex_size(&tex);
                    let src = conv.source(w, h)?;
                    conv.set_content(w, h);
                    gpu.ctx.CopyResource(&src, &tex);
                    out = Grab::New { ts_us: qpc_ticks_to_us(info.LastPresentTime) };
                }
            }
            drop(res);
            let _ = dup.ReleaseFrame();
            Ok(out)
        }
    }
}

pub enum Source {
    Wgc(Wgc),
    Dda(Dda),
}

impl Source {
    pub fn name(&self) -> &'static str {
        match self {
            Source::Wgc(_) => "WGC",
            Source::Dda(_) => "DDA",
        }
    }
    /// Captured pictures discarded inside the capture API since the last call (newer one won).
    pub fn take_superseded(&mut self) -> u64 {
        match self {
            Source::Wgc(w) => std::mem::take(&mut w.superseded),
            Source::Dda(d) => std::mem::take(&mut d.superseded),
        }
    }
    pub fn grab(&mut self, gpu: &Gpu, conv: &mut Converter) -> Result<Grab> {
        match self {
            Source::Wgc(w) => w.grab(gpu, conv),
            Source::Dda(d) => d.grab(gpu, conv),
        }
    }
}
