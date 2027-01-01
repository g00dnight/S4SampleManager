use std::{
    collections::HashMap,
    fs::{self, Metadata},
    io::Write,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use super::{
    filesystem,
    models::{
        CollisionResolution, ProjectUpdatePreview, ProjectUpdateStatus, TransferPlan,
        TransferPlanStatus, TransferProgress,
    },
    plan_store, planning, projects, transfer,
};

pub fn execute_project_updates(
    plans_directory: &Path,
    plan_id: &str,
    mut report_progress: impl FnMut(TransferProgress),
) -> Result<TransferPlan, String> {
    let mut plan = plan_store::load(plans_directory, plan_id)?;
    planning::validate_plan_mappings(&mut plan)?;
    if plan.status == TransferPlanStatus::ReadyForDeletion {
        return Ok(plan);
    }
    if !matches!(
        plan.status,
        TransferPlanStatus::CopiesVerified
            | TransferPlanStatus::ProjectUpdateFailed
            | TransferPlanStatus::UpdatingProjects
    ) {
        return Err("All sample copies must verify before project updates can run".to_owned());
    }

    if let Err(error) = transfer::verify_committed_copies(&plan) {
        plan.status = TransferPlanStatus::CopyFailed;
        plan.errors.push(format!(
            "Copy verification failed before project update: {error}"
        ));
        plan_store::save(plans_directory, &plan)?;
        report_progress(project_progress(
            &plan,
            "",
            0,
            plan.project_updates.len(),
            Some(error),
        ));
        return Ok(plan);
    }

    if plan.status == TransferPlanStatus::CopiesVerified {
        let mappings = active_mappings(&plan);
        let current_preview =
            projects::scan_project_references(&plan.s4_root.as_path().join("PROJECTS"), &mappings);
        match current_preview {
            Ok(current) if previews_match(&plan.project_updates, &current) => {}
            Ok(_) => {
                fail_project_stage(
                    &mut plan,
                    "Project references changed after plan approval; rebuild the review before updating".to_owned(),
                );
                plan_store::save(plans_directory, &plan)?;
                return Ok(plan);
            }
            Err(error) => {
                fail_project_stage(&mut plan, error);
                plan_store::save(plans_directory, &plan)?;
                return Ok(plan);
            }
        }
    }

    plan.status = TransferPlanStatus::UpdatingProjects;
    plan_store::save(plans_directory, &plan)?;
    let total_items = plan.project_updates.len();
    let mut completed_items = 0;

    for index in 0..plan.project_updates.len() {
        let project_path = plan.project_updates[index].project_relative_path.clone();
        plan.project_updates[index].status = ProjectUpdateStatus::Updating;
        plan.project_updates[index].error = None;
        plan_store::save(plans_directory, &plan)?;
        report_progress(project_progress(
            &plan,
            &project_path,
            completed_items,
            total_items,
            None,
        ));

        match update_project_file(plans_directory, &plan, index) {
            Ok(backup_path) => {
                plan.project_updates[index].status = ProjectUpdateStatus::Updated;
                plan.project_updates[index].backup_path = Some(backup_path);
                plan.project_updates[index].error = None;
                completed_items += 1;
                plan_store::save(plans_directory, &plan)?;
                report_progress(project_progress(
                    &plan,
                    &project_path,
                    completed_items,
                    total_items,
                    None,
                ));
            }
            Err(error) => {
                plan.project_updates[index].status = ProjectUpdateStatus::Failed;
                plan.project_updates[index].error = Some(error.clone());
                fail_project_stage(
                    &mut plan,
                    format!("Project update failed for {project_path}: {error}"),
                );
                plan_store::save(plans_directory, &plan)?;
                report_progress(project_progress(
                    &plan,
                    &project_path,
                    completed_items,
                    total_items,
                    Some(error),
                ));
                return Ok(plan);
            }
        }
    }

    for file in &mut plan.files {
        file.deletion_status = if file.collision_resolution == Some(CollisionResolution::Skip) {
            super::models::SourceDeletionStatus::NotEligible
        } else {
            super::models::SourceDeletionStatus::Pending
        };
        file.deletion_error = None;
    }
    plan.status = TransferPlanStatus::ReadyForDeletion;
    plan_store::save(plans_directory, &plan)?;
    report_progress(project_progress(&plan, "", total_items, total_items, None));
    Ok(plan)
}

fn update_project_file(
    plans_directory: &Path,
    plan: &TransferPlan,
    index: usize,
) -> Result<String, String> {
    let project = &plan.project_updates[index];
    let project_path = safe_project_path(plan.s4_root.as_path(), &project.project_relative_path)?;
    let metadata = fs::symlink_metadata(&project_path)
        .map_err(|error| format!("Cannot inspect project JSON: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("Project JSON must be a regular file".to_owned());
    }
    let backup_path =
        project_backup_path(plans_directory, &plan.id, &project.project_relative_path)?;
    let replacements: HashMap<_, _> = project
        .replacements
        .iter()
        .map(|replacement| (replacement.old_path.clone(), replacement.new_path.clone()))
        .collect();
    let current_contents =
        fs::read(&project_path).map_err(|error| format!("Cannot read project JSON: {error}"))?;

    let updated_contents = if let Some(backup_contents) = read_backup_if_present(&backup_path)? {
        let (updated, counts) =
            projects::rewrite_library_sample_paths(&backup_contents, &replacements)?;
        validate_reference_counts(&counts, plan, project)?;
        if current_contents == updated {
            return Ok(backup_path.display().to_string());
        }
        if current_contents != backup_contents {
            return Err(
                "Project changed after its backup was created; leaving it untouched".to_owned(),
            );
        }
        updated
    } else {
        let (updated, counts) =
            projects::rewrite_library_sample_paths(&current_contents, &replacements)?;
        validate_reference_counts(&counts, plan, project)?;
        create_backup(&backup_path, &current_contents, &metadata)?;
        updated
    };

    atomic_replace(&project_path, &updated_contents, &metadata)?;
    let committed_contents = fs::read(&project_path)
        .map_err(|error| format!("Cannot verify rewritten project JSON: {error}"))?;
    if committed_contents != updated_contents {
        return Err("Atomic project replacement did not preserve the expected contents".to_owned());
    }

    Ok(backup_path.display().to_string())
}

fn safe_project_path(s4_root: &Path, relative_path: &str) -> Result<PathBuf, String> {
    let project_root = fs::canonicalize(s4_root.join("PROJECTS"))
        .map_err(|error| format!("Cannot resolve PROJECTS folder: {error}"))?;
    let components: Vec<_> = relative_path.split('/').collect();
    if components.is_empty()
        || components.iter().any(|component| {
            component.is_empty()
                || *component == "."
                || *component == ".."
                || component.contains('\\')
                || component.contains(':')
                || component.chars().any(char::is_control)
        })
    {
        return Err("Project-relative path is unsafe".to_owned());
    }

    let mut current = project_root.clone();
    for (index, component) in components.iter().enumerate() {
        current.push(*component);
        let metadata = fs::symlink_metadata(&current).map_err(|error| {
            format!("Cannot access project path {}: {error}", current.display())
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Project path contains a symbolic link: {}",
                current.display()
            ));
        }
        if index + 1 < components.len() && !metadata.is_dir() {
            return Err(format!(
                "Project path parent is not a folder: {}",
                current.display()
            ));
        }
        if index + 1 == components.len() && !metadata.is_file() {
            return Err(format!("Project JSON is not a file: {}", current.display()));
        }
    }

    let canonical = fs::canonicalize(&current)
        .map_err(|error| format!("Cannot resolve project JSON: {error}"))?;
    if !canonical.starts_with(&project_root) {
        return Err("Project JSON resolves outside PROJECTS".to_owned());
    }
    Ok(canonical)
}

fn project_backup_path(
    plans_directory: &Path,
    plan_id: &str,
    project_relative_path: &str,
) -> Result<PathBuf, String> {
    if plan_id.is_empty()
        || !plan_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("Transfer plan ID is unsafe for a backup filename".to_owned());
    }
    let components: Vec<_> = project_relative_path.split('/').collect();
    if components.is_empty()
        || components.iter().any(|component| {
            component.is_empty()
                || *component == "."
                || *component == ".."
                || component.contains('\\')
                || component.contains(':')
                || component.chars().any(char::is_control)
        })
    {
        return Err("Project-relative backup path is unsafe".to_owned());
    }

    let mut directory = plans_directory.to_path_buf();
    ensure_directory(&directory)?;
    directory.push("backups");
    ensure_directory(&directory)?;
    directory.push(plan_id);
    ensure_directory(&directory)?;
    for component in &components[..components.len() - 1] {
        directory.push(component);
        ensure_directory(&directory)?;
    }
    Ok(directory.join(components[components.len() - 1]))
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(format!(
            "Project backup folder is not a regular directory: {}",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(path)
            .map_err(|error| format!("Cannot create project backup folder: {error}")),
        Err(error) => Err(format!("Cannot inspect project backup folder: {error}")),
    }
}

fn read_backup_if_present(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err("Project backup path is not a regular file".to_owned())
        }
        Ok(_) => fs::read(path)
            .map(Some)
            .map_err(|error| format!("Cannot read project backup: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Cannot inspect project backup: {error}")),
    }
}

fn create_backup(path: &Path, contents: &[u8], metadata: &Metadata) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Project backup has no parent folder".to_owned())?;
    let mut temporary = NamedTempFile::new_in(parent)
        .map_err(|error| format!("Cannot create temporary project backup: {error}"))?;
    temporary
        .write_all(contents)
        .map_err(|error| format!("Cannot write project backup: {error}"))?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|error| format!("Cannot preserve project backup permissions: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Cannot sync project backup: {error}"))?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| format!("Cannot atomically create project backup: {}", error.error))?;
    Ok(())
}

fn atomic_replace(path: &Path, contents: &[u8], metadata: &Metadata) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Project JSON has no parent folder".to_owned())?;
    let mut temporary = NamedTempFile::new_in(parent)
        .map_err(|error| format!("Cannot create temporary project JSON: {error}"))?;
    temporary
        .write_all(contents)
        .map_err(|error| format!("Cannot write temporary project JSON: {error}"))?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|error| format!("Cannot preserve project JSON permissions: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Cannot sync temporary project JSON: {error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("Cannot atomically replace project JSON: {}", error.error))?;
    Ok(())
}

fn validate_reference_counts(
    counts: &std::collections::BTreeMap<String, usize>,
    plan: &TransferPlan,
    project: &ProjectUpdatePreview,
) -> Result<(), String> {
    let expected: HashMap<_, _> = project
        .replacements
        .iter()
        .map(|replacement| (replacement.old_path.clone(), replacement.occurrences))
        .collect();
    for file in plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
    {
        let path = file.mapping.old_reference.as_str();
        let expected_count = expected.get(path).copied().unwrap_or(0);
        let actual_count = counts.get(path).copied().unwrap_or(0);
        if actual_count != expected_count {
            return Err(format!("Project reference count changed for {path}"));
        }
    }
    for replacement in &project.replacements {
        let actual_count = counts.get(&replacement.old_path).copied().unwrap_or(0);
        if actual_count != replacement.occurrences {
            return Err(format!(
                "Project reference count changed for {}",
                replacement.old_path
            ));
        }
    }
    Ok(())
}

fn active_mappings(plan: &TransferPlan) -> Vec<super::models::SampleMapping> {
    plan.files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .map(|file| file.mapping.clone())
        .collect()
}

fn previews_match(expected: &[ProjectUpdatePreview], actual: &[ProjectUpdatePreview]) -> bool {
    expected.len() == actual.len()
        && expected
            .iter()
            .zip(actual)
            .all(|(expected_project, actual_project)| {
                expected_project.project_relative_path == actual_project.project_relative_path
                    && expected_project.replacements == actual_project.replacements
            })
}

fn fail_project_stage(plan: &mut TransferPlan, error: String) {
    plan.status = TransferPlanStatus::ProjectUpdateFailed;
    plan.errors.push(error);
}

fn project_progress(
    plan: &TransferPlan,
    current_item: &str,
    completed_items: usize,
    total_items: usize,
    error: Option<String>,
) -> TransferProgress {
    TransferProgress {
        plan_id: plan.id.clone(),
        stage: "projects".to_owned(),
        current_item: current_item.to_owned(),
        completed_items,
        total_items,
        error,
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::*;
    use crate::domain::{planning, transfer};

    fn ready_plan(s4: &Path, usb: &Path, plans: &Path) -> TransferPlan {
        fs::create_dir_all(s4.join("SAMPLES/Kit")).unwrap();
        fs::create_dir_all(s4.join("PROJECTS/Track.s4project")).unwrap();
        fs::write(s4.join("SAMPLES/Kit/kick.wav"), b"kick-data").unwrap();
        let project_json = s4.join("PROJECTS/Track.s4project/project.json");
        fs::write(
            &project_json,
            br#"{
  "disc": { "library_sample_path": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav" },
  "material": { "poly": { "voices": [{ "sample_path": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav" }, [{ "sample_path": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav" }]] } },
  "outside": { "sample_path": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav" },
  "label": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"
}"#,
        )
        .unwrap();
        fs::create_dir_all(usb).unwrap();

        let mut plan = planning::create_transfer_plan(
            s4,
            usb,
            "",
            &["Kit".to_owned()],
            "02_USER",
            "03_USB_DRIVE",
        )
        .unwrap();
        planning::approve_transfer_plan(&mut plan).unwrap();
        plan_store::save(plans, &plan).unwrap();
        transfer::execute_copies(plans, &plan.id, |_| {}).unwrap()
    }

    #[test]
    fn updates_only_sample_path_values_and_creates_original_backup() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        assert_eq!(plan.project_updates[0].replacements[0].occurrences, 3);

        let completed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        let project_path = s4.path().join("PROJECTS/Track.s4project/project.json");
        let backup_path =
            PathBuf::from(completed.project_updates[0].backup_path.as_deref().unwrap());
        assert_eq!(
            backup_path,
            plans
                .path()
                .join("backups")
                .join(&plan.id)
                .join("Track.s4project/project.json")
        );
        assert!(!backup_path.starts_with(s4.path()));
        let updated = fs::read_to_string(&project_path).unwrap();
        let backup = fs::read_to_string(&backup_path).unwrap();
        assert_eq!(completed.status, TransferPlanStatus::ReadyForDeletion);
        assert_eq!(
            completed.project_updates[0].status,
            ProjectUpdateStatus::Updated
        );
        assert_eq!(updated.matches("/03_USB_DRIVE/Kit/kick.wav").count(), 3);
        assert!(updated.contains("\"label\": \"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav\""));
        assert!(updated.contains(
            "\"outside\": { \"sample_path\": \"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav\" }"
        ));
        assert!(backup.contains("/02_USER/Kit/kick.wav"));

        let reopened = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(reopened.status, TransferPlanStatus::ReadyForDeletion);
    }

    #[test]
    fn keeps_backups_for_same_named_project_files_in_distinct_local_folders() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        fs::create_dir_all(s4.path().join("SAMPLES/Kit")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/kick.wav"), b"kick-data").unwrap();
        let project_contents =
            br#"{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"}}"#;
        for project in ["First.s4project", "Second.s4project"] {
            let project_directory = s4.path().join("PROJECTS").join(project);
            fs::create_dir_all(&project_directory).unwrap();
            fs::write(project_directory.join("project.json"), project_contents).unwrap();
        }
        fs::create_dir_all(usb.path()).unwrap();

        let mut plan = planning::create_transfer_plan(
            s4.path(),
            usb.path(),
            "",
            &["Kit".to_owned()],
            "02_USER",
            "03_USB_DRIVE",
        )
        .unwrap();
        assert_eq!(plan.project_updates.len(), 2);
        planning::approve_transfer_plan(&mut plan).unwrap();
        plan_store::save(plans.path(), &plan).unwrap();
        transfer::execute_copies(plans.path(), &plan.id, |_| {}).unwrap();

        let completed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();

        let backup_paths: Vec<_> = completed
            .project_updates
            .iter()
            .map(|project| PathBuf::from(project.backup_path.as_deref().unwrap()))
            .collect();
        assert_eq!(backup_paths.len(), 2);
        assert!(backup_paths.contains(
            &plans
                .path()
                .join("backups")
                .join(&plan.id)
                .join("First.s4project/project.json")
        ));
        assert!(backup_paths.contains(
            &plans
                .path()
                .join("backups")
                .join(&plan.id)
                .join("Second.s4project/project.json")
        ));
        assert_ne!(backup_paths[0], backup_paths[1]);
        for backup_path in backup_paths {
            assert_eq!(fs::read(backup_path).unwrap(), project_contents);
        }
    }

    #[test]
    fn failed_project_stage_never_discards_verified_samples() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let source = s4.path().join("SAMPLES/Kit/kick.wav");
        let copied = usb.path().join("Kit/kick.wav");
        fs::write(
            s4.path().join("PROJECTS/Track.s4project/project.json"),
            b"broken project json",
        )
        .unwrap();

        let failed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(failed.status, TransferPlanStatus::ProjectUpdateFailed);
        assert!(source.exists());
        assert_eq!(fs::read(copied).unwrap(), b"kick-data");
    }

    #[test]
    fn checksum_failure_blocks_project_updates_and_preserves_the_internal_reference() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let project_path = s4.path().join("PROJECTS/Track.s4project/project.json");
        fs::write(usb.path().join("Kit/kick.wav"), b"corrupted").unwrap();

        let failed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(failed.status, TransferPlanStatus::CopyFailed);
        assert!(fs::read_to_string(project_path)
            .unwrap()
            .contains("/02_USER/Kit/kick.wav"));
        assert!(s4.path().join("SAMPLES/Kit/kick.wav").exists());
    }

    #[test]
    fn interrupted_project_commit_is_recognized_from_its_backup() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let completed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        let mut interrupted = plan_store::load(plans.path(), &plan.id).unwrap();
        interrupted.status = TransferPlanStatus::UpdatingProjects;
        interrupted.project_updates[0].status = ProjectUpdateStatus::Updating;
        plan_store::save(plans.path(), &interrupted).unwrap();

        let recovered = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(completed.status, TransferPlanStatus::ReadyForDeletion);
        assert_eq!(recovered.status, TransferPlanStatus::ReadyForDeletion);
        assert_eq!(
            recovered.project_updates[0].status,
            ProjectUpdateStatus::Updated
        );
    }

    #[test]
    fn conflicting_backup_blocks_atomic_project_replacement() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let project_path = s4.path().join("PROJECTS/Track.s4project/project.json");
        let original = fs::read(&project_path).unwrap();
        let backup_path = project_backup_path(
            plans.path(),
            &plan.id,
            &plan.project_updates[0].project_relative_path,
        )
        .unwrap();
        fs::write(&backup_path, b"unrelated backup data").unwrap();

        let failed = execute_project_updates(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(failed.status, TransferPlanStatus::ProjectUpdateFailed);
        assert_eq!(fs::read(project_path).unwrap(), original);
        assert!(s4.path().join("SAMPLES/Kit/kick.wav").exists());
    }
}
