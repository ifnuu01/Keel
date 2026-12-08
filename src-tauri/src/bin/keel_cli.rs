use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(exit_code) = keel_lib::diagnostics::maybe_handle_cli_args(args) {
        std::process::exit(exit_code);
    }

    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "Usage:\n  keel-cli doctor [--json]");
    std::process::exit(2);
}
