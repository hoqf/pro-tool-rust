//! The app window: borderless, with the page drawing its own title bar (Edge WebView2 on Windows).
//! The page calls window.pywebview.api.* for the window buttons; a small script below provides those.

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{ResizeDirection, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

enum Cmd {
    Minimize,
    ToggleMaximize,
    Close,
    Drag,
    Resize(ResizeDirection),
    Hide,
    Show,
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

    let mut was_max = false;
    let mut told = false;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(cmd) => match cmd {
                Cmd::Minimize => window.set_minimized(true),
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
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            Event::LoopDestroyed => crate::tray::remove(),   // take the icon away when the app closes
            _ => {}
        }
    });
}
