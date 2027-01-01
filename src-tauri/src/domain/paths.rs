use super::models::{SampleRelativePath, StorageFolderSegment};

pub fn logical_sample_reference(
    storage_folder: &StorageFolderSegment,
    sample_path: &SampleRelativePath,
) -> String {
    format!(
        "/tmp/S-4/browser/SAMPLES/{}/{}",
        storage_folder.as_str(),
        sample_path.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_default_logical_reference() {
        let folder = StorageFolderSegment::new("02_USER".to_owned()).unwrap();
        let sample = SampleRelativePath::new("Kicks/kick.wav").unwrap();

        assert_eq!(
            logical_sample_reference(&folder, &sample),
            "/tmp/S-4/browser/SAMPLES/02_USER/Kicks/kick.wav"
        );
    }

    #[test]
    fn creates_custom_logical_reference() {
        let folder = StorageFolderSegment::new("My Samples".to_owned()).unwrap();
        let sample = SampleRelativePath::new("Pack/loop.wav").unwrap();

        assert_eq!(
            logical_sample_reference(&folder, &sample),
            "/tmp/S-4/browser/SAMPLES/My Samples/Pack/loop.wav"
        );
    }
}
