//! Embed an application icon into the Windows executable so Explorer, the
//! taskbar, and Alt-Tab show Ferry's mark instead of the generic exe icon.
//! The `.ico` is generated at build time from the same indigo rounded-"F"
//! design used by the in-app window/tray icon.

fn main() {
    #[cfg(windows)]
    windows_icon::embed();
}

#[cfg(windows)]
mod windows_icon {
    pub fn embed() {
        let out = std::env::var("OUT_DIR").unwrap();
        let ico_path = std::path::Path::new(&out).join("ferry.ico");

        let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
        for &sz in &[16u32, 32, 48, 64, 128, 256] {
            let img = ico::IconImage::from_rgba_data(sz, sz, draw(sz));
            match ico::IconDirEntry::encode(&img) {
                Ok(entry) => dir.add_entry(entry),
                Err(e) => println!("cargo:warning=ico encode {sz}px failed: {e}"),
            }
        }
        match std::fs::File::create(&ico_path).and_then(|f| dir.write(f)) {
            Ok(()) => {}
            Err(e) => {
                println!("cargo:warning=writing ferry.ico failed: {e}");
                return;
            }
        }

        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().unwrap());
        if let Err(e) = res.compile() {
            println!("cargo:warning=embedding icon failed: {e}");
        }
    }

    /// The indigo rounded-square "F" mark drawn at `size`×`size` (RGBA8).
    fn draw(size: u32) -> Vec<u8> {
        let s = size as f32;
        let r = s * 0.22; // corner radius
        let mut rgba = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let (fx, fy) = (x as f32, y as f32);
                // Rounded-corner mask: distance to the inset rectangle corner.
                let cx = fx.clamp(r, s - 1.0 - r);
                let cy = fy.clamp(r, s - 1.0 - r);
                let (dx, dy) = (fx - cx, fy - cy);
                if dx * dx + dy * dy > r * r {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let in_x = |a: f32, b: f32| fx >= s * a && fx < s * b;
                let in_y = |a: f32, b: f32| fy >= s * a && fy < s * b;
                let vbar = in_x(0.31, 0.44) && in_y(0.25, 0.75);
                let top = in_x(0.31, 0.72) && in_y(0.25, 0.375);
                let mid = in_x(0.31, 0.625) && in_y(0.45, 0.578);
                if vbar || top || mid {
                    rgba.extend_from_slice(&[255, 255, 255, 255]);
                } else {
                    rgba.extend_from_slice(&[79, 70, 229, 255]); // indigo
                }
            }
        }
        rgba
    }
}
