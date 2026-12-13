// Pro Tool Rust Setup - a small themed installer. It carries the app inside it, lets you pick a folder,
// copies the app there, makes shortcuts, and can launch it. It can also repair or uninstall an install.
// Kept apart from the Python Pro Tool: its own folder and shortcut names, so it never touches that one.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../icon.rs"]
mod icon;
#[path = "../payload.rs"]
mod payload;

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const APP_NAME: &str = "ProTool.exe";
const LINK_NAME: &str = "Pro Tool Rust.lnk";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED: u32 = 0x0000_0008 | 0x0000_0200;

// ------------------------------------------------------------------ the app inside Setup

/// The Pro Tool app attached to the end of this Setup (or, in a development build, ProTool.exe next to it),
/// and whether it came from inside this Setup.
fn payload() -> Option<(Vec<u8>, bool)> {
    let me = std::env::current_exe().ok()?;
    if let Some(app) = fs::read(&me).ok().as_deref().and_then(payload::app_in) {
        return Some((app.to_vec(), true));
    }
    fs::read(me.parent()?.join(APP_NAME)).ok().map(|app| (app, false))
}

/// Delete this Setup file once it has closed (a running exe can't delete itself): a hidden cmd waits
/// a moment, then retries the delete for a few seconds.
#[cfg(windows)]
fn delete_me_later() {
    use std::os::windows::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return };
    let me = me.to_string_lossy().replace('"', "");         // Windows paths can't contain quotes anyway
    let _ = Command::new("cmd.exe")
        .raw_arg(format!("/d /q /c \"for /l %i in (1,1,10) do (ping -n 2 127.0.0.1 >nul & del /f /q \"{me}\" 2>nul & if not exist \"{me}\" exit)\""))
        .creation_flags(CREATE_NO_WINDOW | DETACHED)
        .spawn();
}

// ------------------------------------------------------------------ folders and shortcuts

fn default_dir() -> PathBuf {
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("AppData").join("Local"));
    root.join("Pro Tool Rust")
}

fn run_ps(script: &str, env: &[(&str, &Path)]) -> String {
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// The real desktop (OneDrive may have moved it) and the Start menu's Programs folder.
fn shortcut_dirs() -> Vec<PathBuf> {
    if let Some(test) = std::env::var_os("PT_SHORTCUT_DIRS") {   // tests: "desktop;startmenu" stand-ins
        return std::env::split_paths(&test).collect();
    }
    let out = run_ps("[Environment]::GetFolderPath('DesktopDirectory'); [Environment]::GetFolderPath('Programs')", &[]);
    out.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect()
}

fn our_shortcuts() -> Vec<PathBuf> {
    shortcut_dirs().into_iter().map(|d| d.join(LINK_NAME)).collect()
}

fn shortcut_target(link: &Path) -> PathBuf {
    PathBuf::from(run_ps("(New-Object -ComObject WScript.Shell).CreateShortcut($env:PT_LNK).TargetPath", &[("PT_LNK", link)]))
}

fn make_shortcut(link: &Path, target: &Path, workdir: &Path) -> bool {
    run_ps("$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:PT_LNK);$s.TargetPath=$env:PT_TGT;\
            $s.WorkingDirectory=$env:PT_WD;$s.IconLocation=$env:PT_TGT;$s.Description='Pro Tool (Rust) - Discord username checker';$s.Save()",
           &[("PT_LNK", link), ("PT_TGT", target), ("PT_WD", workdir)]);
    link.is_file()
}

fn is_install(folder: &Path) -> bool {
    !folder.as_os_str().is_empty() && (folder.join(APP_NAME).exists() || folder.join("dist").exists())
}

/// The folder Pro Tool Rust is installed in: the default one, or wherever its shortcuts point. None if none.
fn find_install() -> Option<PathBuf> {
    if is_install(&default_dir()) {
        return Some(default_dir());
    }
    our_shortcuts().iter().filter(|l| l.is_file())
        .filter_map(|l| shortcut_target(l).parent().map(Path::to_path_buf)).find(|f| is_install(f))
}

/// Stop a Pro Tool that runs from this folder (never Setup itself), so its exe can be replaced or deleted.
fn close_running(folder: &Path) {
    let me = std::env::current_exe().unwrap_or_default();
    run_ps("Get-Process | Where-Object { $_.Path -and $_.Path -ne $env:PT_SELF -and $_.Path.StartsWith($env:PT_DIR + '\\', \
            [StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force", &[("PT_DIR", folder), ("PT_SELF", &me)]);
    std::thread::sleep(Duration::from_millis(800));       // let Windows release the file
}

/// Files a failed or unfinished update can leave behind.
fn leftovers(folder: &Path) -> Vec<PathBuf> {
    ["part", "new", "old"].iter().map(|x| folder.join(format!("{APP_NAME}.{x}"))).collect()
}

// ------------------------------------------------------------------ what the page asks for

struct Setup {
    installed: Option<PathBuf>,   // the installed app, once done
    remove_setup: bool,           // installed from the app inside this Setup: delete the Setup file when it closes
    found: Option<PathBuf>,       // the folder of an existing install (for Repair / Uninstall)
    last_dir: PathBuf,
}

fn err(msg: &str) -> Value {
    json!({"ok": false, "error": msg})
}

impl Setup {
    fn info(&mut self) -> Value {
        self.found = find_install();
        json!({"version": "", "defaultDir": default_dir(), "installed": self.found.as_ref().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()})
    }

    fn browse(&mut self) -> Value {
        let start = self.last_dir.parent().map(Path::to_path_buf).unwrap_or_else(default_dir);
        let Some(mut chosen) = rfd::FileDialog::new().set_directory(start).pick_folder() else { return json!("") };
        // a chosen folder that isn't obviously ours gets its own subfolder, so files aren't loose
        let name = chosen.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !["pro tool rust", "protool", "pro tool"].contains(&name.as_str()) {
            chosen = chosen.join("Pro Tool Rust");
        }
        self.last_dir = chosen.clone();
        json!(chosen)
    }

    fn install(&mut self, opts: &Value) -> Value {
        let folder = PathBuf::from(opts["folder"].as_str().unwrap_or("").trim());
        if folder.as_os_str().is_empty() {
            return err("Please choose a folder to install into.");
        }
        let Some((app, from_setup)) = payload() else {
            return err("Setup is missing its copy of Pro Tool. Please download Setup again.");
        };
        let dest = folder.join(APP_NAME);
        let tmp = folder.join(format!("{APP_NAME}.part"));
        let res = fs::create_dir_all(&folder).and_then(|_| fs::write(&tmp, &app)).and_then(|_| fs::rename(&tmp, &dest));
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return err(&if e.kind() == std::io::ErrorKind::PermissionDenied {
                "That folder is read-only or in use. Pick another folder, or close Pro Tool if it's already running there.".to_string()
            } else {
                format!("Couldn't write to that folder ({e}).")
            });
        }
        self.installed = Some(dest.clone());
        self.remove_setup |= from_setup;
        let dirs = shortcut_dirs();
        for (i, want) in [opts["desktop"] == true, opts["startmenu"] == true].into_iter().enumerate() {
            if let (true, Some(d)) = (want, dirs.get(i)) {
                if d.is_dir() {
                    make_shortcut(&d.join(LINK_NAME), &dest, &folder);
                }
            }
        }
        json!({"ok": true, "path": dest})
    }

    /// A fresh copy of the app and its shortcuts. Never touches the data folder.
    fn repair(&mut self) -> Value {
        let Some(folder) = self.found.clone() else { return err("Couldn't find Pro Tool Rust on this PC. Use Install instead.") };
        close_running(&folder);
        let r = self.install(&json!({"folder": folder}));
        if r["ok"] != true {
            return r;
        }
        let mut done = vec!["Replaced the app with a fresh copy".to_string()];
        let gone = leftovers(&folder).iter().filter(|p| fs::remove_file(p).is_ok()).count();
        if gone > 0 {
            done.push(format!("Removed {gone} leftover file{} from an unfinished update", if gone > 1 { "s" } else { "" }));
        }
        let exe = folder.join(APP_NAME);
        let made = shortcut_dirs().iter().filter(|d| d.is_dir() && make_shortcut(&d.join(LINK_NAME), &exe, &folder)).count();
        if made > 0 {
            done.push(format!("Made {made} shortcut{} (desktop and Start menu)", if made > 1 { "s" } else { "" }));
        }
        let data = folder.join("dist");
        done.push(if !data.is_dir() {
            "No saved data found - Pro Tool will start fresh".into()
        } else if fs::metadata(&data).map(|m| m.permissions().readonly()).unwrap_or(true) {
            "Your data folder can't be written to - check its permissions".into()
        } else {
            "Your settings, accounts and results are fine - left untouched".into()
        });
        json!({"ok": true, "path": exe, "done": done})
    }

    /// Remove the app and its shortcuts; the data folder too only if asked.
    fn uninstall(&mut self, opts: &Value) -> Value {
        let Some(folder) = self.found.clone() else { return err("Couldn't find Pro Tool Rust on this PC.") };
        close_running(&folder);
        let exe = folder.join(APP_NAME);
        if exe.exists() && fs::remove_file(&exe).is_err() {
            return err("Pro Tool is still open or in use. Close it and try again.");
        }
        for p in leftovers(&folder).into_iter().chain(our_shortcuts()) {
            let _ = fs::remove_file(p);
        }
        let data = folder.join("dist");
        if opts["data"] == true && data.is_dir() {
            let _ = fs::remove_dir_all(&data);
        }
        let _ = fs::remove_dir(&folder);                  // only if nothing is left in it
        json!({"ok": true, "kept": data.is_dir(), "path": folder})
    }

    fn open_folder(&self) {
        if let Some(exe) = &self.installed {
            let _ = Command::new("explorer").arg(format!("/select,{}", exe.display())).spawn();
        }
    }

    fn launch(&self) {
        if let Some(exe) = &self.installed {
            let mut cmd = Command::new(exe);
            if let Some(d) = exe.parent() {
                cmd.current_dir(d);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(DETACHED);
            }
            let _ = cmd.spawn();
        }
    }
}

// ------------------------------------------------------------------ the window

#[cfg(windows)]
fn main() {
    use std::sync::{Arc, Mutex};
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::windows::WindowExtWindows;
    use tao::window::WindowBuilder;
    use wry::{WebContext, WebViewBuilder};

    enum Ev {
        Js(String),
        Drag,
        Minimize,
        Close,
    }

    // the page calls window.pywebview.api.<name>(arg) and awaits the answer
    const BRIDGE: &str = r#"
    (() => {
      let n = 0; const waiting = {};
      window.__ptReply = (id, v) => { const r = waiting[id]; delete waiting[id]; if (r) r(v); };
      const call = name => arg => new Promise(r => { const id = ++n; waiting[id] = r;
        window.ipc.postMessage(JSON.stringify({id, name, arg: arg === undefined ? null : arg})); });
      window.pywebview = { api: {} };
      for (const m of ["info", "browse", "install", "repair", "uninstall", "open_folder", "launch", "close"]) window.pywebview.api[m] = call(m);
      document.addEventListener("mousedown", e => {
        if (e.button === 0 && e.target.closest(".pywebview-drag-region") && !e.target.closest("button"))
          window.ipc.postMessage(JSON.stringify({name: "drag"}));
      });
      window.addEventListener("DOMContentLoaded", () => window.dispatchEvent(new Event("pywebviewready")));
    })();
    "#;

    let event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    let window = WindowBuilder::new().with_title("Pro Tool Rust Setup").with_decorations(false).with_resizable(false)
        .with_inner_size(LogicalSize::new(760.0, 560.0)).build(&event_loop).expect("window");
    // SAFETY: plain attribute / icon calls on our own window handle.
    unsafe {
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, ICON_BIG, ICON_SMALL, WM_SETICON};
        let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
        let round: i32 = 2;
        DwmSetWindowAttribute(hwnd, 33, (&round as *const i32).cast(), 4);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon::icon(16) as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon::icon(32) as isize);
    }
    let setup = Arc::new(Mutex::new(Setup { installed: None, remove_setup: false, found: None, last_dir: default_dir() }));
    let at_exit = setup.clone();
    let proxy = event_loop.create_proxy();
    let mut context = WebContext::new(Some(std::env::temp_dir().join("pro-tool-rust-setup")));
    let mut builder = WebViewBuilder::new_with_web_context(&mut context);
    if let Ok(extra) = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
        use wry::WebViewBuilderExtWindows;   // wry's own arguments hide this standard setting: pass it on
        builder = builder.with_additional_browser_args(format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"));
    }
    let webview = builder
        .with_html(include_str!("setup.html"))
        .with_background_color((0, 0, 0, 255))
        .with_initialization_script(BRIDGE)
        .with_ipc_handler(move |req| {
            let Ok(msg) = serde_json::from_str::<Value>(req.body()) else { return };
            let name = msg["name"].as_str().unwrap_or("").to_string();
            match name.as_str() {
                "drag" => { let _ = proxy.send_event(Ev::Drag); return; }
                "minimize" => { let _ = proxy.send_event(Ev::Minimize); return; }
                _ => {}
            }
            let (id, arg, setup, proxy) = (msg["id"].as_u64().unwrap_or(0), msg["arg"].clone(), setup.clone(), proxy.clone());
            std::thread::spawn(move || {                     // never block the window while copying or dialogs are open
                let mut s = setup.lock().unwrap_or_else(|e| e.into_inner());
                let out = match name.as_str() {
                    "info" => s.info(),
                    "browse" => s.browse(),
                    "install" => s.install(&arg),
                    "repair" => s.repair(),
                    "uninstall" => s.uninstall(&arg),
                    "open_folder" => { s.open_folder(); Value::Null }
                    "launch" => { s.launch(); let _ = proxy.send_event(Ev::Close); Value::Null }
                    "close" => { let _ = proxy.send_event(Ev::Close); Value::Null }
                    _ => Value::Null,
                };
                let _ = proxy.send_event(Ev::Js(format!("window.__ptReply({id}, {out})")));
            });
        })
        .build(&window).expect("web view");

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Ev::Js(js)) => { let _ = webview.evaluate_script(&js); }
            Event::UserEvent(Ev::Drag) => { let _ = window.drag_window(); }
            Event::UserEvent(Ev::Minimize) => window.set_minimized(true),
            Event::UserEvent(Ev::Close) | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            Event::LoopDestroyed => {
                if at_exit.lock().map(|s| s.remove_setup).unwrap_or(false) {
                    delete_me_later();               // installed: the downloaded Setup isn't needed any more
                }
            }
            _ => {}
        }
    });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Pro Tool Setup only runs on Windows.");
}
