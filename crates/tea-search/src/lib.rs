//! Tea's session full-text search engine: a persistent, incremental,
//! pure-Rust index over session event logs (`events.jsonl`) with ranking,
//! snippets, char-offset highlight spans, streaming results and a linear scan
//! fallback. No C dependencies and no SQLite.
//!
//! # Quick start
//!
//! ```no_run
//! use tea_search::{default_index_dir, SearchRequest, SessionSearch, SessionSource};
//! use std::path::Path;
//!
//! # fn demo(tea_home: &Path, workspace: &Path, sessions: Vec<SessionSource>) -> Result<(), tea_search::SearchError> {
//! let index_dir = default_index_dir(tea_home, workspace);
//! let engine = SessionSearch::open(index_dir)?;
//! let stats = engine.sync(&sessions)?;
//! eprintln!("indexed {} docs", stats.docs_total);
//!
//! let mut req = SearchRequest::new("cache prefix");
//! req.include_within = true;
//! engine.search(&req, &sessions, &mut |frame| {
//!     println!("{frame:?}");
//! })?;
//! # Ok(())
//! # }
//! ```
//!
//! # Design
//!
//! - **Index**: `manifest.json` plus one append-only segment file per session
//!   (`seg-<safe_session_id>.bin`). Segments hold CRC-32-checked frames of
//!   docs metadata and postings; doc text is never stored in the index and is
//!   re-read from the session's event log to verify candidates and build
//!   snippets.
//! - **Terms**: whole words (`w:`), char bigrams (`b:`) and char trigrams
//!   (`t:`), see [`text_terms`] / [`token_terms`].
//! - **Search**: candidate docs from postings (multi-token = AND), exact
//!   case-insensitive verification, then scoring: `field_weight * (1 +
//!   coverage)` plus phrase, whole-word, proximity and recency bonuses.
//! - **Fallback**: [`scan_search`] runs the same scoring/snippet code directly
//!   over event logs; [`SessionSearch::search`] falls back to it for
//!   single-char queries when the selected sources are not already indexed
//!   and fresh, or when the index cannot be synced/read. A source whose last
//!   line lacks a newline is scanned individually to include valid JSON tails.
//! - **Sync**: single-writer; `sync` is incremental (byte cursor) and rebuilds
//!   a session from scratch when its file shrinks, moves or is rewritten at
//!   the same length with a different modification time.
//!
//! # Offsets
//!
//! Every offset in this crate is a **char (Unicode scalar value) offset**,
//! never bytes and never UTF-16 units. `snippet_start` indexes the doc text;
//! [`Span`]s in [`SessionHit`] / [`WithinHit`] are relative to the snippet
//! string (which may start with an `…` ellipsis).

mod crc32;
mod events;
mod extract;
mod hash;
mod index;
mod manifest;
mod output;
mod scan;
mod scoring;
mod segment;
mod timeutil;
mod tokenize;
mod types;

pub use extract::{extract_docs, Doc, DOC_MAX_CHARS, TITLE_MAX_CHARS};
pub use index::{default_index_dir, SessionSearch, MAX_CANDIDATE_DOCS};
pub use scan::scan_search;
pub use scoring::SNIPPET_MAX_CHARS;
pub use tokenize::{query_tokens, text_terms, token_terms, TermOccurrence, MAX_TERM_CHARS};
pub use types::*;
