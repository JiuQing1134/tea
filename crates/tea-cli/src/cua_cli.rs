//! `te cua` — direct desktop control (windows, screenshots, keyboard/mouse) on
//! top of the `tea-cua` backend.
//!
//! This is a command-line interface for UI testing and automation: every
//! invocation is an explicit user command (no model consent flow involved).
//! Agents and scripts can drive another application's window with
//! `te cua key/click/type/screenshot` without going through the model tools.

use anyhow::Context;
use clap::{Args, Subcommand};
use std::path::PathBuf;
use tea_cua::{default_backend, AxNode, AxTree, KeyPress, MouseButton, TreeOpts};

#[derive(Args)]
pub struct CuaCli {
    #[command(subcommand)]
    pub cmd: CuaCmd,
    /// Print the result as JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum CuaCmd {
    /// List running applications that own a top-level window
    Apps,
    /// List top-level windows (optional: only windows of one app id)
    Windows {
        /// Filter by application id (exe path as shown by `te cua apps`)
        #[arg(long)]
        app: Option<String>,
    },
    /// Save a PNG screenshot of a window
    Screenshot {
        /// Window id from `te cua windows`
        window: String,
        /// Output PNG path (default: temp dir)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Print the UI Automation tree of a window
    Tree {
        window: String,
        /// Maximum number of elements to read
        #[arg(long, default_value_t = 200)]
        max_elements: usize,
        /// Maximum tree depth
        #[arg(long, default_value_t = 12)]
        max_depth: usize,
    },
    /// Click at a window-relative client coordinate
    Click {
        window: String,
        x: i32,
        y: i32,
        /// left | right | middle
        #[arg(long, default_value = "left")]
        button: String,
        /// Click count (1 = single, 2 = double)
        #[arg(long, default_value_t = 1)]
        count: u8,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Type text into a window
    Type {
        window: String,
        text: String,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Press a key or key combination, e.g. "ctrl+p", "esc", "ctrl+shift+f"
    Key {
        window: String,
        /// Key combination ("ctrl+p") or single key ("enter", "esc", "f5", "a")
        combo: String,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Scroll at a window-relative client coordinate
    Scroll {
        window: String,
        x: i32,
        y: i32,
        /// Wheel notches (positive = down)
        #[arg(long)]
        delta_y: i32,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Drag from one window-relative point to another
    Drag {
        window: String,
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        /// left | right | middle
        #[arg(long, default_value = "left")]
        button: String,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Move the mouse to a window-relative point
    Move {
        window: String,
        x: i32,
        y: i32,
        /// Deliver real system input via SendInput instead of window messages
        #[arg(long)]
        system: bool,
    },
    /// Restore (show) a window without activating it
    Show { window: String },
    /// Bring a window to the foreground
    Activate { window: String },
    /// Launch an executable path
    Launch { target: String },
}

fn parse_button(raw: &str) -> anyhow::Result<MouseButton> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "l" => Ok(MouseButton::Left),
        "right" | "r" => Ok(MouseButton::Right),
        "middle" | "m" => Ok(MouseButton::Middle),
        other => anyhow::bail!("unknown mouse button `{other}` (expected left | right | middle)"),
    }
}

fn print_tree_text(tree: &AxTree) {
    fn walk(node: &AxNode, depth: usize) {
        let indent = "  ".repeat(depth);
        let mut line = format!("{indent}- {} {} {}", node.element_id, node.role, node.name);
        if let Some(v) = &node.value {
            if !v.trim().is_empty() {
                line.push_str(&format!(" = {v:?}"));
            }
        }
        if !node.enabled {
            line.push_str(" (disabled)");
        }
        println!("{line}");
        for child in &node.children {
            walk(child, depth + 1);
        }
    }
    for root in &tree.roots {
        walk(root, 0);
    }
    if tree.truncated {
        println!("[... truncated: node/depth limit reached ...]");
    }
    if tree.unreadable {
        println!("[... some elements could not be read ...]");
    }
    println!("({} element(s))", tree.node_count);
}

pub fn run(a: CuaCli) -> anyhow::Result<i32> {
    let backend = default_backend();
    let json = a.json;
    match a.cmd {
        CuaCmd::Apps => {
            let apps = backend.list_apps().map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&apps)?);
            } else {
                for app in &apps {
                    println!("{}  {}  {}{}", app.id, app.name, app.exe_path, app.pid.map(|p| format!("  pid={p}")).unwrap_or_default());
                }
                println!("({} app(s))", apps.len());
            }
            Ok(0)
        }
        CuaCmd::Windows { app } => {
            let windows = match &app {
                Some(id) => backend.app_windows(id).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?,
                None => backend.list_windows().map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&windows)?);
            } else {
                for w in &windows {
                    println!(
                        "{}  {}  \"{}\"{}  [{}x{} at {},{}]{}",
                        w.window_id,
                        w.app_id,
                        w.title,
                        if w.class.is_empty() { String::new() } else { format!(" ({})", w.class) },
                        w.client_size[0],
                        w.client_size[1],
                        w.rect[0],
                        w.rect[1],
                        if w.minimized { "  minimized" } else { "" }
                    );
                }
                println!("({} window(s))", windows.len());
            }
            Ok(0)
        }
        CuaCmd::Screenshot { window, out } => {
            let shot = backend.screenshot(&window).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            let path = out.unwrap_or_else(|| {
                let safe: String = window.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
                std::env::temp_dir().join(format!("tea-cua-{safe}.png"))
            });
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(&path, &shot.png).with_context(|| format!("write screenshot {}", path.display()))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ok": true, "path": path.display().to_string(), "width": shot.width, "height": shot.height, "window": window})
                );
            } else {
                println!("{}  ({}x{})", path.display(), shot.width, shot.height);
            }
            Ok(0)
        }
        CuaCmd::Tree { window, max_elements, max_depth } => {
            let tree = backend.read_tree(&window, &TreeOpts { max_elements, max_depth }).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&tree)?);
            } else {
                print_tree_text(&tree);
            }
            Ok(0)
        }
        CuaCmd::Click { window, x, y, button, count, system } => {
            let button = parse_button(&button)?;
            backend.click(&window, Some(x), Some(y), None, button, count, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::json!({"ok": true, "action": "click", "window": window, "x": x, "y": y, "system": system}));
            } else {
                println!("ok: click {window} at ({x},{y})");
            }
            Ok(0)
        }
        CuaCmd::Type { window, text, system } => {
            backend.type_text(Some(&window), &text, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::json!({"ok": true, "action": "type", "window": window, "chars": text.chars().count(), "system": system}));
            } else {
                println!("ok: typed {} char(s) into {window}", text.chars().count());
            }
            Ok(0)
        }
        CuaCmd::Key { window, combo, system } => {
            let key = KeyPress::parse(&combo).map_err(|e| anyhow::anyhow!("invalid key combination `{combo}`: {e}"))?;
            backend.press_key(Some(&window), &key, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ok": true, "action": "key", "window": window, "key": key.key, "modifiers": key.modifiers.iter().map(|m| m.as_str()).collect::<Vec<_>>(), "system": system})
                );
            } else {
                println!("ok: pressed {combo} on {window}");
            }
            Ok(0)
        }
        CuaCmd::Scroll { window, x, y, delta_y, system } => {
            backend.scroll(&window, x, y, delta_y, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::json!({"ok": true, "action": "scroll", "window": window, "delta_y": delta_y, "system": system}));
            } else {
                println!("ok: scrolled {window} at ({x},{y}) by {delta_y}");
            }
            Ok(0)
        }
        CuaCmd::Drag { window, from_x, from_y, to_x, to_y, button, system } => {
            let button = parse_button(&button)?;
            backend.drag(&window, (from_x, from_y), (to_x, to_y), button, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ok": true, "action": "drag", "window": window, "from": [from_x, from_y], "to": [to_x, to_y], "system": system})
                );
            } else {
                println!("ok: dragged {window} ({from_x},{from_y}) -> ({to_x},{to_y})");
            }
            Ok(0)
        }
        CuaCmd::Move { window, x, y, system } => {
            backend.mouse_move(&window, x, y, system).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            println!("ok: moved pointer to ({x},{y}) on {window}");
            Ok(0)
        }
        CuaCmd::Show { window } => {
            backend.show(&window).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            println!("ok: show {window}");
            Ok(0)
        }
        CuaCmd::Activate { window } => {
            backend.activate(&window).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            println!("ok: activate {window}");
            Ok(0)
        }
        CuaCmd::Launch { target } => {
            let app = backend.launch(&target).map_err(|e| anyhow::anyhow!("{}: {}", e.code(), e))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&app)?);
            } else {
                println!("ok: launched {} ({})", app.name, app.id);
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Wrap {
        #[command(subcommand)]
        cmd: Top,
    }
    #[derive(Subcommand)]
    enum Top {
        Cua(CuaCli),
    }

    #[test]
    fn parses_cua_subcommands() {
        let w = Wrap::try_parse_from(["te", "cua", "key", "0x1234", "ctrl+p", "--json"]).unwrap();
        match w.cmd {
            Top::Cua(c) => {
                assert!(c.json);
                match c.cmd {
                    CuaCmd::Key { window, combo, system } => {
                        assert_eq!(window, "0x1234");
                        assert_eq!(combo, "ctrl+p");
                        assert!(!system);
                    }
                    _ => panic!("expected key"),
                }
            }
        }
        let w = Wrap::try_parse_from(["te", "cua", "click", "0x1", "10", "20", "--button", "right", "--count", "2"]).unwrap();
        match w.cmd {
            Top::Cua(c) => match c.cmd {
                CuaCmd::Click { x, y, button, count, .. } => {
                    assert_eq!((x, y, button.as_str(), count), (10, 20, "right", 2));
                }
                _ => panic!("expected click"),
            },
        }
        let w = Wrap::try_parse_from(["te", "cua", "screenshot", "0x2", "--out", "shot.png"]).unwrap();
        match w.cmd {
            Top::Cua(c) => match c.cmd {
                CuaCmd::Screenshot { out, .. } => assert_eq!(out.unwrap().to_string_lossy(), "shot.png"),
                _ => panic!("expected screenshot"),
            },
        }
    }

    #[test]
    fn parses_buttons() {
        assert_eq!(parse_button("left").unwrap(), MouseButton::Left);
        assert_eq!(parse_button("RIGHT").unwrap(), MouseButton::Right);
        assert_eq!(parse_button("middle").unwrap(), MouseButton::Middle);
        assert!(parse_button("side").is_err());
    }
}
