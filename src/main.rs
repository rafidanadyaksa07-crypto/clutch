//! Clutch: automatic game clips with as little overhead as possible.
//!
//! One program, two processes: a small recorder that lives in the tray, and the interface, which
//! only uses memory while its window is open.
#![windows_subsystem = "windows"]

mod audio;
mod capture;
mod clip;
mod config;
mod discord;
mod encoder;
mod games;
mod gsi;
mod killfeed;
mod library;
mod ring;
mod rounds;
mod session;
mod siege;
mod tray;
mod ui;
mod update;
mod util;

fn main() {
    update::remember_exe();
    let arg = std::env::args().nth(1).unwrap_or_default();
    let result = match arg.as_str() {
        "--ui" => ui::run(),
        // Started with Windows: recorder only, no window.
        "--tray" => if tray::running().is_none() { tray::run() } else { Ok(()) },
        // An update tries the new program this way before it is put in place.
        "--check" => { siege::load(); Ok(()) }
        "--update" => update::run().map(|_| ()),
        "--save" => { tray::tell(tray::SAVE); Ok(()) }
        "--quit" => { tray::tell(tray::QUIT); Ok(()) }
        _ => {
            if tray::running().is_none() { tray::spawn("--tray") }
            ui::run()
        }
    };
    if let Err(e) = result { util::log(&format!("stopped: {e}")) }
}
