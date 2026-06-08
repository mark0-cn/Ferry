//! Per-connection inbound message dispatch loop (handles every Message variant).
use super::*;

pub(in crate::engine) async fn read_loop<R>(
    ctx: &Ctx,
    reader: &mut R,
    peer: &DeviceInfo,
    transfers: &mut HashMap<u64, Recv>,
    reply_tx: &mpsc::Sender<Message>,
    pending: &ResumeMap,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    // Only inject remote input while we're actively streaming to this viewer.
    let mut streaming = false;
    // Viewer-side H.264 decoder thread (the MFT is stateful; keep it on one thread).
    // Encoded units go in via the channel; decoded RGBA comes out as ScreenTile events.
    let mut video_dec: Option<std::sync::mpsc::Sender<Vec<u8>>> = None;
    loop {
        match read_message(reader, &ctx.cipher).await? {
            Message::ClipboardText { hash, text } => {
                tracing::info!("clipboard text from '{}' ({} bytes)", peer.name, text.len());
                record_history(ctx, HistoryContent::Text(text.clone())).await;
                let _ = ctx
                    .clip_cmd_tx
                    .send(ClipboardCommand::ApplyText { hash, text });
            }
            Message::ClipboardImage { hash, png, .. } => match png_to_rgba(&png) {
                Ok((width, height, rgba)) => {
                    tracing::info!("clipboard image from '{}' ({width}x{height})", peer.name);
                    record_history(
                        ctx,
                        HistoryContent::Image {
                            rgba: rgba.clone(),
                            width: width as usize,
                            height: height as usize,
                        },
                    )
                    .await;
                    let _ = ctx.clip_cmd_tx.send(ClipboardCommand::ApplyImage {
                        hash,
                        width: width as usize,
                        height: height as usize,
                        rgba,
                    });
                }
                Err(e) => tracing::warn!("decode image from '{}': {e}", peer.name),
            },
            Message::FileOffer { id, name, size, hash, kind } => {
                match begin_recv(ctx, transfers, id, name, size, hash, kind).await {
                    Ok(offset) => {
                        let _ = reply_tx.send(Message::FileResume { id, offset }).await;
                    }
                    Err(e) => tracing::warn!("file offer rejected: {e}"),
                }
            }
            Message::FileResume { id, offset } => {
                if let Some(tx) = pending.lock().await.remove(&id) {
                    let _ = tx.send(offset);
                }
            }
            Message::FileChunk { id, data, compressed } => {
                if let Some(t) = transfers.get_mut(&id) {
                    let chunk = if compressed { inflate(&data) } else { Some(data) };
                    if let Some(data) = chunk {
                        if t.file.write_all(&data).await.is_ok() {
                            t.hasher.update(&data);
                            t.written += data.len() as u64;
                            if t.written - t.last_progress >= PROGRESS_STEP
                                || t.written == t.size
                            {
                                let _ = ctx.evt_tx.send(EngineEvent::Progress {
                                    id,
                                    label: format!("⬇ {} ← {}", t.name, peer.name),
                                    done: t.written,
                                    total: t.size,
                                });
                                t.last_progress = t.written;
                            }
                        }
                    }
                }
            }
            Message::FileEnd { id } => {
                if let Some(t) = transfers.remove(&id) {
                    finish_recv(ctx, peer, t).await;
                }
            }
            Message::FileCancel { id } => {
                if let Some(t) = transfers.remove(&id) {
                    let _ = tokio::fs::remove_file(&t.part).await;
                    tracing::info!("transfer #{id} cancelled by peer");
                }
            }
            Message::SyncDelete { rel_path } => {
                apply_sync_delete(ctx, peer, &rel_path).await;
            }
            Message::ClipOffer { id, files } => {
                *ctx.clip_current.lock().unwrap() = Some((peer.id.to_string(), id, files.len()));
                ctx.winclip.advertise();
                tracing::info!("'{}' offers {} clipboard file(s) [{id}]", peer.name, files.len());
                let _ = ctx.evt_tx.send(EngineEvent::Notice(format!(
                    "{} 复制了 {} 个文件，可在资源管理器粘贴",
                    peer.name,
                    files.len()
                )));
            }
            Message::ClipPull { id } => {
                let paths = ctx.offered_files.lock().await.get(&id).cloned().unwrap_or_default();
                if !paths.is_empty() {
                    send_clip_files(ctx, peer.id.to_string(), peer.name.clone(), paths, id).await;
                }
            }
            Message::SyncIndex { entries } => {
                if let Some(dir) = ctx.sync_dir.clone() {
                    for (rel_path, _hash) in entries {
                        let name = rel_path.rsplit('/').next().unwrap_or(&rel_path);
                        if name.starts_with(".ferry-")
                            || name.ends_with(".part")
                            || is_excluded(ctx, &rel_path)
                        {
                            continue;
                        }
                        if let Some(dest) = safe_join(&dir, &rel_path) {
                            if !dest.exists() {
                                let _ = reply_tx.send(Message::SyncRequest { rel_path }).await;
                            }
                        }
                    }
                }
            }
            Message::SyncRequest { rel_path } => {
                if let Some(dir) = ctx.sync_dir.clone() {
                    if let Some(path) = safe_join(&dir, &rel_path) {
                        if path.is_file() {
                            send_sync_file_to(
                                ctx,
                                peer.id.to_string(),
                                peer.name.clone(),
                                rel_path,
                                path,
                            )
                            .await;
                        }
                    }
                }
            }
            // Folder-sync push announcement: decide whole-file pull vs delta.
            Message::SyncOffer { rel_path, hash, size } => {
                if let Some(dir) = ctx.sync_dir.clone() {
                    let name = rel_path.rsplit('/').next().unwrap_or(&rel_path);
                    let skip = name.starts_with(".ferry-")
                        || name.ends_with(".part")
                        || is_excluded(ctx, &rel_path);
                    if !skip {
                        if let Some(dest) = safe_join(&dir, &rel_path) {
                            let local = file_hash_if_exists(&dest).await;
                            if local == Some(hash) {
                                // Already up to date.
                                ctx.sync_cache.lock().await.insert(rel_path.clone(), hash);
                            } else if local.is_none()
                                || size < crate::delta::MIN_DELTA_FILE
                                || size > DELTA_MAX_FILE
                            {
                                // No old copy (or too small/large to bother): pull whole.
                                let _ = reply_tx.send(Message::SyncRequest { rel_path }).await;
                            } else {
                                // Have an older copy: send signatures, ask for a delta.
                                let dest2 = dest.clone();
                                let sig = tokio::task::spawn_blocking(move || {
                                    let old = std::fs::read(&dest2).ok()?;
                                    let bs = crate::delta::choose_block_size(old.len() as u64);
                                    Some((bs, crate::delta::signatures(&old, bs)))
                                })
                                .await;
                                match sig {
                                    Ok(Some((block_size, sigs))) => {
                                        let _ = reply_tx
                                            .send(Message::SyncDeltaSig {
                                                rel_path,
                                                target: hash,
                                                block_size,
                                                sigs,
                                            })
                                            .await;
                                    }
                                    _ => {
                                        let _ = reply_tx
                                            .send(Message::SyncRequest { rel_path })
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Delta request (we are the source): build ops from our current file.
            Message::SyncDeltaSig { rel_path, target: _, block_size, sigs } => {
                if let Some(dir) = ctx.sync_dir.clone() {
                    if let Some(path) = safe_join(&dir, &rel_path) {
                        if path.is_file() {
                            let path2 = path.clone();
                            let built = tokio::task::spawn_blocking(move || {
                                let new = std::fs::read(&path2).ok()?;
                                if new.len() as u64 > DELTA_MAX_FILE {
                                    return None;
                                }
                                let hash = *blake3::hash(&new).as_bytes();
                                let ops = crate::delta::diff(&new, block_size, &sigs);
                                Some((hash, ops))
                            })
                            .await;
                            match built {
                                Ok(Some((hash, ops))) => {
                                    let _ = reply_tx
                                        .send(Message::SyncDeltaOps {
                                            rel_path,
                                            target: hash,
                                            block_size,
                                            ops,
                                        })
                                        .await;
                                }
                                _ => {
                                    // Couldn't build a delta: just stream the whole file.
                                    send_sync_file_to(
                                        ctx,
                                        peer.id.to_string(),
                                        peer.name.clone(),
                                        rel_path,
                                        path,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }
            }
            // Delta result (we requested it): rebuild + verify, else pull whole.
            Message::SyncDeltaOps { rel_path, target, block_size, ops } => {
                if let Some(dir) = ctx.sync_dir.clone() {
                    if let Some(dest) = safe_join(&dir, &rel_path) {
                        let dest2 = dest.clone();
                        let rebuilt = tokio::task::spawn_blocking(move || {
                            let old = std::fs::read(&dest2).ok()?;
                            let out = crate::delta::apply(&old, &ops, block_size)?;
                            let h = *blake3::hash(&out).as_bytes();
                            Some((out, h))
                        })
                        .await;
                        match rebuilt {
                            Ok(Some((out, h))) if h == target => {
                                let part = temp_part_path(&dir, &target);
                                let name =
                                    rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
                                if tokio::fs::write(&part, &out).await.is_ok() {
                                    finish_sync_recv(ctx, peer, &part, &name, &rel_path, h).await;
                                } else {
                                    let _ =
                                        reply_tx.send(Message::SyncRequest { rel_path }).await;
                                }
                            }
                            _ => {
                                // Verification failed or apply error: whole-file fallback.
                                let _ = reply_tx.send(Message::SyncRequest { rel_path }).await;
                            }
                        }
                    }
                }
            }
            Message::KvmHello { enabled, edge, screen_w, screen_h } => {
                *ctx.kvm_peer.lock().await = if enabled {
                    Some(KvmPeer {
                        id: peer.id.to_string(),
                        name: peer.name.clone(),
                        edge,
                        w: screen_w,
                        h: screen_h,
                    })
                } else {
                    None
                };
                if enabled {
                    let _ = ctx.evt_tx.send(EngineEvent::KvmPeerGeom {
                        name: peer.name.clone(),
                        w: screen_w,
                        h: screen_h,
                    });
                }
                tracing::info!("KVM peer '{}' enabled={enabled} edge={edge:?}", peer.name);
            }
            Message::KvmEnter { y_norm } => {
                if ctx.kvm_active.load(Ordering::Relaxed) {
                    if let Some(inj) = &ctx.kvm_inject {
                    let (w, h) = ctx.kvm_screen;
                    let edge = ctx.kvm_edge.unwrap_or(KvmEdge::Left);
                    let (x, y) = kvm::entry_point(edge, y_norm, w, h);
                    inj.send(InjectCmd::Enter { x, y });
                    *ctx.kvm_controller.lock().await = Some(peer.id.to_string());
                    if let Some(cap) = &ctx.kvm_capture {
                        cap.set_controlled(true);
                    }
                    let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                        active: true,
                        detail: format!("被 {} 控制", peer.name),
                    });
                    }
                }
            }
            Message::KvmMouseMove { dx, dy } => {
                if let Some(inj) = &ctx.kvm_inject {
                    inj.send(InjectCmd::Motion { dx, dy });
                }
            }
            Message::KvmMouseButton { button, down } => {
                if let Some(inj) = &ctx.kvm_inject {
                    if let Some(b) = MouseButton::from_u8(button) {
                        inj.send(InjectCmd::Button { button: b, down });
                    }
                }
                // Left-button release ends a cross-screen drag → take it out of
                // the slot and place it on its own task (so a following drag
                // can't clobber it while its files are still transferring).
                if button == 0 && !down {
                    let pd = ctx.pending_drag.lock().await.take();
                    if let Some(pd) = pd {
                        let pos = kvm::cursor_pos();
                        let ctx = ctx.clone();
                        tokio::spawn(async move {
                            place_dragged_files(&ctx, pd, pos).await;
                        });
                    }
                }
            }
            Message::KvmWheel { dx, dy } => {
                if let Some(inj) = &ctx.kvm_inject {
                    inj.send(InjectCmd::Wheel { dx, dy });
                }
            }
            Message::KvmKey { scancode, extended, down } => {
                if let Some(inj) = &ctx.kvm_inject {
                    inj.send(InjectCmd::Key { scancode, extended, down });
                }
            }
            Message::KvmLeave => {
                if let Some(inj) = &ctx.kvm_inject {
                    inj.send(InjectCmd::Leave);
                }
                *ctx.kvm_controller.lock().await = None;
                if let Some(cap) = &ctx.kvm_capture {
                    cap.set_controlled(false);
                }
                let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                    active: false,
                    detail: "空闲".to_string(),
                });
            }
            Message::KvmSeize => {
                let pid = peer.id.to_string();
                let was = {
                    let mut s = ctx.kvm_source.lock().unwrap();
                    let was = s.remote && s.peer_id.as_deref() == Some(pid.as_str());
                    if was {
                        s.remote = false;
                    }
                    was
                };
                if was {
                    if let Some(cap) = &ctx.kvm_capture {
                        cap.set_remote(false);
                    }
                    let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                        active: false,
                        detail: "对方收回控制".to_string(),
                    });
                }
            }
            Message::KvmDragStart { drag_id, files } => {
                handle_kvm_drag_start(ctx, drag_id, files).await;
            }
            Message::KvmLayout { edge } => {
                // Peer says we sit on its `edge`; mirror it so it sits on ours.
                let _ = ctx.evt_tx.send(EngineEvent::KvmLayout {
                    edge: edge.opposite(),
                });
            }
            // Remote desktop (host side): a viewer asked us to stream a monitor.
            // Capture runs on a dedicated std::thread because DXGI COM objects are
            // not Send and AcquireNextFrame blocks until the desktop changes.
            Message::ScreenStart { monitor, fps, max_w, quality, codec } => {
                streaming = true;
                let pid = peer.id.to_string();
                if let Some(old) = ctx.screen_stops.lock().await.remove(&pid) {
                    old.store(true, Ordering::Relaxed);
                }
                let mon_count = crate::screen::monitors().len() as u32;
                let _ = reply_tx
                    .send(Message::ScreenInfo { monitors: mon_count })
                    .await;
                let stop = Arc::new(AtomicBool::new(false));
                ctx.screen_stops.lock().await.insert(pid, stop.clone());
                let tx = reply_tx.clone();
                std::thread::Builder::new()
                    .name("ferry-screencap".into())
                    .spawn(move || {
                        screen_capture_loop(monitor, fps, max_w, quality, codec, stop, tx);
                    })
                    .ok();
            }
            Message::ScreenStop => {
                streaming = false;
                if let Some(s) = ctx.screen_stops.lock().await.remove(&peer.id.to_string()) {
                    s.store(true, Ordering::Relaxed);
                }
                ctx.rd_inject.send(InjectCmd::Leave); // release anything held
            }
            // Remote desktop (viewer side): stream metadata + decoded tiles.
            Message::ScreenInfo { monitors } => {
                let _ = ctx.evt_tx.send(EngineEvent::ScreenInfo { monitors });
            }
            Message::ScreenBegin { w, h } => {
                let _ = ctx.evt_tx.send(EngineEvent::ScreenBegin { w, h });
            }
            Message::ScreenTiles { tiles } => {
                // Decode the whole batch off-thread, then composite tile-by-tile.
                let dec = tokio::task::spawn_blocking(move || {
                    let mut out: Vec<(u32, u32, u32, u32, Vec<u8>)> =
                        Vec::with_capacity(tiles.len());
                    for t in tiles {
                        let rgba = match t.payload {
                            TilePayload::Solid([r, g, b]) => {
                                let mut v = vec![0u8; (t.w as usize) * (t.h as usize) * 4];
                                for px in v.chunks_exact_mut(4) {
                                    px[0] = r;
                                    px[1] = g;
                                    px[2] = b;
                                    px[3] = 255;
                                }
                                v
                            }
                            TilePayload::Jpeg(jpeg) => match image::load_from_memory(&jpeg) {
                                Ok(img) => img.to_rgba8().into_raw(),
                                Err(_) => continue,
                            },
                        };
                        out.push((t.x, t.y, t.w, t.h, rgba));
                    }
                    out
                })
                .await;
                if let Ok(tiles) = dec {
                    for (x, y, w, h, rgba) in tiles {
                        let _ = ctx.evt_tx.send(EngineEvent::ScreenTile { x, y, w, h, rgba });
                    }
                }
            }
            // H.264 stream (viewer side): (re)start the decoder thread.
            Message::ScreenVideoBegin { w: _, h: _ } => {
                let evt = ctx.evt_tx.clone();
                let (dtx, drx) = std::sync::mpsc::channel::<Vec<u8>>();
                std::thread::Builder::new()
                    .name("ferry-h264dec".into())
                    .spawn(move || decode_video_loop(drx, evt))
                    .ok();
                video_dec = Some(dtx); // dropping any previous sender ends the old thread
            }
            Message::ScreenVideo { key: _, data } => {
                if let Some(tx) = video_dec.as_ref() {
                    let _ = tx.send(data);
                }
            }
            // Remote desktop (host side): apply the viewer's input — but only
            // while we're actually streaming our screen to it.
            Message::ScreenMouseMove { x_norm, y_norm } => {
                if streaming {
                    ctx.rd_inject.send(InjectCmd::MoveAbs { x: x_norm, y: y_norm });
                }
            }
            Message::ScreenMouseButton { button, down } => {
                if streaming {
                    if let Some(b) = MouseButton::from_u8(button) {
                        ctx.rd_inject.send(InjectCmd::Button { button: b, down });
                    }
                }
            }
            Message::ScreenWheel { dx, dy } => {
                if streaming {
                    ctx.rd_inject.send(InjectCmd::Wheel { dx, dy });
                }
            }
            Message::ScreenKey { vk, down } => {
                if streaming {
                    ctx.rd_inject.send(InjectCmd::KeyVk { vk, down });
                }
            }
            Message::ScreenText { text } => {
                if streaming {
                    ctx.rd_inject.send(InjectCmd::Text { text });
                }
            }
            Message::Hello { .. } | Message::Ping => {}
        }
    }
}

