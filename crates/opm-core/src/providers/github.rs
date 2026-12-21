use crate::audit::UpstreamRelease;
use reqwest::blocking::Client;
use serde::Deserialize;
use std::time::Duration;

const GITHUB_API: &str = "https://api.github.com";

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

pub struct GitHubReleaseProvider {
    client: Client,
}

impl GitHubReleaseProvider {
    pub fn new() -> Result<Self, String> {
        let client = Client::builder()
            .user_agent(concat!("opm/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|error| error.to_string())?;

        Ok(Self { client })
    }

    /// Retrieve the latest published, non-draft GitHub release.
    ///
    /// Returns None when the repository has no published release.
    pub fn fetch_latest(
        &self,
        owner: &str,
        repository: &str,
    ) -> Result<Option<UpstreamRelease>, String> {
        validate_repository_part(owner)?;
        validate_repository_part(repository)?;

        let url = format!("{GITHUB_API}/repos/{owner}/{repository}/releases/latest");

        let response = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|error| format!("GitHub request failed: {error}"))?;

        let status = response.status();

        if status.as_u16() == 404 {
            return Ok(None);
        }

        if status.as_u16() == 403 {
            return Err(
                "GitHub denied the request. The API rate limit may have been reached.".into(),
            );
        }

        if !status.is_success() {
            return Err(format!("GitHub returned HTTP {status}"));
        }

        let release: GitHubRelease = response
            .json()
            .map_err(|error| format!("Invalid GitHub release response: {error}"))?;

        Ok(Some(convert_release(release)))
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

        let url = format!("{GITHUB_API}/repos/{owner}/{repository}/compare/{base}...{head}");

        let response = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|error| format!("GitHub comparison request failed: {error}"))?;

        let status = response.status();

        if status.as_u16() == 404 {
            return Err("GitHub could not find the repository, commit, or branch.".into());
        }

        if status.as_u16() == 403 {
            return Err(
                "GitHub denied the request. The API rate limit may have been reached.".into(),
            );
        }

        if !status.is_success() {
            return Err(format!("GitHub comparison returned HTTP {status}"));
        }

        let comparison: GitHubComparison = response
            .json()
            .map_err(|error| format!("Invalid GitHub comparison response: {error}"))?;

        Ok(convert_comparison(comparison))
    }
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

fn convert_release(release: GitHubRelease) -> UpstreamRelease {
    // GitHub tags commonly use v1.2.3, while OPM compares 1.2.3.
    let version = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name)
        .to_string();

    UpstreamRelease {
        version,
        title: release.name,
        published_at: release.published_at,
        url: release.html_url,
        release_notes: release.body.unwrap_or_default(),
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
}
