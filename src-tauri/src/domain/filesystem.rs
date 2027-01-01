use std::{
    cmp::Reverse,
    fs::{self, OpenOptions},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct EmptyFolderRemovalResult {
    pub deleted_paths: Vec<String>,
    pub failed_paths: Vec<(String, String)>,
}

fn require_real_directory(path: &Path, label: &str) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("Cannot access {label} directory: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "{label} must be a real directory, not a symlink or file"
        ));
    }

    fs::canonicalize(path).map_err(|error| format!("Cannot resolve {label} directory: {error}"))
}

pub fn validate_s4_root(path: &Path) -> Result<PathBuf, String> {
    let root = require_real_directory(path, "S-4 root")?;
    require_real_directory(&root.join("SAMPLES"), "SAMPLES")?;
    require_real_directory(&root.join("PROJECTS"), "PROJECTS")?;
    Ok(root)
}

pub fn validate_usb_root(path: &Path) -> Result<PathBuf, String> {
    let root = validate_usb_root_directory(path)?;
    ensure_writable_directory(&root, "USB root")?;

    Ok(root)
}

pub fn validate_usb_root_directory(path: &Path) -> Result<PathBuf, String> {
    require_real_directory(path, "USB root")
}

fn ensure_writable_directory(path: &Path, label: &str) -> Result<(), String> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is invalid: {error}"))?
        .as_nanos();
    let probe_path = path.join(format!(".s4sm-write-check-{}-{nonce}", std::process::id()));

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .map_err(|error| format!("{label} is not writable: {error}"))?;
    fs::remove_file(&probe_path)
        .map_err(|error| format!("Could not remove write-check file from {label}: {error}"))?;

    Ok(())
}

pub fn validate_transfer_roots(s4_path: &Path, usb_path: &Path) -> Result<(), String> {
    let (_, usb_root) = validate_device_roots(s4_path, usb_path)?;
    ensure_writable_directory(&usb_root, "USB root")?;

    Ok(())
}

pub fn validate_device_roots(
    s4_path: &Path,
    usb_path: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let (s4_root, usb_root) = validate_cleanup_roots(s4_path, Some(usb_path))?;
    Ok((
        s4_root,
        usb_root.ok_or_else(|| "USB root is required for a transfer".to_owned())?,
    ))
}

pub fn validate_cleanup_roots(
    s4_path: &Path,
    usb_path: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let s4_root = validate_s4_root(s4_path)?;
    let usb_root = usb_path.map(validate_usb_root_directory).transpose()?;
    if let Some(usb_root) = &usb_root {
        if s4_root.starts_with(usb_root) || usb_root.starts_with(&s4_root) {
            return Err(
                "S-4 and USB roots must not be the same folder or nested within each other"
                    .to_owned(),
            );
        }
    }

    Ok((s4_root, usb_root))
}

pub fn relative_usb_destination(usb_root: &Path, selected_path: &Path) -> Result<String, String> {
    let root = validate_usb_root(usb_root)?;
    if !selected_path.is_absolute() {
        return Err("USB destination must be an absolute folder path".to_owned());
    }
    let relative = selected_path
        .strip_prefix(&root)
        .map_err(|_| "USB destination must be inside the selected USB root".to_owned())?;

    let mut current = root.clone();
    for component in relative.components() {
        match component {
            Component::Normal(name) => current.push(name),
            _ => return Err("USB destination path contains an unsafe component".to_owned()),
        }
        let metadata = fs::symlink_metadata(&current)
            .map_err(|error| format!("Cannot access USB destination folder: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("USB destination must contain only real folders".to_owned());
        }
    }

    let canonical = fs::canonicalize(selected_path)
        .map_err(|error| format!("Cannot resolve USB destination folder: {error}"))?;
    if !canonical.starts_with(&root) {
        return Err("USB destination resolves outside the selected USB root".to_owned());
    }
    ensure_writable_directory(&canonical, "USB destination")?;

    path_to_slash_string(relative)
}

pub fn validate_usb_destination_folder(
    usb_root: &Path,
    relative_folder: &str,
) -> Result<(), String> {
    let root = validate_usb_root(usb_root)?;
    if relative_folder.is_empty() {
        return Ok(());
    }
    let relative = super::models::SampleRelativePath::new(relative_folder)?;
    let destination = root.join(relative.as_str());
    let normalized = relative_usb_destination(&root, &destination)?;
    if normalized != relative.as_str() {
        return Err("USB destination folder is not normalized".to_owned());
    }
    Ok(())
}

pub fn destination_collision(
    usb_root: &Path,
    destination: &super::models::UsbRelativeDestination,
) -> Result<Option<String>, String> {
    let normalized = super::models::UsbRelativeDestination::new(destination.as_str())?;
    let mut current = usb_root.to_path_buf();
    let components: Vec<_> = normalized.as_str().split('/').collect();

    for (index, component) in components.iter().enumerate() {
        current.push(*component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Destination contains a symbolic link: {}",
                    current.display()
                ));
            }
            Ok(metadata) if index + 1 < components.len() && metadata.is_dir() => {}
            Ok(metadata) if index + 1 < components.len() && !metadata.is_dir() => {
                return Ok(Some(format!(
                    "Parent destination is not a folder: {}",
                    current.display()
                )));
            }
            Ok(_) => {
                return Ok(Some(format!(
                    "Destination already exists: {}",
                    current.display()
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Cannot inspect destination {}: {error}",
                    current.display()
                ))
            }
        }
    }

    Ok(None)
}

pub fn remove_empty_sample_directories(
    root: &Path,
    deleted_files: &[String],
) -> Result<EmptyFolderRemovalResult, String> {
    let root = require_real_directory(root, "sample storage root")?;
    let mut directories = std::collections::BTreeSet::new();
    for deleted_file in deleted_files {
        let relative_path = super::models::SampleRelativePath::new(deleted_file)?;
        let mut current = root.join(relative_path.as_str());
        while let Some(parent) = current.parent() {
            if parent == root.as_path() || parent == current {
                break;
            }
            directories.insert(parent.to_path_buf());
            current = parent.to_path_buf();
        }
    }

    let mut directories: Vec<_> = directories.into_iter().collect();
    directories.sort_by_key(|path| Reverse(path.components().count()));
    let mut result = EmptyFolderRemovalResult::default();
    for directory in directories {
        if directory == root {
            continue;
        }
        let relative_path = match directory.strip_prefix(&root) {
            Ok(relative) => path_to_slash_string(relative)?,
            Err(_) => continue,
        };
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                result.failed_paths.push((
                    relative_path,
                    format!("Cannot inspect empty folder: {error}"),
                ));
                continue;
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let canonical = match fs::canonicalize(&directory) {
            Ok(canonical) if canonical.starts_with(&root) => canonical,
            Ok(_) => {
                result.failed_paths.push((
                    relative_path,
                    "Empty folder resolves outside its storage root".to_owned(),
                ));
                continue;
            }
            Err(error) => {
                result.failed_paths.push((
                    relative_path,
                    format!("Cannot resolve empty folder: {error}"),
                ));
                continue;
            }
        };
        match fs::remove_dir(canonical) {
            Ok(()) => result.deleted_paths.push(relative_path),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => result.failed_paths.push((
                relative_path,
                format!("Cannot remove empty folder: {error}"),
            )),
        }
    }

    Ok(result)
}

fn path_to_slash_string(path: &Path) -> Result<String, String> {
    path.components()
        .map(|component| {
            component
                .as_os_str()
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| "USB folder names must use valid UTF-8".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::*;

    fn make_s4_root(path: &Path) {
        fs::create_dir(path.join("SAMPLES")).unwrap();
        fs::create_dir(path.join("PROJECTS")).unwrap();
    }

    #[test]
    fn validates_s4_and_writable_usb_roots() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        assert_eq!(
            validate_s4_root(s4.path()).unwrap(),
            fs::canonicalize(s4.path()).unwrap()
        );

        let usb = tempdir().unwrap();
        assert_eq!(
            validate_usb_root(usb.path()).unwrap(),
            fs::canonicalize(usb.path()).unwrap()
        );
        assert!(fs::read_dir(usb.path()).unwrap().next().is_none());
    }

    #[test]
    fn removes_only_empty_ancestors_of_deleted_files() {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("Kit/OneShots")).unwrap();
        fs::create_dir_all(root.path().join("Keep")).unwrap();
        fs::write(root.path().join("Kit/OneShots/kick.wav"), b"kick").unwrap();
        fs::write(root.path().join("Keep/keep.wav"), b"keep").unwrap();
        fs::remove_file(root.path().join("Kit/OneShots/kick.wav")).unwrap();

        let result =
            remove_empty_sample_directories(root.path(), &["Kit/OneShots/kick.wav".to_owned()])
                .unwrap();

        assert_eq!(result.deleted_paths, vec!["Kit/OneShots", "Kit"]);
        assert!(result.failed_paths.is_empty());
        assert!(root.path().join("Keep").is_dir());
        assert!(root.path().is_dir());
    }

    #[test]
    fn never_removes_the_sample_storage_root() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        let samples = s4.path().join("SAMPLES");
        fs::write(samples.join("last-sample.wav"), b"audio").unwrap();
        fs::remove_file(samples.join("last-sample.wav")).unwrap();

        let result =
            remove_empty_sample_directories(&samples, &["last-sample.wav".to_owned()]).unwrap();

        assert!(result.deleted_paths.is_empty());
        assert!(result.failed_paths.is_empty());
        assert!(samples.is_dir());
    }

    #[test]
    fn rejects_roots_missing_required_folders_and_non_directories() {
        let missing_s4 = tempdir().unwrap();
        assert!(validate_s4_root(missing_s4.path()).is_err());

        let s4 = tempdir().unwrap();
        fs::create_dir(s4.path().join("SAMPLES")).unwrap();
        assert!(validate_s4_root(s4.path()).is_err());

        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(validate_usb_root(file.path()).is_err());
    }

    #[test]
    fn rejects_overlapping_transfer_roots() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        let usb = s4.path().join("USB");
        fs::create_dir(&usb).unwrap();

        assert!(validate_transfer_roots(s4.path(), &usb).is_err());

        let independent_s4 = tempdir().unwrap();
        make_s4_root(independent_s4.path());
        let independent_usb = tempdir().unwrap();
        assert!(validate_transfer_roots(independent_s4.path(), independent_usb.path()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_s4_folders() {
        use std::os::unix::fs::symlink;

        let s4 = tempdir().unwrap();
        let external_samples = tempdir().unwrap();
        symlink(external_samples.path(), s4.path().join("SAMPLES")).unwrap();
        fs::create_dir(s4.path().join("PROJECTS")).unwrap();

        assert!(validate_s4_root(s4.path()).is_err());
    }

    #[test]
    fn validates_usb_destination_is_inside_the_selected_root() {
        let usb = tempdir().unwrap();
        let destination = usb.path().join("Archive");
        fs::create_dir(&destination).unwrap();

        assert_eq!(
            relative_usb_destination(usb.path(), &destination).unwrap(),
            "Archive"
        );
        assert!(relative_usb_destination(usb.path(), Path::new("/tmp")).is_err());
        assert!(validate_usb_destination_folder(usb.path(), "Missing").is_err());
        assert!(validate_usb_destination_folder(usb.path(), "../outside").is_err());
    }

    #[test]
    fn existing_parent_folders_are_not_reported_as_collisions() {
        use super::super::models::UsbRelativeDestination;

        let usb = tempdir().unwrap();
        fs::create_dir(usb.path().join("Archive")).unwrap();
        let destination = UsbRelativeDestination::new("Archive/kick.wav").unwrap();

        assert_eq!(
            destination_collision(usb.path(), &destination).unwrap(),
            None
        );
    }
}
