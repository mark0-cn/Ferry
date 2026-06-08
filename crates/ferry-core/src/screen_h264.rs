//! Hardware/software H.264 encode + decode via Windows Media Foundation, for the
//! remote-desktop stream. Used as an alternative to the JPEG-tile path: a real
//! video codec gives inter-frame (P-frame) compression, so full-motion screens
//! cost a fraction of the bytes.
//!
//! Everything is offline-safe: Media Foundation ships in Windows and is exposed by
//! the already-present `windows` crate — no external codec dependency (which is why
//! H.264 was chosen over openh264/rav1e/vpx, none of which build offline here).
//!
//! Both `H264Encoder::new` / `H264Decoder::new` return `Result`; the caller treats
//! any error as "codec unavailable" and falls back to the JPEG-tile path, so a
//! machine where MF misbehaves still gets remote desktop.
//!
//! We use the **synchronous** software MFTs (enumerated via `MFTEnumEx` without the
//! async/hardware flags) to avoid the event-driven async-MFT model, and rely on TCP
//! being lossless (no need for periodic recovery keyframes — each viewing session
//! gets a fresh encoder whose first frame is an IDR).

use std::mem::ManuallyDrop;
use std::sync::Once;
use windows::core::{Result, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

/// MF_VERSION = (MF_SDK_VERSION << 16) | MF_API_VERSION.
const MF_VERSION_NUM: u32 = (0x0002 << 16) | 0x0070;
/// 100-ns ticks per second (MF sample-time unit).
const HNS_PER_SEC: i64 = 10_000_000;

fn mf_init() {
    // COM must be initialized on every thread that touches MF (the encoder and each
    // decoder run on their own threads). Harmless/idempotent per thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // MFStartup is process-global; once is enough.
    static START: Once = Once::new();
    START.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION_NUM, MFSTARTUP_FULL);
    });
}

/// Pick a target bitrate (bits/sec) from resolution, fps and the quality knob.
pub fn target_bitrate(w: u32, h: u32, fps: u32, quality: u8) -> u32 {
    let raw = (w as u64) * (h as u64) * (fps.max(1) as u64) * (quality as u64) / 800;
    raw.clamp(500_000, 30_000_000) as u32
}

fn new_media_type() -> Result<IMFMediaType> {
    unsafe { MFCreateMediaType() }
}

fn frame_size(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | (h as u64)
}

fn ratio(num: u32, den: u32) -> u64 {
    ((num as u64) << 32) | (den as u64)
}

/// Enumerate a sync software MFT for the given category, with the requested H.264
/// input/output registration info. Returns the first one that activates.
unsafe fn enum_transform(
    category: GUID,
    input: Option<MFT_REGISTER_TYPE_INFO>,
    output: Option<MFT_REGISTER_TYPE_INFO>,
) -> Result<IMFTransform> {
    unsafe {
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let in_ptr = input.as_ref().map(|x| x as *const _);
        let out_ptr = output.as_ref().map(|x| x as *const _);
        MFTEnumEx(category, flags, in_ptr, out_ptr, &mut pp, &mut count)?;

        let mut chosen: Option<IMFTransform> = None;
        if !pp.is_null() {
            let slice = std::slice::from_raw_parts(pp, count as usize);
            for act in slice.iter().flatten() {
                if let Ok(t) = act.ActivateObject::<IMFTransform>() {
                    chosen = Some(t);
                    break;
                }
            }
            CoTaskMemFree(Some(pp as *const _));
        }
        chosen.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
    }
}

/// Lock an `IMFMediaBuffer`, copy its current contents out, unlock.
unsafe fn read_buffer(buf: &IMFMediaBuffer) -> Result<Vec<u8>> {
    unsafe {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: u32 = 0;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        buf.Unlock()?;
        Ok(data)
    }
}

// ---------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------

pub struct H264Encoder {
    transform: IMFTransform,
    /// Source (pre-rounding) dims, to detect when the capture size changes.
    src: (u32, u32),
    /// Encoded dims (rounded down to even for NV12).
    w: u32,
    h: u32,
    out_size: usize,
    provides_samples: bool,
    frame_dur: i64,
    frame: i64,
    nv12: Vec<u8>,
}

impl H264Encoder {
    pub fn new(src_w: u32, src_h: u32, fps: u32, quality: u8) -> Result<Self> {
        mf_init();
        let w = src_w & !1;
        let h = src_h & !1;
        if w < 16 || h < 16 {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
        }
        let fps = fps.clamp(1, 60);
        let bitrate = target_bitrate(w, h, fps, quality);

        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let transform = unsafe { enum_transform(MFT_CATEGORY_VIDEO_ENCODER, None, Some(out_info))? };

        unsafe {
            // Low-latency: no B-frames / minimal buffering.
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // Output (H.264) first, then input (NV12) — encoders require this order.
            let out = new_media_type()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, frame_size(w, h))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, ratio(fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, ratio(1, 1))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
            transform.SetOutputType(0, &out, 0)?;

            let inp = new_media_type()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, frame_size(w, h))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, ratio(fps, 1))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, ratio(1, 1))?;
            transform.SetInputType(0, &inp, 0)?;

            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples =
                (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let out_size = (info.cbSize as usize).max((w * h) as usize);

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            Ok(Self {
                transform,
                src: (src_w, src_h),
                w,
                h,
                out_size,
                provides_samples,
                frame_dur: HNS_PER_SEC / fps as i64,
                frame: 0,
                nv12: vec![0u8; (w as usize) * (h as usize) * 3 / 2],
            })
        }
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    pub fn src_dims(&self) -> (u32, u32) {
        self.src
    }

    /// Encode one RGBA frame (laid out with `full_w` pixels per row). Returns zero
    /// or more encoded H.264 access units `(is_keyframe, bytes)`.
    pub fn encode(&mut self, rgba: &[u8], full_w: u32) -> Result<Vec<(bool, Vec<u8>)>> {
        rgba_to_nv12(rgba, full_w, self.w, self.h, &mut self.nv12);

        let sample = unsafe {
            let buf = MFCreateMemoryBuffer(self.nv12.len() as u32)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), ptr, self.nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(self.nv12.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(self.frame * self.frame_dur)?;
            s.SetSampleDuration(self.frame_dur)?;
            s
        };
        self.frame += 1;

        unsafe { self.transform.ProcessInput(0, &sample, 0)? };
        self.drain()
    }

    /// Pull all available encoded samples after a ProcessInput.
    fn drain(&mut self) -> Result<Vec<(bool, Vec<u8>)>> {
        let mut out = Vec::new();
        loop {
            // Allocate an output sample unless the MFT provides its own.
            let owned = if self.provides_samples {
                None
            } else {
                unsafe {
                    let b = MFCreateMemoryBuffer(self.out_size as u32)?;
                    let s = MFCreateSample()?;
                    s.AddBuffer(&b)?;
                    Some(s)
                }
            };

            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(owned.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let hr = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };

            let produced = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut buffers[0].pEvents) };

            match hr {
                Ok(()) => {
                    let sample = produced.or(owned);
                    if let Some(sample) = sample {
                        let key = unsafe {
                            sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0
                        };
                        let buf = unsafe { sample.ConvertToContiguousBuffer()? };
                        let data = unsafe { read_buffer(&buf)? };
                        if !data.is_empty() {
                            out.push((key, data));
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

pub struct H264Decoder {
    transform: IMFTransform,
    w: u32,
    h: u32,
    stride: u32,
    out_ready: bool,
    out_size: usize,
    provides_samples: bool,
}

impl H264Decoder {
    pub fn new() -> Result<Self> {
        mf_init();
        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let transform = unsafe { enum_transform(MFT_CATEGORY_VIDEO_DECODER, Some(in_info), None)? };

        unsafe {
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let inp = new_media_type()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &inp, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        Ok(Self {
            transform,
            w: 0,
            h: 0,
            stride: 0,
            out_ready: false,
            out_size: 0,
            provides_samples: false,
        })
    }

    /// Feed one encoded access unit; returns decoded `(w, h, rgba)` frames (often
    /// 0 or 1, occasionally more as the decoder drains).
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<(u32, u32, Vec<u8>)>> {
        let sample = unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s
        };
        unsafe { self.transform.ProcessInput(0, &sample, 0)? };
        self.drain()
    }

    fn negotiate_output(&mut self) -> Result<()> {
        unsafe {
            let mut idx = 0u32;
            loop {
                match self.transform.GetOutputAvailableType(0, idx) {
                    Ok(t) => {
                        let sub = t.GetGUID(&MF_MT_SUBTYPE);
                        if sub == Ok(MFVideoFormat_NV12) {
                            self.transform.SetOutputType(0, &t, 0)?;
                            self.read_output_format(&t)?;
                            return Ok(());
                        }
                        idx += 1;
                    }
                    Err(_) => break,
                }
            }
            // No NV12 offered: take the first available type.
            let t = self.transform.GetOutputAvailableType(0, 0)?;
            self.transform.SetOutputType(0, &t, 0)?;
            self.read_output_format(&t)?;
            Ok(())
        }
    }

    unsafe fn read_output_format(&mut self, t: &IMFMediaType) -> Result<()> {
        unsafe {
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            self.w = (size >> 32) as u32;
            self.h = (size & 0xffff_ffff) as u32;
            self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(self.w).max(self.w);
            let info = self.transform.GetOutputStreamInfo(0)?;
            self.provides_samples =
                (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            self.out_size = (info.cbSize as usize)
                .max((self.stride as usize) * (self.h as usize) * 3 / 2);
            self.out_ready = true;
            Ok(())
        }
    }

    fn drain(&mut self) -> Result<Vec<(u32, u32, Vec<u8>)>> {
        let mut frames = Vec::new();
        loop {
            if !self.out_ready {
                // Output type not negotiated yet; do it now (after first input).
                match self.negotiate_output() {
                    Ok(()) => {}
                    Err(_) => return Ok(frames),
                }
            }

            let owned = if self.provides_samples {
                None
            } else {
                unsafe {
                    let b = MFCreateMemoryBuffer(self.out_size as u32)?;
                    let s = MFCreateSample()?;
                    s.AddBuffer(&b)?;
                    Some(s)
                }
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(owned.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let hr = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };

            let produced = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut buffers[0].pEvents) };

            match hr {
                Ok(()) => {
                    if let Some(sample) = produced.or(owned) {
                        let buf = unsafe { sample.ConvertToContiguousBuffer()? };
                        let nv12 = unsafe { read_buffer(&buf)? };
                        if self.w > 0 && self.h > 0 {
                            let rgba = nv12_to_rgba(&nv12, self.w, self.h, self.stride);
                            frames.push((self.w, self.h, rgba));
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.out_ready = false; // re-negotiate on next loop turn
                }
                Err(e) => return Err(e),
            }
        }
        Ok(frames)
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Color conversion (BT.601 limited range, integer fixed point)
// ---------------------------------------------------------------------------

#[inline]
fn clip8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// RGBA (stride `full_w` px) → packed NV12 of `w`×`h` (both even). Chroma is the
/// average of each 2×2 block.
fn rgba_to_nv12(rgba: &[u8], full_w: u32, w: u32, h: u32, out: &mut [u8]) {
    let fw = full_w as usize;
    let w = w as usize;
    let h = h as usize;
    let y_size = w * h;
    // Luma.
    for y in 0..h {
        let row = y * fw * 4;
        let yrow = y * w;
        for x in 0..w {
            let p = row + x * 4;
            let r = rgba[p] as i32;
            let g = rgba[p + 1] as i32;
            let b = rgba[p + 2] as i32;
            out[yrow + x] = clip8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16);
        }
    }
    // Chroma (interleaved U,V at half resolution, averaged over 2×2).
    for by in 0..h / 2 {
        for bx in 0..w / 2 {
            let mut rs = 0i32;
            let mut gs = 0i32;
            let mut bs = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let p = (by * 2 + dy) * fw * 4 + (bx * 2 + dx) * 4;
                    rs += rgba[p] as i32;
                    gs += rgba[p + 1] as i32;
                    bs += rgba[p + 2] as i32;
                }
            }
            let r = rs / 4;
            let g = gs / 4;
            let b = bs / 4;
            let u = clip8(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128);
            let v = clip8(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128);
            let idx = y_size + (by * (w / 2) + bx) * 2;
            out[idx] = u;
            out[idx + 1] = v;
        }
    }
}

/// NV12 (`stride` bytes/row, `w`×`h`) → RGBA `w`×`h`.
fn nv12_to_rgba(nv12: &[u8], w: u32, h: u32, stride: u32) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    let stride = (stride as usize).max(w);
    let y_plane = stride * h;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let yrow = y * stride;
        let uvrow = y_plane + (y / 2) * stride;
        let orow = y * w * 4;
        for x in 0..w {
            let yi = yrow + x;
            let ui = uvrow + (x / 2) * 2;
            if yi >= nv12.len() || ui + 1 >= nv12.len() {
                continue;
            }
            let c = nv12[yi] as i32 - 16;
            let d = nv12[ui] as i32 - 128;
            let e = nv12[ui + 1] as i32 - 128;
            let o = orow + x * 4;
            out[o] = clip8((298 * c + 409 * e + 128) >> 8);
            out[o + 1] = clip8((298 * c - 100 * d - 208 * e + 128) >> 8);
            out[o + 2] = clip8((298 * c + 516 * d + 128) >> 8);
            out[o + 3] = 255;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_roundtrip_is_close() {
        // A flat mid-gray survives YUV round-trip near-exactly.
        let (w, h) = (16u32, 16u32);
        let rgba = vec![128u8; (w * h * 4) as usize];
        let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
        rgba_to_nv12(&rgba, w, w, h, &mut nv12);
        let back = nv12_to_rgba(&nv12, w, h, w);
        for px in back.chunks_exact(4) {
            assert!((px[0] as i32 - 128).abs() <= 3);
            assert!((px[1] as i32 - 128).abs() <= 3);
            assert!((px[2] as i32 - 128).abs() <= 3);
            assert_eq!(px[3], 255);
        }
    }

    #[test]
    fn bitrate_is_bounded() {
        assert!(target_bitrate(1920, 1080, 30, 75) >= 500_000);
        assert!(target_bitrate(64, 64, 1, 20) >= 500_000);
        assert!(target_bitrate(3840, 2160, 60, 95) <= 30_000_000);
    }
}
