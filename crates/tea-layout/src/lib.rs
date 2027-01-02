//! Workspace layout and naming convention for the Tea harness.
//!
//! Before an agent creates a file, [`check_new_path`] looks at what the project
//! already has and stops clear bad habits: files all over the place, a second
//! folder for one purpose, names that say nothing, copies instead of changes and
//! temporary files outside the scratch folder. `.tea/layout.toml` overrides what
//! is found. [`render_prompt`] tells the model the same up front,
//! [`audit_workspace`] powers `te layout check`, and [`ledger`] tracks which
//! files the agent made.

pub mod audit;
pub mod check;
pub mod ledger;
mod name;
pub mod naming;
mod place;
mod project;
pub mod prompt;
pub mod rules;

pub use audit::audit_workspace;
pub use check::{check_created, check_new_path, classify, patch_ops, rewrite_patch, FileKind, PatchOpInfo, Violation};
pub use ledger::{agent_created_files, append_entry, clean_agent_files, clean_scratch, ledger_path, read_ledger, sha256_file, CleanOutcome, LedgerEntry};
pub use naming::{is_case, normalize_case, Case};
pub use prompt::render_prompt;
pub use rules::{normalize_rel, parse_mode, resolve_for, resolve_for_in, DirMap, LayoutFile, LayoutMode, LayoutRules, ProfileKind};
