//! Workspace layout & naming convention for the Tea harness.
//!
//! One machine-readable convention (`.tea/layout.toml`) plus built-in language
//! profiles (Rust / Python / JS-TS / Go / C / C++ / generic) answers three
//! questions for every new file an agent wants to create:
//!
//! 1. **Where does it belong?** (`src/`, `tests/`, `docs/`, `scripts/`, ...)
//! 2. **What may it be called?** (module name = file name, `main` entry, test
//!    naming per language, no junk names, lowercase ASCII)
//! 3. **What is scratch?** (`.tea/scratch/` is the only place for temporary
//!    files; `.tea/agent-files.jsonl` records what the agent created)
//!
//! The kernel calls [`check_new_path`] before `write` / `apply_patch` /
//! `office_create` touch a new path and renders [`render_prompt`] into the
//! system prompt; [`audit_workspace`] powers `te layout check`; [`ledger`]
//! tracks agent-created files for the UI and `te layout clean`.

pub mod audit;
pub mod check;
pub mod ledger;
pub mod naming;
pub mod prompt;
pub mod rules;

pub use audit::{audit_workspace, AuditFinding};
pub use check::{check_new_path, classify, patch_ops, rewrite_patch, FileKind, PatchOpInfo, Violation};
pub use ledger::{agent_created_files, append_entry, clean_agent_files, clean_scratch, ledger_path, read_ledger, sha256_file, CleanOutcome, LedgerEntry};
pub use naming::{is_case, normalize_case, Case};
pub use prompt::render_prompt;
pub use rules::{normalize_rel, parse_mode, resolve_for, resolve_for_in, DirMap, LayoutFile, LayoutMode, LayoutRules, ProfileKind};
