//! How agents litter a project: files all over the place and names that do not
//! say what they hold.

mod common;

use common::Project;
use tea_layout::{append_entry, check_created, check_new_path, LayoutMode, LayoutRules, LedgerEntry};

/// A new file, the rule that stops it, and the path to use instead if one
/// follows from the project.
type Case = (&'static str, &'static str, Option<&'static str>);

fn expect(kind: &str, files: &[&str], cases: &[Case]) {
    let project = Project::new(files);
    let mut wrong = Vec::new();
    for (path, rule, suggestion) in cases {
        match project.check(path) {
            Some(v) if v.rule == *rule && v.suggestion.as_deref() == *suggestion => {}
            Some(v) => wrong.push(format!("{path}: expected [{rule}] {suggestion:?}, got [{}] {:?}: {}", v.rule, v.suggestion, v.message)),
            None => wrong.push(format!("{path}: expected [{rule}] {suggestion:?}, but it passed")),
        }
    }
    assert!(wrong.is_empty(), "[{kind}] {} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn rust() {
    expect(
        "rust",
        &["Cargo.toml", "src/main.rs", "src/parser.rs", "src/json_reader.rs", "src/token_kind.rs", "tests/cli.rs", "docs/guide.md", "scripts/release.sh"],
        &[
            // All over the place.
            ("helper.rs", "root-file", Some("src/helper.rs")),
            ("JsonWriter.rs", "root-file", Some("src/json_writer.rs")),
            ("parser_test.rs", "root-file", Some("tests/parser_test.rs")),
            ("SUMMARY.md", "root-file", Some("docs/SUMMARY.md")),
            ("IMPLEMENTATION_NOTES.md", "root-file", Some("docs/IMPLEMENTATION_NOTES.md")),
            ("修复报告.md", "root-file", Some("docs/修复报告.md")),
            ("check_links.sh", "root-file", Some("scripts/check_links.sh")),
            ("check_links.py", "root-file", Some("scripts/check_links.py")),
            ("samples.csv", "root-file", Some("data/samples.csv")),
            ("diagram.png", "root-file", Some("assets/diagram.png")),
            ("formatting/table.rs", "root-dir", Some("src/formatting/table.rs")),
            ("utils/table.rs", "root-dir", Some("src/utils/table.rs")),
            ("test/lexer.rs", "duplicate-dir", Some("tests/lexer.rs")),
            ("doc/usage.md", "duplicate-dir", Some("docs/usage.md")),
            ("documentation/api/usage.md", "duplicate-dir", Some("docs/api/usage.md")),
            ("script/deploy.sh", "duplicate-dir", Some("scripts/deploy.sh")),
            // Names that say nothing.
            ("src/untitled.rs", "junk", None),
            ("src/foo.rs", "junk", None),
            ("src/a.rs", "junk", None),
            ("src/new.rs", "junk", None),
            ("src/temp.rs", "junk", None),
            ("src/test1.rs", "junk", None),
            ("src/utils2.rs", "junk", None),
            ("tests/test2.rs", "junk", None),
            ("docs/1.md", "junk", None),
            ("docs/新建文本文档.txt", "junk", None),
            ("new_folder/parser.rs", "junk", None),
            // Copies of a file instead of a change to it.
            ("src/parser2.rs", "copy", None),
            ("src/parser_new.rs", "copy", None),
            ("src/parser_v2.rs", "copy", None),
            ("src/parser_final.rs", "copy", None),
            ("src/parser_backup.rs", "copy", None),
            ("src/parser copy.rs", "copy", None),
            ("src/parser (1).rs", "copy", None),
            ("src/parser - 副本.rs", "copy", None),
            ("docs/guide_updated.md", "copy", None),
            // Throw-away files.
            ("debug_parser.py", "scratch", Some(".tea/scratch/debug_parser.py")),
            ("tmp_check.py", "scratch", Some(".tea/scratch/tmp_check.py")),
            ("build.log", "scratch", Some(".tea/scratch/build.log")),
            ("output.txt", "scratch", Some(".tea/scratch/output.txt")),
            ("test_results.json", "scratch", Some(".tea/scratch/test_results.json")),
            ("src/parser.rs.bak", "scratch", Some(".tea/scratch/parser.rs.bak")),
            // Another style than its neighbours have.
            ("src/JsonWriter.rs", "naming", Some("src/json_writer.rs")),
            ("src/json-writer.rs", "naming", Some("src/json_writer.rs")),
            ("src/json writer.rs", "naming", Some("src/json_writer.rs")),
            ("src/TokenKinds/mod.rs", "naming", Some("src/token_kinds/mod.rs")),
            // No Windows machine could check this out.
            ("src/nul.rs", "naming", None),
        ],
    );
}

#[test]
fn python() {
    expect(
        "python",
        &[
            "pyproject.toml",
            "shop/__init__.py",
            "shop/core.py",
            "shop/data_loader.py",
            "shop/helpers/__init__.py",
            "shop/helpers/text.py",
            "tests/test_core.py",
            "scripts/release.py",
        ],
        &[
            ("utils.py", "root-file", Some("shop/utils.py")),
            ("UserStore.py", "root-file", Some("shop/user_store.py")),
            ("test_loader.py", "root-file", Some("tests/test_loader.py")),
            ("check_db.py", "root-file", Some("scripts/check_db.py")),
            ("fix_imports.py", "root-file", Some("scripts/fix_imports.py")),
            ("report.md", "root-file", Some("docs/report.md")),
            ("models/user.py", "root-dir", Some("shop/models/user.py")),
            ("shop/test_loader.py", "location", Some("tests/test_loader.py")),
            ("shop/helper/date.py", "duplicate-dir", Some("shop/helpers/date.py")),
            ("shop/utils/date.py", "duplicate-dir", Some("shop/helpers/date.py")),
            ("shop/core_old.py", "copy", None),
            ("shop/script1.py", "junk", None),
            ("try_api.py", "scratch", Some(".tea/scratch/try_api.py")),
            ("shop/DataWriter.py", "naming", Some("shop/data_writer.py")),
            ("shop/data-writer.py", "naming", Some("shop/data_writer.py")),
            ("shop/order-items/models.py", "naming", Some("shop/order_items/models.py")),
            // pytest would never run these.
            ("tests/LoaderTest.py", "naming", Some("tests/test_loader.py")),
            ("tests/loader_tests.py", "naming", Some("tests/test_loader.py")),
        ],
    );
}

#[test]
fn javascript() {
    expect(
        "javascript",
        &[
            "package.json",
            "src/index.ts",
            "src/components/UserCard.tsx",
            "src/components/NavBar.tsx",
            "src/components/LoginForm.tsx",
            "src/utils/format-date.ts",
            "src/utils/parse-url.ts",
            "src/utils/merge-props.ts",
        ],
        &[
            ("helpers.ts", "root-file", Some("src/helpers.ts")),
            ("cart.test.ts", "root-file", Some("tests/cart.test.ts")),
            ("SETUP_GUIDE.md", "root-file", Some("docs/SETUP_GUIDE.md")),
            ("components/Footer.tsx", "root-dir", Some("src/components/Footer.tsx")),
            ("services/api.ts", "root-dir", Some("src/services/api.ts")),
            ("src/component/Footer.tsx", "duplicate-dir", Some("src/components/Footer.tsx")),
            ("src/util/deep-merge.ts", "duplicate-dir", Some("src/utils/deep-merge.ts")),
            ("src/components/user-menu.tsx", "naming", Some("src/components/UserMenu.tsx")),
            ("src/utils/deepMerge.ts", "naming", Some("src/utils/deep-merge.ts")),
            ("src/index2.ts", "copy", None),
            ("src/index_new.ts", "copy", None),
            ("src/components/UserCardNew.tsx", "copy", None),
            ("src/components/UserCard.old.tsx", "copy", None),
        ],
    );
}

#[test]
fn other_languages() {
    expect(
        "java",
        &["pom.xml", "src/main/java/com/acme/App.java", "src/main/java/com/acme/UserService.java"],
        &[
            ("src/main/java/com/acme/cartService.java", "naming", Some("src/main/java/com/acme/CartService.java")),
            ("src/main/java/com/acme/UserServiceNew.java", "copy", None),
        ],
    );
    expect("go", &["go.mod", "main.go", "store.go"], &[("test_store.go", "naming", Some("store_test.go")), ("store_new.go", "copy", None)]);
    // Two packages: the project does not tell which one is meant.
    expect("django", &["manage.py", "requirements.txt", "site/__init__.py", "shop/__init__.py"], &[("prices.py", "root-file", None)]);
}

/// A new project gets its folders from the first file on.
#[test]
fn a_project_without_folders() {
    expect("new rust", &["Cargo.toml"], &[("parser.rs", "root-file", Some("src/parser.rs")), ("notes.md", "root-file", Some("docs/notes.md"))]);
    expect("new node", &["package.json", "index.js"], &[("db.js", "root-file", Some("src/db.js")), ("cart.test.js", "root-file", Some("tests/cart.test.js"))]);
    expect("new python", &["requirements.txt", "app.py"], &[("models.py", "root-file", Some("src/models.py"))]);
}

/// A package inside of a workspace has a top level of its own.
#[test]
fn packages_of_a_workspace() {
    expect(
        "workspace",
        &["Cargo.toml", "docs/guide.md", "crates/core/Cargo.toml", "crates/core/src/lib.rs", "web/package.json", "web/src/index.ts"],
        &[
            ("crates/core/helper.rs", "root-file", Some("crates/core/src/helper.rs")),
            ("crates/core/parser_test.rs", "root-file", Some("crates/core/tests/parser_test.rs")),
            ("crates/core/SUMMARY.md", "root-file", Some("docs/SUMMARY.md")),
            ("crates/core/utils/table.rs", "root-dir", Some("crates/core/src/utils/table.rs")),
            ("crates/core/src/new.rs", "junk", None),
            ("web/helpers.ts", "root-file", Some("web/src/helpers.ts")),
            ("web/components/Footer.tsx", "root-dir", Some("web/src/components/Footer.tsx")),
            ("web/check_api.js", "root-file", Some("scripts/check_api.js")),
            ("web/output.txt", "scratch", Some(".tea/scratch/output.txt")),
        ],
    );
}

/// Without a project around it, only the name of a file matters.
#[test]
fn a_folder_that_is_no_project() {
    expect(
        "plain",
        &["app.js", "main.py"],
        &[
            ("untitled.txt", "junk", None),
            ("新建文本文档.txt", "junk", None),
            ("未命名.md", "junk", None),
            ("1.py", "junk", None),
            ("x.js", "junk", None),
            ("test1.py", "junk", None),
            ("script2.js", "junk", None),
            ("foo.md", "junk", None),
            ("new.md", "junk", None),
            ("app (1).js", "copy", None),
            ("app - Copy.js", "copy", None),
            ("main_final.py", "copy", None),
            ("main2.py", "junk", None),
            ("测试1.py", "junk", None),
            ("未命名 (2).md", "junk", None),
            ("my script.py", "naming", Some("my_script.py")),
            ("notes.tmp", "scratch", Some(".tea/scratch/notes.tmp")),
            ("temp_script.py", "scratch", Some(".tea/scratch/temp_script.py")),
            ("quick_check.js", "scratch", Some(".tea/scratch/quick_check.js")),
        ],
    );
}

/// What the agent has made itself is no habit of the user. But a small program
/// that it has kept in one folder should stay together.
#[test]
fn files_of_the_agent() {
    let agent_project = |files: &[&str]| {
        let project = Project::new(files);
        for path in files {
            let entry: LedgerEntry = serde_json::from_value(serde_json::json!({"path": path, "action": "created"})).unwrap();
            append_entry(&project.root, &entry).unwrap();
        }
        project
    };
    let small = agent_project(&["requirements.txt", "main.py", "board.py", "snake.py"]);
    assert_eq!(small.check("score.py"), None);
    let start = agent_project(&["requirements.txt", "main.py", "board.py"]);
    assert_eq!(start.check("score.py").unwrap().suggestion.as_deref(), Some("src/score.py"));
    let reports = agent_project(&["Cargo.toml", "PLAN_A.md", "PLAN_B.md", "PLAN_C.md"]);
    assert_eq!(reports.check("PLAN_D.md").unwrap().suggestion.as_deref(), Some("docs/PLAN_D.md"));
}

/// Commands create files without asking, so those are checked afterwards.
#[test]
fn files_that_are_already_there() {
    let project = Project::new(&[
        "Cargo.toml",
        "src/main.rs",
        "src/parser.rs",
        "docs/guide.md",
        // What the commands have made:
        "helper.rs",
        "src/parser_new.rs",
        "src/lexer.rs",
        "doc/usage.md",
        "misc/one.rs",
        "new_folder/a.txt",
        "tmp/x.txt",
        "data/prices.csv",
        "crates/core/src/lib.rs",
        "target/debug/a.rs",
        "node_modules/a/1.js",
    ]);
    let rule = |path| check_created(&project.rules(), &project.root, path).map(|v| (v.rule, v.path, v.suggestion));
    let found = |rule: &str, path: &str, suggestion: Option<&str>| Some((rule.to_string(), path.to_string(), suggestion.map(str::to_string)));
    assert_eq!(rule("helper.rs"), found("root-file", "helper.rs", Some("src/helper.rs")));
    assert_eq!(rule("src/parser_new.rs"), found("copy", "src/parser_new.rs", None));
    assert_eq!(rule("doc"), found("duplicate-dir", "doc/", None));
    assert_eq!(rule("misc"), found("root-dir", "misc/", None));
    assert_eq!(rule("new_folder"), found("junk", "new_folder/", None));
    assert_eq!(rule("tmp"), found("scratch", "tmp/", None));
    for path in ["", "src/lexer.rs", "src", "data", "crates", "target", "node_modules", ".tea"] {
        assert_eq!(rule(path), None, "{path}");
    }
}

/// The rules with this text in a trusted `.tea/layout.toml`.
fn configured(project: &Project, layout: &str) -> LayoutRules {
    LayoutRules::build(&project.root, Some(toml::from_str(layout).unwrap()), None, None, false)
}

#[test]
fn a_layout_file_decides_about_folders_and_exceptions() {
    let project = Project::new(&["Cargo.toml", "source/lib.rs", "docs/guide.md"]);
    let rules = configured(
        &project,
        "[dirs]\nsrc = \"source\"\ntests = \"checks\"\n[allow]\nroot_files = [\"NOTES.md\"]\nroot_dirs = [\"doc\"]\n[ignore]\npaths = [\"legacy/**\"]\n",
    );
    let check = |path| check_new_path(&rules, &project.root, path);
    assert_eq!(check("parser.rs").unwrap().suggestion.as_deref(), Some("source/parser.rs"));
    assert_eq!(check("parser_test.rs").unwrap().suggestion.as_deref(), Some("checks/parser_test.rs"));
    for path in ["NOTES.md", "doc/usage.md", "legacy/Foo 1.rs"] {
        assert_eq!(check(path), None, "{path}");
    }
}

/// A mistake in the file used to switch all of it off without a word.
#[test]
fn a_layout_file_that_is_not_in_use_says_why() {
    let project = Project::new(&["Cargo.toml", ".tea/layout.toml"]);
    let config = project.root.parent().unwrap().join("config");
    let load = |text: &str| {
        std::fs::write(project.root.join(".tea/layout.toml"), text).unwrap();
        let rules = LayoutRules::resolve_for_in(&project.root, &config);
        (rules.mode, rules.problem.unwrap_or_default())
    };
    let (mode, problem) = load("mode = \"off\"\n");
    assert!(mode == LayoutMode::Enforce && problem.contains("te trust allow"), "{problem}");

    tea_config::allow_workspace(&project.root, &config).unwrap();
    assert_eq!(load("mode = \"off\"\n"), (LayoutMode::Off, String::new()));
    let (mode, problem) = load("mode = \"off\"\n[allow]\nroot_file = [\"NOTES.md\"]\n");
    assert!(mode == LayoutMode::Enforce && problem.contains("line 3: unknown field `root_file`"), "{problem}");
    let (_, problem) = load("mode = \"never\"\n");
    assert!(problem.contains("unknown layout mode `never`"), "{problem}");
}

#[test]
fn the_rules_are_enforced_unless_someone_says_otherwise() {
    let project = Project::new(&["Cargo.toml"]);
    assert_eq!(project.rules().mode, LayoutMode::Enforce);
    assert_eq!(configured(&project, "mode = \"warn\"").mode, LayoutMode::Warn);
}
