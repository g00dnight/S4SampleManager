use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use super::models::{
    CollisionResolution, FileCopyStatus, ProjectUpdateStatus, SourceDeletionStatus, TransferPlan,
    TransferPlanStatus, TransferPlanSummary,
};

pub fn save(plans_directory: &Path, plan: &TransferPlan) -> Result<(), String> {
    fs::create_dir_all(plans_directory)
        .map_err(|error| format!("Cannot create transfer-plan storage: {error}"))?;
    let path = plan_path(plans_directory, &plan.id)?;
    let contents = serde_json::to_vec_pretty(plan)
        .map_err(|error| format!("Cannot serialize transfer plan: {error}"))?;
    let mut temporary = NamedTempFile::new_in(plans_directory)
        .map_err(|error| format!("Cannot create temporary plan file: {error}"))?;
    temporary
        .write_all(&contents)
        .map_err(|error| format!("Cannot write temporary plan file: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Cannot sync temporary plan file: {error}"))?;
    temporary
        .persist(&path)
        .map_err(|error| format!("Cannot atomically persist transfer plan: {}", error.error))?;

    Ok(())
}

pub fn load(plans_directory: &Path, id: &str) -> Result<TransferPlan, String> {
    let path = plan_path(plans_directory, id)?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Cannot inspect transfer plan: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("Transfer plan must be a regular file".to_owned());
    }
    let contents =
        fs::read(&path).map_err(|error| format!("Cannot read transfer plan: {error}"))?;
    let plan: TransferPlan = serde_json::from_slice(&contents)
        .map_err(|error| format!("Transfer plan is invalid: {error}"))?;
    if plan.id != id || plan.schema_version != 1 {
        return Err("Transfer plan identity or schema version is invalid".to_owned());
    }
    Ok(plan)
}

pub fn remove(plans_directory: &Path, id: &str) -> Result<(), String> {
    let path = plan_path(plans_directory, id)?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Cannot inspect transfer plan: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("Transfer plan must be a regular file".to_owned());
    }
    fs::remove_file(path).map_err(|error| format!("Cannot remove transfer plan: {error}"))
}

pub fn list(plans_directory: &Path) -> Result<Vec<TransferPlanSummary>, String> {
    let entries = match fs::read_dir(plans_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Cannot list saved transfer plans: {error}")),
    };

    let mut summaries = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("Cannot read saved plan entry: {error}"))?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let id = match path.file_stem().and_then(|stem| stem.to_str()) {
            Some(id) => id.to_owned(),
            None => continue,
        };
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Cannot inspect saved plan {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            summaries.push(unavailable_summary(
                id,
                "Saved plan is not a regular file".to_owned(),
            ));
            continue;
        }
        match load(plans_directory, &id) {
            Ok(plan) => summaries.push(summary(&plan)),
            Err(error) => summaries.push(unavailable_summary(id, error)),
        }
    }
    summaries.sort_by(|left, right| {
        right
            .created_at_unix_ms
            .cmp(&left.created_at_unix_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(summaries)
}

fn summary(plan: &TransferPlan) -> TransferPlanSummary {
    let file_count = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .count();
    let committed_file_count = plan
        .files
        .iter()
        .filter(|file| file.copy_status == FileCopyStatus::Committed)
        .count();
    let failed_step_count = plan
        .files
        .iter()
        .filter(|file| {
            file.copy_status == FileCopyStatus::Failed
                || file.deletion_status == SourceDeletionStatus::Failed
        })
        .count()
        + plan
            .project_updates
            .iter()
            .filter(|project| project.status == ProjectUpdateStatus::Failed)
            .count()
        + plan.errors.len();
    let mut backup_paths: Vec<_> = plan
        .project_updates
        .iter()
        .filter_map(|project| project.backup_path.clone())
        .collect();
    backup_paths.sort();
    backup_paths.dedup();

    TransferPlanSummary {
        id: plan.id.clone(),
        status: Some(plan.status),
        created_at_unix_ms: Some(plan.created_at_unix_ms),
        s4_root: Some(plan.s4_root.as_path().display().to_string()),
        usb_root: Some(plan.usb_root.as_path().display().to_string()),
        internal_storage_folder: Some(plan.internal_storage_folder.as_str().to_owned()),
        external_storage_folder: Some(plan.external_storage_folder.as_str().to_owned()),
        total_bytes: plan.total_bytes,
        file_count,
        committed_file_count,
        failed_step_count,
        affected_project_count: plan.project_updates.len(),
        backup_paths,
        errors: plan.errors.clone(),
        load_error: None,
    }
}

fn unavailable_summary(id: String, error: String) -> TransferPlanSummary {
    TransferPlanSummary {
        id,
        status: None,
        created_at_unix_ms: None,
        s4_root: None,
        usb_root: None,
        internal_storage_folder: None,
        external_storage_folder: None,
        total_bytes: 0,
        file_count: 0,
        committed_file_count: 0,
        failed_step_count: 1,
        affected_project_count: 0,
        backup_paths: Vec::new(),
        errors: vec![error.clone()],
        load_error: Some(error),
    }
}

fn plan_path(plans_directory: &Path, id: &str) -> Result<PathBuf, String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("Transfer plan ID is invalid".to_owned());
    }
    Ok(plans_directory.join(format!("{id}.json")))
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::domain::{S4DeviceRoot, StorageFolderSegment, UsbRoot};

    #[test]
    fn persists_and_reopens_a_versioned_plan() {
        let directory = tempdir().unwrap();
        let plan = TransferPlan::draft_with_defaults(
            "transfer-test-1".to_owned(),
            S4DeviceRoot::new(PathBuf::from("/s4")),
            UsbRoot::new(PathBuf::from("/usb")),
        );

        save(directory.path(), &plan).unwrap();
        let reopened = load(directory.path(), &plan.id).unwrap();
        assert_eq!(reopened, plan);
        assert_eq!(
            reopened.internal_storage_folder,
            StorageFolderSegment::default_internal()
        );
    }

    #[test]
    fn rejects_plan_ids_that_could_escape_the_storage_folder() {
        let directory = tempdir().unwrap();
        assert!(load(directory.path(), "../outside").is_err());
    }

    #[test]
    fn removes_only_the_plan_record_and_retains_project_backups() {
        let directory = tempdir().unwrap();
        let plan = TransferPlan::draft_with_defaults(
            "transfer-remove".to_owned(),
            S4DeviceRoot::new(PathBuf::from("/s4")),
            UsbRoot::new(PathBuf::from("/usb")),
        );
        save(directory.path(), &plan).unwrap();
        let backup = directory
            .path()
            .join("backups")
            .join(&plan.id)
            .join("Track.s4project/project.json");
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(&backup, b"original project").unwrap();

        remove(directory.path(), &plan.id).unwrap();

        assert!(load(directory.path(), &plan.id).is_err());
        assert_eq!(fs::read(backup).unwrap(), b"original project");
    }

    #[test]
    fn refuses_to_remove_a_non_regular_plan_record() {
        let directory = tempdir().unwrap();
        fs::create_dir(directory.path().join("transfer-directory.json")).unwrap();

        assert!(remove(directory.path(), "transfer-directory").is_err());
        assert!(directory.path().join("transfer-directory.json").is_dir());
    }

    #[test]
    fn lists_saved_plans_newest_first_and_skips_temporary_files() {
        let directory = tempdir().unwrap();
        let older = TransferPlan::draft_with_defaults(
            "transfer-old".to_owned(),
            S4DeviceRoot::new(PathBuf::from("/s4")),
            UsbRoot::new(PathBuf::from("/usb")),
        );
        let newer = TransferPlan::draft_with_defaults(
            "transfer-new".to_owned(),
            S4DeviceRoot::new(PathBuf::from("/s4")),
            UsbRoot::new(PathBuf::from("/usb")),
        );
        save(directory.path(), &older).unwrap();
        save(directory.path(), &newer).unwrap();

        let plans = list(directory.path()).unwrap();
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].status, Some(TransferPlanStatus::Draft));
        assert!(plans.iter().any(|plan| plan.id == "transfer-old"));
    }
}
