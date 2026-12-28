//! Build, run, test, diagnostics, debugger probe, task runner, and dependency inspection.
//!
//! Uses an extensible `LanguageAdapter` trait with Rust/Cargo as the primary adapter
//! and built-in adapters for Python, Node.js, C/C++, Go, and Shell.

use crate::ide::workspace::ProjectKind;
use crate::ide::{Diagnostic, DiagnosticSeverity, SourceLocation, redact_secrets};
use opm_config::IdeTaskConfig;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Supported build/run/test actions dispatched through a `LanguageAdapter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildAction {
    Build,
    Check,
    Run,
    Test,
    Lint,
    FormatCheck,
}

impl BuildAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Check => "Check",
            Self::Run => "Run",
            Self::Test => "Test",
            Self::Lint => "Lint",
            Self::FormatCheck => "Format",
        }
    }
}

/// Command specification returned by a language adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCommand {
    pub program: String,
    pub args: Vec<String>,
    pub description: String,
}

/// Extensible adapter interface for project toolchains.
pub trait LanguageAdapter {
    fn kind(&self) -> ProjectKind;
    fn name(&self) -> &'static str;
    fn command_for(&self, action: BuildAction, root: &Path) -> Option<AdapterCommand>;
}

pub struct RustCargoAdapter;
impl LanguageAdapter for RustCargoAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::RustCargo
    }
    fn name(&self) -> &'static str {
        "Rust / Cargo"
    }
    fn command_for(&self, action: BuildAction, _root: &Path) -> Option<AdapterCommand> {
        let (args, desc) = match action {
            BuildAction::Build => (vec!["build", "--message-format=short"], "cargo build"),
            BuildAction::Check => (vec!["check", "--message-format=short"], "cargo check"),
            BuildAction::Run => (vec!["run"], "cargo run"),
            BuildAction::Test => (vec!["test", "--", "--nocapture"], "cargo test"),
            BuildAction::Lint => (vec!["clippy", "--message-format=short"], "cargo clippy"),
            BuildAction::FormatCheck => (vec!["fmt", "--check"], "cargo fmt --check"),
        };
        Some(AdapterCommand {
            program: "cargo".into(),
            args: args.into_iter().map(String::from).collect(),
            description: desc.into(),
        })
    }
}

pub struct PythonAdapter;
impl LanguageAdapter for PythonAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::Python
    }
    fn name(&self) -> &'static str {
        "Python"
    }
    fn command_for(&self, action: BuildAction, root: &Path) -> Option<AdapterCommand> {
        let entry = if root.join("main.py").is_file() {
            "main.py"
        } else {
            "app.py"
        };
        match action {
            BuildAction::Check | BuildAction::Build => Some(AdapterCommand {
                program: "python3".into(),
                args: vec!["-m".into(), "py_compile".into(), entry.into()],
                description: format!("python3 -m py_compile {entry}"),
            }),
            BuildAction::Run => Some(AdapterCommand {
                program: "python3".into(),
                args: vec![entry.into()],
                description: format!("python3 {entry}"),
            }),
            BuildAction::Test => Some(AdapterCommand {
                program: "python3".into(),
                args: vec!["-m".into(), "unittest".into(), "discover".into()],
                description: "python3 -m unittest discover".into(),
            }),
            _ => None,
        }
    }
}

pub struct NodeAdapter;
impl LanguageAdapter for NodeAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::NodeJs
    }
    fn name(&self) -> &'static str {
        "Node.js"
    }
    fn command_for(&self, action: BuildAction, _root: &Path) -> Option<AdapterCommand> {
        match action {
            BuildAction::Build => Some(AdapterCommand {
                program: "npm".into(),
                args: vec!["run".into(), "build".into()],
                description: "npm run build".into(),
            }),
            BuildAction::Run => Some(AdapterCommand {
                program: "node".into(),
                args: vec!["index.js".into()],
                description: "node index.js".into(),
            }),
            BuildAction::Test => Some(AdapterCommand {
                program: "npm".into(),
                args: vec!["test".into()],
                description: "npm test".into(),
            }),
            _ => None,
        }
    }
}

pub struct CCppAdapter;
impl LanguageAdapter for CCppAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::CCpp
    }
    fn name(&self) -> &'static str {
        "C / C++ (Make)"
    }
    fn command_for(&self, action: BuildAction, root: &Path) -> Option<AdapterCommand> {
        match action {
            BuildAction::Build | BuildAction::Check => Some(AdapterCommand {
                program: "make".into(),
                args: Vec::new(),
                description: "make".into(),
            }),
            BuildAction::Test if root.join("Makefile").is_file() => Some(AdapterCommand {
                program: "make".into(),
                args: vec!["test".into()],
                description: "make test".into(),
            }),
            _ => None,
        }
    }
}

pub struct GoAdapter;
impl LanguageAdapter for GoAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::Go
    }
    fn name(&self) -> &'static str {
        "Go"
    }
    fn command_for(&self, action: BuildAction, _root: &Path) -> Option<AdapterCommand> {
        match action {
            BuildAction::Build => Some(AdapterCommand {
                program: "go".into(),
                args: vec!["build".into(), "./...".into()],
                description: "go build ./...".into(),
            }),
            BuildAction::Check => Some(AdapterCommand {
                program: "go".into(),
                args: vec!["vet".into(), "./...".into()],
                description: "go vet ./...".into(),
            }),
            BuildAction::Run => Some(AdapterCommand {
                program: "go".into(),
                args: vec!["run".into(), ".".into()],
                description: "go run .".into(),
            }),
            BuildAction::Test => Some(AdapterCommand {
                program: "go".into(),
                args: vec!["test".into(), "./...".into()],
                description: "go test ./...".into(),
            }),
            _ => None,
        }
    }
}

pub struct ShellAdapter;
impl LanguageAdapter for ShellAdapter {
    fn kind(&self) -> ProjectKind {
        ProjectKind::Shell
    }
    fn name(&self) -> &'static str {
        "Shell"
    }
    fn command_for(&self, action: BuildAction, _root: &Path) -> Option<AdapterCommand> {
        match action {
            BuildAction::Check | BuildAction::Lint => Some(AdapterCommand {
                program: "bash".into(),
                args: vec!["-n".into(), "run.sh".into()],
                description: "bash -n run.sh".into(),
            }),
            BuildAction::Run => Some(AdapterCommand {
                program: "bash".into(),
                args: vec!["run.sh".into()],
                description: "bash run.sh".into(),
            }),
            _ => None,
        }
    }
}

/// Resolve the built-in adapter for a detected `ProjectKind`.
pub fn adapter_for(kind: ProjectKind) -> Option<Box<dyn LanguageAdapter>> {
    match kind {
        ProjectKind::RustCargo => Some(Box::new(RustCargoAdapter)),
        ProjectKind::Python => Some(Box::new(PythonAdapter)),
        ProjectKind::NodeJs => Some(Box::new(NodeAdapter)),
        ProjectKind::CCpp => Some(Box::new(CCppAdapter)),
        ProjectKind::Go => Some(Box::new(GoAdapter)),
        ProjectKind::Shell => Some(Box::new(ShellAdapter)),
        ProjectKind::OpmPackage | ProjectKind::Generic => None,
    }
}

/// Toolchain or debugger probe result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAvailability {
    pub name: &'static str,
    pub category: &'static str,
    pub available: bool,
    pub version: Option<String>,
    pub path: Option<String>,
}

/// Probe installed compilers, build tools, runtimes, and debuggers honestly.
pub fn detect_toolchains() -> Vec<ToolAvailability> {
    let specs: &[(&str, &str, &[&str])] = &[
        ("rustc", "compiler", &["--version"]),
        ("cargo", "build", &["--version"]),
        ("rustfmt", "formatter", &["--version"]),
        ("clippy-driver", "linter", &["--version"]),
        ("clang", "compiler", &["--version"]),
        ("gcc", "compiler", &["--version"]),
        ("make", "build", &["--version"]),
        ("python3", "runtime", &["--version"]),
        ("node", "runtime", &["--version"]),
        ("npm", "build", &["--version"]),
        ("go", "compiler", &["version"]),
        ("git", "vcs", &["--version"]),
        ("gdb", "debugger", &["--version"]),
        ("lldb", "debugger", &["--version"]),
        ("rust-gdb", "debugger", &["--version"]),
        ("rust-lldb", "debugger", &["--version"]),
    ];
    specs
        .iter()
        .map(|(name, cat, args)| probe_tool(name, cat, args))
        .collect()
}

/// Honest debugger status summary for the IDE Debug panel.
pub fn detect_debuggers() -> Vec<ToolAvailability> {
    detect_toolchains()
        .into_iter()
        .filter(|t| t.category == "debugger")
        .collect()
}

fn probe_tool(name: &'static str, category: &'static str, args: &[&str]) -> ToolAvailability {
    let path = find_in_path(name);
    let Some(ref p) = path else {
        return ToolAvailability {
            name,
            category,
            available: false,
            version: None,
            path: None,
        };
    };
    let output = Command::new(p).args(args).output();
    match output {
        Ok(o) if o.status.success() => {
            let txt = String::from_utf8_lossy(&o.stdout);
            let err = String::from_utf8_lossy(&o.stderr);
            let version = txt
                .lines()
                .next()
                .or_else(|| err.lines().next())
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty());
            ToolAvailability {
                name,
                category,
                available: true,
                version,
                path: Some(p.to_string_lossy().to_string()),
            }
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            let txt = String::from_utf8_lossy(&o.stdout);
            let detail = err
                .lines()
                .next()
                .or_else(|| txt.lines().next())
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty());
            ToolAvailability {
                name,
                category,
                available: false,
                version: detail,
                path: Some(p.to_string_lossy().to_string()),
            }
        }
        Err(_) => ToolAvailability {
            name,
            category,
            available: false,
            version: None,
            path: Some(p.to_string_lossy().to_string()),
        },
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Summary of test counts parsed from tool output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestSummary {
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub failed_names: Vec<String>,
}

/// Completed result of a build/run/test/task command.
#[derive(Debug, Clone)]
pub struct CommandRunResult {
    pub description: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub output: String,
    pub diagnostics: Vec<Diagnostic>,
    pub test_summary: Option<TestSummary>,
}

/// Execute an `AdapterCommand` cleanly inside `root` and parse diagnostics & test results.
pub fn run_adapter_command(cmd_spec: &AdapterCommand, root: &Path) -> CommandRunResult {
    let output = Command::new(&cmd_spec.program)
        .args(&cmd_spec.args)
        .current_dir(root)
        .output();
    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = redact_secrets(&format!("{stdout}\n{stderr}"));
            let diagnostics = parse_diagnostics(&combined, root);
            let test_summary = parse_test_summary(&combined);
            CommandRunResult {
                description: cmd_spec.description.clone(),
                success: out.status.success(),
                exit_code: out.status.code(),
                output: combined,
                diagnostics,
                test_summary,
            }
        }
        Err(e) => CommandRunResult {
            description: cmd_spec.description.clone(),
            success: false,
            exit_code: None,
            output: format!("Failed to execute '{}': {e}", cmd_spec.program),
            diagnostics: vec![Diagnostic {
                severity: DiagnosticSeverity::Error,
                code: None,
                message: format!("Toolchain '{}' unavailable: {e}", cmd_spec.program),
                location: None,
                snippet: None,
            }],
            test_summary: None,
        },
    }
}

/// Execute a user-configured `IdeTaskConfig` safely via argv.
pub fn run_configured_task(task: &IdeTaskConfig, root: &Path) -> CommandRunResult {
    if task.command.trim().is_empty() {
        return CommandRunResult {
            description: task.name.clone(),
            success: false,
            exit_code: None,
            output: "Task command is empty.".into(),
            diagnostics: Vec::new(),
            test_summary: None,
        };
    }
    let cwd = task
        .cwd
        .as_deref()
        .map(|c| {
            let p = Path::new(c);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            }
        })
        .unwrap_or_else(|| root.to_path_buf());
    let spec = AdapterCommand {
        program: task.command.clone(),
        args: task.args.clone(),
        description: format!("{}: {} {}", task.name, task.command, task.args.join(" ")),
    };
    run_adapter_command(&spec, &cwd)
}

/// Parse compiler/linter diagnostics (Cargo short format, GCC/Clang, Go, Python tracebacks)
/// into navigable `Diagnostic` entries.
pub fn parse_diagnostics(output: &str, root: &Path) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        // Format: path/to/file.rs:12:5: error[E0308]: mismatched types
        if let Some(d) = parse_colon_diagnostic(trimmed, root) {
            diags.push(d);
            continue;
        }
        // Python traceback: File "path.py", line 42
        if let Some(rest) = trimmed.strip_prefix("File \"") {
            if let Some((file_part, tail)) = rest.split_once("\", line ") {
                let line_num: usize = tail
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(1);
                let path = resolve_diag_path(file_part, root);
                diags.push(Diagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: None,
                    message: trimmed.to_string(),
                    location: Some(SourceLocation {
                        path,
                        line: line_num,
                        column: 1,
                    }),
                    snippet: None,
                });
            }
        }
    }
    diags
}

fn parse_colon_diagnostic(line: &str, root: &Path) -> Option<Diagnostic> {
    let parts: Vec<&str> = line.splitn(4, ':').collect();
    if parts.len() < 4 {
        return None;
    }
    let path_str = parts[0].trim();
    if path_str.is_empty() || path_str.contains(' ') {
        return None;
    }
    let line_num = parts[1].trim().parse::<usize>().ok()?;
    let col_num = parts[2].trim().parse::<usize>().ok()?;
    let rest = parts[3].trim();
    let lower = rest.to_ascii_lowercase();
    let (severity, msg) = if lower.starts_with("error") {
        (DiagnosticSeverity::Error, rest.to_string())
    } else if lower.starts_with("warning") {
        (DiagnosticSeverity::Warning, rest.to_string())
    } else if lower.starts_with("note") {
        (DiagnosticSeverity::Note, rest.to_string())
    } else if lower.starts_with("help") {
        (DiagnosticSeverity::Help, rest.to_string())
    } else {
        return None;
    };
    let code = rest.find('[').and_then(|s| {
        rest[s + 1..]
            .find(']')
            .map(|e| rest[s + 1..s + 1 + e].to_string())
    });
    Some(Diagnostic {
        severity,
        code,
        message: msg,
        location: Some(SourceLocation {
            path: resolve_diag_path(path_str, root),
            line: line_num.max(1),
            column: col_num.max(1),
        }),
        snippet: None,
    })
}

fn resolve_diag_path(raw: &str, root: &Path) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

/// Parse `cargo test` summary lines into structured counts and failed test names.
pub fn parse_test_summary(output: &str) -> Option<TestSummary> {
    let mut summary = TestSummary::default();
    let mut found = false;
    for line in output.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test ") {
            if let Some(name) = rest.strip_suffix(" ... FAILED") {
                summary.failed_names.push(name.to_string());
            }
        }
        if t.starts_with("test result:") {
            found = true;
            for seg in t.split(';') {
                let words: Vec<&str> = seg.split_whitespace().collect();
                for pair in words.windows(2) {
                    if let Ok(n) = pair[0].parse::<usize>() {
                        match pair[1].trim_end_matches('.') {
                            "passed" => summary.passed += n,
                            "failed" => summary.failed += n,
                            "ignored" => summary.ignored += n,
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    found.then_some(summary)
}

/// Dependency entry reported by the integrated OPM dependency inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDependency {
    pub source: &'static str,
    pub name: String,
    pub requirement: String,
    pub section: &'static str,
    pub opm_installed_version: Option<String>,
}

/// Inspect dependencies declared in `Cargo.toml`, `opm.toml`, or `package.json`,
/// cross-referenced with OPM's installed package database when available.
pub fn inspect_project_dependencies(
    root: &Path,
    opm_root: Option<&Path>,
) -> Vec<ProjectDependency> {
    let opm_installed: BTreeMap<String, String> = opm_root
        .and_then(|r| crate::package_manager::list_installed_records(r).ok())
        .map(|recs| recs.into_iter().map(|r| (r.name, r.version)).collect())
        .unwrap_or_default();

    let mut deps = Vec::new();
    // 1. Cargo.toml
    let cargo_toml = root.join("Cargo.toml");
    if let Ok(raw) = fs::read_to_string(cargo_toml) {
        if let Ok(val) = toml::from_str::<toml::Value>(&raw) {
            for (table_key, section) in [
                ("dependencies", "runtime"),
                ("dev-dependencies", "dev"),
                ("build-dependencies", "build"),
            ] {
                if let Some(tbl) = val.get(table_key).and_then(|v| v.as_table()) {
                    for (k, v) in tbl {
                        let req = v
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| {
                                v.get("version")
                                    .and_then(|x| x.as_str())
                                    .map(str::to_string)
                            })
                            .or_else(|| {
                                v.get("path")
                                    .and_then(|x| x.as_str())
                                    .map(|p| format!("path:{p}"))
                            })
                            .unwrap_or_else(|| "*".into());
                        deps.push(ProjectDependency {
                            source: "Cargo.toml",
                            name: k.clone(),
                            requirement: req,
                            section,
                            opm_installed_version: opm_installed.get(k).cloned(),
                        });
                    }
                }
            }
            if let Some(tbl) = val
                .get("workspace")
                .and_then(|w| w.get("dependencies"))
                .and_then(|v| v.as_table())
            {
                for (k, v) in tbl {
                    let req = v
                        .as_str()
                        .map(str::to_string)
                        .or_else(|| {
                            v.get("version")
                                .and_then(|x| x.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "*".into());
                    deps.push(ProjectDependency {
                        source: "Cargo.toml",
                        name: k.clone(),
                        requirement: req,
                        section: "workspace",
                        opm_installed_version: opm_installed.get(k).cloned(),
                    });
                }
            }
        }
    }
    // 2. opm.toml
    let opm_toml = root.join("opm.toml");
    if let Ok(raw) = fs::read_to_string(opm_toml) {
        if let Ok(manifest) = crate::parse_manifest(&raw) {
            for (k, v) in manifest.dependencies.iter() {
                deps.push(ProjectDependency {
                    source: "opm.toml",
                    name: k.clone(),
                    requirement: v.clone(),
                    section: "opm",
                    opm_installed_version: opm_installed.get(k).cloned(),
                });
            }
        }
    }
    // 3. package.json
    let pkg_json = root.join("package.json");
    if let Ok(raw) = fs::read_to_string(pkg_json) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            for (key, section) in [("dependencies", "runtime"), ("devDependencies", "dev")] {
                if let Some(obj) = val.get(key).and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        deps.push(ProjectDependency {
                            source: "package.json",
                            name: k.clone(),
                            requirement: v.as_str().unwrap_or("*").to_string(),
                            section,
                            opm_installed_version: opm_installed.get(k).cloned(),
                        });
                    }
                }
            }
        }
    }
    deps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_diagnostics_and_test_summary() {
        let root = Path::new("/ws");
        let sample = "\
src/main.rs:12:5: error[E0308]: mismatched types
src/lib.rs:4:1: warning: unused variable
test tests::alpha ... ok
test tests::beta ... FAILED
test result: FAILED. 3 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out";
        let diags = parse_diagnostics(sample, root);
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));
        assert_eq!(diags[0].location.as_ref().unwrap().line, 12);
        assert_eq!(diags[0].location.as_ref().unwrap().column, 5);
        assert_eq!(diags[1].severity, DiagnosticSeverity::Warning);

        let ts = parse_test_summary(sample).unwrap();
        assert_eq!(ts.passed, 3);
        assert_eq!(ts.failed, 1);
        assert_eq!(ts.ignored, 2);
        assert_eq!(ts.failed_names, vec!["tests::beta"]);
    }

    #[test]
    fn detects_toolchains_and_reports_debugger_honestly() {
        let tools = detect_toolchains();
        assert!(tools.iter().any(|t| t.name == "rustc"));
        let debuggers = detect_debuggers();
        assert!(!debuggers.is_empty());
        assert!(debuggers.iter().all(|d| d.category == "debugger"));
    }
}
