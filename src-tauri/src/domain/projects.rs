use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::models::{
    ProjectUpdatePreview, ProjectUpdateStatus, ReferenceReplacement, SampleMapping,
    SampleRelativePath, StorageFolderSegment,
};

pub fn scan_used_sample_paths(
    projects_root: &Path,
    internal_storage_folder: &StorageFolderSegment,
    external_storage_folder: &StorageFolderSegment,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let metadata = fs::symlink_metadata(projects_root)
        .map_err(|error| format!("Cannot access PROJECTS folder: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("PROJECTS must be a real directory".to_owned());
    }

    let internal_prefix = format!(
        "/tmp/S-4/browser/SAMPLES/{}/",
        internal_storage_folder.as_str()
    );
    let external_prefix = format!(
        "/tmp/S-4/browser/SAMPLES/{}/",
        external_storage_folder.as_str()
    );
    let mut project_files = Vec::new();
    collect_project_files(projects_root, projects_root, &mut project_files)?;
    project_files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut internal_paths = BTreeSet::new();
    let mut external_paths = BTreeSet::new();
    for (relative_path, absolute_path) in project_files {
        let contents = fs::read(&absolute_path)
            .map_err(|error| format!("Cannot read project {relative_path}: {error}"))?;
        let json: Value = serde_json::from_slice(&contents)
            .map_err(|error| format!("Invalid project JSON at {relative_path}: {error}"))?;
        collect_used_references(
            &json,
            &internal_prefix,
            &external_prefix,
            &mut internal_paths,
            &mut external_paths,
        );
    }

    Ok((internal_paths, external_paths))
}

fn collect_used_references(
    value: &Value,
    internal_prefix: &str,
    external_prefix: &str,
    internal_paths: &mut BTreeSet<String>,
    external_paths: &mut BTreeSet<String>,
) {
    visit_supported_references(value, false, &mut |reference| {
        insert_used_reference(reference, internal_prefix, internal_paths);
        insert_used_reference(reference, external_prefix, external_paths);
    });
}

fn insert_used_reference(reference: &str, prefix: &str, paths: &mut BTreeSet<String>) {
    if let Some(relative_path) = reference.strip_prefix(prefix) {
        if let Ok(relative_path) = SampleRelativePath::new(relative_path) {
            paths.insert(relative_path.as_str().to_owned());
        }
    }
}

fn visit_supported_references(
    value: &Value,
    inside_supported_device: bool,
    visitor: &mut impl FnMut(&str),
) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if is_supported_sample_path_key(key, inside_supported_device) {
                    if let Some(reference) = child.as_str() {
                        visitor(reference);
                    }
                }
                let child_inside_supported_device = inside_supported_device
                    || (is_supported_device_key(key) && matches!(child, Value::Object(_)));
                visit_supported_references(child, child_inside_supported_device, visitor);
            }
        }
        Value::Array(values) => {
            for child in values {
                visit_supported_references(child, inside_supported_device, visitor);
            }
        }
        _ => {}
    }
}

fn is_supported_device_key(key: &str) -> bool {
    matches!(key, "poly" | "tape")
}

fn is_supported_sample_path_key(key: &str, inside_supported_device: bool) -> bool {
    key == "library_sample_path" || (inside_supported_device && key == "sample_path")
}

pub fn scan_project_references(
    projects_root: &Path,
    mappings: &[SampleMapping],
) -> Result<Vec<ProjectUpdatePreview>, String> {
    let metadata = fs::symlink_metadata(projects_root)
        .map_err(|error| format!("Cannot access PROJECTS folder: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("PROJECTS must be a real directory".to_owned());
    }

    let replacements: HashMap<_, _> = mappings
        .iter()
        .map(|mapping| (mapping.old_reference.clone(), mapping.new_reference.clone()))
        .collect();
    let mut project_files = Vec::new();
    collect_project_files(projects_root, projects_root, &mut project_files)?;
    project_files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut previews = Vec::new();
    for (relative_path, absolute_path) in project_files {
        let content = fs::read(&absolute_path)
            .map_err(|error| format!("Cannot read project {}: {error}", relative_path))?;
        let json: Value = serde_json::from_slice(&content)
            .map_err(|error| format!("Invalid project JSON at {relative_path}: {error}"))?;
        let mut counts = BTreeMap::new();
        collect_matching_references(&json, &replacements, &mut counts);
        if !counts.is_empty() {
            let replacements = counts
                .into_iter()
                .map(|((old_path, new_path), occurrences)| ReferenceReplacement {
                    old_path,
                    new_path,
                    occurrences,
                })
                .collect();
            previews.push(ProjectUpdatePreview {
                project_relative_path: relative_path,
                replacements,
                status: ProjectUpdateStatus::Pending,
                backup_path: None,
                error: None,
            });
        }
    }

    Ok(previews)
}

fn collect_project_files(
    projects_root: &Path,
    current: &Path,
    project_files: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(current)
        .map_err(|error| format!("Cannot scan project folder {}: {error}", current.display()))?
        .map(|entry| entry.map_err(|error| format!("Cannot read project folder entry: {error}")))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name().to_string_lossy().to_lowercase());

    for entry in entries {
        let metadata = fs::symlink_metadata(entry.path()).map_err(|error| {
            format!(
                "Cannot inspect project entry {}: {error}",
                entry.path().display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Symbolic links are not allowed in PROJECTS: {}",
                entry.path().display()
            ));
        }

        if metadata.is_dir() {
            if entry.file_name().to_string_lossy().ends_with(".s4project") {
                let project_json = entry.path().join("project.json");
                match fs::symlink_metadata(&project_json) {
                    Ok(project_metadata) if project_metadata.file_type().is_symlink() => {
                        return Err(format!(
                            "Project JSON cannot be a symlink: {}",
                            project_json.display()
                        ));
                    }
                    Ok(project_metadata) if project_metadata.is_file() => {
                        let relative = project_json
                            .strip_prefix(projects_root)
                            .map_err(|error| format!("Invalid project-relative path: {error}"))?;
                        project_files.push((path_to_slash_string(relative)?, project_json));
                    }
                    Ok(_) => {
                        return Err(format!(
                            "Project JSON is not a file: {}",
                            project_json.display()
                        ))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(format!(
                            "Cannot inspect {}: {error}",
                            project_json.display()
                        ))
                    }
                }
            }
            collect_project_files(projects_root, &entry.path(), project_files)?;
        } else if !metadata.is_file() {
            return Err(format!(
                "Unsupported filesystem entry in PROJECTS: {}",
                entry.path().display()
            ));
        }
    }

    Ok(())
}

fn path_to_slash_string(path: &Path) -> Result<String, String> {
    path.components()
        .map(|component| {
            component
                .as_os_str()
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| "Project paths must use valid UTF-8 names".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

fn collect_matching_references(
    value: &Value,
    replacements: &HashMap<String, String>,
    counts: &mut BTreeMap<(String, String), usize>,
) {
    visit_supported_references(value, false, &mut |old_path| {
        if let Some(new_path) = replacements.get(old_path) {
            *counts
                .entry((old_path.to_owned(), new_path.clone()))
                .or_default() += 1;
        }
    });
}

pub fn rewrite_library_sample_paths(
    contents: &[u8],
    replacements: &HashMap<String, String>,
) -> Result<(Vec<u8>, BTreeMap<String, usize>), String> {
    let _: Value = serde_json::from_slice(contents)
        .map_err(|error| format!("Project JSON is invalid: {error}"))?;
    let mut parser = JsonPathRewriter {
        contents,
        replacements,
        offset: 0,
        counts: BTreeMap::new(),
        edits: Vec::new(),
    };
    parser.parse_value(false, false)?;
    parser.skip_whitespace();
    if parser.offset != contents.len() {
        return Err("Project JSON contains trailing data".to_owned());
    }

    let mut rewritten = contents.to_vec();
    let counts = std::mem::take(&mut parser.counts);
    let edits = std::mem::take(&mut parser.edits);
    for (range, replacement) in edits.into_iter().rev() {
        rewritten.splice(range, replacement);
    }
    Ok((rewritten, counts))
}

struct JsonPathRewriter<'a> {
    contents: &'a [u8],
    replacements: &'a HashMap<String, String>,
    offset: usize,
    counts: BTreeMap<String, usize>,
    edits: Vec<(Range<usize>, Vec<u8>)>,
}

impl JsonPathRewriter<'_> {
    fn parse_value(
        &mut self,
        inside_supported_device: bool,
        is_sample_reference: bool,
    ) -> Result<(), String> {
        self.skip_whitespace();
        match self.contents.get(self.offset).copied() {
            Some(b'{') => self.parse_object(inside_supported_device),
            Some(b'[') => self.parse_array(inside_supported_device),
            Some(b'"') => {
                let (value, range) = self.parse_string()?;
                if is_sample_reference {
                    *self.counts.entry(value.clone()).or_default() += 1;
                    if let Some(replacement) = self.replacements.get(&value) {
                        let replacement = serde_json::to_vec(replacement).map_err(|error| {
                            format!("Cannot encode updated sample path: {error}")
                        })?;
                        self.edits.push((range, replacement));
                    }
                }
                Ok(())
            }
            Some(_) => self.parse_primitive(),
            None => Err("Unexpected end of project JSON".to_owned()),
        }
    }

    fn parse_object(&mut self, inside_supported_device: bool) -> Result<(), String> {
        self.offset += 1;
        self.skip_whitespace();
        if self.consume_if(b'}') {
            return Ok(());
        }

        loop {
            self.skip_whitespace();
            let (key, _) = self.parse_string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            let child_inside_supported_device = inside_supported_device
                || (is_supported_device_key(&key) && self.peek() == Some(b'{'));
            self.parse_value(
                child_inside_supported_device,
                is_supported_sample_path_key(&key, inside_supported_device),
            )?;
            self.skip_whitespace();
            if self.consume_if(b'}') {
                return Ok(());
            }
            self.expect(b',')?;
        }
    }

    fn parse_array(&mut self, inside_poly: bool) -> Result<(), String> {
        self.offset += 1;
        self.skip_whitespace();
        if self.consume_if(b']') {
            return Ok(());
        }

        loop {
            self.parse_value(inside_poly, false)?;
            self.skip_whitespace();
            if self.consume_if(b']') {
                return Ok(());
            }
            self.expect(b',')?;
        }
    }

    fn parse_string(&mut self) -> Result<(String, Range<usize>), String> {
        self.skip_whitespace();
        if self.contents.get(self.offset) != Some(&b'"') {
            return Err("Expected a JSON string".to_owned());
        }
        let start = self.offset;
        self.offset += 1;
        while let Some(byte) = self.contents.get(self.offset).copied() {
            match byte {
                b'\\' => {
                    self.offset = (self.offset + 2).min(self.contents.len());
                }
                b'"' => {
                    self.offset += 1;
                    let range = start..self.offset;
                    let value = serde_json::from_slice(&self.contents[range.clone()])
                        .map_err(|error| format!("Cannot decode project JSON string: {error}"))?;
                    return Ok((value, range));
                }
                _ => self.offset += 1,
            }
        }
        Err("Unterminated JSON string".to_owned())
    }

    fn parse_primitive(&mut self) -> Result<(), String> {
        let start = self.offset;
        while let Some(byte) = self.contents.get(self.offset).copied() {
            if matches!(byte, b',' | b']' | b'}' | b' ' | b'\n' | b'\r' | b'\t') {
                break;
            }
            self.offset += 1;
        }
        if self.offset == start {
            return Err("Invalid project JSON value".to_owned());
        }
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        while self
            .contents
            .get(self.offset)
            .is_some_and(|byte| matches!(*byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.offset += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.contents.get(self.offset).copied()
    }

    fn consume_if(&mut self, expected: u8) -> bool {
        if self.contents.get(self.offset) == Some(&expected) {
            self.offset += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        if self.consume_if(expected) {
            Ok(())
        } else {
            Err("Unexpected token in project JSON".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::*;
    use crate::domain::{
        SampleMapping, SampleRelativePath, StorageFolderSegment, UsbRelativeDestination,
    };

    fn make_project_root(path: &Path) {
        fs::create_dir_all(path.join("Artist/Track.s4project")).unwrap();
    }

    #[test]
    fn previews_only_exact_selected_paths_with_repeated_nested_references() {
        let projects = tempdir().unwrap();
        make_project_root(projects.path());
        let project_path = projects.path().join("Artist/Track.s4project/project.json");
        fs::write(
            project_path,
            r#"{"one":{"library_sample_path":"/tmp/S-4/browser/SAMPLES/CUSTOM/Kit/kick.wav"},"two":[{"library_sample_path":"/tmp/S-4/browser/SAMPLES/CUSTOM/Kit/kick.wav"},{"library_sample_path":"/tmp/S-4/browser/SAMPLES/OTHER/Kit/untouched.wav"},{"library_sample_path":"/tmp/S-4/browser/SAMPLES/USB/Existing.wav"}]}"#,
        )
        .unwrap();

        let mapping = SampleMapping::new(
            SampleRelativePath::new("Kit/kick.wav").unwrap(),
            UsbRelativeDestination::new("Archive/kick.wav").unwrap(),
            &StorageFolderSegment::new("CUSTOM".to_owned()).unwrap(),
            &StorageFolderSegment::new("EXTERNAL".to_owned()).unwrap(),
        );
        let previews = scan_project_references(projects.path(), &[mapping]).unwrap();

        assert_eq!(previews.len(), 1);
        assert_eq!(
            previews[0].project_relative_path,
            "Artist/Track.s4project/project.json"
        );
        assert_eq!(previews[0].replacements.len(), 1);
        assert_eq!(previews[0].replacements[0].occurrences, 2);
        assert_eq!(
            previews[0].replacements[0].new_path,
            "/tmp/S-4/browser/SAMPLES/EXTERNAL/Archive/kick.wav"
        );
    }

    #[test]
    fn previews_disc_poly_and_tape_references_but_not_other_sample_paths() {
        let projects = tempdir().unwrap();
        make_project_root(projects.path());
        let old_path = "/tmp/S-4/browser/SAMPLES/USER_BANK/Kit/kick.wav";
        let project_path = projects.path().join("Artist/Track.s4project/project.json");
        fs::write(
            project_path,
            format!(
                r#"{{"data":[{{"disc":{{"library_sample_path":"{old_path}"}},"material":{{"poly":{{"sample_path":"{old_path}","voices":[{{"sample_path":"{old_path}"}},[{{"sample_path":"{old_path}"}}]]}}}}}},{{"material":{{"tape":{{"sample_path":"{old_path}","tracks":[{{"sample_path":"{old_path}"}},[{{"sample_path":"{old_path}"}}]]}}}}}}],"sample_path":"{old_path}","outside":{{"sample_path":"{old_path}"}}}}"#
            ),
        )
        .unwrap();

        let mapping = SampleMapping::new(
            SampleRelativePath::new("Kit/kick.wav").unwrap(),
            UsbRelativeDestination::new("Archive/kick.wav").unwrap(),
            &StorageFolderSegment::new("USER_BANK".to_owned()).unwrap(),
            &StorageFolderSegment::new("USB_BANK".to_owned()).unwrap(),
        );
        let previews = scan_project_references(projects.path(), &[mapping]).unwrap();

        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].replacements[0].occurrences, 7);
        assert_eq!(
            previews[0].replacements[0].new_path,
            "/tmp/S-4/browser/SAMPLES/USB_BANK/Archive/kick.wav"
        );
    }

    #[test]
    fn malformed_project_json_stops_impact_preview() {
        let projects = tempdir().unwrap();
        make_project_root(projects.path());
        fs::write(
            projects.path().join("Artist/Track.s4project/project.json"),
            b"not json",
        )
        .unwrap();

        assert!(scan_project_references(projects.path(), &[]).is_err());
    }

    #[test]
    fn rewrites_only_matching_library_sample_path_values_and_preserves_formatting() {
        let original = br#"{
  "disc": { "library_sample_path": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav" },
  "label": "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"
}"#;
        let replacements = HashMap::from([(
            "/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav".to_owned(),
            "/tmp/S-4/browser/SAMPLES/03_USB_DRIVE/Kit/kick.wav".to_owned(),
        )]);

        let (rewritten, counts) = rewrite_library_sample_paths(original, &replacements).unwrap();
        let rewritten = String::from_utf8(rewritten).unwrap();
        assert!(rewritten.contains(
            "\"library_sample_path\": \"/tmp/S-4/browser/SAMPLES/03_USB_DRIVE/Kit/kick.wav\""
        ));
        assert!(rewritten.contains("\"label\": \"/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav\""));
        assert_eq!(counts["/tmp/S-4/browser/SAMPLES/02_USER/Kit/kick.wav"], 1);
    }

    #[test]
    fn rewrites_poly_and_tape_sample_paths_without_changing_other_fields_or_formatting() {
        let old_path = "/tmp/S-4/browser/SAMPLES/USER_BANK/Kit/kick.wav";
        let new_path = "/tmp/S-4/browser/SAMPLES/USB_BANK/Archive/kick.wav";
        let original = format!(
            "{{\n  \"data\" : [{{\n    \"disc\" : {{ \"library_sample_path\" : \"{old_path}\" }},\n    \"material\" : {{ \"poly\" : {{\n      \"sample_path\" : \"{old_path}\",\n      \"voices\" : [{{\"sample_path\":\"{old_path}\"}}, [{{\"sample_path\":\"{old_path}\"}}]]\n    }} }}\n  }}, {{\n    \"material\" : {{ \"tape\" : {{\n      \"sample_path\" : \"{old_path}\",\n      \"tracks\" : [{{\"sample_path\":\"{old_path}\"}}, [{{\"sample_path\":\"{old_path}\"}}]]\n    }} }}\n  }}],\n  \"sample_path\" : \"{old_path}\",\n  \"outside\" : {{ \"sample_path\" : \"{old_path}\" }},\n  \"label\" : \"{old_path}\"\n}}"
        );
        let replacements = HashMap::from([(old_path.to_owned(), new_path.to_owned())]);

        let (rewritten, counts) =
            rewrite_library_sample_paths(original.as_bytes(), &replacements).unwrap();
        let rewritten = String::from_utf8(rewritten).unwrap();

        assert_eq!(counts[old_path], 7);
        assert_eq!(rewritten.matches(new_path).count(), 7);
        assert_eq!(rewritten.matches(old_path).count(), 3);
        assert!(rewritten
            .contains("\"sample_path\" : \"/tmp/S-4/browser/SAMPLES/USER_BANK/Kit/kick.wav\""));
        assert!(
            rewritten.contains("\"label\" : \"/tmp/S-4/browser/SAMPLES/USER_BANK/Kit/kick.wav\"")
        );
    }
}
