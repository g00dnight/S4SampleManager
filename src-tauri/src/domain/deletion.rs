use std::{fs, path::Path};

use super::{
    filesystem,
    models::{
        CollisionResolution, SourceDeletionStatus, TransferPlan, TransferPlanStatus,
        TransferProgress,
    },
    plan_store, planning, transfer,
};

pub fn execute_source_deletion(
    plans_directory: &Path,
    plan_id: &str,
    remove_empty_folders: bool,
    mut report_progress: impl FnMut(TransferProgress),
) -> Result<TransferPlan, String> {
    let mut plan = plan_store::load(plans_directory, plan_id)?;
    planning::validate_plan_mappings(&mut plan)?;
    if plan.status == TransferPlanStatus::Completed {
        return Ok(plan);
    }
    if !matches!(
        plan.status,
        TransferPlanStatus::ReadyForDeletion | TransferPlanStatus::DeletingSources
    ) {
        return Err(
            "Source deletion is available only after verified copies and project updates"
                .to_owned(),
        );
    }
    if plan
        .project_updates
        .iter()
        .any(|project| project.status != super::models::ProjectUpdateStatus::Updated)
    {
        return Err("Every affected project must be updated before source deletion".to_owned());
    }
    if let Err(error) =
        filesystem::validate_device_roots(plan.s4_root.as_path(), plan.usb_root.as_path())
    {
        return record_deletion_failure(
            plans_directory,
            &mut plan,
            "Source deletion could not start",
            error,
            &mut report_progress,
        );
    }

    if plan.status == TransferPlanStatus::ReadyForDeletion {
        if let Err(error) = transfer::verify_committed_copies(&plan) {
            plan.status = TransferPlanStatus::CopyFailed;
            plan.errors.push(format!(
                "Copy verification failed before source deletion: {error}"
            ));
            plan_store::save(plans_directory, &plan)?;
            report_progress(deletion_progress(&plan, "", 0, 0, Some(error)));
            return Ok(plan);
        }
    } else if let Err(error) = verify_all_destinations(&plan) {
        return record_deletion_failure(
            plans_directory,
            &mut plan,
            "Copied destination verification failed during deletion recovery",
            error,
            &mut report_progress,
        );
    }

    plan.status = TransferPlanStatus::DeletingSources;
    plan_store::save(plans_directory, &plan)?;
    let total_items = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .count();
    let mut completed_items = plan
        .files
        .iter()
        .filter(|file| file.deletion_status == SourceDeletionStatus::Deleted)
        .count();

    for index in 0..plan.files.len() {
        if plan.files[index].collision_resolution == Some(CollisionResolution::Skip)
            || plan.files[index].deletion_status == SourceDeletionStatus::NotEligible
        {
            continue;
        }

        let relative_source = plan.files[index].mapping.source.as_str().to_owned();
        let state = plan.files[index].deletion_status;
        if state == SourceDeletionStatus::Deleted {
            match transfer::source_path_if_present(&plan, index) {
                Ok(None) => {
                    if let Err(error) = transfer::verify_destination_copy(&plan, index) {
                        return fail_source(
                            plans_directory,
                            &mut plan,
                            index,
                            error,
                            completed_items,
                            total_items,
                            &mut report_progress,
                        );
                    }
                    continue;
                }
                Ok(Some(_)) => {
                    return fail_source(
                        plans_directory,
                        &mut plan,
                        index,
                        "A previously deleted source has reappeared; refusing to remove it again"
                            .to_owned(),
                        completed_items,
                        total_items,
                        &mut report_progress,
                    );
                }
                Err(error) => {
                    return fail_source(
                        plans_directory,
                        &mut plan,
                        index,
                        error,
                        completed_items,
                        total_items,
                        &mut report_progress,
                    );
                }
            }
        }
        let source_path = match transfer::source_path_if_present(&plan, index) {
            Ok(Some(path)) => Some(path),
            Ok(None) if state == SourceDeletionStatus::Deleting => {
                if let Err(error) = transfer::verify_destination_copy(&plan, index) {
                    return fail_source(
                        plans_directory,
                        &mut plan,
                        index,
                        error,
                        completed_items,
                        total_items,
                        &mut report_progress,
                    );
                }
                plan.files[index].deletion_status = SourceDeletionStatus::Deleted;
                plan.files[index].deletion_error = None;
                completed_items += 1;
                plan_store::save(plans_directory, &plan)?;
                report_progress(deletion_progress(
                    &plan,
                    &relative_source,
                    completed_items,
                    total_items,
                    None,
                ));
                continue;
            }
            Ok(None) => {
                return fail_source(
                    plans_directory,
                    &mut plan,
                    index,
                    "Source disappeared before deletion".to_owned(),
                    completed_items,
                    total_items,
                    &mut report_progress,
                );
            }
            Err(error) => {
                return fail_source(
                    plans_directory,
                    &mut plan,
                    index,
                    error,
                    completed_items,
                    total_items,
                    &mut report_progress,
                );
            }
        };

        let source_path = source_path.expect("source presence checked above");
        let verified_source = match transfer::verify_source_copy(&plan, index) {
            Ok(path) => path,
            Err(error) => {
                return fail_source(
                    plans_directory,
                    &mut plan,
                    index,
                    error,
                    completed_items,
                    total_items,
                    &mut report_progress,
                );
            }
        };
        if verified_source != source_path {
            return fail_source(
                plans_directory,
                &mut plan,
                index,
                "Source path changed during deletion validation".to_owned(),
                completed_items,
                total_items,
                &mut report_progress,
            );
        }

        plan.files[index].deletion_status = SourceDeletionStatus::Deleting;
        plan.files[index].deletion_error = None;
        plan_store::save(plans_directory, &plan)?;
        match fs::remove_file(&verified_source) {
            Ok(()) => {
                plan.files[index].deletion_status = SourceDeletionStatus::Deleted;
                plan.files[index].deletion_error = None;
                completed_items += 1;
                plan_store::save(plans_directory, &plan)?;
                report_progress(deletion_progress(
                    &plan,
                    &relative_source,
                    completed_items,
                    total_items,
                    None,
                ));
            }
            Err(error) => {
                return fail_source(
                    plans_directory,
                    &mut plan,
                    index,
                    format!(
                        "Cannot delete source {}: {error}",
                        verified_source.display()
                    ),
                    completed_items,
                    total_items,
                    &mut report_progress,
                );
            }
        }
    }

    if plan.files.iter().any(|file| {
        file.collision_resolution != Some(CollisionResolution::Skip)
            && file.deletion_status != SourceDeletionStatus::Deleted
    }) {
        return Err("Not all eligible sources were deleted".to_owned());
    }
    if remove_empty_folders {
        let deleted_sources: Vec<_> = plan
            .files
            .iter()
            .filter(|file| file.deletion_status == SourceDeletionStatus::Deleted)
            .map(|file| file.mapping.source.as_str().to_owned())
            .collect();
        let folder_result = filesystem::remove_empty_sample_directories(
            &plan.s4_root.as_path().join("SAMPLES"),
            &deleted_sources,
        )?;
        plan.deleted_empty_folders = folder_result.deleted_paths;
        plan.empty_folder_errors = folder_result
            .failed_paths
            .into_iter()
            .map(|(path, error)| format!("{path}: {error}"))
            .collect();
    }
    plan.status = TransferPlanStatus::Completed;
    plan_store::save(plans_directory, &plan)?;
    report_progress(deletion_progress(&plan, "", total_items, total_items, None));
    Ok(plan)
}

fn verify_all_destinations(plan: &TransferPlan) -> Result<(), String> {
    filesystem::validate_device_roots(plan.s4_root.as_path(), plan.usb_root.as_path())?;
    for (index, file) in plan.files.iter().enumerate() {
        if file.collision_resolution != Some(CollisionResolution::Skip) {
            transfer::verify_destination_copy(plan, index)?;
        }
    }
    Ok(())
}

fn fail_source(
    plans_directory: &Path,
    plan: &mut TransferPlan,
    index: usize,
    error: String,
    completed_items: usize,
    total_items: usize,
    report_progress: &mut impl FnMut(TransferProgress),
) -> Result<TransferPlan, String> {
    let source = plan.files[index].mapping.source.as_str().to_owned();
    plan.files[index].deletion_status = SourceDeletionStatus::Failed;
    plan.files[index].deletion_error = Some(error.clone());
    plan.status = TransferPlanStatus::DeletingSources;
    plan.errors
        .push(format!("Source deletion failed for {source}: {error}"));
    plan_store::save(plans_directory, plan)?;
    report_progress(deletion_progress(
        plan,
        &source,
        completed_items,
        total_items,
        Some(error),
    ));
    Ok(plan.clone())
}

fn record_deletion_failure(
    plans_directory: &Path,
    plan: &mut TransferPlan,
    prefix: &str,
    error: String,
    report_progress: &mut impl FnMut(TransferProgress),
) -> Result<TransferPlan, String> {
    plan.status = TransferPlanStatus::DeletingSources;
    plan.errors.push(format!("{prefix}: {error}"));
    plan_store::save(plans_directory, plan)?;
    report_progress(deletion_progress(plan, "", 0, 0, Some(error)));
    Ok(plan.clone())
}

fn deletion_progress(
    plan: &TransferPlan,
    current_item: &str,
    completed_items: usize,
    total_items: usize,
    error: Option<String>,
) -> TransferProgress {
    TransferProgress {
        plan_id: plan.id.clone(),
        stage: "deletion".to_owned(),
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
    use crate::domain::{planning, project_updates};

    fn ready_plan(s4: &Path, usb: &Path, plans: &Path) -> TransferPlan {
        fs::create_dir_all(s4.join("SAMPLES/Kit")).unwrap();
        fs::create_dir_all(s4.join("PROJECTS/Track.s4project")).unwrap();
        fs::write(s4.join("SAMPLES/Kit/kick.wav"), b"kick-data").unwrap();
        fs::write(
            s4.join("PROJECTS/Track.s4project/project.json"),
            r#"{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"}}"#,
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
        transfer::execute_copies(plans, &plan.id, |_| {}).unwrap();
        project_updates::execute_project_updates(plans, &plan.id, |_| {}).unwrap()
    }

    #[test]
    fn deletes_only_eligible_source_files() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let source = s4.path().join("SAMPLES/Kit/kick.wav");

        let completed = execute_source_deletion(plans.path(), &plan.id, true, |_| {}).unwrap();
        assert_eq!(completed.status, TransferPlanStatus::Completed);
        assert!(!source.exists());
        assert_eq!(
            fs::read(usb.path().join("Kit/kick.wav")).unwrap(),
            b"kick-data"
        );
        assert!(!s4.path().join("SAMPLES/Kit").exists());
        assert_eq!(completed.deleted_empty_folders, vec!["Kit"]);
    }

    #[test]
    fn recovery_recognizes_source_removed_before_plan_state_was_saved() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let mut plan = ready_plan(s4.path(), usb.path(), plans.path());
        let source = s4.path().join("SAMPLES/Kit/kick.wav");
        fs::remove_file(&source).unwrap();
        plan.status = TransferPlanStatus::DeletingSources;
        plan.files[0].deletion_status = SourceDeletionStatus::Deleting;
        plan_store::save(plans.path(), &plan).unwrap();

        let recovered = execute_source_deletion(plans.path(), &plan.id, false, |_| {}).unwrap();
        assert_eq!(recovered.status, TransferPlanStatus::Completed);
        assert_eq!(
            recovered.files[0].deletion_status,
            SourceDeletionStatus::Deleted
        );
        assert!(s4.path().join("SAMPLES/Kit").is_dir());
    }

    #[test]
    fn destination_checksum_failure_prevents_source_deletion() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        let plan = ready_plan(s4.path(), usb.path(), plans.path());
        let source = s4.path().join("SAMPLES/Kit/kick.wav");
        fs::write(usb.path().join("Kit/kick.wav"), b"tampered").unwrap();

        let failed = execute_source_deletion(plans.path(), &plan.id, true, |_| {}).unwrap();
        assert_ne!(failed.status, TransferPlanStatus::Completed);
        assert!(source.exists());
    }
}
