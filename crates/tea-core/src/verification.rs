//! What a turn changed, and the evidence that it still works. Project checks
//! and document checks have different scopes.
use crate::kernel::VerificationStatus as Status;
use crate::workspace_watch::ProgramChanges;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct TurnChanges {
    /// Files were edited, so the turn has to be verified.
    pub edited: bool,
    /// Steps since something changed.
    pub idle_steps: u32,
    /// Every edited path, for `deliverables/changed`.
    pub paths: BTreeSet<String>,
    /// First pre-image per path this turn. None denotes a newly created file.
    /// No entry means the old contents are unknown (e.g. a shell edit).
    pub originals: HashMap<String, Option<String>>,
    pub verification: Verification,
}

impl TurnChanges {
    pub fn edit(&mut self) {
        self.edited = true;
        self.idle_steps = 0;
    }

    /// Files from git are no edit, but older evidence does not cover them.
    pub fn program(&mut self, changes: &ProgramChanges) {
        self.idle_steps = 0;
        self.verification.project_changed();
        if !changes.from_git {
            self.edited = true;
            for (path, kind) in &changes.files {
                if self.paths.insert(path.clone()) && *kind == tea_tools::snapshot::ChangeKind::Created {
                    self.originals.insert(path.clone(), None);
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Verification {
    /// The project's own checks, configured or detected.
    project: Option<Status>,
    /// Commands that the model picked. They only count when the project has no
    /// checks of its own: `verify(commands=["true"])` always passes.
    chosen: Option<Status>,
    documents: HashMap<PathBuf, Status>,
}

impl Verification {
    pub fn project_changed(&mut self) {
        for status in [&mut self.project, &mut self.chosen] {
            if !matches!(status, Some(Status::Failed | Status::Denied)) {
                *status = None;
            }
        }
        // Even a previous "no plan" may be stale after adding a manifest.
        self.project.get_or_insert(Status::NotRun);
    }

    pub fn document_changed(&mut self, path: PathBuf) {
        self.documents.insert(path, Status::NotRun);
    }

    pub fn checked_document(&mut self, path: &Path, status: Status) {
        if let Some(entry) = self.documents.get_mut(path) {
            *entry = status;
        }
    }

    pub fn checked_project(&mut self, status: Status) {
        // Taking the checks away does not repair what they found.
        if status != Status::Skipped || !matches!(self.project, Some(Status::Failed | Status::Denied)) {
            self.project = Some(status);
        }
    }

    pub fn checked_by_choice(&mut self, status: Status) {
        self.chosen = Some(status);
    }

    pub fn needs_project_check(&self) -> bool {
        matches!(self.project, Some(Status::Failed | Status::Denied | Status::NotRun))
    }

    pub fn unchecked_document(&self) -> Option<&Path> {
        self.documents.iter().filter(|(_, status)| !status.passed()).map(|(path, _)| path.as_path()).min()
    }

    fn project_status(&self) -> Option<Status> {
        match (self.project, self.chosen) {
            (None | Some(Status::Skipped), Some(chosen)) => Some(chosen),
            (Some(Status::NotRun), Some(chosen)) if !chosen.passed() => Some(chosen),
            (project, _) => project,
        }
    }

    pub fn status(&self) -> Status {
        let project = self.project_status();
        let states = project.iter().chain(self.documents.values());
        for status in [Status::Failed, Status::Denied, Status::NotRun, Status::Skipped] {
            if states.clone().any(|s| *s == status) {
                return status;
            }
        }
        if project.is_none() && self.documents.is_empty() {
            Status::NotRun
        } else {
            Status::Passed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_is_scoped_to_the_latest_edits() {
        let mut checks = Verification::default();
        checks.checked_project(Status::Skipped);
        checks.project_changed();
        assert!(checks.needs_project_check());
        checks.checked_project(Status::Failed);
        checks.document_changed("first.xlsx".into());
        checks.document_changed("second.xlsx".into());
        checks.checked_document(Path::new("first.xlsx"), Status::Passed);
        assert_eq!(checks.status(), Status::Failed);
        checks.checked_project(Status::Passed);
        assert_eq!(checks.status(), Status::NotRun);
        checks.checked_document(Path::new("second.xlsx"), Status::Passed);
        assert_eq!(checks.status(), Status::Passed);
        checks.document_changed("first.xlsx".into());
        assert_eq!(checks.unchecked_document(), Some(Path::new("first.xlsx")));
        checks.checked_document(Path::new("first.xlsx"), Status::Failed);
        checks.checked_project(Status::Passed);
        assert_eq!(checks.status(), Status::Failed);
    }

    #[test]
    fn commands_picked_by_the_model_do_not_replace_the_project_checks() {
        let mut checks = Verification::default();
        checks.project_changed();
        checks.checked_by_choice(Status::Passed);
        assert_eq!(checks.status(), Status::NotRun);
        assert!(checks.needs_project_check());
        checks.checked_project(Status::Failed);
        checks.checked_by_choice(Status::Passed);
        assert_eq!(checks.status(), Status::Failed);
        checks.checked_project(Status::Passed);
        assert_eq!(checks.status(), Status::Passed);

        checks.project_changed();
        checks.checked_by_choice(Status::Failed);
        assert_eq!(checks.status(), Status::Failed);
        checks.checked_project(Status::Passed);
        assert_eq!(checks.status(), Status::Passed);
    }

    #[test]
    fn they_count_when_the_project_has_no_checks() {
        let mut checks = Verification::default();
        checks.project_changed();
        checks.checked_by_choice(Status::Failed);
        checks.checked_project(Status::Skipped);
        assert_eq!(checks.status(), Status::Failed);
        checks.checked_by_choice(Status::Passed);
        assert_eq!(checks.status(), Status::Passed);
        checks.project_changed();
        assert_eq!(checks.status(), Status::NotRun);
    }
}
