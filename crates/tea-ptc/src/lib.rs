//! Programmatic Tool Calling (PTC) support for Tea: a `run_code` tool that runs
//! a short TypeScript/JavaScript program (pure-Rust Boa engine, oxc type
//! stripping) whose tool calls flow back through the kernel's guarded tool
//! pipeline (`tea-core`). This crate owns program compilation, execution,
//! limits and the model-facing SDK projection; policy, approvals, taint and
//! events stay in the kernel.

pub mod engine;
pub mod sdk;
pub mod strip;

pub use engine::{spawn_program, OutputBuffer, ProgramHandle, PtcOutcome, SubcallReply, SubcallRequest};
pub use sdk::{
    json_schema_to_ts, render_sdk, run_code_spec, PtcLimits, DEFAULT_LOOP_ITERATION_LIMIT, DEFAULT_MAX_OUTPUT_CHARS, DEFAULT_MAX_PARALLEL,
    DEFAULT_MAX_SUBCALLS, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS, RUN_CODE_NAME,
};
pub use strip::{compile_program, strip_typescript};
