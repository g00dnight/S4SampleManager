use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    filesystem,
    models::{
        CollisionResolution, FileCopyStatus, PlannedSample, S4DeviceRoot, SampleMapping,
        SampleRelativePath, SourceDeletionStatus, StorageFolderSegment, TransferPlan,
        TransferPlanStatus, UsbRelativeDestination, UsbRoot,
    },
    projects, samples,
};

static NEXT_PLAN_ID: AtomicU64 = AtomicU64::new(0);

pub fn create_transfer_plan(
    s4_path: &Path,
    usb_path: &Path,
    destination_folder: &str,
    selected_paths: &[String],
    internal_folder: &str,
    external_folder: &str,
) -> Result<TransferPlan, String> {
    filesystem::validate_transfer_roots(s4_path, usb_path)?;
    let s4_root = filesystem::validate_s4_root(s4_path)?;
    let usb_root = filesystem::validate_usb_root(usb_path)?;
    let destination_folder = validate_destination_folder(&usb_root, destination_folder)?;
    let internal_folder = StorageFolderSegment::new(internal_folder.to_owned())?;
    let external_folder = StorageFolderSegment::new(external_folder.to_owned())?;
    if internal_folder == external_folder {
        return Err("Internal and external logical storage folders must be different".to_owned());
    }
    let selected_files = samples::expand_selection(&s4_root, selected_paths)?;
    if selected_files.is_empty() {
        return Err("Select at least one sample file or folder".to_owned());
    }

    let mut files = Vec::with_capacity(selected_files.len());
    let mut destination_keys = HashSet::new();
    for (source, size_bytes) in selected_files {
        let destination_path = join_destination(&destination_folder, source.as_str());
        let destination = UsbRelativeDestination::new(destination_path)?;
        let mapping = SampleMapping::new(
            source,
            destination.clone(),
            &internal_folder,
            &external_folder,
        );
        let mut collision_reason = filesystem::destination_collision(&usb_root, &destination)?;
        let destination_key = destination.as_str().to_lowercase();
        if !destination_keys.insert(destination_key) {
            collision_reason = Some("Multiple selected files map to this destination".to_owned());
        }
        files.push(PlannedSample {
            mapping,
            requested_destination: destination,
            size_bytes,
            collision_reason,
            collision_resolution: None,
            copy_status: FileCopyStatus::Pending,
            sha256: None,
            error: None,
            deletion_status: SourceDeletionStatus::NotEligible,
            deletion_error: None,
        });
    }

    let mut plan = TransferPlan::draft(
        next_plan_id(),
        S4DeviceRoot::new(s4_root),
        UsbRoot::new(usb_root),
        internal_folder,
        external_folder,
    );
    plan.destination_folder = destination_folder;
    plan.files = files;
    refresh_impact(&mut plan)?;

    Ok(plan)
}

pub fn resolve_collision(
    plan: &mut TransferPlan,
    entry_index: usize,
    resolution: &str,
) -> Result<(), String> {
    if plan.status != TransferPlanStatus::Draft {
        return Err("Only draft plans can change collision decisions".to_owned());
    }
    let entry = plan
        .files
        .get(entry_index)
        .ok_or_else(|| "Collision entry does not exist".to_owned())?;
    if entry.collision_reason.is_none() {
        return Err("This file has no destination collision".to_owned());
    }

    let selected_resolution = match resolution {
        "skip" => CollisionResolution::Skip,
        "rename" => CollisionResolution::Rename,
        _ => return Err("Collision resolution must be skip or rename".to_owned()),
    };

    let new_mapping = if selected_resolution == CollisionResolution::Rename {
        let destination = find_renamed_destination(plan, entry_index)?;
        Some(SampleMapping::new(
            entry.mapping.source.clone(),
            destination,
            &plan.internal_storage_folder,
            &plan.external_storage_folder,
        ))
    } else {
        None
    };

    let entry = &mut plan.files[entry_index];
    if let Some(mapping) = new_mapping {
        entry.mapping = mapping;
    }
    entry.collision_resolution = Some(selected_resolution);
    entry.copy_status = if entry.collision_resolution == Some(CollisionResolution::Skip) {
        FileCopyStatus::Skipped
    } else {
        FileCopyStatus::Pending
    };
    entry.error = None;
    entry.sha256 = None;
    entry.deletion_status = SourceDeletionStatus::NotEligible;
    entry.deletion_error = None;
    refresh_impact(plan)
}

pub fn approve_transfer_plan(plan: &mut TransferPlan) -> Result<(), String> {
    if plan.status != TransferPlanStatus::Draft {
        return Err("Only draft transfer plans can be approved".to_owned());
    }
    if plan
        .files
        .iter()
        .any(|file| file.collision_reason.is_some() && file.collision_resolution.is_none())
    {
        return Err("Resolve every destination collision before approving this plan".to_owned());
    }

    validate_plan_mappings(plan)?;
    filesystem::validate_transfer_roots(plan.s4_root.as_path(), plan.usb_root.as_path())?;
    filesystem::validate_usb_destination_folder(plan.usb_root.as_path(), &plan.destination_folder)?;
    for file in plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
    {
        if let Some(reason) =
            filesystem::destination_collision(plan.usb_root.as_path(), &file.mapping.destination)?
        {
            return Err(format!("Destination changed since preview: {reason}"));
        }
    }

    let current_sources = samples::expand_selection(
        plan.s4_root.as_path(),
        &plan
            .files
            .iter()
            .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
            .map(|file| file.mapping.source.as_str().to_owned())
            .collect::<Vec<_>>(),
    )?;
    for file in plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
    {
        let source_size = current_sources
            .iter()
            .find(|(path, _)| path.as_str() == file.mapping.source.as_str())
            .map(|(_, size)| *size)
            .ok_or_else(|| {
                format!(
                    "Selected source disappeared: {}",
                    file.mapping.source.as_str()
                )
            })?;
        if source_size != file.size_bytes {
            return Err(format!(
                "Selected source changed since preview: {}",
                file.mapping.source.as_str()
            ));
        }
    }

    refresh_impact(plan)?;
    plan.status = TransferPlanStatus::Approved;
    Ok(())
}

pub fn validate_plan_mappings(plan: &mut TransferPlan) -> Result<(), String> {
    let internal_folder =
        StorageFolderSegment::new(plan.internal_storage_folder.as_str().to_owned())?;
    let external_folder =
        StorageFolderSegment::new(plan.external_storage_folder.as_str().to_owned())?;
    if internal_folder == external_folder {
        return Err("Internal and external logical storage folders must be different".to_owned());
    }
    plan.internal_storage_folder = internal_folder;
    plan.external_storage_folder = external_folder;
    let destination_folder = if plan.destination_folder.is_empty() {
        String::new()
    } else {
        SampleRelativePath::new(&plan.destination_folder)?
            .as_str()
            .to_owned()
    };
    if destination_folder != plan.destination_folder {
        return Err("Transfer-plan destination folder is not normalized".to_owned());
    }

    for file in &mut plan.files {
        if file.collision_reason.is_none() && file.collision_resolution.is_some() {
            return Err(
                "A collision resolution is stored for a file without a collision".to_owned(),
            );
        }
        let source = SampleRelativePath::new(file.mapping.source.as_str())?;
        let requested = UsbRelativeDestination::new(file.requested_destination.as_str())?;
        let expected_requested = join_destination(&plan.destination_folder, source.as_str());
        if requested.as_str() != expected_requested.as_str() {
            return Err(format!(
                "Requested destination does not match the plan for {}",
                source.as_str()
            ));
        }
        let destination = UsbRelativeDestination::new(file.mapping.destination.as_str())?;
        match file.collision_resolution {
            Some(CollisionResolution::Rename) => {
                if file.collision_reason.is_none()
                    || !is_valid_renamed_destination(requested.as_str(), destination.as_str())
                {
                    return Err(
                        "Renamed destination does not match its collision decision".to_owned()
                    );
                }
            }
            Some(CollisionResolution::Skip) | None => {
                if file.collision_resolution.is_none() && destination != requested {
                    return Err(format!(
                        "Destination does not match the plan for {}",
                        source.as_str()
                    ));
                }
            }
        }
        file.requested_destination = requested;
        file.mapping = SampleMapping::new(
            source,
            destination,
            &plan.internal_storage_folder,
            &plan.external_storage_folder,
        );
        file.copy_status = if file.collision_resolution == Some(CollisionResolution::Skip) {
            FileCopyStatus::Skipped
        } else if file.copy_status == FileCopyStatus::Skipped {
            FileCopyStatus::Pending
        } else {
            file.copy_status.clone()
        };
        file.deletion_status = if file.collision_resolution == Some(CollisionResolution::Skip)
            || !matches!(
                plan.status,
                TransferPlanStatus::ReadyForDeletion
                    | TransferPlanStatus::DeletingSources
                    | TransferPlanStatus::Completed
            ) {
            SourceDeletionStatus::NotEligible
        } else if file.deletion_status == SourceDeletionStatus::NotEligible {
            SourceDeletionStatus::Pending
        } else {
            file.deletion_status
        };
    }

    let active_references: HashMap<_, _> = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .map(|file| {
            (
                file.mapping.old_reference.as_str(),
                file.mapping.new_reference.as_str(),
            )
        })
        .collect();
    let mut project_paths = HashSet::new();
    for project in &plan.project_updates {
        let components: Vec<_> = project.project_relative_path.split('/').collect();
        if components.len() < 2
            || components.last() != Some(&"project.json")
            || !components[components.len() - 2].ends_with(".s4project")
            || components.iter().any(|component| {
                component.is_empty()
                    || *component == "."
                    || *component == ".."
                    || component.contains('\\')
                    || component.contains(':')
                    || component.chars().any(char::is_control)
            })
            || !project_paths.insert(project.project_relative_path.as_str())
        {
            return Err("Transfer plan contains an unsafe or duplicate project path".to_owned());
        }

        let mut replacement_paths = HashSet::new();
        for replacement in &project.replacements {
            if replacement.occurrences == 0
                || active_references
                    .get(replacement.old_path.as_str())
                    .copied()
                    != Some(replacement.new_path.as_str())
                || !replacement_paths.insert(replacement.old_path.as_str())
            {
                return Err("Transfer plan contains an invalid project path replacement".to_owned());
            }
        }
    }

    Ok(())
}

fn validate_destination_folder(
    usb_root: &Path,
    destination_folder: &str,
) -> Result<String, String> {
    if destination_folder.is_empty() {
        filesystem::validate_usb_destination_folder(usb_root, "")?;
        return Ok(String::new());
    }
    let normalized = SampleRelativePath::new(destination_folder)?;
    filesystem::validate_usb_destination_folder(usb_root, normalized.as_str())?;
    Ok(normalized.as_str().to_owned())
}

fn join_destination(destination_folder: &str, source: &str) -> String {
    if destination_folder.is_empty() {
        source.to_owned()
    } else {
        format!("{destination_folder}/{source}")
    }
}

fn is_valid_renamed_destination(requested: &str, destination: &str) -> bool {
    let (requested_parent, requested_name) = requested
        .rsplit_once('/')
        .map_or(("", requested), |(parent, name)| (parent, name));
    let (destination_parent, destination_name) = destination
        .rsplit_once('/')
        .map_or(("", destination), |(parent, name)| (parent, name));
    if requested_parent != destination_parent {
        return false;
    }

    let dot = requested_name.rfind('.').filter(|index| *index > 0);
    let (stem, extension) = match dot {
        Some(index) => (&requested_name[..index], &requested_name[index..]),
        None => (requested_name, ""),
    };
    let prefix = format!("{stem} (");
    let suffix = format!("){extension}");
    destination_name
        .strip_prefix(&prefix)
        .and_then(|remainder| remainder.strip_suffix(suffix.as_str()))
        .is_some_and(|number| {
            !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit())
        })
}

fn refresh_impact(plan: &mut TransferPlan) -> Result<(), String> {
    let active_mappings: Vec<_> = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .map(|file| file.mapping.clone())
        .collect();
    plan.total_bytes = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .fold(0_u64, |total, file| total.saturating_add(file.size_bytes));
    plan.project_updates = projects::scan_project_references(
        &plan.s4_root.as_path().join("PROJECTS"),
        &active_mappings,
    )?;
    Ok(())
}

fn find_renamed_destination(
    plan: &TransferPlan,
    entry_index: usize,
) -> Result<UsbRelativeDestination, String> {
    let entry = &plan.files[entry_index];
    if entry
        .collision_reason
        .as_deref()
        .is_some_and(|reason| reason.starts_with("Parent destination is not a folder"))
    {
        return Err(
            "The destination parent is not a folder; skip this file or choose another destination"
                .to_owned(),
        );
    }
    let requested = entry.requested_destination.as_str();
    let (parent, file_name) = requested
        .rsplit_once('/')
        .map_or(("", requested), |(parent, name)| (parent, name));
    let dot = file_name.rfind('.').filter(|index| *index > 0);
    let (stem, extension) = match dot {
        Some(index) => (&file_name[..index], &file_name[index..]),
        None => (file_name, ""),
    };

    for number in 1..=10_000 {
        let renamed_file = format!("{stem} ({number}){extension}");
        let candidate_path = if parent.is_empty() {
            renamed_file
        } else {
            format!("{parent}/{renamed_file}")
        };
        let candidate = UsbRelativeDestination::new(candidate_path)?;
        let candidate_key = candidate.as_str().to_lowercase();
        let used_by_another_entry = plan.files.iter().enumerate().any(|(index, other)| {
            index != entry_index
                && other.collision_resolution != Some(CollisionResolution::Skip)
                && other.mapping.destination.as_str().to_lowercase() == candidate_key
        });
        if !used_by_another_entry
            && filesystem::destination_collision(plan.usb_root.as_path(), &candidate)?.is_none()
        {
            return Ok(candidate);
        }
    }

    Err("Could not find a free renamed destination".to_owned())
}

fn next_plan_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_PLAN_ID.fetch_add(1, Ordering::Relaxed);
    format!("transfer-{timestamp}-{}-{sequence}", std::process::id())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::*;

    fn make_roots(s4: &Path, usb: &Path) {
        fs::create_dir_all(s4.join("SAMPLES/Kit")).unwrap();
        fs::create_dir_all(s4.join("PROJECTS/Track.s4project")).unwrap();
        fs::write(s4.join("SAMPLES/Kit/kick.wav"), b"kick-data").unwrap();
        fs::write(
            s4.join("PROJECTS/Track.s4project/project.json"),
            r#"{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"}}"#,
        )
        .unwrap();
        fs::create_dir_all(usb).unwrap();
    }

    fn make_plan(s4: &Path, usb: &Path) -> TransferPlan {
        create_transfer_plan(s4, usb, "", &["Kit".to_owned()], "02_USER", "03_USB_DRIVE").unwrap()
    }

    #[test]
    fn creates_exact_default_mapping_and_project_impact_preview() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());

        let plan = make_plan(s4.path(), usb.path());
        assert_eq!(plan.total_bytes, 9);
        assert_eq!(plan.files.len(), 1);
        assert_eq!(
            plan.files[0].mapping.new_reference,
            "/tmp/S-4/browser/SAMPLES/03_USB_DRIVE/Kit/kick.wav"
        );
        assert_eq!(plan.project_updates.len(), 1);
        assert_eq!(plan.project_updates[0].replacements[0].occurrences, 1);
    }

    #[test]
    fn requires_explicit_collision_resolution_and_can_rename_or_skip() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir_all(usb.path().join("Kit")).unwrap();
        fs::write(usb.path().join("Kit/kick.wav"), b"already here").unwrap();

        let mut plan = make_plan(s4.path(), usb.path());
        assert!(approve_transfer_plan(&mut plan).is_err());
        resolve_collision(&mut plan, 0, "rename").unwrap();
        assert_eq!(
            plan.files[0].mapping.destination.as_str(),
            "Kit/kick (1).wav"
        );
        assert!(plan.files[0]
            .mapping
            .new_reference
            .ends_with("/Kit/kick (1).wav"));
        approve_transfer_plan(&mut plan).unwrap();
        assert_eq!(plan.status, TransferPlanStatus::Approved);

        let mut skipped = make_plan(s4.path(), usb.path());
        resolve_collision(&mut skipped, 0, "skip").unwrap();
        assert_eq!(skipped.total_bytes, 0);
        assert!(skipped.project_updates.is_empty());
        approve_transfer_plan(&mut skipped).unwrap();
    }
}
