//! What a task has done, according to its event log.

use super::*;

/// The files that an event reports as changed.
fn changed_files(event: &Event) -> Vec<&str> {
    let files = match event.kind.as_str() {
        "file/changed" if event.data["scope_violation"] != true => std::slice::from_ref(&event.data),
        // Programs change files as well. Switching a branch is not the work of the task.
        "workspace/changed" if event.data["from_git"] != true => event.data["files"].as_array().map_or(&[][..], Vec::as_slice),
        _ => &[],
    };
    files.iter().filter_map(|file| file["path"].as_str()).filter(|path| !path.is_empty()).collect()
}

/// Build the verification report for a task from its append-only event log.
pub(crate) fn build_report(events: &[Event], outcome: &RunOutcome) -> TaskReport {
    let mut files: Vec<String> = Vec::new();
    for path in events.iter().flat_map(changed_files) {
        if !files.iter().any(|known| known == path) {
            files.push(path.to_string());
        }
    }
    if files.is_empty() {
        // Fallback: mutating tool calls (e.g. events predating file/changed).
        for e in events {
            if e.kind != "tool/call" {
                continue;
            }
            let name = e.data["name"].as_str().unwrap_or("");
            if matches!(name, "write" | "edit" | "apply_patch" | "revert" | "office_create" | "office_edit") {
                if let Some(p) = e.data["args"]["path"].as_str() {
                    if !p.is_empty() && !files.iter().any(|x| x == p) {
                        files.push(p.to_string());
                    }
                }
            }
        }
    }
    let mut verification: Vec<String> = Vec::new();
    let mut last_verify: Option<bool> = None;
    // Whether the files are still as they were when the checks passed.
    let mut verified = false;
    for e in events {
        if !changed_files(e).is_empty() {
            verified = false;
        }
        if e.kind == "turn/ended" {
            // The kernel has looked at every kind of evidence for the changes of this turn.
            match e.data["verified"].as_str() {
                Some("passed") => verified = true,
                Some("failed" | "missing") => verified = false,
                _ => {}
            }
        }
        if e.kind != "verify/result" {
            continue;
        }
        let passed = e.data["passed"].as_bool().unwrap_or(false);
        let kind = e.data["kind"].as_str().filter(|k| *k == "office_check").unwrap_or("verify");
        let result = if e.data["not_applicable"] == true {
            "NONE"
        } else if passed {
            "PASS"
        } else {
            "FAIL"
        };
        if result != "NONE" {
            last_verify = Some(passed);
            // Commands that the model picked prove nothing, and neither does one document.
            if kind == "verify" && e.data["project"] != false {
                verified = passed;
            }
        }
        let head: String = e.data["summary"].as_str().unwrap_or("").lines().next().unwrap_or("").chars().take(200).collect();
        let exit = e.data["exit_code"].as_i64().map(|c| format!(" exit_code={c}")).unwrap_or_default();
        verification.push(format!("{result} {kind}: {}{exit}", head.trim()));
    }
    let summary = match outcome {
        RunOutcome::Finished { text } => text.chars().take(MAX_SUMMARY_CHARS).collect(),
        _ => String::new(),
    };
    let mut risks: Vec<String> = Vec::new();
    if !files.is_empty() && !verified {
        risks.push("unverified: files changed without passing verify evidence".to_string());
    }
    if last_verify == Some(false) {
        risks.push("last verification failed".to_string());
    }
    if !matches!(outcome, RunOutcome::Finished { .. }) {
        risks.push("turn did not finish cleanly".to_string());
    }
    TaskReport { summary, files, verification, risks }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(events: &[(&str, serde_json::Value)]) -> TaskReport {
        let mut log = EventLog::new("ses_t");
        for (kind, data) in events {
            log.emit(*kind, data.clone());
        }
        build_report(log.events(), &RunOutcome::Finished { text: "done".into() })
    }

    #[test]
    fn build_report_handles_missing_verify_and_failed_verify() {
        let change = ("file/changed", json!({"path": "a.rs", "scope_violation": false}));
        let r = report(std::slice::from_ref(&change));
        assert_eq!(r.files, vec!["a.rs".to_string()]);
        assert!(r.verification.is_empty());
        assert!(r.risks.iter().any(|x| x.contains("unverified")));

        let failed = ("verify/result", json!({"passed": false, "summary": "cargo test failed", "exit_code": 101}));
        let r = report(&[change.clone(), failed.clone()]);
        assert_eq!(r.verification[0], "FAIL verify: cargo test failed exit_code=101");
        assert!(r.risks.iter().any(|x| x.contains("last verification failed")));
        assert!(r.risks.iter().any(|x| x.contains("unverified")));

        let passed = ("verify/result", json!({"passed": true, "summary": "ok\nmore", "exit_code": 0}));
        let r = report(&[change, failed, passed]);
        assert_eq!(r.verification.last().unwrap(), "PASS verify: ok exit_code=0");
        assert!(r.risks.is_empty(), "{:?}", r.risks);
    }

    #[test]
    fn files_changed_by_programs_are_part_of_the_work() {
        let r = report(&[
            ("workspace/changed", json!({"files": [{"path": "switched.rs", "change": "modified"}], "total": 1, "from_git": true})),
            (
                "workspace/changed",
                json!({"files": [{"path": "gen.rs", "change": "created"}, {"path": "a.rs", "change": "modified"}], "total": 2, "from_git": false}),
            ),
            ("file/changed", json!({"path": "a.rs", "scope_violation": false})),
        ]);
        assert_eq!(r.files, ["gen.rs", "a.rs"]);
        assert_eq!(r.risks.len(), 1, "{:?}", r.risks);
    }

    #[test]
    fn only_a_check_of_the_final_files_counts() {
        let change = ("file/changed", json!({"path": "a.rs"}));
        let pass = ("verify/result", json!({"passed": true}));
        let risky = |events: &[(&str, serde_json::Value)]| report(events).risks.iter().any(|risk| risk.contains("unverified"));
        assert!(!risky(&[change.clone(), pass.clone()]));
        assert!(risky(&[change.clone(), pass.clone(), change.clone()]), "edited again after the check");
        assert!(risky(&[change.clone(), ("verify/result", json!({"passed": true, "project": false}))]), "`verify` with commands of its own choice");
        assert!(risky(&[change.clone(), ("verify/result", json!({"passed": true, "kind": "office_check"}))]), "one document");
        assert!(risky(&[change.clone(), pass.clone(), ("turn/ended", json!({"verified": "failed"}))]), "the kernel knows better");
        assert!(!risky(&[change.clone(), ("turn/ended", json!({"verified": "missing"})), pass]), "checked in the next turn");

        // There is nothing to run in a folder of notes. That is no failure.
        let r = report(&[change, ("verify/result", json!({"passed": false, "not_applicable": true, "summary": "no verify plan"}))]);
        assert_eq!(r.verification, ["NONE verify: no verify plan"]);
        assert_eq!(r.risks.len(), 1, "{:?}", r.risks);
    }
}
