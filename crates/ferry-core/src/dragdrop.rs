//! Cross-screen file drag — source-side capture.
//!
//! A thin, faint, always-on-top strip is shown along the KVM edge while a peer
//! is connected. It registers as an OLE drop target (`IDropTarget`), so when a
//! file drag *crosses the edge* we read its `CF_HDROP` paths on `DragEnter`
//! (no release required) and hand them to the engine, which streams them to the
//! peer and tells it to re-originate the drag there (see `dragsynth`).

use crate::protocol::KvmEdge;
use std::path::PathBuf;
use tokio::sync::mpsc::{self, UnboundedReceiver};

/// Handle to the drop-zone window (carries only the window handle).
pub struct DropZone {
    hwnd: isize,
}

// The handle is just an opaque window id; the window lives on its own thread.
unsafe impl Send for DropZone {}
unsafe impl Sync for DropZone {}

impl DropZone {
    /// Show or hide the edge strip (e.g. only while a peer is connected).
    pub fn set_visible(&self, visible: bool) {
        #[cfg(windows)]
        if self.hwnd != 0 {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    imp::WM_SETVIS,
                    WPARAM(visible as usize),
                    LPARAM(0),
                );
            }
        }
        #[cfg(not(windows))]
        let _ = visible;
    }
}

/// Geometry `(x, y, w, h)` of the drop strip on a `sw`×`sh` screen for an edge
/// (0=left, 1=right, 2=top, 3=bottom). Pure, so it can be unit-tested anywhere.
fn edge_strip(edge: u8, sw: i32, sh: i32, thick: i32) -> (i32, i32, i32, i32) {
    let sw = sw.max(1);
    let sh = sh.max(1);
    let t = thick.clamp(1, sw.min(sh));
    match edge {
        0 => (0, 0, t, sh),      // left
        1 => (sw - t, 0, t, sh), // right
        2 => (0, 0, sw, t),      // top
        _ => (0, sh - t, sw, t), // bottom
    }
}

#[cfg(windows)]
pub fn spawn(edge: KvmEdge) -> (DropZone, UnboundedReceiver<Vec<PathBuf>>) {
    let (tx, rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
    let (htx, hrx) = std::sync::mpsc::channel::<isize>();
    let edge_u8 = imp::edge_to_u8(edge);
    if std::thread::Builder::new()
        .name("ferry-dropzone".into())
        .spawn(move || imp::run(edge_u8, tx, htx))
        .is_err()
    {
        return (DropZone { hwnd: 0 }, rx);
    }
    let hwnd = hrx.recv().unwrap_or(0);
    (DropZone { hwnd }, rx)
}

#[cfg(not(windows))]
pub fn spawn(_edge: KvmEdge) -> (DropZone, UnboundedReceiver<Vec<PathBuf>>) {
    let (_tx, rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
    (DropZone { hwnd: 0 }, rx)
}

#[cfg(windows)]
mod imp {
    use super::{edge_strip, KvmEdge};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use tokio::sync::mpsc::UnboundedSender;
    use windows::core::{implement, w, PCWSTR, Ref};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINTL, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HGDIOBJ, PAINTSTRUCT,
    };
    use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Ole::{
        OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
        CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetSystemMetrics,
        RegisterClassW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage,
        HWND_TOPMOST, LWA_ALPHA, MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SW_HIDE,
        SW_SHOWNOACTIVATE, WM_APP, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    pub const WM_SETVIS: u32 = WM_APP + 1;
    const THICK: i32 = 8;

    static EVENT_TX: OnceLock<UnboundedSender<Vec<PathBuf>>> = OnceLock::new();
    // Fire once per drag (reset on DragLeave/Drop) so we don't re-send.
    static ARMED: AtomicBool = AtomicBool::new(false);

    pub fn edge_to_u8(e: KvmEdge) -> u8 {
        match e {
            KvmEdge::Left => 0,
            KvmEdge::Right => 1,
            KvmEdge::Top => 2,
            KvmEdge::Bottom => 3,
        }
    }

    fn strip_rect(edge: u8) -> (i32, i32, i32, i32) {
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        edge_strip(edge, w, h, THICK)
    }

    /// Read the `CF_HDROP` file list from a dragged data object.
    unsafe fn read_hdrop(data: &IDataObject) -> Option<Vec<PathBuf>> {
        unsafe {
            let fmt = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0 as u32,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            let mut stg = data.GetData(&fmt).ok()?;
            let hdrop = HDROP(stg.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                if got > 0 {
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                }
            }
            ReleaseStgMedium(&mut stg);
            Some(paths)
        }
    }

    #[implement(IDropTarget)]
    struct DropTarget;

    impl IDropTarget_Impl for DropTarget_Impl {
        fn DragEnter(
            &self,
            pdataobj: Ref<IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            unsafe {
                if let Ok(data) = pdataobj.ok() {
                    if !ARMED.swap(true, Ordering::SeqCst) {
                        if let Some(paths) = read_hdrop(data) {
                            if !paths.is_empty() {
                                if let Some(tx) = EVENT_TX.get() {
                                    let _ = tx.send(paths);
                                }
                            }
                        }
                    }
                }
                if !pdweffect.is_null() {
                    *pdweffect = DROPEFFECT_COPY;
                }
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            unsafe {
                if !pdweffect.is_null() {
                    *pdweffect = DROPEFFECT_COPY;
                }
            }
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            ARMED.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn Drop(
            &self,
            _pdataobj: Ref<IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            // Already captured + sent on DragEnter; never drop on the source.
            ARMED.store(false, Ordering::SeqCst);
            unsafe {
                if !pdweffect.is_null() {
                    *pdweffect = DROPEFFECT_NONE;
                }
            }
            Ok(())
        }
    }

    pub fn run(edge: u8, tx: UnboundedSender<Vec<PathBuf>>, htx: std::sync::mpsc::Sender<isize>) {
        let _ = EVENT_TX.set(tx);
        unsafe {
            let _ = OleInitialize(None);

            let hmodule = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let hinstance = HINSTANCE(hmodule.0);
            let class = w!("FerryDropZone");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let (x, y, cw, ch) = strip_rect(edge);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("FerryDropZone"),
                WS_POPUP,
                x,
                y,
                cw,
                ch,
                None,
                None,
                Some(hinstance),
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 70, LWA_ALPHA);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, cw, ch, SWP_NOACTIVATE);

            let target: IDropTarget = DropTarget.into();
            let _ = RegisterDragDrop(hwnd, &target);

            let _ = htx.send(hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = RevokeDragDrop(hwnd);
            OleUninitialize();
        }
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_SETVIS => {
                    let cmd = if wparam.0 != 0 { SW_SHOWNOACTIVATE } else { SW_HIDE };
                    let _ = ShowWindow(hwnd, cmd);
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let rc: RECT = ps.rcPaint;
                    let brush = CreateSolidBrush(COLORREF(0x00E5_464F)); // indigo (BGR)
                    FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::edge_strip;

    #[test]
    fn strips_hug_their_edge() {
        let (sw, sh, t) = (1920, 1080, 8);
        assert_eq!(edge_strip(0, sw, sh, t), (0, 0, t, sh)); // left
        assert_eq!(edge_strip(1, sw, sh, t), (sw - t, 0, t, sh)); // right
        assert_eq!(edge_strip(2, sw, sh, t), (0, 0, sw, t)); // top
        assert_eq!(edge_strip(3, sw, sh, t), (0, sh - t, sw, t)); // bottom
    }

    #[test]
    fn thickness_is_clamped() {
        let (_, _, w, h) = edge_strip(1, 0, 0, 9999);
        assert!(w >= 1 && h >= 1);
    }
}
