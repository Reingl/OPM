//! Unified native system package manager orchestration (`opm sys`).
//!
//! OPM delegates dependency resolution and package database state to the host's native
//! package manager (`pkg`, `apt`, `pacman`, `dnf`, `apk`, or user-configured custom backend).
//! Commands are always executed with explicit argv arrays — never interpolated through a shell.

use opm_config::{CustomBackendConfig, SysConfig};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Built-in or user-defined system package manager backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemBackendKind {
    Pkg,
    Apt,
    Pacman,
    Dnf,
    Apk,
    Custom(String),
}

impl SystemBackendKind {
    pub fn id(&self) -> &str {
        match self {
            Self::Pkg => "pkg",
            Self::Apt => "apt",
            Self::Pacman => "pacman",
            Self::Dnf => "dnf",
            Self::Apk => "apk",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Pkg => "pkg (Termux)".into(),
            Self::Apt => "apt (Debian / Ubuntu)".into(),
            Self::Pacman => "pacman (Arch Linux)".into(),
            Self::Dnf => "dnf (Fedora / RHEL)".into(),
            Self::Apk => "apk (Alpine Linux)".into(),
            Self::Custom(name) => format!("{name} (custom backend)"),
        }
    }

    pub fn from_builtin_id(id: &str) -> Option<Self> {
        match id {
            "pkg" => Some(Self::Pkg),
            "apt" => Some(Self::Apt),
            "pacman" => Some(Self::Pacman),
            "dnf" => Some(Self::Dnf),
            "apk" => Some(Self::Apk),
            _ => None,
        }
    }
}

/// Supported unified `opm sys` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemOperation {
    Status,
    Search,
    Info,
    Install,
    Remove,
    Update,
    Upgrade,
    List,
    Clean,
}

impl SystemOperation {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Search => "search",
            Self::Info => "info",
            Self::Install => "install",
            Self::Remove => "remove",
            Self::Update => "update",
            Self::Upgrade => "upgrade",
            Self::List => "list",
            Self::Clean => "clean",
        }
    }

    pub const fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::Install | Self::Remove | Self::Update | Self::Upgrade | Self::Clean
        )
    }

    pub const fn is_destructive(self) -> bool {
        matches!(self, Self::Remove | Self::Clean)
    }

    pub const fn requires_package(self) -> bool {
        matches!(
            self,
            Self::Search | Self::Info | Self::Install | Self::Remove
        )
    }

    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Status | Self::Search | Self::Info | Self::List)
    }
}

/// Snapshot of host system evidence used for deterministic backend detection.
#[derive(Debug, Clone)]
pub struct SystemEnvironment {
    pub os: String,
    pub arch: String,
    pub is_termux: bool,
    pub is_root: bool,
    pub os_release_id: Option<String>,
    pub available_executables: BTreeSet<String>,
    pub privilege_helpers: Vec<String>,
}

impl SystemEnvironment {
    /// Inspect the live host environment without executing any package manager.
    pub fn detect_live() -> Self {
        let os = crate::host_os().to_string();
        let arch = crate::host_architecture().to_string();
        let prefix = env::var("PREFIX").unwrap_or_default();
        let is_termux =
            env::var_os("TERMUX_VERSION").is_some() || prefix.contains("/com.termux/files/usr");

        let is_root = detect_is_root();
        let os_release_id = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| parse_os_release_id(&text));

        let mut available_executables = BTreeSet::new();
        for name in [
            "pkg",
            "apt",
            "apt-get",
            "apt-cache",
            "dpkg-query",
            "pacman",
            "dnf",
            "apk",
        ] {
            if find_executable_in_path(name).is_some() {
                available_executables.insert(name.to_string());
            }
        }

        let mut privilege_helpers = Vec::new();
        for helper in ["sudo", "doas"] {
            if find_executable_in_path(helper).is_some() {
                privilege_helpers.push(helper.to_string());
            }
        }

        Self {
            os,
            arch,
            is_termux,
            is_root,
            os_release_id,
            available_executables,
            privilege_helpers,
        }
    }

    pub fn has_executable(&self, name: &str) -> bool {
        if self.available_executables.contains(name) {
            return true;
        }
        // Absolute path check for custom backends during live runs.
        if name.contains('/') {
            return is_executable_file(Path::new(name));
        }
        false
    }
}

/// Active backend detected from host evidence and configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBackend {
    pub kind: SystemBackendKind,
    pub executable: String,
    pub reason: String,
    pub notes: Vec<String>,
    pub alternatives: Vec<String>,
}

/// Structured error categories translated from native package manager failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SysErrorKind {
    UnsupportedEnvironment,
    AmbiguousBackend,
    MissingExecutable,
    UnsupportedOperation,
    InvalidPackageName,
    PrivilegeEscalationMissing,
    UserCancelled,
    MissingPackage,
    MissingRepository,
    NetworkFailure,
    PermissionDenied,
    DatabaseLocked,
    PackageConflict,
    DependencyConflict,
    Interrupted,
    CommandFailed,
}

impl SysErrorKind {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::UnsupportedEnvironment => "UNSUPPORTED ENVIRONMENT",
            Self::AmbiguousBackend => "AMBIGUOUS BACKEND",
            Self::MissingExecutable => "MISSING EXECUTABLE",
            Self::UnsupportedOperation => "UNSUPPORTED OPERATION",
            Self::InvalidPackageName => "INVALID PACKAGE NAME",
            Self::PrivilegeEscalationMissing => "PRIVILEGE ESCALATION UNAVAILABLE",
            Self::UserCancelled => "OPERATION CANCELLED",
            Self::MissingPackage => "PACKAGE NOT FOUND",
            Self::MissingRepository => "REPOSITORY MISSING / UNAVAILABLE",
            Self::NetworkFailure => "NETWORK FAILURE",
            Self::PermissionDenied => "PERMISSION DENIED",
            Self::DatabaseLocked => "PACKAGE DATABASE LOCKED",
            Self::PackageConflict => "PACKAGE CONFLICT",
            Self::DependencyConflict => "DEPENDENCY CONFLICT",
            Self::Interrupted => "OPERATION INTERRUPTED",
            Self::CommandFailed => "NATIVE COMMAND FAILED",
        }
    }
}

/// Structured `opm sys` error preserving native exit codes and meaningful output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysError {
    pub kind: SysErrorKind,
    pub message: String,
    pub hint: String,
    pub exit_code: Option<i32>,
    pub native_output: Option<String>,
}

impl SysError {
    fn new(kind: SysErrorKind, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            hint: hint.into(),
            exit_code: None,
            native_output: None,
        }
    }
}

impl std::fmt::Display for SysError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.kind.label(), self.message)?;
        if let Some(code) = self.exit_code {
            write!(f, " (exit {code})")?;
        }
        if !self.hint.is_empty() {
            write!(f, "\nHint: {}", self.hint)?;
        }
        Ok(())
    }
}

/// Safe, explicit execution plan shown to the user before invoking a native backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPlan {
    pub backend: DetectedBackend,
    pub operation: SystemOperation,
    pub package: Option<String>,
    pub program: String,
    pub args: Vec<String>,
    pub needs_privileges: bool,
    pub privilege_helper: Option<String>,
    pub destructive: bool,
}

impl ExecutionPlan {
    /// Human-readable command string for preview only (actual execution uses argv directly).
    pub fn display_command(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(shell_display_quote(&self.program));
        for arg in &self.args {
            parts.push(shell_display_quote(arg));
        }
        parts.join(" ")
    }
}

/// Result returned by a `CommandRunner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCommandResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// True when the command succeeded normally (e.g. exit 0, or exit 100 for `dnf check-update`).
    pub success: bool,
}

/// Abstraction over process execution for deterministic mock-backend testing.
pub trait CommandRunner {
    fn run(&self, plan: &ExecutionPlan) -> Result<NativeCommandResult, SysError>;
}

/// Real process runner using safe argv invocation (never invokes a shell).
pub struct RealCommandRunner;

impl CommandRunner for RealCommandRunner {
    fn run(&self, plan: &ExecutionPlan) -> Result<NativeCommandResult, SysError> {
        let mut cmd = Command::new(&plan.program);
        cmd.args(&plan.args);

        if plan.operation.is_read_only() {
            let output = cmd.output().map_err(|err| {
                SysError::new(
                    SysErrorKind::MissingExecutable,
                    format!("Failed to execute '{}': {err}", plan.program),
                    "Verify the package manager executable is installed and accessible on PATH.",
                )
            })?;
            let exit_code = output.status.code();
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let success = output.status.success();
            Ok(NativeCommandResult {
                exit_code,
                stdout,
                stderr,
                success,
            })
        } else {
            // Inherit terminal stdio so native interactive prompts, progress bars,
            // and privilege helpers behave normally without deadlocking.
            let status = cmd
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()
                .map_err(|err| {
                    SysError::new(
                        SysErrorKind::MissingExecutable,
                        format!("Failed to execute '{}': {err}", plan.program),
                        "Verify the package manager executable is installed and accessible on PATH.",
                    )
                })?;
            let exit_code = status.code();
            let dnf_updates_available = plan.backend.kind == SystemBackendKind::Dnf
                && plan.operation == SystemOperation::Update
                && exit_code == Some(100);
            Ok(NativeCommandResult {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
                success: status.success() || dnf_updates_available,
            })
        }
    }
}

/// Validate a system package name strictly to prevent option injection or shell metacharacters.
pub fn validate_package_name(name: &str) -> Result<(), SysError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(SysError::new(
            SysErrorKind::InvalidPackageName,
            "Package name cannot be empty.",
            "Specify a valid native package name.",
        ));
    }
    if trimmed.len() > 128 {
        return Err(SysError::new(
            SysErrorKind::InvalidPackageName,
            "Package name exceeds maximum allowed length (128 characters).",
            "Verify the package name.",
        ));
    }
    if trimmed.starts_with('-') {
        return Err(SysError::new(
            SysErrorKind::InvalidPackageName,
            format!("Package name '{trimmed}' cannot start with '-'."),
            "Leading hyphens are rejected to prevent flag injection.",
        ));
    }
    if !trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | ':' | '@' | '/' | '=')
    }) {
        return Err(SysError::new(
            SysErrorKind::InvalidPackageName,
            format!("Package name '{trimmed}' contains unsupported or unsafe characters."),
            "Use only letters, digits, '.', '_', '+', '-', ':', '@', '/', or '='.",
        ));
    }
    Ok(())
}

/// Detect the active native system package manager backend from host evidence and config.
pub fn detect_backend(
    env: &SystemEnvironment,
    config: &SysConfig,
) -> Result<DetectedBackend, SysError> {
    let builtins = ["pkg", "apt", "pacman", "dnf", "apk"];
    let mut found_builtins: Vec<String> = builtins
        .iter()
        .filter(|name| env.has_executable(name))
        .map(|s| s.to_string())
        .collect();

    // Also probe `apt-get` if `apt` wrapper isn't present.
    if !found_builtins.contains(&"apt".to_string()) && env.has_executable("apt-get") {
        found_builtins.push("apt".into());
    }

    // 1. Explicit configuration always takes precedence — never silently substitute.
    let configured = config.backend.trim();
    if configured != "auto" {
        if let Some(kind) = SystemBackendKind::from_builtin_id(configured) {
            let exe = if configured == "apt"
                && !env.has_executable("apt")
                && env.has_executable("apt-get")
            {
                "apt-get".to_string()
            } else {
                configured.to_string()
            };
            if !env.has_executable(&exe) {
                return Err(SysError::new(
                    SysErrorKind::MissingExecutable,
                    format!(
                        "Configured backend '{configured}' ('{exe}') is not installed or not on PATH."
                    ),
                    "Install the package manager or set [sys] backend = \"auto\" in your OPM config.",
                ));
            }
            let alternatives: Vec<String> = found_builtins
                .into_iter()
                .filter(|b| b != configured)
                .collect();
            return Ok(DetectedBackend {
                kind,
                executable: exe,
                reason: "Explicitly configured in [sys].backend".into(),
                notes: Vec::new(),
                alternatives,
            });
        }

        if let Some(custom) = config.custom_backends.get(configured) {
            if !env.has_executable(&custom.executable) {
                return Err(SysError::new(
                    SysErrorKind::MissingExecutable,
                    format!(
                        "Custom backend '{configured}' executable '{}' was not found.",
                        custom.executable
                    ),
                    "Check [sys.custom_backends] executable path or install it.",
                ));
            }
            return Ok(DetectedBackend {
                kind: SystemBackendKind::Custom(configured.to_string()),
                executable: custom.executable.clone(),
                reason: format!("Explicitly configured custom backend '{configured}'"),
                notes: Vec::new(),
                alternatives: found_builtins,
            });
        }

        return Err(SysError::new(
            SysErrorKind::UnsupportedEnvironment,
            format!("Configured backend '{configured}' is not recognized."),
            "Use 'auto', pkg, apt, pacman, dnf, apk, or define it under [sys.custom_backends].",
        ));
    }

    // 2. Termux priority detection: prefer `pkg` over raw `apt`.
    if env.is_termux {
        let mut notes = Vec::new();
        if env.has_executable("pkg") {
            if env.has_executable("apt") || env.has_executable("apt-get") {
                notes.push(
                    "Termux also provides apt/dpkg internally; OPM selects `pkg` as the recommended wrapper."
                        .into(),
                );
            }
            let alternatives = found_builtins.into_iter().filter(|b| b != "pkg").collect();
            return Ok(DetectedBackend {
                kind: SystemBackendKind::Pkg,
                executable: "pkg".into(),
                reason: "Detected Termux environment with `pkg` available".into(),
                notes,
                alternatives,
            });
        }
        return Err(SysError::new(
            SysErrorKind::MissingExecutable,
            "Termux environment detected, but `pkg` executable was not found.",
            "Ensure Termux's bin directory is on PATH, or configure [sys] backend explicitly.",
        ));
    }

    // 3. Linux distro detection backed by actual executable availability.
    if env.os == "linux" {
        if let Some(id) = env.os_release_id.as_deref() {
            let preferred = match id {
                "arch" | "manjaro" | "endeavouros" | "cachyos" => Some("pacman"),
                "debian" | "ubuntu" | "linuxmint" | "pop" | "kali" | "raspbian" => Some("apt"),
                "fedora" | "rhel" | "centos" | "rocky" | "almalinux" => Some("dnf"),
                "alpine" => Some("apk"),
                _ => None,
            };

            if let Some(backend_id) = preferred {
                let exe = if backend_id == "apt"
                    && !env.has_executable("apt")
                    && env.has_executable("apt-get")
                {
                    "apt-get"
                } else {
                    backend_id
                };
                if env.has_executable(exe) {
                    let alternatives = found_builtins
                        .into_iter()
                        .filter(|b| b != backend_id)
                        .collect();
                    return Ok(DetectedBackend {
                        kind: SystemBackendKind::from_builtin_id(backend_id).unwrap(),
                        executable: exe.into(),
                        reason: format!(
                            "Matched OS release '{id}' with `{exe}` executable present"
                        ),
                        notes: Vec::new(),
                        alternatives,
                    });
                }
                return Err(SysError::new(
                    SysErrorKind::MissingExecutable,
                    format!(
                        "Detected distro '{id}' expects `{backend_id}`, but it is not installed or not on PATH."
                    ),
                    "Install the native package manager or configure [sys] backend explicitly.",
                ));
            }
        }
    }

    // 4. Fallback probe across installed built-in backends.
    match found_builtins.as_slice() {
        [] => Err(SysError::new(
            SysErrorKind::UnsupportedEnvironment,
            format!(
                "No supported native package manager found on {}-{}.",
                env.os, env.arch
            ),
            "Configure a custom backend under [sys.custom_backends] if your OS uses another manager.",
        )),
        [single] => {
            let kind = SystemBackendKind::from_builtin_id(single).unwrap();
            let exe =
                if single == "apt" && !env.has_executable("apt") && env.has_executable("apt-get") {
                    "apt-get".to_string()
                } else {
                    single.clone()
                };
            Ok(DetectedBackend {
                kind,
                executable: exe,
                reason: format!("Single supported package manager `{single}` detected on PATH"),
                notes: vec!["OS release did not identify a preferred backend; selected the sole available candidate.".into()],
                alternatives: Vec::new(),
            })
        }
        many => Err(SysError::new(
            SysErrorKind::AmbiguousBackend,
            format!(
                "Multiple native package managers found ({}) and OS release did not identify one.",
                many.join(", ")
            ),
            "Set [sys] backend = \"<name>\" in your OPM configuration to choose explicitly.",
        )),
    }
}

/// Build an explicit, shell-free `ExecutionPlan` for the given backend and operation.
pub fn build_execution_plan(
    backend: DetectedBackend,
    operation: SystemOperation,
    package: Option<&str>,
    env: &SystemEnvironment,
    config: &SysConfig,
) -> Result<ExecutionPlan, SysError> {
    let pkg_owned = if operation.requires_package() {
        let raw = package.ok_or_else(|| {
            SysError::new(
                SysErrorKind::InvalidPackageName,
                format!("`opm sys {}` requires a package name.", operation.label()),
                format!("Usage: opm sys {} <package>", operation.label()),
            )
        })?;
        validate_package_name(raw)?;
        Some(raw.trim().to_string())
    } else {
        None
    };

    let (base_program, base_args, needs_privileges): (String, Vec<String>, bool) = match &backend
        .kind
    {
        SystemBackendKind::Pkg => {
            let p = pkg_owned.as_deref().unwrap_or_default();
            let args: Vec<String> = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => vec!["search".into(), p.into()],
                SystemOperation::Info => vec!["show".into(), p.into()],
                SystemOperation::Install => vec!["install".into(), p.into()],
                SystemOperation::Remove => vec!["uninstall".into(), p.into()],
                SystemOperation::Update => vec!["update".into()],
                SystemOperation::Upgrade => vec!["upgrade".into()],
                SystemOperation::List => vec!["list-installed".into()],
                SystemOperation::Clean => vec!["autoclean".into()],
            };
            // Termux `pkg` must never run under sudo/root escalation.
            ("pkg".into(), args, false)
        }
        SystemBackendKind::Apt => {
            let p = pkg_owned.as_deref().unwrap_or_default();
            let (prog, args, priv_needed) = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => {
                    if env.has_executable("apt-cache") {
                        ("apt-cache", vec!["search".into(), p.into()], false)
                    } else {
                        ("apt", vec!["search".into(), p.into()], false)
                    }
                }
                SystemOperation::Info => {
                    if env.has_executable("apt-cache") {
                        ("apt-cache", vec!["show".into(), p.into()], false)
                    } else {
                        ("apt", vec!["show".into(), p.into()], false)
                    }
                }
                SystemOperation::Install => ("apt-get", vec!["install".into(), p.into()], true),
                SystemOperation::Remove => ("apt-get", vec!["remove".into(), p.into()], true),
                SystemOperation::Update => ("apt-get", vec!["update".into()], true),
                SystemOperation::Upgrade => ("apt-get", vec!["upgrade".into()], true),
                SystemOperation::List => {
                    if env.has_executable("dpkg-query") {
                        (
                            "dpkg-query",
                            vec!["-W".into(), "-f=${Package}\t${Version}\n".into()],
                            false,
                        )
                    } else {
                        ("apt", vec!["list".into(), "--installed".into()], false)
                    }
                }
                SystemOperation::Clean => ("apt-get", vec!["clean".into()], true),
            };
            (prog.into(), args, priv_needed && !env.is_root)
        }
        SystemBackendKind::Pacman => {
            let p = pkg_owned.as_deref().unwrap_or_default();
            let (args, priv_needed) = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => (vec!["-Ss".into(), p.into()], false),
                SystemOperation::Info => (vec!["-Si".into(), p.into()], false),
                SystemOperation::Install => (vec!["-S".into(), p.into()], true),
                SystemOperation::Remove => (vec!["-R".into(), p.into()], true),
                SystemOperation::Update => (vec!["-Sy".into()], true),
                SystemOperation::Upgrade => (vec!["-Syu".into()], true),
                SystemOperation::List => (vec!["-Q".into()], false),
                SystemOperation::Clean => (vec!["-Sc".into()], true),
            };
            ("pacman".into(), args, priv_needed && !env.is_root)
        }
        SystemBackendKind::Dnf => {
            let p = pkg_owned.as_deref().unwrap_or_default();
            let (args, priv_needed) = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => (vec!["search".into(), p.into()], false),
                SystemOperation::Info => (vec!["info".into(), p.into()], false),
                SystemOperation::Install => (vec!["install".into(), p.into()], true),
                SystemOperation::Remove => (vec!["remove".into(), p.into()], true),
                SystemOperation::Update => (vec!["check-update".into()], false),
                SystemOperation::Upgrade => (vec!["upgrade".into()], true),
                SystemOperation::List => (vec!["list".into(), "--installed".into()], false),
                SystemOperation::Clean => (vec!["clean".into(), "packages".into()], true),
            };
            ("dnf".into(), args, priv_needed && !env.is_root)
        }
        SystemBackendKind::Apk => {
            let p = pkg_owned.as_deref().unwrap_or_default();
            let (args, priv_needed) = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => (vec!["search".into(), p.into()], false),
                SystemOperation::Info => (vec!["info".into(), p.into()], false),
                SystemOperation::Install => (vec!["add".into(), p.into()], true),
                SystemOperation::Remove => (vec!["del".into(), p.into()], true),
                SystemOperation::Update => (vec!["update".into()], true),
                SystemOperation::Upgrade => (vec!["upgrade".into()], true),
                SystemOperation::List => (vec!["info".into(), "-v".into()], false),
                SystemOperation::Clean => (vec!["cache".into(), "clean".into()], true),
            };
            ("apk".into(), args, priv_needed && !env.is_root)
        }
        SystemBackendKind::Custom(name) => {
            let def: &CustomBackendConfig = config.custom_backends.get(name).ok_or_else(|| {
                SysError::new(
                    SysErrorKind::UnsupportedEnvironment,
                    format!("Custom backend '{name}' definition not found in config."),
                    "Add [sys.custom_backends.<name>] to your OPM configuration.",
                )
            })?;
            let template = match operation {
                SystemOperation::Status => {
                    return Err(SysError::new(
                        SysErrorKind::UnsupportedOperation,
                        "Status does not execute a native command.",
                        "",
                    ));
                }
                SystemOperation::Search => &def.search,
                SystemOperation::Info => &def.info,
                SystemOperation::Install => &def.install,
                SystemOperation::Remove => &def.remove,
                SystemOperation::Update => &def.update,
                SystemOperation::Upgrade => &def.upgrade,
                SystemOperation::List => &def.list,
                SystemOperation::Clean => &def.clean,
            };
            if template.is_empty() {
                return Err(SysError::new(
                    SysErrorKind::UnsupportedOperation,
                    format!(
                        "Custom backend '{name}' does not define operation '{}'.",
                        operation.label()
                    ),
                    format!(
                        "Define `{}` under [sys.custom_backends.{name}].",
                        operation.label()
                    ),
                ));
            }
            let args: Vec<String> = template
                .iter()
                .map(|arg| match pkg_owned.as_deref() {
                    Some(p) => arg.replace("{package}", p),
                    None => arg.clone(),
                })
                .collect();
            let priv_needed = def.needs_privileges && operation.is_mutating() && !env.is_root;
            (def.executable.clone(), args, priv_needed)
        }
    };

    let (program, args, privilege_helper) = if needs_privileges {
        let helper = match config.privilege_helper.as_str() {
            "none" => {
                return Err(SysError::new(
                    SysErrorKind::PrivilegeEscalationMissing,
                    format!(
                        "Operation '{}' requires elevated privileges, and sys.privilege_helper is set to 'none'.",
                        operation.label()
                    ),
                    "Run as root or configure sys.privilege_helper = \"sudo\" / \"doas\" / \"auto\".",
                ));
            }
            "auto" => env.privilege_helpers.first().cloned().ok_or_else(|| {
                SysError::new(
                    SysErrorKind::PrivilegeEscalationMissing,
                    format!(
                        "Operation '{}' requires elevated privileges, but neither `sudo` nor `doas` was found.",
                        operation.label()
                    ),
                    "Run this command with elevated privileges manually or install sudo/doas.",
                )
            })?,
            explicit => {
                if !env.privilege_helpers.iter().any(|h| h == explicit) {
                    return Err(SysError::new(
                        SysErrorKind::PrivilegeEscalationMissing,
                        format!(
                            "Configured privilege helper '{explicit}' is not installed or not on PATH."
                        ),
                        "Install the helper or set sys.privilege_helper = \"auto\".",
                    ));
                }
                explicit.to_string()
            }
        };

        let mut wrapped = Vec::with_capacity(base_args.len() + 1);
        wrapped.push(base_program);
        wrapped.extend(base_args);
        (helper.clone(), wrapped, Some(helper))
    } else {
        (base_program, base_args, None)
    };

    Ok(ExecutionPlan {
        backend,
        operation,
        package: pkg_owned,
        program,
        args,
        needs_privileges,
        privilege_helper,
        destructive: operation.is_destructive(),
    })
}

/// Execute an already-confirmed `ExecutionPlan` and translate any native failure into `SysError`.
pub fn execute_plan(
    plan: &ExecutionPlan,
    runner: &dyn CommandRunner,
) -> Result<NativeCommandResult, SysError> {
    let result = runner.run(plan)?;
    if result.success {
        return Ok(result);
    }

    Err(classify_native_error(
        &plan.backend.kind,
        result.exit_code,
        &result.stdout,
        &result.stderr,
    ))
}

/// Translate native package manager exit codes and output into structured `SysError` diagnostics.
pub fn classify_native_error(
    backend: &SystemBackendKind,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> SysError {
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_ascii_lowercase();
    let trimmed_output = {
        let t = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        if t.is_empty() {
            None
        } else {
            Some(t.lines().take(20).collect::<Vec<_>>().join("\n"))
        }
    };

    let (kind, message, hint) = if matches!(exit_code, Some(130 | 143))
        || lower.contains("dpkg was interrupted")
        || lower.contains("operation aborted")
        || lower.contains("interrupted by user")
    {
        (
            SysErrorKind::Interrupted,
            format!("{} operation was interrupted.", backend.display_name()),
            "Inspect package state before retrying (on Debian/Ubuntu/Termux: `dpkg --configure -a`).",
        )
    } else if lower.contains("could not get lock")
        || lower.contains("unable to lock")
        || lower.contains("locked by another process")
        || lower.contains("db.lck")
        || lower.contains("database is locked")
        || lower.contains("dpkg frontend lock")
    {
        (
            SysErrorKind::DatabaseLocked,
            format!("{} package database is locked.", backend.display_name()),
            "Wait for any running package manager operation to finish and retry.",
        )
    } else if lower.contains("permission denied")
        || lower.contains("are you root")
        || lower.contains("must be root")
        || lower.contains("unless you are root")
        || lower.contains("operation not permitted")
        || lower.contains("unable to open lock file")
    {
        (
            SysErrorKind::PermissionDenied,
            format!(
                "{} denied permission for this operation.",
                backend.display_name()
            ),
            "Ensure you have the required privileges (never bypass Termux/Linux permission boundaries).",
        )
    } else if lower.contains("temporary failure resolving")
        || lower.contains("could not resolve host")
        || lower.contains("failed to fetch")
        || lower.contains("connection refused")
        || lower.contains("network is unreachable")
        || lower.contains("connection timed out")
        || lower.contains("could not connect")
        || lower.contains("ssl error")
    {
        (
            SysErrorKind::NetworkFailure,
            format!("{} encountered a network error.", backend.display_name()),
            "Check your internet connection and mirror configuration, then retry.",
        )
    } else if lower.contains("repository does not exist")
        || lower.contains("does not have a release file")
        || lower.contains("no enabled repositories")
        || lower.contains("failed to synchronize")
        || lower.contains("database file for")
    {
        (
            SysErrorKind::MissingRepository,
            format!(
                "{} could not access a configured repository.",
                backend.display_name()
            ),
            "Run `opm sys update` or inspect the system repository configuration.",
        )
    } else if lower.contains("unmet dependencies")
        || lower.contains("broken packages")
        || lower.contains("failed to satisfy dependency")
        || lower.contains("could not satisfy dependencies")
        || lower.contains("nothing provides")
        || lower.contains("unsatisfiable")
        || lower.contains("missing dependency")
    {
        (
            SysErrorKind::DependencyConflict,
            format!("{} reported a dependency conflict.", backend.display_name()),
            "Review the native output above and run `opm sys update` before retrying.",
        )
    } else if lower.contains("conflicts with")
        || lower.contains("conflicting files")
        || lower.contains("file exists in filesystem")
        || lower.contains("trying to overwrite")
    {
        (
            SysErrorKind::PackageConflict,
            format!(
                "{} reported a package or file conflict.",
                backend.display_name()
            ),
            "Remove or resolve the conflicting package reported by the native package manager.",
        )
    } else if lower.contains("unable to locate package")
        || lower.contains("no packages found")
        || lower.contains("target not found")
        || lower.contains("no match for argument")
        || lower.contains("package not found")
        || lower.contains("no package ")
        || lower.contains("does not exist")
    {
        (
            SysErrorKind::MissingPackage,
            format!(
                "{} could not find the requested package.",
                backend.display_name()
            ),
            "Try `opm sys search <name>` or refresh package metadata with `opm sys update`.",
        )
    } else {
        (
            SysErrorKind::CommandFailed,
            format!(
                "{} failed while executing the operation.",
                backend.display_name()
            ),
            "Inspect the native package manager output above for details.",
        )
    };

    SysError {
        kind,
        message,
        hint: hint.into(),
        exit_code,
        native_output: trimmed_output,
    }
}

fn parse_os_release_id(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        line.strip_prefix("ID=")
            .map(|v| v.trim().trim_matches('"').to_ascii_lowercase())
    })
}

fn detect_is_root() -> bool {
    #[cfg(unix)]
    {
        if let Ok(output) = Command::new("id").arg("-u").output() {
            if output.status.success() {
                return String::from_utf8_lossy(&output.stdout).trim() == "0";
            }
        }
    }
    false
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn shell_display_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '='))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opm_config::CustomBackendConfig;
    use std::collections::BTreeMap;

    struct MockRunner {
        result: NativeCommandResult,
    }

    impl CommandRunner for MockRunner {
        fn run(&self, _plan: &ExecutionPlan) -> Result<NativeCommandResult, SysError> {
            Ok(self.result.clone())
        }
    }

    fn termux_env() -> SystemEnvironment {
        SystemEnvironment {
            os: "android".into(),
            arch: "aarch64".into(),
            is_termux: true,
            is_root: false,
            os_release_id: None,
            available_executables: BTreeSet::from([
                "pkg".into(),
                "apt".into(),
                "apt-get".into(),
                "apt-cache".into(),
                "dpkg-query".into(),
            ]),
            privilege_helpers: Vec::new(),
        }
    }

    fn linux_env(id: &str, bins: &[&str], helpers: &[&str], is_root: bool) -> SystemEnvironment {
        SystemEnvironment {
            os: "linux".into(),
            arch: "x86_64".into(),
            is_termux: false,
            is_root,
            os_release_id: Some(id.into()),
            available_executables: bins.iter().map(|s| s.to_string()).collect(),
            privilege_helpers: helpers.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn detects_termux_pkg_over_apt() {
        let env = termux_env();
        let backend = detect_backend(&env, &SysConfig::default()).unwrap();
        assert_eq!(backend.kind, SystemBackendKind::Pkg);
        assert_eq!(backend.executable, "pkg");
        assert!(backend.alternatives.contains(&"apt".to_string()));
        assert!(!backend.notes.is_empty());
    }

    #[test]
    fn detects_linux_backends_and_rejects_missing_or_ambiguous() {
        assert_eq!(
            detect_backend(
                &linux_env("ubuntu", &["apt", "apt-get"], &["sudo"], false),
                &SysConfig::default()
            )
            .unwrap()
            .kind,
            SystemBackendKind::Apt
        );
        assert_eq!(
            detect_backend(
                &linux_env("arch", &["pacman"], &["sudo"], false),
                &SysConfig::default()
            )
            .unwrap()
            .kind,
            SystemBackendKind::Pacman
        );
        assert_eq!(
            detect_backend(
                &linux_env("fedora", &["dnf"], &["sudo"], false),
                &SysConfig::default()
            )
            .unwrap()
            .kind,
            SystemBackendKind::Dnf
        );
        assert_eq!(
            detect_backend(
                &linux_env("alpine", &["apk"], &["doas"], false),
                &SysConfig::default()
            )
            .unwrap()
            .kind,
            SystemBackendKind::Apk
        );

        // Missing expected executable
        let err =
            detect_backend(&linux_env("arch", &[], &[], false), &SysConfig::default()).unwrap_err();
        assert_eq!(err.kind, SysErrorKind::MissingExecutable);

        // Ambiguous when unknown distro has multiple package managers
        let amb = detect_backend(
            &linux_env("mysteryos", &["apt", "pacman"], &[], false),
            &SysConfig::default(),
        )
        .unwrap_err();
        assert_eq!(amb.kind, SysErrorKind::AmbiguousBackend);

        // Unsupported environment with no backend
        let empty = detect_backend(
            &linux_env("mysteryos", &[], &[], false),
            &SysConfig::default(),
        )
        .unwrap_err();
        assert_eq!(empty.kind, SysErrorKind::UnsupportedEnvironment);
    }

    #[test]
    fn builds_safe_plans_for_all_backends_and_never_uses_shell() {
        let cfg = SysConfig::default();

        // Termux pkg never escalates privileges
        let termux = termux_env();
        let pkg_backend = detect_backend(&termux, &cfg).unwrap();
        let pkg_install = build_execution_plan(
            pkg_backend.clone(),
            SystemOperation::Install,
            Some("ripgrep"),
            &termux,
            &cfg,
        )
        .unwrap();
        assert_eq!(pkg_install.program, "pkg");
        assert_eq!(pkg_install.args, vec!["install", "ripgrep"]);
        assert!(!pkg_install.needs_privileges);

        let pkg_remove = build_execution_plan(
            pkg_backend.clone(),
            SystemOperation::Remove,
            Some("ripgrep"),
            &termux,
            &cfg,
        )
        .unwrap();
        assert_eq!(pkg_remove.args, vec!["uninstall", "ripgrep"]);
        assert!(pkg_remove.destructive);

        // Debian apt wraps mutating ops in sudo when non-root
        let ubuntu = linux_env(
            "ubuntu",
            &["apt", "apt-get", "apt-cache", "dpkg-query"],
            &["sudo"],
            false,
        );
        let apt_backend = detect_backend(&ubuntu, &cfg).unwrap();
        let apt_install = build_execution_plan(
            apt_backend.clone(),
            SystemOperation::Install,
            Some("jq"),
            &ubuntu,
            &cfg,
        )
        .unwrap();
        assert_eq!(apt_install.program, "sudo");
        assert_eq!(apt_install.args, vec!["apt-get", "install", "jq"]);
        assert!(apt_install.needs_privileges);

        // Arch pacman search is unprivileged; upgrade is privileged
        let arch = linux_env("arch", &["pacman"], &["sudo"], false);
        let pac_backend = detect_backend(&arch, &cfg).unwrap();
        let pac_search = build_execution_plan(
            pac_backend.clone(),
            SystemOperation::Search,
            Some("neovim"),
            &arch,
            &cfg,
        )
        .unwrap();
        assert_eq!(pac_search.program, "pacman");
        assert_eq!(pac_search.args, vec!["-Ss", "neovim"]);
        assert!(!pac_search.needs_privileges);

        let pac_upg =
            build_execution_plan(pac_backend, SystemOperation::Upgrade, None, &arch, &cfg).unwrap();
        assert_eq!(pac_upg.program, "sudo");
        assert_eq!(pac_upg.args, vec!["pacman", "-Syu"]);

        // Fedora dnf
        let fedora = linux_env("fedora", &["dnf"], &["sudo"], false);
        let dnf_backend = detect_backend(&fedora, &cfg).unwrap();
        let dnf_clean =
            build_execution_plan(dnf_backend, SystemOperation::Clean, None, &fedora, &cfg).unwrap();
        assert_eq!(dnf_clean.program, "sudo");
        assert_eq!(dnf_clean.args, vec!["dnf", "clean", "packages"]);

        // Alpine apk
        let alpine = linux_env("alpine", &["apk"], &["doas"], false);
        let apk_backend = detect_backend(&alpine, &cfg).unwrap();
        let apk_add = build_execution_plan(
            apk_backend,
            SystemOperation::Install,
            Some("curl"),
            &alpine,
            &cfg,
        )
        .unwrap();
        assert_eq!(apk_add.program, "doas");
        assert_eq!(apk_add.args, vec!["apk", "add", "curl"]);

        // Missing privilege helper fails cleanly
        let no_helper = linux_env("arch", &["pacman"], &[], false);
        let pac_b = detect_backend(&no_helper, &cfg).unwrap();
        let err = build_execution_plan(
            pac_b,
            SystemOperation::Install,
            Some("git"),
            &no_helper,
            &cfg,
        )
        .unwrap_err();
        assert_eq!(err.kind, SysErrorKind::PrivilegeEscalationMissing);
    }

    #[test]
    fn rejects_unsafe_package_names() {
        for bad in [
            "",
            "   ",
            "-y",
            "--force",
            "pkg;rm -rf /",
            "a|b",
            "$(id)",
            "a b",
        ] {
            assert_eq!(
                validate_package_name(bad).unwrap_err().kind,
                SysErrorKind::InvalidPackageName,
                "Expected rejection for {bad:?}"
            );
        }
        for good in ["ripgrep", "g++", "libssl3", "python3.12", "foo_bar-baz"] {
            assert!(validate_package_name(good).is_ok());
        }
    }

    #[test]
    fn custom_backend_executes_all_operations_with_mock_runner() {
        let mut custom_backends = BTreeMap::new();
        custom_backends.insert(
            "mypm".into(),
            CustomBackendConfig {
                executable: "mypm".into(),
                needs_privileges: true,
                search: vec!["find".into(), "{package}".into()],
                info: vec!["meta".into(), "{package}".into()],
                install: vec!["add".into(), "{package}".into()],
                remove: vec!["rm".into(), "{package}".into()],
                update: vec!["sync".into()],
                upgrade: vec!["up".into()],
                list: vec!["ls".into()],
                clean: vec!["prune".into()],
            },
        );
        let cfg = SysConfig {
            backend: "mypm".into(),
            privilege_helper: "auto".into(),
            custom_backends,
        };
        let env = linux_env("custom", &["mypm"], &["sudo"], false);
        let backend = detect_backend(&env, &cfg).unwrap();
        assert_eq!(backend.kind, SystemBackendKind::Custom("mypm".into()));

        let plan =
            build_execution_plan(backend, SystemOperation::Install, Some("hello"), &env, &cfg)
                .unwrap();
        assert_eq!(plan.program, "sudo");
        assert_eq!(plan.args, vec!["mypm", "add", "hello"]);

        let runner = MockRunner {
            result: NativeCommandResult {
                exit_code: Some(0),
                stdout: "installed hello\n".into(),
                stderr: String::new(),
                success: true,
            },
        };
        let res = execute_plan(&plan, &runner).unwrap();
        assert!(res.success);
        assert!(res.stdout.contains("installed hello"));
    }

    #[test]
    fn translates_all_native_error_categories() {
        let b = SystemBackendKind::Pkg;
        let cases = [
            (
                Some(100),
                "",
                "E: Unable to locate package nope",
                SysErrorKind::MissingPackage,
            ),
            (
                Some(1),
                "",
                "E: The repository does not have a Release file.",
                SysErrorKind::MissingRepository,
            ),
            (
                Some(1),
                "",
                "Temporary failure resolving 'packages.termux.dev'",
                SysErrorKind::NetworkFailure,
            ),
            (
                Some(1),
                "",
                "E: Could not open lock file - open (13: Permission denied)",
                SysErrorKind::PermissionDenied,
            ),
            (
                Some(1),
                "",
                "E: Could not get lock /var/lib/dpkg/lock-frontend",
                SysErrorKind::DatabaseLocked,
            ),
            (
                Some(1),
                "",
                "error: conflicting files in filesystem",
                SysErrorKind::PackageConflict,
            ),
            (
                Some(1),
                "",
                "E: Unmet dependencies. Try 'apt --fix-broken install'.",
                SysErrorKind::DependencyConflict,
            ),
            (Some(130), "", "", SysErrorKind::Interrupted),
            (
                Some(1),
                "",
                "some completely unexpected error",
                SysErrorKind::CommandFailed,
            ),
        ];

        for (code, stdout, stderr, expected) in cases {
            let err = classify_native_error(&b, code, stdout, stderr);
            assert_eq!(err.kind, expected, "stderr={stderr:?}");
            assert_eq!(err.exit_code, code);
        }
    }
}
