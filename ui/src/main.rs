#![windows_subsystem = "windows"]

mod app;
mod artifacts;
mod blockplan;
mod clipboard;
mod engine;
mod history;
mod markdown;
mod preview;
mod settings;
mod theme;

fn main() {
    windows_reactor::App::run_component::<app::Root>(()).unwrap();
}
