//! The app window: borderless, with the page drawing its own title bar (Edge WebView2 on Windows).
//! The page calls window.pywebview.api.* for the window buttons; a small script below provides those.

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{ResizeDirection, WindowBuilder};
use wry::WebViewBuilder;

enum Cmd {
    Minimize,
    ToggleMaximize,
    Close,
    Drag,
    Resize(ResizeDirection),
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
    hide_to_tray: async () => false,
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

/// Open the window on `url` and run until it's closed.
pub fn run(url: &str) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<Cmd>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("Pro Tool")
        .with_decorations(false)
        .with_inner_size(LogicalSize::new(1440.0, 920.0))
        .with_min_inner_size(LogicalSize::new(980.0, 640.0))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    let proxy = event_loop.create_proxy();
    let webview = WebViewBuilder::new()
        .with_url(format!("{url}?app=1"))
        .with_background_color((0, 0, 0, 255))
        .with_initialization_script(BRIDGE)
        .with_ipc_handler(move |req| {
            let msg = req.body().as_str();
            let cmd = match msg {
                "minimize" => Some(Cmd::Minimize),
                "toggle_maximize" => Some(Cmd::ToggleMaximize),
                "close" => Some(Cmd::Close),
                "drag" => Some(Cmd::Drag),
                _ => msg.strip_prefix("resize:").and_then(direction).map(Cmd::Resize),
            };
            if let Some(c) = cmd {
                let _ = proxy.send_event(c);
            }
        })
        .build(&window)
        .map_err(|e| e.to_string())?;

    let mut was_max = false;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(cmd) => match cmd {
                Cmd::Minimize => window.set_minimized(true),
                Cmd::ToggleMaximize => window.set_maximized(!window.is_maximized()),
                Cmd::Close => *flow = ControlFlow::Exit,
                Cmd::Drag => {
                    let _ = window.drag_window();
                }
                Cmd::Resize(d) => {
                    if !window.is_maximized() {
                        let _ = window.drag_resize_window(d);
                    }
                }
            },
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                let max = window.is_maximized();
                if max != was_max {          // the page swaps the maximize / restore icon
                    was_max = max;
                    let _ = webview.evaluate_script(&format!("document.documentElement.classList.toggle('maxed', {max})"));
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            _ => {}
        }
    });
}
