//! KVM cross-screen drag — target side: re-originate a real system drag.
//!
//! When a drag crosses in from the source, the engine stages the files locally
//! and calls [`start`]. We synthesize an OLE drag (`DoDragDrop`) that follows
//! the KVM-injected cursor; when the forwarded mouse button is released (and the
//! files have arrived) the OS drops them at the cursor — into whatever window or
//! app is there, exactly like a native drag.
//!
//! The data object is built by the shell (`SHCreateDataObject`) so we don't have
//! to implement `IDataObject`; we only implement the tiny `IDropSource`.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[cfg(windows)]
pub fn start(paths: Vec<PathBuf>, ready: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("ferry-dragsynth".into())
        .spawn(move || imp::run(paths, ready));
}

#[cfg(not(windows))]
pub fn start(_paths: Vec<PathBuf>, _ready: Arc<AtomicBool>) {}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows::core::{implement, BOOL, HRESULT, PCWSTR};
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{
        DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, DROPEFFECT,
        DROPEFFECT_COPY,
    };

    // Drag-drop success HRESULTs (not exported as constants by windows-rs).
    const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100);
    const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101);
    const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102);
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEINPUT,
    };
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFindLastID, ILFree, SHCreateDataObject};

    #[implement(IDropSource)]
    struct DropSource {
        ready: Arc<AtomicBool>,
    }

    impl IDropSource_Impl for DropSource_Impl {
        fn QueryContinueDrag(
            &self,
            fescapepressed: BOOL,
            grfkeystate: MODIFIERKEYS_FLAGS,
        ) -> HRESULT {
            if fescapepressed.as_bool() {
                return DRAGDROP_S_CANCEL;
            }
            let button_down = (grfkeystate.0 & MK_LBUTTON.0) != 0;
            if button_down {
                HRESULT(0) // S_OK: keep dragging
            } else if self.ready.load(Ordering::SeqCst) {
                DRAGDROP_S_DROP
            } else {
                HRESULT(0) // released, but files not all staged yet: wait
            }
        }

        fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    fn to_wide(p: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn press_left() {
        let mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: 0,
            dwFlags: MOUSEEVENTF_LEFTDOWN,
            time: 0,
            dwExtraInfo: 0,
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn run(paths: Vec<PathBuf>, ready: Arc<AtomicBool>) {
        if paths.is_empty() {
            return;
        }
        let Some(parent) = paths[0].parent().map(|p| p.to_path_buf()) else {
            return;
        };

        unsafe {
            let _ = OleInitialize(None);

            // Wait until every file has actually been staged on disk, so the
            // PIDLs below resolve to real shell items. Building the data object
            // before the transfer lands yields an empty drag (the original bug:
            // a fixed sleep raced the file write and usually lost).
            let start = std::time::Instant::now();
            while !ready.load(Ordering::SeqCst) {
                if start.elapsed() > std::time::Duration::from_secs(20) {
                    tracing::warn!("dragsynth: files not staged within 20s, aborting");
                    OleUninitialize();
                    let _ = std::fs::remove_dir_all(&parent);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            tracing::info!(
                "dragsynth: {} file(s) staged, starting synthetic drag",
                paths.len()
            );

            // Hold the (synthetic) button so DoDragDrop begins, matching the
            // still physically-held button on the source machine.
            press_left();
            std::thread::sleep(std::time::Duration::from_millis(40));

            let parent_w = to_wide(&parent);
            let parent_pidl = ILCreateFromPathW(PCWSTR(parent_w.as_ptr()));
            if parent_pidl.is_null() {
                tracing::warn!("dragsynth: parent pidl null for {parent:?}");
                OleUninitialize();
                return;
            }

            let mut full: Vec<*mut ITEMIDLIST> = Vec::new();
            let mut children: Vec<*const ITEMIDLIST> = Vec::new();
            for p in &paths {
                let w = to_wide(p);
                let pidl = ILCreateFromPathW(PCWSTR(w.as_ptr()));
                if pidl.is_null() {
                    tracing::warn!("dragsynth: pidl null for {p:?}");
                    continue;
                }
                let child = ILFindLastID(pidl);
                full.push(pidl);
                children.push(child as *const ITEMIDLIST);
            }
            tracing::info!("dragsynth: resolved {}/{} pidls", children.len(), paths.len());

            if !children.is_empty() {
                let made: windows::core::Result<IDataObject> = SHCreateDataObject(
                    Some(parent_pidl as *const ITEMIDLIST),
                    Some(children.as_slice()),
                    None::<&IDataObject>,
                );
                match made {
                    Ok(data) => {
                        let src: IDropSource = DropSource { ready }.into();
                        let mut effect = DROPEFFECT(0);
                        tracing::info!("dragsynth: entering DoDragDrop (modal)…");
                        let r = DoDragDrop(&data, &src, DROPEFFECT_COPY, &mut effect);
                        tracing::info!("dragsynth: DoDragDrop -> {r:?}, effect={effect:?}");
                    }
                    Err(e) => tracing::warn!("dragsynth: SHCreateDataObject failed: {e:?}"),
                }
            } else {
                tracing::warn!("dragsynth: no pidls resolved, nothing to drag");
            }

            for p in full {
                ILFree(Some(p as *const ITEMIDLIST));
            }
            ILFree(Some(parent_pidl as *const ITEMIDLIST));
            OleUninitialize();
        }

        // Drop done (or cancelled): clean up the staging dir.
        let _ = std::fs::remove_dir_all(&parent);
    }
}
