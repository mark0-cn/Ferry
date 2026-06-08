//! KVM input injection (controlled side): apply remote input via `SendInput`.
//!
//! A dedicated thread drains [`InjectCmd`]s so the async reader never blocks on
//! `SendInput`. Tracks a virtual cursor and the set of held keys/buttons so a
//! hand-back or disconnect can release everything (no stuck modifiers).

use super::InjectCmd;

/// Handle to the injector thread.
pub struct Injector {
    tx: Option<crossbeam_channel::Sender<InjectCmd>>,
}

impl Injector {
    pub fn send(&self, cmd: InjectCmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
}

#[cfg(windows)]
pub fn spawn() -> Injector {
    let (tx, rx) = crossbeam_channel::unbounded::<InjectCmd>();
    if std::thread::Builder::new()
        .name("ferry-kvm-inject".into())
        .spawn(move || imp::run(rx))
        .is_err()
    {
        return Injector { tx: None };
    }
    Injector { tx: Some(tx) }
}

#[cfg(not(windows))]
pub fn spawn() -> Injector {
    Injector { tx: None }
}

#[cfg(windows)]
mod imp {
    use super::super::{clamp_cursor, screen_size, InjectCmd, MouseButton};
    use std::collections::HashSet;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
        MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
    };

    const WHEEL_DELTA: i32 = 120;
    const XBUTTON1: u32 = 0x0001;
    const XBUTTON2: u32 = 0x0002;

    pub fn run(rx: crossbeam_channel::Receiver<InjectCmd>) {
        let (mut sw, mut sh) = screen_size();
        sw = sw.max(1);
        sh = sh.max(1);
        let mut vx = 0i32;
        let mut vy = 0i32;
        let mut keys: HashSet<(u16, bool)> = HashSet::new();
        let mut vks: HashSet<u16> = HashSet::new();
        let mut buttons: HashSet<u8> = HashSet::new();

        while let Ok(cmd) = rx.recv() {
            match cmd {
                InjectCmd::Enter { x, y } => {
                    let (nx, ny) = clamp_cursor(x, y, sw, sh);
                    vx = nx;
                    vy = ny;
                    move_abs(vx, vy, sw, sh);
                }
                InjectCmd::Motion { dx, dy } => {
                    let (nx, ny) = clamp_cursor(vx + dx, vy + dy, sw, sh);
                    vx = nx;
                    vy = ny;
                    move_abs(vx, vy, sw, sh);
                }
                InjectCmd::Button { button, down } => {
                    button_event(button, down);
                    if down {
                        buttons.insert(button.to_u8());
                    } else {
                        buttons.remove(&button.to_u8());
                    }
                }
                InjectCmd::Wheel { dx, dy } => wheel_event(dx, dy),
                InjectCmd::Key { scancode, extended, down } => {
                    key_event(scancode, extended, down);
                    if down {
                        keys.insert((scancode, extended));
                    } else {
                        keys.remove(&(scancode, extended));
                    }
                }
                InjectCmd::MoveAbs { x, y } => {
                    // Remote desktop: x/y are already normalized 0..=65535.
                    move_abs_norm(x as i32, y as i32);
                }
                InjectCmd::KeyVk { vk, down } => {
                    key_vk(vk, down);
                    if down {
                        vks.insert(vk);
                    } else {
                        vks.remove(&vk);
                    }
                }
                InjectCmd::Text { text } => {
                    for u in text.encode_utf16() {
                        key_unicode(u, true);
                        key_unicode(u, false);
                    }
                }
                InjectCmd::Leave => {
                    for (sc, ext) in keys.drain() {
                        key_event(sc, ext, false);
                    }
                    for vk in vks.drain() {
                        key_vk(vk, false);
                    }
                    for b in buttons.drain() {
                        if let Some(btn) = MouseButton::from_u8(b) {
                            button_event(btn, false);
                        }
                    }
                }
            }
        }
    }

    fn send_one(input: INPUT) {
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn move_abs(x: i32, y: i32, sw: i32, sh: i32) {
        // Absolute coords are 0..=65535 over the primary monitor.
        let ax = (x as i64 * 65535 / (sw as i64 - 1).max(1)) as i32;
        let ay = (y as i64 * 65535 / (sh as i64 - 1).max(1)) as i32;
        let mi = MOUSEINPUT {
            dx: ax,
            dy: ay,
            mouseData: 0,
            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        });
    }

    fn button_event(button: MouseButton, down: bool) {
        let (flags, data) = match button {
            MouseButton::Left => (
                if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP },
                0u32,
            ),
            MouseButton::Right => (
                if down { MOUSEEVENTF_RIGHTDOWN } else { MOUSEEVENTF_RIGHTUP },
                0,
            ),
            MouseButton::Middle => (
                if down { MOUSEEVENTF_MIDDLEDOWN } else { MOUSEEVENTF_MIDDLEUP },
                0,
            ),
            MouseButton::X1 => (
                if down { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP },
                XBUTTON1,
            ),
            MouseButton::X2 => (
                if down { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP },
                XBUTTON2,
            ),
        };
        let mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: data,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        });
    }

    fn wheel_event(dx: i16, dy: i16) {
        if dy != 0 {
            let mi = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: (dy as i32 * WHEEL_DELTA) as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            };
            send_one(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi },
            });
        }
        if dx != 0 {
            let mi = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: (dx as i32 * WHEEL_DELTA) as u32,
                dwFlags: MOUSEEVENTF_HWHEEL,
                time: 0,
                dwExtraInfo: 0,
            };
            send_one(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi },
            });
        }
    }

    fn move_abs_norm(ax: i32, ay: i32) {
        let mi = MOUSEINPUT {
            dx: ax,
            dy: ay,
            mouseData: 0,
            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        });
    }

    fn key_vk(vk: u16, down: bool) {
        let flags = if down {
            Default::default()
        } else {
            KEYEVENTF_KEYUP
        };
        let ki = KEYBDINPUT {
            wVk: VIRTUAL_KEY(vk),
            wScan: 0,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
    }

    fn key_unicode(unit: u16, down: bool) {
        let mut flags = KEYEVENTF_UNICODE;
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let ki = KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: unit,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
    }

    fn key_event(scancode: u16, extended: bool, down: bool) {
        let mut flags = KEYEVENTF_SCANCODE;
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let ki = KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: scancode,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send_one(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
    }
}
