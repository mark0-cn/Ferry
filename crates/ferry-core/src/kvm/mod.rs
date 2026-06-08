//! Software-KVM: cross-device mouse/keyboard control (Windows-first).
//!
//! - `capture` runs on the device currently acting as the input *source*.
//! - `inject` runs on the device being controlled.
//! - The engine wires them together with a small state machine and the
//!   `Kvm*` protocol messages.

pub mod capture;
pub mod inject;

pub use crate::protocol::KvmEdge;

/// Mouse buttons we forward (matches the `button` u8 in `Message::KvmMouseButton`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl MouseButton {
    pub fn to_u8(self) -> u8 {
        match self {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
            MouseButton::X1 => 3,
            MouseButton::X2 => 4,
        }
    }

    pub fn from_u8(b: u8) -> Option<MouseButton> {
        match b {
            0 => Some(MouseButton::Left),
            1 => Some(MouseButton::Right),
            2 => Some(MouseButton::Middle),
            3 => Some(MouseButton::X1),
            4 => Some(MouseButton::X2),
            _ => None,
        }
    }
}

/// Input captured locally on the source side, fed to the engine state machine.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// Local cursor reached the configured edge while not remote.
    EdgeHit { y_norm: u16 },
    Motion { dx: i32, dy: i32 },
    Button { button: MouseButton, down: bool },
    Wheel { dx: i16, dy: i16 },
    Key { scancode: u16, extended: bool, down: bool },
    /// Non-injected local input while inactive — used to seize control.
    LocalActivity,
    /// Emergency-stop hotkey pressed — release everything immediately.
    Panic,
}

/// A command for the injector thread on the controlled side.
#[derive(Debug, Clone)]
pub enum InjectCmd {
    /// Place the virtual cursor at an absolute pixel position and show it.
    Enter { x: i32, y: i32 },
    Motion { dx: i32, dy: i32 },
    Button { button: MouseButton, down: bool },
    Wheel { dx: i16, dy: i16 },
    Key { scancode: u16, extended: bool, down: bool },
    /// Remote desktop: move the cursor to a normalized absolute position.
    MoveAbs { x: u16, y: u16 },
    /// Remote desktop: a key by Windows virtual-key code (layout-independent).
    KeyVk { vk: u16, down: bool },
    /// Remote desktop: type unicode text (punctuation / IME / non-ASCII).
    Text { text: String },
    /// Release everything still held (call on hand-back / disconnect).
    Leave,
}

/// Map a pixel coordinate on an axis of `size` px to 0..=65535.
pub fn normalize(coord: i32, size: i32) -> u16 {
    if size <= 1 {
        return 0;
    }
    let c = coord.clamp(0, size - 1) as i64;
    ((c * 65535) / (size as i64 - 1)) as u16
}

/// Inverse of [`normalize`]: map 0..=65535 back to a pixel coordinate.
pub fn denormalize(norm: u16, size: i32) -> i32 {
    if size <= 1 {
        return 0;
    }
    ((norm as i64 * (size as i64 - 1)) / 65535) as i32
}

/// Clamp a virtual cursor position to the screen rectangle.
pub fn clamp_cursor(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    (x.clamp(0, (w - 1).max(0)), y.clamp(0, (h - 1).max(0)))
}

/// The entry point on our screen when the cursor crosses in from `edge` (the
/// side the neighbour sits on relative to us). `norm` is the normalized
/// position *along* that edge (0..=65535): the Y for a left/right edge, the X
/// for a top/bottom edge. Returns the pixel `(x, y)` hugging the correct edge.
pub fn entry_point(edge: KvmEdge, norm: u16, w: i32, h: i32) -> (i32, i32) {
    match edge {
        KvmEdge::Left => (0, denormalize(norm, h)),
        KvmEdge::Right => ((w - 1).max(0), denormalize(norm, h)),
        KvmEdge::Top => (denormalize(norm, w), 0),
        KvmEdge::Bottom => (denormalize(norm, w), (h - 1).max(0)),
    }
}

#[cfg(windows)]
pub fn screen_size() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

#[cfg(not(windows))]
pub fn screen_size() -> (i32, i32) {
    (1920, 1080)
}

/// Current cursor position in screen pixels.
#[cfg(windows)]
pub fn cursor_pos() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

#[cfg(not(windows))]
pub fn cursor_pos() -> (i32, i32) {
    (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_endpoints() {
        assert_eq!(normalize(0, 1080), 0);
        assert_eq!(normalize(1079, 1080), 65535);
        assert_eq!(normalize(-10, 1080), 0); // clamped
        assert_eq!(normalize(5000, 1080), 65535); // clamped
    }

    #[test]
    fn denormalize_endpoints() {
        assert_eq!(denormalize(0, 1080), 0);
        assert_eq!(denormalize(65535, 1080), 1079);
    }

    #[test]
    fn roundtrip_is_close() {
        for &y in &[0, 1, 540, 1000, 1079] {
            let back = denormalize(normalize(y, 1080), 1080);
            assert!((back - y).abs() <= 1, "y={y} back={back}");
        }
    }

    #[test]
    fn clamp_keeps_in_bounds() {
        assert_eq!(clamp_cursor(-5, 2000, 1920, 1080), (0, 1079));
        assert_eq!(clamp_cursor(960, 540, 1920, 1080), (960, 540));
    }

    #[test]
    fn entry_point_hugs_the_edge() {
        // Left/right: x pinned to the edge, y varies along the height.
        assert_eq!(entry_point(KvmEdge::Left, 0, 1920, 1080), (0, 0));
        assert_eq!(entry_point(KvmEdge::Right, 65535, 1920, 1080), (1919, 1079));
        // Top/bottom: y pinned to the edge, x varies along the width.
        assert_eq!(entry_point(KvmEdge::Top, 65535, 1920, 1080), (1919, 0));
        assert_eq!(entry_point(KvmEdge::Bottom, 0, 1920, 1080), (0, 1079));
    }

    #[test]
    fn button_u8_roundtrip() {
        for b in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::X1,
            MouseButton::X2,
        ] {
            assert_eq!(MouseButton::from_u8(b.to_u8()), Some(b));
        }
        assert_eq!(MouseButton::from_u8(9), None);
    }
}
