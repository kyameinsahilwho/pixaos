//! Intel Quick Sync hardware encoder through the Media Foundation async MFT
//! ("Intel Quick Sync Video H.264 Encoder MFT" / "Intel Hardware H265 Encoder MFT"),
//! fed zero-copy with D3D11 NV12 textures via IMFDXGIDeviceManager.
//!
//! Threads: an event thread blocks on IMFMediaEventGenerator::GetEvent and forwards
//! NeedInput/HaveOutput into the same channel that carries frames from the pacing thread;
//! the encoder thread owns the MFT and serialises ProcessInput/ProcessOutput/ICodecAPI calls.

use std::mem::ManuallyDrop;
use std::sync::mpsc::{Receiver, Sender};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::*;

use crate::gpu::Gpu;

pub struct SendBox<T>(pub T);
unsafe impl<T> Send for SendBox<T> {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RcMode {
    PeakVbr,
    UnconstrainedVbr,
}

#[derive(Clone, Debug)]
pub struct EncSettings {
    pub hevc: bool,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub kbps: u32,
    pub peak_pct: u32,
    pub vbv_ms: u32,
    pub gop_frames: u32,
    pub quality: u32,
    pub rc: RcMode,
}

pub struct Encoder {
    pub mft: IMFTransform,
    pub api: Option<ICodecAPI>,
    pub events: IMFMediaEventGenerator,
    #[allow(dead_code)]
    pub name: String,
    provides_samples: bool,
    out_cb: u32,
    pub param_sets: Vec<u8>,
    pub log: Vec<String>,
    pub cur_kbps: u32,
    s: EncSettings,
}

unsafe impl Send for Encoder {}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn var_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_UI4;
        (*var.Anonymous.Anonymous).Anonymous.ulVal = v;
    }
    var
}

fn var_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_BOOL;
        (*var.Anonymous.Anonymous).Anonymous.boolVal = VARIANT_BOOL(if v { -1 } else { 0 });
    }
    var
}

fn guid_name(g: &GUID) -> &'static str {
    match *g {
        x if x == CODECAPI_AVEncCommonRateControlMode => "RateControlMode",
        x if x == CODECAPI_AVEncCommonMeanBitRate => "MeanBitRate",
        x if x == CODECAPI_AVEncCommonMaxBitRate => "MaxBitRate",
        x if x == CODECAPI_AVEncCommonBufferSize => "BufferSize",
        x if x == CODECAPI_AVEncMPVGOPSize => "GOPSize",
        x if x == CODECAPI_AVEncMPVDefaultBPictureCount => "DefaultBPictureCount",
        x if x == CODECAPI_AVLowLatencyMode => "LowLatencyMode",
        x if x == CODECAPI_AVEncCommonQualityVsSpeed => "QualityVsSpeed",
        x if x == CODECAPI_AVEncVideoForceKeyFrame => "ForceKeyFrame",
        x if x == CODECAPI_AVEncH264CABACEnable => "CABACEnable",
        x if x == CODECAPI_AVEncVideoInputColorPrimaries => "InColorPrimaries",
        x if x == CODECAPI_AVEncVideoInputColorTransferFunction => "InColorTransfer",
        x if x == CODECAPI_AVEncVideoInputColorTransferMatrix => "InColorMatrix",
        x if x == CODECAPI_AVEncVideoInputColorNominalRange => "InNominalRange",
        x if x == CODECAPI_AVEncVideoOutputColorPrimaries => "OutColorPrimaries",
        x if x == CODECAPI_AVEncVideoOutputColorTransferFunction => "OutColorTransfer",
        x if x == CODECAPI_AVEncVideoOutputColorTransferMatrix => "OutColorMatrix",
        x if x == CODECAPI_AVEncVideoOutputColorNominalRange => "OutNominalRange",
        _ => "?",
    }
}

fn set_media_colour(t: &IMFMediaType) -> Result<()> {
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}

pub enum EncMsg {
    Frame(SendBox<IMFSample>, i64),
    NeedInput,
    HaveOutput,
    #[allow(dead_code)]
    Event(u32),
    EventError(String),
    Stop,
}

pub struct EncodedAu {
    pub pts_us: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

impl Encoder {
    pub fn create(gpu: &Gpu, s: &EncSettings) -> Result<Encoder> {
        unsafe {
            let sub = if s.hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
            let inp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let outp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
            let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(&inp), Some(&outp), &mut acts, &mut n)?;
            let mut list: Vec<(IMFActivate, String)> = Vec::new();
            for i in 0..n as usize {
                if let Some(a) = std::ptr::read(acts.add(i)) {
                    let mut buf = [0u16; 256];
                    let mut len = 0u32;
                    let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len));
                    list.push((a, String::from_utf16_lossy(&buf[..len as usize])));
                }
            }
            CoTaskMemFree(Some(acts as _));
            // prefer Intel; otherwise the first hardware MFT
            list.sort_by_key(|(_, nm)| if nm.contains("Intel") { 0 } else { 1 });
            let (act, name) = list.into_iter().next().ok_or_else(|| Error::new(E_FAIL, "no hardware encoder MFT for this codec"))?;
            let mft: IMFTransform = act.ActivateObject()?;
            let mut log = vec![format!("MFT: {}", name)];

            let attrs = mft.GetAttributes()?;
            let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            if !is_async {
                return Err(Error::new(E_FAIL, "encoder MFT is not async (unexpected for a hardware MFT)"));
            }
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            // quality first: never ask for the low-latency rate control
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 0);

            let mut token = 0u32;
            let mut mgr: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(&gpu.device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;

            let api: Option<ICodecAPI> = mft.cast().ok();
            let events: IMFMediaEventGenerator = mft.cast()?;
            let mut e = Encoder { mft, api, events, name, provides_samples: true, out_cb: 0, param_sets: vec![], log: vec![], cur_kbps: s.kbps, s: s.clone() };
            e.log.append(&mut log);

            // ICodecAPI before the media types (rate-control mode, B-frames and GOP are
            // read when the output type is set), then again after (some MFTs reset them).
            e.apply_static_props(true);

            let ot = MFCreateMediaType()?;
            ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ot.SetGUID(&MF_MT_SUBTYPE, &sub)?;
            ot.SetUINT32(&MF_MT_AVG_BITRATE, s.kbps * 1000)?;
            ot.SetUINT64(&MF_MT_FRAME_RATE, pack(s.fps, 1))?;
            ot.SetUINT64(&MF_MT_FRAME_SIZE, pack(s.w, s.h))?;
            ot.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = if s.hevc { eAVEncH265VProfile_Main_420_8.0 as u32 } else { eAVEncH264VProfile_High.0 as u32 };
            ot.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            set_media_colour(&ot)?;
            e.mft.SetOutputType(0, &ot, 0)?;

            let it = MFCreateMediaType()?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            it.SetUINT64(&MF_MT_FRAME_RATE, pack(s.fps, 1))?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, pack(s.w, s.h))?;
            it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            set_media_colour(&it)?;
            e.mft.SetInputType(0, &it, 0)?;

            e.apply_static_props(false);

            let info = e.mft.GetOutputStreamInfo(0)?;
            e.provides_samples = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
            e.out_cb = info.cbSize.max(1 << 20);
            e.read_seq_header();

                        e.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            e.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(e)
        }
    }

    fn set_prop(&mut self, g: &GUID, v: VARIANT, quiet: bool) -> bool {
        let Some(api) = &self.api else { return false };
        let supported = unsafe { api.IsSupported(g) }.is_ok();
        let r = unsafe { api.SetValue(g, &v) };
        if !quiet {
            let val = unsafe { (*v.Anonymous.Anonymous).Anonymous.ulVal };
            self.log.push(format!(
                "  ICodecAPI {:<20} = {:<10} supported={} set={}",
                guid_name(g),
                val,
                supported,
                match &r {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("{:#010x}", e.code().0),
                }
            ));
        }
        r.is_ok()
    }

    fn apply_static_props(&mut self, quiet: bool) {
        let s = self.s.clone();
        let rc = match s.rc {
            RcMode::PeakVbr => eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
            RcMode::UnconstrainedVbr => eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
        };
        let bps = s.kbps * 1000;
        let peak = (s.kbps as u64 * s.peak_pct as u64 * 10) as u32;
        // VBV: mean rate x vbv_ms. The Intel MFT takes BufferSize in BYTES (verified: 8,000,000
        // produced an SPS HRD cpb_size of 64 Mbit), so convert bits -> bytes.
        let vbv = (s.kbps as u64 * s.vbv_ms as u64 / 8) as u32;
        self.set_prop(&CODECAPI_AVEncCommonRateControlMode, var_u32(rc), quiet);
        self.set_prop(&CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0), quiet);
        self.set_prop(&CODECAPI_AVEncMPVGOPSize, var_u32(s.gop_frames), quiet);
        self.set_prop(&CODECAPI_AVLowLatencyMode, var_bool(false), quiet);
        self.set_prop(&CODECAPI_AVEncCommonQualityVsSpeed, var_u32(s.quality), quiet);
        self.set_prop(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bps), quiet);
        if s.rc == RcMode::PeakVbr {
            self.set_prop(&CODECAPI_AVEncCommonMaxBitRate, var_u32(peak), quiet);
        }
        self.set_prop(&CODECAPI_AVEncCommonBufferSize, var_u32(vbv), quiet);
        if !s.hevc {
            self.set_prop(&CODECAPI_AVEncH264CABACEnable, var_bool(true), quiet);
        }
        // NOTE: CODECAPI_AVEncVideo{Input,Output}Color{Primaries,TransferFunction,TransferMatrix,NominalRange}
        // are all rejected (E_INVALIDARG, IsSupported=false) by both Intel MFTs -> see vui.rs.
    }

    /// Ask for an IDR on the next input frame (PROTOCOL 8.3).
    pub fn force_key(&mut self) -> bool {
        self.set_prop(&CODECAPI_AVEncVideoForceKeyFrame, var_u32(1), true)
    }

    /// Change the mean (and peak) bitrate at runtime (PROTOCOL 8.4).
    pub fn set_bitrate(&mut self, kbps: u32) -> bool {
        let peak = (kbps as u64 * self.s.peak_pct as u64 * 10) as u32;
        let ok = self.set_prop(&CODECAPI_AVEncCommonMeanBitRate, var_u32(kbps * 1000), true);
        if self.s.rc == RcMode::PeakVbr {
            self.set_prop(&CODECAPI_AVEncCommonMaxBitRate, var_u32(peak), true);
        }
        // keep the VBV at vbv_ms of the new mean rate (bytes, see apply_static_props)
        self.set_prop(&CODECAPI_AVEncCommonBufferSize, var_u32((kbps as u64 * self.s.vbv_ms as u64 / 8) as u32), true);
        if ok {
            self.cur_kbps = kbps;
        }
        ok
    }

    fn read_seq_header(&mut self) {
        unsafe {
            if let Ok(t) = self.mft.GetOutputCurrentType(0) {
                if let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut b = vec![0u8; n as usize];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None).is_ok() {
                        self.param_sets = b;
                    }
                }
            }
        }
    }

    pub fn process_input(&mut self, sample: &IMFSample) -> Result<()> {
        unsafe { self.mft.ProcessInput(0, sample, 0) }
    }

    /// Pull one encoded AU after METransformHaveOutput.
    pub fn process_output(&mut self) -> Result<Option<EncodedAu>> {
        unsafe {
            let mut sample_in: Option<IMFSample> = None;
            if !self.provides_samples {
                let s = MFCreateSample()?;
                let b = MFCreateMemoryBuffer(self.out_cb)?;
                s.AddBuffer(&b)?;
                sample_in = Some(s);
            }
            let mut db = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample_in), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut db, &mut status);
            let sample = ManuallyDrop::take(&mut db[0].pSample);
            let _ev = ManuallyDrop::take(&mut db[0].pEvents);
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.read_seq_header();
                    self.log.push("output stream change -> output type renegotiated".into());
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else { return Ok(None) };
            let t = sample.GetSampleTime().unwrap_or(0);
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buf = sample.ConvertToContiguousBuffer()?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(p, len as usize).to_vec();
            let _ = buf.Unlock();
            Ok(Some(EncodedAu { pts_us: t / 10, key: clean, data }))
        }
    }

    pub fn shutdown(&self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Blocking event pump (own thread). Ends when the MFT is shut down.
pub fn event_thread(events: SendBox<IMFMediaEventGenerator>, tx: Sender<EncMsg>) {
    let events = events.0;
    loop {
        let ev = unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) };
        match ev {
            Ok(ev) => {
                let t = unsafe { ev.GetType() }.unwrap_or(0);
                let m = if t == METransformNeedInput.0 as u32 {
                    EncMsg::NeedInput
                } else if t == METransformHaveOutput.0 as u32 {
                    EncMsg::HaveOutput
                } else {
                    EncMsg::Event(t)
                };
                if tx.send(m).is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(EncMsg::EventError(format!("{}", e)));
                return;
            }
        }
    }
}

/// Wrap an NV12 texture as an MF sample (zero copy).
pub fn make_sample(tex: &ID3D11Texture2D, pts_us: i64, dur_us: i64) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            if let Ok(n) = b2.GetContiguousLength() {
                let _ = buf.SetCurrentLength(n);
            }
        }
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(pts_us * 10)?;
        s.SetSampleDuration(dur_us * 10)?;
        Ok(s)
    }
}

#[allow(dead_code)]
pub fn drain_rx(rx: &Receiver<EncMsg>) {
    while rx.try_recv().is_ok() {}
}
