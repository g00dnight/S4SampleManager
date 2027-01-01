use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};

use super::{
    filesystem,
    models::{SampleRelativePath, SampleTreeNode},
};

pub fn scan_sample_tree(s4_root: &Path) -> Result<Vec<SampleTreeNode>, String> {
    let root = filesystem::validate_s4_root(s4_root)?;
    scan_directory(&root.join("SAMPLES"), "")
}

pub fn scan_audio_tree(audio_root: &Path) -> Result<Vec<SampleTreeNode>, String> {
    let metadata = fs::symlink_metadata(audio_root)
        .map_err(|error| format!("Cannot access audio folder: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("Audio folder must be a real directory, not a symlink or file".to_owned());
    }
    scan_directory(audio_root, "")
}

fn scan_directory(directory: &Path, parent_relative: &str) -> Result<Vec<SampleTreeNode>, String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| format!("Cannot read sample folder {}: {error}", directory.display()))?
        .map(|entry| entry.map_err(|error| format!("Cannot read sample folder entry: {error}")))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name().to_string_lossy().to_lowercase());

    let mut nodes = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Sample paths must use valid UTF-8 names".to_owned())?;
        if name.contains('\\') || name.contains('/') {
            return Err(format!("Sample name is not cross-platform safe: {name}"));
        }
        let metadata = fs::symlink_metadata(entry.path()).map_err(|error| {
            format!("Cannot inspect sample {}: {error}", entry.path().display())
        })?;

        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Symbolic links are not allowed in the audio tree: {name}"
            ));
        }

        if metadata.is_dir() {
            if name == "__MACOSX" {
                continue;
            }
            let relative = relative_path(parent_relative, &name);
            let safe_relative = SampleRelativePath::new(&relative)?;
            let children = scan_directory(&entry.path(), safe_relative.as_str())?;
            if children.is_empty() {
                continue;
            }
            let size_bytes = children
                .iter()
                .fold(0_u64, |total, child| total.saturating_add(child.size_bytes));
            nodes.push(SampleTreeNode {
                name,
                path: safe_relative.as_str().to_owned(),
                is_directory: true,
                size_bytes,
                children,
            });
        } else if metadata.is_file() {
            if !is_supported_sample_file(&name) {
                continue;
            }
            let relative = relative_path(parent_relative, &name);
            let safe_relative = SampleRelativePath::new(&relative)?;
            nodes.push(SampleTreeNode {
                name,
                path: safe_relative.as_str().to_owned(),
                is_directory: false,
                size_bytes: metadata.len(),
                children: Vec::new(),
            });
        } else {
            return Err(format!(
                "Unsupported filesystem entry in audio tree: {name}"
            ));
        }
    }

    Ok(nodes)
}

fn relative_path(parent_relative: &str, name: &str) -> String {
    if parent_relative.is_empty() {
        name.to_owned()
    } else {
        format!("{parent_relative}/{name}")
    }
}

fn is_supported_sample_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("wav") || extension.eq_ignore_ascii_case("flac")
    })
}

pub fn expand_selection(
    s4_root: &Path,
    selected_paths: &[String],
) -> Result<Vec<(SampleRelativePath, u64)>, String> {
    let tree = scan_sample_tree(s4_root)?;
    let mut files_by_path = BTreeMap::new();
    let mut directories = HashSet::new();
    index_tree(&tree, &mut files_by_path, &mut directories);

    let mut selected_files = BTreeMap::new();
    for selected in selected_paths {
        let selected = SampleRelativePath::new(selected)?;
        let normalized = selected.as_str();
        if let Some(size) = files_by_path.get(normalized) {
            selected_files.insert(normalized.to_owned(), *size);
        } else if directories.contains(normalized) {
            expand_directory(normalized, &files_by_path, &mut selected_files);
        } else {
            return Err(format!("Selected sample path does not exist: {normalized}"));
        }
    }

    Ok(selected_files
        .into_iter()
        .map(|(path, size)| {
            (
                SampleRelativePath::new(path).expect("indexed sample path is valid"),
                size,
            )
        })
        .collect())
}

fn index_tree(
    nodes: &[SampleTreeNode],
    files: &mut BTreeMap<String, u64>,
    directories: &mut HashSet<String>,
) {
    for node in nodes {
        if node.is_directory {
            directories.insert(node.path.clone());
            index_tree(&node.children, files, directories);
        } else {
            files.insert(node.path.clone(), node.size_bytes);
        }
    }
}

fn expand_directory(
    directory: &str,
    files: &BTreeMap<String, u64>,
    selected: &mut BTreeMap<String, u64>,
) {
    let prefix = format!("{directory}/");
    for (path, size) in files {
        if path.starts_with(&prefix) {
            selected.insert(path.clone(), *size);
        }
    }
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
    fn scans_tree_and_expands_duplicate_folder_and_file_selections() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        fs::create_dir_all(s4.path().join("SAMPLES/Kit/Nested")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/a.wav"), b"1234").unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/Nested/b.wav"), b"12").unwrap();

        let tree = scan_sample_tree(s4.path()).unwrap();
        assert_eq!(tree[0].path, "Kit");
        assert_eq!(tree[0].size_bytes, 6);

        let selected = expand_selection(
            s4.path(),
            &["Kit".to_owned(), "Kit/a.wav".to_owned(), "Kit".to_owned()],
        )
        .unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].0.as_str(), "Kit/Nested/b.wav");
        assert_eq!(selected[1].0.as_str(), "Kit/a.wav");
    }

    #[test]
    fn ignores_unsupported_files_and_empty_folders() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        fs::create_dir_all(s4.path().join("SAMPLES/Kit/Empty")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/a.WAV"), b"1234").unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/b.flac"), b"12").unwrap();
        fs::write(
            s4.path()
                .join("SAMPLES/Kit/Torso Sounds: License Agreement.rtf"),
            b"license",
        )
        .unwrap();

        let tree = scan_sample_tree(s4.path()).unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].path, "Kit");
        assert_eq!(tree[0].size_bytes, 6);
        assert_eq!(tree[0].children.len(), 2);

        let selected = expand_selection(s4.path(), &["Kit".to_owned()]).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            vec!["Kit/a.WAV", "Kit/b.flac"]
        );
    }

    #[test]
    fn skips_double_underscore_macosx_directories_and_descendants_during_transfer_scanning() {
        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        fs::create_dir_all(s4.path().join("SAMPLES/__MACOSX/Nested/__MACOSX")).unwrap();
        fs::create_dir_all(s4.path().join("SAMPLES/Kit/__MACOSX/Nested")).unwrap();
        fs::write(s4.path().join("SAMPLES/Keep.wav"), b"keep").unwrap();
        fs::write(s4.path().join("SAMPLES/__MACOSX/Hidden.wav"), b"hidden").unwrap();
        fs::write(
            s4.path().join("SAMPLES/__MACOSX/Nested/__MACOSX/Deep.wav"),
            b"deep",
        )
        .unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/Visible.flac"), b"visible").unwrap();
        fs::write(
            s4.path().join("SAMPLES/Kit/__MACOSX/Nested/Hidden.wav"),
            b"hidden",
        )
        .unwrap();

        let tree = scan_sample_tree(s4.path()).unwrap();
        let selected = expand_selection(s4.path(), &["Kit".to_owned()]).unwrap();

        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].path, "Keep.wav");
        assert_eq!(tree[1].path, "Kit");
        assert_eq!(tree[1].children.len(), 1);
        assert_eq!(tree[1].children[0].path, "Kit/Visible.flac");
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].0.as_str(), "Kit/Visible.flac");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_in_sample_tree() {
        use std::os::unix::fs::symlink;

        let s4 = tempdir().unwrap();
        make_s4_root(s4.path());
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("outside.wav"), b"x").unwrap();
        symlink(outside.path(), s4.path().join("SAMPLES/linked")).unwrap();

        assert!(scan_sample_tree(s4.path()).is_err());
    }
}
