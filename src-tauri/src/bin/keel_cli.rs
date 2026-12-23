use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(exit_code) = keel_lib::wsl::cli_shim::maybe_handle_shim_exec_cli_args(&args)
        .or_else(|| keel_lib::wsl::cli_shim::maybe_handle_shim_uninstall_cli_args(&args))
        .or_else(|| keel_lib::dispatch_cli_args(&args))
    {
        std::process::exit(exit_code);
    }

    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "Usage:\n  keel-cli doctor [--json]\n  keel-cli shim-exec <docker|docker-compose> [-- <args...>]\n  keel-cli shim-uninstall\n  keel-cli import docker-desktop [--all | --images <ref,...> --volumes <name,...>] [--overwrite] [--ignore-disk-warning] [--json]"
    );
    std::process::exit(2);
}
