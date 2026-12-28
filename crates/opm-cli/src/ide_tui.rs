//! OPM Integrated Development Environment (IDE) — Terminal UI & CLI frontend.
//!
//! Aesthetic: Retro-futuristic PS1–PS4 slate/phosphor console matching OPM's visual identity.
//! Zero heavy external TUI dependencies: pure Rust ANSI alternate-screen + Unix `stty` raw mode.
//! Designed for both desktop Linux and Android/Termux (including narrow mobile terminals).

use crate::audio;
use crate::startup;
use crate::terminal::{PanelTone, TerminalCaps};
use crate::tui::{self, Key};
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use opm_config::OpmConfig;
use opm_core::ide::editor::{
    EditorTabs, SplitLayout, TokenKind, clear_recovery_snapshot, list_recovery_snapshots,
    save_recovery_snapshot, tokenize_line,
};
use opm_core::ide::git_panel::{
    GitLogEntry, GitRemote, GitStatus, git_branches, git_commit, git_diff, git_fetch, git_log,
    git_pull, git_push, git_remotes, git_stage, git_status, git_unstage,
};
use opm_core::ide::terminal_session::{OutputKind, TerminalManager};
use opm_core::ide::toolchain::{
    BuildAction, CommandRunResult, ProjectDependency, ToolAvailability, adapter_for,
    detect_debuggers, detect_toolchains, inspect_project_dependencies, run_adapter_command,
    run_configured_task,
};
use opm_core::ide::workspace::{
    FileEntry, PROJECT_TEMPLATES, ProjectInfo, ProjectSearchHit, RecentProjects, SymbolEntry,
    WorkspaceSettings, create_dir, create_file, create_from_template, delete_entry, detect_project,
    index_symbols, list_directory, move_entry, rename_entry, run_plugin, search_project,
};
use opm_core::ide::{Diagnostic, DiagnosticSeverity, IdeTheme, SourceLocation};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Subcommand)]
pub enum IdeCommands {
    /// Open the interactive OPM IDE for the given directory
    Open {
        /// Project or directory path (defaults to current directory)
        path: Option<PathBuf>,
        /// Initial IDE theme (ps-console, abyss, phosphor, midnight, mono)
        #[arg(long)]
        theme: Option<String>,
        /// Initial panel (explorer, editor, terminal, build, git, search, symbols, tools)
        #[arg(long)]
        panel: Option<String>,
    },

    /// Inspect detected project type, toolchains, debuggers, and workspace dependencies
    Check {
        /// Project directory (defaults to current directory)
        path: Option<PathBuf>,
    },

    /// List available project scaffolding templates
    Templates,

    /// Scaffold a new project from a template
    New {
        /// Template ID (rust-cli, rust-lib, opm-package, python-cli, c-hello, shell-script, node-cli)
        template: String,
        /// Project name
        name: String,
        /// Destination directory (defaults to ./<name>)
        dir: Option<PathBuf>,
    },

    /// Search text across project source files
    Search {
        query: String,
        /// Project directory (defaults to current directory)
        path: Option<PathBuf>,
        #[arg(long)]
        case_sensitive: bool,
    },

    /// Index and list symbols across project source files
    Symbols {
        /// Project directory (defaults to current directory)
        path: Option<PathBuf>,
        /// Optional substring filter
        #[arg(long)]
        filter: Option<String>,
    },

    /// Show recently opened IDE projects
    Recent,

    /// List unsaved-work recovery snapshots stored by OPM IDE
    Recovery,
}

/// Active primary panel inside the IDE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdePanel {
    Explorer,
    Editor,
    Terminal,
    Build,
    Git,
    Search,
    Symbols,
    Tools,
}

impl IdePanel {
    pub const ALL: &'static [IdePanel] = &[
        IdePanel::Explorer,
        IdePanel::Editor,
        IdePanel::Terminal,
        IdePanel::Build,
        IdePanel::Git,
        IdePanel::Search,
        IdePanel::Symbols,
        IdePanel::Tools,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Explorer => "Files",
            Self::Editor => "Edit",
            Self::Terminal => "Term",
            Self::Build => "Build",
            Self::Git => "Git",
            Self::Search => "Find",
            Self::Symbols => "Syms",
            Self::Tools => "Tools",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "explorer" | "files" | "file" => Some(Self::Explorer),
            "editor" | "edit" | "code" => Some(Self::Editor),
            "terminal" | "term" | "shell" => Some(Self::Terminal),
            "build" | "run" | "test" | "diag" | "diagnostics" => Some(Self::Build),
            "git" | "vcs" => Some(Self::Git),
            "search" | "find" => Some(Self::Search),
            "symbols" | "syms" | "outline" => Some(Self::Symbols),
            "tools" | "debug" | "deps" | "packages" | "settings" => Some(Self::Tools),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// Color palette derived from `IdeTheme` (disabled cleanly under `NO_COLOR`).
#[derive(Debug, Clone, Copy)]
struct ThemePalette {
    accent: &'static str,
    border: &'static str,
    header_bg: &'static str,
    selected_bg: &'static str,
    keyword: &'static str,
    type_name: &'static str,
    string_lit: &'static str,
    comment: &'static str,
    number: &'static str,
    attr: &'static str,
    ok: &'static str,
    warn: &'static str,
    err: &'static str,
    dim: &'static str,
    bar_bg: &'static str,
}

impl ThemePalette {
    fn for_theme(theme: IdeTheme) -> Self {
        match theme {
            IdeTheme::PsConsole => Self {
                accent: "\x1b[1;38;5;153m",
                border: "\x1b[38;5;60m",
                header_bg: "\x1b[48;5;17m\x1b[38;5;195m",
                selected_bg: "\x1b[48;5;24m\x1b[38;5;231m",
                keyword: "\x1b[1;38;5;111m",
                type_name: "\x1b[38;5;116m",
                string_lit: "\x1b[38;5;150m",
                comment: "\x1b[38;5;243m",
                number: "\x1b[38;5;216m",
                attr: "\x1b[38;5;183m",
                ok: "\x1b[38;5;114m",
                warn: "\x1b[38;5;221m",
                err: "\x1b[38;5;203m",
                dim: "\x1b[38;5;244m",
                bar_bg: "\x1b[48;5;234m\x1b[38;5;252m",
            },
            IdeTheme::Abyss => Self {
                accent: "\x1b[1;38;5;81m",
                border: "\x1b[38;5;24m",
                header_bg: "\x1b[48;5;18m\x1b[38;5;159m",
                selected_bg: "\x1b[48;5;25m\x1b[38;5;231m",
                keyword: "\x1b[1;38;5;75m",
                type_name: "\x1b[38;5;123m",
                string_lit: "\x1b[38;5;157m",
                comment: "\x1b[38;5;60m",
                number: "\x1b[38;5;179m",
                attr: "\x1b[38;5;147m",
                ok: "\x1b[38;5;84m",
                warn: "\x1b[38;5;222m",
                err: "\x1b[38;5;204m",
                dim: "\x1b[38;5;243m",
                bar_bg: "\x1b[48;5;233m\x1b[38;5;153m",
            },
            IdeTheme::Phosphor => Self {
                accent: "\x1b[1;38;5;156m",
                border: "\x1b[38;5;64m",
                header_bg: "\x1b[48;5;22m\x1b[38;5;194m",
                selected_bg: "\x1b[48;5;28m\x1b[38;5;231m",
                keyword: "\x1b[1;38;5;120m",
                type_name: "\x1b[38;5;222m",
                string_lit: "\x1b[38;5;186m",
                comment: "\x1b[38;5;242m",
                number: "\x1b[38;5;214m",
                attr: "\x1b[38;5;150m",
                ok: "\x1b[38;5;118m",
                warn: "\x1b[38;5;220m",
                err: "\x1b[38;5;203m",
                dim: "\x1b[38;5;243m",
                bar_bg: "\x1b[48;5;233m\x1b[38;5;150m",
            },
            IdeTheme::Midnight => Self {
                accent: "\x1b[1;38;5;141m",
                border: "\x1b[38;5;54m",
                header_bg: "\x1b[48;5;53m\x1b[38;5;225m",
                selected_bg: "\x1b[48;5;60m\x1b[38;5;231m",
                keyword: "\x1b[1;38;5;177m",
                type_name: "\x1b[38;5;117m",
                string_lit: "\x1b[38;5;158m",
                comment: "\x1b[38;5;243m",
                number: "\x1b[38;5;218m",
                attr: "\x1b[38;5;183m",
                ok: "\x1b[38;5;114m",
                warn: "\x1b[38;5;221m",
                err: "\x1b[38;5;204m",
                dim: "\x1b[38;5;245m",
                bar_bg: "\x1b[48;5;234m\x1b[38;5;189m",
            },
            IdeTheme::Mono => Self {
                accent: "\x1b[1m",
                border: "",
                header_bg: "\x1b[7m",
                selected_bg: "\x1b[7m",
                keyword: "\x1b[1m",
                type_name: "",
                string_lit: "",
                comment: "\x1b[2m",
                number: "",
                attr: "",
                ok: "",
                warn: "\x1b[1m",
                err: "\x1b[1m",
                dim: "\x1b[2m",
                bar_bg: "\x1b[7m",
            },
        }
    }

    fn style(&self, color: bool, code: &str, text: &str) -> String {
        if color && !code.is_empty() {
            format!("{code}{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

/// Modal prompt state inside the IDE.
enum PromptMode {
    NewFile,
    NewDir,
    Rename(PathBuf),
    Move(PathBuf),
    SaveAs,
    Find,
    ReplaceFind,
    ReplaceWith(String),
    ProjectSearch,
    GitCommit,
    GitPushRemote,
    TerminalCmd,
    NewTemplate,
}

struct IdePrompt {
    title: String,
    value: String,
    mode: PromptMode,
}

enum ConfirmKind {
    DeleteEntry(PathBuf, bool),
    CloseDirtyTab,
    QuitWithUnsaved,
    GitCommit(String),
    GitPush(String),
    RestoreRecovery,
}

struct IdeConfirm {
    title: String,
    detail: String,
    kind: ConfirmKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSubTab {
    Status,
    Diff,
    Log,
    Branches,
    Remotes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolsSubTab {
    Dependencies,
    Toolchains,
    Tasks,
    Plugins,
    Settings,
}

/// RAII terminal guard for the IDE — guaranteed clean restoration on exit or panic.
struct IdeGuard {
    active: bool,
    mouse: bool,
    #[cfg(unix)]
    saved_stty: Option<String>,
}

impl IdeGuard {
    fn enter(mouse: bool) -> io::Result<Self> {
        #[cfg(unix)]
        let saved_stty = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

        #[cfg(unix)]
        if saved_stty.is_some() {
            let _ = Command::new("stty")
                .args(["-echo", "-icanon", "-isig", "min", "1", "time", "0"])
                .stdin(Stdio::inherit())
                .status();
        }
        let mut out = io::stdout().lock();
        write!(out, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H")?;
        if mouse {
            write!(out, "\x1b[?1000h\x1b[?1006h")?;
        }
        out.flush()?;
        Ok(Self {
            active: true,
            mouse,
            #[cfg(unix)]
            saved_stty,
        })
    }
}

impl Drop for IdeGuard {
    fn drop(&mut self) {
        if self.active {
            let mut out = io::stdout().lock();
            if self.mouse {
                let _ = write!(out, "\x1b[?1006l\x1b[?1000l");
            }
            let _ = write!(out, "\x1b[0m\x1b[?25h\x1b[?1049l");
            let _ = out.flush();
        }
        #[cfg(unix)]
        if let Some(ref state) = self.saved_stty {
            let _ = Command::new("stty")
                .arg(state)
                .stdin(Stdio::inherit())
                .status();
        }
    }
}

/// Complete live state for the interactive OPM IDE.
pub struct IdeApp {
    pub project: ProjectInfo,
    pub workspace_settings: WorkspaceSettings,
    pub config: OpmConfig,
    pub opm_root: PathBuf,
    pub data_dir: PathBuf,
    pub caps: TerminalCaps,
    pub no_audio: bool,
    pub reduced_motion: bool,
    pub theme: IdeTheme,
    pub panel: IdePanel,
    pub edit_insert_mode: bool,
    pub tabs: EditorTabs,
    pub browser_dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub selected: usize,
    pub scroll: usize,
    pub terminal: TerminalManager,
    pub last_build: Option<CommandRunResult>,
    pub diagnostics: Vec<Diagnostic>,
    pub git_status: GitStatus,
    pub git_tab: GitSubTab,
    pub git_diff_text: String,
    pub git_log_entries: Vec<GitLogEntry>,
    pub git_branches_list: Vec<(String, bool)>,
    pub git_remotes_list: Vec<GitRemote>,
    pub search_query: String,
    pub search_hits: Vec<ProjectSearchHit>,
    pub symbols: Vec<SymbolEntry>,
    pub tools_tab: ToolsSubTab,
    pub toolchains: Vec<ToolAvailability>,
    pub dependencies: Vec<ProjectDependency>,
    pub status_msg: String,
    pub status_tone: PanelTone,
    prompt: Option<IdePrompt>,
    confirm: Option<IdeConfirm>,
    should_quit: bool,
    pub tick: u64,
}

impl IdeApp {
    pub fn new(
        project_root: PathBuf,
        config: OpmConfig,
        opm_root: PathBuf,
        data_dir: PathBuf,
        caps: TerminalCaps,
        no_audio: bool,
    ) -> Self {
        let project_root = fs::canonicalize(&project_root).unwrap_or(project_root);
        let project = detect_project(&project_root);
        let workspace_settings = WorkspaceSettings::load(&project_root).unwrap_or_default();
        let theme_name = workspace_settings
            .theme
            .as_deref()
            .unwrap_or(&config.ide.theme);
        let theme = if !caps.color {
            IdeTheme::Mono
        } else {
            IdeTheme::from_name(theme_name)
        };
        let reduced_motion = config.ui.reduced_motion;

        let mut recent = RecentProjects::load(&data_dir);
        recent.record(&project);
        let _ = recent.save(&data_dir);

        let git_status = git_status(&project_root);
        let entries = list_directory(
            &project_root,
            &project_root,
            config.ide.show_hidden_files,
            &git_status.badge_map(),
        )
        .unwrap_or_default();
        let toolchains = detect_toolchains();
        let dependencies = inspect_project_dependencies(&project_root, Some(&opm_root));
        let symbols = index_symbols(&project_root, &workspace_settings.ignored_dirs);
        let terminal = TerminalManager::new(project_root.clone());
        let recoveries = list_recovery_snapshots(&data_dir);
        let confirm = if !recoveries.is_empty() {
            Some(IdeConfirm {
                title: "UNSAVED WORK RECOVERY".into(),
                detail: format!(
                    "Found {} recovery snapshot(s). Restore latest '{}' into a tab?",
                    recoveries.len(),
                    recoveries[0].title
                ),
                kind: ConfirmKind::RestoreRecovery,
            })
        } else {
            None
        };

        let mut app = Self {
            browser_dir: project_root.clone(),
            project,
            workspace_settings,
            config,
            opm_root,
            data_dir,
            caps,
            no_audio,
            reduced_motion,
            theme,
            panel: IdePanel::Explorer,
            edit_insert_mode: false,
            tabs: EditorTabs::new(),
            entries,
            selected: 0,
            scroll: 0,
            terminal,
            last_build: None,
            diagnostics: Vec::new(),
            git_status,
            git_tab: GitSubTab::Status,
            git_diff_text: String::new(),
            git_log_entries: Vec::new(),
            git_branches_list: Vec::new(),
            git_remotes_list: Vec::new(),
            search_query: String::new(),
            search_hits: Vec::new(),
            symbols,
            tools_tab: ToolsSubTab::Dependencies,
            toolchains,
            dependencies,
            status_msg: "OPM IDE ready — Tab cycles panels, Ctrl+P quick note, Ctrl+Q quits".into(),
            status_tone: PanelTone::Info,
            prompt: None,
            confirm,
            should_quit: false,
            tick: 0,
        };
        app.refresh_git();
        app
    }

    fn set_status(&mut self, tone: PanelTone, msg: impl Into<String>) {
        self.status_tone = tone;
        self.status_msg = msg.into();
    }

    fn tab_width(&self) -> usize {
        self.workspace_settings
            .tab_width
            .unwrap_or(self.config.ide.tab_width)
            .clamp(1, 16)
    }

    fn insert_spaces(&self) -> bool {
        self.workspace_settings
            .insert_spaces
            .unwrap_or(self.config.ide.insert_spaces)
    }

    pub fn refresh_explorer(&mut self) {
        self.git_status = git_status(&self.project.root);
        self.entries = list_directory(
            &self.browser_dir,
            &self.project.root,
            self.config.ide.show_hidden_files,
            &self.git_status.badge_map(),
        )
        .unwrap_or_default();
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    pub fn refresh_git(&mut self) {
        self.git_status = git_status(&self.project.root);
        if self.git_status.is_repo {
            self.git_diff_text = git_diff(&self.project.root, None, false).unwrap_or_default();
            self.git_log_entries = git_log(&self.project.root, 20).unwrap_or_default();
            self.git_branches_list = git_branches(&self.project.root).unwrap_or_default();
            self.git_remotes_list = git_remotes(&self.project.root).unwrap_or_default();
        }
    }

    fn open_location(&mut self, loc: &SourceLocation) {
        match self
            .tabs
            .open_file(loc.path.clone(), self.config.ide.max_open_tabs)
        {
            Ok(_) => {
                self.tabs
                    .active_buf_mut()
                    .goto_location(loc.line, loc.column);
                self.panel = IdePanel::Editor;
                self.set_status(
                    PanelTone::Info,
                    format!("Opened {}", loc.display_short(Some(&self.project.root))),
                );
            }
            Err(e) => self.set_status(PanelTone::Error, e),
        }
    }

    fn run_build_action(&mut self, action: BuildAction) {
        let Some(adapter) = adapter_for(self.project.kind) else {
            self.set_status(
                PanelTone::Warning,
                format!(
                    "No built-in build adapter for {}.",
                    self.project.kind.label()
                ),
            );
            return;
        };
        let Some(cmd) = adapter.command_for(action, &self.project.root) else {
            self.set_status(
                PanelTone::Warning,
                format!(
                    "{} does not define a {} command.",
                    adapter.name(),
                    action.label()
                ),
            );
            return;
        };
        let res = run_adapter_command(&cmd, &self.project.root);
        self.diagnostics = res.diagnostics.clone();
        let summary = if let Some(ref ts) = res.test_summary {
            format!(
                "{} finished: {} passed, {} failed, {} ignored",
                cmd.description, ts.passed, ts.failed, ts.ignored
            )
        } else if res.success {
            format!(
                "{} succeeded ({} diagnostic(s))",
                cmd.description,
                res.diagnostics.len()
            )
        } else {
            format!(
                "{} failed ({} diagnostic(s))",
                cmd.description,
                res.diagnostics.len()
            )
        };
        self.set_status(
            if res.success {
                PanelTone::Success
            } else {
                PanelTone::Error
            },
            summary,
        );
        self.last_build = Some(res);
        self.panel = IdePanel::Build;
        self.selected = 0;
        self.scroll = 0;
    }

    fn save_active_buffer(&mut self) {
        if self.tabs.active_buf().path.is_none() {
            self.prompt = Some(IdePrompt {
                title: "SAVE FILE AS".into(),
                value: "untitled.rs".into(),
                mode: PromptMode::SaveAs,
            });
            return;
        }
        let title_before = self.tabs.active_buf().title.clone();
        let path_before = self.tabs.active_buf().path.clone();
        match self.tabs.active_buf_mut().save(None) {
            Ok(p) => {
                clear_recovery_snapshot(&self.data_dir, path_before.as_deref(), &title_before);
                self.refresh_explorer();
                self.symbols =
                    index_symbols(&self.project.root, &self.workspace_settings.ignored_dirs);
                self.set_status(PanelTone::Success, format!("Saved {}", p.display()));
                if !self.no_audio {
                    audio::stage_complete();
                }
            }
            Err(e) => {
                self.set_status(PanelTone::Error, e);
                if !self.no_audio {
                    audio::failure();
                }
            }
        }
    }

    fn save_recovery_if_dirty(&self) {
        if !self.config.ide.auto_save_recovery {
            return;
        }
        for buf in &self.tabs.buffers {
            if buf.dirty {
                let _ = save_recovery_snapshot(&self.data_dir, buf);
            }
        }
    }

    /// Handle one decoded key press.
    pub fn handle_key(&mut self, key: Key) {
        // 1. Confirmation dialog always takes priority.
        if let Some(confirm) = self.confirm.take() {
            match key {
                Key::Char('y') | Key::Char('Y') | Key::Enter => {
                    self.execute_confirm(confirm.kind);
                }
                Key::Char('n') | Key::Char('N') | Key::Esc => {
                    self.set_status(PanelTone::Info, "Action cancelled.");
                }
                _ => self.confirm = Some(confirm),
            }
            return;
        }

        // 2. Modal text prompt.
        if let Some(mut prompt) = self.prompt.take() {
            match key {
                Key::Esc => {
                    self.set_status(PanelTone::Info, "Input cancelled.");
                }
                Key::Enter => {
                    self.submit_prompt(prompt);
                }
                Key::Backspace => {
                    prompt.value.pop();
                    self.prompt = Some(prompt);
                }
                Key::Char(c) if !c.is_control() => {
                    prompt.value.push(c);
                    self.prompt = Some(prompt);
                }
                _ => self.prompt = Some(prompt),
            }
            return;
        }

        // 3. Global quit (Ctrl+C or Ctrl+Q).
        if matches!(key, Key::CtrlC | Key::Char('q')) && !self.edit_insert_mode {
            if self.tabs.has_unsaved() {
                self.save_recovery_if_dirty();
                self.confirm = Some(IdeConfirm {
                    title: "UNSAVED CHANGES".into(),
                    detail: format!(
                        "Unsaved buffers: {}. Discard & exit? (recovery snapshot saved)",
                        self.tabs.unsaved_titles().join(", ")
                    ),
                    kind: ConfirmKind::QuitWithUnsaved,
                });
            } else {
                self.terminal.terminate_all();
                self.should_quit = true;
            }
            return;
        }

        // 4. Editor INSERT mode.
        if self.panel == IdePanel::Editor && self.edit_insert_mode {
            match key {
                Key::Esc => {
                    self.edit_insert_mode = false;
                    self.save_recovery_if_dirty();
                    self.set_status(
                        PanelTone::Info,
                        "NORMAL mode (i=insert, s=save, z=undo, y=redo)",
                    );
                }
                Key::Enter => {
                    let ai = self.config.ide.auto_indent;
                    let tw = self.tab_width();
                    let sp = self.insert_spaces();
                    self.tabs.active_buf_mut().insert_newline(ai, tw, sp);
                }
                Key::Backspace => self.tabs.active_buf_mut().backspace(),
                Key::Tab => {
                    let tw = self.tab_width();
                    let sp = self.insert_spaces();
                    self.tabs.active_buf_mut().insert_tab(tw, sp);
                }
                Key::Left => self.tabs.active_buf_mut().move_left(),
                Key::Right => self.tabs.active_buf_mut().move_right(),
                Key::Up => self.tabs.active_buf_mut().move_up(),
                Key::Down => self.tabs.active_buf_mut().move_down(),
                Key::PageUp => self.tabs.active_buf_mut().page_up(12),
                Key::PageDown => self.tabs.active_buf_mut().page_down(12),
                Key::Char('\x13') => self.save_active_buffer(), // Ctrl+S
                Key::Char('\x1a') => {
                    self.tabs.active_buf_mut().undo();
                }
                Key::Char('\x19') => {
                    self.tabs.active_buf_mut().redo();
                }
                Key::Char(c) if !c.is_control() => self.tabs.active_buf_mut().insert_char(c),
                _ => {}
            }
            return;
        }

        // 5. Global panel navigation & theme toggle.
        match key {
            Key::Tab => {
                self.panel = self.panel.next();
                self.selected = 0;
                self.scroll = 0;
                if self.panel == IdePanel::Git {
                    self.refresh_git();
                }
                return;
            }
            Key::Char('1') => {
                self.panel = IdePanel::Explorer;
                self.selected = 0;
                return;
            }
            Key::Char('2') => {
                self.panel = IdePanel::Editor;
                return;
            }
            Key::Char('3') => {
                self.panel = IdePanel::Terminal;
                return;
            }
            Key::Char('4') => {
                self.panel = IdePanel::Build;
                self.selected = 0;
                return;
            }
            Key::Char('5') => {
                self.refresh_git();
                self.panel = IdePanel::Git;
                self.selected = 0;
                return;
            }
            Key::Char('6') => {
                self.panel = IdePanel::Search;
                self.selected = 0;
                return;
            }
            Key::Char('7') => {
                self.panel = IdePanel::Symbols;
                self.selected = 0;
                return;
            }
            Key::Char('8') => {
                self.panel = IdePanel::Tools;
                self.selected = 0;
                return;
            }
            Key::Char('T') => {
                self.theme = self.theme.next();
                self.set_status(PanelTone::Info, format!("Theme: {}", self.theme.label()));
                return;
            }
            _ => {}
        }

        // 6. Panel-specific commands.
        match self.panel {
            IdePanel::Explorer => self.handle_explorer_key(key),
            IdePanel::Editor => self.handle_editor_normal_key(key),
            IdePanel::Terminal => self.handle_terminal_key(key),
            IdePanel::Build => self.handle_build_key(key),
            IdePanel::Git => self.handle_git_key(key),
            IdePanel::Search => self.handle_search_key(key),
            IdePanel::Symbols => self.handle_symbols_key(key),
            IdePanel::Tools => self.handle_tools_key(key),
        }
    }

    fn handle_explorer_key(&mut self, key: Key) {
        match key {
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                if !self.entries.is_empty() {
                    self.selected = (self.selected + 1).min(self.entries.len() - 1);
                }
            }
            Key::Backspace | Key::Left | Key::Char('h') => {
                if let Some(parent) = self.browser_dir.parent() {
                    if parent.starts_with(&self.project.root)
                        || self.browser_dir != self.project.root
                    {
                        self.browser_dir = parent.to_path_buf();
                        self.selected = 0;
                        self.scroll = 0;
                        self.refresh_explorer();
                    }
                }
            }
            Key::Enter | Key::Right | Key::Char('l') => {
                if let Some(entry) = self.entries.get(self.selected).cloned() {
                    if entry.is_dir {
                        self.browser_dir = entry.path;
                        self.selected = 0;
                        self.scroll = 0;
                        self.refresh_explorer();
                    } else {
                        match self
                            .tabs
                            .open_file(entry.path, self.config.ide.max_open_tabs)
                        {
                            Ok(_) => {
                                self.panel = IdePanel::Editor;
                                self.set_status(
                                    PanelTone::Info,
                                    format!("Opened {} (i=insert, s=save)", entry.name),
                                );
                            }
                            Err(e) => self.set_status(PanelTone::Error, e),
                        }
                    }
                }
            }
            Key::Char('a') => {
                self.prompt = Some(IdePrompt {
                    title: "NEW FILE".into(),
                    value: String::new(),
                    mode: PromptMode::NewFile,
                });
            }
            Key::Char('A') => {
                self.prompt = Some(IdePrompt {
                    title: "NEW DIRECTORY".into(),
                    value: String::new(),
                    mode: PromptMode::NewDir,
                });
            }
            Key::Char('r') => {
                if let Some(entry) = self.entries.get(self.selected) {
                    self.prompt = Some(IdePrompt {
                        title: "RENAME".into(),
                        value: entry.name.clone(),
                        mode: PromptMode::Rename(entry.path.clone()),
                    });
                }
            }
            Key::Char('m') => {
                if let Some(entry) = self.entries.get(self.selected) {
                    self.prompt = Some(IdePrompt {
                        title: "MOVE TO DIRECTORY".into(),
                        value: self.project.root.to_string_lossy().to_string(),
                        mode: PromptMode::Move(entry.path.clone()),
                    });
                }
            }
            Key::Char('d') => {
                if let Some(entry) = self.entries.get(self.selected).cloned() {
                    self.confirm = Some(IdeConfirm {
                        title: "DELETE ENTRY".into(),
                        detail: format!(
                            "Delete {} '{}'?",
                            if entry.is_dir {
                                "directory (recursive)"
                            } else {
                                "file"
                            },
                            entry.name
                        ),
                        kind: ConfirmKind::DeleteEntry(entry.path, entry.is_dir),
                    });
                }
            }
            Key::Char('.') => {
                self.config.ide.show_hidden_files = !self.config.ide.show_hidden_files;
                self.refresh_explorer();
            }
            Key::Char('n') => {
                self.prompt = Some(IdePrompt {
                    title: "NEW PROJECT (template:name)".into(),
                    value: "rust-cli:my_app".into(),
                    mode: PromptMode::NewTemplate,
                });
            }
            Key::Char('R') => self.refresh_explorer(),
            _ => {}
        }
    }

    fn handle_editor_normal_key(&mut self, key: Key) {
        match key {
            Key::Char('i') => {
                self.edit_insert_mode = true;
                self.set_status(PanelTone::Info, "INSERT mode — Esc returns to NORMAL mode");
            }
            Key::Left | Key::Char('h') => self.tabs.active_buf_mut().move_left(),
            Key::Right | Key::Char('l') => self.tabs.active_buf_mut().move_right(),
            Key::Up | Key::Char('k') => self.tabs.active_buf_mut().move_up(),
            Key::Down | Key::Char('j') => self.tabs.active_buf_mut().move_down(),
            Key::PageUp => self.tabs.active_buf_mut().page_up(14),
            Key::PageDown => self.tabs.active_buf_mut().page_down(14),
            Key::Char('s') => self.save_active_buffer(),
            Key::Char('u') | Key::Char('z') => {
                if self.tabs.active_buf_mut().undo() {
                    self.set_status(PanelTone::Info, "Undid last edit.");
                }
            }
            Key::Char('y') => {
                if self.tabs.active_buf_mut().redo() {
                    self.set_status(PanelTone::Info, "Redid edit.");
                }
            }
            Key::Char('/') | Key::Char('f') => {
                self.prompt = Some(IdePrompt {
                    title: "FIND IN FILE".into(),
                    value: String::new(),
                    mode: PromptMode::Find,
                });
            }
            Key::Char('R') => {
                self.prompt = Some(IdePrompt {
                    title: "REPLACE (find text)".into(),
                    value: String::new(),
                    mode: PromptMode::ReplaceFind,
                });
            }
            Key::Char(']') => self.tabs.next_tab(),
            Key::Char('[') => self.tabs.prev_tab(),
            Key::Char('t') => {
                if let Err(e) = self.tabs.new_scratch_tab(self.config.ide.max_open_tabs) {
                    self.set_status(PanelTone::Warning, e);
                }
            }
            Key::Char('v') => {
                self.tabs.toggle_split();
                self.set_status(
                    PanelTone::Info,
                    format!("Layout: {}", self.tabs.layout.label()),
                );
            }
            Key::Char('x') => {
                if let Err(e) = self.tabs.close_active(false) {
                    self.confirm = Some(IdeConfirm {
                        title: "CLOSE UNSAVED TAB".into(),
                        detail: e,
                        kind: ConfirmKind::CloseDirtyTab,
                    });
                }
            }
            Key::Char('b') => self.run_build_action(BuildAction::Build),
            Key::Char('c') => self.run_build_action(BuildAction::Check),
            _ => {}
        }
    }

    fn handle_terminal_key(&mut self, key: Key) {
        match key {
            Key::Enter | Key::Char('c') | Key::Char(':') => {
                self.prompt = Some(IdePrompt {
                    title: format!("TERMINAL [{}]", self.terminal.active_ref().name),
                    value: String::new(),
                    mode: PromptMode::TerminalCmd,
                });
            }
            Key::Char('n') => {
                self.terminal.new_session(Some(self.project.root.clone()));
                self.set_status(
                    PanelTone::Info,
                    format!("Opened {}", self.terminal.active_ref().name),
                );
            }
            Key::Char(']') => self.terminal.next_session(),
            Key::Char('k') => {
                self.terminal.active_mut().terminate();
                self.set_status(
                    PanelTone::Warning,
                    "Sent terminate signal to active command.",
                );
            }
            Key::Char('x') => self.terminal.close_active(),
            _ => {}
        }
    }

    fn handle_build_key(&mut self, key: Key) {
        match key {
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                if !self.diagnostics.is_empty() {
                    self.selected = (self.selected + 1).min(self.diagnostics.len() - 1);
                }
            }
            Key::Char('b') => self.run_build_action(BuildAction::Build),
            Key::Char('c') => self.run_build_action(BuildAction::Check),
            Key::Char('r') => self.run_build_action(BuildAction::Run),
            Key::Char('t') => self.run_build_action(BuildAction::Test),
            Key::Char('l') => self.run_build_action(BuildAction::Lint),
            Key::Char('f') => self.run_build_action(BuildAction::FormatCheck),
            Key::Enter => {
                if let Some(loc) = self
                    .diagnostics
                    .get(self.selected)
                    .and_then(|d| d.location.clone())
                {
                    self.open_location(&loc);
                }
            }
            _ => {}
        }
    }

    fn handle_git_key(&mut self, key: Key) {
        match key {
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                if !self.git_status.entries.is_empty() {
                    self.selected = (self.selected + 1).min(self.git_status.entries.len() - 1);
                }
            }
            Key::Left => {
                self.git_tab = match self.git_tab {
                    GitSubTab::Status => GitSubTab::Remotes,
                    GitSubTab::Diff => GitSubTab::Status,
                    GitSubTab::Log => GitSubTab::Diff,
                    GitSubTab::Branches => GitSubTab::Log,
                    GitSubTab::Remotes => GitSubTab::Branches,
                };
            }
            Key::Right => {
                self.git_tab = match self.git_tab {
                    GitSubTab::Status => GitSubTab::Diff,
                    GitSubTab::Diff => GitSubTab::Log,
                    GitSubTab::Log => GitSubTab::Branches,
                    GitSubTab::Branches => GitSubTab::Remotes,
                    GitSubTab::Remotes => GitSubTab::Status,
                };
            }
            Key::Char('s') => {
                if let Some(entry) = self.git_status.entries.get(self.selected).cloned() {
                    match git_stage(&self.project.root, &entry.path) {
                        Ok(_) => {
                            self.refresh_git();
                            self.refresh_explorer();
                            self.set_status(
                                PanelTone::Success,
                                format!("Staged {}", entry.path.display()),
                            );
                        }
                        Err(e) => self.set_status(PanelTone::Error, e),
                    }
                }
            }
            Key::Char('u') => {
                if let Some(entry) = self.git_status.entries.get(self.selected).cloned() {
                    match git_unstage(&self.project.root, &entry.path) {
                        Ok(_) => {
                            self.refresh_git();
                            self.refresh_explorer();
                            self.set_status(
                                PanelTone::Info,
                                format!("Unstaged {}", entry.path.display()),
                            );
                        }
                        Err(e) => self.set_status(PanelTone::Error, e),
                    }
                }
            }
            Key::Char('c') => {
                self.prompt = Some(IdePrompt {
                    title: "GIT COMMIT MESSAGE".into(),
                    value: String::new(),
                    mode: PromptMode::GitCommit,
                });
            }
            Key::Char('f') => match git_fetch(&self.project.root) {
                Ok(out) => {
                    self.refresh_git();
                    self.set_status(
                        PanelTone::Success,
                        if out.trim().is_empty() {
                            "Fetched."
                        } else {
                            out.trim()
                        },
                    );
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            Key::Char('p') => match git_pull(&self.project.root) {
                Ok(out) => {
                    self.refresh_git();
                    self.refresh_explorer();
                    self.set_status(
                        PanelTone::Success,
                        if out.trim().is_empty() {
                            "Up to date."
                        } else {
                            out.trim()
                        },
                    );
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            Key::Char('P') => {
                self.prompt = Some(IdePrompt {
                    title: "GIT PUSH REMOTE (requires confirm)".into(),
                    value: "origin".into(),
                    mode: PromptMode::GitPushRemote,
                });
            }
            Key::Char('R') => self.refresh_git(),
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: Key) {
        match key {
            Key::Char('/') | Key::Char('f') => {
                self.prompt = Some(IdePrompt {
                    title: "SEARCH PROJECT".into(),
                    value: self.search_query.clone(),
                    mode: PromptMode::ProjectSearch,
                });
            }
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                if !self.search_hits.is_empty() {
                    self.selected = (self.selected + 1).min(self.search_hits.len() - 1);
                }
            }
            Key::Enter => {
                if let Some(loc) = self
                    .search_hits
                    .get(self.selected)
                    .map(|h| h.location.clone())
                {
                    self.open_location(&loc);
                }
            }
            _ => {}
        }
    }

    fn handle_symbols_key(&mut self, key: Key) {
        match key {
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                if !self.symbols.is_empty() {
                    self.selected = (self.selected + 1).min(self.symbols.len() - 1);
                }
            }
            Key::Char('R') => {
                self.symbols =
                    index_symbols(&self.project.root, &self.workspace_settings.ignored_dirs);
                self.set_status(
                    PanelTone::Info,
                    format!("Indexed {} symbol(s).", self.symbols.len()),
                );
            }
            Key::Enter => {
                if let Some(loc) = self.symbols.get(self.selected).map(|s| s.location.clone()) {
                    self.open_location(&loc);
                }
            }
            _ => {}
        }
    }

    fn handle_tools_key(&mut self, key: Key) {
        match key {
            Key::Left => {
                self.tools_tab = match self.tools_tab {
                    ToolsSubTab::Dependencies => ToolsSubTab::Settings,
                    ToolsSubTab::Toolchains => ToolsSubTab::Dependencies,
                    ToolsSubTab::Tasks => ToolsSubTab::Toolchains,
                    ToolsSubTab::Plugins => ToolsSubTab::Tasks,
                    ToolsSubTab::Settings => ToolsSubTab::Plugins,
                };
                self.selected = 0;
            }
            Key::Right => {
                self.tools_tab = match self.tools_tab {
                    ToolsSubTab::Dependencies => ToolsSubTab::Toolchains,
                    ToolsSubTab::Toolchains => ToolsSubTab::Tasks,
                    ToolsSubTab::Tasks => ToolsSubTab::Plugins,
                    ToolsSubTab::Plugins => ToolsSubTab::Settings,
                    ToolsSubTab::Settings => ToolsSubTab::Dependencies,
                };
                self.selected = 0;
            }
            Key::Up | Key::Char('k') => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => self.selected += 1,
            Key::Enter => match self.tools_tab {
                ToolsSubTab::Tasks => {
                    let all_tasks = self.all_tasks();
                    if let Some(task) = all_tasks.get(self.selected).cloned() {
                        let res = run_configured_task(&task, &self.project.root);
                        self.diagnostics = res.diagnostics.clone();
                        self.set_status(
                            if res.success {
                                PanelTone::Success
                            } else {
                                PanelTone::Error
                            },
                            format!(
                                "Task '{}' {}",
                                task.name,
                                if res.success { "ok" } else { "failed" }
                            ),
                        );
                        self.last_build = Some(res);
                        self.panel = IdePanel::Build;
                    }
                }
                ToolsSubTab::Plugins => {
                    let all_plugins = self.all_plugins();
                    if let Some(plugin) = all_plugins.get(self.selected).cloned() {
                        let active_path = self.tabs.active_buf().path.as_deref();
                        match run_plugin(&plugin, &self.project.root, active_path) {
                            Ok(out) => self.set_status(
                                PanelTone::Success,
                                format!(
                                    "Plugin '{}': {}",
                                    plugin.name,
                                    out.lines().next().unwrap_or("ok")
                                ),
                            ),
                            Err(e) => self.set_status(PanelTone::Error, e),
                        }
                    }
                }
                _ => {}
            },
            Key::Char('R') => {
                self.toolchains = detect_toolchains();
                self.dependencies =
                    inspect_project_dependencies(&self.project.root, Some(&self.opm_root));
                self.set_status(PanelTone::Info, "Refreshed toolchains and dependencies.");
            }
            _ => {}
        }
    }

    fn all_tasks(&self) -> Vec<opm_config::IdeTaskConfig> {
        let mut tasks = self.workspace_settings.tasks.clone();
        tasks.extend(self.config.ide.tasks.iter().cloned());
        tasks
    }

    fn all_plugins(&self) -> Vec<opm_config::IdePluginConfig> {
        let mut p = self.workspace_settings.plugins.clone();
        p.extend(self.config.ide.plugins.iter().cloned());
        p
    }

    fn submit_prompt(&mut self, prompt: IdePrompt) {
        let val = prompt.value.trim().to_string();
        match prompt.mode {
            PromptMode::NewFile => match create_file(&self.browser_dir, &val) {
                Ok(p) => {
                    self.refresh_explorer();
                    let _ = self.tabs.open_file(p, self.config.ide.max_open_tabs);
                    self.panel = IdePanel::Editor;
                    self.set_status(PanelTone::Success, format!("Created '{val}'."));
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            PromptMode::NewDir => match create_dir(&self.browser_dir, &val) {
                Ok(_) => {
                    self.refresh_explorer();
                    self.set_status(PanelTone::Success, format!("Created directory '{val}'."));
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            PromptMode::Rename(path) => match rename_entry(&path, &val) {
                Ok(_) => {
                    self.refresh_explorer();
                    self.set_status(PanelTone::Success, format!("Renamed to '{val}'."));
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            PromptMode::Move(path) => match move_entry(&path, Path::new(&val)) {
                Ok(dest) => {
                    self.refresh_explorer();
                    self.set_status(PanelTone::Success, format!("Moved to {}", dest.display()));
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            PromptMode::SaveAs => {
                let target = if Path::new(&val).is_absolute() {
                    PathBuf::from(&val)
                } else {
                    self.browser_dir.join(&val)
                };
                match self.tabs.active_buf_mut().save(Some(&target)) {
                    Ok(p) => {
                        self.refresh_explorer();
                        self.set_status(PanelTone::Success, format!("Saved {}", p.display()));
                    }
                    Err(e) => self.set_status(PanelTone::Error, e),
                }
            }
            PromptMode::Find => match self.tabs.active_buf_mut().find_next(&val, false) {
                Some(m) => self.set_status(
                    PanelTone::Info,
                    format!("Found '{}' at {}:{}", val, m.line + 1, m.col + 1),
                ),
                None => self.set_status(PanelTone::Warning, format!("No match for '{val}'.")),
            },
            PromptMode::ReplaceFind => {
                if !val.is_empty() {
                    self.prompt = Some(IdePrompt {
                        title: format!("REPLACE '{val}' WITH"),
                        value: String::new(),
                        mode: PromptMode::ReplaceWith(val),
                    });
                }
            }
            PromptMode::ReplaceWith(find) => {
                let count = self.tabs.active_buf_mut().replace_all(&find, &val, true);
                self.set_status(
                    PanelTone::Info,
                    format!("Replaced {count} occurrence(s) of '{find}'."),
                );
            }
            PromptMode::ProjectSearch => {
                self.search_query = val.clone();
                self.search_hits = search_project(
                    &self.project.root,
                    &val,
                    false,
                    &self.workspace_settings.ignored_dirs,
                );
                self.selected = 0;
                self.set_status(
                    PanelTone::Info,
                    format!("Found {} match(es) for '{val}'.", self.search_hits.len()),
                );
            }
            PromptMode::GitCommit => {
                if val.is_empty() {
                    self.set_status(PanelTone::Warning, "Commit message cannot be empty.");
                } else {
                    self.confirm = Some(IdeConfirm {
                        title: "CONFIRM GIT COMMIT".into(),
                        detail: format!("Create commit with message: \"{val}\"?"),
                        kind: ConfirmKind::GitCommit(val),
                    });
                }
            }
            PromptMode::GitPushRemote => {
                let remote = if val.is_empty() { "origin".into() } else { val };
                self.confirm = Some(IdeConfirm {
                    title: "CONFIRM GIT PUSH".into(),
                    detail: format!(
                        "Push branch '{}' to remote '{remote}'?",
                        self.git_status.branch
                    ),
                    kind: ConfirmKind::GitPush(remote),
                });
            }
            PromptMode::TerminalCmd => {
                if let Err(e) = self.terminal.active_mut().run_command(&val) {
                    self.set_status(PanelTone::Error, e);
                }
            }
            PromptMode::NewTemplate => {
                let Some((tpl, name)) = val.split_once(':') else {
                    self.set_status(PanelTone::Warning, "Use format template:project_name");
                    return;
                };
                let dest = self.project.root.join(name.trim());
                match create_from_template(tpl.trim(), &dest, name.trim()) {
                    Ok(files) => {
                        self.refresh_explorer();
                        self.set_status(
                            PanelTone::Success,
                            format!("Created {} file(s) from template '{tpl}'.", files.len()),
                        );
                    }
                    Err(e) => self.set_status(PanelTone::Error, e),
                }
            }
        }
    }

    fn execute_confirm(&mut self, kind: ConfirmKind) {
        match kind {
            ConfirmKind::DeleteEntry(path, recursive) => {
                match delete_entry(&path, &self.project.root, recursive) {
                    Ok(()) => {
                        self.refresh_explorer();
                        self.set_status(PanelTone::Success, "Deleted entry.");
                    }
                    Err(e) => self.set_status(PanelTone::Error, e),
                }
            }
            ConfirmKind::CloseDirtyTab => {
                let b = self.tabs.active_buf();
                clear_recovery_snapshot(&self.data_dir, b.path.as_deref(), &b.title);
                let _ = self.tabs.close_active(true);
                self.set_status(PanelTone::Info, "Closed tab.");
            }
            ConfirmKind::QuitWithUnsaved => {
                self.terminal.terminate_all();
                self.should_quit = true;
            }
            ConfirmKind::GitCommit(msg) => match git_commit(&self.project.root, &msg) {
                Ok(out) => {
                    self.refresh_git();
                    self.refresh_explorer();
                    self.set_status(
                        PanelTone::Success,
                        out.lines().next().unwrap_or("Committed.").to_string(),
                    );
                }
                Err(e) => self.set_status(PanelTone::Error, e),
            },
            ConfirmKind::GitPush(remote) => {
                let branch = (!self.git_status.branch.is_empty()
                    && self.git_status.branch != "(detached)")
                    .then(|| self.git_status.branch.clone());
                match git_push(&self.project.root, &remote, branch.as_deref()) {
                    Ok(out) => {
                        self.refresh_git();
                        self.set_status(
                            PanelTone::Success,
                            if out.trim().is_empty() {
                                format!("Pushed to {remote}.")
                            } else {
                                out.lines().next().unwrap_or("Pushed.").to_string()
                            },
                        );
                    }
                    Err(e) => self.set_status(PanelTone::Error, e),
                }
            }
            ConfirmKind::RestoreRecovery => {
                let snaps = list_recovery_snapshots(&self.data_dir);
                if let Some(snap) = snaps.first() {
                    let _ = self.tabs.new_scratch_tab(self.config.ide.max_open_tabs);
                    let buf = self.tabs.active_buf_mut();
                    buf.title = format!("{} [recovered]", snap.title);
                    buf.path = snap.original_path.clone();
                    buf.lines = snap.content.split('\n').map(String::from).collect();
                    buf.dirty = true;
                    self.panel = IdePanel::Editor;
                    self.set_status(
                        PanelTone::Success,
                        format!("Recovered '{}' — press s to save.", snap.title),
                    );
                }
            }
        }
    }

    /// Render the complete IDE frame adapted to terminal width (wide / medium / narrow Termux).
    pub fn render(&mut self, cols: usize, rows: usize) -> String {
        let cols = cols.max(32);
        let rows = rows.max(12);
        let pal = ThemePalette::for_theme(self.theme);
        let color = self.caps.color;
        let unicode = self.caps.unicode;
        let mut out = String::with_capacity(cols * rows / 2 + 1024);
        out.push_str("\x1b[H\x1b[2J");

        // Top retro-futuristic header bar
        let branch_badge = if self.git_status.is_repo {
            format!("  git:{}", self.git_status.branch)
        } else {
            String::new()
        };
        let header_raw = format!(
            " OPM IDE // {} [{}]{}  |  {}",
            self.project.name,
            self.project.kind.label(),
            branch_badge,
            self.theme.label()
        );
        let header_clipped = clip_str(&header_raw, cols);
        let header_pad = " ".repeat(cols.saturating_sub(header_clipped.chars().count()));
        out.push_str(&pal.style(
            color,
            pal.header_bg,
            &format!("{header_clipped}{header_pad}"),
        ));
        out.push_str("\r\n");

        // Panel tab bar (responsive labels for narrow Termux screens)
        let mut tab_bar = String::new();
        for (idx, p) in IdePanel::ALL.iter().enumerate() {
            let label = if cols < 58 {
                format!(
                    "{}{}",
                    idx + 1,
                    p.label().chars().take(1).collect::<String>()
                )
            } else {
                format!(" {} {} ", idx + 1, p.label())
            };
            if *p == self.panel {
                tab_bar.push_str(&pal.style(color, pal.selected_bg, &label));
            } else {
                tab_bar.push_str(&pal.style(color, pal.dim, &label));
            }
            tab_bar.push(' ');
        }
        out.push_str(&tab_bar);
        out.push_str("\r\n");

        let rule_ch = if unicode { "─" } else { "-" };
        out.push_str(&pal.style(color, pal.border, &rule_ch.repeat(cols)));
        out.push_str("\r\n");

        let body_rows = rows.saturating_sub(6).max(5);
        let body_lines = self.render_panel_body(cols, body_rows, &pal);
        for line in body_lines.into_iter().take(body_rows) {
            out.push_str(&line);
            out.push_str("\r\n");
        }

        // Modal prompt or confirmation overlay line
        if let Some(ref c) = self.confirm {
            let msg = clip_str(&format!(" [{}] {}  [Y]es / [N]o", c.title, c.detail), cols);
            out.push_str(&pal.style(color, pal.warn, &msg));
        } else if let Some(ref p) = self.prompt {
            let msg = clip_str(&format!(" {}: {}█  (Enter/Esc)", p.title, p.value), cols);
            out.push_str(&pal.style(color, pal.accent, &msg));
        } else {
            let tone_code = match self.status_tone {
                PanelTone::Success => pal.ok,
                PanelTone::Warning => pal.warn,
                PanelTone::Error => pal.err,
                _ => pal.dim,
            };
            out.push_str(&pal.style(
                color,
                tone_code,
                &clip_str(&format!(" {}", self.status_msg), cols),
            ));
        }
        out.push_str("\r\n");

        // Bottom key hints bar
        let mode_badge = if self.panel == IdePanel::Editor && self.edit_insert_mode {
            " INSERT "
        } else if self.panel == IdePanel::Editor {
            " NORMAL "
        } else {
            " IDE    "
        };
        let hints = match self.panel {
            IdePanel::Explorer => {
                "Enter:open a:file A:dir r:ren m:mv d:del n:tpl .:hid Tab:next q:quit"
            }
            IdePanel::Editor => "i:edit s:save z:undo y:redo f:find R:repl v:split [/]:tab x:close",
            IdePanel::Terminal => "Enter:cmd n:new ]:next k:kill x:close Tab:next q:quit",
            IdePanel::Build => "b:build c:check r:run t:test l:lint f:fmt Enter:goto Tab:next",
            IdePanel::Git => "s:stage u:unstage c:commit f:fetch p:pull P:push <>:sub Tab:next",
            IdePanel::Search => "/:query j/k:move Enter:goto Tab:next q:quit",
            IdePanel::Symbols => "j/k:move Enter:goto R:reindex Tab:next q:quit",
            IdePanel::Tools => "<>:tab (Deps/Tools/Tasks/Plugins/Set) Enter:run R:refresh q:quit",
        };
        let footer = clip_str(&format!("{mode_badge} {hints}"), cols);
        let pad = " ".repeat(cols.saturating_sub(footer.chars().count()));
        out.push_str(&pal.style(color, pal.bar_bg, &format!("{footer}{pad}")));
        out
    }

    fn render_panel_body(&mut self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        // Wide terminal (>=100 cols) shows split sidebar + editor when Editor is focused!
        if self.panel == IdePanel::Editor && cols >= 100 && self.tabs.layout == SplitLayout::Single
        {
            let side_w = 28;
            let main_w = cols.saturating_sub(side_w + 3);
            let left = self.render_explorer_lines(side_w, rows, pal);
            let right = self.render_editor_lines(main_w, rows, pal);
            let sep = pal.style(
                self.caps.color,
                pal.border,
                if self.caps.unicode { " │ " } else { " | " },
            );
            return (0..rows)
                .map(|i| {
                    let l = left.get(i).map(String::as_str).unwrap_or("");
                    let r = right.get(i).map(String::as_str).unwrap_or("");
                    let l_pad = " ".repeat(side_w.saturating_sub(visible_width(l)));
                    format!("{l}{l_pad}{sep}{r}")
                })
                .collect();
        }

        match self.panel {
            IdePanel::Explorer => self.render_explorer_lines(cols, rows, pal),
            IdePanel::Editor => self.render_editor_lines(cols, rows, pal),
            IdePanel::Terminal => self.render_terminal_lines(cols, rows, pal),
            IdePanel::Build => self.render_build_lines(cols, rows, pal),
            IdePanel::Git => self.render_git_lines(cols, rows, pal),
            IdePanel::Search => self.render_search_lines(cols, rows, pal),
            IdePanel::Symbols => self.render_symbols_lines(cols, rows, pal),
            IdePanel::Tools => self.render_tools_lines(cols, rows, pal),
        }
    }

    fn render_explorer_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        let rel_dir = self
            .browser_dir
            .strip_prefix(&self.project.root)
            .map(|p| {
                if p.as_os_str().is_empty() {
                    "/".to_string()
                } else {
                    format!("/{}", p.display())
                }
            })
            .unwrap_or_else(|_| self.browser_dir.display().to_string());
        lines.push(pal.style(
            self.caps.color,
            pal.accent,
            &clip_str(&format!(" Explorer: {rel_dir}"), cols),
        ));
        let avail = rows.saturating_sub(1);
        let start = if self.selected >= avail {
            self.selected + 1 - avail
        } else {
            0
        };
        for (idx, entry) in self.entries.iter().enumerate().skip(start).take(avail) {
            let icon = if entry.is_dir {
                if self.caps.unicode { "▸" } else { "+" }
            } else {
                " "
            };
            let badge = entry
                .git_status
                .as_deref()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            let raw = clip_str(&format!(" {icon} {}{badge}", entry.name), cols);
            if idx == self.selected && self.panel == IdePanel::Explorer {
                lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
            } else if entry.is_dir {
                lines.push(pal.style(self.caps.color, pal.keyword, &raw));
            } else {
                lines.push(raw);
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_editor_lines(&mut self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        // Tab bar
        let mut tab_str = String::new();
        for (idx, buf) in self.tabs.buffers.iter().enumerate() {
            let dirty = if buf.dirty { "*" } else { "" };
            let label = format!(" {}{dirty} ", buf.title);
            if idx == self.tabs.active {
                tab_str.push_str(&pal.style(self.caps.color, pal.selected_bg, &label));
            } else {
                tab_str.push_str(&pal.style(self.caps.color, pal.dim, &label));
            }
        }
        lines.push(tab_str);

        let body_rows = rows.saturating_sub(1).max(1);
        let show_nums = self.config.ide.show_line_numbers;
        let gutter_w = if show_nums { 5 } else { 0 };
        let text_w = cols.saturating_sub(gutter_w + 1).max(10);
        let match_bracket = if self.config.ide.bracket_matching {
            self.tabs.active_buf().find_matching_bracket()
        } else {
            None
        };

        let buf = self.tabs.active_buf_mut();
        buf.ensure_cursor_visible(body_rows, text_w);
        let lang = buf.language;
        let cursor = buf.cursor;
        let scroll_r = buf.scroll_row;
        let scroll_c = buf.scroll_col;

        for r in 0..body_rows {
            let line_idx = scroll_r + r;
            let Some(raw_line) = buf.lines.get(line_idx) else {
                lines.push(pal.style(self.caps.color, pal.dim, "~"));
                continue;
            };
            let gutter = if show_nums {
                let num = format!("{:>4} ", line_idx + 1);
                if line_idx == cursor.line {
                    pal.style(self.caps.color, pal.accent, &num)
                } else {
                    pal.style(self.caps.color, pal.dim, &num)
                }
            } else {
                String::new()
            };
            let clipped_line: String = raw_line.chars().skip(scroll_c).take(text_w).collect();
            let rendered = highlight_line(lang, &clipped_line, self.caps.color, pal);
            let bracket_mark = if match_bracket.is_some_and(|b| b.line == line_idx) {
                pal.style(self.caps.color, pal.warn, " ◈")
            } else {
                String::new()
            };
            lines.push(format!("{gutter}{rendered}{bracket_mark}"));
        }
        lines
    }

    fn render_terminal_lines(
        &mut self,
        cols: usize,
        rows: usize,
        pal: &ThemePalette,
    ) -> Vec<String> {
        self.terminal.poll_all();
        let mut lines = Vec::with_capacity(rows);
        let mut header = String::new();
        for (idx, s) in self.terminal.sessions.iter().enumerate() {
            let mark = if s.running { "●" } else { "" };
            let lbl = format!(" {}{mark} ", s.name);
            if idx == self.terminal.active {
                header.push_str(&pal.style(self.caps.color, pal.selected_bg, &lbl));
            } else {
                header.push_str(&pal.style(self.caps.color, pal.dim, &lbl));
            }
        }
        lines.push(header);
        let cwd_line = clip_str(
            &format!(" cwd: {}", self.terminal.active_ref().cwd.display()),
            cols,
        );
        lines.push(pal.style(self.caps.color, pal.dim, &cwd_line));

        let avail = rows.saturating_sub(2);
        let total = self.terminal.active_ref().lines.len();
        let skip = total.saturating_sub(avail);
        for tl in self.terminal.active_ref().lines.iter().skip(skip) {
            let text = clip_str(&format!(" {}", tl.text), cols);
            let styled = match tl.kind {
                OutputKind::Command => pal.style(self.caps.color, pal.accent, &text),
                OutputKind::Stderr => pal.style(self.caps.color, pal.err, &text),
                OutputKind::System => pal.style(self.caps.color, pal.dim, &text),
                OutputKind::Stdout => text,
            };
            lines.push(styled);
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_build_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        let title = match &self.last_build {
            Some(r) => format!(
                " Build: {} [{}] — {} diagnostic(s)",
                r.description,
                if r.success { "PASS" } else { "FAIL" },
                self.diagnostics.len()
            ),
            None => " Build & Diagnostics — press b:build c:check r:run t:test l:lint f:fmt".into(),
        };
        lines.push(pal.style(self.caps.color, pal.accent, &clip_str(&title, cols)));

        if let Some(ref ts) = self
            .last_build
            .as_ref()
            .and_then(|r| r.test_summary.as_ref())
        {
            let tline = format!(
                " Tests: {} passed, {} failed, {} ignored",
                ts.passed, ts.failed, ts.ignored
            );
            let tone = if ts.failed > 0 { pal.err } else { pal.ok };
            lines.push(pal.style(self.caps.color, tone, &clip_str(&tline, cols)));
        }

        if !self.diagnostics.is_empty() {
            for (idx, d) in self
                .diagnostics
                .iter()
                .enumerate()
                .take(rows.saturating_sub(3))
            {
                let loc = d
                    .location
                    .as_ref()
                    .map(|l| l.display_short(Some(&self.project.root)))
                    .unwrap_or_default();
                let raw = clip_str(
                    &format!(" [{}] {loc} {}", d.severity.badge(), d.message),
                    cols,
                );
                let tone = match d.severity {
                    DiagnosticSeverity::Error => pal.err,
                    DiagnosticSeverity::Warning => pal.warn,
                    _ => pal.dim,
                };
                if idx == self.selected {
                    lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
                } else {
                    lines.push(pal.style(self.caps.color, tone, &raw));
                }
            }
        } else if let Some(ref r) = self.last_build {
            for out_line in r.output.lines().take(rows.saturating_sub(3)) {
                lines.push(clip_str(&format!(" {out_line}"), cols));
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_git_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        if !self.git_status.is_repo {
            lines.push(pal.style(self.caps.color, pal.warn, " Not a Git repository."));
            while lines.len() < rows {
                lines.push(String::new());
            }
            return lines;
        }
        let hdr = format!(
            " Git [{}] ahead:{} behind:{}  |  Status · Diff · Log · Branches · Remotes",
            self.git_status.branch, self.git_status.ahead, self.git_status.behind
        );
        lines.push(pal.style(self.caps.color, pal.accent, &clip_str(&hdr, cols)));

        let avail = rows.saturating_sub(1);
        match self.git_tab {
            GitSubTab::Status => {
                if self.git_status.entries.is_empty() {
                    lines.push(pal.style(self.caps.color, pal.ok, " Working tree clean."));
                } else {
                    for (idx, e) in self.git_status.entries.iter().enumerate().take(avail) {
                        let raw = clip_str(&format!(" [{}] {}", e.badge(), e.path.display()), cols);
                        if idx == self.selected {
                            lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
                        } else {
                            let tone = if e.is_staged() { pal.ok } else { pal.warn };
                            lines.push(pal.style(self.caps.color, tone, &raw));
                        }
                    }
                }
            }
            GitSubTab::Diff => {
                for l in self.git_diff_text.lines().take(avail) {
                    let s = clip_str(&format!(" {l}"), cols);
                    if l.starts_with('+') && !l.starts_with("+++") {
                        lines.push(pal.style(self.caps.color, pal.ok, &s));
                    } else if l.starts_with('-') && !l.starts_with("---") {
                        lines.push(pal.style(self.caps.color, pal.err, &s));
                    } else {
                        lines.push(s);
                    }
                }
            }
            GitSubTab::Log => {
                for entry in self.git_log_entries.iter().take(avail) {
                    lines.push(clip_str(
                        &format!(
                            " {} {} {} {}",
                            entry.short_hash, entry.date, entry.author, entry.subject
                        ),
                        cols,
                    ));
                }
            }
            GitSubTab::Branches => {
                for (name, current) in self.git_branches_list.iter().take(avail) {
                    let mark = if *current { "*" } else { " " };
                    lines.push(clip_str(&format!(" {mark} {name}"), cols));
                }
            }
            GitSubTab::Remotes => {
                for r in self.git_remotes_list.iter().take(avail) {
                    lines.push(clip_str(&format!(" {}  {}", r.name, r.fetch_url), cols));
                }
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_search_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        lines.push(pal.style(
            self.caps.color,
            pal.accent,
            &clip_str(
                &format!(
                    " Project Search '{}' ({} hits) — press / to search",
                    self.search_query,
                    self.search_hits.len()
                ),
                cols,
            ),
        ));
        for (idx, h) in self
            .search_hits
            .iter()
            .enumerate()
            .take(rows.saturating_sub(1))
        {
            let raw = clip_str(
                &format!(
                    " {}  {}",
                    h.location.display_short(Some(&self.project.root)),
                    h.snippet
                ),
                cols,
            );
            if idx == self.selected {
                lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
            } else {
                lines.push(raw);
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_symbols_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        lines.push(pal.style(
            self.caps.color,
            pal.accent,
            &clip_str(
                &format!(
                    " Symbol Index ({} symbols) — Enter jumps to definition",
                    self.symbols.len()
                ),
                cols,
            ),
        ));
        let avail = rows.saturating_sub(1);
        let start = if self.selected >= avail {
            self.selected + 1 - avail
        } else {
            0
        };
        for (idx, s) in self.symbols.iter().enumerate().skip(start).take(avail) {
            let raw = clip_str(
                &format!(
                    " {:<9} {:<24} {}",
                    s.kind,
                    s.name,
                    s.location.display_short(Some(&self.project.root))
                ),
                cols,
            );
            if idx == self.selected {
                lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
            } else {
                lines.push(raw);
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }

    fn render_tools_lines(&self, cols: usize, rows: usize, pal: &ThemePalette) -> Vec<String> {
        let mut lines = Vec::with_capacity(rows);
        let label = match self.tools_tab {
            ToolsSubTab::Dependencies => "Deps",
            ToolsSubTab::Toolchains => "Toolchains & Debuggers",
            ToolsSubTab::Tasks => "Tasks",
            ToolsSubTab::Plugins => "Plugins",
            ToolsSubTab::Settings => "Settings",
        };
        lines.push(pal.style(
            self.caps.color,
            pal.accent,
            &clip_str(
                &format!(" Tools :: {label}  (Left/Right switches sub-tab)"),
                cols,
            ),
        ));
        let avail = rows.saturating_sub(1);
        match self.tools_tab {
            ToolsSubTab::Dependencies => {
                if self.dependencies.is_empty() {
                    lines.push(
                        " No dependencies detected in Cargo.toml / opm.toml / package.json.".into(),
                    );
                } else {
                    for d in self.dependencies.iter().take(avail) {
                        let opm = d
                            .opm_installed_version
                            .as_deref()
                            .map(|v| format!(" [opm:{v}]"))
                            .unwrap_or_default();
                        lines.push(clip_str(
                            &format!(
                                " {} ({}) {} {}{opm}",
                                d.source, d.section, d.name, d.requirement
                            ),
                            cols,
                        ));
                    }
                }
            }
            ToolsSubTab::Toolchains => {
                for t in self.toolchains.iter().take(avail) {
                    let st = if t.available { "OK " } else { "---" };
                    let ver = t.version.as_deref().unwrap_or(if t.category == "debugger" {
                        "unavailable (not installed)"
                    } else {
                        "missing"
                    });
                    let s = clip_str(
                        &format!(" [{st}] {:<14} {:<10} {ver}", t.name, t.category),
                        cols,
                    );
                    lines.push(pal.style(
                        self.caps.color,
                        if t.available { pal.ok } else { pal.dim },
                        &s,
                    ));
                }
            }
            ToolsSubTab::Tasks => {
                let tasks = self.all_tasks();
                if tasks.is_empty() {
                    lines.push(
                        " No custom tasks configured. Add [[tasks]] in .opm-ide.toml.".into(),
                    );
                } else {
                    for (idx, t) in tasks.iter().enumerate().take(avail) {
                        let raw = clip_str(
                            &format!(" {} -> {} {}", t.name, t.command, t.args.join(" ")),
                            cols,
                        );
                        if idx == self.selected {
                            lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
                        } else {
                            lines.push(raw);
                        }
                    }
                }
            }
            ToolsSubTab::Plugins => {
                let plugins = self.all_plugins();
                if plugins.is_empty() {
                    lines.push(
                        " No plugins configured. Add [[plugins]] in .opm-ide.toml or config.toml."
                            .into(),
                    );
                } else {
                    for (idx, p) in plugins.iter().enumerate().take(avail) {
                        let st = if p.enabled { "on " } else { "off" };
                        let raw = clip_str(
                            &format!(" [{st}] {} ({}) — {}", p.name, p.executable, p.description),
                            cols,
                        );
                        if idx == self.selected {
                            lines.push(pal.style(self.caps.color, pal.selected_bg, &raw));
                        } else {
                            lines.push(raw);
                        }
                    }
                }
            }
            ToolsSubTab::Settings => {
                lines.push(clip_str(
                    &format!(" Theme: {} (press T to cycle)", self.theme.label()),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(
                        " Tab width: {} ({})",
                        self.tab_width(),
                        if self.insert_spaces() {
                            "spaces"
                        } else {
                            "tabs"
                        }
                    ),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(" Line numbers: {}", self.config.ide.show_line_numbers),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(" Auto-indent: {}", self.config.ide.auto_indent),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(" Bracket matching: {}", self.config.ide.bracket_matching),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(
                        " Auto-save recovery: {}",
                        self.config.ide.auto_save_recovery
                    ),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(" Reduced motion: {}", self.reduced_motion),
                    cols,
                ));
                lines.push(clip_str(
                    &format!(
                        " Audio enabled: {}",
                        !self.no_audio && self.config.audio.enabled
                    ),
                    cols,
                ));
                lines.push(clip_str(" Keybindings:", cols));
                for (k, v) in self
                    .config
                    .ide
                    .keybindings
                    .iter()
                    .take(avail.saturating_sub(9))
                {
                    lines.push(clip_str(&format!("   {k}: {v}"), cols));
                }
            }
        }
        while lines.len() < rows {
            lines.push(String::new());
        }
        lines
    }
}

fn highlight_line(
    lang: opm_core::ide::Language,
    line: &str,
    color: bool,
    pal: &ThemePalette,
) -> String {
    if !color {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + 32);
    for tok in tokenize_line(lang, line) {
        let code = match tok.kind {
            TokenKind::Keyword => pal.keyword,
            TokenKind::TypeName => pal.type_name,
            TokenKind::StringLit => pal.string_lit,
            TokenKind::Comment => pal.comment,
            TokenKind::Number => pal.number,
            TokenKind::Attribute => pal.attr,
            TokenKind::Operator => pal.accent,
            TokenKind::Punctuation => pal.dim,
            TokenKind::Plain => "",
        };
        out.push_str(&pal.style(true, code, &tok.text));
    }
    out
}

fn clip_str(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn visible_width(s: &str) -> usize {
    let mut len = 0;
    let mut in_esc = false;
    for c in s.chars() {
        if in_esc {
            if c == 'm' {
                in_esc = false;
            }
        } else if c == '\x1b' {
            in_esc = true;
        } else {
            len += 1;
        }
    }
    len
}

/// Launch the interactive OPM IDE in the terminal.
pub fn run_ide(
    project_root: PathBuf,
    config: OpmConfig,
    opm_root: PathBuf,
    no_audio: bool,
    initial_theme: Option<&str>,
    initial_panel: Option<&str>,
) -> Result<()> {
    if !config.ide.enabled {
        bail!("OPM IDE is disabled in configuration ([ide] enabled = false).");
    }
    let caps = TerminalCaps::detect_stdout();
    if !caps.is_tty {
        bail!(
            "OPM IDE requires an interactive terminal. Use `opm ide check` for non-interactive output."
        );
    }
    let data_dir = opm_core::paths::data_dir();
    let _guard = IdeGuard::enter(config.tui.mouse_support)
        .context("Failed to initialize terminal for OPM IDE")?;
    let mut app = IdeApp::new(project_root, config, opm_root, data_dir, caps, no_audio);
    if let Some(t) = initial_theme {
        app.theme = IdeTheme::from_name(t);
    }
    if let Some(p) = initial_panel.and_then(IdePanel::from_name) {
        app.panel = p;
    }

    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 64];
    loop {
        let (cols, rows) = startup::query_terminal_size();
        let frame = app.render(cols, rows);
        {
            let mut stdout = io::stdout().lock();
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
        }
        if app.should_quit {
            break;
        }
        let n = stdin.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for key in tui::decode_keys(&buf[..n]) {
            app.handle_key(key);
            if app.should_quit {
                break;
            }
        }
        app.tick = app.tick.wrapping_add(1);
    }
    Ok(())
}

/// Dispatch `opm ide` CLI subcommands (interactive IDE + scriptable developer commands).
pub fn dispatch_ide(
    command: Option<IdeCommands>,
    config: OpmConfig,
    opm_root: PathBuf,
    no_audio: bool,
) -> Result<()> {
    let cwd = std::env::current_dir().context("Cannot determine current directory")?;
    let data_dir = opm_core::paths::data_dir();

    match command {
        None => run_ide(cwd, config, opm_root, no_audio, None, None),
        Some(IdeCommands::Open { path, theme, panel }) => {
            let root = path.unwrap_or(cwd);
            run_ide(
                root,
                config,
                opm_root,
                no_audio,
                theme.as_deref(),
                panel.as_deref(),
            )
        }
        Some(IdeCommands::Check { path }) => {
            let root = path.unwrap_or(cwd);
            let info = detect_project(&root);
            println!("Project: {}", info.name);
            println!("Path:    {}", info.root.display());
            println!("Type:    {}", info.kind.label());
            println!("Git:     {}", if info.has_git { "yes" } else { "no" });
            println!(
                "OPM pkg: {}",
                if info.has_opm_manifest { "yes" } else { "no" }
            );

            println!("\nToolchains & Debuggers:");
            for t in detect_toolchains() {
                let status = if t.available { "OK " } else { "MISSING" };
                let detail = t.version.as_deref().unwrap_or("");
                println!(
                    "  [{status:<7}] {:<14} ({:<9}) {detail}",
                    t.name, t.category
                );
            }
            let debuggers = detect_debuggers();
            if debuggers.iter().all(|d| !d.available) {
                println!(
                    "\nNote: No native debugger (gdb/lldb/rust-gdb/rust-lldb) is installed on this host."
                );
            }

            let deps = inspect_project_dependencies(&root, Some(&opm_root));
            if !deps.is_empty() {
                println!("\nDependencies ({}):", deps.len());
                for d in deps.iter().take(25) {
                    let opm_note = d
                        .opm_installed_version
                        .as_deref()
                        .map(|v| format!(" [opm:{v}]"))
                        .unwrap_or_default();
                    println!(
                        "  - {} [{} {}]: {} {}{opm_note}",
                        d.name, d.source, d.section, d.requirement, ""
                    );
                }
            }
            Ok(())
        }
        Some(IdeCommands::Templates) => {
            println!("Available OPM IDE project templates:\n");
            for t in PROJECT_TEMPLATES {
                println!("  - {:<14} {:<16} {}", t.id, t.name, t.description);
            }
            Ok(())
        }
        Some(IdeCommands::New {
            template,
            name,
            dir,
        }) => {
            let dest = dir.unwrap_or_else(|| cwd.join(&name));
            let created =
                create_from_template(&template, &dest, &name).map_err(anyhow::Error::msg)?;
            println!(
                "Created project '{}' from template '{}' at {} ({} files).",
                name,
                template,
                dest.display(),
                created.len()
            );
            Ok(())
        }
        Some(IdeCommands::Search {
            query,
            path,
            case_sensitive,
        }) => {
            let root = path.unwrap_or(cwd);
            let hits = search_project(&root, &query, case_sensitive, &[]);
            if hits.is_empty() {
                println!("No matches found for '{query}'.");
                return Ok(());
            }
            for h in &hits {
                println!("{}  {}", h.location.display_short(Some(&root)), h.snippet);
            }
            println!("\n{} match(es).", hits.len());
            Ok(())
        }
        Some(IdeCommands::Symbols { path, filter }) => {
            let root = path.unwrap_or(cwd);
            let f = filter.as_deref().map(|s| s.to_ascii_lowercase());
            let syms: Vec<_> = index_symbols(&root, &[])
                .into_iter()
                .filter(|s| {
                    f.as_deref()
                        .is_none_or(|q| s.name.to_ascii_lowercase().contains(q))
                })
                .collect();
            for s in &syms {
                println!(
                    "{:<9} {:<28} {}",
                    s.kind,
                    s.name,
                    s.location.display_short(Some(&root))
                );
            }
            println!("\n{} symbol(s).", syms.len());
            Ok(())
        }
        Some(IdeCommands::Recent) => {
            let recent = RecentProjects::load(&data_dir);
            if recent.projects.is_empty() {
                println!("No recent IDE projects recorded.");
                return Ok(());
            }
            for p in &recent.projects {
                println!("  - {} [{}]  {}", p.name, p.kind.label(), p.path);
            }
            Ok(())
        }
        Some(IdeCommands::Recovery) => {
            let snaps = list_recovery_snapshots(&data_dir);
            if snaps.is_empty() {
                println!("No unsaved-work recovery snapshots stored.");
                return Ok(());
            }
            for s in &snaps {
                println!(
                    "  - {} ({} bytes)  original={}",
                    s.title,
                    s.content.len(),
                    s.original_path
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<scratch>".into())
                );
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_wide_and_narrow_ide_layouts_and_handles_panels() {
        let root = std::env::temp_dir().join(format!(
            "opm-ide-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();

        let mut app = IdeApp::new(
            root.clone(),
            OpmConfig::default(),
            root.clone(),
            root.clone(),
            TerminalCaps::plain(80),
            true,
        );

        // Wide layout with split explorer + editor
        app.panel = IdePanel::Editor;
        let wide = app.render(120, 30);
        assert!(wide.contains("OPM IDE"));
        assert!(wide.contains("Explorer:"));

        // Narrow Termux mobile layout across all panels
        for p in IdePanel::ALL {
            app.panel = *p;
            let narrow = app.render(40, 18);
            assert!(narrow.contains("OPM IDE"));
        }

        // Edit flow: insert -> dirty -> undo -> theme cycle
        app.panel = IdePanel::Editor;
        app.handle_key(Key::Char('i'));
        assert!(app.edit_insert_mode);
        app.handle_key(Key::Char('X'));
        assert!(app.tabs.active_buf().dirty);
        app.handle_key(Key::Esc);
        assert!(!app.edit_insert_mode);
        let prev_theme = app.theme;
        app.handle_key(Key::Char('T'));
        assert_ne!(app.theme, prev_theme);

        let _ = fs::remove_dir_all(root);
    }
}
