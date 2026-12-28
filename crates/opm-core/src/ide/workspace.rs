//! Project & file explorer engine, safe file operations, recent projects, project templates,
//! workspace settings (`.opm-ide.toml`), cross-project search, symbol indexing, and plugins.

use crate::ide::{Language, SourceLocation};
use opm_config::{IdePluginConfig, IdeTaskConfig};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORKSPACE_SETTINGS_FILENAME: &str = ".opm-ide.toml";
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SEARCH_HITS: usize = 250;
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    "dist",
];

/// Entry displayed in the project file explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub git_status: Option<String>,
}

/// Detected project ecosystem / type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    RustCargo,
    OpmPackage,
    Python,
    NodeJs,
    CCpp,
    Go,
    Shell,
    Generic,
}

impl ProjectKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RustCargo => "Rust / Cargo",
            Self::OpmPackage => "OPM Package",
            Self::Python => "Python",
            Self::NodeJs => "Node.js / JS-TS",
            Self::CCpp => "C / C++",
            Self::Go => "Go",
            Self::Shell => "Shell",
            Self::Generic => "Generic Folder",
        }
    }
}

/// Metadata summary of an opened project workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub name: String,
    pub kind: ProjectKind,
    pub has_git: bool,
    pub has_opm_manifest: bool,
    pub has_workspace_settings: bool,
}

/// Per-workspace overrides stored in `<project>/.opm-ide.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSettings {
    pub name: Option<String>,
    pub theme: Option<String>,
    pub tab_width: Option<usize>,
    pub insert_spaces: Option<bool>,
    pub build_command: Option<String>,
    pub test_command: Option<String>,
    pub run_command: Option<String>,
    pub tasks: Vec<IdeTaskConfig>,
    pub plugins: Vec<IdePluginConfig>,
    pub ignored_dirs: Vec<String>,
}

impl WorkspaceSettings {
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join(WORKSPACE_SETTINGS_FILENAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        toml::from_str(&raw).map_err(|e| format!("Invalid {WORKSPACE_SETTINGS_FILENAME}: {e}"))
    }

    pub fn save(&self, root: &Path) -> Result<PathBuf, String> {
        let path = root.join(WORKSPACE_SETTINGS_FILENAME);
        let raw = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, raw).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
        Ok(path)
    }
}

/// Detect project kind and metadata for `root`.
pub fn detect_project(root: &Path) -> ProjectInfo {
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace")
        .to_string();
    let has_git = root.join(".git").exists();
    let has_opm_manifest = root.join("opm.toml").is_file();
    let has_workspace_settings = root.join(WORKSPACE_SETTINGS_FILENAME).is_file();

    let kind = if root.join("Cargo.toml").is_file() {
        ProjectKind::RustCargo
    } else if root.join("package.json").is_file() {
        ProjectKind::NodeJs
    } else if root.join("pyproject.toml").is_file()
        || root.join("setup.py").is_file()
        || root.join("requirements.txt").is_file()
    {
        ProjectKind::Python
    } else if root.join("go.mod").is_file() {
        ProjectKind::Go
    } else if root.join("CMakeLists.txt").is_file()
        || root.join("Makefile").is_file()
        || root.join("makefile").is_file()
    {
        ProjectKind::CCpp
    } else if has_opm_manifest {
        ProjectKind::OpmPackage
    } else {
        ProjectKind::Generic
    };

    ProjectInfo {
        root: root.to_path_buf(),
        name,
        kind,
        has_git,
        has_opm_manifest,
        has_workspace_settings,
    }
}

/// List a directory's entries sorted directories-first, enriched with optional Git status codes.
pub fn list_directory(
    dir: &Path,
    project_root: &Path,
    show_hidden: bool,
    git_statuses: &BTreeMap<PathBuf, String>,
) -> Result<Vec<FileEntry>, String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("Cannot read {}: {e}", dir.display()))?;
    let mut entries = Vec::new();
    for item in rd.filter_map(Result::ok) {
        let name = item.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        let is_dir = if is_symlink {
            fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
        } else {
            meta.is_dir()
        };
        let rel = path.strip_prefix(project_root).unwrap_or(&path);
        let git_status = git_statuses.get(rel).cloned().or_else(|| {
            if is_dir {
                let prefix = rel.to_path_buf();
                git_statuses
                    .keys()
                    .any(|p| p.starts_with(&prefix))
                    .then(|| "•".to_string())
            } else {
                None
            }
        });
        entries.push(FileEntry {
            path,
            name,
            is_dir,
            is_symlink,
            size: meta.len(),
            git_status,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(entries)
}

/// Validate a relative name/path does not escape `base`.
fn validate_child_path(base: &Path, relative_name: &str) -> Result<PathBuf, String> {
    let trimmed = relative_name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty.".into());
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("Unsafe relative path: '{trimmed}'"));
    }
    Ok(base.join(rel))
}

/// Create a new empty file safely inside `parent` (refuses to overwrite existing files).
pub fn create_file(parent: &Path, relative_name: &str) -> Result<PathBuf, String> {
    let dest = validate_child_path(parent, relative_name)?;
    if dest.exists() {
        return Err(format!("Already exists: {}", dest.display()));
    }
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p).map_err(|e| format!("Cannot create parent directory: {e}"))?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .map_err(|e| format!("Cannot create file {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Create a new directory safely inside `parent`.
pub fn create_dir(parent: &Path, relative_name: &str) -> Result<PathBuf, String> {
    let dest = validate_child_path(parent, relative_name)?;
    if dest.exists() {
        return Err(format!("Already exists: {}", dest.display()));
    }
    fs::create_dir_all(&dest)
        .map_err(|e| format!("Cannot create directory {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Rename a file or directory within its parent directory without overwriting an existing target.
pub fn rename_entry(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Cannot rename filesystem root.".to_string())?;
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(format!("Invalid new name: '{new_name}'"));
    }
    let dest = parent.join(trimmed);
    if dest.exists() {
        return Err(format!("Target already exists: {}", dest.display()));
    }
    fs::rename(path, &dest).map_err(|e| format!("Rename failed: {e}"))?;
    Ok(dest)
}

/// Move a file or directory safely into `dest_dir` (refuses overwrite).
pub fn move_entry(path: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .ok_or_else(|| "Invalid source path.".to_string())?;
    if !dest_dir.is_dir() {
        return Err(format!(
            "Destination is not a directory: {}",
            dest_dir.display()
        ));
    }
    let dest = dest_dir.join(file_name);
    if dest.exists() {
        return Err(format!("Destination already exists: {}", dest.display()));
    }
    fs::rename(path, &dest).map_err(|e| format!("Move failed: {e}"))?;
    Ok(dest)
}

/// Delete a file or directory safely (requires `allow_non_empty_dir` for recursive removal).
pub fn delete_entry(
    path: &Path,
    project_root: &Path,
    allow_non_empty_dir: bool,
) -> Result<(), String> {
    let canon_root = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let canon_target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if canon_target == canon_root {
        return Err("Refusing to delete the workspace root directory.".into());
    }
    if !canon_target.starts_with(&canon_root) {
        return Err("Refusing to delete a path outside the active workspace.".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect path: {e}"))?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        if allow_non_empty_dir {
            fs::remove_dir_all(path).map_err(|e| format!("Cannot delete directory: {e}"))
        } else {
            fs::remove_dir(path).map_err(|e| {
                format!("Directory is not empty (explicit confirmation required): {e}")
            })
        }
    } else {
        fs::remove_file(path).map_err(|e| format!("Cannot delete file: {e}"))
    }
}

/// Record stored in `<data_dir>/ide-recent.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecentProjects {
    #[serde(default)]
    pub projects: Vec<RecentProjectEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentProjectEntry {
    pub path: String,
    pub name: String,
    pub kind: ProjectKind,
    pub opened_at_unix: u64,
}

impl RecentProjects {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("ide-recent.toml");
        fs::read_to_string(path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn record(&mut self, info: &ProjectInfo) {
        let p_str = info.root.to_string_lossy().to_string();
        self.projects.retain(|e| e.path != p_str);
        self.projects.insert(
            0,
            RecentProjectEntry {
                path: p_str,
                name: info.name.clone(),
                kind: info.kind,
                opened_at_unix: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            },
        );
        self.projects.truncate(20);
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let raw = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(data_dir.join("ide-recent.toml"), raw).map_err(|e| e.to_string())
    }
}

/// Project template descriptor.
#[derive(Debug, Clone, Copy)]
pub struct ProjectTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub kind: ProjectKind,
}

pub const PROJECT_TEMPLATES: &[ProjectTemplate] = &[
    ProjectTemplate {
        id: "rust-cli",
        name: "Rust CLI App",
        description: "Binary Rust/Cargo project with unit tests",
        kind: ProjectKind::RustCargo,
    },
    ProjectTemplate {
        id: "rust-lib",
        name: "Rust Library",
        description: "Library Rust/Cargo crate with unit tests",
        kind: ProjectKind::RustCargo,
    },
    ProjectTemplate {
        id: "opm-package",
        name: "OPM Package",
        description: "Manifest-ready OPM package (opm.toml + changelog)",
        kind: ProjectKind::OpmPackage,
    },
    ProjectTemplate {
        id: "python-cli",
        name: "Python CLI",
        description: "Runnable Python 3 script + unittest stub",
        kind: ProjectKind::Python,
    },
    ProjectTemplate {
        id: "c-hello",
        name: "C Console App",
        description: "Portable C program with Makefile",
        kind: ProjectKind::CCpp,
    },
    ProjectTemplate {
        id: "shell-script",
        name: "Shell Tool",
        description: "POSIX-friendly Bash script template",
        kind: ProjectKind::Shell,
    },
    ProjectTemplate {
        id: "node-cli",
        name: "Node.js CLI",
        description: "Minimal Node.js package.json + index.js",
        kind: ProjectKind::NodeJs,
    },
];

/// Scaffold a runnable project template safely (never overwrites a non-empty target directory).
pub fn create_from_template(
    template_id: &str,
    dest_dir: &Path,
    project_name: &str,
) -> Result<Vec<PathBuf>, String> {
    let name = project_name.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!("Invalid project name '{project_name}'."));
    }
    if dest_dir.exists()
        && fs::read_dir(dest_dir)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
    {
        return Err(format!(
            "Target directory '{}' is not empty.",
            dest_dir.display()
        ));
    }

    let files: Vec<(&str, String)> = match template_id {
        "rust-cli" => vec![
            (
                "Cargo.toml",
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n"
                ),
            ),
            (
                "src/main.rs",
                format!(
                    "fn greet(name: &str) -> String {{\n    format!(\"Hello from {name}, {{name}}!\")\n}}\n\nfn main() {{\n    println!(\"{{}}\", greet(\"OPM\"));\n}}\n\n#[cfg(test)]\nmod tests {{\n    use super::*;\n\n    #[test]\n    fn greets_properly() {{\n        assert!(greet(\"world\").contains(\"world\"));\n    }}\n}}\n"
                ),
            ),
        ],
        "rust-lib" => vec![
            (
                "Cargo.toml",
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                ),
            ),
            (
                "src/lib.rs",
                "pub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn adds_numbers() {\n        assert_eq!(add(2, 3), 5);\n    }\n}\n".into(),
            ),
        ],
        "opm-package" => vec![
            (
                "opm.toml",
                format!(
                    "format_version = 1\n\n[package]\nname = \"{}\"\nversion = \"0.1.0\"\ndescription = \"Built with OPM IDE\"\n",
                    name.to_ascii_lowercase()
                ),
            ),
            (
                "opm-changelog.toml",
                format!(
                    "format_version = 1\npackage = \"{}\"\nversion = \"0.1.0\"\nsummary = \"Initial release.\"\n\n[changes]\nfeatures = [\"Initial scaffold.\"]\nfixes = []\nimprovements = []\nbreaking_changes = []\nsecurity = []\ndeprecated = []\nremoved = []\nother = []\n",
                    name.to_ascii_lowercase()
                ),
            ),
        ],
        "python-cli" => vec![
            (
                "main.py",
                format!(
                    "#!/usr/bin/env python3\n\ndef greet(name: str) -> str:\n    return f\"Hello from {name}, {{name}}!\"\n\nif __name__ == \"__main__\":\n    print(greet(\"OPM\"))\n"
                ),
            ),
            (
                "test_main.py",
                "import unittest\nfrom main import greet\n\nclass TestMain(unittest.TestCase):\n    def test_greet(self):\n        self.assertIn(\"OPM\", greet(\"OPM\"))\n\nif __name__ == \"__main__\":\n    unittest.main()\n".into(),
            ),
        ],
        "c-hello" => vec![
            (
                "Makefile",
                format!(
                    "CC ?= cc\nCFLAGS ?= -Wall -Wextra -O2\n\nall: {name}\n\n{name}: main.c\n\t$(CC) $(CFLAGS) -o {name} main.c\n\nclean:\n\trm -f {name}\n"
                ),
            ),
            (
                "main.c",
                format!(
                    "#include <stdio.h>\n\nint main(void) {{\n    printf(\"Hello from {name}!\\n\");\n    return 0;\n}}\n"
                ),
            ),
        ],
        "shell-script" => vec![(
            "run.sh",
            format!("#!/usr/bin/env bash\nset -euo pipefail\necho \"Hello from {name}!\"\n"),
        )],
        "node-cli" => vec![
            (
                "package.json",
                format!(
                    "{{\n  \"name\": \"{}\",\n  \"version\": \"0.1.0\",\n  \"main\": \"index.js\",\n  \"scripts\": {{\n    \"start\": \"node index.js\",\n    \"test\": \"node --test\"\n  }}\n}}\n",
                    name.to_ascii_lowercase()
                ),
            ),
            (
                "index.js",
                format!("console.log(\"Hello from {name}!\");\n"),
            ),
        ],
        _ => return Err(format!("Unknown project template: '{template_id}'")),
    };

    let mut created = Vec::new();
    for (rel, content) in files {
        let full = dest_dir.join(rel);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).map_err(|e| format!("Cannot create {}: {e}", p.display()))?;
        }
        fs::write(&full, content).map_err(|e| format!("Cannot write {}: {e}", full.display()))?;
        created.push(full);
    }
    Ok(created)
}

/// A cross-project text search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSearchHit {
    pub location: SourceLocation,
    pub snippet: String,
}

/// Search text across project source files (skips binary & build directories).
pub fn search_project(
    root: &Path,
    query: &str,
    case_sensitive: bool,
    extra_ignores: &[String],
) -> Vec<ProjectSearchHit> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let needle = if case_sensitive {
        query.to_string()
    } else {
        query.to_ascii_lowercase()
    };
    let mut hits = Vec::new();
    walk_source_files(root, extra_ignores, &mut |file| {
        if hits.len() >= MAX_SEARCH_HITS {
            return;
        }
        let Ok(meta) = fs::metadata(file) else {
            return;
        };
        if meta.len() > MAX_SEARCH_FILE_BYTES {
            return;
        }
        let Ok(content) = fs::read_to_string(file) else {
            return;
        };
        if content.bytes().take(512).any(|b| b == 0) {
            return;
        }
        for (idx, line) in content.lines().enumerate() {
            let hay = if case_sensitive {
                line.to_string()
            } else {
                line.to_ascii_lowercase()
            };
            if let Some(pos) = hay.find(&needle) {
                let col = hay[..pos].chars().count() + 1;
                hits.push(ProjectSearchHit {
                    location: SourceLocation {
                        path: file.to_path_buf(),
                        line: idx + 1,
                        column: col,
                    },
                    snippet: line.trim().chars().take(120).collect(),
                });
                if hits.len() >= MAX_SEARCH_HITS {
                    return;
                }
            }
        }
    });
    hits
}

/// Indexed code symbol for fast outline & jump-to-symbol navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolEntry {
    pub name: String,
    pub kind: &'static str,
    pub language: Language,
    pub location: SourceLocation,
}

/// Build a lightweight practical symbol index across supported project files.
pub fn index_symbols(root: &Path, extra_ignores: &[String]) -> Vec<SymbolEntry> {
    let mut symbols = Vec::new();
    walk_source_files(root, extra_ignores, &mut |file| {
        if symbols.len() >= 1500 {
            return;
        }
        let lang = Language::from_path(file);
        if matches!(
            lang,
            Language::PlainText
                | Language::Json
                | Language::Yaml
                | Language::Markdown
                | Language::Toml
                | Language::Html
                | Language::Css
        ) {
            return;
        }
        let Ok(meta) = fs::metadata(file) else {
            return;
        };
        if meta.len() > MAX_SEARCH_FILE_BYTES {
            return;
        }
        let Ok(content) = fs::read_to_string(file) else {
            return;
        };
        for (idx, line) in content.lines().enumerate() {
            if let Some((kind, name)) = extract_symbol(lang, line) {
                symbols.push(SymbolEntry {
                    name,
                    kind,
                    language: lang,
                    location: SourceLocation {
                        path: file.to_path_buf(),
                        line: idx + 1,
                        column: 1,
                    },
                });
                if symbols.len() >= 1500 {
                    return;
                }
            }
        }
    });
    symbols.sort_by(|a, b| a.name.cmp(&b.name));
    symbols
}

fn extract_symbol(lang: Language, line: &str) -> Option<(&'static str, String)> {
    let trimmed = line.trim();
    match lang {
        Language::Rust => {
            let s = trimmed
                .strip_prefix("pub(crate) ")
                .or_else(|| trimmed.strip_prefix("pub(super) "))
                .or_else(|| trimmed.strip_prefix("pub "))
                .unwrap_or(trimmed);
            let s = s.strip_prefix("async ").unwrap_or(s);
            let s = s.strip_prefix("unsafe ").unwrap_or(s);
            for (prefix, kind) in [
                ("fn ", "fn"),
                ("struct ", "struct"),
                ("enum ", "enum"),
                ("trait ", "trait"),
                ("mod ", "mod"),
                ("const ", "const"),
                ("type ", "type"),
                ("impl ", "impl"),
            ] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        return Some((kind, name));
                    }
                }
            }
            None
        }
        Language::Python => {
            let s = trimmed.strip_prefix("async ").unwrap_or(trimmed);
            for (prefix, kind) in [("def ", "def"), ("class ", "class")] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        return Some((kind, name));
                    }
                }
            }
            None
        }
        Language::JavaScript | Language::TypeScript => {
            let s = trimmed.strip_prefix("export ").unwrap_or(trimmed);
            let s = s.strip_prefix("default ").unwrap_or(s);
            let s = s.strip_prefix("async ").unwrap_or(s);
            for (prefix, kind) in [
                ("function ", "fn"),
                ("class ", "class"),
                ("interface ", "interface"),
                ("type ", "type"),
            ] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                        .collect();
                    if !name.is_empty() {
                        return Some((kind, name));
                    }
                }
            }
            None
        }
        Language::Go => {
            for (prefix, kind) in [("func ", "func"), ("type ", "type")] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let rest = if rest.starts_with('(') {
                        rest.split(')').nth(1).map(str::trim_start).unwrap_or("")
                    } else {
                        rest
                    };
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        return Some((kind, name));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn walk_source_files(dir: &Path, extra_ignores: &[String], cb: &mut impl FnMut(&Path)) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) || extra_ignores.iter().any(|x| x == &name) {
                continue;
            }
            walk_source_files(&path, extra_ignores, cb);
        } else if meta.is_file() {
            cb(&path);
        }
    }
}

/// Validate a plugin executable before execution (never shell-interpolated).
pub fn validate_plugin_executable(exe: &str) -> Result<(), String> {
    let t = exe.trim();
    if t.is_empty() {
        return Err("Plugin executable cannot be empty.".into());
    }
    if t.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                ';' | '|' | '&' | '`' | '$' | '(' | ')' | '<' | '>' | '\'' | '"'
            )
    }) {
        return Err(format!("Unsafe plugin executable: '{t}'"));
    }
    Ok(())
}

/// Execute a configured IDE extension/plugin safely via argv with workspace context env vars.
pub fn run_plugin(
    plugin: &IdePluginConfig,
    workspace_root: &Path,
    active_file: Option<&Path>,
) -> Result<String, String> {
    if !plugin.enabled {
        return Err(format!("Plugin '{}' is disabled.", plugin.name));
    }
    validate_plugin_executable(&plugin.executable)?;
    let mut cmd = Command::new(&plugin.executable);
    cmd.args(&plugin.args)
        .current_dir(workspace_root)
        .env("OPM_IDE_WORKSPACE", workspace_root);
    if let Some(f) = active_file {
        cmd.env("OPM_IDE_ACTIVE_FILE", f);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Plugin '{}' failed to start: {e}", plugin.name))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = crate::ide::redact_secrets(&format!("{stdout}{stderr}"));
    if output.status.success() {
        Ok(combined)
    } else {
        Err(format!(
            "Plugin '{}' exited with {}: {}",
            plugin.name, output.status, combined
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "opm-ide-ws-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn template_scaffold_search_symbols_and_safe_crud() {
        let root = temp_ws("crud");
        let project = root.join("demo_app");
        let created = create_from_template("rust-cli", &project, "demo_app").unwrap();
        assert!(created.iter().any(|p| p.ends_with("Cargo.toml")));

        let info = detect_project(&project);
        assert_eq!(info.kind, ProjectKind::RustCargo);

        let hits = search_project(&project, "greet", false, &[]);
        assert!(hits.len() >= 2);

        let syms = index_symbols(&project, &[]);
        assert!(syms.iter().any(|s| s.kind == "fn" && s.name == "greet"));
        assert!(syms.iter().any(|s| s.kind == "fn" && s.name == "main"));

        // Safe file CRUD
        let notes = create_file(&project, "notes.txt").unwrap();
        assert!(notes.is_file());
        let renamed = rename_entry(&notes, "readme.txt").unwrap();
        assert!(renamed.is_file());
        let sub = create_dir(&project, "docs").unwrap();
        let moved = move_entry(&renamed, &sub).unwrap();
        assert!(moved.is_file());

        // Refuses path traversal & workspace root deletion
        assert!(create_file(&project, "../escape.txt").is_err());
        assert!(delete_entry(&project, &project, true).is_err());
        assert!(delete_entry(&sub, &project, false).is_err());
        delete_entry(&sub, &project, true).unwrap();

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_settings_and_recent_projects_roundtrip() {
        let root = temp_ws("settings");
        let ws = WorkspaceSettings {
            name: Some("My Workspace".into()),
            theme: Some("abyss".into()),
            tab_width: Some(2),
            ..WorkspaceSettings::default()
        };
        ws.save(&root).unwrap();
        let loaded = WorkspaceSettings::load(&root).unwrap();
        assert_eq!(loaded.name.as_deref(), Some("My Workspace"));
        assert_eq!(loaded.tab_width, Some(2));

        let mut recent = RecentProjects::default();
        recent.record(&detect_project(&root));
        recent.save(&root).unwrap();
        assert_eq!(RecentProjects::load(&root).projects.len(), 1);
        let _ = fs::remove_dir_all(root);
    }
}
