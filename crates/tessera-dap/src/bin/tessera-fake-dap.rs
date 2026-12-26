//! Deterministic fake DAP adapter (stdio) for Tessera tests.
//! See `tessera_dap::fake_adapter` for the supported requests/events.

fn main() {
    tessera_dap::fake_adapter::run_stdio();
}
