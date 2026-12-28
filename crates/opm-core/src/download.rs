use reqwest::Url;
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

/// Maximum redirect hops followed by OPM's default secure HTTP downloader.
pub const MAX_DOWNLOAD_REDIRECTS: usize = 5;

/// Validate that a download URL uses HTTPS on port 443 without embedded credentials.
pub fn validate_https_url(url: &Url) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err(format!("Refusing non-HTTPS download URL: {url}"));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err("Refusing download URL containing embedded credentials.".into());
    }

    if url.port_or_known_default() != Some(443) {
        return Err(format!("Refusing download URL with unexpected port: {url}"));
    }

    if url.host_str().is_none() {
        return Err(format!("Download URL has no host: {url}"));
    }

    Ok(())
}

/// Build an HTTPS-only blocking client with strict redirect limits and hop validation.
pub fn build_secure_http_client(timeout: Duration) -> Result<Client, String> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_DOWNLOAD_REDIRECTS {
            return attempt.error(format!(
                "Too many redirects while downloading (limit {MAX_DOWNLOAD_REDIRECTS})."
            ));
        }

        // Reject HTTPS -> HTTP downgrades and invalid redirect targets.
        if let Err(reason) = validate_https_url(attempt.url()) {
            return attempt.error(reason);
        }

        attempt.follow()
    });

    Client::builder()
        .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
        .timeout(timeout)
        .redirect(redirect_policy)
        .build()
        .map_err(|e| e.to_string())
}

pub fn download_file_with_stage<F, S>(
    url: &str,
    destination: impl AsRef<Path>,
    expected_sha256: &str,
    progress: F,
    stage: S,
) -> Result<DownloadReceipt, String>
where
    F: FnMut(u64, Option<u64>),
    S: FnMut(DownloadStage),
{
    if expected_sha256.len() != 64 || !expected_sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid SHA-256 checksum".into());
    }

    let parsed = Url::parse(url).map_err(|e| format!("Invalid download URL: {e}"))?;
    validate_https_url(&parsed)?;

    let client = build_secure_http_client(Duration::from_secs(300))?;

    download_file_with_client(
        &client,
        parsed.as_str(),
        destination,
        expected_sha256,
        validate_https_url,
        progress,
        stage,
    )
}

pub(crate) fn download_file_with_client<F, S, V>(
    client: &Client,
    url: &str,
    destination: impl AsRef<Path>,
    expected_sha256: &str,
    validate_url: V,
    mut progress: F,
    mut stage: S,
) -> Result<DownloadReceipt, String>
where
    F: FnMut(u64, Option<u64>),
    S: FnMut(DownloadStage),
    V: Fn(&Url) -> Result<(), String>,
{
    let destination = destination.as_ref();

    if expected_sha256.len() != 64 || !expected_sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid SHA-256 checksum".into());
    }

    let parsed_url = Url::parse(url).map_err(|e| format!("Invalid download URL: {e}"))?;
    validate_url(&parsed_url)?;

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
    let mut created_temp = false;

    let result = (|| {
        let response = client
            .get(parsed_url)
            .send()
            .map_err(|e| format!("Download request failed: {e}"))?;

        validate_url(response.url())?;

        let mut response = response
            .error_for_status()
            .map_err(|e| format!("Download HTTP error: {e}"))?;

        let total = response.content_length();

        if total == Some(0) {
            return Err("Downloaded file is empty (Content-Length: 0)".into());
        }

        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| format!("Cannot create temporary download: {e}"))?;
        created_temp = true;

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

        if downloaded == 0 {
            return Err("Downloaded file is empty".into());
        }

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

    if result.is_err() && created_temp {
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

    fn test_temp_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("opm-dl-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sha256_hex(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        format!("{:x}", hasher.finalize())
    }

    fn spawn_http_server(responses: Vec<String>) -> String {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        std::thread::spawn(move || {
            for raw_response in responses {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut req_buf = [0u8; 4096];
                    let _ = stream.read(&mut req_buf);
                    let _ = stream.write_all(raw_response.as_bytes());
                    let _ = stream.flush();
                }
            }
        });

        format!("http://{addr}")
    }

    fn ok_response(body: &str, declared_length: Option<usize>) -> String {
        let len = declared_length.unwrap_or(body.len());
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}")
    }

    #[test]
    fn client_download_verifies_checksum_reports_progress_and_finalizes() {
        let payload = "opm-verified-release-payload";
        let expected_hash = sha256_hex(payload.as_bytes());
        let base = spawn_http_server(vec![ok_response(payload, None)]);

        let dir = test_temp_dir("ok");
        let dest = dir.join("opm.tar.gz");
        let part = dir.join(format!(".opm.tar.gz.{}.part", std::process::id()));

        let client = Client::builder().build().unwrap();
        let mut progress_events = Vec::new();
        let mut stages = Vec::new();

        let receipt = download_file_with_client(
            &client,
            &format!("{base}/opm.tar.gz"),
            &dest,
            &expected_hash,
            |_| Ok(()),
            |current, total| progress_events.push((current, total)),
            |stage| stages.push(stage),
        )
        .unwrap();

        assert_eq!(fs::read(&dest).unwrap(), payload.as_bytes());
        assert_eq!(receipt.size, payload.len() as u64);
        assert_eq!(receipt.sha256, expected_hash);
        assert!(!part.exists());
        assert_eq!(
            progress_events.first(),
            Some(&(0, Some(payload.len() as u64)))
        );
        assert_eq!(
            progress_events.last(),
            Some(&(payload.len() as u64, Some(payload.len() as u64)))
        );
        assert_eq!(stages, vec![DownloadStage::Verifying]);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn client_download_rejects_bad_checksum_and_cleans_temp_file() {
        let payload = "corrupted-payload";
        let wrong_hash = "0".repeat(64);
        let base = spawn_http_server(vec![ok_response(payload, None)]);

        let dir = test_temp_dir("bad-sha");
        let dest = dir.join("opm.tar.gz");
        let part = dir.join(format!(".opm.tar.gz.{}.part", std::process::id()));

        let client = Client::builder().build().unwrap();
        let err = download_file_with_client(
            &client,
            &format!("{base}/opm.tar.gz"),
            &dest,
            &wrong_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();

        assert!(err.contains("SHA-256 mismatch"));
        assert!(!dest.exists());
        assert!(!part.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn client_download_rejects_content_length_mismatch_and_cleans_temp_file() {
        let payload = "short";
        let expected_hash = sha256_hex(payload.as_bytes());
        // Declare a larger Content-Length than the server actually sends.
        let base = spawn_http_server(vec![ok_response(payload, Some(payload.len() + 100))]);

        let dir = test_temp_dir("len-mismatch");
        let dest = dir.join("opm.tar.gz");
        let part = dir.join(format!(".opm.tar.gz.{}.part", std::process::id()));

        let client = Client::builder().build().unwrap();
        let err = download_file_with_client(
            &client,
            &format!("{base}/opm.tar.gz"),
            &dest,
            &expected_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();

        assert!(
            err.contains("size mismatch") || err.contains("interrupted"),
            "Unexpected error: {err}"
        );
        assert!(!dest.exists());
        assert!(!part.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn client_download_enforces_redirect_policy_and_final_url_validation() {
        let payload = "redirected-payload";
        let expected_hash = sha256_hex(payload.as_bytes());

        // 1. Trusted local redirect succeeds.
        let target_base = spawn_http_server(vec![ok_response(payload, None)]);
        let redirect_base = spawn_http_server(vec![format!(
            "HTTP/1.1 302 Found\r\nLocation: {target_base}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )]);

        let dir = test_temp_dir("redirect");
        let dest = dir.join("ok.tar.gz");
        let allowed_client = Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.url().host_str() == Some("127.0.0.1") {
                    attempt.follow()
                } else {
                    attempt.error("untrusted redirect")
                }
            }))
            .build()
            .unwrap();

        let receipt = download_file_with_client(
            &allowed_client,
            &format!("{redirect_base}/start"),
            &dest,
            &expected_hash,
            |url| {
                if url.host_str() == Some("127.0.0.1") {
                    Ok(())
                } else {
                    Err("untrusted host".into())
                }
            },
            |_, _| {},
            |_| {},
        )
        .unwrap();
        assert_eq!(receipt.sha256, expected_hash);

        // 2. Final URL validation rejects disallowed final destination and cleans up temp file.
        let dest2 = dir.join("blocked-final.tar.gz");
        let part2 = dir.join(format!(".blocked-final.tar.gz.{}.part", std::process::id()));
        let base2 = spawn_http_server(vec![ok_response(payload, None)]);
        let redirect_base2 = spawn_http_server(vec![format!(
            "HTTP/1.1 302 Found\r\nLocation: {base2}/forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )]);

        let err = download_file_with_client(
            &allowed_client,
            &format!("{redirect_base2}/start"),
            &dest2,
            &expected_hash,
            |url| {
                if url.path() == "/forbidden" {
                    Err("final url rejected".into())
                } else {
                    Ok(())
                }
            },
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("final url rejected"));
        assert!(!dest2.exists());
        assert!(!part2.exists());

        // 3. Redirect policy blocks untrusted redirect before contacting target.
        let dest3 = dir.join("blocked-redir.tar.gz");
        let part3 = dir.join(format!(".blocked-redir.tar.gz.{}.part", std::process::id()));
        let redirect_base3 = spawn_http_server(vec![
            "HTTP/1.1 302 Found\r\nLocation: https://attacker.example/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
        ]);

        let err = download_file_with_client(
            &allowed_client,
            &format!("{redirect_base3}/start"),
            &dest3,
            &expected_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        // reqwest wraps custom redirect-policy errors, so the inner message
        // is not stable. unwrap_err() confirms rejection; the checks below
        // verify that no destination or temporary file was created.
        let _ = err;
        assert!(!dest3.exists());
        assert!(!part3.exists());

        // 4. More than 5 redirects rejected.
        let loop_base = spawn_http_server(vec![
            "HTTP/1.1 302 Found\r\nLocation: /hop1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 302 Found\r\nLocation: /hop2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 302 Found\r\nLocation: /hop3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 302 Found\r\nLocation: /hop4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 302 Found\r\nLocation: /hop5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 302 Found\r\nLocation: /hop6\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        let capped_client = Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("Too many redirects (limit 5)")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .unwrap();
        let dest4 = dir.join("too-many-hops.tar.gz");
        // reqwest wraps redirect-policy errors; verify rejection through
        // unwrap_err() and confirm no destination file was created.
        let _err = download_file_with_client(
            &capped_client,
            &format!("{loop_base}/start"),
            &dest4,
            &expected_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(!dest4.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn client_download_refuses_to_overwrite_existing_destination() {
        let dir = test_temp_dir("existing-client");
        let dest = dir.join("opm.tar.gz");
        fs::write(&dest, b"keep-me").unwrap();

        let client = Client::builder().build().unwrap();
        let err = download_file_with_client(
            &client,
            "https://example.com/opm.tar.gz",
            &dest,
            &"a".repeat(64),
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();

        assert!(err.contains("already exists"));
        assert_eq!(fs::read(&dest).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn client_download_rejects_empty_body_and_preserves_preexisting_part() {
        let empty_hash = sha256_hex(b"");
        let base = spawn_http_server(vec![ok_response("", Some(0))]);

        let dir = test_temp_dir("empty");
        let dest = dir.join("empty.tar.gz");
        let part = dir.join(format!(".empty.tar.gz.{}.part", std::process::id()));
        let client = Client::builder().build().unwrap();

        let err = download_file_with_client(
            &client,
            &format!("{base}/empty.tar.gz"),
            &dest,
            &empty_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("empty"));
        assert!(!dest.exists());
        assert!(!part.exists());

        // Pre-existing .part file must NOT be deleted if create_new fails.
        let payload = "valid-bytes";
        let valid_hash = sha256_hex(payload.as_bytes());
        let base2 = spawn_http_server(vec![ok_response(payload, None)]);
        let dest2 = dir.join("busy.tar.gz");
        let part2 = dir.join(format!(".busy.tar.gz.{}.part", std::process::id()));
        fs::write(&part2, b"keep-existing-part").unwrap();

        let err2 = download_file_with_client(
            &client,
            &format!("{base2}/busy.tar.gz"),
            &dest2,
            &valid_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err2.contains("Cannot create temporary download"));
        assert_eq!(fs::read(&part2).unwrap(), b"keep-existing-part");
        assert!(!dest2.exists());

        // Unexpected HTML content fails SHA-256 verification and cleans temp file.
        let html_base = spawn_http_server(vec![ok_response("<html>error</html>", None)]);
        let dest3 = dir.join("html.tar.gz");
        let part3 = dir.join(format!(".html.tar.gz.{}.part", std::process::id()));
        let err3 = download_file_with_client(
            &client,
            &format!("{html_base}/html.tar.gz"),
            &dest3,
            &valid_hash,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err3.contains("SHA-256 mismatch"));
        assert!(!dest3.exists());
        assert!(!part3.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn default_downloader_rejects_http_non_443_and_embedded_credentials() {
        let dir = test_temp_dir("https-hardening");
        let sha = "a".repeat(64);

        // Plain HTTP rejected
        let err = download_file_with_stage(
            "http://example.com/pkg.tar.gz",
            dir.join("a.tar.gz"),
            &sha,
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("non-HTTPS"));

        // Non-443 port rejected
        let err = download_file_with_stage(
            "https://example.com:8443/pkg.tar.gz",
            dir.join("b.tar.gz"),
            &sha,
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("unexpected port"));

        // Embedded credentials rejected
        let err = download_file_with_stage(
            "https://user:secret@example.com/pkg.tar.gz",
            dir.join("c.tar.gz"),
            &sha,
            |_, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("embedded credentials"));

        // HTTPS downgrade redirect validation rejects HTTP targets
        let http_target = Url::parse("http://example.com/downgrade.tar.gz").unwrap();
        assert!(validate_https_url(&http_target).is_err());

        // Secure client rejects redirect to plain HTTP without contacting target
        let redirect_base = spawn_http_server(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        let client = build_secure_http_client(Duration::from_secs(5)).unwrap();
        let dest = dir.join("downgrade.tar.gz");
        let err = download_file_with_client(
            &client,
            &format!("{redirect_base}/start"),
            &dest,
            &sha,
            |_| Ok(()),
            |_, _| {},
            |_| {},
        );
        assert!(err.is_err());
        assert!(!dest.exists());

        let _ = fs::remove_dir_all(dir);
    }
}
