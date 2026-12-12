//! The tray icon by the clock and Windows notifications (found names, tokens that stop working).
//! Left-click the icon (or a notification) opens Pro Tool; right-click shows Open / Quit.

use std::sync::{Mutex, OnceLock};

/// What a click on the tray icon asks the app window to do.
pub enum TrayEvent {
    Open,
    Quit,
}

static ICON: &[u8] = include_bytes!("../web/icons/app.ico");

#[cfg(windows)]
mod win {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    const NIN_KEYSELECT_: u32 = 0x401;     // not exported by windows-sys

    pub struct Tray {
        nid: NOTIFYICONDATAW,
    }
    // SAFETY: the struct only holds handles (an HWND and HICONs), which any thread may pass to Shell_NotifyIconW.
    unsafe impl Send for Tray {}

    pub static TRAY: OnceLock<Mutex<Tray>> = OnceLock::new();
    static SINK: OnceLock<Box<dyn Fn(TrayEvent) + Send + Sync>> = OnceLock::new();

    fn wide<const N: usize>(s: &str) -> [u16; N] {
        let mut out = [0u16; N];
        for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
            out[i] = c;
        }
        out
    }

    /// The image in app.ico closest to `size` pixels, as an icon handle.
    pub fn icon(size: i32) -> HICON {
        let count = u16::from_le_bytes([ICON[4], ICON[5]]) as usize;
        let best = (0..count).map(|i| &ICON[6 + 16 * i..22 + 16 * i])
            .min_by_key(|e| ((if e[0] == 0 { 256 } else { e[0] as i32 }) - size).abs());
        let Some(e) = best else { return null_mut() };
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let Some(img) = ICON.get(off..off + len) else { return null_mut() };
        // SAFETY: img is a complete icon image (BMP or PNG) inside the embedded file.
        unsafe { CreateIconFromResourceEx(img.as_ptr(), len as u32, 1, 0x0003_0000, size, size, 0) }
    }

    fn menu(hwnd: HWND) {
        // SAFETY: plain Win32 menu calls on a menu created and destroyed here.
        unsafe {
            let m = CreatePopupMenu();
            AppendMenuW(m, MF_STRING, 1, wide::<16>("Open Pro Tool").as_ptr());
            AppendMenuW(m, MF_SEPARATOR, 0, null());
            AppendMenuW(m, MF_STRING, 2, wide::<8>("Quit").as_ptr());
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);                 // so the menu closes when you click elsewhere
            let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_RIGHTALIGN, pt.x, pt.y, 0, hwnd, null());
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(m);
            if let Some(sink) = SINK.get() {
                match cmd {
                    1 => sink(TrayEvent::Open),
                    2 => sink(TrayEvent::Quit),
                    _ => {}
                }
            }
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_TRAY {
            match (lp & 0xFFFF) as u32 {
                NIN_SELECT | NIN_KEYSELECT_ | NIN_BALLOONUSERCLICK => {
                    if let Some(sink) = SINK.get() {
                        sink(TrayEvent::Open);
                    }
                }
                WM_CONTEXTMENU => menu(hwnd),
                _ => {}
            }
            return 0;
        }
        // SAFETY: forwarding a message we don't handle, with the arguments Windows gave us.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Add the tray icon (on its own thread with a hidden window that hears its clicks). False if Windows refused.
    pub fn start(sink: impl Fn(TrayEvent) + Send + Sync + 'static) -> bool {
        let _ = SINK.set(Box::new(sink));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: standard window-class registration and message loop; everything lives on this thread.
            unsafe {
                let hinst = GetModuleHandleW(null());
                let class = wide::<32>("ProToolRustTray");
                let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(0, class.as_ptr(), wide::<16>("Pro Tool tray").as_ptr(), 0, 0, 0, 0, 0,
                                           null_mut(), null_mut(), hinst, null());
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 7001;
                nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
                nid.uCallbackMessage = WM_TRAY;
                nid.hIcon = icon(16);
                nid.hBalloonIcon = icon(64);
                nid.szTip = wide("Pro Tool");
                let ok = !hwnd.is_null() && Shell_NotifyIconW(NIM_ADD, &nid) != 0;
                nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                Shell_NotifyIconW(NIM_SETVERSION, &nid);   // modern notifications
                if ok {
                    let _ = TRAY.set(Mutex::new(Tray { nid }));
                }
                let _ = tx.send(ok);
                if !ok {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(false)
    }

    pub fn notify(title: &str, text: &str, sound: bool) -> bool {
        let Some(t) = TRAY.get() else { return false };
        let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
        t.nid.uFlags = NIF_INFO;
        t.nid.szInfoTitle = wide(title);
        t.nid.szInfo = wide(text);
        t.nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | if sound { 0 } else { NIIF_NOSOUND };
        // SAFETY: nid describes the icon added in start().
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &t.nid) != 0 };
        println!("Windows notification '{title}': {}", if ok { "sent" } else { "not sent" });
        ok
    }

    /// Remove the tray icon (when the app closes).
    pub fn remove() {
        if let Some(t) = TRAY.get() {
            let t = t.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: as above.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &t.nid) };
        }
    }
}

#[cfg(windows)]
pub use win::{icon, notify, remove, start};

#[cfg(not(windows))]
pub fn start(_: impl Fn(TrayEvent) + Send + Sync + 'static) -> bool { false }
#[cfg(not(windows))]
pub fn notify(_: &str, _: &str, _: bool) -> bool { false }
#[cfg(not(windows))]
pub fn remove() {}

/// A found username, following the app's Notify switch. Windows plays its own sound only when the
/// app's Sound switch is off (the page plays its chime otherwise), so you never hear two.
pub fn found(cfg: &serde_json::Map<String, serde_json::Value>, name: &str) {
    let on = |k: &str| cfg.get(k).map(crate::settings::truthy).unwrap_or(true);
    if on("notify") {
        notify("Username available", &format!("{name}  is free to claim"), !on("sound"));
    }
}
