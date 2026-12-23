//! The app window: borderless, with the page drawing its own title bar (Edge WebView2 on Windows).
//! The page calls window.pywebview.api.* for the window buttons; a small script below provides those.

use std::collections::HashMap;
use std::sync::{mpsc, Mutex};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{ResizeDirection, WindowBuilder, WindowId};
use wry::{WebContext, WebViewBuilder};

enum Cmd {
    Minimize,
    ToggleMaximize,
    Close,
    Drag,
    Resize(ResizeDirection),
    Hide,
    Show,
    Cursor(f32, f32),
    SignIn(mpsc::Sender<Result<String, String>>),
    SignInDone(WindowId, Result<String, String>),
}

static SIGNIN_PROXY: Mutex<Option<EventLoopProxy<Cmd>>> = Mutex::new(None);

/// Opens a "Sign in with Microsoft" popup window and blocks until it either catches the redirect
/// (success/failure from Microsoft) or the user closes it. Called from a web-request thread, not
/// the window's own thread - that's what the channel is for.
pub fn request_sign_in() -> Result<String, String> {
    let proxy = SIGNIN_PROXY.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("The Pro Tool window isn't open.")?;
    let (tx, rx) = mpsc::channel();
    proxy.send_event(Cmd::SignIn(tx)).map_err(|_| "The Pro Tool window isn't open.".to_string())?;
    rx.recv_timeout(std::time::Duration::from_secs(600)).map_err(|_| "Sign-in timed out.".to_string())?
}

/// The page's window controls, under the names it already uses.
const BRIDGE: &str = r#"
(() => {
  const send = m => window.ipc.postMessage(m);
  window.pywebview = { api: {
    minimize: async () => send("minimize"),
    toggle_maximize: async () => send("toggle_maximize"),
    close: async () => send("close"),
    begin_resize: async edge => { send("resize:" + edge); return true; },
    hide_to_tray: async () => { if (!TRAY) return false; send("hide"); return true; },
    os_anim: async () => false,
  } };
  document.addEventListener("mousedown", e => {
    if (e.button === 0 && e.detail === 1 && e.target.closest(".pywebview-drag-region") && !e.target.closest("button"))
      send("drag");
  });
  window.addEventListener("DOMContentLoaded", () => window.dispatchEvent(new Event("pywebviewready")));
})();
"#;

fn direction(edge: &str) -> Option<ResizeDirection> {
    Some(match edge {
        "n" => ResizeDirection::North,
        "s" => ResizeDirection::South,
        "e" => ResizeDirection::East,
        "w" => ResizeDirection::West,
        "ne" => ResizeDirection::NorthEast,
        "nw" => ResizeDirection::NorthWest,
        "se" => ResizeDirection::SouthEast,
        "sw" => ResizeDirection::SouthWest,
        _ => return None,
    })
}

/// Windows 11: rounded corners and a soft shadow for the borderless window; the app icon in the taskbar.
#[cfg(windows)]
/// Where the mouse is on the whole screen, for the logo's parallax: -1..1 from the window's centre to the
/// edges of its monitor. Sent about 60 times a second while it moves (the page only sees the mouse over itself).
#[cfg(windows)]
fn watch_cursor(window: &tao::window::Window, proxy: tao::event_loop::EventLoopProxy<Cmd>) {
    use tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, IsIconic, IsWindowVisible};
    let hwnd = window.hwnd() as usize;   // a plain number crosses threads; the window outlives this loop's use of it
    std::thread::spawn(move || {
        let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
        let mut sent = (f32::NAN, f32::NAN);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(16));
            // SAFETY: read-only queries on our own window handle, with valid out-pointers.
            let now = unsafe {
                if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                    continue;                                   // hidden or minimized: nothing to move
                }
                let (mut p, mut r) = (POINT { x: 0, y: 0 }, RECT { left: 0, top: 0, right: 0, bottom: 0 });
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if GetCursorPos(&mut p) == 0 || GetWindowRect(hwnd, &mut r) == 0
                    || GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
                    continue;
                }
                let m = mi.rcMonitor;
                let half = |a: i32, b: i32| ((b - a) as f32 / 2.0).max(1.0);
                let x = (p.x as f32 - (r.left + r.right) as f32 / 2.0) / half(m.left, m.right);
                let y = (p.y as f32 - (r.top + r.bottom) as f32 / 2.0) / half(m.top, m.bottom);
                (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0))
            };
            if (now.0 - sent.0).abs() > 0.002 || (now.1 - sent.1).abs() > 0.002 || sent.0.is_nan() {
                sent = now;
                if proxy.send_event(Cmd::Cursor(now.0, now.1)).is_err() {
                    return;                                     // the window has closed
                }
            }
        }
    });
}

fn style_window(window: &tao::window::Window) {
    use tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, ICON_BIG, ICON_SMALL, WM_SETICON};
    let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
    let round: i32 = 2;                          // DWMWCP_ROUND
    // SAFETY: plain attribute calls on our own window handle.
    unsafe {
        DwmSetWindowAttribute(hwnd, 33, (&round as *const i32).cast(), 4);   // DWMWA_WINDOW_CORNER_PREFERENCE
        DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: 1, cxRightWidth: 1, cyTopHeight: 1, cyBottomHeight: 1 });
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, crate::icon::icon(16) as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, crate::icon::icon(32) as isize);
    }
}

/// Open the window on `url` and run until it's closed. The page's own storage (layout, choices) is kept
/// in `data_dir`/app-webview-rust.
pub fn run(url: &str, data_dir: &std::path::Path) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<Cmd>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("Pro Tool")
        .with_decorations(false)
        .with_inner_size(LogicalSize::new(1440.0, 920.0))
        .with_min_inner_size(LogicalSize::new(980.0, 640.0))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    #[cfg(windows)]
    style_window(&window);

    let tray_proxy = event_loop.create_proxy();
    let tray_ok = crate::tray::start(move |ev| {
        let _ = tray_proxy.send_event(match ev { crate::tray::TrayEvent::Open => Cmd::Show, crate::tray::TrayEvent::Quit => Cmd::Close });
    });

    let mut context = WebContext::new(Some(data_dir.join("app-webview-rust")));
    let proxy = event_loop.create_proxy();
    *SIGNIN_PROXY.lock().unwrap_or_else(|e| e.into_inner()) = Some(proxy.clone());
    let signin_proxy = proxy.clone();
    let mut builder = WebViewBuilder::new_with_web_context(&mut context);
    #[cfg(windows)]
    if let Ok(extra) = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
        // wry sets its own browser arguments, which hide this standard WebView2 setting: pass it on
        use wry::WebViewBuilderExtWindows;
        builder = builder.with_additional_browser_args(format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"));
    }
    let webview = builder
        .with_url(format!("{url}?app=1"))
        .with_background_color((0, 0, 0, 255))
        .with_initialization_script(format!("const TRAY = {tray_ok};{BRIDGE}"))
        .with_ipc_handler(move |req| {
            let msg = req.body().as_str();
            let cmd = match msg {
                "minimize" => Some(Cmd::Minimize),
                "toggle_maximize" => Some(Cmd::ToggleMaximize),
                "close" => Some(Cmd::Close),
                "drag" => Some(Cmd::Drag),
                "hide" => Some(Cmd::Hide),
                _ => msg.strip_prefix("resize:").and_then(direction).map(Cmd::Resize),
            };
            if let Some(c) = cmd {
                let _ = proxy.send_event(c);
            }
        })
        .build(&window)
        .map_err(|e| e.to_string())?;

    #[cfg(windows)]
    watch_cursor(&window, event_loop.create_proxy());

    let mut was_max = false;
    let mut told = false;
    let mut popups: HashMap<WindowId, (tao::window::Window, wry::WebView, mpsc::Sender<Result<String, String>>)> = HashMap::new();
    event_loop.run(move |event, wt, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(cmd) => match cmd {
                Cmd::Minimize => window.set_minimized(true),
                Cmd::SignIn(reply) => {
                    let login_url = crate::msauth::authorize_url();
                    match WindowBuilder::new().with_title("Sign in with Microsoft").with_inner_size(LogicalSize::new(480.0, 640.0)).build(wt) {
                        Ok(popup) => {
                            let id = popup.id();
                            let nav_proxy = signin_proxy.clone();
                            let wv = WebViewBuilder::new().with_url(&login_url).with_navigation_handler(move |url: String| {
                                match crate::msauth::extract_code(&url) {
                                    Some(code) => { let _ = nav_proxy.send_event(Cmd::SignInDone(id, Ok(code))); false }
                                    None => true,
                                }
                            }).build(&popup);
                            match wv {
                                Ok(wv) => { popups.insert(id, (popup, wv, reply)); }
                                Err(e) => { let _ = reply.send(Err(e.to_string())); }
                            }
                        }
                        Err(e) => { let _ = reply.send(Err(e.to_string())); }
                    }
                }
                Cmd::SignInDone(id, result) => {
                    if let Some((_popup, _wv, reply)) = popups.remove(&id) {
                        let _ = reply.send(result);
                    }
                }
                Cmd::Cursor(x, y) => {
                    let _ = webview.evaluate_script(&format!("window.__ptCursor && __ptCursor({x:.4}, {y:.4})"));
                }
                Cmd::ToggleMaximize => window.set_maximized(!window.is_maximized()),
                Cmd::Close => *flow = ControlFlow::Exit,
                Cmd::Hide => {                   // leaves the taskbar; the tray icon brings it back
                    window.set_visible(false);
                    let _ = webview.set_visible(false);   // the page pauses its animations while hidden
                    if !told {
                        told = true;             // say once where it went
                        crate::tray::notify("Pro Tool is still running", "Click the Pro Tool icon by the clock to open it again.", false);
                    }
                }
                Cmd::Show => {
                    window.set_visible(true);
                    let _ = webview.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                }
                Cmd::Drag => {
                    let _ = window.drag_window();
                }
                Cmd::Resize(d) => {
                    if !window.is_maximized() {
                        let _ = window.drag_resize_window(d);
                    }
                }
            },
            Event::WindowEvent { event: WindowEvent::Focused(_), .. } => {
                let _ = webview.set_visible(window.is_visible() && !window.is_minimized());   // minimized: pause the page
            }
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                let _ = webview.set_visible(window.is_visible() && !window.is_minimized());
                let max = window.is_maximized();
                if max != was_max {          // the page swaps the maximize / restore icon
                    was_max = max;
                    let _ = webview.evaluate_script(&format!("document.documentElement.classList.toggle('maxed', {max})"));
                }
            }
            Event::WindowEvent { window_id, event: WindowEvent::CloseRequested, .. } => {
                if window_id == window.id() {
                    *flow = ControlFlow::Exit;
                } else if let Some((_popup, _wv, reply)) = popups.remove(&window_id) {
                    let _ = reply.send(Err("Sign-in was closed.".into()));
                }
            }
            Event::LoopDestroyed => crate::tray::remove(),   // take the icon away when the app closes
            _ => {}
        }
    });
}
