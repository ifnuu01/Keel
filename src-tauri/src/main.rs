// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(exit_code) = keel_lib::dispatch_cli_args(&args) {
        std::process::exit(exit_code);
    }
    keel_lib::run();
}
