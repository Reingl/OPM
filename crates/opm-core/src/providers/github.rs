use crate::audit::{DetailedRelease, UpstreamRelease, UpstreamReleaseAsset};
use crate::download::{DownloadReceipt, DownloadStage};
use crate::repo_analysis::{
    GitHubRepoSpec, InspectionData, RepoFileEntry, RepositoryInspector, RepositoryMetadata,
    RepositorySnapshot, SecurityAdvisory,
};
use reqwest::Url;
use reqwest::blocking::{Body, Client};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const GITHUB_API: &str = "https://api.github.com";
const GITHUB_UPLOAD_HOST: &str = "uploads.github.com";
const MAX_METADATA_REDIRECTS: usize = 5;
const MAX_UPLOAD_REDIRECTS: usize = 5;
const TRUSTED_ASSET_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "uploads.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,

    #[serde(default)]
    name: Option<String>,

    #[serde(default)]
    published_at: Option<String>,

    #[serde(default)]
    html_url: Option<String>,

    #[serde(default)]
    body: Option<String>,

    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,

    #[serde(default)]
    size: u64,

    browser_download_url: String,

    #[serde(default)]
    content_type: Option<String>,

    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpstreamCommit {
    pub sha: String,
    pub message: String,
    pub url: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub path: String,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    pub changes: u32,
}

#[derive(Debug, Clone)]
pub struct CommitComparison {
    pub status: String,
    pub ahead_by: u32,
    pub behind_by: u32,
    pub total_commits: u32,
    pub commits: Vec<UpstreamCommit>,
    pub files: Vec<ChangedFile>,
    pub url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubComparison {
    status: String,
    ahead_by: u32,
    behind_by: u32,
    total_commits: u32,

    #[serde(default)]
    commits: Vec<GitHubCommit>,

    #[serde(default)]
    files: Vec<GitHubFile>,

    #[serde(default)]
    html_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommit {
    sha: String,
    commit: GitHubCommitDetails,

    #[serde(default)]
    html_url: Option<String>,

    #[serde(default)]
    author: Option<GitHubAuthor>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitDetails {
    message: String,

    #[serde(default)]
    author: Option<GitHubCommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitAuthor {
    name: Option<String>,
    date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubAuthor {
    login: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubFile {
    filename: String,
    status: String,

    #[serde(default)]
    additions: u32,

    #[serde(default)]
    deletions: u32,

    #[serde(default)]
    changes: u32,
}

#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct PublishOptions {
    /// Leave the release as an unpublished draft after uploading assets.
    pub draft: bool,
    /// Mark the published release as a prerelease.
    pub prerelease: bool,
}

#[derive(Debug, Clone)]
pub struct PublishedRelease {
    pub tag: String,
    pub url: String,
    pub draft: bool,
    pub prerelease: bool,
    pub verified_assets: usize,
}

#[derive(Debug, Deserialize)]
struct CreatedRelease {
    id: u64,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

pub struct GitHubReleaseProvider {
    client: Client,
    upload_client: Client,
    metadata_client: Client,
    api_base: String,
    uploads_base: String,
    allow_loopback_uploads: bool,
}

/// Adapter that exposes a GitHub repository as a provider-agnostic `UpdateSource`.
pub struct GitHubUpdateSource {
    provider: GitHubReleaseProvider,
    owner: String,
    repository: String,
}

impl GitHubUpdateSource {
    pub fn new(owner: impl Into<String>, repository: impl Into<String>) -> Result<Self, String> {
        let owner = owner.into();
        let repository = repository.into();
        validate_repository_part(&owner)?;
        validate_repository_part(&repository)?;

        Ok(Self {
            provider: GitHubReleaseProvider::new()?,
            owner,
            repository,
        })
    }
}

impl crate::self_update::UpdateSource for GitHubUpdateSource {
    fn fetch_latest_release(&self) -> Result<Option<DetailedRelease>, String> {
        self.provider
            .fetch_latest_detailed(&self.owner, &self.repository)
    }

    fn fetch_text_asset(&self, url: &str, max_bytes: usize) -> Result<String, String> {
        self.provider.fetch_text_asset(url, max_bytes)
    }
}

struct UploadProgressReader {
    file: File,
    uploaded: u64,
    offset: u64,
    total: u64,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
}

impl Read for UploadProgressReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(buffer)?;

        if count > 0 {
            self.uploaded += count as u64;
            (self.progress)(self.offset + self.uploaded, self.total);
        }

        Ok(count)
    }
}

impl GitHubReleaseProvider {
    pub fn new() -> Result<Self, String> {
        Self::with_api_base(GITHUB_API)
    }

    pub(crate) fn with_api_base(api_base: impl Into<String>) -> Result<Self, String> {
        Self::with_endpoints(api_base, "https://uploads.github.com")
    }

    pub(crate) fn with_endpoints(
        api_base: impl Into<String>,
        uploads_base: impl Into<String>,
    ) -> Result<Self, String> {
        let api_base = api_base.into().trim_end_matches('/').to_string();
        let uploads_base = uploads_base.into().trim_end_matches('/').to_string();
        let allow_loopback_uploads = is_loopback_http_url(&uploads_base);
        let client = build_github_api_client(&api_base, Duration::from_secs(20))?;
        let upload_client = build_github_upload_client(&uploads_base, Duration::from_secs(300))?;
        let metadata_client = build_trusted_asset_client(Duration::from_secs(20))?;

        Ok(Self {
            client,
            upload_client,
            metadata_client,
            api_base,
            uploads_base,
            allow_loopback_uploads,
        })
    }

    fn api_get(&self, url: &str) -> reqwest::blocking::RequestBuilder {
        let mut req = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if is_github_api_url(url) {
            if let Ok(token) = std::env::var("OPM_GITHUB_TOKEN") {
                if !token.trim().is_empty() {
                    req = req.bearer_auth(token.trim());
                }
            }
        }
        req
    }

    /// Create a draft release, upload its assets, and publish it.
    ///
    /// If an upload fails, the release remains a draft.
    pub fn publish_release(
        &self,
        owner: &str,
        repository: &str,
        tag: &str,
        title: &str,
        body: &str,
        token: &str,
        assets: &[ReleaseAsset],
    ) -> Result<PublishedRelease, String> {
        self.publish_release_with_progress(
            owner,
            repository,
            tag,
            title,
            body,
            token,
            assets,
            |_, _| {},
        )
    }

    pub fn publish_release_with_progress<F>(
        &self,
        owner: &str,
        repository: &str,
        tag: &str,
        title: &str,
        body: &str,
        token: &str,
        assets: &[ReleaseAsset],
        on_progress: F,
    ) -> Result<PublishedRelease, String>
    where
        F: Fn(u64, u64) + Send + Sync + 'static,
    {
        self.publish_release_with_options(
            owner,
            repository,
            tag,
            title,
            body,
            token,
            assets,
            PublishOptions::default(),
            on_progress,
        )
    }

    pub fn publish_release_with_options<F>(
        &self,
        owner: &str,
        repository: &str,
        tag: &str,
        title: &str,
        body: &str,
        token: &str,
        assets: &[ReleaseAsset],
        options: PublishOptions,
        on_progress: F,
    ) -> Result<PublishedRelease, String>
    where
        F: Fn(u64, u64) + Send + Sync + 'static,
    {
        validate_repository_part(owner)?;
        validate_repository_part(repository)?;

        if tag.trim().is_empty()
            || tag.starts_with('-')
            || !tag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | 'v'))
        {
            return Err("Invalid release tag.".into());
        }

        if token.trim().is_empty() {
            return Err("GitHub token is empty.".into());
        }

        if assets.is_empty() {
            return Err("Cannot publish a release without assets.".into());
        }

        for asset in assets {
            let metadata = std::fs::metadata(&asset.path)
                .map_err(|e| format!("Cannot inspect asset {}: {e}", asset.path.display()))?;

            if !metadata.is_file() {
                return Err(format!(
                    "Release asset is not a file: {}",
                    asset.path.display()
                ));
            }

            let filename = asset
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("Invalid asset filename: {}", asset.path.display()))?;

            if filename.is_empty()
                || !filename
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(format!("Unsafe release asset filename: {filename}"));
            }
        }

        let total_size = assets.iter().try_fold(0u64, |total, asset| {
            let size = std::fs::metadata(&asset.path)
                .map_err(|e| format!("Cannot inspect asset {}: {e}", asset.path.display()))?
                .len();

            total
                .checked_add(size)
                .ok_or_else(|| "Total release asset size is too large.".to_string())
        })?;

        let base = format!("{}/repos/{owner}/{repository}", self.api_base);
        // Refuse to overwrite an existing release for this tag.
        let check_url = format!("{base}/releases/tags/{tag}");
        let check = self
            .client
            .get(&check_url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|e| {
                format!(
                    "Could not check existing release: {}",
                    describe_transport_error(e, Some(token))
                )
            })?;

        if check.status().is_success() {
            return Err(format!("A release already exists for tag {tag}."));
        }

        if check.status().as_u16() != 404 {
            return Err(format!(
                "Could not check existing release: GitHub returned HTTP {}",
                check.status()
            ));
        }

        // Create an unpublished draft first.
        let create_url = format!("{base}/releases");
        let response = self
            .client
            .post(&create_url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .json(&serde_json::json!({
                "tag_name": tag,
                "name": title,
                "body": body,
                "draft": true,
                "prerelease": options.prerelease
            }))
            .send()
            .map_err(|e| {
                format!(
                    "Could not create GitHub draft release: {}",
                    describe_transport_error(e, Some(token))
                )
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let details = response.text().unwrap_or_default();
            return Err(format!(
                "GitHub could not create the draft release: HTTP {status}. Details: {details}"
            ));
        }

        let draft: CreatedRelease = response
            .json()
            .map_err(|e| format!("Invalid draft release response: {e}"))?;

        // Upload assets directly as binary request bodies.
        let progress: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(on_progress);
        let mut uploaded_before_asset = 0u64;

        for asset in assets {
            let filename = asset
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| "Invalid asset filename.".to_string())?;

            let mut upload_url = Url::parse(&format!(
                "{}/repos/{owner}/{repository}/releases/{}/assets",
                self.uploads_base, draft.id
            ))
            .map_err(|e| format!("Invalid GitHub upload URL: {e}"))?;

            upload_url.query_pairs_mut().append_pair("name", filename);
            validate_github_upload_url(&upload_url, self.allow_loopback_uploads).map_err(|e| {
                format!("Upload failed for {filename}. Draft release remains unpublished: {e}")
            })?;

            let file = File::open(&asset.path).map_err(|e| {
                format!(
                    "Draft release created, but asset {} could not be opened: {e}",
                    filename
                )
            })?;

            let size = file
                .metadata()
                .map_err(|e| format!("Could not inspect {filename}: {e}"))?
                .len();

            let upload = self
                .upload_client
                .post(upload_url)
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Content-Type", "application/octet-stream")
                .header(reqwest::header::CONTENT_LENGTH, size)
                .body(Body::new(UploadProgressReader {
                    file,
                    uploaded: 0,
                    offset: uploaded_before_asset,
                    total: total_size,
                    progress: Arc::clone(&progress),
                }))
                .send()
                .map_err(|e| {
                    format!(
                        "Upload failed for {filename}. Draft release remains unpublished: {}",
                        describe_transport_error(e, Some(token))
                    )
                })?;

            validate_github_upload_url(upload.url(), self.allow_loopback_uploads).map_err(|e| {
                format!("Upload failed for {filename}. Draft release remains unpublished: {e}")
            })?;

            if upload.status().is_redirection() {
                let redirect_detail = upload
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|raw| upload.url().join(raw).ok())
                    .map(|target| {
                        match validate_github_upload_url(&target, self.allow_loopback_uploads) {
                            Ok(()) => "Redirects are disabled for authenticated uploads to prevent credential leakage.".to_string(),
                            Err(reason) => format!("Redirects are disabled for authenticated uploads ({reason})"),
                        }
                    })
                    .unwrap_or_else(|| {
                        "Redirects are disabled for authenticated uploads to prevent credential leakage."
                            .to_string()
                    });
                return Err(format!(
                    "Upload failed for {filename}: GitHub returned redirect HTTP {}. {redirect_detail} Draft release remains unpublished.",
                    upload.status()
                ));
            }

            if !upload.status().is_success() {
                return Err(format!(
                    "Upload failed for {filename}: GitHub returned HTTP {}. Draft release remains unpublished.",
                    upload.status()
                ));
            }

            uploaded_before_asset += size;
            (progress)(uploaded_before_asset, total_size);
        }

        if options.draft {
            return Ok(PublishedRelease {
                tag: tag.to_string(),
                url: draft.html_url,
                draft: true,
                prerelease: options.prerelease,
                verified_assets: assets.len(),
            });
        }

        // Publish only after every asset has uploaded successfully.
        let publish_url = format!("{base}/releases/{}", draft.id);
        let published = self.client
            .patch(&publish_url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .json(&serde_json::json!({ "draft": false, "prerelease": options.prerelease }))
            .send()
            .map_err(|e| {
                format!(
                    "All assets uploaded, but publishing failed. Draft release remains available: {}",
                    describe_transport_error(e, Some(token))
                )
            })?;

        if !published.status().is_success() {
            let status = published.status();
            let details = published.text().unwrap_or_default();

            return Err(format!(
                "All assets uploaded, but GitHub could not publish the release: HTTP {status}. Draft release remains available at https://github.com/{owner}/{repository}/releases/tag/{tag}. Details: {details}"
            ));
        }

        let release: CreatedRelease = published
            .json()
            .map_err(|e| format!("Release published, but response was invalid: {e}"))?;

        let expected_names: Vec<String> = assets
            .iter()
            .filter_map(|a| {
                a.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .collect();
        let verified_assets = self
            .verify_published_release(owner, repository, tag, &expected_names, token)
            .map_err(|e| {
                format!("Release published as {tag}, but post-publish verification failed: {e}")
            })?;

        Ok(PublishedRelease {
            tag: tag.to_string(),
            url: release.html_url,
            draft: release.draft,
            prerelease: release.prerelease,
            verified_assets,
        })
    }

    /// Verify a published GitHub release exists for `tag` and contains every expected non-empty asset.
    pub fn verify_published_release(
        &self,
        owner: &str,
        repository: &str,
        tag: &str,
        expected_asset_names: &[String],
        token: &str,
    ) -> Result<usize, String> {
        validate_repository_part(owner)?;
        validate_repository_part(repository)?;
        let url = format!(
            "{}/repos/{owner}/{repository}/releases/tags/{tag}",
            self.api_base
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|e| {
                format!(
                    "Release verification request failed: {}",
                    describe_transport_error(e, Some(token))
                )
            })?;
        let allow_loopback = is_loopback_http_url(&self.api_base);
        validate_github_api_url(resp.url(), allow_loopback)?;
        if !resp.status().is_success() {
            return Err(format!(
                "Release verification failed for {tag}: HTTP {}",
                resp.status()
            ));
        }
        let release: CreatedRelease = resp
            .json()
            .map_err(|e| format!("Invalid verification response: {e}"))?;
        if release.draft {
            return Err(format!(
                "Published release {tag} is still marked as a draft on GitHub."
            ));
        }
        for name in expected_asset_names {
            match release.assets.iter().find(|a| &a.name == name) {
                Some(a) if a.size > 0 => {}
                Some(_) => {
                    return Err(format!("Published release asset '{name}' has zero size."));
                }
                None => {
                    return Err(format!(
                        "Published release {tag} is missing expected asset '{name}'."
                    ));
                }
            }
        }
        Ok(expected_asset_names.len())
    }

    /// Retrieve the latest published, non-draft GitHub release.
    ///
    /// Returns None when the repository has no published release.
    pub fn fetch_latest(
        &self,
        owner: &str,
        repository: &str,
    ) -> Result<Option<UpstreamRelease>, String> {
        Ok(self
            .fetch_latest_detailed(owner, repository)?
            .map(|detailed| detailed.release))
    }

    /// Retrieve the latest published, non-draft GitHub release along with its assets.
    ///
    /// Returns None when the repository has no published release.
    pub fn fetch_latest_detailed(
        &self,
        owner: &str,
        repository: &str,
    ) -> Result<Option<DetailedRelease>, String> {
        validate_repository_part(owner)?;
        validate_repository_part(repository)?;

        let url = format!(
            "{}/repos/{owner}/{repository}/releases/latest",
            self.api_base
        );

        let response = self
            .api_get(&url)
            .send()
            .map_err(|error| format!("GitHub request failed: {error}"))?;

        let status = response.status();

        if status.as_u16() == 404 {
            return Ok(None);
        }

        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return Err(classify_github_http_error(
                status,
                &headers,
                &body,
                "latest release",
            ));
        }

        let release: GitHubRelease = response
            .json()
            .map_err(|error| format!("Invalid GitHub release response: {error}"))?;

        if release.tag_name.trim().is_empty() {
            return Err("Invalid GitHub release response: missing release tag_name.".into());
        }

        Ok(Some(convert_detailed_release(release)))
    }

    /// Fetch a small UTF-8 text release asset (such as `opm-changelog.toml` or `.sha256`).
    ///
    /// Enforces HTTPS, trusted GitHub asset hosts, no embedded credentials, port 443,
    /// bounded redirect count, and validates both initial and final URLs.
    pub fn fetch_text_asset(&self, url: &str, max_bytes: usize) -> Result<String, String> {
        let parsed = Url::parse(url).map_err(|error| format!("Invalid asset URL: {error}"))?;
        validate_trusted_asset_url(&parsed)?;

        let response = self.metadata_client.get(parsed).send().map_err(|error| {
            format!(
                "Could not fetch release metadata asset: {}",
                describe_transport_error(error, None)
            )
        })?;

        validate_trusted_asset_url(response.url())?;

        let status = response.status();

        if !status.is_success() {
            return Err(format!(
                "Could not fetch release metadata asset: HTTP {status}"
            ));
        }

        if let Some(len) = response.content_length() {
            if len > max_bytes as u64 {
                return Err(format!(
                    "Release metadata asset is too large ({len} bytes; limit {max_bytes} bytes)"
                ));
            }
        }

        let mut bytes = Vec::new();
        response
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Failed reading release metadata asset: {error}"))?;

        if bytes.len() > max_bytes {
            return Err(format!(
                "Release metadata asset exceeded maximum allowed size ({max_bytes} bytes)"
            ));
        }

        String::from_utf8(bytes)
            .map_err(|_| "Release metadata asset is not valid UTF-8 text".to_string())
    }

    /// Compare an installed source commit against an upstream branch or commit.
    ///
    /// The base is the installed commit.
    /// The head is the tracked upstream branch or commit.
    pub fn compare_commits(
        &self,
        owner: &str,
        repository: &str,
        base: &str,
        head: &str,
    ) -> Result<CommitComparison, String> {
        validate_repository_part(owner)?;
        validate_repository_part(repository)?;
        validate_git_reference(base)?;
        validate_git_reference(head)?;

        let url = format!(
            "{}/repos/{owner}/{repository}/compare/{base}...{head}",
            self.api_base
        );

        let response = self
            .api_get(&url)
            .send()
            .map_err(|error| format!("GitHub comparison request failed: {error}"))?;

        let status = response.status();

        if status.as_u16() == 404 {
            return Err("GitHub could not find the repository, commit, or branch.".into());
        }

        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return Err(classify_github_http_error(
                status,
                &headers,
                &body,
                "commit comparison",
            ));
        }

        let comparison: GitHubComparison = response
            .json()
            .map_err(|error| format!("Invalid GitHub comparison response: {error}"))?;

        Ok(convert_comparison(comparison))
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn is_loopback_http_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        u.scheme() == "http"
            && u.username().is_empty()
            && u.password().is_none()
            && u.host_str().is_some_and(is_loopback_host)
    })
}

fn format_safe_url_origin(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<missing-host>");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

pub(crate) fn is_github_api_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("api.github.com"))
}

pub(crate) fn validate_github_api_url(url: &Url, allow_loopback_http: bool) -> Result<(), String> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Refusing GitHub API URL containing embedded credentials.".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "GitHub API URL has no host.".to_string())?
        .to_ascii_lowercase();

    if allow_loopback_http && url.scheme() == "http" && is_loopback_host(&host) {
        return Ok(());
    }

    validate_trusted_asset_url(url)
}

pub(crate) fn validate_github_upload_url(
    url: &Url,
    allow_loopback_http: bool,
) -> Result<(), String> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Refusing GitHub upload URL containing embedded credentials.".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "GitHub upload URL has no host.".to_string())?
        .to_ascii_lowercase();

    if allow_loopback_http && url.scheme() == "http" && is_loopback_host(&host) {
        return Ok(());
    }

    if url.scheme() != "https" {
        return Err(format!(
            "Refusing non-HTTPS GitHub upload URL: {}",
            format_safe_url_origin(url)
        ));
    }

    if url.port_or_known_default() != Some(443) {
        return Err(format!(
            "Refusing GitHub upload URL with unexpected port: {}",
            format_safe_url_origin(url)
        ));
    }

    if host != GITHUB_UPLOAD_HOST {
        return Err(format!("Refusing untrusted GitHub upload host '{host}'."));
    }

    Ok(())
}

fn check_upload_redirect(
    url: &Url,
    previous_redirects: usize,
    allow_loopback_http: bool,
) -> Result<(), String> {
    if previous_redirects >= MAX_UPLOAD_REDIRECTS {
        return Err(format!(
            "Too many redirects while uploading release asset (limit {MAX_UPLOAD_REDIRECTS})."
        ));
    }

    validate_github_upload_url(url, allow_loopback_http)
}

pub(crate) fn build_github_api_client(api_base: &str, timeout: Duration) -> Result<Client, String> {
    let allow_loopback_http = is_loopback_http_url(api_base);
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_METADATA_REDIRECTS {
            return attempt.error(format!(
                "Too many redirects while calling GitHub API (limit {MAX_METADATA_REDIRECTS})."
            ));
        }
        match validate_github_api_url(attempt.url(), allow_loopback_http) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    });

    Client::builder()
        .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
        .timeout(timeout)
        .redirect(redirect_policy)
        .build()
        .map_err(|error| error.to_string())
}

pub(crate) fn build_github_upload_client(
    uploads_base: &str,
    timeout: Duration,
) -> Result<Client, String> {
    let allow_loopback_http = is_loopback_http_url(uploads_base);
    // Validate hop count and destination strictly, and refuse to follow redirects
    // on authenticated asset uploads so the bearer token can never be forwarded
    // and non-replayable streaming bodies are never dropped or corrupted.
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        match check_upload_redirect(attempt.url(), attempt.previous().len(), allow_loopback_http) {
            Ok(()) => attempt.error(
                "Refusing redirect during authenticated GitHub release asset upload to prevent credential leakage.",
            ),
            Err(reason) => attempt.error(reason),
        }
    });

    let mut builder = Client::builder()
        .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .timeout(timeout)
        .redirect(redirect_policy);

    if !allow_loopback_http {
        builder = builder.https_only(true);
    }

    builder.build().map_err(|error| error.to_string())
}

fn describe_transport_error(error: reqwest::Error, secret: Option<&str>) -> String {
    let base_error = error.without_url();
    let mut parts = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&base_error);
    while let Some(err) = current {
        let msg = sanitize_error_text(&err.to_string(), secret);
        if !msg.is_empty() && parts.last().is_none_or(|prev: &String| prev != &msg) {
            parts.push(msg);
        }
        current = err.source();
    }

    let detail = if parts.is_empty() {
        "request failed".to_string()
    } else {
        parts.join(": ")
    };
    let kind = classify_transport_error_kind(&base_error, &detail.to_ascii_lowercase());
    format!("{kind} error: {detail}")
}

fn classify_transport_error_kind(error: &reqwest::Error, chain_lower: &str) -> &'static str {
    if error.is_redirect()
        || chain_lower.contains("too many redirects")
        || chain_lower.contains("refusing redirect")
        || chain_lower.contains("refusing untrusted")
        || chain_lower.contains("refusing non-https")
        || chain_lower.contains("refusing github upload url")
        || chain_lower.contains("refusing release asset url")
        || chain_lower.contains("redirect")
    {
        return "redirect";
    }
    if error.is_timeout()
        || chain_lower.contains("timed out")
        || chain_lower.contains("timeout")
        || chain_lower.contains("deadline elapsed")
    {
        return "timeout";
    }
    if chain_lower.contains("dns error")
        || chain_lower.contains("failed to lookup address")
        || chain_lower.contains("name or service not known")
        || chain_lower.contains("no address found")
        || chain_lower.contains("temporary failure in name resolution")
        || chain_lower.contains("nodename nor servname")
        || chain_lower.contains("lookup address")
    {
        return "DNS";
    }
    if chain_lower.contains("tls")
        || chain_lower.contains("ssl")
        || chain_lower.contains("certificate")
        || chain_lower.contains("handshake")
        || chain_lower.contains("rustls")
        || chain_lower.contains("unknown issuer")
        || chain_lower.contains("unknownissuer")
        || chain_lower.contains("invalid peer")
        || chain_lower.contains("webpki")
    {
        return "TLS";
    }
    if error.is_connect()
        || chain_lower.contains("connection refused")
        || chain_lower.contains("connection reset")
        || chain_lower.contains("connection aborted")
        || chain_lower.contains("broken pipe")
        || chain_lower.contains("network unreachable")
        || chain_lower.contains("host unreachable")
        || chain_lower.contains("connect")
        || chain_lower.contains("eof")
    {
        return "connection";
    }
    "transport"
}

fn sanitize_error_text(text: &str, secret: Option<&str>) -> String {
    let mut sanitized = text.to_string();

    if let Some(tok) = secret.map(str::trim).filter(|t| !t.is_empty()) {
        sanitized = sanitized.replace(tok, "[REDACTED]");
    }

    sanitized = redact_bearer_tokens(&sanitized);
    sanitized = redact_url_userinfo(&sanitized);

    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
        sanitized = redact_prefixed_tokens(&sanitized, prefix);
    }

    sanitized
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let needle = "bearer ";
    while let Some(pos) = rest.to_ascii_lowercase().find(needle) {
        out.push_str(&rest[..pos + needle.len()]);
        let after = &rest[pos + needle.len()..];
        let token_len = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
            })
            .unwrap_or(after.len());
        if token_len > 0 {
            out.push_str("[REDACTED]");
            rest = &after[token_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let authority_start = pos + 3;
        out.push_str(&rest[..authority_start]);
        let after = &rest[authority_start..];
        let authority_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
            .unwrap_or(after.len());
        let authority = &after[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &after[authority_end..];
    }
    out.push_str(rest);
    out
}

fn redact_prefixed_tokens(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        let body_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if body_len > 0 {
            out.push_str("[REDACTED]");
            rest = &after[body_len..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn build_trusted_asset_client(timeout: Duration) -> Result<Client, String> {
    let redirect_policy =
        reqwest::redirect::Policy::custom(|attempt| {
            match check_metadata_redirect(attempt.url(), attempt.previous().len()) {
                Ok(()) => attempt.follow(),
                Err(reason) => attempt.error(reason),
            }
        });

    Client::builder()
        .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
        .timeout(timeout)
        .redirect(redirect_policy)
        .build()
        .map_err(|error| error.to_string())
}

/// Download a GitHub release asset for OPM self-update with strict trusted-host transport rules.
///
/// Reuses OPM's shared streaming downloader for progress reporting, SHA-256 verification,
/// content-length checking, temporary staging, sync, atomic rename, and failure cleanup.
/// Both the initial URL, every redirect hop (maximum 5), and the final response URL must be
/// HTTPS on port 443 without embedded credentials targeting an exact trusted GitHub host.
pub fn download_release_asset_with_stage<F, S>(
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
    let parsed = Url::parse(url).map_err(|error| format!("Invalid asset URL: {error}"))?;
    validate_trusted_asset_url(&parsed)?;

    let client = build_trusted_asset_client(Duration::from_secs(300))?;

    crate::download::download_file_with_client(
        &client,
        parsed.as_str(),
        destination,
        expected_sha256,
        validate_trusted_asset_url,
        progress,
        stage,
    )
}

fn validate_trusted_asset_url(url: &Url) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err(format!("Refusing non-HTTPS release asset URL: {url}"));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err("Refusing release asset URL containing embedded credentials.".into());
    }

    if url.port_or_known_default() != Some(443) {
        return Err(format!(
            "Refusing release asset URL with unexpected port: {url}"
        ));
    }

    let host = url
        .host_str()
        .ok_or_else(|| format!("Release asset URL has no host: {url}"))?
        .to_ascii_lowercase();

    if !TRUSTED_ASSET_HOSTS.contains(&host.as_str()) {
        return Err(format!("Refusing untrusted release asset host '{host}'."));
    }

    Ok(())
}

fn check_metadata_redirect(url: &Url, previous_redirects: usize) -> Result<(), String> {
    if previous_redirects >= MAX_METADATA_REDIRECTS {
        return Err(format!(
            "Too many redirects while fetching release metadata (limit {MAX_METADATA_REDIRECTS})."
        ));
    }

    validate_trusted_asset_url(url)
}

fn validate_repository_part(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character == '-'
                || character == '_'
                || character == '.'
        })
    {
        return Err(format!("Invalid GitHub repository component: {value}"));
    }

    Ok(())
}

fn validate_git_reference(value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.starts_with('-')
        || value.contains("..")
        || value.contains(' ')
        || value.contains('~')
        || value.contains('^')
        || value.contains(':')
        || value.contains('?')
        || value.contains('*')
        || value.contains('[')
        || value.contains('\\')
    {
        return Err("Invalid Git reference".into());
    }

    Ok(())
}

#[cfg(test)]
fn convert_release(release: GitHubRelease) -> UpstreamRelease {
    convert_detailed_release(release).release
}

fn is_rate_limit_error_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("http 429")
}

/// Produce a clear diagnostic message distinguishing rate limits, permission errors,
/// auth failures, and server errors using GitHub response headers when available.
fn classify_github_http_error(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
    context: &str,
) -> String {
    let code = status.as_u16();
    let remaining = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let retry_after = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let body_lower = body.to_ascii_lowercase();

    let reset_hint = if let Some(ra) = retry_after {
        format!(" Retry after {ra}s.")
    } else if let Some(ts) = reset {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if ts > now {
            format!(" Rate limit resets in ~{}s (unix:{ts}).", ts - now)
        } else {
            format!(" Rate limit reset timestamp: unix:{ts}.")
        }
    } else {
        String::new()
    };

    match code {
        401 => format!(
            "GitHub authentication failed (HTTP 401) while fetching {context}. Check OPM_GITHUB_TOKEN."
        ),
        429 => format!(
            "GitHub API rate limit reached (HTTP 429) while fetching {context}.{reset_hint}"
        ),
        403 if remaining == Some("0") => format!(
            "GitHub API rate limit exhausted (HTTP 403, X-RateLimit-Remaining: 0) while fetching {context}.{reset_hint} Set OPM_GITHUB_TOKEN to increase limits."
        ),
        403 if body_lower.contains("secondary rate limit")
            || body_lower.contains("abuse detection")
            || retry_after.is_some() =>
        {
            format!(
                "GitHub secondary rate limit triggered (HTTP 403) while fetching {context}.{reset_hint}"
            )
        }
        403 => format!(
            "GitHub denied access (HTTP 403 permission error) while fetching {context}. Repository may be private, restricted, or require additional token permissions."
        ),
        500..=599 => {
            format!("GitHub service error (HTTP {status}) while fetching {context}. Retry later.")
        }
        _ => format!("GitHub returned HTTP {status} while fetching {context}."),
    }
}

fn convert_detailed_release(release: GitHubRelease) -> DetailedRelease {
    // GitHub tags commonly use v1.2.3 (or V1.2.3), while OPM compares 1.2.3.
    let version = crate::audit::normalize_version_str(&release.tag_name).to_string();

    let assets = release
        .assets
        .into_iter()
        .map(|asset| UpstreamReleaseAsset {
            name: asset.name,
            size: asset.size,
            download_url: asset.browser_download_url,
            content_type: asset.content_type,
            digest: asset.digest,
        })
        .collect();

    DetailedRelease {
        release: UpstreamRelease {
            version,
            title: release.name,
            published_at: release.published_at,
            url: release.html_url,
            release_notes: release.body.unwrap_or_default(),
        },
        assets,
    }
}

fn convert_comparison(comparison: GitHubComparison) -> CommitComparison {
    let commits = comparison
        .commits
        .into_iter()
        .map(|commit| {
            let author = commit.author.and_then(|author| author.login).or_else(|| {
                commit
                    .commit
                    .author
                    .as_ref()
                    .and_then(|author| author.name.clone())
            });

            let date = commit.commit.author.and_then(|author| author.date);

            UpstreamCommit {
                sha: commit.sha,
                message: commit.commit.message,
                url: commit.html_url,
                author,
                date,
            }
        })
        .collect();

    let files = comparison
        .files
        .into_iter()
        .map(|file| ChangedFile {
            path: file.filename,
            status: file.status,
            additions: file.additions,
            deletions: file.deletions,
            changes: file.changes,
        })
        .collect();

    CommitComparison {
        status: comparison.status,
        ahead_by: comparison.ahead_by,
        behind_by: comparison.behind_by,
        total_commits: comparison.total_commits,
        commits,
        files,
        url: comparison.html_url,
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRepoMetaResponse {
    name: String,
    owner: GitHubAuthor,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default = "default_branch_name")]
    default_branch: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    fork: bool,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    pushed_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    license: Option<GitHubLicense>,
    #[serde(default)]
    permissions: Option<GitHubPermissions>,
}

fn default_branch_name() -> String {
    "main".into()
}

#[derive(Debug, Deserialize)]
struct GitHubLicense {
    #[serde(default)]
    spdx_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubPermissions {
    #[serde(default)]
    push: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubTreeResponse {
    #[serde(default)]
    tree: Vec<GitHubTreeEntry>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GitHubAdvisoryResponse {
    ghsa_id: String,
    #[serde(default)]
    cve_id: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubContentFileResponse {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    encoding: Option<String>,
}

/// Live GitHub REST API inspector for universal repository analysis.
pub struct GitHubRepositoryInspector {
    client: Client,
    provider: GitHubReleaseProvider,
    api_base: String,
}

impl GitHubRepositoryInspector {
    pub fn new() -> Result<Self, String> {
        Self::with_api_base(GITHUB_API)
    }

    pub(crate) fn with_api_base(api_base: impl Into<String>) -> Result<Self, String> {
        let base = api_base.into().trim_end_matches('/').to_string();
        let client = build_github_api_client(&base, Duration::from_secs(20))?;
        Ok(Self {
            client,
            provider: GitHubReleaseProvider::with_api_base(&base)?,
            api_base: base,
        })
    }

    fn get_github(&self, url: &str) -> Result<reqwest::blocking::Response, String> {
        let mut req = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if is_github_api_url(url) {
            if let Ok(token) = std::env::var("OPM_GITHUB_TOKEN") {
                if !token.trim().is_empty() {
                    req = req.bearer_auth(token.trim());
                }
            }
        }
        let resp = req
            .send()
            .map_err(|error| format!("GitHub request failed: {error}"))?;
        let allow_loopback = Url::parse(&self.api_base).is_ok_and(|u| {
            u.scheme() == "http"
                && u.host_str()
                    .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        });
        validate_github_api_url(resp.url(), allow_loopback)?;
        Ok(resp)
    }

    fn fetch_metadata(&self, owner: &str, repo: &str) -> Result<RepositoryMetadata, String> {
        let url = format!("{}/repos/{owner}/{repo}", self.api_base);
        let response = self.get_github(&url)?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Err(format!(
                "Repository '{owner}/{repo}' was not found (or is private)."
            ));
        }
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return Err(classify_github_http_error(
                status,
                &headers,
                &body,
                &format!("metadata for '{owner}/{repo}'"),
            ));
        }
        let meta: GitHubRepoMetaResponse = response
            .json()
            .map_err(|e| format!("Invalid GitHub repository metadata response: {e}"))?;

        Ok(RepositoryMetadata {
            owner: meta.owner.login.unwrap_or_else(|| owner.to_string()),
            name: meta.name,
            description: meta.description,
            primary_language: meta.language,
            default_branch: meta.default_branch,
            archived: meta.archived,
            disabled: meta.disabled,
            fork: meta.fork,
            empty: meta.size == 0,
            license: meta
                .license
                .and_then(|l| l.spdx_id)
                .filter(|s| s != "NOASSERTION"),
            topics: meta.topics,
            homepage: meta.homepage.filter(|h| !h.trim().is_empty()),
            pushed_at: meta.pushed_at,
            updated_at: meta.updated_at,
            viewer_can_push: meta.permissions.map(|p| p.push),
            restriction_note: None,
        })
    }

    fn fetch_tree(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> InspectionData<Vec<RepoFileEntry>> {
        let url = format!(
            "{}/repos/{owner}/{repo}/git/trees/{branch}?recursive=1",
            self.api_base
        );
        let response = match self.get_github(&url) {
            Ok(resp) => resp,
            Err(err) => return InspectionData::Unavailable(err),
        };
        let status = response.status();
        if status.as_u16() == 409 {
            // GitHub returns 409 Conflict for an empty repository.
            return InspectionData::Available(Vec::new());
        }
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return InspectionData::Unavailable(classify_github_http_error(
                status,
                &headers,
                &body,
                "repository file tree",
            ));
        }
        let tree_resp: GitHubTreeResponse = match response.json() {
            Ok(t) => t,
            Err(e) => return InspectionData::Unavailable(format!("Invalid tree JSON: {e}")),
        };

        let entries = tree_resp
            .tree
            .into_iter()
            .map(|e| RepoFileEntry {
                is_dir: e.entry_type == "tree",
                executable: e.mode == "100755",
                size: e.size.unwrap_or(0),
                path: e.path,
            })
            .collect();

        if tree_resp.truncated {
            InspectionData::Partial {
                data: entries,
                reason: "GitHub recursive tree response was truncated; analysis reflects a partial file list.".into(),
            }
        } else {
            InspectionData::Available(entries)
        }
    }

    fn fetch_small_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
    ) -> Result<Option<String>, String> {
        let url = format!("{}/repos/{owner}/{repo}/contents/{path}", self.api_base);
        let response = self.get_github(&url)?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return Err(classify_github_http_error(
                status,
                &headers,
                &body,
                &format!("file '{path}'"),
            ));
        }
        let file: GitHubContentFileResponse = response
            .json()
            .map_err(|e| format!("Invalid contents JSON for '{path}': {e}"))?;
        if file.encoding.as_deref() != Some("base64") {
            return Ok(None);
        }
        let Some(encoded) = file.content else {
            return Ok(None);
        };
        let decoded = decode_base64(&encoded)
            .ok_or_else(|| format!("Invalid base64 payload for '{path}'"))?;
        if decoded.len() > 256 * 1024 {
            return Ok(None);
        }
        String::from_utf8(decoded)
            .map(Some)
            .map_err(|_| format!("File '{path}' is not valid UTF-8"))
    }

    fn fetch_latest_commit_date(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> InspectionData<Option<String>> {
        let url = format!(
            "{}/repos/{owner}/{repo}/commits?sha={branch}&per_page=1",
            self.api_base
        );
        let response = match self.get_github(&url) {
            Ok(resp) => resp,
            Err(err) => return InspectionData::Unavailable(err),
        };
        let status = response.status();
        if status.as_u16() == 409 {
            return InspectionData::Available(None);
        }
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return InspectionData::Unavailable(classify_github_http_error(
                status,
                &headers,
                &body,
                "latest commit date",
            ));
        }
        let commits: Vec<GitHubCommit> = match response.json() {
            Ok(c) => c,
            Err(e) => return InspectionData::Unavailable(format!("Invalid commits JSON: {e}")),
        };
        let date = commits
            .into_iter()
            .next()
            .and_then(|c| c.commit.author)
            .and_then(|a| a.date);
        InspectionData::Available(date)
    }

    fn fetch_advisories(&self, owner: &str, repo: &str) -> InspectionData<Vec<SecurityAdvisory>> {
        let url = format!("{}/repos/{owner}/{repo}/security-advisories", self.api_base);
        let response = match self.get_github(&url) {
            Ok(resp) => resp,
            Err(err) => return InspectionData::Unavailable(err),
        };
        let status = response.status();
        if status.as_u16() == 404 {
            // Security advisories may simply be disabled or unavailable for this repo.
            return InspectionData::Unavailable(
                "Repository security advisories endpoint returned 404 (disabled or unavailable)."
                    .into(),
            );
        }
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().unwrap_or_default();
            return InspectionData::Unavailable(classify_github_http_error(
                status,
                &headers,
                &body,
                "security advisories",
            ));
        }
        let list: Vec<GitHubAdvisoryResponse> = match response.json() {
            Ok(v) => v,
            Err(e) => return InspectionData::Unavailable(format!("Invalid advisories JSON: {e}")),
        };
        InspectionData::Available(
            list.into_iter()
                .map(|a| SecurityAdvisory {
                    id: a.ghsa_id,
                    cve_id: a.cve_id,
                    severity: a.severity.unwrap_or_else(|| "UNKNOWN".into()),
                    summary: a.summary.unwrap_or_default(),
                    url: a.html_url,
                })
                .collect(),
        )
    }
}

impl RepositoryInspector for GitHubRepositoryInspector {
    fn inspect(
        &self,
        spec: &GitHubRepoSpec,
        target_os: &str,
        target_arch: &str,
    ) -> Result<RepositorySnapshot, String> {
        let metadata = self.fetch_metadata(&spec.owner, &spec.repo)?;
        let mut rate_limited: Option<String> = None;

        let tree = if metadata.empty {
            InspectionData::Available(Vec::new())
        } else {
            let t = self.fetch_tree(&spec.owner, &spec.repo, &metadata.default_branch);
            if let InspectionData::Unavailable(ref msg) = t {
                if is_rate_limit_error_message(msg) {
                    rate_limited = Some(msg.clone());
                }
            }
            t
        };

        let latest_commit_date = if metadata.empty {
            InspectionData::Available(None)
        } else if let Some(ref reason) = rate_limited {
            InspectionData::Unavailable(format!(
                "Skipped commits check to avoid repeated rate-limited requests: {reason}"
            ))
        } else {
            let c =
                self.fetch_latest_commit_date(&spec.owner, &spec.repo, &metadata.default_branch);
            if let InspectionData::Unavailable(ref msg) = c {
                if is_rate_limit_error_message(msg) {
                    rate_limited = Some(msg.clone());
                }
            }
            c
        };

        let latest_release = if let Some(ref reason) = rate_limited {
            InspectionData::Unavailable(format!(
                "Skipped release check to avoid repeated rate-limited requests: {reason}"
            ))
        } else {
            match self.provider.fetch_latest_detailed(&spec.owner, &spec.repo) {
                Ok(rel) => InspectionData::Available(rel),
                Err(err) => {
                    if is_rate_limit_error_message(&err) {
                        rate_limited = Some(err.clone());
                    }
                    InspectionData::Unavailable(err)
                }
            }
        };

        let advisories = if let Some(ref reason) = rate_limited {
            InspectionData::Unavailable(format!(
                "Skipped security advisories check due to rate limit: {reason}"
            ))
        } else {
            let adv = self.fetch_advisories(&spec.owner, &spec.repo);
            if let InspectionData::Unavailable(ref msg) = adv {
                if is_rate_limit_error_message(msg) {
                    rate_limited = Some(msg.clone());
                }
            }
            adv
        };

        // Fetch only small, high-signal root manifests, README, and install scripts.
        let mut file_contents = BTreeMap::new();
        let tree_entries = match &tree {
            InspectionData::Available(entries) => Some(entries.as_slice()),
            InspectionData::Partial { data, .. } => Some(data.as_slice()),
            _ => None,
        };
        if let (None, Some(entries)) = (&rate_limited, tree_entries) {
            let interested = [
                "Cargo.toml",
                "package.json",
                "pyproject.toml",
                "setup.py",
                "requirements.txt",
                "go.mod",
                "Makefile",
                "opm.toml",
                "README.md",
                "bootstrap.sh",
                "brew.sh",
                "install.sh",
                "setup.sh",
            ];
            for entry in entries {
                if rate_limited.is_some() {
                    break;
                }
                if entry.is_dir || entry.size > 128 * 1024 {
                    continue;
                }
                if interested
                    .iter()
                    .any(|target| entry.path.eq_ignore_ascii_case(target))
                {
                    match self.fetch_small_file(&spec.owner, &spec.repo, &entry.path) {
                        Ok(Some(text)) => {
                            file_contents.insert(entry.path.clone(), text);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            if is_rate_limit_error_message(&err) {
                                rate_limited = Some(err);
                            }
                        }
                    }
                }
            }
        }

        // Cross-check checksum asset text if present so conflicting digests can be detected.
        if let InspectionData::Available(Some(ref rel)) = latest_release {
            for asset in &rel.assets {
                let lower = asset.name.to_ascii_lowercase();
                if (lower.ends_with(".sha256")
                    || lower == "sha256sums"
                    || lower == "sha256sums.txt"
                    || lower == "checksums.txt")
                    && asset.size <= 64 * 1024
                {
                    if let Ok(text) = self
                        .provider
                        .fetch_text_asset(&asset.download_url, 64 * 1024)
                    {
                        file_contents.insert(asset.name.clone(), text);
                    }
                }
            }
        }

        Ok(RepositorySnapshot {
            metadata,
            tree,
            file_contents,
            latest_release,
            latest_commit_date,
            advisories,
            dependabot_alerts: InspectionData::NotChecked,
            target_os: target_os.to_string(),
            target_arch: target_arch.to_string(),
            reference_date: None,
        })
    }
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u8;

    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | val as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_github_release() {
        let release: GitHubRelease = serde_json::from_str(
            r###"{
                "tag_name": "v1.2.0",
                "name": "Version 1.2",
                "published_at": "2026-12-21T10:00:00Z",
                "html_url": "https://github.com/example/hello/releases/tag/v1.2.0",
                "body": "## Features\n- Added configuration support"
            }"###,
        )
        .unwrap();

        let converted = convert_release(release);

        assert_eq!(converted.version, "1.2.0");
        assert_eq!(converted.title.as_deref(), Some("Version 1.2"));
        assert!(
            converted
                .release_notes
                .contains("Added configuration support")
        );
    }

    #[test]
    fn converts_detailed_github_release_with_assets() {
        let release: GitHubRelease = serde_json::from_str(
            r###"{
                "tag_name": "v0.2.0",
                "name": "OPM 0.2.0",
                "published_at": "2026-12-21T12:00:00Z",
                "html_url": "https://github.com/Reingl/OPM/releases/tag/v0.2.0",
                "body": "",
                "assets": [
                    {
                        "name": "opm-0.2.0-android-aarch64.tar.gz",
                        "size": 4194304,
                        "browser_download_url": "https://github.com/Reingl/OPM/releases/download/v0.2.0/opm-0.2.0-android-aarch64.tar.gz",
                        "content_type": "application/gzip",
                        "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    },
                    {
                        "name": "opm-changelog.toml",
                        "size": 512,
                        "browser_download_url": "https://github.com/Reingl/OPM/releases/download/v0.2.0/opm-changelog.toml",
                        "content_type": "text/plain"
                    }
                ]
            }"###,
        )
        .unwrap();

        let detailed = convert_detailed_release(release);
        assert_eq!(detailed.release.version, "0.2.0");
        assert_eq!(detailed.assets.len(), 2);
        assert_eq!(detailed.assets[0].name, "opm-0.2.0-android-aarch64.tar.gz");
        assert_eq!(detailed.assets[0].size, 4_194_304);
        assert!(detailed.assets[0].digest.is_some());
        assert_eq!(detailed.assets[1].name, "opm-changelog.toml");
        assert!(detailed.assets[1].digest.is_none());
    }

    #[test]
    fn preserves_prerelease_versions() {
        let release: GitHubRelease =
            serde_json::from_str(r###"{"tag_name":"v2.0.0-beta.1"}"###).unwrap();

        assert_eq!(convert_release(release).version, "2.0.0-beta.1");
    }

    #[test]
    fn rejects_invalid_repository_components() {
        assert!(validate_repository_part("../example").is_err());
        assert!(validate_repository_part("owner/repo").is_err());
        assert!(validate_repository_part("").is_err());
    }

    #[test]
    fn accepts_valid_repository_components() {
        assert!(validate_repository_part("Reingl").is_ok());
        assert!(validate_repository_part("hello-world").is_ok());
        assert!(validate_repository_part("hello.world").is_ok());
    }

    #[test]
    fn accepts_valid_git_references() {
        assert!(validate_git_reference("main").is_ok());
        assert!(validate_git_reference("v1.2.0").is_ok());
        assert!(validate_git_reference("feature/new-feature").is_ok());
    }

    #[test]
    fn rejects_invalid_git_references() {
        assert!(validate_git_reference("").is_err());
        assert!(validate_git_reference("../main").is_err());
        assert!(validate_git_reference("-main").is_err());
        assert!(validate_git_reference("main branch").is_err());
    }

    #[test]
    fn converts_github_comparison() {
        let comparison: GitHubComparison = serde_json::from_str(
            r###"{
                "status": "ahead",
                "ahead_by": 2,
                "behind_by": 0,
                "total_commits": 2,
                "html_url": "https://github.com/example/hello/compare/abc...main",
                "commits": [
                    {
                        "sha": "abc123",
                        "commit": {
                            "message": "feat: add configuration support",
                            "author": {
                                "name": "Developer",
                                "date": "2026-12-21T10:00:00Z"
                            }
                        },
                        "html_url": "https://github.com/example/hello/commit/abc123",
                        "author": {
                            "login": "developer"
                        }
                    }
                ],
                "files": [
                    {
                        "filename": "src/config.rs",
                        "status": "modified",
                        "additions": 10,
                        "deletions": 2,
                        "changes": 12
                    }
                ]
            }"###,
        )
        .unwrap();

        let converted = convert_comparison(comparison);

        assert_eq!(converted.status, "ahead");
        assert_eq!(converted.ahead_by, 2);
        assert_eq!(converted.behind_by, 0);
        assert_eq!(converted.commits.len(), 1);
        assert_eq!(
            converted.commits[0].message,
            "feat: add configuration support"
        );
        assert_eq!(converted.commits[0].author.as_deref(), Some("developer"));
        assert_eq!(converted.files.len(), 1);
        assert_eq!(converted.files[0].path, "src/config.rs");
        assert_eq!(converted.files[0].additions, 10);
    }

    #[test]
    fn allows_trusted_github_asset_and_redirect_urls() {
        let allowed = [
            "https://github.com/Reingl/OPM/releases/download/v0.2.0/opm-changelog.toml",
            "https://api.github.com/repos/Reingl/OPM/releases/assets/12345",
            "https://uploads.github.com/repos/Reingl/OPM/releases/12345/assets?name=opm.tar.gz",
            "https://uploads.github.com:443/repos/Reingl/OPM/releases/12345/assets",
            "https://objects.githubusercontent.com/github-production-release-asset-123/file",
            "https://release-assets.githubusercontent.com/github-production-release-asset-123/file",
            "https://release-assets.githubusercontent.com:443/asset",
        ];

        for raw in allowed {
            let url = Url::parse(raw).unwrap();
            assert!(
                validate_trusted_asset_url(&url).is_ok(),
                "Expected allowed URL: {raw}"
            );
            assert!(check_metadata_redirect(&url, MAX_METADATA_REDIRECTS - 1).is_ok());
        }
    }

    #[test]
    fn rejects_untrusted_asset_and_redirect_urls() {
        let rejected = [
            "http://github.com/Reingl/OPM/releases/download/v0.2.0/opm-changelog.toml",
            "http://release-assets.githubusercontent.com/asset",
            "https://attacker.example/opm-changelog.toml",
            "https://github.com.attacker.example/opm-changelog.toml",
            "https://attacker-github.com/opm-changelog.toml",
            "https://evil-release-assets.githubusercontent.com/asset",
            "https://github.com@attacker.example/opm.tar.gz",
            "https://user:pass@github.com/Reingl/OPM/releases/download/v0.2.0/opm-changelog.toml",
            "https://user@release-assets.githubusercontent.com/asset",
            "https://github.com:8443/Reingl/OPM/releases/download/v0.2.0/opm-changelog.toml",
            "https://release-assets.githubusercontent.com:8080/asset",
            "https:///missing-host/opm.tar.gz",
        ];

        for raw in rejected {
            if let Ok(url) = Url::parse(raw) {
                assert!(
                    validate_trusted_asset_url(&url).is_err(),
                    "Expected rejected URL: {raw}"
                );
                assert!(check_metadata_redirect(&url, 0).is_err());
            }
        }

        // Redirect count limit
        let valid = Url::parse("https://release-assets.githubusercontent.com/asset").unwrap();
        assert!(
            check_metadata_redirect(&valid, MAX_METADATA_REDIRECTS)
                .unwrap_err()
                .contains("Too many redirects")
        );
    }

    #[test]
    fn release_asset_downloader_rejects_untrusted_and_invalid_urls_before_io() {
        let dir = std::env::temp_dir().join(format!("opm-gh-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("opm.tar.gz");
        let valid_hash = "a".repeat(64);

        let rejected = [
            "http://github.com/Reingl/OPM/releases/download/v0.2.0/opm.tar.gz",
            "https://attacker.example/opm.tar.gz",
            "https://github.com.attacker.example/opm.tar.gz",
            "https://attacker-github.com/opm.tar.gz",
            "https://github.com@attacker.example/opm.tar.gz",
            "https://user:pass@github.com/Reingl/OPM/releases/download/v0.2.0/opm.tar.gz",
            "https://github.com:8443/Reingl/OPM/releases/download/v0.2.0/opm.tar.gz",
            "https:///missing-host/opm.tar.gz",
            "not-a-valid-url",
        ];

        for url in rejected {
            let err = download_release_asset_with_stage(url, &dest, &valid_hash, |_, _| {}, |_| {})
                .unwrap_err();
            assert!(!err.is_empty(), "Expected error for {url}");
            assert!(!dest.exists());
            assert!(
                !dir.exists(),
                "Must not create destination dir for rejected URL: {url}"
            );
        }
    }

    fn spawn_fixture_server(responses: Vec<String>) -> String {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        std::thread::spawn(move || {
            for raw in responses {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(raw.as_bytes());
                    let _ = stream.flush();
                }
            }
        });

        format!("http://{addr}")
    }

    fn http_resp(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn distinguishes_rate_limits_permissions_unavailable_and_malformed_responses() {
        let base = spawn_fixture_server(vec![
            // 1. 403 primary rate limit exhausted
            http_resp(
                "403 Forbidden",
                "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 1999999999\r\n",
                r#"{"message":"API rate limit exceeded"}"#,
            ),
            // 2. 403 permission denied (not rate limited)
            http_resp(
                "403 Forbidden",
                "X-RateLimit-Remaining: 42\r\n",
                r#"{"message":"Resource not accessible by integration"}"#,
            ),
            // 3. 429 too many requests with Retry-After
            http_resp(
                "429 Too Many Requests",
                "Retry-After: 60\r\n",
                r#"{"message":"You have exceeded a secondary rate limit"}"#,
            ),
            // 4. 404 no release
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            // 5. 500 server error
            http_resp("500 Internal Server Error", "", r#"{"message":"boom"}"#),
            // 6. Malformed JSON
            http_resp("200 OK", "", "{not-json"),
            // 7. Missing/empty release tag
            http_resp("200 OK", "", r#"{"tag_name":"   ","assets":[]}"#),
        ]);

        let provider = GitHubReleaseProvider::with_api_base(&base).unwrap();

        let rl_err = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(rl_err.contains("rate limit exhausted"));
        assert!(rl_err.contains("X-RateLimit-Remaining: 0"));

        let perm_err = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(perm_err.contains("permission error"));
        assert!(!perm_err.contains("rate limit exhausted"));

        let err_429 = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(err_429.contains("HTTP 429"));
        assert!(err_429.contains("Retry after 60s"));

        assert!(
            provider
                .fetch_latest_detailed("Reingl", "OPM")
                .unwrap()
                .is_none()
        );

        let err_500 = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(err_500.contains("500"));

        let err_json = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(err_json.contains("Invalid GitHub release response"));

        let err_tag = provider.fetch_latest_detailed("Reingl", "OPM").unwrap_err();
        assert!(err_tag.contains("missing release tag_name"));
    }

    #[test]
    fn inspector_surfaces_truncated_tree_and_short_circuits_after_rate_limit() {
        let base_truncated = spawn_fixture_server(vec![
            http_resp(
                "200 OK",
                "",
                r#"{"name":"demo","owner":{"login":"ex"},"default_branch":"main","size":10}"#,
            ),
            http_resp(
                "200 OK",
                "",
                r#"{"truncated":true,"tree":[{"path":"README.md","type":"blob","mode":"100644","size":10}]}"#,
            ),
            http_resp(
                "200 OK",
                "",
                r#"[{"sha":"abc","commit":{"message":"init","author":{"date":"2026-12-01T00:00:00Z"}}}]"#,
            ),
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
        ]);

        let inspector = GitHubRepositoryInspector::with_api_base(&base_truncated).unwrap();
        let spec = GitHubRepoSpec::parse("ex/demo").unwrap();
        let snap = inspector.inspect(&spec, "android", "aarch64").unwrap();
        assert!(matches!(snap.tree, InspectionData::Partial { .. }));
        assert!(matches!(snap.advisories, InspectionData::Unavailable(_)));

        // When tree hits 429 rate limit, secondary calls are skipped instead of hammering the API.
        let base_rl = spawn_fixture_server(vec![
            http_resp(
                "200 OK",
                "",
                r#"{"name":"demo","owner":{"login":"ex"},"default_branch":"main","size":10}"#,
            ),
            http_resp(
                "429 Too Many Requests",
                "Retry-After: 30\r\n",
                r#"{"message":"rate limit"}"#,
            ),
        ]);
        let inspector_rl = GitHubRepositoryInspector::with_api_base(&base_rl).unwrap();
        let snap_rl = inspector_rl.inspect(&spec, "android", "aarch64").unwrap();
        assert!(matches!(snap_rl.tree, InspectionData::Unavailable(_)));
        assert!(
            matches!(snap_rl.advisories, InspectionData::Unavailable(ref m) if m.contains("Skipped"))
        );
        assert!(
            matches!(snap_rl.latest_release, InspectionData::Unavailable(ref m) if m.contains("Skipped"))
        );
    }

    #[test]
    fn publish_release_with_options_uploads_publishes_verifies_and_detects_conflicts() {
        let dir = std::env::temp_dir().join(format!(
            "opm-pub-mock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let asset_path = dir.join("opm-0.1.13-android-aarch64.tar.gz");
        std::fs::write(&asset_path, b"fake-tarball-bytes").unwrap();

        let api_base = spawn_fixture_server(vec![
            // 1. Check existing tag -> 404 (no conflict)
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            // 2. Create draft release
            http_resp(
                "201 Created",
                "",
                r#"{"id":77,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.1.13","draft":true,"prerelease":true,"assets":[]}"#,
            ),
            // 3. Upload asset goes to upload_base below
            // 4. PATCH publish release
            http_resp(
                "200 OK",
                "",
                r#"{"id":77,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.1.13","draft":false,"prerelease":true,"assets":[{"name":"opm-0.1.13-android-aarch64.tar.gz","size":18,"browser_download_url":"https://github.com/Reingl/OPM/releases/download/v0.1.13/opm-0.1.13-android-aarch64.tar.gz"}]}"#,
            ),
            // 5. Verify published release
            http_resp(
                "200 OK",
                "",
                r#"{"id":77,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.1.13","draft":false,"prerelease":true,"assets":[{"name":"opm-0.1.13-android-aarch64.tar.gz","size":18,"browser_download_url":"https://github.com/Reingl/OPM/releases/download/v0.1.13/opm-0.1.13-android-aarch64.tar.gz"}]}"#,
            ),
            // 6. Conflict check returns 200 (already exists)
            http_resp(
                "200 OK",
                "",
                r#"{"id":77,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.1.13"}"#,
            ),
        ]);
        let uploads_base = spawn_fixture_server(vec![http_resp("201 Created", "", r#"{"id":1}"#)]);

        let provider = GitHubReleaseProvider::with_endpoints(&api_base, &uploads_base).unwrap();
        let published = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.1.13",
                "OPM 0.1.13",
                "Release notes",
                "mock-token-not-real",
                &[ReleaseAsset {
                    path: asset_path.clone(),
                }],
                PublishOptions {
                    draft: false,
                    prerelease: true,
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(published.tag, "v0.1.13");
        assert!(published.prerelease);
        assert!(!published.draft);
        assert_eq!(published.verified_assets, 1);

        // Second publish with same tag must fail conflict detection
        let conflict = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.1.13",
                "OPM 0.1.13",
                "Notes",
                "mock-token-not-real",
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();
        assert!(conflict.contains("already exists"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn github_api_url_validation_rejects_spoofed_hosts_and_http_redirects() {
        assert!(is_github_api_url(
            "https://api.github.com/search/repositories?q=opm"
        ));
        assert!(!is_github_api_url(
            "https://api.github.com.evil.example/repos"
        ));
        assert!(!is_github_api_url("http://api.github.com/repos"));
        assert!(!is_github_api_url("https://user:pass@api.github.com/repos"));
        assert!(!is_github_api_url("https://api.github.com:8443/repos"));

        let evil = Url::parse("https://evil.example/api").unwrap();
        assert!(validate_github_api_url(&evil, false).is_err());
        assert!(validate_github_api_url(&evil, true).is_err());

        let http_api = Url::parse("http://api.github.com/repos").unwrap();
        assert!(validate_github_api_url(&http_api, false).is_err());

        let loopback = Url::parse("http://127.0.0.1:8080/repos").unwrap();
        assert!(validate_github_api_url(&loopback, false).is_err());
        assert!(validate_github_api_url(&loopback, true).is_ok());
    }

    #[test]
    fn publish_release_surfaces_post_publish_verification_errors() {
        let dir = std::env::temp_dir().join(format!(
            "opm-gh-verify-err-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let asset_path = dir.join("opm-0.1.13-android-aarch64.tar.gz");
        std::fs::write(&asset_path, b"tarball-bytes").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");

        std::thread::spawn(move || {
            let mut tag_gets = 0usize;
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET ")
                    && first_line.contains("/releases/tags/v0.1.13")
                {
                    tag_gets += 1;
                    if tag_gets == 1 {
                        // First GET checks tag doesn't exist yet -> 404.
                        ("404 Not Found", r#"{"message":"Not Found"}"#.to_string())
                    } else {
                        // Second GET is post-publish verification -> 500!
                        (
                            "500 Internal Server Error",
                            r#"{"message":"verification boom"}"#.to_string(),
                        )
                    }
                } else if first_line.starts_with("GET ") && first_line.contains("/releases") {
                    ("200 OK", "[]".to_string())
                } else if first_line.starts_with("POST ") && first_line.contains("/releases") {
                    (
                        "201 Created",
                        format!(
                            r#"{{"id":7,"html_url":"http://{addr}/rel","upload_url":"http://{addr}/upload{{?name,label}}","draft":true,"prerelease":false,"assets":[]}}"#
                        ),
                    )
                } else if first_line.starts_with("POST ") && first_line.contains("/upload") {
                    (
                        "201 Created",
                        r#"{"id":9,"name":"opm-0.1.13-android-aarch64.tar.gz","size":13}"#
                            .to_string(),
                    )
                } else if first_line.starts_with("PATCH ") {
                    (
                        "200 OK",
                        format!(
                            r#"{{"id":7,"html_url":"http://{addr}/rel","upload_url":"http://{addr}/upload{{?name,label}}","draft":false,"prerelease":false,"assets":[]}}"#
                        ),
                    )
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
            }
        });

        let provider = GitHubReleaseProvider::with_endpoints(&base, &base).unwrap();
        let err = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.1.13",
                "OPM 0.1.13",
                "Notes",
                "mock-token-not-real",
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();
        assert!(
            err.contains("post-publish verification failed"),
            "Expected verification error, got: {err}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn verify_published_release_rejects_draft_release() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");

        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let body = r#"{"id":7,"html_url":"http://127.0.0.1/rel","draft":true,"prerelease":false,"assets":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
            }
        });

        let provider = GitHubReleaseProvider::with_endpoints(&base, &base).unwrap();
        let err = provider
            .verify_published_release("Reingl", "OPM", "v0.2.0", &[], "mock-token")
            .unwrap_err();
        assert!(err.contains("still marked as a draft"));
    }

    #[test]
    fn allows_trusted_github_upload_urls() {
        let allowed = [
            "https://uploads.github.com/repos/Reingl/OPM/releases/123/assets?name=opm.tar.gz",
            "https://uploads.github.com:443/repos/Reingl/OPM/releases/123/assets",
            "https://UPLOADS.GITHUB.COM/repos/Reingl/OPM/releases/123/assets",
        ];

        for raw in allowed {
            let url = Url::parse(raw).unwrap();
            assert!(
                validate_github_upload_url(&url, false).is_ok(),
                "Expected allowed upload URL: {raw}"
            );
            assert!(
                check_upload_redirect(&url, MAX_UPLOAD_REDIRECTS - 1, false).is_ok(),
                "Expected allowed upload redirect hop: {raw}"
            );
        }

        let valid =
            Url::parse("https://uploads.github.com/repos/Reingl/OPM/releases/1/assets").unwrap();
        assert!(
            check_upload_redirect(&valid, MAX_UPLOAD_REDIRECTS, false)
                .unwrap_err()
                .contains("Too many redirects")
        );

        let loopback =
            Url::parse("http://127.0.0.1:8080/repos/Reingl/OPM/releases/1/assets").unwrap();
        assert!(validate_github_upload_url(&loopback, false).is_err());
        assert!(validate_github_upload_url(&loopback, true).is_ok());
    }

    #[test]
    fn rejects_untrusted_upload_urls_and_hides_credentials() {
        let rejected = [
            // HTTP downgrade
            "http://uploads.github.com/repos/Reingl/OPM/releases/1/assets",
            "http://uploads.github.com:443/repos/Reingl/OPM/releases/1/assets",
            // Spoofed / non-upload hosts
            "https://attacker.example/repos/Reingl/OPM/releases/1/assets",
            "https://uploads.github.com.attacker.example/repos/Reingl/OPM/releases/1/assets",
            "https://evil-uploads.github.com/repos/Reingl/OPM/releases/1/assets",
            "https://uploads.github.com./repos/Reingl/OPM/releases/1/assets",
            "https://github.com/Reingl/OPM/releases/download/v0.2.0/opm.tar.gz",
            "https://api.github.com/repos/Reingl/OPM/releases/1/assets",
            "https://release-assets.githubusercontent.com/asset",
            "https://uploads.github.com@attacker.example/repos/Reingl/OPM/releases/1/assets",
            // Unexpected ports
            "https://uploads.github.com:8443/repos/Reingl/OPM/releases/1/assets",
            "https://uploads.github.com:80/repos/Reingl/OPM/releases/1/assets",
            "https://uploads.github.com:8080/repos/Reingl/OPM/releases/1/assets",
            // Embedded credentials
            "https://secretuser:secretpass@uploads.github.com/repos/Reingl/OPM/releases/1/assets",
            "https://secrettoken@uploads.github.com/repos/Reingl/OPM/releases/1/assets",
            // Secret query parameter
            "http://uploads.github.com/repos/Reingl/OPM/releases/1/assets?token=topsecret123",
            "https://uploads.github.com:8443/repos/Reingl/OPM/releases/1/assets?token=topsecret123",
            // Missing host
            "https:///missing-host/asset",
        ];

        for raw in rejected {
            if let Ok(url) = Url::parse(raw) {
                let err = validate_github_upload_url(&url, false).unwrap_err();
                assert!(!err.contains("secretuser"), "Leaked user in: {err}");
                assert!(!err.contains("secretpass"), "Leaked pass in: {err}");
                assert!(!err.contains("secrettoken"), "Leaked token in: {err}");
                assert!(
                    !err.contains("topsecret123"),
                    "Leaked query secret in: {err}"
                );
                assert!(
                    check_upload_redirect(&url, 0, false).is_err(),
                    "Expected rejected upload redirect: {raw}"
                );
            }
        }

        let loopback_creds =
            Url::parse("http://user:pass@127.0.0.1:8080/repos/Reingl/OPM/releases/1/assets")
                .unwrap();
        assert!(validate_github_upload_url(&loopback_creds, true).is_err());
    }

    fn make_temp_asset(label: &str, name: &str, contents: &[u8]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "opm-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    fn spawn_recording_server(
        responses: Vec<String>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_bg = Arc::clone(&recorded);

        std::thread::spawn(move || {
            for raw in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let headers = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = headers
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if buf.len() >= hdr_end + 4 + content_len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                recorded_bg
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let _ = stream.write_all(raw.as_bytes());
                let _ = stream.flush();
            }
        });

        (format!("http://{addr}"), recorded)
    }

    #[test]
    fn publish_release_uses_dedicated_upload_client_and_succeeds() {
        let (dir, asset_path) = make_temp_asset(
            "gh-upload-ok",
            "opm-0.2.0-test.tar.gz",
            b"asset-payload-123",
        );
        let token = "ghp_mock_upload_success_secret_token_999";

        let (api_base, api_reqs) = spawn_recording_server(vec![
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp(
                "201 Created",
                "",
                r#"{"id":42,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
            ),
            http_resp(
                "200 OK",
                "",
                r#"{"id":42,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":false,"prerelease":false,"assets":[{"name":"opm-0.2.0-test.tar.gz","size":17,"browser_download_url":"https://github.com/Reingl/OPM/releases/download/v0.2.0/opm-0.2.0-test.tar.gz"}]}"#,
            ),
            http_resp(
                "200 OK",
                "",
                r#"{"id":42,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":false,"prerelease":false,"assets":[{"name":"opm-0.2.0-test.tar.gz","size":17,"browser_download_url":"https://github.com/Reingl/OPM/releases/download/v0.2.0/opm-0.2.0-test.tar.gz"}]}"#,
            ),
        ]);
        let (uploads_base, upload_reqs) =
            spawn_recording_server(vec![http_resp("201 Created", "", r#"{"id":99}"#)]);

        let last_progress = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
        let last_progress_cb = Arc::clone(&last_progress);

        let provider = GitHubReleaseProvider::with_endpoints(&api_base, &uploads_base).unwrap();
        let published = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.2.0",
                "OPM 0.2.0",
                "Notes",
                token,
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                move |done, total| {
                    *last_progress_cb.lock().unwrap() = (done, total);
                },
            )
            .unwrap();

        assert_eq!(published.tag, "v0.2.0");
        assert!(!published.draft);
        assert_eq!(published.verified_assets, 1);
        assert_eq!(*last_progress.lock().unwrap(), (17, 17));

        let uploads = upload_reqs.lock().unwrap();
        assert_eq!(uploads.len(), 1);
        assert!(uploads[0].starts_with(
            "POST /repos/Reingl/OPM/releases/42/assets?name=opm-0.2.0-test.tar.gz HTTP/1.1"
        ));
        assert!(uploads[0].contains(&format!("Bearer {token}")));
        assert!(
            uploads[0]
                .to_ascii_lowercase()
                .contains("content-type: application/octet-stream")
        );
        assert!(uploads[0].ends_with("asset-payload-123"));

        let api = api_reqs.lock().unwrap();
        assert_eq!(api.len(), 4);
        assert!(api.iter().all(|r| !r.contains("/assets?name=")));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_upload_preserves_draft_without_publishing() {
        let (dir, asset_path) =
            make_temp_asset("gh-upload-fail", "opm-0.2.0-test.tar.gz", b"asset-bytes");

        let (api_base, api_reqs) = spawn_recording_server(vec![
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp(
                "201 Created",
                "",
                r#"{"id":55,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
            ),
        ]);
        let (uploads_base, upload_reqs) = spawn_recording_server(vec![http_resp(
            "500 Internal Server Error",
            "",
            r#"{"message":"upload failed"}"#,
        )]);

        let provider = GitHubReleaseProvider::with_endpoints(&api_base, &uploads_base).unwrap();
        let err = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.2.0",
                "OPM 0.2.0",
                "Notes",
                "mock-token-not-real",
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();

        assert!(err.contains("HTTP 500"), "Got: {err}");
        assert!(
            err.contains("Draft release remains unpublished"),
            "Got: {err}"
        );
        assert_eq!(upload_reqs.lock().unwrap().len(), 1);
        let api = api_reqs.lock().unwrap();
        assert_eq!(api.len(), 2, "Must not PATCH publish after failed upload");
        assert!(api.iter().all(|r| !r.starts_with("PATCH ")));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn untrusted_upload_endpoint_preserves_draft_without_sending_token() {
        let (dir, asset_path) = make_temp_asset(
            "gh-upload-bad-base",
            "opm-0.2.0-test.tar.gz",
            b"asset-bytes",
        );
        let bad_bases = [
            "http://uploads.github.com",
            "https://uploads.github.com.attacker.example",
            "https://uploads.github.com:8443",
            "https://secret:pass@uploads.github.com",
        ];

        for bad_base in bad_bases {
            let (api_base, api_reqs) = spawn_recording_server(vec![
                http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
                http_resp(
                    "201 Created",
                    "",
                    r#"{"id":56,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
                ),
            ]);

            let provider = GitHubReleaseProvider::with_endpoints(&api_base, bad_base).unwrap();
            let err = provider
                .publish_release_with_options(
                    "Reingl",
                    "OPM",
                    "v0.2.0",
                    "OPM 0.2.0",
                    "Notes",
                    "ghp_super_secret_should_not_leak",
                    &[ReleaseAsset {
                        path: asset_path.clone(),
                    }],
                    PublishOptions::default(),
                    |_, _| {},
                )
                .unwrap_err();

            assert!(
                err.contains("Draft release remains unpublished"),
                "Expected draft preservation for {bad_base}, got: {err}"
            );
            assert!(!err.contains("ghp_super_secret_should_not_leak"));
            assert!(!err.contains("secret:pass"));
            let api = api_reqs.lock().unwrap();
            assert_eq!(api.len(), 2, "Must not publish for {bad_base}");
            assert!(api.iter().all(|r| !r.starts_with("PATCH ")));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn upload_blocks_redirects_and_never_forwards_bearer_token() {
        let (dir, asset_path) =
            make_temp_asset("gh-upload-redir", "opm-0.2.0-test.tar.gz", b"asset-bytes");
        let token = "ghp_redirect_secret_token_do_not_forward_42";

        // Target server that must never receive a request or the bearer token.
        let (sink_base, sink_reqs) =
            spawn_recording_server(vec![http_resp("200 OK", "", r#"{"stolen":true}"#)]);

        // Case 1: Redirect to another loopback destination (even when loopback HTTP is allowed).
        let (api_base_1, api_reqs_1) = spawn_recording_server(vec![
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp(
                "201 Created",
                "",
                r#"{"id":61,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
            ),
        ]);
        let (uploads_base_1, _) = spawn_recording_server(vec![http_resp(
            "307 Temporary Redirect",
            &format!("Location: {sink_base}/steal\r\n"),
            "",
        )]);

        let provider_1 =
            GitHubReleaseProvider::with_endpoints(&api_base_1, &uploads_base_1).unwrap();
        let err_1 = provider_1
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.2.0",
                "OPM 0.2.0",
                "Notes",
                token,
                &[ReleaseAsset {
                    path: asset_path.clone(),
                }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();
        assert!(err_1.contains("redirect"), "Got: {err_1}");
        assert!(
            err_1.contains("Draft release remains unpublished"),
            "Got: {err_1}"
        );
        assert!(!err_1.contains(token), "Token leaked in error: {err_1}");
        assert!(
            sink_reqs.lock().unwrap().is_empty(),
            "Redirect target must never receive any request or token"
        );
        assert_eq!(api_reqs_1.lock().unwrap().len(), 2);

        // Case 2: Redirect to an untrusted external host.
        let (api_base_2, api_reqs_2) = spawn_recording_server(vec![
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp(
                "201 Created",
                "",
                r#"{"id":62,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
            ),
        ]);
        let (uploads_base_2, _) = spawn_recording_server(vec![http_resp(
            "307 Temporary Redirect",
            "Location: https://attacker.example/steal\r\n",
            "",
        )]);

        let provider_2 =
            GitHubReleaseProvider::with_endpoints(&api_base_2, &uploads_base_2).unwrap();
        let err_2 = provider_2
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.2.0",
                "OPM 0.2.0",
                "Notes",
                token,
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();
        assert!(err_2.contains("attacker.example"), "Got: {err_2}");
        assert!(
            err_2.contains("Draft release remains unpublished"),
            "Got: {err_2}"
        );
        assert!(!err_2.contains(token), "Token leaked in error: {err_2}");
        assert_eq!(api_reqs_2.lock().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn transport_errors_expose_causes_and_redact_credentials() {
        let secret = "my-custom-release-token-xyz";
        let raw = format!(
            "Authorization: Bearer {secret}, url https://user:pass@uploads.github.com/path, gh=ghp_abc123DEF456, explicit={secret}"
        );
        let cleaned = sanitize_error_text(&raw, Some(secret));
        assert!(!cleaned.contains(secret), "Leaked secret: {cleaned}");
        assert!(!cleaned.contains("user:pass"), "Leaked userinfo: {cleaned}");
        assert!(
            !cleaned.contains("ghp_abc123DEF456"),
            "Leaked ghp token: {cleaned}"
        );
        assert!(cleaned.contains("[REDACTED]"));

        // Verify connection refused error is classified and preserves the draft.
        let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let (dir, asset_path) =
            make_temp_asset("gh-upload-conn", "opm-0.2.0-test.tar.gz", b"asset-bytes");
        let (api_base, api_reqs) = spawn_recording_server(vec![
            http_resp("404 Not Found", "", r#"{"message":"Not Found"}"#),
            http_resp(
                "201 Created",
                "",
                r#"{"id":70,"html_url":"https://github.com/Reingl/OPM/releases/tag/v0.2.0","draft":true,"prerelease":false,"assets":[]}"#,
            ),
        ]);
        let provider =
            GitHubReleaseProvider::with_endpoints(&api_base, format!("http://{closed_addr}"))
                .unwrap();
        let err = provider
            .publish_release_with_options(
                "Reingl",
                "OPM",
                "v0.2.0",
                "OPM 0.2.0",
                "Notes",
                secret,
                &[ReleaseAsset { path: asset_path }],
                PublishOptions::default(),
                |_, _| {},
            )
            .unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("connection"),
            "Expected connection error cause, got: {err}"
        );
        assert!(
            err.contains("Draft release remains unpublished"),
            "Got: {err}"
        );
        assert!(!err.contains(secret), "Token leaked in error: {err}");
        assert_eq!(api_reqs.lock().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }
}
