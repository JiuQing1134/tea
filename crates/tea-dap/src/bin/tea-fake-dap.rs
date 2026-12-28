//! Deterministic fake DAP adapter (stdio) for Tea tests.
//! See `tea_dap::fake_adapter` for the supported requests/events.

fn main() {
    tea_dap::fake_adapter::run_stdio();
}
