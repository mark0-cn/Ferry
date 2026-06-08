//! Folder-sync index/push + outbound file and clipboard send.
use super::*;

/// Folder sync: send our current file index so the peer can pull what it lacks.
pub(in crate::engine) async fn send_sync_index(ctx: &Ctx, tx: &mpsc::Sender<Message>) {
    let Some(dir) = ctx.sync_dir.clone() else {
        return;
    };
    let excludes = ctx.sync_excludes.clone();
    let entries = tokio::task::spawn_blocking(move || build_index(&dir, &excludes))
        .await
        .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    {
        let mut cache = ctx.sync_cache.lock().await;
        for (rel, hash) in &entries {
            cache.entry(rel.clone()).or_insert(*hash);
        }
    }
    tracing::info!("sent sync index ({} files)", entries.len());
    let _ = tx.send(Message::SyncIndex { entries }).await;
}

/// Walk the sync directory and hash every (non-excluded) file.
pub(in crate::engine) fn build_index(dir: &Path, excludes: &[String]) -> Vec<(String, [u8; 32])> {
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(dir) else {
            continue;
        };
        let rel_path = rel.to_string_lossy().replace('\\', "/");
        if rel_path.is_empty() {
            continue;
        }
        let name = rel_path.rsplit('/').next().unwrap_or(&rel_path);
        if name.starts_with(".ferry-") || name.ends_with(".part") {
            continue;
        }
        if excludes.iter().any(|p| !p.is_empty() && rel_path.contains(p.as_str())) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(entry.path()) {
            out.push((rel_path, *blake3::hash(&bytes).as_bytes()));
        }
    }
    out
}

/// Stream one folder-sync file to a specific peer (answer to a SyncRequest).
pub(in crate::engine) async fn send_sync_file_to(
    ctx: &Ctx,
    peer_id: String,
    peer_name: String,
    rel_path: String,
    path: PathBuf,
) {
    let (tx, pending) = match ctx.peers.lock().await.get(&peer_id) {
        Some(h) => (h.tx.clone(), h.pending_resume.clone()),
        None => return,
    };
    let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
    let ctx2 = ctx.clone();
    let task = tokio::spawn(async move {
        let (size, hash) = match hash_file(&path).await {
            Ok(v) => v,
            Err(_) => return,
        };
        let name = file_name(&path);
        let _ = send_file_to_peer(
            &ctx2,
            id,
            tx,
            pending,
            &path,
            name,
            peer_name,
            size,
            hash,
            TransferKind::Sync { rel_path },
        )
        .await;
    });
    ctx.active_sends.lock().await.insert(id, task.abort_handle());
}

/// Send a file to every connected peer; returns how many succeeded.
pub(in crate::engine) async fn send_file_all_peers(ctx: &Ctx, path: &Path, kind: TransferKind) -> usize {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("stat {}: {e}", path.display());
            return 0;
        }
    };
    if !meta.is_file() {
        return 0;
    }
    let (size, hash) = match hash_file(path).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("hash {}: {e}", path.display());
            return 0;
        }
    };
    let name = file_name(path);

    let targets: Vec<(String, mpsc::Sender<Message>, ResumeMap)> = ctx
        .peers
        .lock()
        .await
        .values()
        .map(|h| (h.name.clone(), h.tx.clone(), h.pending_resume.clone()))
        .collect();
    if targets.is_empty() {
        return 0;
    }

    let mut joins = Vec::new();
    for (peer_name, tx, pending) in targets {
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        let ctx2 = ctx.clone();
        let path = path.to_path_buf();
        let name = name.clone();
        let kind = kind.clone();
        let task = tokio::spawn(async move {
            send_file_to_peer(&ctx2, id, tx, pending, &path, name, peer_name, size, hash, kind)
                .await
                .is_ok()
        });
        ctx.active_sends.lock().await.insert(id, task.abort_handle());
        joins.push(task);
    }
    let mut ok = 0;
    for j in joins {
        if matches!(j.await, Ok(true)) {
            ok += 1;
        }
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub(in crate::engine) async fn send_file_to_peer(
    ctx: &Ctx,
    id: u64,
    tx: mpsc::Sender<Message>,
    pending: ResumeMap,
    path: &Path,
    name: String,
    peer_name: String,
    size: u64,
    hash: [u8; 32],
    kind: TransferKind,
) -> Result<()> {
    let result: Result<()> = async {
        let (otx, orx) = oneshot::channel::<u64>();
        pending.lock().await.insert(id, otx);

        if tx
            .send(Message::FileOffer {
                id,
                name: name.clone(),
                size,
                hash,
                kind,
            })
            .await
            .is_err()
        {
            pending.lock().await.remove(&id);
            return Err(Error::Protocol("peer disconnected".into()));
        }

        // Wait for the receiver to tell us where to resume from.
        let offset = match tokio::time::timeout(RESUME_TIMEOUT, orx).await {
            Ok(Ok(off)) => off.min(size),
            _ => {
                pending.lock().await.remove(&id);
                return Err(Error::Protocol("resume handshake timed out".into()));
            }
        };

        let mut file = tokio::fs::File::open(path).await?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset)).await?;
        }
        let label = format!("⬆ {name} → {peer_name}");
        let mut sent = offset;
        let mut last = offset;
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            // Compress compressible chunks (text/code/logs); skip if it doesn't help.
            let (data, compressed) = maybe_deflate(&buf[..n]);
            // Bounded channel: this `.await` applies backpressure on slow peers.
            if tx
                .send(Message::FileChunk { id, data, compressed })
                .await
                .is_err()
            {
                return Err(Error::Protocol("peer disconnected".into()));
            }
            sent += n as u64;
            if sent - last >= PROGRESS_STEP || sent == size {
                let _ = ctx.evt_tx.send(EngineEvent::Progress {
                    id,
                    label: label.clone(),
                    done: sent,
                    total: size,
                });
                last = sent;
            }
        }
        let _ = tx.send(Message::FileEnd { id }).await;
        tracing::info!("sent '{name}' ({size} bytes, resumed@{offset})");
        Ok(())
    }
    .await;

    ctx.active_sends.lock().await.remove(&id);
    result
}

/// Stream clipboard-offered files to a single requesting peer (staged in temp).
pub(in crate::engine) async fn send_clip_files(
    ctx: &Ctx,
    peer_id: String,
    peer_name: String,
    paths: Vec<PathBuf>,
    offer_id: u64,
) {
    let (tx, pending) = match ctx.peers.lock().await.get(&peer_id) {
        Some(h) => (h.tx.clone(), h.pending_resume.clone()),
        None => return,
    };
    for path in paths {
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        let ctx2 = ctx.clone();
        let tx = tx.clone();
        let pending = pending.clone();
        let peer_name = peer_name.clone();
        let task = tokio::spawn(async move {
            let (size, hash) = match hash_file(&path).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("clip hash {}: {e}", path.display());
                    return;
                }
            };
            let name = file_name(&path);
            let _ = send_file_to_peer(
                &ctx2,
                id,
                tx,
                pending,
                &path,
                name,
                peer_name,
                size,
                hash,
                TransferKind::Clipboard { offer_id },
            )
            .await;
        });
        ctx.active_sends.lock().await.insert(id, task.abort_handle());
    }
}

/// Watch the sync folder and forward changes / deletes to peers.
pub(in crate::engine) fn setup_sync_watcher(ctx: Ctx, dir: PathBuf) -> Result<notify::RecommendedWatcher> {
    use notify::{EventKind, RecursiveMode, Watcher};

    let (path_tx, mut path_rx) = mpsc::unbounded_channel::<(PathBuf, bool)>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            match event.kind {
                EventKind::Create(_) | EventKind::Modify(_) => {
                    for p in event.paths {
                        let _ = path_tx.send((p, false));
                    }
                }
                EventKind::Remove(_) => {
                    for p in event.paths {
                        let _ = path_tx.send((p, true));
                    }
                }
                _ => {}
            }
        }
    })
    .map_err(|e| Error::Config(format!("create watcher: {e}")))?;
    watcher
        .watch(&dir, RecursiveMode::Recursive)
        .map_err(|e| Error::Config(format!("watch {}: {e}", dir.display())))?;

    tokio::spawn(async move {
        while let Some((path, removed)) = path_rx.recv().await {
            if removed {
                process_sync_delete(&ctx, path).await;
            } else {
                process_sync_change(&ctx, path).await;
            }
        }
    });

    Ok(watcher)
}

pub(in crate::engine) async fn process_sync_change(ctx: &Ctx, path: PathBuf) {
    let Some(sync_dir) = ctx.sync_dir.as_ref() else {
        return;
    };
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let Ok(rel) = path.strip_prefix(sync_dir) else {
        return;
    };
    let rel_path = rel.to_string_lossy().replace('\\', "/");
    if rel_path.is_empty() || is_temp_name(&rel_path) || is_excluded(ctx, &rel_path) {
        return;
    }

    let Ok(bytes) = tokio::fs::read(&path).await else {
        return;
    };
    let hash = *blake3::hash(&bytes).as_bytes();
    {
        let mut cache = ctx.sync_cache.lock().await;
        if cache.get(&rel_path) == Some(&hash) {
            return; // unchanged, or an echo of what we just received
        }
        cache.insert(rel_path.clone(), hash);
    }

    tracing::info!("sync change '{rel_path}' -> announce to peers");
    // Announce (don't push bytes): a peer that already has an older copy replies
    // with block signatures and we send only a delta; one without the file pulls
    // it whole. Falls back to a full transfer on any delta failure.
    broadcast_self(ctx, Message::SyncOffer { rel_path, hash, size: bytes.len() as u64 }).await;
}

pub(in crate::engine) async fn process_sync_delete(ctx: &Ctx, path: PathBuf) {
    let Some(sync_dir) = ctx.sync_dir.as_ref() else {
        return;
    };
    let Ok(rel) = path.strip_prefix(sync_dir) else {
        return;
    };
    let rel_path = rel.to_string_lossy().replace('\\', "/");
    if rel_path.is_empty() || is_temp_name(&rel_path) || is_excluded(ctx, &rel_path) {
        return;
    }
    // Only announce deletions of files we were tracking; this also swallows the
    // echo of a delete we just applied from a peer (its cache entry is gone).
    let was_tracked = ctx.sync_cache.lock().await.remove(&rel_path).is_some();
    if !was_tracked {
        return;
    }
    tracing::info!("sync delete '{rel_path}' -> peers");
    broadcast_self(ctx, Message::SyncDelete { rel_path }).await;
}

// --- helpers ---------------------------------------------------------------

