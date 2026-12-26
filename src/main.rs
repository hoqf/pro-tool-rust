// Pro Tool - find available Discord usernames. Based on DSV by suenerve - non-commercial use.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]   // no console window in the release build
#![recursion_limit = "256"]   // the default settings list is one big json! block

mod accounts;
mod chess;
mod icon;
mod names;
mod ntfy;
mod payload;
mod minecraft;
mod msauth;
mod roblox;
mod psn;
mod scan;
mod secrets;
mod riot;
mod x;
mod discord_vanity;
mod generator;
mod server;
mod settings;
mod tiktok;
mod tray;
mod update;
mod webhook;
mod window;
mod xbox;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const PORT: u16 = 8767;   // its own port, so the Python version (8766) can run at the same time

struct Args {
    port: u16,
    data: Option<PathBuf>,
    headless: bool,
    after_update: bool,
}

fn parse_args() -> Args {
    let mut a = Args { port: PORT, data: None, headless: false, after_update: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => a.port = it.next().and_then(|p| p.parse().ok()).unwrap_or(PORT),
            "--data" => a.data = it.next().map(PathBuf::from),
            "--headless" => a.headless = true,   // server only, no window (for testing)
            "--after-update" => a.after_update = true,
            _ => {}
        }
    }
    a
}

/// Settings and results live in a "dist" folder next to the exe.
fn default_data_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("dist"))).unwrap_or_else(|| PathBuf::from("dist"))
}

fn main() {
    let a = parse_args();
    let url = format!("http://127.0.0.1:{}/", a.port);
    if a.after_update {
        update::cleanup_old_exe();
    }
    // right after an update the old copy may still be closing: give it a few seconds to free the port
    let mut bound = tiny_http::Server::http(("127.0.0.1", a.port));
    for _ in 0..(if a.after_update { 40 } else { 0 }) {
        if bound.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        bound = tiny_http::Server::http(("127.0.0.1", a.port));
    }
    let server = match bound {
        Ok(s) => s,
        Err(e) => {
            if !a.headless {                 // already running: open another window onto that copy
                let _ = window::run(&url, &a.data.clone().unwrap_or_else(default_data_dir));
                return;
            }
            eprintln!("Couldn't start on port {}: {e}", a.port);
            std::process::exit(1);
        }
    };
    let store = settings::Store::new(settings::Paths::new(&a.data.unwrap_or_else(default_data_dir)));
    let secrets = secrets::Secrets::load(&store);
    let app = Arc::new(server::App { store, secrets: Mutex::new(secrets), scan: Default::default(), roblox: Default::default(), minecraft: Default::default(), tiktok: Default::default(), riot: Default::default(), xbox: Default::default(), psn: Default::default(), x: Default::default(), dv: Default::default(), chess: Default::default() });
    println!("Pro Tool - {}\nData folder: {}\nOpen: {url}", server::CREDIT, app.store.paths.dir.display());

    let board = app.clone();
    std::thread::spawn(move || webhook::live_board(board));
    xbox::warm_start(&app);
    if a.headless {
        server::serve(server, app);
        return;
    }
    let dir = app.store.paths.dir.clone();
    std::thread::spawn(move || server::serve(server, app));
    if let Err(e) = window::run(&url, &dir) {
        eprintln!("Couldn't open the window: {e}");
    }
}
