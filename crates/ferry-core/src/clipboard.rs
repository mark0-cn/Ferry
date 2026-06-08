use crate::{Error, Result};
use arboard::{Clipboard, ImageData};
use crossbeam_channel as xchan;
use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc as tmpsc;

/// A local clipboard change observed by the worker thread.
#[derive(Debug, Clone)]
pub enum ClipboardEvent {
    LocalText {
        hash: [u8; 32],
        text: String,
    },
    LocalImage {
        hash: [u8; 32],
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    /// The user copied one or more files (e.g. in Explorer); paths only.
    LocalFiles { paths: Vec<PathBuf> },
}

/// A command asking the worker to apply a remote update to the OS clipboard.
#[derive(Debug, Clone)]
pub enum ClipboardCommand {
    ApplyText {
        hash: [u8; 32],
        text: String,
    },
    ApplyImage {
        hash: [u8; 32],
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
}

struct ClipboardAccess {
    inner: Clipboard,
    /// Hashes of the content we last observed or wrote; suppress echoes.
    last_text_hash: Option<[u8; 32]>,
    last_image_hash: Option<[u8; 32]>,
    last_files_hash: Option<[u8; 32]>,
}

impl ClipboardAccess {
    fn new() -> Result<Self> {
        Ok(Self {
            inner: Clipboard::new().map_err(|e| Error::Clipboard(e.to_string()))?,
            last_text_hash: None,
            last_image_hash: None,
            last_files_hash: None,
        })
    }

    /// Detect a file copy (Windows `CF_HDROP`). Returns paths if changed.
    #[cfg(windows)]
    fn poll_files(&mut self) -> Option<Vec<PathBuf>> {
        // Skip when *we* own the clipboard (our own delayed file offer), so we
        // don't treat it as a fresh local copy and loop.
        if crate::winclip::owns_clipboard() {
            return None;
        }
        let files: Vec<String> =
            clipboard_win::get_clipboard(clipboard_win::formats::FileList).ok()?;
        if files.is_empty() {
            return None;
        }
        let hash = *blake3::hash(files.join("\n").as_bytes()).as_bytes();
        if Some(hash) == self.last_files_hash {
            return None;
        }
        self.last_files_hash = Some(hash);
        Some(files.into_iter().map(PathBuf::from).collect())
    }

    #[cfg(not(windows))]
    fn poll_files(&mut self) -> Option<Vec<PathBuf>> {
        None
    }

    fn poll_text(&mut self) -> Option<([u8; 32], String)> {
        let text = self.inner.get_text().ok()?;
        if text.is_empty() {
            return None;
        }
        let hash = *blake3::hash(text.as_bytes()).as_bytes();
        if Some(hash) == self.last_text_hash {
            return None;
        }
        self.last_text_hash = Some(hash);
        Some((hash, text))
    }

    fn poll_image(&mut self) -> Option<([u8; 32], usize, usize, Vec<u8>)> {
        let img = self.inner.get_image().ok()?;
        if img.bytes.is_empty() {
            return None;
        }
        let hash = *blake3::hash(&img.bytes).as_bytes();
        if Some(hash) == self.last_image_hash {
            return None;
        }
        self.last_image_hash = Some(hash);
        Some((hash, img.width, img.height, img.bytes.into_owned()))
    }

    fn apply_text(&mut self, hash: [u8; 32], text: &str) -> Result<()> {
        self.last_text_hash = Some(hash);
        self.inner
            .set_text(text.to_owned())
            .map_err(|e| Error::Clipboard(e.to_string()))
    }

    fn apply_image(&mut self, hash: [u8; 32], width: usize, height: usize, rgba: Vec<u8>) -> Result<()> {
        self.last_image_hash = Some(hash);
        let data = ImageData {
            width,
            height,
            bytes: Cow::Owned(rgba),
        };
        self.inner
            .set_image(data)
            .map_err(|e| Error::Clipboard(e.to_string()))
    }
}

/// Spawn a dedicated OS thread that owns the (non-`Send`) clipboard handle.
///
/// Returns a receiver of local clipboard events and a sender for remote-apply commands.
pub fn spawn(
    poll: Duration,
) -> Result<(
    tmpsc::UnboundedReceiver<ClipboardEvent>,
    xchan::Sender<ClipboardCommand>,
)> {
    let (event_tx, event_rx) = tmpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = xchan::unbounded::<ClipboardCommand>();

    std::thread::Builder::new()
        .name("ferry-clipboard".into())
        .spawn(move || {
            let mut clipboard = match ClipboardAccess::new() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("clipboard init failed: {e}");
                    return;
                }
            };
            loop {
                if let Some((hash, text)) = clipboard.poll_text() {
                    if event_tx.send(ClipboardEvent::LocalText { hash, text }).is_err() {
                        break;
                    }
                }
                if let Some((hash, width, height, rgba)) = clipboard.poll_image() {
                    if event_tx
                        .send(ClipboardEvent::LocalImage { hash, width, height, rgba })
                        .is_err()
                    {
                        break;
                    }
                }
                if let Some(paths) = clipboard.poll_files() {
                    if event_tx.send(ClipboardEvent::LocalFiles { paths }).is_err() {
                        break;
                    }
                }
                // Wait up to `poll` for a remote-apply command, then loop to re-poll.
                match cmd_rx.recv_timeout(poll) {
                    Ok(ClipboardCommand::ApplyText { hash, text }) => {
                        if let Err(e) = clipboard.apply_text(hash, &text) {
                            tracing::warn!("failed to set clipboard text: {e}");
                        }
                    }
                    Ok(ClipboardCommand::ApplyImage { hash, width, height, rgba }) => {
                        if let Err(e) = clipboard.apply_image(hash, width, height, rgba) {
                            tracing::warn!("failed to set clipboard image: {e}");
                        }
                    }
                    Err(xchan::RecvTimeoutError::Timeout) => {}
                    Err(xchan::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .map_err(|e| Error::Clipboard(format!("spawn clipboard thread: {e}")))?;

    Ok((event_rx, cmd_tx))
}
