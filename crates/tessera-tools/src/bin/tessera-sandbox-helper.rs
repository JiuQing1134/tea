//! Test/standalone launcher for the Windows low-integrity ("lowbox") shell
//! sandbox. The production `tessera` binary handles `__sandbox-exec` itself
//! (see `tessera_tools::sandbox::run_lowbox_helper_from_args`); this tiny
//! binary exposes the same entry point so integration tests can exercise the
//! lowbox path without depending on the CLI binary. It is not shipped in the
//! desktop installer.

fn main() {
    if let Some(code) = tessera_tools::sandbox::run_lowbox_helper_from_args(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    eprintln!("usage: tessera-sandbox-helper __sandbox-exec --workspace <dir> --cmdline-hex <hex>");
    std::process::exit(2);
}
