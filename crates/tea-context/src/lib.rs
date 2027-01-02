//! Tea context layer (M1):
//! - `tokens`: cheap token estimation + calibration from provider-reported usage
//! - `prompt`: cache-stable system prompt assembly (prefix ABI, §8.2)
//! - `compact`: evidence-preserving deterministic compaction (§13.5)
//! - `text_file`: text files in UTF-8 and in older encodings

mod code_page;
pub mod compact;
pub mod prompt;
mod seven_bit;
pub mod text_file;
pub mod tokens;

pub use compact::{compact, Checkpoint, CompactionResult, EvidenceRecord};
pub use prompt::{assemble_system, discover_memory, discover_rules, discover_skills, discover_skills_in, parse_skill_md, PromptInputs, PromptSegments};
pub use tokens::{estimate_messages_tokens, estimate_text_tokens, estimate_tool_specs_tokens, input_budget, TokenMeter};
