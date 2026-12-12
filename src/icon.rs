//! The Pro Tool icon, embedded in the program (used for the window, taskbar and tray).

#[cfg(windows)]
static ICON: &[u8] = include_bytes!("../web/icons/app.ico");

/// The image in app.ico closest to `size` pixels, as a Windows icon handle (null if it can't be made).
#[cfg(windows)]
pub fn icon(size: i32) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::UI::WindowsAndMessaging::CreateIconFromResourceEx;
    let count = u16::from_le_bytes([ICON[4], ICON[5]]) as usize;
    let best = (0..count).filter_map(|i| ICON.get(6 + 16 * i..22 + 16 * i))
        .min_by_key(|e| ((if e[0] == 0 { 256 } else { e[0] as i32 }) - size).abs());
    let Some(e) = best else { return std::ptr::null_mut() };
    let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
    let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
    let Some(img) = ICON.get(off..off + len) else { return std::ptr::null_mut() };
    // SAFETY: img is a complete icon image (BMP or PNG) inside the embedded file.
    unsafe { CreateIconFromResourceEx(img.as_ptr(), len as u32, 1, 0x0003_0000, size, size, 0) }
}
