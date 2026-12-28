//! Credential-safe Git integration for the OPM IDE.
//!
//! All Git operations run strictly via argv (`Command::new("git")`) with zero shell
//! interpolation, never prompt silently for passwords (`GIT_TERMINAL_PROMPT=0`), and
//! redact any sensitive tokens/cookies from displayed output.

use crate::ide::redact_secrets;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Parsed entry from `git status --porcelain=v1 -b`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusEntry {
    pub path: PathBuf,
    pub index_code: char,
    pub worktree_code: char,
}

impl GitStatusEntry {
    pub fn is_staged(&self) -> bool {
        !matches!(self.index_code, ' ' | '?')
    }

    pub fn is_unstaged(&self) -> bool {
        self.worktree_code != ' '
    }

    pub fn badge(&self) -> String {
        if self.index_code == '?' && self.worktree_code == '?' {
            "?".into()
        } else if self.is_staged() && self.is_unstaged() {
            format!("{}{}", self.index_code, self.worktree_code)
        } else if self.is_staged() {
            self.index_code.to_string()
        } else {
            self.worktree_code.to_string()
        }
    }
}

/// Complete repository status snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub entries: Vec<GitStatusEntry>,
}

impl GitStatus {
    /// Convert status entries to a relative-path lookup map for file explorer badges.
    pub fn badge_map(&self) -> BTreeMap<PathBuf, String> {
        self.entries
            .iter()
            .map(|e| (e.path.clone(), e.badge()))
            .collect()
    }
}

/// Commit log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogEntry {
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Configured Git remote (URL credentials masked if present).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemote {
    pub name: String,
    pub fetch_url: String,
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("Failed to invoke git: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(redact_secrets(&stdout))
    } else {
        let msg = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        Err(redact_secrets(msg))
    }
}

pub fn git_status(root: &Path) -> GitStatus {
    let Ok(raw) = run_git(root, &["status", "--porcelain=v1", "-b"]) else {
        return GitStatus::default();
    };
    let mut status = GitStatus {
        is_repo: true,
        branch: "(detached)".into(),
        ..GitStatus::default()
    };
    for line in raw.lines() {
        if let Some(hdr) = line.strip_prefix("## ") {
            let branch_part = hdr.split("...").next().unwrap_or(hdr);
            status.branch = branch_part
                .split_whitespace()
                .next()
                .unwrap_or("(detached)")
                .to_string();
            if let Some(brackets) = hdr
                .find('[')
                .and_then(|s| hdr[s + 1..].find(']').map(|e| &hdr[s + 1..s + 1 + e]))
            {
                for seg in brackets.split(',') {
                    let seg = seg.trim();
                    if let Some(a) = seg.strip_prefix("ahead ") {
                        status.ahead = a.parse().unwrap_or(0);
                    } else if let Some(b) = seg.strip_prefix("behind ") {
                        status.behind = b.parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        if chars.len() < 4 {
            continue;
        }
        let index_code = chars[0];
        let worktree_code = chars[1];
        let rest: String = chars[3..].iter().collect();
        let path_str = rest.split(" -> ").last().unwrap_or(&rest);
        status.entries.push(GitStatusEntry {
            path: PathBuf::from(path_str),
            index_code,
            worktree_code,
        });
    }
    status
}

pub fn git_diff(root: &Path, path: Option<&Path>, staged: bool) -> Result<String, String> {
    let mut args = vec!["diff", "--no-color"];
    if staged {
        args.push("--cached");
    }
    let path_str;
    if let Some(p) = path {
        args.push("--");
        path_str = p.to_string_lossy().to_string();
        args.push(&path_str);
    }
    run_git(root, &args)
}

pub fn git_log(root: &Path, limit: usize) -> Result<Vec<GitLogEntry>, String> {
    let n = format!("-n{}", limit.clamp(1, 100));
    let raw = run_git(
        root,
        &[
            "log",
            &n,
            "--pretty=format:%h\x1f%an\x1f%ad\x1f%s",
            "--date=short",
        ],
    )?;
    Ok(raw
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            Some(GitLogEntry {
                short_hash: parts.next()?.to_string(),
                author: parts.next()?.to_string(),
                date: parts.next()?.to_string(),
                subject: parts.next()?.to_string(),
            })
        })
        .collect())
}

pub fn git_branches(root: &Path) -> Result<Vec<(String, bool)>, String> {
    let raw = run_git(root, &["branch", "--no-color"])?;
    Ok(raw
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            if t.is_empty() {
                return None;
            }
            if let Some(name) = t.strip_prefix("* ") {
                Some((name.trim().to_string(), true))
            } else {
                Some((t.to_string(), false))
            }
        })
        .collect())
}

pub fn git_stage(root: &Path, path: &Path) -> Result<String, String> {
    let p = path.to_string_lossy().to_string();
    run_git(root, &["add", "--", &p])
}

pub fn git_unstage(root: &Path, path: &Path) -> Result<String, String> {
    let p = path.to_string_lossy().to_string();
    run_git(root, &["reset", "HEAD", "--", &p])
}

pub fn git_commit(root: &Path, message: &str) -> Result<String, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err("Commit message cannot be empty.".into());
    }
    run_git(root, &["commit", "-m", msg])
}

pub fn git_fetch(root: &Path) -> Result<String, String> {
    run_git(root, &["fetch"])
}

pub fn git_pull(root: &Path) -> Result<String, String> {
    run_git(root, &["pull", "--ff-only"])
}

pub fn git_push(root: &Path, remote: &str, branch: Option<&str>) -> Result<String, String> {
    if let Some(b) = branch {
        run_git(root, &["push", remote, b])
    } else {
        run_git(root, &["push", remote])
    }
}

pub fn git_remotes(root: &Path) -> Result<Vec<GitRemote>, String> {
    let raw = run_git(root, &["remote", "-v"])?;
    let mut seen = BTreeMap::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            seen.entry(parts[0].to_string())
                .or_insert_with(|| mask_remote_url(parts[1]));
        }
    }
    Ok(seen
        .into_iter()
        .map(|(name, fetch_url)| GitRemote { name, fetch_url })
        .collect())
}

fn mask_remote_url(url: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(url) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("***");
            let _ = parsed.set_password(None);
            return parsed.to_string();
        }
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn masks_credentials_in_remote_urls() {
        let masked = mask_remote_url("https://user:ghp_secret@github.com/Reingl/OPM.git");
        assert!(!masked.contains("ghp_secret"));
        assert!(masked.contains("github.com"));
    }

    #[test]
    fn stage_commit_status_diff_log_and_unstage_in_temp_repo() {
        let dir = std::env::temp_dir().join(format!(
            "opm-ide-git-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let _ = run_git(&dir, &["init"]);
        let _ = run_git(&dir, &["config", "user.email", "test@opm.local"]);
        let _ = run_git(&dir, &["config", "user.name", "OPM Test"]);

        let f = dir.join("hello.txt");
        fs::write(&f, "hello\n").unwrap();
        let st = git_status(&dir);
        assert!(st.is_repo);
        assert_eq!(st.entries.len(), 1);
        assert_eq!(st.entries[0].badge(), "?");

        git_stage(&dir, Path::new("hello.txt")).unwrap();
        let st2 = git_status(&dir);
        assert!(st2.entries[0].is_staged());

        git_unstage(&dir, Path::new("hello.txt")).ok();
        git_stage(&dir, Path::new("hello.txt")).unwrap();
        git_commit(&dir, "Initial commit").unwrap();

        let log = git_log(&dir, 5).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].subject, "Initial commit");

        fs::write(&f, "hello world\n").unwrap();
        let diff = git_diff(&dir, Some(Path::new("hello.txt")), false).unwrap();
        assert!(diff.contains("+hello world"));

        let _ = fs::remove_dir_all(dir);
    }
}
