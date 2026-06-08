//! Resolve the Explorer folder under a screen point, for cross-screen drag
//! placement. Best-effort: returns `None` if the point isn't over an open
//! Explorer folder window (the caller then falls back to the desktop), so this
//! can only improve on desktop placement, never regress it.

use std::path::PathBuf;

#[cfg(windows)]
pub fn folder_at(x: i32, y: i32) -> Option<PathBuf> {
    imp::folder_at(x, y)
}

#[cfg(not(windows))]
pub fn folder_at(_x: i32, _y: i32) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use windows::core::Interface;
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        Folder, Folder2, IShellFolderViewDual, IShellWindows, IWebBrowserApp, ShellWindows,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};

    pub fn folder_at(x: i32, y: i32) -> Option<PathBuf> {
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if hwnd.0.is_null() {
                return None;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let result = resolve(root);
            if init.is_ok() {
                CoUninitialize();
            }
            result
        }
    }

    fn resolve(root: HWND) -> Option<PathBuf> {
        unsafe {
            let shell_windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
            let count = shell_windows.Count().ok()?;
            for i in 0..count {
                let Ok(disp) = shell_windows.Item(&VARIANT::from(i)) else {
                    continue;
                };
                let Ok(wb) = disp.cast::<IWebBrowserApp>() else {
                    continue;
                };
                let Ok(h) = wb.HWND() else { continue };
                if HWND(h.0 as *mut _) != root {
                    continue;
                }
                let Ok(doc) = wb.Document() else { continue };
                let Ok(view) = doc.cast::<IShellFolderViewDual>() else {
                    continue;
                };
                let Ok(folder) = view.Folder() else { continue };
                if let Some(path) = folder_path(&folder) {
                    return Some(path);
                }
            }
            None
        }
    }

    fn folder_path(folder: &Folder) -> Option<PathBuf> {
        unsafe {
            let folder2 = folder.cast::<Folder2>().ok()?;
            let item = folder2.Self_().ok()?;
            let bstr = item.Path().ok()?;
            let path = PathBuf::from(bstr.to_string());
            path.is_dir().then_some(path)
        }
    }
}
