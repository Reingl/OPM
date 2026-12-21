use reqwest::blocking::Client;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DownloadReceipt {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
    Verifying,
}

pub fn download_file<F>(
    url: &str,
    destination: impl AsRef<Path>,
    expected_sha256: &str,
    progress: F,
) -> Result<DownloadReceipt, String>
where
    F: FnMut(u64, Option<u64>),
{
    download_file_with_stage(url, destination, expected_sha256, progress, |_| {})
}

pub fn download_file_with_stage<F, S>(
    url: &str,
    destination: impl AsRef<Path>,
    expected_sha256: &str,
    mut progress: F,
    mut stage: S,
) -> Result<DownloadReceipt, String>
where
    F: FnMut(u64, Option<u64>),
    S: FnMut(DownloadStage),
{
    let destination = destination.as_ref();

    if expected_sha256.len() != 64 || !expected_sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid SHA-256 checksum".into());
    }

    if destination.exists() {
        return Err(format!(
            "Destination already exists: {}",
            destination.display()
        ));
    }

    let filename = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid destination filename")?;

    let parent = destination.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;

    let temporary = parent.join(format!(".{filename}.{}.part", std::process::id()));

    let result = (|| {
        let client = Client::builder()
            .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| e.to_string())?;

        let mut response = client
            .get(url)
            .send()
            .map_err(|e| format!("Download request failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Download HTTP error: {e}"))?;

        let total = response.content_length();

        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| format!("Cannot create temporary download: {e}"))?;

        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut downloaded = 0u64;

        progress(0, total);

        loop {
            let count = response
                .read(&mut buffer)
                .map_err(|e| format!("Download interrupted: {e}"))?;

            if count == 0 {
                break;
            }

            output
                .write_all(&buffer[..count])
                .map_err(|e| format!("Cannot write download: {e}"))?;

            hasher.update(&buffer[..count]);
            downloaded += count as u64;

            progress(downloaded, total);
        }

        output
            .sync_all()
            .map_err(|e| format!("Cannot sync downloaded file: {e}"))?;

        drop(output);

        // Transfer is complete. Integrity verification starts here.
        stage(DownloadStage::Verifying);

        let actual_hash = format!("{:x}", hasher.finalize());

        if !actual_hash.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "SHA-256 mismatch. Expected {expected_sha256}, got {actual_hash}"
            ));
        }

        if let Some(expected_size) = total {
            if downloaded != expected_size {
                return Err(format!(
                    "Download size mismatch: expected {expected_size}, received {downloaded}"
                ));
            }
        }

        fs::rename(&temporary, destination)
            .map_err(|e| format!("Cannot finalize download: {e}"))?;

        Ok(DownloadReceipt {
            path: destination.to_path_buf(),
            size: downloaded,
            sha256: actual_hash,
        })
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_checksum_before_request() {
        let result = download_file(
            "https://example.com/file",
            std::env::temp_dir().join("opm-invalid-test"),
            "not-a-checksum",
            |_, _| {},
        );

        assert!(result.unwrap_err().contains("Invalid SHA-256"));
    }

    #[test]
    fn refuses_to_overwrite_existing_destination() {
        let path = std::env::temp_dir().join(format!("opm-existing-test-{}", std::process::id()));

        fs::write(&path, b"keep me").unwrap();

        let result = download_file(
            "https://example.com/file",
            &path,
            &"a".repeat(64),
            |_, _| {},
        );

        assert!(result.unwrap_err().contains("already exists"));
        assert_eq!(fs::read(&path).unwrap(), b"keep me");

        fs::remove_file(path).unwrap();
    }
}
