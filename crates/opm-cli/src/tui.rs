//! OPM 0.1.3 full interactive Terminal User Interface (TUI).
//!
//! Architecture:
//! - Zero external TUI crate dependencies: pure Rust ANSI alternate-screen + Unix `stty` raw mode.
//! - Reuses existing `opm-core` (`package_manager`, `sys_pm`, `repo_analysis`, `self_update`),
//!   `opm-config`, `icons`, `terminal`, `startup`, and `audio` modules directly — no duplication.
//! - Guaranteed terminal restoration via RAII `TuiGuard` on exit, error, Ctrl+C, or panic.

use crate::audio;
use crate::icons::Icon;
use crate::startup::{self, BootStage, TransitionState};
use crate::terminal::{self, PanelTone, TerminalCaps};
use anyhow::{Context, Result};
use opm_config::OpmConfig;
use opm_core::providers::github::{GitHubRepositoryInspector, GitHubUpdateSource};
use opm_core::repo_analysis::{GitHubRepoSpec, RepositoryInspector, analyze_repository};
use opm_core::self_update::{DEFAULT_OPM_OWNER, DEFAULT_OPM_REPOSITORY, check_for_update};
use opm_core::sys_pm::{
    RealCommandRunner, SystemEnvironment, SystemOperation, build_execution_plan, detect_backend,
    execute_plan,
};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Active screen in the OPM TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Dashboard,
    Packages,
    System,
    Explore,
    Config,
    Update,
    Help,
}

/// Decoded terminal keypress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Enter,
    Esc,
    Backspace,
    Tab,
    CtrlC,
    Char(char),
    Unknown,
}

/// Parse one key event from raw bytes (handles arrows, PageUp/Down, Esc, Ctrl+C, UTF-8).
#[cfg_attr(not(test), allow(dead_code))]
pub fn decode_key(bytes: &[u8]) -> Key {
    match bytes {
        [] => Key::Unknown,
        [0x03] => Key::CtrlC,
        [0x0d] | [0x0a] => Key::Enter,
        [0x09] => Key::Tab,
        [0x7f] | [0x08] => Key::Backspace,
        [0x1b] => Key::Esc,
        [0x1b, b'[', b'A'] | [0x1b, b'O', b'A'] => Key::Up,
        [0x1b, b'[', b'B'] | [0x1b, b'O', b'B'] => Key::Down,
        [0x1b, b'[', b'C'] | [0x1b, b'O', b'C'] => Key::Right,
        [0x1b, b'[', b'D'] | [0x1b, b'O', b'D'] => Key::Left,
        [0x1b, b'[', b'5', b'~'] => Key::PageUp,
        [0x1b, b'[', b'6', b'~'] => Key::PageDown,
        [b] if *b >= 0x20 && *b < 0x7f => Key::Char(*b as char),
        slice => std::str::from_utf8(slice)
            .ok()
            .and_then(|s| s.chars().next())
            .map(Key::Char)
            .unwrap_or(Key::Unknown),
    }
}

/// RAII guard that enters alternate screen + raw TTY mode and ALWAYS restores cleanly on drop.
struct TuiGuard {
    active: bool,
    #[cfg(unix)]
    saved_stty: Option<String>,
}

impl TuiGuard {
    fn enter() -> io::Result<Self> {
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

        let mut stdout = io::stdout().lock();
        write!(stdout, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H")?;
        stdout.flush()?;

        Ok(Self {
            active: true,
            #[cfg(unix)]
            saved_stty,
        })
    }

    /// Temporarily yield the terminal to a normal command (e.g. `pkg install` or prompt).
    fn suspend(&mut self) {
        if !self.active {
            return;
        }
        let mut stdout = io::stdout().lock();
        let _ = write!(stdout, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = stdout.flush();
        #[cfg(unix)]
        if let Some(ref state) = self.saved_stty {
            let _ = Command::new("stty")
                .arg(state)
                .stdin(Stdio::inherit())
                .status();
        }
        self.active = false;
    }

    /// Resume alternate screen + raw mode after a suspended command completes.
    fn resume(&mut self) -> io::Result<()> {
        if self.active {
            return Ok(());
        }
        #[cfg(unix)]
        if self.saved_stty.is_some() {
            let _ = Command::new("stty")
                .args(["-echo", "-icanon", "-isig", "min", "1", "time", "0"])
                .stdin(Stdio::inherit())
                .status();
        }
        let mut stdout = io::stdout().lock();
        write!(stdout, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H")?;
        stdout.flush()?;
        self.active = true;
        Ok(())
    }
}

impl Drop for TuiGuard {
    fn drop(&mut self) {
        audio::stop_all();
        if self.active {
            let mut stdout = io::stdout().lock();
            let _ = write!(stdout, "\x1b[0m\x1b[?25h\x1b[?1049l");
            let _ = stdout.flush();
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

/// Interactive confirmation dialog state.
struct ConfirmDialog {
    title: String,
    lines: Vec<String>,
    tone: PanelTone,
    action: PendingAction,
}

enum PendingAction {
    RemoveOpmPackage(String),
    InstallOpmRepo(String),
    RunSysOp {
        op: SystemOperation,
        package: Option<String>,
    },
    RunSelfUpdate,
    Quit,
}

/// Interactive single-line text input dialog state.
struct InputDialog {
    title: String,
    prompt: String,
    value: String,
    purpose: InputPurpose,
}

enum InputPurpose {
    ExploreRepo,
    InstallOpmRepo,
    SysPackage(SystemOperation),
}

/// Stateful controller for the interactive TUI.
pub struct TuiApp {
    pub screen: Screen,
    pub selected: usize,
    pub scroll: usize,
    pub status_message: String,
    pub status_tone: PanelTone,
    pub should_quit: bool,

    pub config: OpmConfig,
    pub config_path: PathBuf,
    pub config_dirty: bool,
    pub root: PathBuf,
    pub sys_env: SystemEnvironment,
    pub installed_packages: Vec<opm_core::package_manager::InstalledPackageRecord>,
    pub detail_lines: Vec<String>,
    pub detail_title: Option<String>,
    pub update_plan_cache: Option<opm_core::self_update::UpdatePlan>,
    pub last_repo_analysis: Option<opm_core::repo_analysis::RepositoryAnalysis>,
    pub caps: TerminalCaps,

    confirm: Option<ConfirmDialog>,
    input: Option<InputDialog>,
    no_audio_override: bool,
    audio_dirty: bool,
}

const DASHBOARD_ITEMS: &[(&str, &str, Icon)] = &[
    (
        "Packages",
        "Browse, inspect, install, verify, remove OPM packages",
        Icon::Package,
    ),
    (
        "System (opm sys)",
        "Native system package manager operations",
        Icon::SystemPackage,
    ),
    (
        "Explore Repo",
        "Analyze any GitHub repository for suitability & security",
        Icon::Repository,
    ),
    (
        "Configuration",
        "Audio, motion, color, Unicode, and backend preferences",
        Icon::Settings,
    ),
    (
        "Self-Update",
        "Check OPM updates, changelog, and checksum previews",
        Icon::Update,
    ),
    (
        "Help",
        "Keyboard shortcuts and visual color guide",
        Icon::Info,
    ),
    ("Exit", "Restore terminal and quit OPM", Icon::Remove),
];

const SYS_ITEMS: &[(&str, SystemOperation, bool)] = &[
    ("Search package", SystemOperation::Search, true),
    ("Package info", SystemOperation::Info, true),
    ("Install package", SystemOperation::Install, true),
    ("Remove package", SystemOperation::Remove, true),
    ("Update metadata", SystemOperation::Update, false),
    ("Upgrade packages", SystemOperation::Upgrade, false),
    ("List installed", SystemOperation::List, false),
    ("Clean cache", SystemOperation::Clean, false),
];

const CONFIG_ITEM_COUNT: usize = 15;

impl TuiApp {
    pub fn new(
        config: OpmConfig,
        config_path: PathBuf,
        root: PathBuf,
        no_audio_override: bool,
        caps: TerminalCaps,
    ) -> Self {
        let sys_env = SystemEnvironment::detect_live();
        let installed_packages =
            opm_core::package_manager::list_installed_records(&root).unwrap_or_default();
        Self {
            screen: Screen::Dashboard,
            selected: 0,
            scroll: 0,
            status_message: "Ready. Use arrows/j/k to navigate, Enter to select, ? for help."
                .into(),
            status_tone: PanelTone::Info,
            should_quit: false,
            config,
            config_path,
            config_dirty: false,
            root,
            sys_env,
            installed_packages,
            detail_lines: Vec::new(),
            detail_title: None,
            update_plan_cache: None,
            last_repo_analysis: None,
            caps,
            confirm: None,
            input: None,
            no_audio_override,
            audio_dirty: false,
        }
    }

    fn take_audio_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.audio_dirty, false)
    }

    pub fn refresh_packages(&mut self) {
        self.installed_packages =
            opm_core::package_manager::list_installed_records(&self.root).unwrap_or_default();
    }

    pub fn current_item_count(&self) -> usize {
        match self.screen {
            Screen::Dashboard => DASHBOARD_ITEMS.len(),
            Screen::Packages => {
                // Installed packages + Install-from-GitHub action at bottom
                self.installed_packages.len() + 1
            }
            Screen::System => SYS_ITEMS.len(),
            Screen::Config => CONFIG_ITEM_COUNT,
            Screen::Explore | Screen::Update | Screen::Help => 0,
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let count = self.current_item_count();
        if count == 0 {
            return;
        }
        let next = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            (self.selected + delta as usize).min(count - 1)
        };
        if next != self.selected {
            self.selected = next;
            audio::tui_select();
        }
    }

    pub fn set_status(&mut self, tone: PanelTone, msg: impl Into<String>) {
        self.status_tone = tone;
        self.status_message = msg.into();
    }

    pub fn navigate_to(&mut self, screen: Screen) {
        self.screen = screen;
        self.selected = 0;
        self.scroll = 0;
        self.detail_lines.clear();
        self.detail_title = None;
        audio::tui_toggle();
    }

    pub fn go_back(&mut self) {
        if self.detail_title.is_some() {
            self.detail_title = None;
            self.detail_lines.clear();
            self.scroll = 0;
            audio::tui_select();
            return;
        }
        if self.screen != Screen::Dashboard {
            self.screen = Screen::Dashboard;
            self.selected = 0;
            self.scroll = 0;
            self.set_status(PanelTone::Info, "Returned to dashboard.");
            audio::tui_select();
        } else {
            self.confirm = Some(ConfirmDialog {
                title: "EXIT OPM".into(),
                lines: vec![if self.config_dirty {
                    "Unsaved configuration changes will be discarded. Exit now?".into()
                } else {
                    "Close OPM and restore your terminal?".into()
                }],
                tone: if self.config_dirty {
                    PanelTone::Warning
                } else {
                    PanelTone::Info
                },
                action: PendingAction::Quit,
            });
        }
    }

    fn apply_config_change(&mut self, index: usize, delta: isize) {
        match index {
            0 => {
                if self.no_audio_override {
                    self.set_status(
                        PanelTone::Warning,
                        "--no-audio flag is active for this session; overriding config.",
                    );
                    return;
                }
                self.config.audio.enabled = !self.config.audio.enabled;
            }
            1 => self.config.audio.completion_sound = !self.config.audio.completion_sound,
            2 => self.config.audio.error_sounds = !self.config.audio.error_sounds,
            3 => self.config.audio.stage_sounds = !self.config.audio.stage_sounds,
            4 => self.config.audio.waiting_ambience = !self.config.audio.waiting_ambience,
            5 => {
                let vol = self.config.audio.master_volume as isize + delta * 10;
                self.config.audio.master_volume = vol.clamp(0, 150) as u8;
            }
            6 => self.config.ui.animation = !self.config.ui.animation,
            7 => self.config.ui.reduced_motion = !self.config.ui.reduced_motion,
            8 => {
                self.config.ui.theme = cycle_choice(
                    &["console", "minimal", "mono"],
                    &self.config.ui.theme,
                    delta,
                );
            }
            9 => {
                self.config.ui.progress_style = cycle_choice(
                    &["bar", "blocks", "compact"],
                    &self.config.ui.progress_style,
                    delta,
                );
            }
            10 => {
                self.config.ui.unicode =
                    cycle_choice(&["auto", "always", "never"], &self.config.ui.unicode, delta);
            }
            11 => self.config.install.confirm_warnings = !self.config.install.confirm_warnings,
            12 => self.config.install.allow_source_build = !self.config.install.allow_source_build,
            13 => {
                self.config.sys.backend = cycle_choice(
                    &["auto", "pkg", "apt", "pacman", "dnf", "apk"],
                    &self.config.sys.backend,
                    delta,
                );
            }
            14 => {
                self.config.sys.privilege_helper = cycle_choice(
                    &["auto", "sudo", "doas", "none"],
                    &self.config.sys.privilege_helper,
                    delta,
                );
            }
            _ => return,
        }
        self.config_dirty = true;
        if index <= 5 {
            self.audio_dirty = true;
        }
        // Apply live preview immediately (respecting --no-audio override).
        let mut live_audio = self.config.audio.clone();
        if self.no_audio_override {
            live_audio.enabled = false;
        }
        audio::configure(live_audio);
        terminal::configure_ui(self.config.ui.clone());
        self.caps = TerminalCaps::detect_stdout();
        self.set_status(
            PanelTone::Info,
            "Setting updated (unsaved). Press 's' to validate & save config.",
        );
        audio::tui_toggle();
    }

    pub fn save_config(&mut self) -> Result<String, String> {
        let mut candidate = self.config.clone();
        let warnings = candidate.validate_with_warnings()?;
        let rendered = serialize_config(&candidate)?;
        // Validate round-trip TOML before writing to disk so existing config is never corrupted.
        OpmConfig::parse(&rendered)?;

        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create config directory: {e}"))?;
        }
        opm_core::self_update::write_atomic(&self.config_path, rendered.as_bytes())?;
        self.config = candidate;
        self.config_dirty = false;
        if warnings.is_empty() {
            Ok(format!(
                "Saved configuration to {}",
                self.config_path.display()
            ))
        } else {
            Ok(format!(
                "Saved with {} warning(s) to {}",
                warnings.len(),
                self.config_path.display()
            ))
        }
    }

    fn render(&self, cols: usize, rows: usize) -> String {
        let mut out = String::with_capacity(4096);
        let max_w = cols.saturating_sub(2).max(28);
        let sep_char = if self.caps.unicode { "─" } else { "-" };

        out.push_str("\x1b[H\x1b[2J");

        // Header bar
        let section_name = match self.screen {
            Screen::Dashboard => "DASHBOARD",
            Screen::Packages => "OPM PACKAGES",
            Screen::System => "SYSTEM PACKAGES (opm sys)",
            Screen::Explore => "REPOSITORY EXPLORER",
            Screen::Config => "CONFIGURATION",
            Screen::Update => "SELF-UPDATE",
            Screen::Help => "HELP & KEYBINDINGS",
        };
        let audio_badge = if audio_effectively_on(&self.config, self.no_audio_override) {
            format!("{} ON", Icon::Audio.compact(self.caps.unicode))
        } else {
            format!("{} OFF", Icon::AudioMuted.compact(self.caps.unicode))
        };
        let brand = Icon::Brand.glyph(self.caps.unicode);
        let header_left = format!(
            "{} {} v{} // {}",
            self.caps.accent_text(brand),
            self.caps.bold_text("OPM"),
            env!("CARGO_PKG_VERSION"),
            self.caps.cyan(section_name)
        );
        let header_line = format!("{header_left}   {}", self.caps.dim_text(&audio_badge));
        out.push_str(&truncate_ansi_safe(&header_line, max_w));
        out.push_str("\r\n");
        out.push_str(&self.caps.border_text(&sep_char.repeat(max_w.min(cols))));
        out.push_str("\r\n");

        // Available body lines (leave 2 rows for footer rule + status/hints)
        let body_rows = rows.saturating_sub(5).max(4);
        let mut lines: Vec<String> = Vec::new();

        if let Some(title) = &self.detail_title {
            lines.push(self.caps.cyan(&format!(
                "{} {title}",
                Icon::Info.compact(self.caps.unicode)
            )));
            lines.push(self.caps.border_text(&sep_char.repeat(max_w.min(62))));
            for line in &self.detail_lines {
                lines.push(line.clone());
            }
        } else {
            match self.screen {
                Screen::Dashboard => self.render_dashboard(&mut lines),
                Screen::Packages => self.render_packages(&mut lines),
                Screen::System => self.render_system(&mut lines),
                Screen::Explore => self.render_explore(&mut lines),
                Screen::Config => self.render_config(&mut lines),
                Screen::Update => self.render_update(&mut lines),
                Screen::Help => self.render_help(&mut lines),
            }
        }

        let max_scroll = lines.len().saturating_sub(body_rows);
        let scroll = self.scroll.min(max_scroll);
        for line in lines.iter().skip(scroll).take(body_rows) {
            out.push_str("  ");
            out.push_str(line);
            out.push_str("\r\n");
        }

        // Fill unused body lines to push footer to bottom cleanly.
        let printed = lines.len().saturating_sub(scroll).min(body_rows);
        for _ in printed..body_rows {
            out.push_str("\r\n");
        }

        // Footer
        out.push_str(&self.caps.border_text(&sep_char.repeat(max_w.min(cols))));
        out.push_str("\r\n");
        let status_styled = match self.status_tone {
            PanelTone::Neutral => self.caps.dim_text(&self.status_message),
            PanelTone::Info => self.caps.cyan(&self.status_message),
            PanelTone::Success => self.caps.ok_text(&self.status_message),
            PanelTone::Warning => self.caps.warn_text(&self.status_message),
            PanelTone::Error => self.caps.err_text(&self.status_message),
            PanelTone::Recovery => self.caps.blue_recovery(&self.status_message),
            PanelTone::RecoveryFailure => self.caps.crimson(&self.status_message),
        };
        out.push_str("  ");
        out.push_str(&truncate_plain(&status_styled, max_w.saturating_sub(2)));
        out.push_str("\r\n");

        let hints = match (&self.screen, self.detail_title.is_some()) {
            (_, true) => "j/k or PgUp/PgDn: scroll   Esc/b: back   q: dashboard",
            (Screen::Dashboard, false) => "j/k: move   Enter: open   ?: help   q: exit",
            (Screen::Packages, false) => {
                "j/k: move   Enter: details   i: install   v: verify   d: remove   r: refresh   Esc: back"
            }
            (Screen::System, false) => "j/k: move   Enter: run   Esc: back",
            (Screen::Explore, false) => "/ or Enter: analyze repo   j/k: scroll   Esc: back",
            (Screen::Config, false) => "j/k: move   Space/Enter/h/l: change   s: save   Esc: back",
            (Screen::Update, false) => {
                "r/Enter: check   u: install update   j/k: scroll   Esc: back"
            }
            (Screen::Help, false) => "Esc/b: back   q: exit",
        };
        out.push_str("  ");
        out.push_str(
            &self
                .caps
                .dim_text(&truncate_plain(hints, max_w.saturating_sub(2))),
        );

        // Overlay modal dialog if active.
        if let Some(dialog) = &self.confirm {
            self.render_confirm_overlay(&mut out, dialog, cols, rows);
        } else if let Some(input) = &self.input {
            self.render_input_overlay(&mut out, input, cols, rows);
        }

        out
    }

    fn render_dashboard(&self, lines: &mut Vec<String>) {
        let backend_summary = match detect_backend(&self.sys_env, &self.config.sys) {
            Ok(b) => b.kind.display_name(),
            Err(e) => format!("unavailable ({})", e.kind.label()),
        };
        let env_label = if self.sys_env.is_termux {
            format!("{} / {} (Termux)", self.sys_env.os, self.sys_env.arch)
        } else {
            format!("{} / {}", self.sys_env.os, self.sys_env.arch)
        };
        let update_hint = match &self.update_plan_cache {
            Some(p) => match p.status {
                opm_core::audit::AuditStatus::UpdateAvailable => {
                    format!(
                        "v{} available",
                        p.available_version.as_deref().unwrap_or("?")
                    )
                }
                opm_core::audit::AuditStatus::UpToDate => "up to date".into(),
                opm_core::audit::AuditStatus::InstalledVersionNewer => "ahead of release".into(),
                opm_core::audit::AuditStatus::CheckFailed => "check failed".into(),
            },
            None => "not checked yet (open Self-Update)".into(),
        };

        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("Environment:"),
            self.caps.bold_text(&env_label)
        ));
        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("Sys backend:"),
            self.caps.cyan(&backend_summary)
        ));
        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("OPM packages:"),
            self.caps
                .bold_text(&format!("{} installed", self.installed_packages.len()))
        ));
        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("Package root:"),
            self.caps.dim_text(&self.root.display().to_string())
        ));
        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("Updates:"),
            update_hint
        ));
        lines.push(format!(
            "{:<14} {}",
            self.caps.dim_text("Config:"),
            self.caps.dim_text(&if self.config_path.exists() {
                self.config_path.display().to_string()
            } else {
                format!("{} (defaults)", self.config_path.display())
            })
        ));
        lines.push(String::new());
        lines.push(self.caps.bold_text("NAVIGATION"));

        for (i, (title, desc, icon)) in DASHBOARD_ITEMS.iter().enumerate() {
            let active = i == self.selected;
            let cursor = if active {
                self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
            } else {
                " ".into()
            };
            let g = icon.compact(self.caps.unicode);
            if active {
                lines.push(format!(
                    "{cursor} {} {:<18} {}",
                    self.caps.cyan(g),
                    self.caps.bold_text(title),
                    self.caps.dim_text(desc)
                ));
            } else {
                lines.push(format!(
                    "{cursor} {} {:<18} {}",
                    self.caps.dim_text(g),
                    title,
                    self.caps.dim_text(desc)
                ));
            }
        }
    }

    fn render_packages(&self, lines: &mut Vec<String>) {
        lines.push(format!(
            "{}  {}",
            self.caps.dim_text("Root:"),
            self.caps.dim_text(&self.root.display().to_string())
        ));
        lines.push(String::new());
        if self.installed_packages.is_empty() {
            lines.push(
                self.caps
                    .dim_text("No OPM packages installed in this root yet."),
            );
            lines.push(String::new());
        } else {
            for (i, pkg) in self.installed_packages.iter().enumerate() {
                let active = i == self.selected;
                let cursor = if active {
                    self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
                } else {
                    " ".into()
                };
                let label = format!("{} v{}  ({})", pkg.name, pkg.version, pkg.source);
                if active {
                    lines.push(format!("{cursor} {}", self.caps.bold_text(&label)));
                } else {
                    lines.push(format!("{cursor} {label}"));
                }
            }
            lines.push(String::new());
        }

        let install_idx = self.installed_packages.len();
        let active = self.selected == install_idx;
        let cursor = if active {
            self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
        } else {
            " ".into()
        };
        let label = format!(
            "{} Install or upgrade from GitHub repository...",
            Icon::Install.compact(self.caps.unicode)
        );
        lines.push(format!(
            "{cursor} {}",
            if active {
                self.caps.ok_text(&label)
            } else {
                label
            }
        ));
    }

    fn render_system(&self, lines: &mut Vec<String>) {
        let backend = detect_backend(&self.sys_env, &self.config.sys);
        match backend {
            Ok(ref b) => {
                lines.push(format!(
                    "Backend: {}  (exec: {})",
                    self.caps.cyan(&b.kind.display_name()),
                    b.executable
                ));
                lines.push(self.caps.dim_text(&b.reason));
            }
            Err(ref e) => {
                lines.push(
                    self.caps
                        .warn_text(&format!("Backend unavailable: {}", e.message)),
                );
            }
        }
        lines.push(String::new());
        for (i, (label, op, needs_pkg)) in SYS_ITEMS.iter().enumerate() {
            let active = i == self.selected;
            let cursor = if active {
                self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
            } else {
                " ".into()
            };
            let tag = if *needs_pkg { "<package>" } else { "(no arg)" };
            let safety = if op.is_destructive() {
                self.caps.warn_text("[destructive]")
            } else if op.is_mutating() {
                self.caps.cyan("[changes system]")
            } else {
                self.caps.dim_text("[read-only]")
            };
            let line = format!("{:<18} {:<10} {safety}", label, self.caps.dim_text(tag));
            if active {
                lines.push(format!("{cursor} {}", self.caps.bold_text(&line)));
            } else {
                lines.push(format!("{cursor} {line}"));
            }
        }
    }

    fn render_explore(&self, lines: &mut Vec<String>) {
        if let Some(analysis) = &self.last_repo_analysis {
            for line in terminal::render_repo_analysis(analysis, &self.caps).lines() {
                lines.push(line.to_string());
            }
        } else {
            lines.push(self.caps.bold_text("GitHub Repository Analysis"));
            lines.push(String::new());
            lines.push("Press Enter or '/' to inspect any GitHub repository.".into());
            lines.push(self.caps.dim_text("Examples: atom/atom, mathiasbynens/dotfiles, juice-shop/juice-shop, github/gitignore"));
        }
    }

    fn render_config(&self, lines: &mut Vec<String>) {
        let items: [(String, String); CONFIG_ITEM_COUNT] = [
            ("Audio enabled".into(), on_off(self.config.audio.enabled)),
            (
                "Completion sound".into(),
                on_off(self.config.audio.completion_sound),
            ),
            (
                "Error sounds".into(),
                on_off(self.config.audio.error_sounds),
            ),
            (
                "Stage/TUI sounds".into(),
                on_off(self.config.audio.stage_sounds),
            ),
            (
                "Waiting ambience".into(),
                on_off(self.config.audio.waiting_ambience),
            ),
            (
                "Master volume".into(),
                format!("{}%", self.config.audio.master_volume),
            ),
            ("UI animations".into(), on_off(self.config.ui.animation)),
            (
                "Reduced motion".into(),
                on_off(self.config.ui.reduced_motion),
            ),
            ("UI theme".into(), self.config.ui.theme.clone()),
            (
                "Progress style".into(),
                self.config.ui.progress_style.clone(),
            ),
            ("Unicode glyphs".into(), self.config.ui.unicode.clone()),
            (
                "Confirm warnings".into(),
                on_off(self.config.install.confirm_warnings),
            ),
            (
                "Allow source build".into(),
                on_off(self.config.install.allow_source_build),
            ),
            ("Sys backend".into(), self.config.sys.backend.clone()),
            (
                "Privilege helper".into(),
                self.config.sys.privilege_helper.clone(),
            ),
        ];

        let dirty_label = if self.config_dirty {
            self.caps.warn_text("[UNSAVED CHANGES - press 's' to save]")
        } else {
            self.caps.ok_text("[saved]")
        };
        lines.push(format!(
            "Config file: {}  {dirty_label}",
            self.config_path.display()
        ));
        lines.push(String::new());
        for (i, (label, val)) in items.iter().enumerate() {
            let active = i == self.selected;
            let cursor = if active {
                self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
            } else {
                " ".into()
            };
            let styled_val = if active {
                self.caps.cyan(&format!("[ {val} ]"))
            } else {
                format!("  {val}")
            };
            lines.push(format!("{cursor} {:<20} {styled_val}", label));
        }
        lines.push(String::new());
        lines.push(
            self.caps
                .dim_text("Note: progress-tick.mp3 remains intentionally disabled."),
        );
        if self.no_audio_override {
            lines.push(
                self.caps
                    .warn_text("--no-audio was passed on the command line (overrides config)."),
            );
        }
    }

    fn render_update(&self, lines: &mut Vec<String>) {
        if let Some(plan) = &self.update_plan_cache {
            for line in terminal::render_update_preview(plan, &self.caps).lines() {
                lines.push(line.to_string());
            }
        } else {
            lines.push(self.caps.bold_text("OPM Self-Update Preview"));
            lines.push(String::new());
            lines.push(format!("Installed version: v{}", env!("CARGO_PKG_VERSION")));
            lines.push("Press Enter or 'r' to check GitHub for updates.".into());
            lines
                .push(self.caps.dim_text(
                    "No binary is downloaded or replaced without explicit confirmation.",
                ));
        }
    }

    fn render_help(&self, lines: &mut Vec<String>) {
        lines.push(self.caps.bold_text("NAVIGATION"));
        lines.push("  Up/Down or j/k       Move selection / scroll".into());
        lines.push("  Enter / Right / l    Select / open / activate".into());
        lines.push("  Esc / Left / h / b   Go back".into());
        lines.push("  PgUp / PgDn          Scroll long panels".into());
        lines.push("  /                    Search / input prompt".into());
        lines.push("  ?                    Open this help screen".into());
        lines.push("  q / Ctrl+C           Quit and restore terminal".into());
        lines.push(String::new());
        lines.push(self.caps.bold_text("COLOR SEMANTICS"));
        lines.push(format!(
            "  {}  Recovery in progress",
            self.caps.blue_recovery("Blue")
        ));
        lines.push(format!(
            "  {}  Recovery failure",
            self.caps.crimson("Crimson")
        ));
        lines.push(format!(
            "  {}  General critical error",
            self.caps.err_text("Light red")
        ));
        lines.push(format!(
            "  {}  Security warning & confirmation",
            self.caps.warn_text("Yellow")
        ));
        lines.push(format!(
            "  {}  Successful operation",
            self.caps.ok_text("Green")
        ));
        lines.push(format!(
            "  {}  Information & active progress",
            self.caps.cyan("Cyan")
        ));
        lines.push(String::new());
        lines.push(self.caps.bold_text("TRANSITIONS"));
        lines.push(format!(
            "  {}",
            startup::render_transition(
                TransitionState::Initializing,
                TransitionState::Ready,
                &self.caps
            )
        ));
        lines.push(format!(
            "  {}",
            startup::render_transition(
                TransitionState::Working,
                TransitionState::Completed,
                &self.caps
            )
        ));
        lines.push(format!(
            "  {}",
            startup::render_transition(
                TransitionState::Failed,
                TransitionState::Recovery,
                &self.caps
            )
        ));
        lines.push(format!(
            "  {}",
            startup::render_transition(
                TransitionState::Recovery,
                TransitionState::RecoveryFailure,
                &self.caps
            )
        ));
    }

    fn render_confirm_overlay(
        &self,
        out: &mut String,
        dialog: &ConfirmDialog,
        cols: usize,
        rows: usize,
    ) {
        let w = cols.saturating_sub(6).clamp(32, 66);
        let top = rows.saturating_sub(dialog.lines.len() + 6) / 2 + 1;
        let left = cols.saturating_sub(w) / 2 + 1;
        let panel = terminal::render_panel(
            &dialog.title,
            match dialog.tone {
                PanelTone::Warning => Icon::Warning,
                PanelTone::Error => Icon::Error,
                PanelTone::Success => Icon::Success,
                _ => Icon::Info,
            },
            dialog.tone,
            &[],
            &{
                let mut v = dialog.lines.clone();
                v.push(String::new());
                v.push("[y] Confirm    [n / Esc] Cancel".into());
                v
            },
            &TerminalCaps {
                width: w,
                ..self.caps
            },
        );
        for (i, line) in panel.lines().enumerate() {
            let r = top + i;
            if r >= rows {
                break;
            }
            out.push_str(&format!("\x1b[{r};{left}H{line}"));
        }
    }

    fn render_input_overlay(
        &self,
        out: &mut String,
        input: &InputDialog,
        cols: usize,
        rows: usize,
    ) {
        let w = cols.saturating_sub(6).clamp(34, 66);
        let top = rows.saturating_sub(7) / 2 + 1;
        let left = cols.saturating_sub(w) / 2 + 1;
        let body = vec![
            input.prompt.clone(),
            format!("> {}_", input.value),
            "[Enter] Submit    [Esc] Cancel".into(),
        ];
        let panel = terminal::render_panel(
            &input.title,
            Icon::Search,
            PanelTone::Info,
            &[],
            &body,
            &TerminalCaps {
                width: w,
                ..self.caps
            },
        );
        for (i, line) in panel.lines().enumerate() {
            let r = top + i;
            if r >= rows {
                break;
            }
            out.push_str(&format!("\x1b[{r};{left}H{line}"));
        }
    }
}

fn cycle_choice(choices: &[&str], current: &str, delta: isize) -> String {
    let idx = choices.iter().position(|c| *c == current).unwrap_or(0) as isize;
    let len = choices.len() as isize;
    let next = ((idx + delta) % len + len) % len;
    choices[next as usize].to_string()
}

fn on_off(v: bool) -> String {
    if v { "ON".into() } else { "OFF".into() }
}

fn audio_effectively_on(config: &OpmConfig, no_audio_override: bool) -> bool {
    if no_audio_override {
        return false;
    }
    if std::env::var("OPM_AUDIO").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    }) {
        return false;
    }
    config.audio.enabled && config.audio.master_volume > 0
}

fn truncate_plain(s: &str, max: usize) -> String {
    if s.chars().count() <= max || max < 4 {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn truncate_ansi_safe(s: &str, _max: usize) -> String {
    s.to_string()
}

/// Serialize `OpmConfig` back to valid TOML while preserving existing `[sys.custom_backends]`.
pub fn serialize_config(config: &OpmConfig) -> Result<String, String> {
    let mut out = String::new();
    out.push_str(&format!("format_version = {}\n\n", config.format_version));
    out.push_str("[interface]\n");
    out.push_str(&format!(
        "personality = {:?}\n",
        config.interface.personality
    ));
    out.push_str(&format!("auto_detect = {}\n", config.interface.auto_detect));
    out.push_str(&format!(
        "default_mode = {:?}\n",
        config.interface.default_mode
    ));
    out.push_str(&format!(
        "learning_mode = {}\n\n",
        config.interface.learning_mode
    ));

    if !config.commands.is_empty() {
        out.push_str("[commands]\n");
        for (k, v) in &config.commands {
            out.push_str(&format!("{k} = {v:?}\n"));
        }
        out.push('\n');
    }
    if !config.shortcuts.is_empty() {
        out.push_str("[shortcuts]\n");
        for (k, v) in &config.shortcuts {
            out.push_str(&format!("{k} = {v:?}\n"));
        }
        out.push('\n');
    }

    out.push_str("[github]\n");
    out.push_str(&format!("enabled = {}\n", config.github.enabled));
    out.push_str(&format!(
        "prefer_releases = {}\n",
        config.github.prefer_releases
    ));
    out.push_str(&format!(
        "source_fallback = {}\n\n",
        config.github.source_fallback
    ));

    out.push_str("[security]\n");
    out.push_str(&format!(
        "hash_algorithm = {:?}\n",
        config.security.hash_algorithm
    ));
    out.push_str(&format!(
        "verify_checksums = {}\n",
        config.security.verify_checksums
    ));
    out.push_str(&format!(
        "verify_signatures = {}\n",
        config.security.verify_signatures
    ));
    out.push_str(&format!(
        "strict_platform_check = {}\n\n",
        config.security.strict_platform_check
    ));

    out.push_str("[ui]\n");
    out.push_str(&format!(
        "adaptive_progress_color = {}\n",
        config.ui.adaptive_progress_color
    ));
    out.push_str(&format!("animation = {}\n", config.ui.animation));
    out.push_str(&format!("reduced_motion = {}\n", config.ui.reduced_motion));
    out.push_str(&format!("theme = {:?}\n", config.ui.theme));
    out.push_str(&format!(
        "progress_style = {:?}\n",
        config.ui.progress_style
    ));
    out.push_str(&format!("unicode = {:?}\n\n", config.ui.unicode));

    out.push_str("[install]\n");
    if let Some(root) = &config.install.default_root {
        out.push_str(&format!("default_root = {root:?}\n"));
    }
    out.push_str(&format!(
        "confirm_warnings = {}\n",
        config.install.confirm_warnings
    ));
    out.push_str(&format!(
        "allow_source_build = {}\n\n",
        config.install.allow_source_build
    ));

    out.push_str("[audio]\n");
    out.push_str(&format!("enabled = {}\n", config.audio.enabled));
    out.push_str(&format!("master_volume = {}\n", config.audio.master_volume));
    out.push_str(&format!(
        "progress_blips = {}\n",
        config.audio.progress_blips
    ));
    out.push_str(&format!(
        "charging_layer = {}\n",
        config.audio.charging_layer
    ));
    out.push_str(&format!(
        "waiting_ambience = {}\n",
        config.audio.waiting_ambience
    ));
    out.push_str(&format!("stage_sounds = {}\n", config.audio.stage_sounds));
    out.push_str(&format!(
        "completion_sound = {}\n",
        config.audio.completion_sound
    ));
    out.push_str(&format!("error_sounds = {}\n\n", config.audio.error_sounds));

    out.push_str("[tui]\n");
    out.push_str(&format!("enabled = {}\n", config.tui.enabled));
    out.push_str(&format!("mouse_support = {}\n\n", config.tui.mouse_support));

    out.push_str("[sys]\n");
    out.push_str(&format!("backend = {:?}\n", config.sys.backend));
    out.push_str(&format!(
        "privilege_helper = {:?}\n",
        config.sys.privilege_helper
    ));
    for (name, def) in &config.sys.custom_backends {
        out.push_str(&format!("\n[sys.custom_backends.{name}]\n"));
        out.push_str(&format!("executable = {:?}\n", def.executable));
        out.push_str(&format!("needs_privileges = {}\n", def.needs_privileges));
        for (field, vals) in [
            ("search", &def.search),
            ("info", &def.info),
            ("install", &def.install),
            ("remove", &def.remove),
            ("update", &def.update),
            ("upgrade", &def.upgrade),
            ("list", &def.list),
            ("clean", &def.clean),
        ] {
            if !vals.is_empty() {
                let items: Vec<String> = vals.iter().map(|v| format!("{v:?}")).collect();
                out.push_str(&format!("{field} = [{}]\n", items.join(", ")));
            }
        }
    }

    Ok(out)
}

/// Parse a raw byte chunk into one or more keys so rapid held arrows/inputs are never dropped.
pub fn decode_keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &bytes[i..];
        if rem.starts_with(b"\x1b[A") || rem.starts_with(b"\x1bOA") {
            keys.push(Key::Up);
            i += 3;
        } else if rem.starts_with(b"\x1b[B") || rem.starts_with(b"\x1bOB") {
            keys.push(Key::Down);
            i += 3;
        } else if rem.starts_with(b"\x1b[C") || rem.starts_with(b"\x1bOC") {
            keys.push(Key::Right);
            i += 3;
        } else if rem.starts_with(b"\x1b[D") || rem.starts_with(b"\x1bOD") {
            keys.push(Key::Left);
            i += 3;
        } else if rem.starts_with(b"\x1b[5~") {
            keys.push(Key::PageUp);
            i += 4;
        } else if rem.starts_with(b"\x1b[6~") {
            keys.push(Key::PageDown);
            i += 4;
        } else if rem[0] == 0x1b {
            keys.push(Key::Esc);
            i += 1;
        } else if rem[0] == 0x03 {
            keys.push(Key::CtrlC);
            i += 1;
        } else if rem[0] == 0x0d || rem[0] == 0x0a {
            keys.push(Key::Enter);
            i += 1;
        } else if rem[0] == 0x09 {
            keys.push(Key::Tab);
            i += 1;
        } else if rem[0] == 0x7f || rem[0] == 0x08 {
            keys.push(Key::Backspace);
            i += 1;
        } else if rem[0] >= 0x20 && rem[0] < 0x7f {
            keys.push(Key::Char(rem[0] as char));
            i += 1;
        } else if let Ok(s) = std::str::from_utf8(rem) {
            if let Some(c) = s.chars().next() {
                keys.push(Key::Char(c));
                i += c.len_utf8();
            } else {
                keys.push(Key::Unknown);
                i += 1;
            }
        } else {
            keys.push(Key::Unknown);
            i += 1;
        }
    }
    keys
}

fn read_keys(
    stdin: &mut io::StdinLock<'_>,
    queue: &mut std::collections::VecDeque<Key>,
) -> io::Result<Key> {
    if let Some(next) = queue.pop_front() {
        return Ok(next);
    }
    let mut buf = [0u8; 32];
    let n = stdin.read(&mut buf)?;
    if n == 0 {
        return Ok(Key::CtrlC);
    }
    let decoded = decode_keys(&buf[..n]);
    let mut iter = decoded.into_iter();
    let first = iter.next().unwrap_or(Key::Unknown);
    queue.extend(iter);
    Ok(first)
}

fn pause_for_enter() {
    let mut out = io::stdout();
    let _ = write!(out, "\nPress Enter to return to OPM...");
    let _ = out.flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}

/// Launch the full interactive OPM TUI.
pub fn run_tui(
    config: OpmConfig,
    config_path: PathBuf,
    root: PathBuf,
    no_audio_override: bool,
) -> Result<()> {
    let caps = TerminalCaps::detect_stdout();
    if !caps.is_tty {
        anyhow::bail!("OPM TUI requires an interactive terminal.");
    }

    // Gather real initialization stages before playing the boot sequence.
    let sys_env = SystemEnvironment::detect_live();
    let backend_stage = match detect_backend(&sys_env, &config.sys) {
        Ok(b) => BootStage::ok("Backend", b.kind.display_name()),
        Err(e) => BootStage::warn("Backend", e.kind.label()),
    };
    let audio_stage = if audio_effectively_on(&config, no_audio_override) {
        BootStage::ok(
            "Audio",
            format!("ready (vol {}%)", config.audio.master_volume),
        )
    } else if no_audio_override {
        BootStage::ok("Audio", "disabled (--no-audio)")
    } else {
        BootStage::ok("Audio", "disabled in config")
    };
    let pkg_count = opm_core::package_manager::list_installed_records(&root)
        .map(|v| v.len())
        .unwrap_or(0);

    let stages = vec![
        BootStage::ok(
            "Terminal",
            format!(
                "{} / {}",
                if caps.color { "color" } else { "plain" },
                if caps.unicode { "unicode" } else { "ascii" }
            ),
        ),
        BootStage::ok(
            "Config",
            if config_path.exists() {
                "loaded user config"
            } else {
                "loaded defaults"
            },
        ),
        audio_stage,
        backend_stage,
        BootStage::ok("Packages", format!("{pkg_count} installed")),
        BootStage::ok("Interface", "interactive TUI ready"),
    ];

    let mut guard = TuiGuard::enter().context("Failed to initialize interactive terminal")?;
    let mut audio_session = audio::TuiAudioSession::start();
    startup::play_tui_boot_sequence(env!("CARGO_PKG_VERSION"), &stages, &caps);

    let mut app = TuiApp::new(config, config_path, root, no_audio_override, caps);
    let mut key_queue = std::collections::VecDeque::new();

    loop {
        if app.take_audio_dirty() {
            audio_session.sync_config(&app.config.audio, app.no_audio_override);
        }
        let (cols, rows) = startup::query_terminal_size();
        let frame = app.render(cols, rows);
        {
            let mut stdout = io::stdout().lock();
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
        }

        let key = {
            let mut stdin = io::stdin().lock();
            read_keys(&mut stdin, &mut key_queue)?
        };

        if matches!(key, Key::CtrlC) {
            break;
        }

        // Handle active text input modal first.
        if app.input.is_some() {
            let mut submitted: Option<(InputPurpose, String)> = None;
            {
                let input = app.input.as_mut().unwrap();
                match key {
                    Key::Esc => {
                        app.input = None;
                        app.set_status(PanelTone::Neutral, "Cancelled.");
                        audio::tui_select();
                    }
                    Key::Backspace => {
                        input.value.pop();
                    }
                    Key::Enter => {
                        let val = input.value.trim().to_string();
                        let taken = app.input.take().unwrap();
                        if !val.is_empty() {
                            submitted = Some((taken.purpose, val));
                        } else {
                            app.set_status(PanelTone::Warning, "Input cannot be empty.");
                            audio::invalid();
                        }
                    }
                    Key::Char(c) if !c.is_control() => {
                        input.value.push(c);
                    }
                    _ => {}
                }
            }
            if let Some((purpose, val)) = submitted {
                handle_input_submit(&mut app, &mut guard, purpose, val);
            }
            continue;
        }

        // Handle active confirmation dialog.
        if app.confirm.is_some() {
            match key {
                Key::Char('y') | Key::Char('Y') => {
                    let dialog = app.confirm.take().unwrap();
                    audio::tui_approved();
                    handle_confirmed_action(&mut app, &mut guard, dialog.action);
                }
                Key::Char('n') | Key::Char('N') | Key::Esc | Key::Char('q') => {
                    app.confirm = None;
                    app.set_status(PanelTone::Neutral, "Operation cancelled.");
                    audio::tui_select();
                }
                _ => {}
            }
            if app.should_quit {
                break;
            }
            continue;
        }

        // Global help & quit
        if key == Key::Char('?') && app.screen != Screen::Help {
            app.navigate_to(Screen::Help);
            continue;
        }
        if key == Key::Char('q') {
            if app.screen == Screen::Dashboard {
                app.go_back();
            } else {
                app.navigate_to(Screen::Dashboard);
            }
            continue;
        }

        // Scrollable detail view
        if app.detail_title.is_some() {
            let prev = app.scroll;
            match key {
                Key::Up | Key::Char('k') => app.scroll = app.scroll.saturating_sub(1),
                Key::Down | Key::Char('j') => app.scroll = app.scroll.saturating_add(1),
                Key::PageUp => app.scroll = app.scroll.saturating_sub(10),
                Key::PageDown => app.scroll = app.scroll.saturating_add(10),
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') | Key::Enter => {
                    app.go_back()
                }
                _ => {}
            }
            if app.scroll != prev {
                audio::tui_select();
            }
            continue;
        }

        // Screen-specific keys
        match app.screen {
            Screen::Dashboard => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Enter | Key::Right | Key::Char('l') => match app.selected {
                    0 => {
                        app.refresh_packages();
                        app.navigate_to(Screen::Packages);
                    }
                    1 => app.navigate_to(Screen::System),
                    2 => app.navigate_to(Screen::Explore),
                    3 => app.navigate_to(Screen::Config),
                    4 => app.navigate_to(Screen::Update),
                    5 => app.navigate_to(Screen::Help),
                    6 => app.go_back(),
                    _ => {}
                },
                Key::Esc => app.go_back(),
                _ => {}
            },
            Screen::Packages => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                Key::Char('r') => {
                    app.refresh_packages();
                    app.set_status(PanelTone::Info, "Package list refreshed.");
                    audio::tui_select();
                }
                Key::Char('i') => {
                    app.input = Some(InputDialog {
                        title: "INSTALL FROM GITHUB".into(),
                        prompt: "Enter OWNER/REPOSITORY:".into(),
                        value: String::new(),
                        purpose: InputPurpose::InstallOpmRepo,
                    });
                    audio::tui_click();
                }
                Key::Enter => {
                    if app.selected == app.installed_packages.len() {
                        app.input = Some(InputDialog {
                            title: "INSTALL FROM GITHUB".into(),
                            prompt: "Enter OWNER/REPOSITORY:".into(),
                            value: String::new(),
                            purpose: InputPurpose::InstallOpmRepo,
                        });
                        audio::tui_click();
                    } else if let Some(pkg) = app.installed_packages.get(app.selected).cloned() {
                        show_package_detail(&mut app, &pkg.name);
                    }
                }
                Key::Char('v') => {
                    if let Some(pkg) = app.installed_packages.get(app.selected).cloned() {
                        verify_package_detail(&mut app, &pkg.name);
                    }
                }
                Key::Char('d') => {
                    if let Some(pkg) = app.installed_packages.get(app.selected).cloned() {
                        app.confirm = Some(ConfirmDialog {
                            title: "REMOVE PACKAGE".into(),
                            lines: vec![
                                format!("Remove OPM package '{}' v{}?", pkg.name, pkg.version),
                                format!("Install root: {}", app.root.display()),
                            ],
                            tone: PanelTone::Warning,
                            action: PendingAction::RemoveOpmPackage(pkg.name),
                        });
                        audio::security_warning();
                    }
                }
                _ => {}
            },
            Screen::System => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                Key::Enter | Key::Right | Key::Char('l') => {
                    if let Some((label, op, needs_pkg)) = SYS_ITEMS.get(app.selected).copied() {
                        if needs_pkg {
                            app.input = Some(InputDialog {
                                title: format!("OPM SYS // {}", label.to_ascii_uppercase()),
                                prompt: "Enter native package name:".into(),
                                value: String::new(),
                                purpose: InputPurpose::SysPackage(op),
                            });
                            audio::tui_click();
                        } else {
                            queue_sys_action(&mut app, &mut guard, op, None);
                        }
                    }
                }
                _ => {}
            },
            Screen::Explore => match key {
                Key::Up | Key::Char('k') => app.scroll = app.scroll.saturating_sub(1),
                Key::Down | Key::Char('j') => app.scroll = app.scroll.saturating_add(1),
                Key::PageUp => app.scroll = app.scroll.saturating_sub(10),
                Key::PageDown => app.scroll = app.scroll.saturating_add(10),
                Key::Enter | Key::Char('/') => {
                    app.input = Some(InputDialog {
                        title: "EXPLORE GITHUB REPOSITORY".into(),
                        prompt: "Enter OWNER/REPOSITORY or https://github.com/...:".into(),
                        value: String::new(),
                        purpose: InputPurpose::ExploreRepo,
                    });
                    audio::tui_click();
                }
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                _ => {}
            },
            Screen::Config => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Enter | Key::Char(' ') | Key::Right | Key::Char('l') => {
                    app.apply_config_change(app.selected, 1);
                }
                Key::Left | Key::Char('h') => {
                    app.apply_config_change(app.selected, -1);
                }
                Key::Char('s') => match app.save_config() {
                    Ok(msg) => {
                        app.set_status(PanelTone::Success, msg);
                        audio::stage_complete();
                    }
                    Err(err) => {
                        app.set_status(PanelTone::Error, format!("Save failed: {err}"));
                        audio::failure();
                    }
                },
                Key::Esc | Key::Char('b') => app.go_back(),
                _ => {}
            },
            Screen::Update => match key {
                Key::Up | Key::Char('k') => app.scroll = app.scroll.saturating_sub(1),
                Key::Down | Key::Char('j') => app.scroll = app.scroll.saturating_add(1),
                Key::PageUp => app.scroll = app.scroll.saturating_sub(10),
                Key::PageDown => app.scroll = app.scroll.saturating_add(10),
                Key::Enter | Key::Char('r') => {
                    fetch_update_preview(&mut app);
                }
                Key::Char('u') => {
                    if let Some(plan) = &app.update_plan_cache {
                        if plan.status == opm_core::audit::AuditStatus::UpdateAvailable
                            && plan.compatible
                            && plan.checksum_available
                        {
                            app.confirm = Some(ConfirmDialog {
                                title: "CONFIRM SELF-UPDATE".into(),
                                lines: vec![
                                    format!(
                                        "Update OPM from v{} to v{}?",
                                        plan.installed_version,
                                        plan.available_version.as_deref().unwrap_or("?")
                                    ),
                                    "SHA-256 verification, backup, and rollback remain enabled."
                                        .into(),
                                ],
                                tone: PanelTone::Warning,
                                action: PendingAction::RunSelfUpdate,
                            });
                            audio::security_warning();
                        } else {
                            app.set_status(
                                PanelTone::Warning,
                                "No verified compatible update is available to install.",
                            );
                            audio::tui_unavailable();
                        }
                    } else {
                        app.set_status(PanelTone::Info, "Press 'r' first to check for updates.");
                        audio::tui_unavailable();
                    }
                }
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                _ => {}
            },
            Screen::Help => match key {
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') | Key::Enter => {
                    app.go_back()
                }
                _ => {}
            },
        }
    }

    drop(audio_session);
    drop(guard);
    Ok(())
}

fn show_package_detail(app: &mut TuiApp, name: &str) {
    match opm_core::package_manager::package_info(name, &app.root) {
        Ok(info) => {
            let mut lines = vec![
                format!("Name:         {}", info.record.name),
                format!("Version:      {}", info.record.version),
                format!("Source:       {}", info.record.source),
            ];
            if let Some(r) = &info.record.source_reference {
                lines.push(format!("Reference:    {r}"));
            }
            if let Some(a) = &info.record.release_asset {
                lines.push(format!("Asset:        {a}"));
            }
            if let Some(s) = &info.record.sha256 {
                lines.push(format!("SHA-256:      {s}"));
            }
            lines.push(format!("Installed at: {}", info.record.installed_at));
            lines.push(format!(
                "Receipt:      {}",
                if info.receipt_present {
                    "present"
                } else {
                    "missing"
                }
            ));
            lines.push(format!("Owned files:  {}", info.owned_files.len()));
            for f in info.owned_files.iter().take(20) {
                lines.push(format!("  - {f}"));
            }
            if !info.dependencies.is_empty() {
                lines.push("Dependencies:".into());
                for (d, req, kind) in &info.dependencies {
                    lines.push(format!("  - {d} ({req}, {kind})"));
                }
            }
            if !info.required_by.is_empty() {
                lines.push(format!("Required by:  {}", info.required_by.join(", ")));
            }
            app.detail_title = Some(format!("PACKAGE // {name}"));
            app.detail_lines = lines;
            app.scroll = 0;
            audio::tui_select();
        }
        Err(e) => {
            app.set_status(PanelTone::Error, e);
            audio::missing();
        }
    }
}

fn verify_package_detail(app: &mut TuiApp, name: &str) {
    match opm_core::package_manager::verify_installed(name, &app.root) {
        Ok(report) => {
            let ok = report.is_ok();
            let mut lines = vec![
                format!("Package: {} v{}", report.name, report.version),
                format!(
                    "Checked: {} file(s) ({} OK)",
                    report.checked_files, report.ok_files
                ),
                format!(
                    "Receipt: {}",
                    if report.receipt_present {
                        "present"
                    } else {
                        "missing"
                    }
                ),
                format!("Status:  {}", if ok { "PASSED" } else { "FAILED" }),
            ];
            if !report.missing_files.is_empty() {
                lines.push(format!("Missing: {}", report.missing_files.join(", ")));
            }
            if !report.modified_files.is_empty() {
                lines.push(format!("Modified: {}", report.modified_files.join(", ")));
            }
            if !report.symlink_violations.is_empty() {
                lines.push(format!(
                    "Unexpected symlinks: {}",
                    report.symlink_violations.join(", ")
                ));
            }
            app.detail_title = Some(format!("VERIFY // {name}"));
            app.detail_lines = lines;
            app.scroll = 0;
            if ok {
                app.set_status(
                    PanelTone::Success,
                    format!("Verification passed for {name}."),
                );
                audio::stage_complete();
            } else {
                app.set_status(PanelTone::Error, format!("Verification failed for {name}."));
                audio::failure();
            }
        }
        Err(e) => {
            app.set_status(PanelTone::Error, e);
            audio::missing();
        }
    }
}

fn handle_input_submit(
    app: &mut TuiApp,
    guard: &mut TuiGuard,
    purpose: InputPurpose,
    value: String,
) {
    match purpose {
        InputPurpose::ExploreRepo => {
            let spec = match GitHubRepoSpec::parse(&value) {
                Ok(s) => s,
                Err(e) => {
                    app.set_status(PanelTone::Error, e);
                    audio::invalid();
                    return;
                }
            };
            app.set_status(
                PanelTone::Info,
                format!("Analyzing {}...", spec.full_name()),
            );
            let inspector = match GitHubRepositoryInspector::new() {
                Ok(i) => i,
                Err(e) => {
                    app.set_status(PanelTone::Error, e);
                    audio::failure();
                    return;
                }
            };
            let inspect_result = {
                let _op_ambience = audio::OperationAmbienceGuard::start();
                inspector.inspect(&spec, opm_core::host_os(), opm_core::host_architecture())
            };
            match inspect_result {
                Ok(snap) => {
                    let analysis = analyze_repository(&snap);
                    if analysis.security_status.requires_acknowledgement()
                        || analysis.security_status.is_blocked()
                    {
                        audio::security_warning();
                    } else {
                        audio::stage_complete();
                    }
                    app.set_status(
                        PanelTone::Success,
                        format!(
                            "Analyzed {}: {} ({})",
                            spec.full_name(),
                            analysis.category.label(),
                            analysis.security_status.label()
                        ),
                    );
                    app.last_repo_analysis = Some(analysis);
                    app.scroll = 0;
                }
                Err(e) => {
                    app.set_status(PanelTone::Error, format!("Analysis failed: {e}"));
                    audio::network_unavailable();
                }
            }
        }
        InputPurpose::InstallOpmRepo => {
            let spec = match GitHubRepoSpec::parse(&value) {
                Ok(s) => s,
                Err(e) => {
                    app.set_status(PanelTone::Error, e);
                    audio::invalid();
                    return;
                }
            };
            let full = spec.full_name();
            app.confirm = Some(ConfirmDialog {
                title: "INSTALL OPM PACKAGE".into(),
                lines: vec![
                    format!("Install/upgrade '{full}' into:"),
                    app.root.display().to_string(),
                ],
                tone: PanelTone::Info,
                action: PendingAction::InstallOpmRepo(full),
            });
        }
        InputPurpose::SysPackage(op) => {
            queue_sys_action(app, guard, op, Some(value));
        }
    }
}

fn queue_sys_action(
    app: &mut TuiApp,
    guard: &mut TuiGuard,
    op: SystemOperation,
    package: Option<String>,
) {
    let backend = match detect_backend(&app.sys_env, &app.config.sys) {
        Ok(b) => b,
        Err(e) => {
            app.set_status(PanelTone::Error, e.message);
            audio::tui_unavailable();
            return;
        }
    };
    let plan = match build_execution_plan(
        backend,
        op,
        package.as_deref(),
        &app.sys_env,
        &app.config.sys,
    ) {
        Ok(p) => p,
        Err(e) => {
            app.set_status(PanelTone::Error, e.message);
            audio::invalid();
            return;
        }
    };

    if op.is_read_only() {
        run_sys_plan_now(app, guard, &plan);
    } else {
        app.confirm = Some(ConfirmDialog {
            title: format!("CONFIRM: opm sys {}", op.label()),
            lines: vec![
                format!("Backend: {}", plan.backend.kind.display_name()),
                format!("Command: {}", plan.display_command()),
                if plan.needs_privileges {
                    "Requires elevated privileges via configured helper.".into()
                } else {
                    "Runs with current user privileges.".into()
                },
            ],
            tone: if plan.destructive || plan.needs_privileges {
                PanelTone::Warning
            } else {
                PanelTone::Info
            },
            action: PendingAction::RunSysOp { op, package },
        });
        if plan.destructive {
            audio::security_warning();
        }
    }
}

fn run_sys_plan_now(
    app: &mut TuiApp,
    guard: &mut TuiGuard,
    plan: &opm_core::sys_pm::ExecutionPlan,
) {
    let runner = RealCommandRunner;
    if plan.operation.is_read_only() {
        match execute_plan(plan, &runner) {
            Ok(res) => {
                let mut lines = vec![
                    format!("Command: {}", plan.display_command()),
                    String::new(),
                ];
                if res.stdout.trim().is_empty() && res.stderr.trim().is_empty() {
                    lines.push("(No output returned)".into());
                } else {
                    for l in res.stdout.lines() {
                        lines.push(l.to_string());
                    }
                    for l in res.stderr.lines() {
                        lines.push(l.to_string());
                    }
                }
                app.detail_title = Some(format!(
                    "OPM SYS // {}",
                    plan.operation.label().to_ascii_uppercase()
                ));
                app.detail_lines = lines;
                app.scroll = 0;
                app.set_status(
                    PanelTone::Success,
                    format!("`opm sys {}` completed.", plan.operation.label()),
                );
                audio::tui_select();
            }
            Err(err) => {
                app.set_status(
                    PanelTone::Error,
                    format!("[{}] {}", err.kind.label(), err.message),
                );
                audio::failure();
            }
        }
    } else {
        guard.suspend();
        println!(
            "{}",
            terminal::render_sys_plan(plan, &TerminalCaps::detect_stdout())
        );
        let exec_result = {
            let _op_ambience = audio::OperationAmbienceGuard::start();
            execute_plan(plan, &runner)
        };
        match exec_result {
            Ok(_) => {
                println!("\nOperation completed successfully.");
                app.set_status(
                    PanelTone::Success,
                    format!("`opm sys {}` completed.", plan.operation.label()),
                );
                audio::stage_complete();
            }
            Err(err) => {
                eprintln!("\n{err}");
                app.set_status(PanelTone::Error, err.message);
                audio::failure();
            }
        }
        pause_for_enter();
        let _ = guard.resume();
    }
}

fn handle_confirmed_action(app: &mut TuiApp, guard: &mut TuiGuard, action: PendingAction) {
    match action {
        PendingAction::Quit => {
            app.should_quit = true;
        }
        PendingAction::RemoveOpmPackage(name) => {
            guard.suspend();
            let mut panel = terminal::UninstallPanel::new(&name);
            let res =
                opm_core::package_manager::remove_package_with_progress(&name, &app.root, |e| {
                    panel.update(e)
                });
            match res {
                Ok(_) => {
                    panel.finish_success();
                    app.set_status(PanelTone::Success, format!("Removed '{name}'."));
                }
                Err(err) => {
                    panel.finish_failure(&err);
                    app.set_status(PanelTone::Error, err);
                }
            }
            app.refresh_packages();
            app.selected = app.selected.min(app.current_item_count().saturating_sub(1));
            pause_for_enter();
            let _ = guard.resume();
        }
        PendingAction::InstallOpmRepo(repo) => {
            guard.suspend();
            let mut panel =
                terminal::InstallPanel::new(&repo, app.config.ui.adaptive_progress_color);
            let options = opm_core::package_manager::InstallOptions { upgrade: true };
            let res = opm_core::package_manager::install_github_with_options(
                &repo,
                &app.root,
                &options,
                |e| panel.update(e),
            );
            match res {
                Ok(()) => {
                    panel.finish_success();
                    app.set_status(PanelTone::Success, format!("Installed '{repo}'."));
                }
                Err(err) => {
                    panel.finish_failure(&err.message);
                    app.set_status(PanelTone::Error, err.message);
                }
            }
            app.refresh_packages();
            pause_for_enter();
            let _ = guard.resume();
        }
        PendingAction::RunSysOp { op, package } => {
            if let Ok(backend) = detect_backend(&app.sys_env, &app.config.sys) {
                if let Ok(plan) = build_execution_plan(
                    backend,
                    op,
                    package.as_deref(),
                    &app.sys_env,
                    &app.config.sys,
                ) {
                    run_sys_plan_now(app, guard, &plan);
                }
            }
        }
        PendingAction::RunSelfUpdate => {
            guard.suspend();
            let update_res = {
                let _op_ambience = audio::OperationAmbienceGuard::start();
                crate::self_update_github(crate::SelfUpdateMode::Yes)
            };
            match update_res {
                Ok(()) => {
                    app.set_status(PanelTone::Success, "Self-update completed.");
                }
                Err(err) => {
                    eprintln!("\nSelf-update failed: {err}");
                    app.set_status(PanelTone::Error, err.to_string());
                    audio::failure();
                }
            }
            pause_for_enter();
            let _ = guard.resume();
        }
    }
}

fn fetch_update_preview(app: &mut TuiApp) {
    match GitHubUpdateSource::new(DEFAULT_OPM_OWNER, DEFAULT_OPM_REPOSITORY) {
        Ok(source) => {
            let plan = check_for_update(&source, env!("CARGO_PKG_VERSION"));
            app.set_status(
                match plan.status {
                    opm_core::audit::AuditStatus::UpdateAvailable => PanelTone::Success,
                    opm_core::audit::AuditStatus::CheckFailed => PanelTone::Warning,
                    _ => PanelTone::Info,
                },
                match plan.status {
                    opm_core::audit::AuditStatus::UpdateAvailable => {
                        "Update available! Press 'u' to confirm and install.".to_string()
                    }
                    opm_core::audit::AuditStatus::UpToDate => "OPM is up to date.".to_string(),
                    opm_core::audit::AuditStatus::InstalledVersionNewer => {
                        "Installed version is newer than latest release (downgrade blocked)."
                            .to_string()
                    }
                    opm_core::audit::AuditStatus::CheckFailed => plan
                        .error
                        .clone()
                        .unwrap_or_else(|| "Update check failed.".to_string()),
                },
            );
            if plan.status == opm_core::audit::AuditStatus::CheckFailed {
                audio::network_unavailable();
            } else {
                audio::tui_select();
            }
            app.update_plan_cache = Some(plan);
            app.scroll = 0;
        }
        Err(e) => {
            app.set_status(PanelTone::Error, e);
            audio::failure();
        }
    }
}

/// Resolve default user configuration path (`~/.config/OPM/config.toml`).
pub fn default_config_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("OPM")
            .join("config.toml")
    } else {
        PathBuf::from("opm-config.toml")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_navigation_and_control_keys() {
        assert_eq!(decode_key(b"\x1b[A"), Key::Up);
        assert_eq!(decode_key(b"\x1b[B"), Key::Down);
        assert_eq!(decode_key(b"\x1b[C"), Key::Right);
        assert_eq!(decode_key(b"\x1b[D"), Key::Left);
        assert_eq!(decode_key(b"\x1b[5~"), Key::PageUp);
        assert_eq!(decode_key(b"\x1b[6~"), Key::PageDown);
        assert_eq!(decode_key(b"\x1b"), Key::Esc);
        assert_eq!(decode_key(b"\r"), Key::Enter);
        assert_eq!(decode_key(b"\x03"), Key::CtrlC);
        assert_eq!(decode_key(b"q"), Key::Char('q'));
    }

    #[test]
    fn decode_keys_preserves_rapid_coalesced_arrow_sequences() {
        assert_eq!(
            decode_keys(b"\x1b[B\x1b[B\x1b[A\x1b[C\x1b[D"),
            vec![Key::Down, Key::Down, Key::Up, Key::Right, Key::Left]
        );
        assert_eq!(
            decode_keys(b"jjk\x03"),
            vec![Key::Char('j'), Key::Char('j'), Key::Char('k'), Key::CtrlC]
        );
        assert_eq!(
            decode_keys(b"\x1b[5~\x1b[6~"),
            vec![Key::PageUp, Key::PageDown]
        );
        assert_eq!(decode_keys(b"\x1b"), vec![Key::Esc]);
    }

    #[test]
    fn navigation_and_config_roundtrip_preserve_validation() {
        let mut app = TuiApp::new(
            OpmConfig::default(),
            std::env::temp_dir().join("opm-tui-test-config.toml"),
            std::env::temp_dir().join("opm-tui-test-root"),
            true,
            TerminalCaps::plain(62),
        );
        app.move_selection(1);
        assert_eq!(app.selected, 1);
        app.move_selection(-5);
        assert_eq!(app.selected, 0);

        app.navigate_to(Screen::Config);
        app.apply_config_change(5, 1); // volume 100 -> 110
        assert_eq!(app.config.audio.master_volume, 110);
        assert!(app.config_dirty);
        app.apply_config_change(8, 1); // theme console -> minimal
        assert_eq!(app.config.ui.theme, "minimal");

        // Serialized TOML must parse and validate cleanly!
        let toml = serialize_config(&app.config).unwrap();
        let parsed = OpmConfig::parse(&toml).unwrap();
        assert_eq!(parsed.audio.master_volume, 110);
        assert_eq!(parsed.ui.theme, "minimal");
    }

    #[test]
    fn no_audio_override_prevents_enabling_audio_in_tui() {
        let cfg = OpmConfig::default();
        assert!(!audio_effectively_on(&cfg, true));
        assert!(audio_effectively_on(&cfg, false));
    }

    #[test]
    fn dashboard_renders_plain_and_narrow_without_ansi() {
        let app = TuiApp::new(
            OpmConfig::default(),
            PathBuf::from("/tmp/config.toml"),
            PathBuf::from("/tmp/root"),
            true,
            TerminalCaps::plain(44),
        );
        let frame = app.render(44, 24);
        assert!(frame.contains("OPM v"));
        assert!(frame.contains("DASHBOARD"));
        assert!(frame.contains("Packages"));
        assert!(frame.contains("System (opm sys)"));
        assert!(frame.contains("Explore Repo"));
        assert!(frame.contains("Configuration"));
        assert!(frame.contains("Self-Update"));
    }

    #[test]
    fn save_config_preserves_existing_file_on_invalid_state() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("opm-tui-cfg-{unique}.toml"));
        fs::write(&path, "format_version = 1\n").unwrap();

        let mut app = TuiApp::new(
            OpmConfig::default(),
            path.clone(),
            std::env::temp_dir().join("opm-tui-unused"),
            true,
            TerminalCaps::plain(62),
        );
        app.config.sys.backend = "nonexistent-backend".into();
        assert!(app.save_config().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "format_version = 1\n");

        let _ = fs::remove_file(&path);
    }
}
