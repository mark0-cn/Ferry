//! Windows "delayed rendering" clipboard owner.
//!
//! Lets a peer paste copied files in Explorer: we advertise a `CF_HDROP` on the
//! clipboard *without* data; only when the user actually pastes does Windows ask
//! us to render it, at which point we pull the bytes from the source peer and
//! hand back a real file list. On non-Windows targets this is a no-op stub.

use std::path::PathBuf;

/// Invoked on the clipboard thread when the OS requests the file list (i.e. the
/// user pasted). Returns local file paths to expose as `CF_HDROP`.
pub type RenderFn = Box<dyn Fn() -> Vec<PathBuf> + Send + Sync + 'static>;

#[cfg(windows)]
pub use imp::WinClip;

#[cfg(not(windows))]
pub use stub::WinClip;

/// Whether *we* currently own the clipboard (i.e. it holds our advertised
/// delayed file offer, not a real local copy). Used to avoid feedback loops.
#[cfg(windows)]
pub fn owns_clipboard() -> bool {
    imp::owns_clipboard()
}

#[cfg(not(windows))]
pub fn owns_clipboard() -> bool {
    false
}

#[cfg(not(windows))]
mod stub {
    use super::RenderFn;

    pub struct WinClip;

    impl WinClip {
        pub fn spawn(_on_render: RenderFn) -> Self {
            WinClip
        }
        pub fn advertise(&self) {}
    }
}

#[cfg(windows)]
mod imp {
    use super::RenderFn;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::core::{w, BOOL, PCWSTR};
    use windows::Win32::Foundation::{HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::Shell::DROPFILES;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
        PostMessageW, RegisterClassW, SetWindowLongPtrW, TranslateMessage, CW_USEDEFAULT,
        GWLP_USERDATA, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROYCLIPBOARD,
        WM_RENDERALLFORMATS, WM_RENDERFORMAT, WNDCLASSW,
    };

    const CF_HDROP: u32 = 15;
    const WM_ADVERTISE: u32 = WM_APP + 1;

    /// HWND of our clipboard-owner window, for `owns_clipboard()`.
    static OUR_HWND: AtomicIsize = AtomicIsize::new(0);

    struct Ctx {
        on_render: RenderFn,
    }

    /// Handle to the hidden clipboard-owner window running on its own thread.
    pub struct WinClip {
        hwnd: isize,
    }

    // The handle only carries an HWND (an integer); posting messages to it from
    // other threads is exactly what the Win32 API is designed for.
    unsafe impl Send for WinClip {}
    unsafe impl Sync for WinClip {}

    impl WinClip {
        pub fn spawn(on_render: RenderFn) -> Self {
            let (tx, rx) = std::sync::mpsc::channel::<isize>();
            std::thread::Builder::new()
                .name("ferry-winclip".into())
                .spawn(move || run(on_render, tx))
                .expect("spawn winclip thread");
            let hwnd = rx.recv().unwrap_or(0);
            WinClip { hwnd }
        }

        /// Take ownership of the clipboard and advertise delayed `CF_HDROP`.
        pub fn advertise(&self) {
            if self.hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(self.hwnd as *mut _)),
                        WM_ADVERTISE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    pub fn owns_clipboard() -> bool {
        let ours = OUR_HWND.load(Ordering::SeqCst);
        if ours == 0 {
            return false;
        }
        unsafe {
            match GetClipboardOwner() {
                Ok(owner) => !owner.0.is_null() && owner.0 as isize == ours,
                Err(_) => false,
            }
        }
    }

    fn run(on_render: RenderFn, tx: std::sync::mpsc::Sender<isize>) {
        unsafe {
            let hmodule = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = w!("FerryClipOwner");

            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let ctx = Box::into_raw(Box::new(Ctx { on_render }));

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("Ferry"),
                WINDOW_STYLE(0),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            if !hwnd.0.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);
                OUR_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            }
            let _ = tx.send(hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_ADVERTISE => {
                    if OpenClipboard(Some(hwnd)).is_ok() {
                        let _ = EmptyClipboard();
                        // Delayed rendering: advertise the format with no data yet.
                        let _ = SetClipboardData(CF_HDROP, None);
                        let _ = CloseClipboard();
                    }
                    LRESULT(0)
                }
                WM_RENDERFORMAT | WM_RENDERALLFORMATS => {
                    if msg == WM_RENDERALLFORMATS || wparam.0 as u32 == CF_HDROP {
                        let ctx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Ctx;
                        if !ctx.is_null() {
                            let paths = ((*ctx).on_render)();
                            if let Some(h) = build_hdrop(&paths) {
                                let _ = SetClipboardData(CF_HDROP, Some(HANDLE(h.0)));
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_DESTROYCLIPBOARD => LRESULT(0),
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Build an `HGLOBAL` holding a `DROPFILES` header + double-null-terminated
    /// UTF-16 path list, as required by `CF_HDROP`.
    fn build_hdrop(paths: &[PathBuf]) -> Option<HGLOBAL> {
        if paths.is_empty() {
            return None;
        }
        let mut wide: Vec<u16> = Vec::new();
        for p in paths {
            wide.extend(p.as_os_str().encode_wide());
            wide.push(0);
        }
        wide.push(0); // final terminator for the list

        let header = std::mem::size_of::<DROPFILES>();
        let total = header + wide.len() * std::mem::size_of::<u16>();

        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
            let base = GlobalLock(hglobal) as *mut u8;
            if base.is_null() {
                return None;
            }

            let df = base as *mut DROPFILES;
            (*df).pFiles = header as u32;
            (*df).pt = POINT { x: 0, y: 0 };
            (*df).fNC = BOOL(0);
            (*df).fWide = BOOL(1);

            let dst = base.add(header) as *mut u16;
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());

            let _ = GlobalUnlock(hglobal);
            Some(hglobal)
        }
    }
}
