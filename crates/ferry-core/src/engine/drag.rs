//! KVM cross-screen file drag: stage incoming drags and replay them locally.
use super::*;

/// Source side: a file drag crossed the edge — tell the peer and stream the
/// files as a cross-screen drag (staged in a temp dir, re-dragged on drop).
pub(in crate::engine) async fn start_drag_send(ctx: &Ctx, paths: Vec<PathBuf>) {
    let mut manifest: Vec<(String, u64)> = Vec::new();
    for p in &paths {
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let size = tokio::fs::metadata(p).await.map(|m| m.len()).unwrap_or(0);
        manifest.push((name, size));
    }
    if manifest.is_empty() {
        return;
    }
    let drag_id = ctx.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    tracing::info!("cross-screen drag #{drag_id}: {} file(s) -> peer", manifest.len());
    broadcast(ctx, Message::KvmDragStart { drag_id, files: manifest }).await;
    for path in paths {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            send_file_all_peers(&ctx, &path, TransferKind::Drag { drag_id }).await;
        });
    }
    let _ = ctx
        .evt_tx
        .send(EngineEvent::Notice("跨屏拖拽：松手即落到对端光标处".into()));
}

/// Target side: a cross-screen drag is incoming — stage a temp dir. Files are
/// placed (currently onto the desktop) when the forwarded button release lands.
pub(in crate::engine) async fn handle_kvm_drag_start(ctx: &Ctx, drag_id: u64, files: Vec<(String, u64)>) {
    if files.is_empty() {
        return;
    }
    let dir = ctx.download_dir.join(".ferrydrag").join(drag_id.to_string());
    let _ = tokio::fs::create_dir_all(&dir).await;
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|(name, _)| dir.join(sanitize_filename(name)))
        .collect();
    *ctx.pending_drag.lock().await = Some(PendingDrag { drag_id, paths });
    tracing::info!("KVM drag #{drag_id} incoming: {} file(s)", files.len());
}

/// Place a dropped cross-screen drag once its files finish staging. Runs as its
/// own task, so overlapping/rapid drags each complete independently instead of
/// clobbering one another's pending slot.
pub(in crate::engine) async fn place_dragged_files(ctx: &Ctx, pd: PendingDrag, drop_at: (i32, i32)) {
    // Wait for every file to finish transferring (each appears once complete).
    let start = std::time::Instant::now();
    while !pd.paths.iter().all(|p| p.exists()) {
        if start.elapsed() > std::time::Duration::from_secs(30) {
            tracing::warn!("KVM drag #{}: files didn't all arrive in 30s", pd.drag_id);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // Drop into the Explorer folder under the cursor; fall back to the desktop.
    let (x, y) = drop_at;
    let dest_dir = tokio::task::spawn_blocking(move || crate::dropfolder::folder_at(x, y))
        .await
        .ok()
        .flatten()
        .or_else(desktop_dir)
        .unwrap_or_else(|| ctx.download_dir.clone());
    let _ = tokio::fs::create_dir_all(&dest_dir).await;

    let mut placed = 0usize;
    for src in &pd.paths {
        if !src.exists() {
            continue;
        }
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let dest = unique_path(&dest_dir, &name);
        if place_file(src, &dest).await.is_ok() {
            placed += 1;
            shell_notify_create(&dest); // make the folder/desktop refresh without a click
            let _ = ctx.evt_tx.send(EngineEvent::FileReceived {
                name,
                from: "拖拽".to_string(),
                path: dest,
            });
        }
    }
    let _ = tokio::fs::remove_dir_all(
        ctx.download_dir.join(".ferrydrag").join(pd.drag_id.to_string()),
    )
    .await;
    let where_label = dest_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| dest_dir.display().to_string());
    tracing::info!(
        "KVM drag #{}: placed {placed} file(s) in {}",
        pd.drag_id,
        dest_dir.display()
    );
    let _ = ctx.evt_tx.send(EngineEvent::Notice(format!(
        "跨屏拖拽：{placed} 个文件已放到「{where_label}」"
    )));
}

pub(in crate::engine) fn desktop_dir() -> Option<PathBuf> {
    directories::UserDirs::new().and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
}

/// Tell the shell a file was created so Explorer (incl. the desktop) refreshes
/// its view immediately, instead of only after the user clicks.
#[cfg(windows)]
pub(in crate::engine) fn shell_notify_create(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_CREATE, SHCNF_PATHW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        SHChangeNotify(
            SHCNE_CREATE,
            SHCNF_PATHW,
            Some(wide.as_ptr() as *const _),
            None,
        );
    }
}

#[cfg(not(windows))]
pub(in crate::engine) fn shell_notify_create(_path: &Path) {}

/// Is the physical left mouse button currently held? (A drag is in progress.)
#[cfg(windows)]
pub(in crate::engine) fn lbutton_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
pub(in crate::engine) fn lbutton_held() -> bool {
    false
}

/// End any in-progress local OLE drag by injecting a left-button release.
/// `DoDragDrop` holds the mouse capture, so an injected mouse-up reliably
/// reaches it (an injected Esc keypress does not). The cursor is pinned over our
/// edge strip, whose drop target returns `DROPEFFECT_NONE`, so nothing actually
/// drops locally; the KVM hook ignores injected events, so it isn't forwarded.
#[cfg(windows)]
pub(in crate::engine) fn cancel_local_drag() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_LEFTUP,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(not(windows))]
pub(in crate::engine) fn cancel_local_drag() {}

