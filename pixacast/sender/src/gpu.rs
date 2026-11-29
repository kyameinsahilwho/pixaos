//! Direct3D 11 device (shared by capture, the video processor and the MF encoder) and the
//! GPU colour converter: BGRA (any size) -> NV12 1280x720, BT.709 limited range, letterboxed.

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub adapter_name: String,
}

// D3D11 with multithread protection on is free-threaded.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

pub fn create_gpu() -> Result<Gpu> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut chosen: Option<(IDXGIAdapter1, String)> = None;
        let mut i = 0;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let d = a.GetDesc1()?;
            let name = String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string();
            // skip software adapters (DXGI_ADAPTER_FLAG_SOFTWARE = 2) and Microsoft Basic Render (vendor 0x1414)
            if (d.Flags & 2) != 0 || d.VendorId == 0x1414 {
                continue;
            }
            chosen = Some((a, name));
            break;
        }
        let (adapter, adapter_name) = chosen.ok_or_else(|| Error::new(E_FAIL, "no hardware DXGI adapter"))?;
        let mut device = None;
        let mut ctx = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
        let device = device.unwrap();
        let ctx = ctx.unwrap();
        // The MFT drives this device from its own worker threads.
        let mt: ID3D11Multithread = ctx.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        Ok(Gpu { device, ctx, adapter, adapter_name })
    }
}

pub fn tex_size(t: &ID3D11Texture2D) -> (u32, u32) {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { t.GetDesc(&mut d) };
    (d.Width, d.Height)
}

/// BGRA source texture (filled by capture) -> ring of NV12 output textures (fed to the encoder).
pub struct Converter {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    vctx1: Option<ID3D11VideoContext1>,
    fps: u32,
    out_w: u32,
    out_h: u32,
    // per input size
    in_w: u32,
    in_h: u32,
    src_tex: Option<ID3D11Texture2D>,
    src_view: Option<ID3D11VideoProcessorInputView>,
    enumr: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    ring: Vec<(ID3D11Texture2D, Option<ID3D11VideoProcessorOutputView>)>,
    next: usize,
    /// the visible part of the source texture (window capture can be smaller than the texture)
    content_w: u32,
    content_h: u32,
    pub colour_api: &'static str,
}

unsafe impl Send for Converter {}

pub const RING: usize = 10;

impl Converter {
    pub fn new(gpu: &Gpu, out_w: u32, out_h: u32, fps: u32) -> Result<Converter> {
        unsafe {
            let vdev: ID3D11VideoDevice = gpu.device.cast()?;
            let vctx: ID3D11VideoContext = gpu.ctx.cast()?;
            let vctx1: Option<ID3D11VideoContext1> = vctx.cast().ok();
            let mut ring = Vec::with_capacity(RING);
            for _ in 0..RING {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: out_w,
                    Height: out_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                gpu.device.CreateTexture2D(&desc, None, Some(&mut t))?;
                ring.push((t.unwrap(), None));
            }
            Ok(Converter {
                device: gpu.device.clone(),
                ctx: gpu.ctx.clone(),
                vdev,
                vctx,
                vctx1,
                fps,
                out_w,
                out_h,
                in_w: 0,
                in_h: 0,
                src_tex: None,
                src_view: None,
                enumr: None,
                vp: None,
                ring,
                next: 0,
                content_w: 0,
                content_h: 0,
                colour_api: "",
            })
        }
    }

    /// Make sure the BGRA source texture is at least `w`x`h`; (re)build the video processor
    /// when the source size changes. Returns the source texture to copy the capture into.
    pub fn source(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        if self.src_tex.is_none() || w != self.in_w || h != self.in_h {
            self.rebuild(w, h)?;
        }
        Ok(self.src_tex.clone().unwrap())
    }

    pub fn set_content(&mut self, w: u32, h: u32) {
        self.content_w = w.min(self.in_w).max(1);
        self.content_h = h.min(self.in_h).max(1);
    }

    fn rebuild(&mut self, w: u32, h: u32) -> Result<()> {
        unsafe {
            self.src_view = None;
            self.vp = None;
            for r in self.ring.iter_mut() {
                r.1 = None;
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
            let src = t.unwrap();
            // start black, so a window smaller than its texture shows no garbage
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 },
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 },
                OutputWidth: self.out_w,
                OutputHeight: self.out_h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
            };
            let enumr = self.vdev.CreateVideoProcessorEnumerator(&cd)?;
            let vp = self.vdev.CreateVideoProcessor(&enumr, 0)?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut iv = None;
            self.vdev.CreateVideoProcessorInputView(&src, &enumr, &ivd, Some(&mut iv))?;
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            for r in self.ring.iter_mut() {
                let mut ov = None;
                self.vdev.CreateVideoProcessorOutputView(&r.0, &enumr, &ovd, Some(&mut ov))?;
                r.1 = ov;
            }
            // Colour: sRGB/BT.709 full-range RGB in, BT.709 studio (16-235) YCbCr out.
            if let Some(v1) = &self.vctx1 {
                v1.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                v1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
                self.colour_api = "ColorSpace1 RGB_FULL_G22_NONE_P709 -> YCBCR_STUDIO_G22_LEFT_P709";
            } else {
                // legacy bitfield: Usage:1 RGB_Range:1 YCbCr_Matrix:1 YCbCr_xvYCC:1 Nominal_Range:2
                let inp = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 }; // RGB full range
                let out = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) }; // BT.709, 16-235
                self.vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &inp);
                self.vctx.VideoProcessorSetOutputColorSpace(&vp, &out);
                self.colour_api = "legacy COLOR_SPACE (709, 16-235)";
            }
            self.vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            self.vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
            self.vctx.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);
            self.in_w = w;
            self.in_h = h;
            self.content_w = w;
            self.content_h = h;
            self.src_tex = Some(src);
            self.src_view = iv;
            self.enumr = Some(enumr);
            self.vp = Some(vp);
            Ok(())
        }
    }

    /// Scale/convert the current source into the next ring texture. Returns (texture, slot).
    pub fn convert(&mut self) -> Result<(ID3D11Texture2D, usize)> {
        let vp = self.vp.clone().ok_or_else(|| Error::new(E_FAIL, "converter has no source yet"))?;
        let slot = self.next;
        self.next = (self.next + 1) % self.ring.len();
        let (tex, ov) = (&self.ring[slot].0, self.ring[slot].1.clone().unwrap());
        unsafe {
            let (cw, ch) = (self.content_w as i32, self.content_h as i32);
            let src = RECT { left: 0, top: 0, right: cw, bottom: ch };
            // letterbox / pillarbox into the output, keeping the aspect ratio
            let (ow, oh) = (self.out_w as i64, self.out_h as i64);
            let (dw, dh) = if (cw as i64) * oh > (ch as i64) * ow {
                (ow, ((ch as i64 * ow) / cw as i64) & !1)
            } else {
                (((cw as i64 * oh) / ch as i64) & !1, oh)
            };
            let dx = ((ow - dw) / 2) & !1;
            let dy = ((oh - dh) / 2) & !1;
            let dst = RECT { left: dx as i32, top: dy as i32, right: (dx + dw) as i32, bottom: (dy + dh) as i32 };
            self.vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&src));
            self.vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dst));
            self.vctx.VideoProcessorSetOutputTargetRect(&vp, false, None);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(self.src_view.clone()),
                ..Default::default()
            };
            let r = self.vctx.VideoProcessorBlt(&vp, &ov, 0, std::slice::from_ref(&stream));
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            r?;
            let _ = &self.ctx;
        }
        Ok((tex.clone(), slot))
    }
}
