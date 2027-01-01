use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::paths::logical_sample_reference;

pub const DEFAULT_INTERNAL_STORAGE_FOLDER: &str = "02_USER";
pub const DEFAULT_EXTERNAL_STORAGE_FOLDER: &str = "03_USB_DRIVE";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StorageFolderSegment(String);

impl StorageFolderSegment {
    pub fn new(value: String) -> Result<Self, String> {
        let reserved_windows_name = value
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let is_reserved = matches!(
            reserved_windows_name.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        );
        let has_unsafe_character = value.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
        });

        if value.is_empty()
            || value.trim() != value
            || value == "."
            || value == ".."
            || value.ends_with('.')
            || has_unsafe_character
            || is_reserved
        {
            return Err(
                "Storage folder name must be one non-empty, path-safe folder segment".to_owned(),
            );
        }

        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn default_internal() -> Self {
        Self(DEFAULT_INTERNAL_STORAGE_FOLDER.to_owned())
    }

    pub fn default_external() -> Self {
        Self(DEFAULT_EXTERNAL_STORAGE_FOLDER.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SampleRelativePath(String);

impl SampleRelativePath {
    pub fn new(value: impl AsRef<str>) -> Result<Self, String> {
        let value = value.as_ref();
        if value.is_empty() || value.contains('\0') {
            return Err("Sample path must not be empty or contain NUL".to_owned());
        }

        let normalized = value.replace('\\', "/");
        if normalized.starts_with('/') || normalized.as_bytes().get(1) == Some(&b':') {
            return Err("Sample path must be relative to SAMPLES".to_owned());
        }

        let mut components = Vec::new();
        for component in normalized.split('/').filter(|part| !part.is_empty()) {
            if component == "." || component == ".." {
                return Err("Sample path cannot contain traversal components".to_owned());
            }
            if component.contains(':') || component.chars().any(char::is_control) {
                return Err(
                    format!("Sample path contains an unsafe component: {component}").to_owned(),
                );
            }
            components.push(component);
        }

        if components.is_empty() {
            return Err("Sample path must identify a file or folder".to_owned());
        }

        Ok(Self(components.join("/")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UsbRelativeDestination(SampleRelativePath);

impl UsbRelativeDestination {
    pub fn new(value: impl AsRef<str>) -> Result<Self, String> {
        SampleRelativePath::new(value).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct S4DeviceRoot(PathBuf);

impl S4DeviceRoot {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UsbRoot(PathBuf);

impl UsbRoot {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleMapping {
    pub source: SampleRelativePath,
    pub destination: UsbRelativeDestination,
    pub old_reference: String,
    pub new_reference: String,
}

impl SampleMapping {
    pub fn new(
        source: SampleRelativePath,
        destination: UsbRelativeDestination,
        internal_folder: &StorageFolderSegment,
        external_folder: &StorageFolderSegment,
    ) -> Self {
        let old_reference = logical_sample_reference(internal_folder, &source);
        let new_reference = logical_sample_reference(
            external_folder,
            &SampleRelativePath(destination.as_str().to_owned()),
        );

        Self {
            source,
            destination,
            old_reference,
            new_reference,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleTreeNode {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub size_bytes: u64,
    pub children: Vec<SampleTreeNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStorage {
    Internal,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedSample {
    pub storage: CleanupStorage,
    pub relative_path: SampleRelativePath,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedSampleTreeNode {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub size_bytes: u64,
    pub children: Vec<UnusedSampleTreeNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedSampleScan {
    pub internal_tree: Vec<UnusedSampleTreeNode>,
    pub external_tree: Vec<UnusedSampleTreeNode>,
    pub internal_file_count: usize,
    pub external_file_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupSelection {
    pub storage: CleanupStorage,
    pub relative_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupItem {
    pub storage: CleanupStorage,
    pub relative_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupFailedItem {
    pub storage: CleanupStorage,
    pub relative_path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupDeletionResult {
    pub deleted_paths: Vec<CleanupItem>,
    pub skipped_referenced_paths: Vec<CleanupItem>,
    pub failed_items: Vec<CleanupFailedItem>,
    pub deleted_empty_folders: Vec<CleanupItem>,
    pub empty_folder_errors: Vec<CleanupFailedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupProgress {
    pub stage: String,
    pub current_item: String,
    pub completed_items: usize,
    pub total_items: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionResolution {
    Skip,
    Rename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCopyStatus {
    Pending,
    Copying,
    Committed,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceDeletionStatus {
    NotEligible,
    Pending,
    Deleting,
    Deleted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedSample {
    pub mapping: SampleMapping,
    pub requested_destination: UsbRelativeDestination,
    pub size_bytes: u64,
    pub collision_reason: Option<String>,
    pub collision_resolution: Option<CollisionResolution>,
    pub copy_status: FileCopyStatus,
    pub sha256: Option<String>,
    pub error: Option<String>,
    pub deletion_status: SourceDeletionStatus,
    pub deletion_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceReplacement {
    pub old_path: String,
    pub new_path: String,
    pub occurrences: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectUpdatePreview {
    pub project_relative_path: String,
    pub replacements: Vec<ReferenceReplacement>,
    pub status: ProjectUpdateStatus,
    pub backup_path: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectUpdateStatus {
    Pending,
    Updating,
    Updated,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    pub plan_id: String,
    pub stage: String,
    pub current_item: String,
    pub completed_items: usize,
    pub total_items: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferPlanStatus {
    Draft,
    Approved,
    Copying,
    CopyFailed,
    CopiesVerified,
    UpdatingProjects,
    ProjectUpdateFailed,
    ReadyForDeletion,
    DeletingSources,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferPlan {
    pub schema_version: u32,
    pub id: String,
    pub created_at_unix_ms: u64,
    pub s4_root: S4DeviceRoot,
    pub usb_root: UsbRoot,
    pub internal_storage_folder: StorageFolderSegment,
    pub external_storage_folder: StorageFolderSegment,
    pub destination_folder: String,
    pub files: Vec<PlannedSample>,
    pub project_updates: Vec<ProjectUpdatePreview>,
    pub total_bytes: u64,
    pub status: TransferPlanStatus,
    pub errors: Vec<String>,
    #[serde(default)]
    pub deleted_empty_folders: Vec<String>,
    #[serde(default)]
    pub empty_folder_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferPlanSummary {
    pub id: String,
    pub status: Option<TransferPlanStatus>,
    pub created_at_unix_ms: Option<u64>,
    pub s4_root: Option<String>,
    pub usb_root: Option<String>,
    pub internal_storage_folder: Option<String>,
    pub external_storage_folder: Option<String>,
    pub total_bytes: u64,
    pub file_count: usize,
    pub committed_file_count: usize,
    pub failed_step_count: usize,
    pub affected_project_count: usize,
    pub backup_paths: Vec<String>,
    pub errors: Vec<String>,
    pub load_error: Option<String>,
}

impl TransferPlan {
    pub fn draft_with_defaults(id: String, s4_root: S4DeviceRoot, usb_root: UsbRoot) -> Self {
        Self::draft(
            id,
            s4_root,
            usb_root,
            StorageFolderSegment::default_internal(),
            StorageFolderSegment::default_external(),
        )
    }

    pub fn draft(
        id: String,
        s4_root: S4DeviceRoot,
        usb_root: UsbRoot,
        internal_storage_folder: StorageFolderSegment,
        external_storage_folder: StorageFolderSegment,
    ) -> Self {
        let created_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64;

        Self {
            schema_version: 1,
            id,
            created_at_unix_ms,
            s4_root,
            usb_root,
            internal_storage_folder,
            external_storage_folder,
            destination_folder: String::new(),
            files: Vec::new(),
            project_updates: Vec::new(),
            total_bytes: 0,
            status: TransferPlanStatus::Draft,
            errors: Vec::new(),
            deleted_empty_folders: Vec::new(),
            empty_folder_errors: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_separators_and_duplicate_separators() {
        let path = SampleRelativePath::new(r"Drums\\Kicks\kick.wav").unwrap();

        assert_eq!(path.as_str(), "Drums/Kicks/kick.wav");
    }

    #[test]
    fn rejects_empty_absolute_and_traversal_paths() {
        for unsafe_path in [
            "",
            "../escape.wav",
            "Folder/../../escape.wav",
            "/tmp/file.wav",
            r"C:\\file.wav",
            r"\\server\share\file.wav",
            "bad\0path.wav",
        ] {
            assert!(
                SampleRelativePath::new(unsafe_path).is_err(),
                "{unsafe_path}"
            );
        }
    }

    #[test]
    fn validates_storage_folder_segments() {
        assert_eq!(
            StorageFolderSegment::new("02_USER".to_owned())
                .unwrap()
                .as_str(),
            "02_USER"
        );
        assert!(StorageFolderSegment::new("Custom USB".to_owned()).is_ok());
        assert_eq!(StorageFolderSegment::default_internal().as_str(), "02_USER");
        assert_eq!(
            StorageFolderSegment::default_external().as_str(),
            "03_USB_DRIVE"
        );

        for unsafe_name in [
            "",
            "..",
            "folder/name",
            r"folder\name",
            " name",
            "name.",
            "CON",
        ] {
            assert!(StorageFolderSegment::new(unsafe_name.to_owned()).is_err());
        }
    }

    #[test]
    fn mapping_uses_custom_namespaces_and_destination_path() {
        let mapping = SampleMapping::new(
            SampleRelativePath::new("Collection/source.wav").unwrap(),
            UsbRelativeDestination::new("Archive/renamed.wav").unwrap(),
            &StorageFolderSegment::new("INTERNAL".to_owned()).unwrap(),
            &StorageFolderSegment::new("USB".to_owned()).unwrap(),
        );

        assert_eq!(
            mapping.old_reference,
            "/tmp/S-4/browser/SAMPLES/INTERNAL/Collection/source.wav"
        );
        assert_eq!(
            mapping.new_reference,
            "/tmp/S-4/browser/SAMPLES/USB/Archive/renamed.wav"
        );
    }
}
