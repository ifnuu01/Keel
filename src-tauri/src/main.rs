// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Some(exit_code) = keel_lib::diagnostics::maybe_handle_cli_args(std::env::args().skip(1)) {
        std::process::exit(exit_code);
    }
    keel_lib::run();
}
