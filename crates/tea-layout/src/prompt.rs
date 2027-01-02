//! The system-prompt section that tells the model where things go.

use crate::rules::{LayoutMode, LayoutRules, ProfileKind};

fn test_name(profile: ProfileKind) -> &'static str {
    match profile {
        ProfileKind::Rust => "<name>_test.rs",
        ProfileKind::Python => "test_<name>.py",
        ProfileKind::Js => "<name>.test.ts",
        ProfileKind::Go => "<name>_test.go",
        ProfileKind::C => "<name>_test.c",
        ProfileKind::Cpp => "<name>_test.cpp",
    }
}

/// Render the "Workspace layout convention" section; empty when the mode is
/// `off`. It depends only on the rules, so the prompt prefix stays cacheable.
pub fn render_prompt(rules: &LayoutRules, mode: LayoutMode) -> String {
    let heading = match mode {
        LayoutMode::Off => return String::new(),
        LayoutMode::Warn => "advisory",
        LayoutMode::Enforce => "enforced",
        LayoutMode::Fix => "automatic fixes",
    };
    let profiles: Vec<&str> = rules.profiles.iter().map(|p| p.label()).collect();
    let profiles = if profiles.is_empty() { "generic".to_string() } else { profiles.join(" + ") };
    let dirs = &rules.dirs;
    let source = if rules.source_unknown { "the source folder of the package it belongs to".to_string() } else { format!("`{}/`", dirs.src) };
    let mut lines = vec![format!("## Workspace layout convention ({heading})"), String::new()];
    if rules.lenient() {
        lines.push(format!("- Once this grows into a project: code in {source}, tests in `{}/`, documents in `{}/`.", dirs.tests, dirs.docs));
    } else {
        let tests: Vec<String> = rules.profiles.iter().map(|p| format!("`{}`", test_name(*p))).collect();
        let tests = if tests.is_empty() { String::new() } else { format!(" (named like {})", tests.join(", ")) };
        lines.extend([
            format!("Detected language profile: {profiles}."),
            format!("- Source code: {source}. Tests: `{}/`{tests}.", dirs.tests),
            format!("- Documents: `{}/`. Scripts: `{}/`. Assets: `{}/`.", dirs.docs, dirs.scripts, dirs.assets),
            "- Only entry points, configuration and well-known documents (README, LICENSE, CHANGELOG) go at the top level.".to_string(),
            "- Do not start a second folder for a purpose that has one.".to_string(),
        ]);
    }
    lines.extend([
        "- Look for an existing file and change it before creating one; no copies such as `parser_new.rs` or `parser2.rs`.".to_string(),
        "- Name a file after what it holds, in the style of its neighbours.".to_string(),
        format!("- Temporary files and one-off scripts go in `{}/`.", rules.scratch_dir),
        "- Write no summary or report files unless the user asks for them.".to_string(),
    ]);
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_is_stable_and_names_the_real_folders() {
        let root = std::env::temp_dir().join(format!("tea_layout_prompt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(std::fs::create_dir_all(root.join("doc")).is_ok() && std::fs::create_dir_all(root.join("spec")).is_ok());
        let plain = LayoutRules::build(&root, None, None, None, false);
        assert!(!render_prompt(&plain, LayoutMode::Enforce).contains("Detected language"));
        assert!(std::fs::write(root.join("Cargo.toml"), "").is_ok());
        let rules = LayoutRules::build(&root, None, None, None, false);
        let text = render_prompt(&rules, LayoutMode::Enforce);
        assert_eq!(text, render_prompt(&rules, LayoutMode::Enforce));
        for part in ["convention (enforced)", "Detected language profile: rust.", "`src/`", "`spec/`", "`doc/`", ".tea/scratch/"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains(&root.display().to_string()), "{text}");
        assert_eq!(render_prompt(&rules, LayoutMode::Off), "");
        let _ = std::fs::remove_dir_all(&root);
    }
}
