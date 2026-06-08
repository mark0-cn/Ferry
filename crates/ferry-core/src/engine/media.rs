//! Remote-desktop host capture loop, H.264 decode loop, file-chunk (de)compression.
use super::*;

/// Remote-desktop host capture loop (own thread): pull frames via DXGI Desktop
/// Duplication (idle = ~no CPU; falls back to GDI), tile-diff, JPEG-encode the
/// changed tiles, and stream them. Stops when `stop` is set or the peer drops.
pub(in crate::engine) fn screen_capture_loop(
    monitor: u32,
    fps: u8,
    max_w: u32,
    quality: u8,
    codec: u8,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<Message>,
) {
    use crate::screen::{self, FrameResult};
    const TILE: u32 = 256;
    let fps = fps.clamp(1, 30) as u32;
    let max_w = if max_w == 0 { 1280 } else { max_w.clamp(320, 3840) };
    let quality = quality.clamp(20, 95);
    let period = Duration::from_millis((1000 / fps).max(20) as u64);
    let mut dup = screen::Duplicator::new(monitor);
    let mut last_dims: Option<(u32, u32)> = None;
    let mut hashes: Vec<[u8; 32]> = Vec::new();
    // H.264 path (codec==1): encode the whole frame; falls back to tiles if the
    // encoder can't start or errors. `enc` is created lazily once dims are known.
    let want_h264 = codec == 1;
    let mut enc: Option<crate::screen_h264::H264Encoder> = None;
    let mut h264_dead = false;

    while !stop.load(Ordering::Relaxed) {
        let frame: Option<(u32, u32, Vec<u8>)> = match dup.as_mut() {
            Some(d) => match d.next_frame((1000 / fps).max(20)) {
                FrameResult::Frame(w, h, rgba) => Some(screen::downscale(w, h, rgba, max_w)),
                FrameResult::Timeout => continue, // nothing changed → ~no CPU
                FrameResult::Lost => {
                    std::thread::sleep(period);
                    dup = screen::Duplicator::new(monitor);
                    continue;
                }
            },
            None => {
                // GDI fallback (captures every tick; used if DXGI is unavailable).
                std::thread::sleep(period);
                let mons = screen::monitors();
                let (mx, my, mw, mh) = mons.get(monitor as usize).copied().unwrap_or(mons[0]);
                screen::capture_rect(mx, my, mw, mh)
                    .map(|r| screen::downscale(mw as u32, mh as u32, r, max_w))
            }
        };
        let Some((w, h, rgba)) = frame else { continue };
        if w == 0 || h == 0 {
            continue;
        }

        // --- H.264 path -----------------------------------------------------
        if want_h264 && !h264_dead {
            // (Re)create the encoder whenever the capture size changes.
            if enc.as_ref().map(|e| e.src_dims()) != Some((w, h)) {
                enc = None;
                match crate::screen_h264::H264Encoder::new(w, h, fps, quality) {
                    Ok(e) => {
                        let (ew, eh) = e.dims();
                        enc = Some(e);
                        last_dims = None; // so the tile path re-syncs if we later fall back
                        if tx.blocking_send(Message::ScreenVideoBegin { w: ew, h: eh }).is_err() {
                            break;
                        }
                    }
                    Err(_) => h264_dead = true, // encoder unavailable → use tiles
                }
            }
            if let Some(e) = enc.as_mut() {
                match e.encode(&rgba, w) {
                    Ok(units) => {
                        for (key, data) in units {
                            if tx.blocking_send(Message::ScreenVideo { key, data }).is_err() {
                                return;
                            }
                        }
                        continue; // frame sent as H.264; skip the tile path
                    }
                    Err(_) => {
                        h264_dead = true;
                        enc = None; // fall through to tiles from now on
                    }
                }
            }
        }
        // --- JPEG-tile path (default / H.264 fallback) ----------------------
        let cols = w.div_ceil(TILE);
        let rows = h.div_ceil(TILE);
        if last_dims != Some((w, h)) {
            last_dims = Some((w, h));
            hashes = vec![[0u8; 32]; (cols * rows) as usize];
            if tx.blocking_send(Message::ScreenBegin { w, h }).is_err() {
                break;
            }
        }
        let mut tiles: Vec<ScreenTileData> = Vec::new();
        for ty in 0..rows {
            for tcol in 0..cols {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let x = tcol * TILE;
                let y = ty * TILE;
                let tw = (w - x).min(TILE);
                let th = (h - y).min(TILE);
                let mut hasher = blake3::Hasher::new();
                for row in 0..th {
                    let s = (((y + row) * w + x) * 4) as usize;
                    hasher.update(&rgba[s..s + (tw * 4) as usize]);
                }
                let hsh = *hasher.finalize().as_bytes();
                let idx = (ty * cols + tcol) as usize;
                if hashes[idx] == hsh {
                    continue;
                }
                hashes[idx] = hsh;
                // Flat tiles (backgrounds, padding) ship as a 3-byte fill; the rest
                // as JPEG. Collect the whole frame's tiles into one message below.
                let payload = if let Some(rgb) = screen::tile_solid(&rgba, w, x, y, tw, th) {
                    TilePayload::Solid(rgb)
                } else if let Some(jpeg) =
                    screen::encode_jpeg_region(&rgba, w, x, y, tw, th, quality)
                {
                    TilePayload::Jpeg(jpeg)
                } else {
                    continue;
                };
                tiles.push(ScreenTileData { x, y, w: tw, h: th, payload });
            }
        }
        // One message per frame: a single seal + flush, not one per tile.
        if !tiles.is_empty() && tx.blocking_send(Message::ScreenTiles { tiles }).is_err() {
            break;
        }
    }
}

/// DEFLATE a file chunk. Returns `(bytes, compressed)` — `compressed` is true only
/// when it shrank by a worthwhile margin (>~3%); otherwise the raw bytes are
/// returned so already-compressed data (zip/jpg/mp4/…) isn't expanded and the
/// receiver doesn't pay to inflate it. Uses the fast level so it never becomes the
/// bottleneck on a quick LAN.
pub(in crate::engine) fn maybe_deflate(raw: &[u8]) -> (Vec<u8>, bool) {
    use flate2::{write::DeflateEncoder, Compression};
    use std::io::Write;
    let mut enc = DeflateEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::fast());
    if enc.write_all(raw).is_err() {
        return (raw.to_vec(), false);
    }
    match enc.finish() {
        Ok(z) if z.len() + raw.len() / 32 < raw.len() => (z, true),
        _ => (raw.to_vec(), false),
    }
}

/// Inverse of [`maybe_deflate`] for a chunk marked `compressed`.
pub(in crate::engine) fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::write::DeflateDecoder;
    use std::io::Write;
    let mut dec = DeflateDecoder::new(Vec::new());
    dec.write_all(data).ok()?;
    dec.finish().ok()
}

/// Viewer-side H.264 decode loop (own thread). Reads encoded access units, decodes
/// to RGBA, and emits each frame as a full-frame `ScreenTile` (so the existing
/// compositor needs no changes). Exits when the sender is dropped.
pub(in crate::engine) fn decode_video_loop(rx: std::sync::mpsc::Receiver<Vec<u8>>, evt_tx: xchan::Sender<EngineEvent>) {
    let mut dec = match crate::screen_h264::H264Decoder::new() {
        Ok(d) => d,
        Err(_) => {
            let _ = evt_tx.send(EngineEvent::Notice(
                "H.264 解码不可用，请在远程桌面里关闭 H.264".to_string(),
            ));
            return;
        }
    };
    let mut last_dims: Option<(u32, u32)> = None;
    while let Ok(data) = rx.recv() {
        if let Ok(frames) = dec.decode(&data) {
            for (w, h, rgba) in frames {
                if last_dims != Some((w, h)) {
                    last_dims = Some((w, h));
                    let _ = evt_tx.send(EngineEvent::ScreenBegin { w, h });
                }
                let _ = evt_tx.send(EngineEvent::ScreenTile { x: 0, y: 0, w, h, rgba });
            }
        }
    }
}

