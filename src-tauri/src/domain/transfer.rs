use std::{
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::{
    filesystem,
    models::{
        CollisionResolution, FileCopyStatus, TransferPlan, TransferPlanStatus, TransferProgress,
        UsbRelativeDestination,
    },
    plan_store, planning,
};

const COPY_BUFFER_SIZE: usize = 64 * 1024;

pub fn execute_copies(
    plans_directory: &Path,
    plan_id: &str,
    mut report_progress: impl FnMut(TransferProgress),
) -> Result<TransferPlan, String> {
    let mut plan = plan_store::load(plans_directory, plan_id)?;
    planning::validate_plan_mappings(&mut plan)?;
    if plan.status == TransferPlanStatus::CopiesVerified {
        return Ok(plan);
    }
    if !matches!(
        plan.status,
        TransferPlanStatus::Approved | TransferPlanStatus::CopyFailed | TransferPlanStatus::Copying
    ) {
        return Err("The transfer plan is not ready for copy execution".to_owned());
    }

    if let Err(error) =
        filesystem::validate_transfer_roots(plan.s4_root.as_path(), plan.usb_root.as_path())
    {
        plan.status = TransferPlanStatus::CopyFailed;
        plan.errors.push(format!("Copy could not start: {error}"));
        plan_store::save(plans_directory, &plan)?;
        report_progress(copy_progress(&plan, "", 0, 0, Some(error)));
        return Ok(plan);
    }
    let total_items = plan
        .files
        .iter()
        .filter(|file| file.collision_resolution != Some(CollisionResolution::Skip))
        .count();
    if total_items == 0 {
        return Err("The approved plan has no files to copy".to_owned());
    }

    plan.status = TransferPlanStatus::Copying;
    plan_store::save(plans_directory, &plan)?;
    let mut completed_items = 0;

    for index in 0..plan.files.len() {
        if plan.files[index].collision_resolution == Some(CollisionResolution::Skip) {
            plan.files[index].copy_status = FileCopyStatus::Skipped;
            continue;
        }

        let relative_source = plan.files[index].mapping.source.as_str().to_owned();
        let relative_destination = plan.files[index].mapping.destination.as_str().to_owned();
        if plan.files[index].copy_status == FileCopyStatus::Committed {
            match verify_committed_file(&plan, index) {
                Ok(Some(hash)) if plan.files[index].sha256.as_deref() == Some(hash.as_str()) => {
                    completed_items += 1;
                    report_progress(TransferProgress {
                        plan_id: plan.id.clone(),
                        stage: "copy".to_owned(),
                        current_item: relative_source,
                        completed_items,
                        total_items,
                        error: None,
                    });
                    continue;
                }
                Ok(Some(_)) => {
                    let error =
                        "Committed destination no longer matches its saved checksum".to_owned();
                    fail_file(&mut plan, index, error.clone());
                    plan_store::save(plans_directory, &plan)?;
                    report_progress(copy_progress(
                        &plan,
                        &relative_source,
                        completed_items,
                        total_items,
                        Some(error),
                    ));
                    return Ok(plan);
                }
                Ok(None) => {}
                Err(error) => {
                    fail_file(&mut plan, index, error.clone());
                    plan_store::save(plans_directory, &plan)?;
                    report_progress(copy_progress(
                        &plan,
                        &relative_source,
                        completed_items,
                        total_items,
                        Some(error),
                    ));
                    return Ok(plan);
                }
            }
        }

        plan.files[index].copy_status = FileCopyStatus::Copying;
        plan.files[index].error = None;
        plan.status = TransferPlanStatus::Copying;
        plan_store::save(plans_directory, &plan)?;
        report_progress(copy_progress(
            &plan,
            &relative_source,
            completed_items,
            total_items,
            None,
        ));

        match copy_one(&plan, index) {
            Ok(hash) => {
                plan.files[index].copy_status = FileCopyStatus::Committed;
                plan.files[index].sha256 = Some(hash);
                plan.files[index].error = None;
                completed_items += 1;
                plan_store::save(plans_directory, &plan)?;
                report_progress(copy_progress(
                    &plan,
                    &relative_destination,
                    completed_items,
                    total_items,
                    None,
                ));
            }
            Err(error) => {
                fail_file(&mut plan, index, error.clone());
                plan_store::save(plans_directory, &plan)?;
                report_progress(copy_progress(
                    &plan,
                    &relative_source,
                    completed_items,
                    total_items,
                    Some(error),
                ));
                return Ok(plan);
            }
        }
    }

    plan.status = TransferPlanStatus::CopiesVerified;
    plan_store::save(plans_directory, &plan)?;
    report_progress(TransferProgress {
        plan_id: plan.id.clone(),
        stage: "copy".to_owned(),
        current_item: String::new(),
        completed_items: total_items,
        total_items,
        error: None,
    });
    Ok(plan)
}

pub fn verify_committed_copies(plan: &TransferPlan) -> Result<(), String> {
    filesystem::validate_device_roots(plan.s4_root.as_path(), plan.usb_root.as_path())?;
    for (index, file) in plan.files.iter().enumerate() {
        if file.collision_resolution == Some(CollisionResolution::Skip) {
            continue;
        }
        if file.copy_status != FileCopyStatus::Committed {
            return Err(format!(
                "Copy is not committed for {}",
                file.mapping.source.as_str()
            ));
        }
        let expected = file.sha256.as_deref().ok_or_else(|| {
            format!(
                "Copy checksum is missing for {}",
                file.mapping.source.as_str()
            )
        })?;
        let actual = verify_committed_file(plan, index)?.ok_or_else(|| {
            format!(
                "Copied destination is missing for {}",
                file.mapping.source.as_str()
            )
        })?;
        if actual != expected {
            return Err(format!(
                "Checksum changed for {}",
                file.mapping.source.as_str()
            ));
        }
    }
    Ok(())
}

pub fn verify_source_copy(plan: &TransferPlan, index: usize) -> Result<PathBuf, String> {
    let file = plan
        .files
        .get(index)
        .ok_or_else(|| "Transfer file entry does not exist".to_owned())?;
    if file.copy_status != FileCopyStatus::Committed {
        return Err(format!(
            "Copy is not committed for {}",
            file.mapping.source.as_str()
        ));
    }
    let expected = file.sha256.as_deref().ok_or_else(|| {
        format!(
            "Copy checksum is missing for {}",
            file.mapping.source.as_str()
        )
    })?;
    let (source_path, metadata) =
        safe_source_path(plan.s4_root.as_path(), file.mapping.source.as_str())?;
    if metadata.len() != file.size_bytes {
        return Err(format!(
            "Source size changed for {}",
            file.mapping.source.as_str()
        ));
    }
    let (source_hash, source_bytes) = hash_file(&source_path)?;
    if source_bytes != file.size_bytes || source_hash != expected {
        return Err(format!(
            "Source no longer matches its verified copy: {}",
            file.mapping.source.as_str()
        ));
    }
    verify_destination_copy(plan, index)?;
    Ok(source_path)
}

pub fn verify_destination_copy(plan: &TransferPlan, index: usize) -> Result<(), String> {
    let file = plan
        .files
        .get(index)
        .ok_or_else(|| "Transfer file entry does not exist".to_owned())?;
    if file.copy_status != FileCopyStatus::Committed {
        return Err(format!(
            "Copy is not committed for {}",
            file.mapping.source.as_str()
        ));
    }
    let expected = file.sha256.as_deref().ok_or_else(|| {
        format!(
            "Copy checksum is missing for {}",
            file.mapping.source.as_str()
        )
    })?;
    let destination = UsbRelativeDestination::new(file.mapping.destination.as_str())?;
    let target_path = destination_path(plan.usb_root.as_path(), &destination, false)?;
    let metadata = symlink_metadata_if_present(&target_path)?
        .ok_or_else(|| format!("Copied destination is missing: {}", target_path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "Copied destination is not a regular file: {}",
            target_path.display()
        ));
    }
    let (actual_hash, actual_bytes) = hash_file(&target_path)?;
    if actual_bytes != file.size_bytes || actual_hash != expected {
        return Err(format!(
            "Copied destination checksum changed: {}",
            target_path.display()
        ));
    }
    Ok(())
}

pub fn source_path_if_present(
    plan: &TransferPlan,
    index: usize,
) -> Result<Option<PathBuf>, String> {
    let file = plan
        .files
        .get(index)
        .ok_or_else(|| "Transfer file entry does not exist".to_owned())?;
    locate_source_path(plan.s4_root.as_path(), file.mapping.source.as_str())
}

fn copy_one(plan: &TransferPlan, index: usize) -> Result<String, String> {
    let file = &plan.files[index];
    let source_relative = file.mapping.source.as_str();
    let destination = UsbRelativeDestination::new(file.mapping.destination.as_str())?;
    let (source_path, source_metadata) = safe_source_path(plan.s4_root.as_path(), source_relative)?;
    if source_metadata.len() != file.size_bytes {
        return Err(format!(
            "Source size changed since approval: {source_relative}"
        ));
    }

    let target_path = destination_path(plan.usb_root.as_path(), &destination, true)?;
    if let Some(metadata) = symlink_metadata_if_present(&target_path)? {
        if !metadata.is_file() {
            return Err(format!(
                "Destination is not a regular file: {}",
                target_path.display()
            ));
        }
        let (source_hash, source_bytes) = hash_file(&source_path)?;
        let (target_hash, target_bytes) = hash_file(&target_path)?;
        if source_bytes == target_bytes && source_hash == target_hash {
            return Ok(source_hash);
        }
        return Err(format!(
            "Destination appeared after approval and contains different data: {}",
            target_path.display()
        ));
    }

    let parent = target_path
        .parent()
        .ok_or_else(|| "Destination has no parent folder".to_owned())?;
    let source = File::open(&source_path)
        .map_err(|error| format!("Cannot open source {source_relative}: {error}"))?;
    let mut reader = source;
    let mut temporary = NamedTempFile::new_in(parent)
        .map_err(|error| format!("Cannot create temporary destination file: {error}"))?;
    let mut source_hasher = Sha256::new();
    let mut copied_bytes = 0_u64;
    let mut buffer = [0_u8; COPY_BUFFER_SIZE];
    loop {
        let bytes_read = reader
            .read(&mut buffer)
            .map_err(|error| format!("Cannot read source {source_relative}: {error}"))?;
        if bytes_read == 0 {
            break;
        }
        temporary
            .write_all(&buffer[..bytes_read])
            .map_err(|error| format!("Cannot write temporary destination: {error}"))?;
        source_hasher.update(&buffer[..bytes_read]);
        copied_bytes = copied_bytes.saturating_add(bytes_read as u64);
    }

    if copied_bytes != file.size_bytes {
        return Err(format!(
            "Source size changed during copy: {source_relative}"
        ));
    }
    temporary
        .as_file()
        .set_permissions(source_metadata.permissions())
        .map_err(|error| format!("Cannot preserve sample file permissions: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Cannot sync copied sample: {error}"))?;

    let source_hash = format!("{:x}", source_hasher.finalize());
    let (copied_hash, verified_bytes) = hash_file(temporary.path())?;
    if copied_bytes != verified_bytes || source_hash != copied_hash {
        return Err(format!("SHA-256 verification failed for {source_relative}"));
    }

    temporary.persist_noclobber(&target_path).map_err(|error| {
        format!(
            "Cannot atomically commit verified sample {}: {}",
            target_path.display(),
            error.error
        )
    })?;

    Ok(source_hash)
}

fn safe_source_path(root: &Path, relative: &str) -> Result<(PathBuf, Metadata), String> {
    let path = locate_source_path(root, relative)?
        .ok_or_else(|| format!("Selected source is missing: {relative}"))?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Cannot inspect source {}: {error}", path.display()))?;
    Ok((path, metadata))
}

fn locate_source_path(root: &Path, relative: &str) -> Result<Option<PathBuf>, String> {
    let normalized = super::models::SampleRelativePath::new(relative)?;
    let samples_path = root.join("SAMPLES");
    let samples_metadata = fs::symlink_metadata(&samples_path)
        .map_err(|error| format!("Cannot inspect SAMPLES folder: {error}"))?;
    if samples_metadata.file_type().is_symlink() || !samples_metadata.is_dir() {
        return Err("SAMPLES must be a real directory".to_owned());
    }
    let samples_root = fs::canonicalize(samples_path)
        .map_err(|error| format!("Cannot resolve SAMPLES folder: {error}"))?;
    let mut current = samples_root.clone();
    let components: Vec<_> = normalized.as_str().split('/').collect();
    let mut final_metadata = None;
    for (index, component) in components.iter().enumerate() {
        current.push(*component);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Cannot access source {}: {error}",
                    current.display()
                ))
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Source path contains a symbolic link: {}",
                current.display()
            ));
        }
        if index + 1 < components.len() && !metadata.is_dir() {
            return Err(format!(
                "Source parent is not a folder: {}",
                current.display()
            ));
        }
        final_metadata = Some(metadata);
    }
    let metadata = final_metadata.ok_or_else(|| "Source path is empty".to_owned())?;
    if !metadata.is_file() {
        return Err(format!(
            "Source is not a regular file: {}",
            current.display()
        ));
    }
    let canonical = fs::canonicalize(&current)
        .map_err(|error| format!("Cannot resolve source {}: {error}", current.display()))?;
    if !canonical.starts_with(&samples_root) {
        return Err("Source resolves outside SAMPLES".to_owned());
    }
    Ok(Some(canonical))
}

fn destination_path(
    usb_root: &Path,
    destination: &UsbRelativeDestination,
    create_parent: bool,
) -> Result<PathBuf, String> {
    let destination = UsbRelativeDestination::new(destination.as_str())?;
    let components: Vec<_> = destination.as_str().split('/').collect();
    let file_name = components
        .last()
        .copied()
        .ok_or_else(|| "Destination path is empty".to_owned())?;
    let mut parent = usb_root.to_path_buf();

    for component in components.iter().take(components.len().saturating_sub(1)) {
        parent.push(*component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Destination folder is a symbolic link: {}",
                    parent.display()
                ));
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "Destination parent is not a folder: {}",
                    parent.display()
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create_parent => {
                match fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(format!(
                            "Cannot create destination folder {}: {error}",
                            parent.display()
                        ))
                    }
                }
                let metadata = fs::symlink_metadata(&parent).map_err(|error| {
                    format!(
                        "Cannot inspect destination folder {}: {error}",
                        parent.display()
                    )
                })?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(format!(
                        "Destination folder changed while creating it: {}",
                        parent.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "Destination parent folder is missing: {}",
                    parent.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "Cannot inspect destination folder {}: {error}",
                    parent.display()
                ))
            }
        }
    }

    let target = parent.join(file_name);
    if let Some(metadata) = symlink_metadata_if_present(&target)? {
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Destination cannot be a symbolic link: {}",
                target.display()
            ));
        }
    }
    Ok(target)
}

fn symlink_metadata_if_present(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Cannot inspect {}: {error}", path.display())),
    }
}

fn verify_committed_file(plan: &TransferPlan, index: usize) -> Result<Option<String>, String> {
    let file = &plan.files[index];
    let source_path = safe_source_path(plan.s4_root.as_path(), file.mapping.source.as_str())?.0;
    let destination = UsbRelativeDestination::new(file.mapping.destination.as_str())?;
    let target_path = destination_path(plan.usb_root.as_path(), &destination, false)?;
    let Some(metadata) = symlink_metadata_if_present(&target_path)? else {
        return Ok(None);
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "Copied destination is not a regular file: {}",
            target_path.display()
        ));
    }

    let (source_hash, source_bytes) = hash_file(&source_path)?;
    let (destination_hash, destination_bytes) = hash_file(&target_path)?;
    if source_bytes != file.size_bytes
        || source_bytes != destination_bytes
        || source_hash != destination_hash
    {
        return Err(format!(
            "Source and copied sample no longer match: {}",
            file.mapping.source.as_str()
        ));
    }

    Ok(Some(destination_hash))
}

fn hash_file(path: &Path) -> Result<(String, u64), String> {
    let mut file =
        File::open(path).map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut total_bytes = 0_u64;
    let mut buffer = [0_u8; COPY_BUFFER_SIZE];
    loop {
        let bytes_read = file
            .read(&mut buffer)
            .map_err(|error| format!("Cannot hash {}: {error}", path.display()))?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
        total_bytes = total_bytes.saturating_add(bytes_read as u64);
    }
    Ok((format!("{:x}", hasher.finalize()), total_bytes))
}

fn fail_file(plan: &mut TransferPlan, index: usize, error: String) {
    let source = plan.files[index].mapping.source.as_str().to_owned();
    plan.files[index].copy_status = FileCopyStatus::Failed;
    plan.files[index].error = Some(error.clone());
    plan.status = TransferPlanStatus::CopyFailed;
    plan.errors
        .push(format!("Copy failed for {source}: {error}"));
}

fn copy_progress(
    plan: &TransferPlan,
    current_item: &str,
    completed_items: usize,
    total_items: usize,
    error: Option<String>,
) -> TransferProgress {
    TransferProgress {
        plan_id: plan.id.clone(),
        stage: "copy".to_owned(),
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
    use crate::domain::{planning, FileCopyStatus};

    fn make_plan_roots(s4: &Path, usb: &Path) {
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

    fn approved_plan(s4: &Path, usb: &Path, plans: &Path) -> TransferPlan {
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
        plan
    }

    #[test]
    fn copies_and_hash_verifies_before_marking_plan_complete() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        make_plan_roots(s4.path(), usb.path());
        let plan = approved_plan(s4.path(), usb.path(), plans.path());

        let completed = execute_copies(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(completed.status, TransferPlanStatus::CopiesVerified);
        assert_eq!(completed.files[0].copy_status, FileCopyStatus::Committed);
        assert_eq!(
            fs::read(usb.path().join("Kit/kick.wav")).unwrap(),
            b"kick-data"
        );
        verify_committed_copies(&completed).unwrap();
    }

    #[test]
    fn failed_copy_keeps_source_and_persists_failed_item_state() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        make_plan_roots(s4.path(), usb.path());
        let plan = approved_plan(s4.path(), usb.path(), plans.path());
        fs::create_dir_all(usb.path().join("Kit")).unwrap();
        fs::write(usb.path().join("Kit/kick.wav"), b"already here").unwrap();

        let failed = execute_copies(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(failed.status, TransferPlanStatus::CopyFailed);
        assert_eq!(failed.files[0].copy_status, FileCopyStatus::Failed);
        assert_eq!(
            fs::read(s4.path().join("SAMPLES/Kit/kick.wav")).unwrap(),
            b"kick-data"
        );
        assert_eq!(
            fs::read(usb.path().join("Kit/kick.wav")).unwrap(),
            b"already here"
        );
    }

    #[test]
    fn interrupted_commit_is_recovered_by_hash_without_overwriting() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        make_plan_roots(s4.path(), usb.path());
        let mut plan = approved_plan(s4.path(), usb.path(), plans.path());
        fs::create_dir_all(usb.path().join("Kit")).unwrap();
        fs::write(usb.path().join("Kit/kick.wav"), b"kick-data").unwrap();
        plan.status = TransferPlanStatus::Copying;
        plan.files[0].copy_status = FileCopyStatus::Copying;
        plan_store::save(plans.path(), &plan).unwrap();

        let recovered = execute_copies(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(recovered.status, TransferPlanStatus::CopiesVerified);
        assert_eq!(recovered.files[0].copy_status, FileCopyStatus::Committed);
        assert_eq!(
            fs::read(usb.path().join("Kit/kick.wav")).unwrap(),
            b"kick-data"
        );
    }

    #[test]
    fn disconnected_usb_root_records_failure_and_keeps_source() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        let plans = tempdir().unwrap();
        make_plan_roots(s4.path(), usb.path());
        let plan = approved_plan(s4.path(), usb.path(), plans.path());
        fs::remove_dir_all(usb.path()).unwrap();

        let failed = execute_copies(plans.path(), &plan.id, |_| {}).unwrap();
        assert_eq!(failed.status, TransferPlanStatus::CopyFailed);
        assert!(s4.path().join("SAMPLES/Kit/kick.wav").exists());
    }
}
