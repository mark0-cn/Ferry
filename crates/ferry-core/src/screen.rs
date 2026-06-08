//! Screen capture (Windows GDI), monitor enumeration, and frame/tile encoding
//! for remote-desktop sharing.

use crate::{Error, Result};

/// Enumerate monitors as (x, y, w, h) in virtual-screen coordinates.
#[cfg(windows)]
pub fn monitors() -> Vec<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows_core::BOOL;

    unsafe extern "system" fn cb(_h: HMONITOR, _dc: HDC, rect: *mut RECT, data: LPARAM) -> BOOL {
        let v = unsafe { &mut *(data.0 as *mut Vec<(i32, i32, i32, i32)>) };
        let r = unsafe { *rect };
        v.push((r.left, r.top, r.right - r.left, r.bottom - r.top));
        BOOL(1)
    }

    let mut v: Vec<(i32, i32, i32, i32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    if v.is_empty() {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1);
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1);
        v.push((0, 0, w, h));
    }
    v
}

#[cfg(not(windows))]
pub fn monitors() -> Vec<(i32, i32, i32, i32)> {
    vec![(0, 0, 1, 1)]
}

/// Capture a screen rectangle (virtual-screen coords) as top-down RGBA.
#[cfg(windows)]
pub fn capture_rect(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    use std::mem::size_of;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None); // DC over the whole virtual desktop
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let blt = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0 as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if blt.is_err() || lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA → RGBA
            px[3] = 255;
        }
        Some(buf)
    }
}

#[cfg(not(windows))]
pub fn capture_rect(_x: i32, _y: i32, _w: i32, _h: i32) -> Option<Vec<u8>> {
    None
}

/// Capture the primary monitor as (w, h, rgba).
pub fn capture_primary() -> Option<(u32, u32, Vec<u8>)> {
    let (x, y, w, h) = monitors().into_iter().next()?;
    let rgba = capture_rect(x, y, w, h)?;
    Some((w as u32, h as u32, rgba))
}

/// Downscale an RGBA frame to `max_w` width (keeping aspect). No-op if already small.
pub fn downscale(w: u32, h: u32, rgba: Vec<u8>, max_w: u32) -> (u32, u32, Vec<u8>) {
    if max_w == 0 || w <= max_w {
        return (w, h, rgba);
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        return (w, h, Vec::new());
    };
    let oh = ((h as u64 * max_w as u64) / w as u64).max(1) as u32;
    let scaled = image::imageops::resize(&img, max_w, oh, image::imageops::FilterType::Triangle);
    (max_w, oh, scaled.into_raw())
}

/// If every pixel in the tile sub-rectangle is the same color, return that RGB.
/// Used to send an 8-byte fill instead of a JPEG for flat regions. Bails on the
/// first differing pixel, so non-flat tiles cost almost nothing.
pub fn tile_solid(rgba: &[u8], full_w: u32, x: u32, y: u32, tw: u32, th: u32) -> Option<[u8; 3]> {
    if tw == 0 || th == 0 {
        return None;
    }
    let first = {
        let s = ((y * full_w + x) * 4) as usize;
        if s + 2 >= rgba.len() {
            return None;
        }
        [rgba[s], rgba[s + 1], rgba[s + 2]]
    };
    for row in 0..th {
        let base = (((y + row) * full_w + x) * 4) as usize;
        for col in 0..tw {
            let p = base + (col * 4) as usize;
            if p + 2 >= rgba.len()
                || rgba[p] != first[0]
                || rgba[p + 1] != first[1]
                || rgba[p + 2] != first[2]
            {
                return None;
            }
        }
    }
    Some(first)
}

/// JPEG-encode a sub-rectangle of an RGBA frame (`full_w` is the frame stride in px).
pub fn encode_jpeg_region(
    rgba: &[u8],
    full_w: u32,
    x: u32,
    y: u32,
    tw: u32,
    th: u32,
    quality: u8,
) -> Option<Vec<u8>> {
    let mut rgb = vec![0u8; (tw as usize) * (th as usize) * 3];
    for row in 0..th {
        for col in 0..tw {
            let s = (((y + row) * full_w + (x + col)) * 4) as usize;
            let d = ((row * tw + col) * 3) as usize;
            if s + 2 < rgba.len() {
                rgb[d] = rgba[s];
                rgb[d + 1] = rgba[s + 1];
                rgb[d + 2] = rgba[s + 2];
            }
        }
    }
    let img = image::RgbImage::from_raw(tw, th, rgb)?;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut enc =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(20, 95));
    enc.encode_image(&img).ok()?;
    Some(out.into_inner())
}

/// Downscale (to `max_w`) and PNG-encode an RGBA frame. Returns (out_w, out_h, png).
pub fn encode_frame(w: u32, h: u32, rgba: &[u8], max_w: u32) -> Result<(u32, u32, Vec<u8>)> {
    use std::io::Cursor;
    let (ow, oh, scaled) = downscale(w, h, rgba.to_vec(), max_w);
    let img = image::RgbaImage::from_raw(ow, oh, scaled)
        .ok_or_else(|| Error::Protocol("bad frame dimensions".into()))?;
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| Error::Protocol(format!("png encode: {e}")))?;
    Ok((ow, oh, out.into_inner()))
}

/// Result of pulling a frame from the DXGI duplicator.
pub enum FrameResult {
    /// A new frame (width, height, RGBA).
    Frame(u32, u32, Vec<u8>),
    /// No change within the timeout (cheap — no capture work happened).
    Timeout,
    /// Duplication was lost (mode change, secure desktop, …) — recreate.
    Lost,
}

/// DXGI Desktop Duplication capturer: delivers frames only when the desktop
/// changes, so an idle screen costs ~no CPU (vs GDI BitBlt every tick).
#[cfg(windows)]
pub struct Duplicator {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    dup: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    sw: u32,
    sh: u32,
}

#[cfg(windows)]
impl Duplicator {
    /// Set up duplication for output `monitor` (on the default adapter).
    pub fn new(monitor: u32) -> Option<Self> {
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, ID3D11Device,
            ID3D11DeviceContext,
        };
        use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice, IDXGIOutput1};
        use windows_core::Interface;
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .ok()?;
            let device = device?;
            let context = context?;
            let dxgi_dev: IDXGIDevice = device.cast().ok()?;
            let adapter: IDXGIAdapter = dxgi_dev.GetAdapter().ok()?;
            let output = adapter.EnumOutputs(monitor).ok()?;
            let output1: IDXGIOutput1 = output.cast().ok()?;
            let dup = output1.DuplicateOutput(&device).ok()?;
            Some(Self {
                device,
                context,
                dup,
                staging: None,
                sw: 0,
                sh: 0,
            })
        }
    }

    /// Block up to `timeout_ms` for the next changed frame.
    pub fn next_frame(&mut self, timeout_ms: u32) -> FrameResult {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_STAGING, ID3D11Resource, ID3D11Texture2D,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIResource,
        };
        use windows_core::Interface;
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return FrameResult::Timeout,
                Err(_) => return FrameResult::Lost,
            }
            let Some(resource) = resource else {
                let _ = self.dup.ReleaseFrame();
                return FrameResult::Timeout;
            };
            let Ok(tex) = resource.cast::<ID3D11Texture2D>() else {
                let _ = self.dup.ReleaseFrame();
                return FrameResult::Lost;
            };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let (w, h) = (desc.Width, desc.Height);
            if self.staging.is_none() || self.sw != w || self.sh != h {
                let sdesc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st: Option<ID3D11Texture2D> = None;
                if self
                    .device
                    .CreateTexture2D(&sdesc, None, Some(&mut st))
                    .is_err()
                {
                    let _ = self.dup.ReleaseFrame();
                    return FrameResult::Lost;
                }
                self.staging = st;
                self.sw = w;
                self.sh = h;
            }
            let Some(staging) = self.staging.as_ref() else {
                let _ = self.dup.ReleaseFrame();
                return FrameResult::Lost;
            };
            let (Ok(dst), Ok(src)) =
                (staging.cast::<ID3D11Resource>(), tex.cast::<ID3D11Resource>())
            else {
                let _ = self.dup.ReleaseFrame();
                return FrameResult::Lost;
            };
            self.context.CopyResource(&dst, &src);
            let _ = self.dup.ReleaseFrame();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return FrameResult::Lost;
            }
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let stride = (w as usize) * 4;
            let mut rgba = vec![0u8; stride * (h as usize)];
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(base.add(y * pitch), stride);
                let d = y * stride;
                for x in 0..w as usize {
                    rgba[d + x * 4] = row[x * 4 + 2]; // B→R
                    rgba[d + x * 4 + 1] = row[x * 4 + 1];
                    rgba[d + x * 4 + 2] = row[x * 4]; // R→B
                    rgba[d + x * 4 + 3] = 255;
                }
            }
            self.context.Unmap(&dst, 0);
            FrameResult::Frame(w, h, rgba)
        }
    }
}

#[cfg(not(windows))]
pub struct Duplicator;

#[cfg(not(windows))]
impl Duplicator {
    pub fn new(_monitor: u32) -> Option<Self> {
        None
    }
    pub fn next_frame(&mut self, _timeout_ms: u32) -> FrameResult {
        FrameResult::Lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_frame_downscales_and_roundtrips() {
        let (w, h) = (8u32, 4u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i % 256) as u8).collect();
        let (ow, oh, png) = encode_frame(w, h, &rgba, 4).unwrap();
        assert_eq!((ow, oh), (4, 2));
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (4, 2));
    }

    #[test]
    fn jpeg_region_decodes() {
        let (w, h) = (16u32, 16u32);
        let rgba = vec![128u8; (w * h * 4) as usize];
        let jpg = encode_jpeg_region(&rgba, w, 0, 0, 8, 8, 80).unwrap();
        let img = image::load_from_memory(&jpg).unwrap();
        assert_eq!((img.width(), img.height()), (8, 8));
    }
}
