//! Window icons and the macOS Dock icon.

const CLASSIC_ICO: &[u8] = include_bytes!("../assets/icon/icon.ico");

/// The PNG of the smallest entry at least `size` px wide (else the largest).
pub fn png(size: u32) -> &'static [u8] {
    let entries = ico_entries(CLASSIC_ICO);
    entries
        .iter()
        .filter(|(w, _)| *w >= size)
        .min_by_key(|(w, _)| *w)
        .or_else(|| entries.iter().max_by_key(|(w, _)| *w))
        .map_or(&[][..], |(_, png)| *png)
}

/// Pixels at `size` px, for the window icon.
pub fn rgba(size: u32) -> Option<image::RgbaImage> {
    let img = image::load_from_memory(png(size)).ok()?.into_rgba8();
    Some(if img.width() == size { img } else { image::imageops::resize(&img, size, size, image::imageops::FilterType::Lanczos3) })
}

pub fn icon_data() -> Option<egui::IconData> {
    // eframe also sets the running app's Dock icon. Keep the macOS canvas
    // margins so launching the app doesn't enlarge its Finder icon.
    #[cfg(target_os = "macos")]
    let img = image::load_from_memory(include_bytes!("../assets/icon/AppIcon.iconset/icon_256x256.png")).ok()?.into_rgba8();
    #[cfg(not(target_os = "macos"))]
    let img = rgba(256)?;
    Some(egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() })
}

/// (width, PNG bytes) of each entry. A width byte of 0 means 256.
fn ico_entries(ico: &'static [u8]) -> Vec<(u32, &'static [u8])> {
    let u16_at = |i: usize| ico.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |i: usize| ico.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let n = u16_at(4).unwrap_or(0);
    (0..n)
        .filter_map(|i| {
            let e = 6 + 16 * i;
            let w = match *ico.get(e)? {
                0 => 256,
                w => w as u32,
            };
            let (len, off) = (u32_at(e + 8)?, u32_at(e + 12)?);
            Some((w, ico.get(off..off + len)?))
        })
        .collect()
}

/// Show the app icon on the window: its title bar (small icon) and taskbar button (big icon).
pub fn set_window_icon() {
    #[cfg(windows)]
    window::set();
}

/// The main window's handle, from `main`.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_hwnd(hwnd: *mut std::ffi::c_void) {
    #[cfg(windows)]
    let _ = window::WINDOW.set(hwnd as usize);
}

#[cfg(windows)]
mod window {
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, DestroyIcon, HICON, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    pub static WINDOW: OnceLock<usize> = OnceLock::new();
    /// The icons set last (as raw handles), destroyed once replaced.
    static OURS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    pub fn set() {
        let Some(&h) = WINDOW.get() else { return };
        let hwnd = HWND(h as *mut _);
        let mut made = Vec::new();
        // SAFETY: the handle is the app's own window; each icon is created here and
        // destroyed only after the window has switched away from it.
        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let px = GetSystemMetricsForDpi(metric, dpi).max(16);
                match CreateIconFromResourceEx(super::png(px as u32), true, 0x0003_0000, px, px, LR_DEFAULTCOLOR) {
                    Ok(icon) => {
                        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
                        made.push(icon.0 as usize);
                    }
                    Err(e) => log::warn!("app icon: {e}"),
                }
            }
            for old in std::mem::replace(&mut *OURS.lock().unwrap(), made) {
                let _ = DestroyIcon(HICON(old as *mut _));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_icon_has_expected_sizes() {
        let sizes: Vec<u32> = ico_entries(CLASSIC_ICO).iter().map(|(w, _)| *w).collect();
        assert!(sizes.contains(&16) && sizes.contains(&32) && sizes.contains(&256), "{sizes:?}");
        for size in [16, 24, 32, 56, 256] {
            let img = rgba(size).unwrap_or_else(|| panic!("classic icon doesn't decode at {size}"));
            assert_eq!(img.dimensions(), (size, size));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dock_icon_keeps_the_macos_margin() {
        let icon = icon_data().unwrap();
        assert_eq!((icon.width, icon.height), (256, 256));
        let img = image::RgbaImage::from_raw(icon.width, icon.height, icon.rgba).unwrap();
        for horizontal in [true, false] {
            let solid = (0..256).filter(|&i| {
                let (x, y) = if horizontal { (i, 128) } else { (128, i) };
                img.get_pixel(x, y)[3] > 127
            }).count();
            assert!((210..=225).contains(&solid), "art spans {solid} of 256 px");
        }
    }

    /// Windows draws the icon edge to edge, so the macOS margin (art at 85%) looks small there.
    #[test]
    fn art_fills_the_canvas_at_every_windows_size() {
        let entries = ico_entries(CLASSIC_ICO);
        let sizes: Vec<u32> = entries.iter().map(|(w, _)| *w).collect();
        assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64, 128, 256]);
        for (size, png) in entries {
            let img = image::load_from_memory(png).unwrap().into_rgba8();
            let solid = |on_x: bool| {
                let at = || img.enumerate_pixels().filter(|(_, _, p)| p[3] > 127).map(move |(x, y, _)| if on_x { x } else { y });
                at().max().unwrap() - at().min().unwrap() + 1
            };
            for px in [solid(true), solid(false)] {
                assert!(px * 100 >= size * 95, "art spans {px} of {size} px");
            }
        }
    }

    #[test]
    fn picks_the_smallest_entry_that_fits() {
        let w = |bytes: &[u8]| image::load_from_memory(bytes).unwrap().width();
        assert_eq!(w(png(16)), 16);
        assert!(w(png(50)) >= 50);
        assert_eq!(w(png(300)), 256);
    }
}
