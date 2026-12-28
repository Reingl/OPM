//! Core integrated IDE engine for OPM (Phase 5 & Phase 6).
//!
//! Architecture:
//! - `editor`: Multi-tab & split-ready UTF-8 code editor, undo/redo, search/replace,
//!   bracket matching, syntax highlighting, and unsaved-work recovery snapshots.
//! - `workspace`: Project/file explorer, safe file ops, templates, recent projects,
//!   workspace settings (`.opm-ide.toml`), cross-project search, symbol indexing, and plugins.
//! - `toolchain`: Extensible language adapters (Rust/Cargo primary, Python, Node, C/C++, Go, Shell),
//!   toolchain & debugger probes, diagnostics parsing, test execution, tasks, and OPM dep inspector.
//! - `git_panel`: Safe argv Git integration (status, diff, log, branches, remotes, stage/unstage,
//!   commit, fetch/pull/push) with strict credential redaction.
//! - `terminal_session`: Multiple integrated shell sessions with history, bounded scrollback,
//!   and clean process termination.

pub mod editor;
pub mod git_panel;
pub mod terminal_session;
pub mod toolchain;
pub mod workspace;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Recognized programming or configuration language for syntax highlighting and editing defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    Toml,
    Python,
    JavaScript,
    TypeScript,
    C,
    Cpp,
    Go,
    Shell,
    Json,
    Yaml,
    Markdown,
    Html,
    Css,
    PlainText,
}

impl Language {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Toml => "TOML",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Go => "Go",
            Self::Shell => "Shell",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::PlainText => "Plain Text",
        }
    }

    pub const fn comment_prefix(self) -> Option<&'static str> {
        match self {
            Self::Rust
            | Self::JavaScript
            | Self::TypeScript
            | Self::C
            | Self::Cpp
            | Self::Go
            | Self::Css => Some("//"),
            Self::Toml | Self::Python | Self::Shell | Self::Yaml => Some("#"),
            Self::Json | Self::Markdown | Self::Html | Self::PlainText => None,
        }
    }

    pub const fn default_tab_width(self) -> usize {
        match self {
            Self::Yaml
            | Self::JavaScript
            | Self::TypeScript
            | Self::Json
            | Self::Html
            | Self::Css => 2,
            _ => 4,
        }
    }

    pub const fn use_spaces(self) -> bool {
        !matches!(self, Self::Go)
    }

    /// Detect language from file extension or special filename.
    pub fn from_path(path: &Path) -> Self {
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if filename == "makefile"
            || filename == "dockerfile"
            || filename == ".bashrc"
            || filename == ".zshrc"
        {
            return Self::Shell;
        }
        if filename == "cargo.toml" || filename == "cargo.lock" || filename == "opm.toml" {
            return Self::Toml;
        }
        match path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "rs" => Self::Rust,
            "toml" => Self::Toml,
            "py" | "pyi" => Self::Python,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "mts" | "cts" | "tsx" => Self::TypeScript,
            "c" | "h" => Self::C,
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "go" => Self::Go,
            "sh" | "bash" | "zsh" => Self::Shell,
            "json" | "jsonc" => Self::Json,
            "yml" | "yaml" => Self::Yaml,
            "md" | "markdown" => Self::Markdown,
            "html" | "htm" | "xml" | "svg" => Self::Html,
            "css" | "scss" => Self::Css,
            _ => Self::PlainText,
        }
    }

    /// Detect language from a shebang line when extension is absent.
    pub fn from_shebang(first_line: &str) -> Option<Self> {
        let line = first_line.trim();
        if !line.starts_with("#!") {
            return None;
        }
        if line.contains("python") {
            Some(Self::Python)
        } else if line.contains("node") || line.contains("deno") || line.contains("bun") {
            Some(Self::JavaScript)
        } else if line.contains("sh") || line.contains("bash") || line.contains("zsh") {
            Some(Self::Shell)
        } else {
            None
        }
    }
}

/// Source location for diagnostics, project search hits, and symbol definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    pub path: PathBuf,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number (char-based).
    pub column: usize,
}

impl SourceLocation {
    pub fn display_short(&self, root: Option<&Path>) -> String {
        let rel = root
            .and_then(|r| self.path.strip_prefix(r).ok())
            .unwrap_or(&self.path);
        format!("{}:{}:{}", rel.display(), self.line, self.column)
    }
}

/// Severity of a build/lint/test diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
    Help,
}

impl DiagnosticSeverity {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Error => "ERR",
            Self::Warning => "WRN",
            Self::Note => "NTE",
            Self::Help => "HLP",
        }
    }
}

/// Compiler, linter, or test diagnostic entry with optional navigable source location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: DiagnosticSeverity,
    pub code: Option<String>,
    pub message: String,
    pub location: Option<SourceLocation>,
    pub snippet: Option<String>,
}

/// Retro-futuristic IDE theme identifier (matches OPM's PS1–PS4 identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdeTheme {
    /// Default PS1–PS4 slate-ice console palette.
    PsConsole,
    /// Deep oceanic indigo-cyan palette.
    Abyss,
    /// Classic CRT amber/emerald phosphor palette.
    Phosphor,
    /// High-contrast midnight violet-cobalt palette.
    Midnight,
    /// Monochrome palette (ideal for `NO_COLOR` or e-ink terminals).
    Mono,
}

impl IdeTheme {
    pub const ALL: &'static [IdeTheme] = &[
        IdeTheme::PsConsole,
        IdeTheme::Abyss,
        IdeTheme::Phosphor,
        IdeTheme::Midnight,
        IdeTheme::Mono,
    ];

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "abyss" => Self::Abyss,
            "phosphor" => Self::Phosphor,
            "midnight" => Self::Midnight,
            "mono" | "plain" | "none" => Self::Mono,
            _ => Self::PsConsole,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::PsConsole => "ps-console",
            Self::Abyss => "abyss",
            Self::Phosphor => "phosphor",
            Self::Midnight => "midnight",
            Self::Mono => "mono",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PsConsole => "PS Console",
            Self::Abyss => "Abyss Blue",
            Self::Phosphor => "CRT Phosphor",
            Self::Midnight => "Midnight Deck",
            Self::Mono => "Monochrome",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// Redact credentials/tokens from any command output displayed inside the IDE.
pub fn redact_secrets(input: &str) -> String {
    const PREFIXES: &[&str] = &["ghp_", "github_pat_", "gho_", "ghs_", "ghu_", "ghr_"];
    const KEYS: &[&str] = &[
        "authorization:",
        "authorization=",
        "proxy-authorization:",
        "bearer ",
        "cookie:",
        "cookie=",
        "set-cookie:",
        "set-cookie=",
        "opm_github_token",
        "github_token",
        "password=",
        "password:",
        "api_key=",
        "api-key=",
        "x-api-key:",
        "access_token=",
        "refresh_token=",
    ];
    input
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if PREFIXES.iter().any(|p| lower.contains(p)) || KEYS.iter().any(|k| lower.contains(k))
            {
                "[REDACTED]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
