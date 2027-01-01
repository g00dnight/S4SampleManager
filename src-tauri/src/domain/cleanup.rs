use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::{
    filesystem,
    models::{
        CleanupDeletionResult, CleanupFailedItem, CleanupItem, CleanupProgress, CleanupSelection,
        CleanupStorage, SampleRelativePath, SampleTreeNode, StorageFolderSegment, UnusedSample,
        UnusedSampleScan, UnusedSampleTreeNode,
    },
    projects, samples,
};

pub fn scan_unused_samples(
    s4_root: &Path,
    usb_root: Option<&Path>,
    internal_storage_folder: &str,
    external_storage_folder: &str,
) -> Result<UnusedSampleScan, String> {
    let internal_storage_folder = StorageFolderSegment::new(internal_storage_folder.to_owned())?;
    let external_storage_folder = StorageFolderSegment::new(external_storage_folder.to_owned())?;
    let (s4_root, usb_root) = filesystem::validate_cleanup_roots(s4_root, usb_root)?;
    let (internal_used, external_used) = projects::scan_used_sample_paths(
        &s4_root.join("PROJECTS"),
        &internal_storage_folder,
        &external_storage_folder,
    )?;
    let internal_tree = samples::scan_audio_tree(&s4_root.join("SAMPLES"))?;
    let external_tree = match usb_root {
        Some(usb_root) => samples::scan_audio_tree(&usb_root)?,
        None => Vec::new(),
    };
    let mut internal_file_count = 0;
    let mut external_file_count = 0;
    let internal_tree = filter_unused_tree(
        &internal_tree,
        &internal_used,
        CleanupStorage::Internal,
        &mut internal_file_count,
    )?;
    let external_tree = filter_unused_tree(
        &external_tree,
        &external_used,
        CleanupStorage::External,
        &mut external_file_count,
    )?;

    Ok(UnusedSampleScan {
        internal_tree,
        external_tree,
        internal_file_count,
        external_file_count,
    })
}

pub fn delete_unused_samples(
    s4_root: &Path,
    usb_root: Option<&Path>,
    internal_storage_folder: &str,
    external_storage_folder: &str,
    selections: &[CleanupSelection],
    remove_empty_folders: bool,
    mut emit_progress: impl FnMut(CleanupProgress),
) -> Result<CleanupDeletionResult, String> {
    let internal_storage_folder = StorageFolderSegment::new(internal_storage_folder.to_owned())?;
    let external_storage_folder = StorageFolderSegment::new(external_storage_folder.to_owned())?;
    let (s4_root, usb_root) = filesystem::validate_cleanup_roots(s4_root, usb_root)?;
    let mut result = CleanupDeletionResult::default();
    let mut parsed_selections = Vec::new();
    for selection in selections {
        match SampleRelativePath::new(&selection.relative_path) {
            Ok(relative_path) => parsed_selections.push((selection.storage, relative_path)),
            Err(error) => result.failed_items.push(CleanupFailedItem {
                storage: selection.storage,
                relative_path: selection.relative_path.clone(),
                error,
            }),
        }
    }
    if parsed_selections.is_empty() {
        return Ok(result);
    }

    let used_paths = match projects::scan_used_sample_paths(
        &s4_root.join("PROJECTS"),
        &internal_storage_folder,
        &external_storage_folder,
    ) {
        Ok(paths) => paths,
        Err(error) => {
            result
                .failed_items
                .extend(
                    parsed_selections
                        .iter()
                        .map(|(storage, path)| CleanupFailedItem {
                            storage: *storage,
                            relative_path: path.as_str().to_owned(),
                            error: format!("Cannot safely rescan project references: {error}"),
                        }),
                );
            return Ok(result);
        }
    };
    let internal_tree = samples::scan_audio_tree(&s4_root.join("SAMPLES"));
    let external_tree = usb_root.as_ref().map(|root| samples::scan_audio_tree(root));
    let mut candidates = BTreeMap::new();
    let mut skipped = BTreeSet::new();

    for (storage, selected_path) in parsed_selections {
        let tree = match storage {
            CleanupStorage::Internal => internal_tree.as_ref().map_err(Clone::clone),
            CleanupStorage::External => external_tree
                .as_ref()
                .ok_or_else(|| "No USB root is selected for external cleanup".to_owned())
                .and_then(|tree| tree.as_ref().map_err(Clone::clone)),
        };
        let tree = match tree {
            Ok(tree) => tree,
            Err(error) => {
                result.failed_items.push(CleanupFailedItem {
                    storage,
                    relative_path: selected_path.as_str().to_owned(),
                    error: format!("Cannot safely scan selected storage: {error}"),
                });
                continue;
            }
        };
        let expanded_paths = match expand_selected_path(tree, selected_path.as_str()) {
            Ok(paths) => paths,
            Err(error) => {
                result.failed_items.push(CleanupFailedItem {
                    storage,
                    relative_path: selected_path.as_str().to_owned(),
                    error,
                });
                continue;
            }
        };
        let used = match storage {
            CleanupStorage::Internal => &used_paths.0,
            CleanupStorage::External => &used_paths.1,
        };
        for path in expanded_paths {
            let item = CleanupItem {
                storage,
                relative_path: path.clone(),
            };
            if used.contains(&path) {
                skipped.insert((storage, path));
            } else {
                candidates.insert((storage, path), item);
            }
        }
    }

    result.skipped_referenced_paths = skipped
        .into_iter()
        .map(|(storage, relative_path)| CleanupItem {
            storage,
            relative_path,
        })
        .collect();
    let total_items = candidates.len();
    emit_progress(CleanupProgress {
        stage: "deleting".to_owned(),
        current_item: String::new(),
        completed_items: 0,
        total_items,
    });

    for (index, ((storage, relative_path), item)) in candidates.into_iter().enumerate() {
        let current_item = format!("{}/{}", storage_label(storage), relative_path);
        emit_progress(CleanupProgress {
            stage: "deleting".to_owned(),
            current_item: current_item.clone(),
            completed_items: index,
            total_items,
        });

        let references = projects::scan_used_sample_paths(
            &s4_root.join("PROJECTS"),
            &internal_storage_folder,
            &external_storage_folder,
        );
        let current_used = match references {
            Ok((internal, external)) => match storage {
                CleanupStorage::Internal => internal.contains(&relative_path),
                CleanupStorage::External => external.contains(&relative_path),
            },
            Err(error) => {
                result.failed_items.push(CleanupFailedItem {
                    storage,
                    relative_path,
                    error: format!("Cannot safely rescan project references: {error}"),
                });
                emit_progress(CleanupProgress {
                    stage: "deleting".to_owned(),
                    current_item,
                    completed_items: index + 1,
                    total_items,
                });
                continue;
            }
        };
        if current_used {
            result.skipped_referenced_paths.push(item);
            emit_progress(CleanupProgress {
                stage: "deleting".to_owned(),
                current_item,
                completed_items: index + 1,
                total_items,
            });
            continue;
        }

        let root = match storage {
            CleanupStorage::Internal => s4_root.join("SAMPLES"),
            CleanupStorage::External => match &usb_root {
                Some(usb_root) => usb_root.clone(),
                None => {
                    result.failed_items.push(CleanupFailedItem {
                        storage,
                        relative_path,
                        error: "No USB root is selected for external cleanup".to_owned(),
                    });
                    emit_progress(CleanupProgress {
                        stage: "deleting".to_owned(),
                        current_item,
                        completed_items: index + 1,
                        total_items,
                    });
                    continue;
                }
            },
        };
        match safe_regular_file(&root, &relative_path).and_then(|path| {
            fs::remove_file(path).map_err(|error| format!("Cannot delete file: {error}"))
        }) {
            Ok(()) => result.deleted_paths.push(item),
            Err(error) => result.failed_items.push(CleanupFailedItem {
                storage,
                relative_path,
                error,
            }),
        }
        emit_progress(CleanupProgress {
            stage: "deleting".to_owned(),
            current_item,
            completed_items: index + 1,
            total_items,
        });
    }

    if remove_empty_folders {
        for storage in [CleanupStorage::Internal, CleanupStorage::External] {
            let deleted_files: Vec<_> = result
                .deleted_paths
                .iter()
                .filter(|item| item.storage == storage)
                .map(|item| item.relative_path.clone())
                .collect();
            if deleted_files.is_empty() {
                continue;
            }
            let root = match storage {
                CleanupStorage::Internal => s4_root.join("SAMPLES"),
                CleanupStorage::External => match &usb_root {
                    Some(usb_root) => usb_root.clone(),
                    None => continue,
                },
            };
            let folder_result = filesystem::remove_empty_sample_directories(&root, &deleted_files)?;
            result
                .deleted_empty_folders
                .extend(
                    folder_result
                        .deleted_paths
                        .into_iter()
                        .map(|relative_path| CleanupItem {
                            storage,
                            relative_path,
                        }),
                );
            result
                .empty_folder_errors
                .extend(
                    folder_result
                        .failed_paths
                        .into_iter()
                        .map(|(relative_path, error)| CleanupFailedItem {
                            storage,
                            relative_path,
                            error,
                        }),
                );
        }
    }

    Ok(result)
}

fn expand_selected_path(
    tree: &[SampleTreeNode],
    selected_path: &str,
) -> Result<Vec<String>, String> {
    let mut files = BTreeSet::new();
    let mut directories = BTreeSet::new();
    index_audio_tree(tree, &mut files, &mut directories);
    if files.contains(selected_path) {
        return Ok(vec![selected_path.to_owned()]);
    }
    if directories.contains(selected_path) {
        let prefix = format!("{selected_path}/");
        return Ok(files
            .into_iter()
            .filter(|path| path.starts_with(&prefix))
            .collect());
    }
    Err(format!(
        "Selected path is missing or contains no supported audio files: {selected_path}"
    ))
}

fn index_audio_tree(
    nodes: &[SampleTreeNode],
    files: &mut BTreeSet<String>,
    directories: &mut BTreeSet<String>,
) {
    for node in nodes {
        if node.is_directory {
            directories.insert(node.path.clone());
            index_audio_tree(&node.children, files, directories);
        } else {
            files.insert(node.path.clone());
        }
    }
}

fn safe_regular_file(root: &Path, relative_path: &str) -> Result<std::path::PathBuf, String> {
    let relative_path = SampleRelativePath::new(relative_path)?;
    let components: Vec<_> = relative_path.as_str().split('/').collect();
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        let metadata = fs::symlink_metadata(&current)
            .map_err(|error| format!("Cannot inspect selected file: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err("Selected sample path contains a symbolic link".to_owned());
        }
        if index + 1 == components.len() {
            if !metadata.is_file() {
                return Err("Selected sample is no longer a regular file".to_owned());
            }
        } else if !metadata.is_dir() {
            return Err("Selected sample path contains a non-directory component".to_owned());
        }
    }

    let canonical = fs::canonicalize(&current)
        .map_err(|error| format!("Cannot resolve selected sample path: {error}"))?;
    if !canonical.starts_with(root) {
        return Err("Selected sample path resolves outside its storage root".to_owned());
    }
    let metadata = fs::symlink_metadata(&canonical)
        .map_err(|error| format!("Cannot recheck selected sample: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("Selected sample is not a regular file".to_owned());
    }
    Ok(canonical)
}

fn storage_label(storage: CleanupStorage) -> &'static str {
    match storage {
        CleanupStorage::Internal => "internal",
        CleanupStorage::External => "external",
    }
}

fn filter_unused_tree(
    nodes: &[super::models::SampleTreeNode],
    used_paths: &BTreeSet<String>,
    storage: CleanupStorage,
    file_count: &mut usize,
) -> Result<Vec<UnusedSampleTreeNode>, String> {
    let mut unused_nodes = Vec::new();
    for node in nodes {
        if node.is_directory {
            let children = filter_unused_tree(&node.children, used_paths, storage, file_count)?;
            if children.is_empty() {
                continue;
            }
            let size_bytes = children
                .iter()
                .fold(0_u64, |total, child| total.saturating_add(child.size_bytes));
            unused_nodes.push(UnusedSampleTreeNode {
                name: node.name.clone(),
                path: node.path.clone(),
                is_directory: true,
                size_bytes,
                children,
            });
        } else {
            let sample = UnusedSample {
                storage,
                relative_path: SampleRelativePath::new(&node.path)?,
                size_bytes: node.size_bytes,
            };
            if used_paths.contains(sample.relative_path.as_str()) {
                continue;
            }
            *file_count += 1;
            unused_nodes.push(UnusedSampleTreeNode {
                name: node.name.clone(),
                path: sample.relative_path.as_str().to_owned(),
                is_directory: false,
                size_bytes: sample.size_bytes,
                children: Vec::new(),
            });
        }
    }
    Ok(unused_nodes)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::*;

    fn make_roots(s4_root: &Path, usb_root: &Path) {
        fs::create_dir(s4_root.join("SAMPLES")).unwrap();
        fs::create_dir(s4_root.join("PROJECTS")).unwrap();
        fs::create_dir_all(usb_root).unwrap();
    }

    fn write_project(s4_root: &Path, name: &str, contents: &str) {
        let project = s4_root.join("PROJECTS").join(format!("{name}.s4project"));
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("project.json"), contents).unwrap();
    }

    fn file_paths(nodes: &[UnusedSampleTreeNode]) -> Vec<String> {
        let mut paths = Vec::new();
        for node in nodes {
            if node.is_directory {
                paths.extend(file_paths(&node.children));
            } else {
                paths.push(node.path.clone());
            }
        }
        paths
    }

    #[test]
    fn scans_default_namespaces_across_projects_and_filters_only_exact_audio_references() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir_all(s4.path().join("SAMPLES/Nested")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kick.wav"), b"kick").unwrap();
        fs::write(s4.path().join("SAMPLES/Nested/Used.flac"), b"used").unwrap();
        fs::write(s4.path().join("SAMPLES/Nested/Unused.wav"), b"unused").unwrap();
        fs::write(s4.path().join("SAMPLES/Nested/License.rtf"), b"not audio").unwrap();
        fs::create_dir_all(usb.path().join("Packs")).unwrap();
        fs::write(usb.path().join("Packs/Used.wav"), b"used usb").unwrap();
        fs::write(usb.path().join("Packs/Unused.flac"), b"unused usb").unwrap();
        write_project(
            s4.path(),
            "First",
            r#"{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Kick.wav"},"again":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Kick.wav"},"usb":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/03_USB_DRIVE/Packs/Used.wav"},"missing":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Missing.wav"}}"#,
        );
        write_project(
            s4.path(),
            "Nested",
            r#"{"sample":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Nested/Used.flac"},"unrelated":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/OTHER/Nested/Unused.wav"}}"#,
        );

        let scan =
            scan_unused_samples(s4.path(), Some(usb.path()), "02_USER", "03_USB_DRIVE").unwrap();

        assert_eq!(scan.internal_file_count, 1);
        assert_eq!(file_paths(&scan.internal_tree), vec!["Nested/Unused.wav"]);
        assert_eq!(scan.internal_tree[0].size_bytes, 6);
        assert_eq!(scan.external_file_count, 1);
        assert_eq!(file_paths(&scan.external_tree), vec!["Packs/Unused.flac"]);
    }

    #[test]
    fn unused_sample_scan_skips_double_underscore_macosx_directories_in_both_storage_locations() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir_all(s4.path().join("SAMPLES/__MACOSX/Nested/__MACOSX")).unwrap();
        fs::create_dir_all(usb.path().join("__MACOSX/Nested")).unwrap();
        fs::write(s4.path().join("SAMPLES/Keep.wav"), b"keep").unwrap();
        fs::write(s4.path().join("SAMPLES/__MACOSX/Hidden.wav"), b"hidden").unwrap();
        fs::write(
            s4.path().join("SAMPLES/__MACOSX/Nested/__MACOSX/Deep.flac"),
            b"deep",
        )
        .unwrap();
        fs::write(usb.path().join("Visible.flac"), b"visible").unwrap();
        fs::write(usb.path().join("__MACOSX/Hidden.wav"), b"hidden").unwrap();
        fs::write(usb.path().join("__MACOSX/Nested/Deep.wav"), b"deep").unwrap();

        let scan =
            scan_unused_samples(s4.path(), Some(usb.path()), "02_USER", "03_USB_DRIVE").unwrap();

        assert_eq!(file_paths(&scan.internal_tree), vec!["Keep.wav"]);
        assert_eq!(scan.internal_file_count, 1);
        assert_eq!(file_paths(&scan.external_tree), vec!["Visible.flac"]);
        assert_eq!(scan.external_file_count, 1);
    }

    #[test]
    fn custom_storage_names_are_matched_without_treating_defaults_as_used() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::write(s4.path().join("SAMPLES/Internal.wav"), b"internal").unwrap();
        fs::write(s4.path().join("SAMPLES/Other.wav"), b"other").unwrap();
        fs::write(usb.path().join("External.wav"), b"external").unwrap();
        fs::write(usb.path().join("Other.wav"), b"other").unwrap();
        write_project(
            s4.path(),
            "Custom",
            r#"{"one":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Internal.wav"},"two":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/USB_BANK/External.wav"},"default":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/Other.wav"}}"#,
        );

        let scan =
            scan_unused_samples(s4.path(), Some(usb.path()), "USER_BANK", "USB_BANK").unwrap();

        assert_eq!(file_paths(&scan.internal_tree), vec!["Other.wav"]);
        assert_eq!(file_paths(&scan.external_tree), vec!["Other.wav"]);
    }

    #[test]
    fn cleanup_excludes_nested_poly_and_tape_references_with_custom_namespaces() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::write(s4.path().join("SAMPLES/Poly.wav"), b"poly").unwrap();
        fs::write(s4.path().join("SAMPLES/Disc.wav"), b"disc").unwrap();
        fs::write(s4.path().join("SAMPLES/Tape.wav"), b"tape").unwrap();
        fs::write(s4.path().join("SAMPLES/Outside.wav"), b"outside").unwrap();
        fs::write(usb.path().join("External.wav"), b"external").unwrap();
        fs::write(usb.path().join("TapeExternal.wav"), b"tape external").unwrap();
        write_project(
            s4.path(),
            "PolyReferences",
            r#"{"data":[{"material":{"poly":{"sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Poly.wav","voices":[{"sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Poly.wav"}]}}},{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Disc.wav"}},{"material":{"poly":{"layers":[[{"sample_path":"/tmp/S-4/browser/SAMPLES/USB_BANK/External.wav"}]]}}},{"material":{"tape":{"sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Tape.wav","tracks":[[{"sample_path":"/tmp/S-4/browser/SAMPLES/USB_BANK/TapeExternal.wav"}]]}}}],"sample_path":"/tmp/S-4/browser/SAMPLES/USER_BANK/Outside.wav"}"#,
        );

        let scan =
            scan_unused_samples(s4.path(), Some(usb.path()), "USER_BANK", "USB_BANK").unwrap();

        assert_eq!(file_paths(&scan.internal_tree), vec!["Outside.wav"]);
        assert!(scan.external_tree.is_empty());
    }

    #[test]
    fn scans_and_deletes_internal_samples_without_a_usb_root() {
        let s4 = tempdir().unwrap();
        fs::create_dir(s4.path().join("SAMPLES")).unwrap();
        fs::create_dir(s4.path().join("PROJECTS")).unwrap();
        fs::write(s4.path().join("SAMPLES/Unused.wav"), b"audio").unwrap();

        let scan = scan_unused_samples(s4.path(), None, "02_USER", "03_USB_DRIVE").unwrap();

        assert_eq!(file_paths(&scan.internal_tree), vec!["Unused.wav"]);
        assert!(scan.external_tree.is_empty());
        assert_eq!(scan.external_file_count, 0);

        let result = delete_unused_samples(
            s4.path(),
            None,
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::Internal,
                relative_path: "Unused.wav".to_owned(),
            }],
            true,
            |_| {},
        )
        .unwrap();

        assert_eq!(result.deleted_paths.len(), 1);
        assert!(!s4.path().join("SAMPLES/Unused.wav").exists());
    }

    #[test]
    fn refuses_usb_cleanup_without_a_valid_s4_root() {
        let usb = tempdir().unwrap();
        fs::write(usb.path().join("Unused.wav"), b"audio").unwrap();

        let missing_s4_root = usb.path().join("missing-s4-root");
        let scan = scan_unused_samples(
            &missing_s4_root,
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
        );

        assert!(scan.is_err());

        let result = delete_unused_samples(
            &missing_s4_root,
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::External,
                relative_path: "Unused.wav".to_owned(),
            }],
            true,
            |_| {},
        );

        assert!(result.is_err());
        assert!(usb.path().join("Unused.wav").is_file());
    }

    #[test]
    fn skips_a_file_referenced_after_the_user_reviewed_it() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::write(s4.path().join("SAMPLES/NewlyUsed.wav"), b"audio").unwrap();
        write_project(s4.path(), "Track", r#"{"disc":{"library_sample_path":""}}"#);
        let scan =
            scan_unused_samples(s4.path(), Some(usb.path()), "02_USER", "03_USB_DRIVE").unwrap();
        assert_eq!(file_paths(&scan.internal_tree), vec!["NewlyUsed.wav"]);
        fs::write(
            s4.path().join("PROJECTS/Track.s4project/project.json"),
            r#"{"disc":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/02_USER/NewlyUsed.wav"}}"#,
        )
        .unwrap();

        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::Internal,
                relative_path: "NewlyUsed.wav".to_owned(),
            }],
            true,
            |_| {},
        )
        .unwrap();

        assert!(result.deleted_paths.is_empty());
        assert_eq!(result.skipped_referenced_paths.len(), 1);
        assert_eq!(
            result.skipped_referenced_paths[0].relative_path,
            "NewlyUsed.wav"
        );
        assert!(s4.path().join("SAMPLES/NewlyUsed.wav").is_file());
    }

    #[test]
    fn rejects_traversal_and_deletes_only_audio_descendants_of_selected_folders() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir(s4.path().join("SAMPLES/Folder")).unwrap();
        fs::write(s4.path().join("SAMPLES/Folder/kick.wav"), b"audio").unwrap();
        fs::write(s4.path().join("SAMPLES/Folder/notes.txt"), b"not audio").unwrap();
        fs::write(s4.path().join("outside.wav"), b"outside").unwrap();

        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[
                CleanupSelection {
                    storage: CleanupStorage::Internal,
                    relative_path: "../outside.wav".to_owned(),
                },
                CleanupSelection {
                    storage: CleanupStorage::Internal,
                    relative_path: "Missing.wav".to_owned(),
                },
                CleanupSelection {
                    storage: CleanupStorage::Internal,
                    relative_path: "Folder".to_owned(),
                },
            ],
            true,
            |_| {},
        )
        .unwrap();

        assert_eq!(result.deleted_paths.len(), 1);
        assert_eq!(result.deleted_paths[0].relative_path, "Folder/kick.wav");
        assert_eq!(result.failed_items.len(), 2);
        assert!(result
            .failed_items
            .iter()
            .any(|item| item.relative_path == "../outside.wav"));
        assert!(result
            .failed_items
            .iter()
            .any(|item| item.relative_path == "Missing.wav"));
        assert!(!s4.path().join("SAMPLES/Folder/kick.wav").exists());
        assert!(s4.path().join("SAMPLES/Folder").is_dir());
        assert!(s4.path().join("SAMPLES/Folder/notes.txt").is_file());
        assert!(s4.path().join("outside.wav").is_file());
    }

    #[test]
    fn optionally_removes_empty_cleanup_folder_ancestors() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir_all(s4.path().join("SAMPLES/Kit/OneShots")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/OneShots/kick.wav"), b"audio").unwrap();

        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::Internal,
                relative_path: "Kit".to_owned(),
            }],
            true,
            |_| {},
        )
        .unwrap();

        assert_eq!(result.deleted_empty_folders.len(), 2);
        assert!(!s4.path().join("SAMPLES/Kit").exists());
        assert!(s4.path().join("SAMPLES").is_dir());
    }

    #[test]
    fn keeps_empty_cleanup_folders_when_removal_is_disabled() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::create_dir_all(s4.path().join("SAMPLES/Kit")).unwrap();
        fs::write(s4.path().join("SAMPLES/Kit/kick.wav"), b"audio").unwrap();

        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::Internal,
                relative_path: "Kit".to_owned(),
            }],
            false,
            |_| {},
        )
        .unwrap();

        assert!(result.deleted_empty_folders.is_empty());
        assert!(s4.path().join("SAMPLES/Kit").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_samples_and_preserves_the_link_target() {
        use std::os::unix::fs::symlink;

        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("outside.wav"), b"audio").unwrap();
        symlink(
            outside.path().join("outside.wav"),
            s4.path().join("SAMPLES/linked.wav"),
        )
        .unwrap();

        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[CleanupSelection {
                storage: CleanupStorage::Internal,
                relative_path: "linked.wav".to_owned(),
            }],
            true,
            |_| {},
        )
        .unwrap();

        assert!(result.deleted_paths.is_empty());
        assert_eq!(result.failed_items.len(), 1);
        assert!(fs::symlink_metadata(s4.path().join("SAMPLES/linked.wav"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.path().join("outside.wav").is_file());
    }

    #[test]
    fn reports_partial_file_failures_and_continues_with_safe_candidates() {
        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        fs::write(s4.path().join("SAMPLES/A.wav"), b"audio a").unwrap();
        fs::write(s4.path().join("SAMPLES/B.wav"), b"audio b").unwrap();

        let mut changed_candidate = false;
        let result = delete_unused_samples(
            s4.path(),
            Some(usb.path()),
            "02_USER",
            "03_USB_DRIVE",
            &[
                CleanupSelection {
                    storage: CleanupStorage::Internal,
                    relative_path: "A.wav".to_owned(),
                },
                CleanupSelection {
                    storage: CleanupStorage::Internal,
                    relative_path: "B.wav".to_owned(),
                },
            ],
            true,
            |progress| {
                if progress.current_item == "internal/A.wav" && !changed_candidate {
                    changed_candidate = true;
                    let path = s4.path().join("SAMPLES/A.wav");
                    fs::remove_file(&path).unwrap();
                    fs::create_dir(path).unwrap();
                }
            },
        )
        .unwrap();

        assert_eq!(result.failed_items.len(), 1);
        assert_eq!(result.failed_items[0].relative_path, "A.wav");
        assert_eq!(result.deleted_paths.len(), 1);
        assert_eq!(result.deleted_paths[0].relative_path, "B.wav");
        assert!(s4.path().join("SAMPLES/A.wav").is_dir());
        assert!(!s4.path().join("SAMPLES/B.wav").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_in_either_audio_tree() {
        use std::os::unix::fs::symlink;

        let s4 = tempdir().unwrap();
        let usb = tempdir().unwrap();
        make_roots(s4.path(), usb.path());
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("outside.wav"), b"audio").unwrap();
        symlink(outside.path(), s4.path().join("SAMPLES/linked")).unwrap();
        assert!(
            scan_unused_samples(s4.path(), Some(usb.path()), "02_USER", "03_USB_DRIVE").is_err()
        );

        fs::remove_file(s4.path().join("SAMPLES/linked")).unwrap();
        symlink(outside.path(), usb.path().join("linked")).unwrap();
        assert!(
            scan_unused_samples(s4.path(), Some(usb.path()), "02_USER", "03_USB_DRIVE").is_err()
        );
    }
}
