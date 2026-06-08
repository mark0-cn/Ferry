//! KVM input capture (source side) — Windows implementation.
//!
//! - Raw Input (`WM_INPUT`) gives true relative mouse motion.
//! - `WH_MOUSE_LL` / `WH_KEYBOARD_LL` low-level hooks swallow local input while
//!   remote (and read buttons/wheel/keys), or watch the configured edge while
//!   local. `ClipCursor` + `ShowCursor(false)` pin/hide the cursor when remote.
//! - When we are being controlled, non-injected local input emits `LocalActivity`
//!   so the engine can seize control back.

use super::{CaptureEvent, KvmEdge};
use tokio::sync::mpsc::{self, UnboundedReceiver};

/// Handle to the capture thread (carries only the window handle).
pub struct Capture {
    hwnd: isize,
}

unsafe impl Send for Capture {}
unsafe impl Sync for Capture {}

impl Capture {
    /// Enter (true) / leave (false) remote mode: swallow + pin/hide cursor.
    pub fn set_remote(&self, remote: bool) {
        #[cfg(windows)]
        self.post(imp::WM_SET_REMOTE, remote);
        #[cfg(not(windows))]
        let _ = remote;
    }

    /// Mark whether this device is currently being controlled by a peer
    /// (so local input can trigger a seize).
    pub fn set_controlled(&self, controlled: bool) {
        #[cfg(windows)]
        self.post(imp::WM_SET_CONTROLLED, controlled);
        #[cfg(not(windows))]
        let _ = controlled;
    }

    #[cfg(windows)]
    fn post(&self, msg: u32, flag: bool) {
        if self.hwnd != 0 {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    msg,
                    WPARAM(flag as usize),
                    LPARAM(0),
                );
            }
        }
    }
}

#[cfg(windows)]
pub fn spawn(edge: KvmEdge) -> (Capture, UnboundedReceiver<CaptureEvent>) {
    let (tx, rx) = mpsc::unbounded_channel::<CaptureEvent>();
    let (htx, hrx) = std::sync::mpsc::channel::<isize>();
    let edge_u8 = imp::edge_to_u8(edge);
    if std::thread::Builder::new()
        .name("ferry-kvm-capture".into())
        .spawn(move || imp::run(edge_u8, tx, htx))
        .is_err()
    {
        return (Capture { hwnd: 0 }, rx);
    }
    let hwnd = hrx.recv().unwrap_or(0);
    (Capture { hwnd }, rx)
}

#[cfg(not(windows))]
pub fn spawn(_edge: KvmEdge) -> (Capture, UnboundedReceiver<CaptureEvent>) {
    let (_tx, rx) = mpsc::unbounded_channel::<CaptureEvent>();
    (Capture { hwnd: 0 }, rx)
}

#[cfg(windows)]
mod imp {
    use super::super::{normalize, CaptureEvent, MouseButton};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
    use std::sync::OnceLock;
    use tokio::sync::mpsc::UnboundedSender;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::{
        GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_F12,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, ClipCursor, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos,
        GetMessageW, GetSystemMetrics, RegisterClassW, SetWindowsHookExW, ShowCursor,
        TranslateMessage, HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
        LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SM_CXSCREEN, SM_CYSCREEN,
        WHEEL_DELTA, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_HOTKEY,
        WM_INPUT,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
        WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP,
        WNDCLASSW,
    };

    pub const WM_SET_REMOTE: u32 = WM_APP + 1;
    pub const WM_SET_CONTROLLED: u32 = WM_APP + 2;

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static CONTROLLED: AtomicBool = AtomicBool::new(false);
    static EDGE: AtomicU8 = AtomicU8::new(0);
    static SCR_W: AtomicI32 = AtomicI32::new(1920);
    static SCR_H: AtomicI32 = AtomicI32::new(1080);
    static EVENT_TX: OnceLock<UnboundedSender<CaptureEvent>> = OnceLock::new();

    pub fn edge_to_u8(e: super::KvmEdge) -> u8 {
        match e {
            super::KvmEdge::Left => 0,
            super::KvmEdge::Right => 1,
            super::KvmEdge::Top => 2,
            super::KvmEdge::Bottom => 3,
        }
    }

    fn emit(ev: CaptureEvent) {
        if let Some(tx) = EVENT_TX.get() {
            let _ = tx.send(ev);
        }
    }

    pub fn run(
        edge: u8,
        tx: UnboundedSender<CaptureEvent>,
        htx: std::sync::mpsc::Sender<isize>,
    ) {
        let _ = EVENT_TX.set(tx);
        EDGE.store(edge, Ordering::SeqCst);
        unsafe {
            SCR_W.store(GetSystemMetrics(SM_CXSCREEN).max(1), Ordering::SeqCst);
            SCR_H.store(GetSystemMetrics(SM_CYSCREEN).max(1), Ordering::SeqCst);

            let hmodule = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let hinstance = HINSTANCE(hmodule.0);
            let class = w!("FerryKvmCapture");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("FerryKvm"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            // Raw Input: mouse only (for true relative deltas). Keyboard via hook.
            let rid = [RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            }];
            let _ = RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32);

            let _mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll), Some(hinstance), 0);
            let _kbd = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_ll), Some(hinstance), 0);

            // Emergency-stop hotkey: Ctrl+Alt+F12 releases all KVM state.
            let _ = RegisterHotKey(Some(hwnd), 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_F12.0 as u32);

            let _ = htx.send(hwnd.0 as isize);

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
                WM_SET_REMOTE => {
                    let remote = wparam.0 != 0;
                    ACTIVE.store(remote, Ordering::SeqCst);
                    if remote {
                        let mut p = POINT::default();
                        let _ = GetCursorPos(&mut p);
                        let r = RECT {
                            left: p.x,
                            top: p.y,
                            right: p.x + 1,
                            bottom: p.y + 1,
                        };
                        let _ = ClipCursor(Some(&r));
                        while ShowCursor(false) >= 0 {}
                    } else {
                        let _ = ClipCursor(None);
                        while ShowCursor(true) < 0 {}
                    }
                    LRESULT(0)
                }
                WM_SET_CONTROLLED => {
                    CONTROLLED.store(wparam.0 != 0, Ordering::SeqCst);
                    LRESULT(0)
                }
                WM_INPUT => {
                    if ACTIVE.load(Ordering::SeqCst) {
                        handle_raw_input(lparam);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_HOTKEY => {
                    emit(CaptureEvent::Panic);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    unsafe fn handle_raw_input(lparam: LPARAM) {
        unsafe {
            let hri = HRAWINPUT(lparam.0 as *mut _);
            let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
            let mut size = 0u32;
            GetRawInputData(hri, RID_INPUT, None, &mut size, header);
            if size == 0 {
                return;
            }
            let mut buf = vec![0u8; size as usize];
            let got = GetRawInputData(
                hri,
                RID_INPUT,
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                header,
            );
            if got == u32::MAX || got == 0 {
                return;
            }
            let raw = &*(buf.as_ptr() as *const RAWINPUT);
            if raw.header.dwType == 0 {
                // RIM_TYPEMOUSE
                let m = &raw.data.mouse;
                if (m.usFlags.0 & 1) == 0 {
                    // relative motion (MOUSE_MOVE_ABSOLUTE bit clear)
                    let (dx, dy) = (m.lLastX, m.lLastY);
                    if dx != 0 || dy != 0 {
                        emit(CaptureEvent::Motion { dx, dy });
                    }
                }
            }
        }
    }

    unsafe extern "system" fn mouse_ll(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            if code >= 0 {
                let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                if (ms.flags & LLMHF_INJECTED) == 0 {
                    if ACTIVE.load(Ordering::SeqCst) {
                        let m = wparam.0 as u32;
                        match m {
                            WM_LBUTTONDOWN => emit(CaptureEvent::Button { button: MouseButton::Left, down: true }),
                            WM_LBUTTONUP => emit(CaptureEvent::Button { button: MouseButton::Left, down: false }),
                            WM_RBUTTONDOWN => emit(CaptureEvent::Button { button: MouseButton::Right, down: true }),
                            WM_RBUTTONUP => emit(CaptureEvent::Button { button: MouseButton::Right, down: false }),
                            WM_MBUTTONDOWN => emit(CaptureEvent::Button { button: MouseButton::Middle, down: true }),
                            WM_MBUTTONUP => emit(CaptureEvent::Button { button: MouseButton::Middle, down: false }),
                            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                                let xb = ((ms.mouseData >> 16) & 0xFFFF) as u16;
                                let button = if xb == 2 { MouseButton::X2 } else { MouseButton::X1 };
                                emit(CaptureEvent::Button { button, down: m == WM_XBUTTONDOWN });
                            }
                            WM_MOUSEWHEEL => {
                                let d = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                                emit(CaptureEvent::Wheel { dx: 0, dy: d / WHEEL_DELTA as i16 });
                            }
                            WM_MOUSEHWHEEL => {
                                let d = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                                emit(CaptureEvent::Wheel { dx: d / WHEEL_DELTA as i16, dy: 0 });
                            }
                            _ => {}
                        }
                        return LRESULT(1); // swallow all local mouse input while remote
                    } else {
                        if CONTROLLED.load(Ordering::SeqCst) {
                            emit(CaptureEvent::LocalActivity);
                        }
                        // Watch the configured edge.
                        let edge = EDGE.load(Ordering::SeqCst);
                        let w = SCR_W.load(Ordering::SeqCst);
                        let h = SCR_H.load(Ordering::SeqCst);
                        let (x, y) = (ms.pt.x, ms.pt.y);
                        let hit = match edge {
                            0 => x <= 0,
                            1 => x >= w - 1,
                            2 => y <= 0,
                            _ => y >= h - 1,
                        };
                        if hit {
                            let cross = match edge {
                                0 | 1 => normalize(y, h),
                                _ => normalize(x, w),
                            };
                            emit(CaptureEvent::EdgeHit { y_norm: cross });
                        }
                    }
                }
            }
            CallNextHookEx(None, code, wparam, lparam)
        }
    }

    unsafe extern "system" fn kbd_ll(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            if code >= 0 {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
                    if ACTIVE.load(Ordering::SeqCst) {
                        let m = wparam.0 as u32;
                        let down = m == WM_KEYDOWN || m == WM_SYSKEYDOWN;
                        let extended = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
                        emit(CaptureEvent::Key {
                            scancode: kb.scanCode as u16,
                            extended,
                            down,
                        });
                        return LRESULT(1); // swallow keys while remote
                    } else if CONTROLLED.load(Ordering::SeqCst) {
                        emit(CaptureEvent::LocalActivity);
                    }
                }
            }
            CallNextHookEx(None, code, wparam, lparam)
        }
    }
}
