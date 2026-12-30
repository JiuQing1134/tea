//! `tea-audit-plugin` binary: JSON-over-stdin/stdout entry point for the
//! `tea-audit` plugin (see `protocol.rs`). This crate is standalone — Tea does
//! not compile it; it is built and installed on demand when the user installs
//! the plugin (Settings → Plugins → Security audit plugin).

mod protocol;

use serde_json::json;
use std::io::Read;

fn main() {
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        println!("{}", json!({"error": format!("read stdin: {e}")}));
        std::process::exit(2);
    }
    let request: serde_json::Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(e) => {
            println!("{}", json!({"error": format!("invalid request JSON: {e}")}));
            std::process::exit(2);
        }
    };
    let mut llm = protocol::TeLlm::from_request(&request);
    match protocol::handle(&request, &mut llm) {
        Ok(v) => println!("{}", v),
        Err(e) => {
            println!("{}", json!({"error": e}));
            std::process::exit(2);
        }
    }
}
