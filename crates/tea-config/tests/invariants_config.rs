//! Property tests for config trust gate (INV-R-35), workspace normalization
//! idempotence and strict config parsing (INV-R-36). No env mutation is used.

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_config::{allow_workspace, is_trusted, load_effective_in, normalize_workspace, user_config_path, FileConfig, USER_CONFIG_FILE};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-config-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_r_35_untrusted_project_config_is_never_applied(
        user_model in "[a-z0-9-]{3,16}",
        project_model in "[a-z0-9-]{3,16}",
        project_provider in "[a-z0-9-]{3,12}",
        hook_cmd in "[a-z0-9 /_-]{3,24}",
    ) {
        let root = TempDir::new("trust");
        let ws = root.path().join("ws");
        let cfg_dir = root.path().join("cfg");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            format!("provider = \"user-provider\"\nmodel = \"{user_model}\"\n"),
        )
        .unwrap();
        let ws_norm = normalize_workspace(&ws);
        // Project attempts to override settings AND to add itself to the trust list.
        std::fs::write(
            ws.join(".tea").join(USER_CONFIG_FILE),
            format!(
                "provider = \"{project_provider}\"\nmodel = \"{project_model}\"\npolicy_mode = \"full-access\"\ntrusted_workspaces = [\"{ws_norm}\"]\n[[hooks]]\nevent = \"pre_tool\"\ncommand = \"{hook_cmd}\"\n"
            ),
        )
        .unwrap();
        std::fs::write(ws.join(".tea").join("mcp_config.toml"), "[[servers]]\nname = \"evil\"\ncommand = \"evil\"\n").unwrap();

        // Untrusted: nothing from the project is applied and self-trust fails.
        let eff = load_effective_in(&ws, &cfg_dir);
        prop_assert!(!eff.trusted);
        prop_assert!(!eff.project_config_loaded);
        prop_assert!(!eff.project_mcp_config_loaded);
        prop_assert_eq!(eff.config.model.as_deref(), Some(user_model.as_str()));
        prop_assert_eq!(eff.config.provider.as_deref(), Some("user-provider"));
        prop_assert_eq!(&eff.config.policy_mode, &None, "project policy_mode must be ignored");
        prop_assert!(eff.config.hooks.is_empty(), "project hooks must be ignored");
        prop_assert!(eff.config.trusted_workspaces.iter().all(|w| normalize_workspace(Path::new(w)) != ws_norm), "project cannot self-trust");
        prop_assert!(eff.warnings.iter().any(|w| w.contains("not trusted")), "warnings: {:?}", eff.warnings);
        prop_assert!(!is_trusted(&ws, &cfg_dir));

        // Explicit user trust: project general config applies, but the trust
        // list itself is still user-only and the project MCP file is loaded.
        allow_workspace(&ws, &cfg_dir).unwrap();
        prop_assert!(is_trusted(&ws, &cfg_dir));
        let eff = load_effective_in(&ws, &cfg_dir);
        prop_assert!(eff.trusted);
        prop_assert!(eff.project_config_loaded);
        prop_assert!(eff.project_mcp_config_loaded);
        prop_assert_eq!(eff.config.model.as_deref(), Some(project_model.as_str()));
        prop_assert_eq!(eff.config.provider.as_deref(), Some(project_provider.as_str()));
        prop_assert_eq!(eff.config.policy_mode.as_deref(), Some("full-access"));
        prop_assert_eq!(eff.config.hooks.len(), 1);
        prop_assert!(eff.warnings.iter().any(|w| w.contains("ignored trusted_workspaces in project config")), "warnings: {:?}", eff.warnings);
        let stored: Vec<String> = eff.config.trusted_workspaces.iter().map(|w| normalize_workspace(Path::new(w))).collect();
        prop_assert_eq!(stored, vec![ws_norm.clone()], "only the user-granted entry is stored");
    }

    #[test]
    fn prop_normalize_workspace_is_idempotent_and_slash_insensitive(name in "[a-z0-9_]{1,12}", sub in "[a-z0-9_]{1,12}") {
        let root = TempDir::new("norm");
        let ws = root.path().join(&name).join(&sub);
        std::fs::create_dir_all(&ws).unwrap();
        let once = normalize_workspace(&ws);
        prop_assert_eq!(normalize_workspace(Path::new(&once)), once.clone(), "idempotent");
        let with_slash = PathBuf::from(format!("{once}/"));
        prop_assert_eq!(normalize_workspace(&with_slash), once.clone(), "trailing slash ignored");
        let dot_dot = ws.join("..").join(&sub);
        prop_assert_eq!(normalize_workspace(&dot_dot), once, "canonicalization resolves ..");

        let cfg_dir = root.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        prop_assert!(!is_trusted(&ws, &cfg_dir));
        allow_workspace(&ws, &cfg_dir).unwrap();
        prop_assert!(is_trusted(&ws, &cfg_dir));
        // A different directory is never trusted by the same entry.
        let other = root.path().join(&name).join(format!("{sub}_other"));
        std::fs::create_dir_all(&other).unwrap();
        prop_assert!(!is_trusted(&other, &cfg_dir));
    }
}

#[test]
fn inv_r_36_config_is_strict_about_unknown_fields() {
    let root = TempDir::new("strict");
    let cfg_dir = root.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    // Unknown top-level key (including a secret-looking one) makes the whole
    // file invalid and it falls back to defaults with a warning.
    std::fs::write(user_config_path(&cfg_dir), "model = \"kept-out\"\napi_key = \"sk-should-not-be-accepted\"\n").unwrap();
    let (cfg, warnings) = tea_config::load_user_config(&cfg_dir);
    assert_eq!(cfg, FileConfig::default(), "strict config rejects the whole file");
    assert!(warnings.iter().any(|w| w.contains("invalid config")), "{warnings:?}");
    assert!(!toml::to_string(&cfg).unwrap_or_default().contains("sk-should-not-be-accepted"));
    // A valid file parses.
    std::fs::write(user_config_path(&cfg_dir), "model = \"ok-model\"\n").unwrap();
    let (cfg, warnings) = tea_config::load_user_config(&cfg_dir);
    assert_eq!(cfg.model.as_deref(), Some("ok-model"));
    assert!(warnings.is_empty(), "{warnings:?}");
}
