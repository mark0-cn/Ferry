//! Inbound file/sync receive: chunk assembly, hashing, atomic placement, conflicts.
use super::*;

/// Prepare to receive a file; returns the byte offset to resume from.
pub(in crate::engine) async fn begin_recv(
    ctx: &Ctx,
    transfers: &mut HashMap<u64, Recv>,
    id: u64,
    name: String,
    size: u64,
    hash: [u8; 32],
    kind: TransferKind,
) -> Result<u64> {
    let base_dir = match &kind {
        TransferKind::Download => ctx.download_dir.clone(),
        TransferKind::Sync { rel_path } => {
            let dir = ctx
                .sync_dir
                .clone()
                .ok_or_else(|| Error::Protocol("sync not enabled on this device".into()))?;
            if safe_join(&dir, rel_path).is_none() {
                return Err(Error::Protocol(format!("unsafe sync path: {rel_path}")));
            }
            dir
        }
        TransferKind::Clipboard { offer_id } => {
            ctx.download_dir.join(".ferryclip").join(offer_id.to_string())
        }
        TransferKind::Drag { drag_id } => {
            ctx.download_dir.join(".ferrydrag").join(drag_id.to_string())
        }
    };
    tokio::fs::create_dir_all(&base_dir).await.ok();
    let part = temp_part_path(&base_dir, &hash);

    // Resume from an existing partial file if its prefix is still valid.
    let mut hasher = blake3::Hasher::new();
    let mut offset = 0u64;
    if let Ok(meta) = tokio::fs::metadata(&part).await {
        let existing = meta.len();
        if existing > 0 && existing <= size {
            let mut f = tokio::fs::File::open(&part).await?;
            let mut buf = vec![0u8; CHUNK_SIZE];
            loop {
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                offset += n as u64;
            }
        } else {
            let _ = tokio::fs::remove_file(&part).await;
        }
    }

    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&part)
        .await?;
    tracing::info!("receiving '{name}' ({size} bytes, resume@{offset})");
    transfers.insert(
        id,
        Recv {
            kind,
            name,
            hash,
            part,
            file,
            hasher,
            written: offset,
            last_progress: offset,
            size,
        },
    );
    Ok(offset)
}

pub(in crate::engine) async fn finish_recv(ctx: &Ctx, peer: &DeviceInfo, t: Recv) {
    let Recv {
        kind,
        name,
        hash: expected,
        part,
        mut file,
        hasher,
        written,
        last_progress: _,
        size,
    } = t;
    let _ = file.flush().await;
    drop(file); // close before rename (Windows locks open files)

    let actual = *hasher.finalize().as_bytes();
    if actual != expected || written != size {
        let _ = tokio::fs::remove_file(&part).await;
        tracing::warn!("'{name}' from '{}' failed verification, discarded", peer.name);
        let _ = ctx
            .evt_tx
            .send(EngineEvent::Error(format!("'{name}' 校验失败，已丢弃")));
        return;
    }

    match kind {
        TransferKind::Download => {
            let dest = unique_path(&ctx.download_dir, &name);
            if let Err(e) = place_file(&part, &dest).await {
                let _ = tokio::fs::remove_file(&part).await;
                let _ = ctx
                    .evt_tx
                    .send(EngineEvent::Error(format!("无法保存 '{name}': {e}")));
                return;
            }
            tracing::info!("received '{name}' ({written} bytes) from '{}'", peer.name);
            let _ = ctx.evt_tx.send(EngineEvent::FileReceived {
                name,
                from: peer.name.clone(),
                path: dest,
            });
        }
        TransferKind::Sync { rel_path } => {
            finish_sync_recv(ctx, peer, &part, &name, &rel_path, actual).await;
        }
        TransferKind::Clipboard { offer_id } => {
            let dest = ctx
                .download_dir
                .join(".ferryclip")
                .join(offer_id.to_string())
                .join(sanitize_filename(&name));
            if let Err(e) = place_file(&part, &dest).await {
                let _ = tokio::fs::remove_file(&part).await;
                tracing::warn!("clipboard temp save failed: {e}");
                return;
            }
            let mut pulls = ctx.pending_pulls.lock().await;
            if let Some(p) = pulls.get_mut(&offer_id) {
                p.got.push(dest);
                if p.got.len() >= p.expected {
                    if let Some(done) = pulls.remove(&offer_id) {
                        let _ = done.reply.send(done.got);
                    }
                }
            }
        }
        TransferKind::Drag { drag_id } => {
            let dest = ctx
                .download_dir
                .join(".ferrydrag")
                .join(drag_id.to_string())
                .join(sanitize_filename(&name));
            if let Err(e) = place_file(&part, &dest).await {
                let _ = tokio::fs::remove_file(&part).await;
                tracing::warn!("drag temp save failed: {e}");
                return;
            }
            tracing::info!("drag file '{name}' staged for #{drag_id}");
        }
    }
}

pub(in crate::engine) async fn finish_sync_recv(
    ctx: &Ctx,
    peer: &DeviceInfo,
    part: &Path,
    name: &str,
    rel_path: &str,
    actual: [u8; 32],
) {
    let Some(dir) = ctx.sync_dir.clone() else {
        let _ = tokio::fs::remove_file(part).await;
        return;
    };
    let Some(dest) = safe_join(&dir, rel_path) else {
        let _ = tokio::fs::remove_file(part).await;
        tracing::warn!("unsafe sync path '{rel_path}', discarded");
        return;
    };

    let local = file_hash_if_exists(&dest).await;
    let cached = ctx.sync_cache.lock().await.get(rel_path).copied();

    if local == Some(actual) {
        // Already identical; nothing to write.
        let _ = tokio::fs::remove_file(part).await;
        ctx.sync_cache
            .lock()
            .await
            .insert(rel_path.to_string(), actual);
        return;
    }

    // Safe to place when there is no local file, or the local file is unchanged
    // since the last sync (so we are not overwriting un-propagated local edits).
    if local.is_none() || cached == local {
        if let Err(e) = place_file(part, &dest).await {
            let _ = tokio::fs::remove_file(part).await;
            let _ = ctx
                .evt_tx
                .send(EngineEvent::Error(format!("无法保存 '{name}': {e}")));
            return;
        }
        ctx.sync_cache
            .lock()
            .await
            .insert(rel_path.to_string(), actual);
        tracing::info!("synced '{rel_path}' ({} bytes) from '{}'", actual.len(), peer.name);
        let _ = ctx.evt_tx.send(EngineEvent::FileReceived {
            name: name.to_string(),
            from: peer.name.clone(),
            path: dest,
        });
        return;
    }

    // Conflict: keep the local file, save the incoming one alongside it.
    let conflict_dir = dest.parent().unwrap_or(dir.as_path());
    let conflict = unique_path(conflict_dir, &conflict_name(&dest, &peer.name));
    if let Err(e) = place_file(part, &conflict).await {
        let _ = tokio::fs::remove_file(part).await;
        let _ = ctx
            .evt_tx
            .send(EngineEvent::Error(format!("保存冲突副本失败 '{name}': {e}")));
        return;
    }
    {
        let mut cache = ctx.sync_cache.lock().await;
        if let Some(local_hash) = local {
            cache.insert(rel_path.to_string(), local_hash); // local stays "synced"
        }
        if let Ok(rel_c) = conflict.strip_prefix(&dir) {
            cache.insert(rel_c.to_string_lossy().replace('\\', "/"), actual);
        }
    }
    tracing::warn!("sync conflict on '{rel_path}', kept local, saved incoming as {}", conflict.display());
    let conflict_name = file_name(&conflict);
    let _ = ctx.evt_tx.send(EngineEvent::Notice(format!(
        "冲突：'{rel_path}' 本地有改动，对方版本另存为 {conflict_name}"
    )));
    let _ = ctx.evt_tx.send(EngineEvent::FileReceived {
        name: conflict_name,
        from: peer.name.clone(),
        path: conflict,
    });
}

pub(in crate::engine) async fn apply_sync_delete(ctx: &Ctx, peer: &DeviceInfo, rel_path: &str) {
    let Some(dir) = ctx.sync_dir.clone() else {
        return;
    };
    let Some(dest) = safe_join(&dir, rel_path) else {
        return;
    };
    // Drop the cache entry first so the watcher's own Remove event is treated as
    // an echo (no cache entry -> not re-broadcast).
    ctx.sync_cache.lock().await.remove(rel_path);
    // Move to the recycle bin rather than deleting outright, to be safe.
    let target = dest.clone();
    let trashed = tokio::task::spawn_blocking(move || trash::delete(&target).is_ok())
        .await
        .unwrap_or(false);
    if trashed {
        tracing::info!("applied sync delete '{rel_path}' from '{}'", peer.name);
        let _ = ctx.evt_tx.send(EngineEvent::Notice(format!(
            "同步删除 {rel_path}（来自 {}，已移入回收站）",
            peer.name
        )));
    }
}

/// Whether a folder-sync relative path matches any user-configured exclude.
pub(in crate::engine) fn is_excluded(ctx: &Ctx, rel_path: &str) -> bool {
    ctx.sync_excludes
        .iter()
        .any(|pat| !pat.is_empty() && rel_path.contains(pat.as_str()))
}

/// Hash a file in one streaming pass; returns (size, hash).
pub(in crate::engine) async fn hash_file(path: &Path) -> Result<(u64, [u8; 32])> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, *hasher.finalize().as_bytes()))
}

pub(in crate::engine) async fn file_hash_if_exists(path: &Path) -> Option<[u8; 32]> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(*hasher.finalize().as_bytes())
}

