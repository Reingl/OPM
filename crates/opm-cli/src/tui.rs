//! OPM 0.1.3 full interactive Terminal User Interface (TUI).
//!
//! Architecture:
//! - Zero external TUI crate dependencies: pure Rust ANSI alternate-screen + Unix `stty` raw mode.
//! - Reuses existing `opm-core` (`package_manager`, `sys_pm`, `repo_analysis`, `self_update`),
//!   `opm-config`, `icons`, `terminal`, `startup`, and `audio` modules directly — no duplication.
//! - Guaranteed terminal restoration via RAII `TuiGuard` on exit, error, Ctrl+C, or panic.

use crate::audio;
use crate::icons::Icon;
use crate::startup::{self, BootStage};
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
    Repositories,
    System,
    Explore,
    Diagnostics,
    Config,
    Update,
    Help,
}

/// Active tab inside the Packages screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageTab {
    Installed,
    Available,
}

/// Active tab inside GitHub repository detail inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoDetailTab {
    Overview,
    Readme,
    Release,
    Source,
}

/// Decoded SGR mouse event (`\x1b[<btn;col;rowM/m`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: u16,
    pub col: u16,
    pub row: u16,
    pub press: bool,
}

/// Decoded terminal keypress or mouse event.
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
    Mouse(MouseEvent),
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

/// RAII guard that enters alternate screen + raw TTY mode (+ optional SGR mouse)
/// and ALWAYS restores cleanly on drop.
struct TuiGuard {
    active: bool,
    mouse_enabled: bool,
    #[cfg(unix)]
    saved_stty: Option<String>,
}

impl TuiGuard {
    fn enter(mouse_support: bool) -> io::Result<Self> {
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
        if mouse_support {
            write!(stdout, "\x1b[?1000h\x1b[?1006h")?;
        }
        stdout.flush()?;

        Ok(Self {
            active: true,
            mouse_enabled: mouse_support,
            #[cfg(unix)]
            saved_stty,
        })
    }

    fn set_mouse(&mut self, enable: bool) {
        if !self.active || self.mouse_enabled == enable {
            return;
        }
        let mut stdout = io::stdout().lock();
        if enable {
            let _ = write!(stdout, "\x1b[?1000h\x1b[?1006h");
        } else {
            let _ = write!(stdout, "\x1b[?1006l\x1b[?1000l");
        }
        let _ = stdout.flush();
        self.mouse_enabled = enable;
    }

    /// Temporarily yield the terminal to a normal command (e.g. `pkg install` or prompt).
    fn suspend(&mut self) {
        if !self.active {
            return;
        }
        let mut stdout = io::stdout().lock();
        if self.mouse_enabled {
            let _ = write!(stdout, "\x1b[?1006l\x1b[?1000l");
        }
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
        if self.mouse_enabled {
            write!(stdout, "\x1b[?1000h\x1b[?1006h")?;
        }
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
            if self.mouse_enabled {
                let _ = write!(stdout, "\x1b[?1006l\x1b[?1000l");
            }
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
    InstallFromConfiguredRepo(String),
    InstallGitHubPrebuilt(String),
    RemoveRepoSource(String),
    CleanStaleCache,
    RunRepairs,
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
    GithubSearch,
    GithubRefine,
    PackageFilter,
    InstallOpmRepo,
    AddRepoSource,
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
    pub repo_packages: Vec<opm_core::repository::IndexSearchHit>,
    pub package_tab: PackageTab,
    pub package_filter: String,

    pub detail_lines: Vec<String>,
    pub detail_title: Option<String>,
    pub update_plan_cache: Option<opm_core::self_update::UpdatePlan>,

    pub github_filter: opm_core::github_search::SearchFilter,
    pub github_results: Vec<opm_core::github_search::RankedRepository>,
    pub last_repo_snapshot: Option<opm_core::repo_analysis::RepositorySnapshot>,
    pub last_repo_analysis: Option<opm_core::repo_analysis::RepositoryAnalysis>,
    pub repo_detail_tab: RepoDetailTab,

    pub sys_info_cache: Option<opm_core::sysinfo::SystemInfo>,
    pub doctor_cache: Option<opm_core::diagnostics::DoctorReport>,
    pub last_body_start_row: usize,
    pub last_item_rows: Vec<(usize, usize)>, // (screen_row_1based, item_index)

    pub caps: TerminalCaps,

    confirm: Option<ConfirmDialog>,
    input: Option<InputDialog>,
    no_audio_override: bool,
    audio_dirty: bool,
}

const DASHBOARD_ITEMS: &[(&str, &str, Icon)] = &[
    (
        "Packages",
        "Installed & repo explorer, search, install, verify, remove",
        Icon::Package,
    ),
    (
        "Repositories",
        "Browse, sync, verify, and manage opm-index.toml sources",
        Icon::Repository,
    ),
    (
        "Explore GitHub",
        "Search, refine, README/release/source browser & security",
        Icon::Search,
    ),
    (
        "System (opm sys)",
        "Native system package manager operations",
        Icon::SystemPackage,
    ),
    (
        "Diagnostics",
        "Doctor, SHA-256 audit, cache cleanup, repair & sysinfo",
        Icon::Verify,
    ),
    (
        "Settings",
        "Intro, audio, themes, motion, mouse & backend preferences",
        Icon::Settings,
    ),
    (
        "Self-Update",
        "Check OPM updates, changelog, and checksum previews",
        Icon::Update,
    ),
    (
        "IDE Studio",
        "Code editor, explorer, terminal, build, Git & diagnostics",
        Icon::Terminal,
    ),
    (
        "Help",
        "Keyboard, mouse controls, and visual color guide",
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

const CONFIG_ITEM_COUNT: usize = 20;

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
        let data_dir = opm_core::paths::data_dir();
        let repo_packages = opm_core::repository::search_indexes(
            &data_dir,
            &config.repositories.sources,
            "",
            opm_core::host_os(),
            opm_core::host_architecture(),
        );
        let backend_label = detect_backend(&sys_env, &config.sys)
            .map(|b| b.kind.display_name())
            .unwrap_or_else(|e| format!("unavailable ({})", e.kind.label()));
        let sys_info_cache = Some(opm_core::sysinfo::SystemInfo::collect(
            env!("CARGO_PKG_VERSION"),
            installed_packages.len(),
            config.repositories.sources.len(),
            &backend_label,
        ));
        Self {
            screen: Screen::Dashboard,
            selected: 0,
            scroll: 0,
            status_message: "Ready. Arrows/j/k or mouse to navigate, Enter to select, ? for help."
                .into(),
            status_tone: PanelTone::Info,
            should_quit: false,
            config,
            config_path,
            config_dirty: false,
            root,
            sys_env,
            installed_packages,
            repo_packages,
            package_tab: PackageTab::Installed,
            package_filter: String::new(),
            detail_lines: Vec::new(),
            detail_title: None,
            update_plan_cache: None,
            github_filter: opm_core::github_search::SearchFilter::default(),
            github_results: Vec::new(),
            last_repo_snapshot: None,
            last_repo_analysis: None,
            repo_detail_tab: RepoDetailTab::Overview,
            sys_info_cache,
            doctor_cache: None,
            last_body_start_row: 3,
            last_item_rows: Vec::new(),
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
        let data_dir = opm_core::paths::data_dir();
        self.repo_packages = opm_core::repository::search_indexes(
            &data_dir,
            &self.config.repositories.sources,
            "",
            opm_core::host_os(),
            opm_core::host_architecture(),
        );
    }

    pub fn filtered_installed_packages(
        &self,
    ) -> Vec<&opm_core::package_manager::InstalledPackageRecord> {
        let q = self.package_filter.trim().to_ascii_lowercase();
        self.installed_packages
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_ascii_lowercase().contains(&q)
                    || p.source.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn filtered_repo_packages(&self) -> Vec<&opm_core::repository::IndexSearchHit> {
        let q = self.package_filter.trim().to_ascii_lowercase();
        self.repo_packages
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_ascii_lowercase().contains(&q)
                    || p.description
                        .as_deref()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .collect()
    }

    pub fn refresh_diagnostics(&mut self) {
        let exe = std::env::current_exe().ok();
        let data_dir = opm_core::paths::data_dir();
        let env_audio_dir = std::env::var("OPM_AUDIO_DIR").ok();
        let cwd = std::env::current_dir().ok();
        self.doctor_cache = Some(opm_core::diagnostics::run_doctor(
            &opm_core::diagnostics::DoctorContext {
                opm_version: env!("CARGO_PKG_VERSION"),
                executable: exe.as_deref(),
                config: &self.config,
                config_path: Some(&self.config_path),
                install_root: &self.root,
                data_dir: &data_dir,
                env_audio_dir: env_audio_dir.as_deref(),
                cwd: cwd.as_deref(),
            },
        ));
        let backend_label = detect_backend(&self.sys_env, &self.config.sys)
            .map(|b| b.kind.display_name())
            .unwrap_or_else(|e| format!("unavailable ({})", e.kind.label()));
        self.sys_info_cache = Some(opm_core::sysinfo::SystemInfo::collect(
            env!("CARGO_PKG_VERSION"),
            self.installed_packages.len(),
            self.config.repositories.sources.len(),
            &backend_label,
        ));
    }

    pub fn current_item_count(&self) -> usize {
        match self.screen {
            Screen::Dashboard => DASHBOARD_ITEMS.len(),
            Screen::Packages => match self.package_tab {
                PackageTab::Installed => self.filtered_installed_packages().len() + 1,
                PackageTab::Available => self.filtered_repo_packages().len(),
            },
            Screen::Repositories => self.config.repositories.sources.len(),
            Screen::System => SYS_ITEMS.len(),
            Screen::Explore => {
                if self.last_repo_analysis.is_some() {
                    0
                } else {
                    self.github_results.len()
                }
            }
            Screen::Config => CONFIG_ITEM_COUNT,
            Screen::Diagnostics | Screen::Update | Screen::Help => 0,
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
            6 => self.config.tui.intro_enabled = !self.config.tui.intro_enabled,
            7 => self.config.tui.intro_animation = !self.config.tui.intro_animation,
            8 => self.config.tui.intro_sound = !self.config.tui.intro_sound,
            9 => self.config.tui.mouse_support = !self.config.tui.mouse_support,
            10 => self.config.ui.animation = !self.config.ui.animation,
            11 => self.config.ui.reduced_motion = !self.config.ui.reduced_motion,
            12 => {
                self.config.ui.theme = cycle_choice(
                    &["console", "abyss", "phosphor", "minimal", "mono"],
                    &self.config.ui.theme,
                    delta,
                );
            }
            13 => {
                self.config.ui.progress_style = cycle_choice(
                    &["bar", "blocks", "compact"],
                    &self.config.ui.progress_style,
                    delta,
                );
            }
            14 => {
                self.config.ui.unicode =
                    cycle_choice(&["auto", "always", "never"], &self.config.ui.unicode, delta);
            }
            15 => {
                self.config.interface.personality = cycle_choice(
                    &["auto", "termux", "apt", "pacman", "dnf", "apk", "custom"],
                    &self.config.interface.personality,
                    delta,
                );
            }
            16 => self.config.install.confirm_warnings = !self.config.install.confirm_warnings,
            17 => self.config.install.allow_source_build = !self.config.install.allow_source_build,
            18 => {
                self.config.sys.backend = cycle_choice(
                    &["auto", "pkg", "apt", "pacman", "dnf", "apk"],
                    &self.config.sys.backend,
                    delta,
                );
            }
            19 => {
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

    fn render(&mut self, cols: usize, rows: usize) -> String {
        let mut out = String::with_capacity(6144);
        let max_w = cols.saturating_sub(2).max(28);
        let sep_char = if self.caps.unicode { "━" } else { "=" };
        let thin_sep = if self.caps.unicode { "─" } else { "-" };

        out.push_str("\x1b[H\x1b[2J");

        // Atmospheric console header bar (PS1–4 inspired)
        let section_name = match self.screen {
            Screen::Dashboard => "DASHBOARD",
            Screen::Packages => "PACKAGE EXPLORER",
            Screen::Repositories => "REPOSITORIES",
            Screen::System => "SYSTEM (opm sys)",
            Screen::Explore => "GITHUB EXPLORER",
            Screen::Diagnostics => "DIAGNOSTICS & INFO",
            Screen::Config => "SETTINGS",
            Screen::Update => "SELF-UPDATE",
            Screen::Help => "HELP",
        };
        let audio_badge = if audio_effectively_on(&self.config, self.no_audio_override) {
            format!("{} ON", Icon::Audio.compact(self.caps.unicode))
        } else {
            format!("{} OFF", Icon::AudioMuted.compact(self.caps.unicode))
        };
        let theme_badge = self.config.ui.theme.to_ascii_uppercase();
        let brand = Icon::Brand.glyph(self.caps.unicode);
        let header_left = format!(
            "{} {} v{} // {}",
            self.caps.accent_text(brand),
            self.caps.bold_text("OPM"),
            env!("CARGO_PKG_VERSION"),
            self.caps.cyan(section_name)
        );
        let header_line = if cols >= 58 {
            format!(
                "{header_left}   {}  {}",
                self.caps.dim_text(&format!("[{theme_badge}]")),
                self.caps.dim_text(&audio_badge)
            )
        } else {
            format!("{header_left}  {}", self.caps.dim_text(&audio_badge))
        };
        out.push_str(&truncate_ansi_safe(&header_line, max_w));
        out.push_str("\r\n");
        out.push_str(&self.caps.border_text(&sep_char.repeat(max_w.min(cols))));
        out.push_str("\r\n");

        // Available body lines (leave 2 rows for footer rule + status/hints)
        let body_rows = rows.saturating_sub(5).max(4);
        let mut lines: Vec<(String, Option<usize>)> = Vec::new();

        if let Some(title) = &self.detail_title {
            lines.push((
                self.caps.cyan(&format!(
                    "{} {title}",
                    Icon::Info.compact(self.caps.unicode)
                )),
                None,
            ));
            lines.push((self.caps.border_text(&thin_sep.repeat(max_w.min(62))), None));
            for line in &self.detail_lines {
                lines.push((line.clone(), None));
            }
        } else {
            match self.screen {
                Screen::Dashboard => self.render_dashboard(&mut lines, max_w),
                Screen::Packages => self.render_packages(&mut lines, max_w),
                Screen::Repositories => self.render_repositories(&mut lines),
                Screen::System => self.render_system(&mut lines),
                Screen::Explore => self.render_explore(&mut lines, max_w),
                Screen::Diagnostics => self.render_diagnostics(&mut lines, max_w),
                Screen::Config => self.render_config(&mut lines),
                Screen::Update => self.render_update(&mut lines),
                Screen::Help => self.render_help(&mut lines),
            }
        }

        let max_scroll = lines.len().saturating_sub(body_rows);
        let scroll = self.scroll.min(max_scroll);
        self.last_body_start_row = 3;
        self.last_item_rows.clear();
        for (offset, (line, item_idx)) in lines.iter().skip(scroll).take(body_rows).enumerate() {
            if let Some(idx) = item_idx {
                self.last_item_rows.push((3 + offset, *idx));
            }
            out.push_str("  ");
            out.push_str(&truncate_ansi_safe(line, max_w.saturating_sub(2)));
            out.push_str("\r\n");
        }

        // Fill unused body lines to push footer to bottom cleanly.
        let printed = lines.len().saturating_sub(scroll).min(body_rows);
        for _ in printed..body_rows {
            out.push_str("\r\n");
        }

        // Footer
        out.push_str(&self.caps.border_text(&thin_sep.repeat(max_w.min(cols))));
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
        out.push_str(&truncate_ansi_safe(&status_styled, max_w.saturating_sub(2)));
        out.push_str("\r\n");

        let hints = match (&self.screen, self.detail_title.is_some()) {
            (_, true) => "j/k or wheel: scroll   Esc/b: back   q: dashboard",
            (Screen::Dashboard, false) => "j/k/click: move   Enter: open   ?: help   q: exit",
            (Screen::Packages, false) => {
                "Tab: inst/repo   /: filter   Enter: open/install   v: verify   d: rm   r: refresh"
            }
            (Screen::Repositories, false) => {
                "s: sync   v: verify   a: add   d: remove   Enter: browse   Esc: back"
            }
            (Screen::System, false) => "j/k/click: move   Enter: run   Esc: back",
            (Screen::Explore, false) => {
                "/: search   f: refine   1-4: tabs   i: install   o: open URL   Esc: back"
            }
            (Screen::Diagnostics, false) => {
                "a: audit   c: clean   r: repair   i: sysinfo   b: backups   f: refresh"
            }
            (Screen::Config, false) => "j/k: move   Space/h/l: change   s: save   Esc: back",
            (Screen::Update, false) => "r/Enter: check   u: install update   Esc: back",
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

    fn render_dashboard(&self, lines: &mut Vec<(String, Option<usize>)>, max_w: usize) {
        let sep = if self.caps.unicode { "─" } else { "-" };
        let backend_summary = match detect_backend(&self.sys_env, &self.config.sys) {
            Ok(b) => b.kind.display_name(),
            Err(e) => format!("unavailable ({})", e.kind.label()),
        };

        // Compact live system readout (real values from SystemInfo, zero fake stats)
        if let Some(info) = &self.sys_info_cache {
            let mem = info.memory.as_deref().unwrap_or("n/a");
            let kernel = info.kernel.as_deref().unwrap_or("n/a");
            lines.push((
                format!(
                    "{}  {}  {}  {}",
                    self.caps.cyan("HOST"),
                    self.caps.bold_text(&info.os_pretty),
                    self.caps.dim_text(&info.arch),
                    self.caps.dim_text(kernel)
                ),
                None,
            ));
            lines.push((
                format!(
                    "{}  {} installed  {}  {} repo(s)  {}  mem {}",
                    self.caps.cyan("OPM "),
                    self.caps
                        .bold_text(&self.installed_packages.len().to_string()),
                    self.caps.dim_text("|"),
                    self.config.repositories.sources.len(),
                    self.caps.dim_text("|"),
                    mem
                ),
                None,
            ));
        }
        lines.push((
            format!(
                "{}  {}  {}  {}",
                self.caps.cyan("SYS "),
                backend_summary,
                self.caps.dim_text("|"),
                self.caps.dim_text(&self.root.display().to_string())
            ),
            None,
        ));
        lines.push((self.caps.border_text(&sep.repeat(max_w.min(64))), None));
        lines.push((self.caps.bold_text("CONSOLE MENU"), None));

        for (i, (title, desc, icon)) in DASHBOARD_ITEMS.iter().enumerate() {
            let active = i == self.selected;
            let cursor = if active {
                self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
            } else {
                " ".into()
            };
            let g = icon.compact(self.caps.unicode);
            let text = if max_w >= 54 {
                if active {
                    format!(
                        "{cursor} {} {:<18} {}",
                        self.caps.cyan(g),
                        self.caps.bold_text(title),
                        self.caps.dim_text(desc)
                    )
                } else {
                    format!(
                        "{cursor} {} {:<18} {}",
                        self.caps.dim_text(g),
                        title,
                        self.caps.dim_text(desc)
                    )
                }
            } else if active {
                format!(
                    "{cursor} {} {}",
                    self.caps.cyan(g),
                    self.caps.bold_text(title)
                )
            } else {
                format!("{cursor} {} {title}", self.caps.dim_text(g))
            };
            lines.push((text, Some(i)));
        }
    }

    fn render_packages(&self, lines: &mut Vec<(String, Option<usize>)>, max_w: usize) {
        let sep = if self.caps.unicode { "─" } else { "-" };
        let inst_tab = if self.package_tab == PackageTab::Installed {
            self.caps
                .cyan(&format!("[Installed ({})]", self.installed_packages.len()))
        } else {
            self.caps
                .dim_text(&format!(" Installed ({}) ", self.installed_packages.len()))
        };
        let repo_tab = if self.package_tab == PackageTab::Available {
            self.caps
                .cyan(&format!("[Available Repo ({})]", self.repo_packages.len()))
        } else {
            self.caps
                .dim_text(&format!(" Available Repo ({}) ", self.repo_packages.len()))
        };
        lines.push((format!("{inst_tab}   {repo_tab}"), None));
        let filter_display = if self.package_filter.is_empty() {
            self.caps.dim_text("Filter: (none)  [press / to filter]")
        } else {
            self.caps.warn_text(&format!(
                "Filter: '{}'  [press / to edit]",
                self.package_filter
            ))
        };
        lines.push((filter_display, None));
        lines.push((self.caps.border_text(&sep.repeat(max_w.min(64))), None));

        match self.package_tab {
            PackageTab::Installed => {
                let items = self.filtered_installed_packages();
                if items.is_empty() {
                    lines.push((
                        self.caps
                            .dim_text("No matching installed OPM packages in this root."),
                        None,
                    ));
                } else {
                    for (i, pkg) in items.iter().enumerate() {
                        let active = i == self.selected;
                        let cursor = if active {
                            self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
                        } else {
                            " ".into()
                        };
                        let label = format!("{} v{}  ({})", pkg.name, pkg.version, pkg.source);
                        let line = if active {
                            format!("{cursor} {}", self.caps.bold_text(&label))
                        } else {
                            format!("{cursor} {label}")
                        };
                        lines.push((line, Some(i)));
                    }
                }
                lines.push((String::new(), None));
                let install_idx = items.len();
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
                lines.push((
                    format!(
                        "{cursor} {}",
                        if active {
                            self.caps.ok_text(&label)
                        } else {
                            label
                        }
                    ),
                    Some(install_idx),
                ));
            }
            PackageTab::Available => {
                let items = self.filtered_repo_packages();
                if items.is_empty() {
                    lines.push((
                        self.caps.dim_text(
                            "No cached repository packages match. Sync in Repositories screen.",
                        ),
                        None,
                    ));
                } else {
                    for (i, hit) in items.iter().enumerate() {
                        let active = i == self.selected;
                        let cursor = if active {
                            self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
                        } else {
                            " ".into()
                        };
                        let compat = if hit.compatible {
                            self.caps.ok_text("[OK]")
                        } else {
                            self.caps.warn_text("[NO ARTIFACT]")
                        };
                        let label = format!(
                            "{} {}  {}  ({})",
                            hit.name, hit.latest_version, compat, hit.repo_name
                        );
                        lines.push((
                            format!(
                                "{cursor} {}",
                                if active {
                                    self.caps.bold_text(&label)
                                } else {
                                    label
                                }
                            ),
                            Some(i),
                        ));
                    }
                }
            }
        }
    }

    fn render_repositories(&self, lines: &mut Vec<(String, Option<usize>)>) {
        let data_dir = opm_core::paths::data_dir();
        if self.config.repositories.sources.is_empty() {
            lines.push((self.caps.bold_text("OPM Binary Repositories"), None));
            lines.push((String::new(), None));
            lines.push((
                self.caps
                    .dim_text("No custom repositories configured (direct GitHub mode active)."),
                None,
            ));
            lines.push((
                "Press 'a' to add a repository source (name|https://.../opm-index.toml).".into(),
                None,
            ));
            return;
        }
        for (i, src) in self.config.repositories.sources.iter().enumerate() {
            let info = opm_core::repository::inspect_cached_index(&data_dir, src);
            let active = i == self.selected;
            let cursor = if active {
                self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
            } else {
                " ".into()
            };
            let status = if let Some(err) = &info.error {
                self.caps.warn_text(&format!("unsynced: {err}"))
            } else if info.stale {
                self.caps
                    .warn_text(&format!("stale ({} pkg)", info.package_count))
            } else {
                self.caps
                    .ok_text(&format!("fresh ({} pkg)", info.package_count))
            };
            let label = format!(
                "{} [prio={} {}]  {}",
                src.name, src.priority, src.kind, status
            );
            lines.push((
                format!(
                    "{cursor} {}",
                    if active {
                        self.caps.bold_text(&label)
                    } else {
                        label
                    }
                ),
                Some(i),
            ));
            lines.push((format!("    {}", self.caps.dim_text(&src.url)), None));
        }
    }

    fn render_system(&self, lines: &mut Vec<(String, Option<usize>)>) {
        let backend = detect_backend(&self.sys_env, &self.config.sys);
        match backend {
            Ok(ref b) => {
                lines.push((
                    format!(
                        "Backend: {}  (exec: {})",
                        self.caps.cyan(&b.kind.display_name()),
                        b.executable
                    ),
                    None,
                ));
                lines.push((self.caps.dim_text(&b.reason), None));
            }
            Err(ref e) => {
                lines.push((
                    self.caps
                        .warn_text(&format!("Backend unavailable: {}", e.message)),
                    None,
                ));
            }
        }
        lines.push((String::new(), None));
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
                lines.push((format!("{cursor} {}", self.caps.bold_text(&line)), Some(i)));
            } else {
                lines.push((format!("{cursor} {line}"), Some(i)));
            }
        }
    }

    fn render_explore(&self, lines: &mut Vec<(String, Option<usize>)>, max_w: usize) {
        let sep = if self.caps.unicode { "─" } else { "-" };
        if let Some(analysis) = &self.last_repo_analysis {
            let tabs = [
                (RepoDetailTab::Overview, "1:Overview"),
                (RepoDetailTab::Readme, "2:README"),
                (RepoDetailTab::Release, "3:Release"),
                (RepoDetailTab::Source, "4:Source/Deps"),
            ];
            let tab_bar: Vec<String> = tabs
                .iter()
                .map(|(t, label)| {
                    if *t == self.repo_detail_tab {
                        self.caps.cyan(&format!("[{label}]"))
                    } else {
                        self.caps.dim_text(&format!(" {label} "))
                    }
                })
                .collect();
            lines.push((tab_bar.join(" "), None));
            lines.push((self.caps.border_text(&sep.repeat(max_w.min(64))), None));

            match self.repo_detail_tab {
                RepoDetailTab::Overview => {
                    for line in terminal::render_repo_analysis(analysis, &self.caps).lines() {
                        lines.push((line.to_string(), None));
                    }
                }
                RepoDetailTab::Readme => {
                    if let Some(snap) = &self.last_repo_snapshot {
                        let readme = snap
                            .file_contents
                            .iter()
                            .find(|(k, _)| k.to_ascii_lowercase().starts_with("readme"))
                            .map(|(_, v)| v.as_str());
                        if let Some(text) = readme {
                            for l in text.lines().take(200) {
                                lines.push((l.to_string(), None));
                            }
                        } else {
                            lines.push((
                                self.caps
                                    .dim_text("README unavailable for this repository."),
                                None,
                            ));
                        }
                    } else {
                        lines.push((self.caps.dim_text("No snapshot loaded."), None));
                    }
                }
                RepoDetailTab::Release => {
                    if let Some(snap) = &self.last_repo_snapshot {
                        if let opm_core::repo_analysis::InspectionData::Available(Some(rel)) =
                            &snap.latest_release
                        {
                            lines.push((
                                self.caps
                                    .bold_text(&format!("Latest release: {}", rel.release.version)),
                                None,
                            ));
                            if let Some(title) = &rel.release.title {
                                lines.push((format!("Title: {title}"), None));
                            }
                            if let Some(date) = &rel.release.published_at {
                                lines.push((format!("Published: {date}"), None));
                            }
                            lines.push((String::new(), None));
                            lines.push((
                                self.caps.cyan(&format!("Assets ({}):", rel.assets.len())),
                                None,
                            ));
                            for a in &rel.assets {
                                lines.push((
                                    format!(
                                        "  - {}  ({})  {}",
                                        a.name,
                                        opm_core::self_update::format_bytes(a.size),
                                        if a.digest.is_some() { "[digest]" } else { "" }
                                    ),
                                    None,
                                ));
                            }
                            if !rel.release.release_notes.trim().is_empty() {
                                lines.push((String::new(), None));
                                lines.push((self.caps.cyan("Release notes:"), None));
                                for l in rel.release.release_notes.lines().take(60) {
                                    lines.push((format!("  {l}"), None));
                                }
                            }
                        } else {
                            lines.push((
                                self.caps.dim_text("No published GitHub release found."),
                                None,
                            ));
                        }
                    }
                }
                RepoDetailTab::Source => {
                    if let Some(snap) = &self.last_repo_snapshot {
                        lines.push((
                            self.caps.bold_text(&format!(
                                "Repository: {}/{}",
                                snap.metadata.owner, snap.metadata.name
                            )),
                            None,
                        ));
                        lines.push((
                            format!(
                                "Primary language: {}",
                                snap.metadata.primary_language.as_deref().unwrap_or("n/a")
                            ),
                            None,
                        ));
                        if !analysis.dependencies.is_empty() {
                            lines.push((String::new(), None));
                            lines.push((
                                self.caps.cyan(&format!(
                                    "Dependencies ({}):",
                                    analysis.dependencies.len()
                                )),
                                None,
                            ));
                            for d in analysis.dependencies.iter().take(40) {
                                let req = d.requirement.as_deref().unwrap_or("*");
                                lines.push((
                                    format!("  - [{}] {} ({req})", d.ecosystem, d.name),
                                    None,
                                ));
                            }
                        }
                        let files: Option<&[opm_core::repo_analysis::RepoFileEntry]> =
                            match &snap.tree {
                                opm_core::repo_analysis::InspectionData::Available(f) => Some(f),
                                opm_core::repo_analysis::InspectionData::Partial {
                                    data, ..
                                } => Some(data),
                                _ => None,
                            };
                        if let Some(files) = files {
                            lines.push((String::new(), None));
                            lines.push((
                                self.caps
                                    .cyan(&format!("Repository files ({}):", files.len())),
                                None,
                            ));
                            for f in files.iter().take(60) {
                                lines.push((format!("  - {}", f.path), None));
                            }
                        }
                        if let Some(manifest) = snap.file_contents.get("opm.toml") {
                            lines.push((String::new(), None));
                            lines.push((self.caps.cyan("opm.toml:"), None));
                            for l in manifest.lines().take(80) {
                                lines.push((format!("  {l}"), None));
                            }
                        }
                    }
                }
            }
            return;
        }

        if !self.github_results.is_empty() {
            lines.push((
                self.caps.cyan(&format!(
                    "Search results for '{}' ({} match(es)) — Enter: inspect, f: refine, /: new search",
                    self.github_filter.to_github_query(),
                    self.github_results.len()
                )),
                None,
            ));
            lines.push((self.caps.border_text(&sep.repeat(max_w.min(64))), None));
            for (i, r) in self.github_results.iter().enumerate() {
                let active = i == self.selected;
                let cursor = if active {
                    self.caps.accent_text(Icon::Nav.glyph(self.caps.unicode))
                } else {
                    " ".into()
                };
                let badge = if r.has_compatible_asset {
                    self.caps.ok_text("[BIN]")
                } else if r.installable {
                    self.caps.cyan("[INST]")
                } else {
                    self.caps.dim_text("[INFO]")
                };
                let label = format!(
                    "{}  {badge}  {}  *{}  {}",
                    r.full_name,
                    r.kind.label(),
                    r.stars,
                    r.language.as_deref().unwrap_or("")
                );
                lines.push((
                    format!(
                        "{cursor} {}",
                        if active {
                            self.caps.bold_text(&label)
                        } else {
                            label
                        }
                    ),
                    Some(i),
                ));
            }
            return;
        }

        lines.push((self.caps.bold_text("GitHub Repository Explorer"), None));
        lines.push((String::new(), None));
        lines.push((
            "Press '/' to search GitHub using natural language.".into(),
            None,
        ));
        lines.push((
            "Press 'o' to directly inspect OWNER/REPOSITORY or URL.".into(),
            None,
        ));
        lines.push((
            self.caps.dim_text(
                "Tip: after searching, press 'f' to refine filters (e.g. 'in rust with releases').",
            ),
            None,
        ));
    }

    fn render_diagnostics(&self, lines: &mut Vec<(String, Option<usize>)>, max_w: usize) {
        let sep = if self.caps.unicode { "─" } else { "-" };
        lines.push((
            self.caps.cyan(
                "a: audit   c: clean cache   r: repair   i: sysinfo   b: backups   f: refresh",
            ),
            None,
        ));
        lines.push((self.caps.border_text(&sep.repeat(max_w.min(64))), None));

        if let Some(report) = &self.doctor_cache {
            for check in &report.checks {
                let badge = match check.status {
                    opm_core::diagnostics::CheckStatus::Ok => self.caps.ok_text("[OK]  "),
                    opm_core::diagnostics::CheckStatus::Warning => self.caps.warn_text("[WARN]"),
                    opm_core::diagnostics::CheckStatus::Error => self.caps.err_text("[FAIL]"),
                };
                lines.push((
                    format!("{badge} {:<17} {}", check.name, check.summary),
                    None,
                ));
                for d in &check.details {
                    lines.push((format!("         {}", self.caps.dim_text(d)), None));
                }
            }
            lines.push((String::new(), None));
            lines.push((
                format!(
                    "Summary: {} warning(s), {} error(s).",
                    report.warning_count(),
                    report.error_count()
                ),
                None,
            ));
        } else {
            lines.push((
                self.caps.dim_text("Press 'f' to run live diagnostics."),
                None,
            ));
        }
    }

    fn render_config(&self, lines: &mut Vec<(String, Option<usize>)>) {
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
            (
                "Intro enabled".into(),
                on_off(self.config.tui.intro_enabled),
            ),
            (
                "Intro animation".into(),
                on_off(self.config.tui.intro_animation),
            ),
            ("Intro sound".into(), on_off(self.config.tui.intro_sound)),
            (
                "Mouse support".into(),
                on_off(self.config.tui.mouse_support),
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
                "Personality".into(),
                self.config.interface.personality.clone(),
            ),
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
        lines.push((
            format!("Config: {}  {dirty_label}", self.config_path.display()),
            None,
        ));
        lines.push((String::new(), None));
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
            lines.push((format!("{cursor} {:<20} {styled_val}", label), Some(i)));
        }
        lines.push((String::new(), None));
        if self.no_audio_override {
            lines.push((
                self.caps
                    .warn_text("--no-audio was passed on the command line (overrides config)."),
                None,
            ));
        }
    }

    fn render_update(&self, lines: &mut Vec<(String, Option<usize>)>) {
        if let Some(plan) = &self.update_plan_cache {
            for line in terminal::render_update_preview(plan, &self.caps).lines() {
                lines.push((line.to_string(), None));
            }
        } else {
            lines.push((self.caps.bold_text("OPM Self-Update Preview"), None));
            lines.push((String::new(), None));
            lines.push((
                format!("Installed version: v{}", env!("CARGO_PKG_VERSION")),
                None,
            ));
            lines.push((
                "Press Enter or 'r' to check GitHub for updates.".into(),
                None,
            ));
            lines.push((
                self.caps
                    .dim_text("No binary is downloaded or replaced without explicit confirmation."),
                None,
            ));
        }
    }

    fn render_help(&self, lines: &mut Vec<(String, Option<usize>)>) {
        lines.push((self.caps.bold_text("KEYBOARD & MOUSE"), None));
        lines.push((
            "  Up/Down or j/k       Move selection / scroll".into(),
            None,
        ));
        lines.push(("  Mouse wheel          Scroll list or view".into(), None));
        lines.push(("  Mouse click          Select / open item".into(), None));
        lines.push(("  Tab                  Switch Packages tabs".into(), None));
        lines.push((
            "  1-4                  Switch GitHub detail tabs".into(),
            None,
        ));
        lines.push((
            "  Enter / Right / l    Select / open / activate".into(),
            None,
        ));
        lines.push(("  Esc / Left / h / b   Go back".into(), None));
        lines.push(("  PgUp / PgDn          Scroll long panels".into(), None));
        lines.push(("  /                    Search / filter prompt".into(), None));
        lines.push(("  ?                    Open this help screen".into(), None));
        lines.push((
            "  q / Ctrl+C           Quit / back to dashboard".into(),
            None,
        ));
        lines.push((String::new(), None));
        lines.push((self.caps.bold_text("THEMES"), None));
        lines.push(("  console, abyss, phosphor, minimal, mono".into(), None));
        lines.push((String::new(), None));
        lines.push((self.caps.bold_text("COLOR SEMANTICS"), None));
        lines.push((
            format!(
                "  {}  Recovery in progress",
                self.caps.blue_recovery("Blue")
            ),
            None,
        ));
        lines.push((
            format!("  {}  Recovery failure", self.caps.crimson("Crimson")),
            None,
        ));
        lines.push((
            format!("  {}  Critical error", self.caps.err_text("Light red")),
            None,
        ));
        lines.push((
            format!(
                "  {}  Security warning / confirm",
                self.caps.warn_text("Yellow")
            ),
            None,
        ));
        lines.push((format!("  {}  Success", self.caps.ok_text("Green")), None));
        lines.push((
            format!("  {}  Info / progress", self.caps.cyan("Cyan")),
            None,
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

fn truncate_ansi_safe(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(s.len());
    let mut visible = 0usize;
    let mut saw_ansi = false;
    let mut truncated = false;
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            saw_ansi = true;
            out.push(ch);
            if let Some(bracket) = chars.next() {
                out.push(bracket);
                for c in chars.by_ref() {
                    out.push(c);
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        if visible >= max {
            truncated = true;
            break;
        }
        out.push(ch);
        visible += 1;
    }

    if truncated && saw_ansi {
        out.push_str("\x1b[0m");
    }
    out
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
    out.push_str(&format!("error_sounds = {}\n", config.audio.error_sounds));
    if let Some(dir) = &config.audio.directory {
        out.push_str(&format!("directory = {dir:?}\n"));
    }
    out.push('\n');

    out.push_str("[tui]\n");
    out.push_str(&format!("enabled = {}\n", config.tui.enabled));
    out.push_str(&format!("mouse_support = {}\n", config.tui.mouse_support));
    out.push_str(&format!("intro_enabled = {}\n", config.tui.intro_enabled));
    out.push_str(&format!(
        "intro_animation = {}\n",
        config.tui.intro_animation
    ));
    out.push_str(&format!("intro_sound = {}\n\n", config.tui.intro_sound));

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

    if !config.repositories.sources.is_empty() {
        for src in &config.repositories.sources {
            out.push_str("\n[[repositories.sources]]\n");
            out.push_str(&format!("name = {:?}\n", src.name));
            out.push_str(&format!("url = {:?}\n", src.url));
            if !src.kind.is_empty() {
                out.push_str(&format!("kind = {:?}\n", src.kind));
            }
            out.push_str(&format!("priority = {}\n", src.priority));
            out.push_str(&format!("enabled = {}\n", src.enabled));
            if !src.mirrors.is_empty() {
                let mirrors: Vec<String> = src.mirrors.iter().map(|m| format!("{m:?}")).collect();
                out.push_str(&format!("mirrors = [{}]\n", mirrors.join(", ")));
            }
        }
    }

    if config.dev.default_editor.is_some()
        || config.dev.default_template.is_some()
        || config.dev.build_dir.is_some()
    {
        out.push_str("\n[dev]\n");
        if let Some(v) = &config.dev.default_editor {
            out.push_str(&format!("default_editor = {v:?}\n"));
        }
        if let Some(v) = &config.dev.default_template {
            out.push_str(&format!("default_template = {v:?}\n"));
        }
        if let Some(v) = &config.dev.build_dir {
            out.push_str(&format!("build_dir = {v:?}\n"));
        }
    }

    if config.release.default_repository.is_some()
        || config.release.default_output_dir.is_some()
        || !config.release.include_audio
        || !config.release.require_confirmation
    {
        out.push_str("\n[release]\n");
        if let Some(v) = &config.release.default_repository {
            out.push_str(&format!("default_repository = {v:?}\n"));
        }
        if let Some(v) = &config.release.default_output_dir {
            out.push_str(&format!("default_output_dir = {v:?}\n"));
        }
        out.push_str(&format!(
            "include_audio = {}\n",
            config.release.include_audio
        ));
        out.push_str(&format!(
            "require_confirmation = {}\n",
            config.release.require_confirmation
        ));
    }

    // Preserve [ide] settings across TUI and `opm repo` config writes.
    out.push_str("\n[ide]\n");
    out.push_str(&format!("enabled = {}\n", config.ide.enabled));
    out.push_str(&format!("theme = {:?}\n", config.ide.theme));
    out.push_str(&format!("tab_width = {}\n", config.ide.tab_width));
    out.push_str(&format!("insert_spaces = {}\n", config.ide.insert_spaces));
    out.push_str(&format!(
        "show_line_numbers = {}\n",
        config.ide.show_line_numbers
    ));
    out.push_str(&format!("word_wrap = {}\n", config.ide.word_wrap));
    out.push_str(&format!("auto_indent = {}\n", config.ide.auto_indent));
    out.push_str(&format!(
        "bracket_matching = {}\n",
        config.ide.bracket_matching
    ));
    out.push_str(&format!(
        "auto_save_recovery = {}\n",
        config.ide.auto_save_recovery
    ));
    out.push_str(&format!("max_open_tabs = {}\n", config.ide.max_open_tabs));
    out.push_str(&format!(
        "show_hidden_files = {}\n",
        config.ide.show_hidden_files
    ));
    if !config.ide.recent_projects.is_empty() {
        let items: Vec<String> = config
            .ide
            .recent_projects
            .iter()
            .map(|p| format!("{p:?}"))
            .collect();
        out.push_str(&format!("recent_projects = [{}]\n", items.join(", ")));
    }
    if !config.ide.keybindings.is_empty() {
        out.push_str("\n[ide.keybindings]\n");
        for (k, v) in &config.ide.keybindings {
            out.push_str(&format!("{k:?} = {v:?}\n"));
        }
    }
    for task in &config.ide.tasks {
        out.push_str("\n[[ide.tasks]]\n");
        out.push_str(&format!("name = {:?}\n", task.name));
        out.push_str(&format!("command = {:?}\n", task.command));
        if !task.args.is_empty() {
            let items: Vec<String> = task.args.iter().map(|a| format!("{a:?}")).collect();
            out.push_str(&format!("args = [{}]\n", items.join(", ")));
        }
        if let Some(cwd) = &task.cwd {
            out.push_str(&format!("cwd = {cwd:?}\n"));
        }
        if !task.category.is_empty() {
            out.push_str(&format!("category = {:?}\n", task.category));
        }
    }
    for plugin in &config.ide.plugins {
        out.push_str("\n[[ide.plugins]]\n");
        out.push_str(&format!("name = {:?}\n", plugin.name));
        out.push_str(&format!("executable = {:?}\n", plugin.executable));
        if !plugin.args.is_empty() {
            let items: Vec<String> = plugin.args.iter().map(|a| format!("{a:?}")).collect();
            out.push_str(&format!("args = [{}]\n", items.join(", ")));
        }
        out.push_str(&format!("enabled = {}\n", plugin.enabled));
        if !plugin.description.is_empty() {
            out.push_str(&format!("description = {:?}\n", plugin.description));
        }
        if !plugin.triggers.is_empty() {
            let items: Vec<String> = plugin.triggers.iter().map(|t| format!("{t:?}")).collect();
            out.push_str(&format!("triggers = [{}]\n", items.join(", ")));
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
        } else if rem.starts_with(b"\x1b[<") {
            // SGR mouse event: \x1b[<btn;col;rowM (press) or m (release)
            if let Some(end_off) = rem[3..].iter().position(|b| *b == b'M' || *b == b'm') {
                let press = rem[3 + end_off] == b'M';
                if let Ok(params) = std::str::from_utf8(&rem[3..3 + end_off]) {
                    let mut parts = params.split(';');
                    if let (Some(b), Some(c), Some(r)) = (parts.next(), parts.next(), parts.next())
                    {
                        if let (Ok(button), Ok(col), Ok(row)) =
                            (b.parse::<u16>(), c.parse::<u16>(), r.parse::<u16>())
                        {
                            keys.push(Key::Mouse(MouseEvent {
                                button,
                                col,
                                row,
                                press,
                            }));
                            i += 4 + end_off;
                            continue;
                        }
                    }
                }
            }
            keys.push(Key::Esc);
            i += 1;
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

/// Reject launching the interactive TUI when disabled in configuration.
pub fn ensure_tui_enabled(config: &OpmConfig) -> Result<()> {
    if !config.tui.enabled {
        anyhow::bail!(
            "OPM TUI is disabled in configuration ([tui] enabled = false). Enable it to launch the interactive interface."
        );
    }
    Ok(())
}

/// Launch the full interactive OPM TUI.
pub fn run_tui(
    config: OpmConfig,
    config_path: PathBuf,
    root: PathBuf,
    no_audio_override: bool,
) -> Result<()> {
    ensure_tui_enabled(&config)?;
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

    let mut guard = TuiGuard::enter(config.tui.mouse_support)
        .context("Failed to initialize interactive terminal")?;
    let intro_opts = startup::IntroOptions {
        enabled: config.tui.intro_enabled,
        animation: config.tui.intro_animation,
        sound: config.tui.intro_sound,
    };
    startup::play_cinematic_intro(
        env!("CARGO_PKG_VERSION"),
        &stages,
        &caps,
        intro_opts,
        no_audio_override,
    );
    let mut audio_session = audio::TuiAudioSession::start();

    let mut app = TuiApp::new(config, config_path, root, no_audio_override, caps);
    let mut key_queue = std::collections::VecDeque::new();

    loop {
        if app.take_audio_dirty() {
            audio_session.sync_config(&app.config.audio, app.no_audio_override);
        }
        guard.set_mouse(app.config.tui.mouse_support);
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

        // Mouse wheel & click navigation (ignored cleanly when modals are open).
        if let Key::Mouse(ev) = key {
            if app.input.is_none() && app.confirm.is_none() && ev.press {
                if ev.button == 64 {
                    if app.detail_title.is_some() || app.current_item_count() == 0 {
                        app.scroll = app.scroll.saturating_sub(2);
                    } else {
                        app.move_selection(-1);
                    }
                    continue;
                }
                if ev.button == 65 {
                    if app.detail_title.is_some() || app.current_item_count() == 0 {
                        app.scroll = app.scroll.saturating_add(2);
                    } else {
                        app.move_selection(1);
                    }
                    continue;
                }
                if ev.button == 0 && app.detail_title.is_none() {
                    if let Some(&(_, idx)) = app
                        .last_item_rows
                        .iter()
                        .find(|(row, _)| *row == ev.row as usize)
                    {
                        if app.selected == idx {
                            // Second click on active item activates via Enter.
                            key_queue.push_front(Key::Enter);
                        } else {
                            app.selected = idx;
                            audio::tui_select();
                        }
                    }
                    continue;
                }
            }
            continue;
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
                        if matches!(taken.purpose, InputPurpose::PackageFilter) || !val.is_empty() {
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
                    1 => app.navigate_to(Screen::Repositories),
                    2 => app.navigate_to(Screen::Explore),
                    3 => app.navigate_to(Screen::System),
                    4 => {
                        app.refresh_diagnostics();
                        app.navigate_to(Screen::Diagnostics);
                    }
                    5 => app.navigate_to(Screen::Config),
                    6 => app.navigate_to(Screen::Update),
                    7 => {
                        guard.suspend();
                        let cwd = std::env::current_dir().unwrap_or_else(|_| app.root.clone());
                        if let Err(err) = crate::ide_tui::run_ide(
                            cwd,
                            app.config.clone(),
                            app.root.clone(),
                            app.no_audio_override,
                            None,
                            None,
                        ) {
                            app.set_status(PanelTone::Error, format!("IDE error: {err}"));
                        }
                        let _ = guard.resume();
                    }
                    8 => app.navigate_to(Screen::Help),
                    9 => app.go_back(),
                    _ => {}
                },
                Key::Esc => app.go_back(),
                _ => {}
            },
            Screen::Packages => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Tab => {
                    app.package_tab = match app.package_tab {
                        PackageTab::Installed => PackageTab::Available,
                        PackageTab::Available => PackageTab::Installed,
                    };
                    app.selected = 0;
                    app.scroll = 0;
                    audio::tui_toggle();
                }
                Key::Char('/') => {
                    app.input = Some(InputDialog {
                        title: "FILTER PACKAGES".into(),
                        prompt: "Filter text (empty clears filter):".into(),
                        value: app.package_filter.clone(),
                        purpose: InputPurpose::PackageFilter,
                    });
                    audio::tui_click();
                }
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                Key::Char('r') => {
                    app.refresh_packages();
                    app.set_status(PanelTone::Info, "Package lists refreshed.");
                    audio::tui_select();
                }
                Key::Char('i') => {
                    if app.package_tab == PackageTab::Available {
                        let name = app
                            .filtered_repo_packages()
                            .get(app.selected)
                            .map(|p| p.name.clone());
                        if let Some(pkg_name) = name {
                            app.confirm = Some(ConfirmDialog {
                                title: "INSTALL FROM REPOSITORY".into(),
                                lines: vec![
                                    format!(
                                        "Install/upgrade '{pkg_name}' from configured repository?"
                                    ),
                                    format!("Root: {}", app.root.display()),
                                ],
                                tone: PanelTone::Info,
                                action: PendingAction::InstallFromConfiguredRepo(pkg_name),
                            });
                            audio::tui_click();
                        }
                    } else {
                        app.input = Some(InputDialog {
                            title: "INSTALL FROM GITHUB".into(),
                            prompt: "Enter OWNER/REPOSITORY:".into(),
                            value: String::new(),
                            purpose: InputPurpose::InstallOpmRepo,
                        });
                        audio::tui_click();
                    }
                }
                Key::Enter => match app.package_tab {
                    PackageTab::Installed => {
                        let filtered: Vec<_> = app
                            .filtered_installed_packages()
                            .into_iter()
                            .cloned()
                            .collect();
                        if app.selected == filtered.len() {
                            app.input = Some(InputDialog {
                                title: "INSTALL FROM GITHUB".into(),
                                prompt: "Enter OWNER/REPOSITORY:".into(),
                                value: String::new(),
                                purpose: InputPurpose::InstallOpmRepo,
                            });
                            audio::tui_click();
                        } else if let Some(pkg) = filtered.get(app.selected) {
                            show_package_detail(&mut app, &pkg.name);
                        }
                    }
                    PackageTab::Available => {
                        let hit = app
                            .filtered_repo_packages()
                            .get(app.selected)
                            .cloned()
                            .cloned();
                        if let Some(h) = hit {
                            app.confirm = Some(ConfirmDialog {
                                title: "INSTALL FROM REPOSITORY".into(),
                                lines: vec![
                                    format!(
                                        "Install/upgrade '{} {}' from '{}'?",
                                        h.name, h.latest_version, h.repo_name
                                    ),
                                    format!("Root: {}", app.root.display()),
                                ],
                                tone: PanelTone::Info,
                                action: PendingAction::InstallFromConfiguredRepo(h.name),
                            });
                            audio::tui_click();
                        }
                    }
                },
                Key::Char('v') => {
                    if app.package_tab == PackageTab::Installed {
                        let name = app
                            .filtered_installed_packages()
                            .get(app.selected)
                            .map(|p| p.name.clone());
                        if let Some(n) = name {
                            verify_package_detail(&mut app, &n);
                        }
                    }
                }
                Key::Char('d') => {
                    if app.package_tab == PackageTab::Installed {
                        let pkg = app
                            .filtered_installed_packages()
                            .get(app.selected)
                            .cloned()
                            .cloned();
                        if let Some(pkg) = pkg {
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
                }
                _ => {}
            },
            Screen::Repositories => match key {
                Key::Up | Key::Char('k') => app.move_selection(-1),
                Key::Down | Key::Char('j') => app.move_selection(1),
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => app.go_back(),
                Key::Enter => {
                    app.refresh_packages();
                    app.package_tab = PackageTab::Available;
                    app.navigate_to(Screen::Packages);
                }
                Key::Char('a') => {
                    app.input = Some(InputDialog {
                        title: "ADD REPOSITORY".into(),
                        prompt: "Format: name|https://.../opm-index.toml".into(),
                        value: String::new(),
                        purpose: InputPurpose::AddRepoSource,
                    });
                    audio::tui_click();
                }
                Key::Char('s') => {
                    sync_tui_repositories(&mut app);
                }
                Key::Char('v') => {
                    verify_tui_repositories(&mut app);
                }
                Key::Char('d') => {
                    if let Some(src) = app.config.repositories.sources.get(app.selected).cloned() {
                        app.confirm = Some(ConfirmDialog {
                            title: "REMOVE REPOSITORY".into(),
                            lines: vec![
                                format!("Remove repository '{}'?", src.name),
                                src.url.clone(),
                            ],
                            tone: PanelTone::Warning,
                            action: PendingAction::RemoveRepoSource(src.name),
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
                Key::Up | Key::Char('k') => {
                    if app.last_repo_analysis.is_some() {
                        app.scroll = app.scroll.saturating_sub(1);
                    } else if !app.github_results.is_empty() {
                        app.move_selection(-1);
                    }
                }
                Key::Down | Key::Char('j') => {
                    if app.last_repo_analysis.is_some() {
                        app.scroll = app.scroll.saturating_add(1);
                    } else if !app.github_results.is_empty() {
                        app.move_selection(1);
                    }
                }
                Key::PageUp => app.scroll = app.scroll.saturating_sub(10),
                Key::PageDown => app.scroll = app.scroll.saturating_add(10),
                Key::Char('1') => {
                    app.repo_detail_tab = RepoDetailTab::Overview;
                    app.scroll = 0;
                    audio::tui_select();
                }
                Key::Char('2') => {
                    app.repo_detail_tab = RepoDetailTab::Readme;
                    app.scroll = 0;
                    audio::tui_select();
                }
                Key::Char('3') => {
                    app.repo_detail_tab = RepoDetailTab::Release;
                    app.scroll = 0;
                    audio::tui_select();
                }
                Key::Char('4') => {
                    app.repo_detail_tab = RepoDetailTab::Source;
                    app.scroll = 0;
                    audio::tui_select();
                }
                Key::Char('/') => {
                    app.input = Some(InputDialog {
                        title: "SEARCH GITHUB".into(),
                        prompt: "Natural-language query (e.g. 'rust cli tool'):".into(),
                        value: String::new(),
                        purpose: InputPurpose::GithubSearch,
                    });
                    audio::tui_click();
                }
                Key::Char('f') => {
                    app.input = Some(InputDialog {
                        title: "REFINE GITHUB SEARCH".into(),
                        prompt: "Refinement (e.g. 'in rust with releases limit:10'):".into(),
                        value: String::new(),
                        purpose: InputPurpose::GithubRefine,
                    });
                    audio::tui_click();
                }
                Key::Char('o') => {
                    app.input = Some(InputDialog {
                        title: "INSPECT GITHUB REPOSITORY".into(),
                        prompt: "Enter OWNER/REPOSITORY or https://github.com/...:".into(),
                        value: String::new(),
                        purpose: InputPurpose::ExploreRepo,
                    });
                    audio::tui_click();
                }
                Key::Char('i') => {
                    if let Some(analysis) = &app.last_repo_analysis {
                        let full = format!("{}/{}", analysis.owner, analysis.name);
                        let is_opm = matches!(
                            analysis.install_strategy,
                            opm_core::repo_analysis::InstallStrategy::OpmNativeRelease { .. }
                        );
                        app.confirm = Some(ConfirmDialog {
                            title: if is_opm {
                                "INSTALL OPM PACKAGE".into()
                            } else {
                                "INSTALL PREBUILT RELEASE".into()
                            },
                            lines: vec![
                                format!("Install '{full}' into:"),
                                app.root.display().to_string(),
                            ],
                            tone: PanelTone::Warning,
                            action: if is_opm {
                                PendingAction::InstallOpmRepo(full)
                            } else {
                                PendingAction::InstallGitHubPrebuilt(full)
                            },
                        });
                        audio::security_warning();
                    }
                }
                Key::Enter => {
                    if app.last_repo_analysis.is_none() {
                        if let Some(hit) = app.github_results.get(app.selected).cloned() {
                            inspect_github_repo(&mut app, &hit.full_name);
                        } else {
                            app.input = Some(InputDialog {
                                title: "SEARCH GITHUB".into(),
                                prompt: "Natural-language query (or Esc then 'o' for URL):".into(),
                                value: String::new(),
                                purpose: InputPurpose::GithubSearch,
                            });
                            audio::tui_click();
                        }
                    }
                }
                Key::Esc | Key::Left | Key::Char('h') | Key::Char('b') => {
                    if app.last_repo_analysis.is_some() {
                        app.last_repo_analysis = None;
                        app.last_repo_snapshot = None;
                        app.scroll = 0;
                        audio::tui_select();
                    } else {
                        app.go_back();
                    }
                }
                _ => {}
            },
            Screen::Diagnostics => match key {
                Key::Up | Key::Char('k') => app.scroll = app.scroll.saturating_sub(1),
                Key::Down | Key::Char('j') => app.scroll = app.scroll.saturating_add(1),
                Key::PageUp => app.scroll = app.scroll.saturating_sub(10),
                Key::PageDown => app.scroll = app.scroll.saturating_add(10),
                Key::Char('f') | Key::Enter => {
                    app.refresh_diagnostics();
                    app.set_status(PanelTone::Info, "Diagnostics refreshed.");
                    audio::tui_select();
                }
                Key::Char('a') => {
                    show_tui_audit(&mut app);
                }
                Key::Char('c') => {
                    let data_dir = opm_core::paths::data_dir();
                    let summary = opm_core::diagnostics::inspect_cache(&app.root, &data_dir);
                    if summary.stale_staging_entries.is_empty() {
                        app.set_status(PanelTone::Success, "Cache & staging are clean.");
                        audio::tui_select();
                    } else {
                        app.confirm = Some(ConfirmDialog {
                            title: "CLEAN STALE CACHE".into(),
                            lines: vec![
                                format!(
                                    "Remove {} stale staging artifact(s)?",
                                    summary.stale_staging_entries.len()
                                ),
                                format!("Tracked size: {} bytes", summary.total_bytes),
                            ],
                            tone: PanelTone::Warning,
                            action: PendingAction::CleanStaleCache,
                        });
                        audio::security_warning();
                    }
                }
                Key::Char('r') => {
                    let data_dir = opm_core::paths::data_dir();
                    let actions = opm_core::diagnostics::plan_repairs(&app.root, &data_dir);
                    if actions.is_empty() {
                        app.set_status(PanelTone::Success, "No repairs needed.");
                        audio::tui_select();
                    } else {
                        app.confirm = Some(ConfirmDialog {
                            title: "APPLY REPAIRS".into(),
                            lines: actions
                                .iter()
                                .take(6)
                                .map(|a| a.description.clone())
                                .collect(),
                            tone: PanelTone::Warning,
                            action: PendingAction::RunRepairs,
                        });
                        audio::security_warning();
                    }
                }
                Key::Char('i') => {
                    if let Some(info) = &app.sys_info_cache {
                        app.detail_title = Some("SYSTEM INFORMATION".into());
                        app.detail_lines = info
                            .rows()
                            .into_iter()
                            .map(|(k, v)| format!("{:<12} {v}", format!("{k}:")))
                            .collect();
                        app.scroll = 0;
                        audio::tui_select();
                    }
                }
                Key::Char('b') => {
                    let exe = std::env::current_exe().ok();
                    let mut lines = Vec::new();
                    if let Some(exe) = exe {
                        let backups = opm_core::diagnostics::list_recovery_backups(&exe);
                        if backups.is_empty() {
                            lines.push(format!(
                                "No preserved recovery backups alongside {}.",
                                exe.display()
                            ));
                        } else {
                            for (p, sz) in backups {
                                lines.push(format!("{} ({sz} bytes)", p.display()));
                            }
                        }
                    } else {
                        lines.push("Could not determine current executable path.".into());
                    }
                    app.detail_title = Some("RECOVERY BACKUPS".into());
                    app.detail_lines = lines;
                    app.scroll = 0;
                    audio::tui_select();
                }
                Key::Esc | Key::Left | Key::Char('h') => app.go_back(),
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

fn inspect_github_repo(app: &mut TuiApp, value: &str) {
    let spec = match GitHubRepoSpec::parse(value) {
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
                    "Analyzed {}: {} ({}) — press 1-4 for tabs, i to install",
                    spec.full_name(),
                    analysis.category.label(),
                    analysis.security_status.label()
                ),
            );
            app.last_repo_snapshot = Some(snap);
            app.last_repo_analysis = Some(analysis);
            app.repo_detail_tab = RepoDetailTab::Overview;
            app.scroll = 0;
        }
        Err(e) => {
            app.set_status(PanelTone::Error, format!("Analysis failed: {e}"));
            audio::network_unavailable();
        }
    }
}

fn show_tui_audit(app: &mut TuiApp) {
    match opm_core::diagnostics::run_audit(&app.root) {
        Ok(report) => {
            let mut lines = Vec::new();
            if report.packages.is_empty() && report.errors.is_empty() {
                lines.push("No OPM-managed packages installed in this root.".into());
            } else {
                for pkg in &report.packages {
                    let st = if pkg.is_ok() { "OK" } else { "FAIL" };
                    lines.push(format!(
                        "[{st}] {} {} ({}/{} files OK)",
                        pkg.name, pkg.version, pkg.ok_files, pkg.checked_files
                    ));
                }
                for (name, err) in &report.errors {
                    lines.push(format!("[ERROR] {name}: {err}"));
                }
            }
            let ok = report.is_ok();
            app.detail_title = Some("SHA-256 PACKAGE AUDIT".into());
            app.detail_lines = lines;
            app.scroll = 0;
            app.set_status(
                if ok {
                    PanelTone::Success
                } else {
                    PanelTone::Error
                },
                if ok {
                    "Audit passed."
                } else {
                    "Audit found integrity issues."
                },
            );
            if ok {
                audio::stage_complete();
            } else {
                audio::failure();
            }
        }
        Err(e) => {
            app.set_status(PanelTone::Error, format!("Audit failed: {e}"));
            audio::failure();
        }
    }
}

fn sync_tui_repositories(app: &mut TuiApp) {
    let data_dir = opm_core::paths::data_dir();
    let targets: Vec<_> = app
        .config
        .repositories
        .sources
        .iter()
        .filter(|s| s.enabled)
        .cloned()
        .collect();
    if targets.is_empty() {
        app.set_status(PanelTone::Warning, "No enabled repositories to sync.");
        audio::tui_unavailable();
        return;
    }
    let mut ok = 0usize;
    let mut failed = Vec::new();
    let _op = audio::OperationAmbienceGuard::start();
    for src in targets {
        match opm_core::repository::fetch_index(&src)
            .and_then(|idx| opm_core::repository::save_cached_index(&data_dir, &src.name, &idx))
        {
            Ok(_) => ok += 1,
            Err(err) => failed.push(format!("{}: {err}", src.name)),
        }
    }
    app.refresh_packages();
    if failed.is_empty() {
        app.set_status(
            PanelTone::Success,
            format!("Synced {ok} repository index(es)."),
        );
        audio::stage_complete();
    } else {
        app.set_status(
            PanelTone::Warning,
            format!("Synced {ok}, failed {}: {}", failed.len(), failed[0]),
        );
        audio::network_unavailable();
    }
}

fn verify_tui_repositories(app: &mut TuiApp) {
    let data_dir = opm_core::paths::data_dir();
    if app.config.repositories.sources.is_empty() {
        app.set_status(PanelTone::Info, "No repositories configured.");
        return;
    }
    let mut lines = Vec::new();
    let mut had_err = false;
    for src in &app.config.repositories.sources {
        let info = opm_core::repository::inspect_cached_index(&data_dir, src);
        if let Some(err) = info.error {
            lines.push(format!("[FAIL] {}: {err}", src.name));
            had_err = true;
        } else if info.stale {
            lines.push(format!(
                "[WARN] {}: stale ({} pkg)",
                src.name, info.package_count
            ));
        } else {
            lines.push(format!(
                "[OK]   {}: valid ({} pkg)",
                src.name, info.package_count
            ));
        }
    }
    app.detail_title = Some("REPOSITORY VERIFICATION".into());
    app.detail_lines = lines;
    app.scroll = 0;
    app.set_status(
        if had_err {
            PanelTone::Warning
        } else {
            PanelTone::Success
        },
        if had_err {
            "Some repository indexes need attention."
        } else {
            "All repository indexes verified."
        },
    );
    audio::tui_select();
}

fn handle_input_submit(
    app: &mut TuiApp,
    guard: &mut TuiGuard,
    purpose: InputPurpose,
    value: String,
) {
    match purpose {
        InputPurpose::ExploreRepo => {
            inspect_github_repo(app, &value);
        }
        InputPurpose::GithubSearch => {
            let filter = opm_core::github_search::SearchFilter::from_natural_language(&value);
            app.github_filter = filter.clone();
            match opm_core::github_search::GitHubSearchClient::new().and_then(|c| {
                let _op = audio::OperationAmbienceGuard::start();
                c.search(&filter, opm_core::host_os(), opm_core::host_architecture())
            }) {
                Ok(results) => {
                    let count = results.len();
                    app.github_results = results;
                    app.last_repo_analysis = None;
                    app.last_repo_snapshot = None;
                    app.selected = 0;
                    app.scroll = 0;
                    app.set_status(
                        PanelTone::Success,
                        format!("Found {count} ranked match(es). Enter: inspect, f: refine."),
                    );
                    audio::stage_complete();
                }
                Err(e) => {
                    app.set_status(PanelTone::Error, format!("Search failed: {e}"));
                    audio::network_unavailable();
                }
            }
        }
        InputPurpose::GithubRefine => {
            let filter = app.github_filter.refine(&value);
            app.github_filter = filter.clone();
            match opm_core::github_search::GitHubSearchClient::new().and_then(|c| {
                let _op = audio::OperationAmbienceGuard::start();
                c.search(&filter, opm_core::host_os(), opm_core::host_architecture())
            }) {
                Ok(results) => {
                    let count = results.len();
                    app.github_results = results;
                    app.last_repo_analysis = None;
                    app.last_repo_snapshot = None;
                    app.selected = 0;
                    app.scroll = 0;
                    app.set_status(
                        PanelTone::Success,
                        format!("Refined ({}): {count} match(es).", filter.to_github_query()),
                    );
                    audio::stage_complete();
                }
                Err(e) => {
                    app.set_status(PanelTone::Error, format!("Refine failed: {e}"));
                    audio::network_unavailable();
                }
            }
        }
        InputPurpose::PackageFilter => {
            app.package_filter = value;
            app.selected = 0;
            app.scroll = 0;
            app.set_status(
                PanelTone::Info,
                if app.package_filter.is_empty() {
                    "Package filter cleared.".into()
                } else {
                    format!("Filtering packages by '{}'.", app.package_filter)
                },
            );
            audio::tui_select();
        }
        InputPurpose::AddRepoSource => {
            let Some((name, url)) = value.split_once('|') else {
                app.set_status(
                    PanelTone::Warning,
                    "Use format: name|https://.../opm-index.toml",
                );
                audio::invalid();
                return;
            };
            let name = name.trim().to_string();
            let url = url.trim().to_string();
            if name.is_empty() || !url.starts_with("https://") {
                app.set_status(
                    PanelTone::Error,
                    "Repository name cannot be empty and URL must use HTTPS.",
                );
                audio::invalid();
                return;
            }
            if app
                .config
                .repositories
                .sources
                .iter()
                .any(|s| s.name == name)
            {
                app.set_status(
                    PanelTone::Warning,
                    format!("Repository '{name}' already exists."),
                );
                audio::invalid();
                return;
            }
            app.config
                .repositories
                .sources
                .push(opm_config::RepositorySourceConfig {
                    name: name.clone(),
                    url,
                    kind: "custom".into(),
                    priority: 50,
                    enabled: true,
                    mirrors: Vec::new(),
                });
            match app.save_config() {
                Ok(_) => {
                    app.set_status(
                        PanelTone::Success,
                        format!("Added repository '{name}'. Press 's' to sync."),
                    );
                    audio::stage_complete();
                }
                Err(e) => {
                    app.set_status(PanelTone::Error, format!("Failed saving repo: {e}"));
                    audio::failure();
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
        PendingAction::InstallFromConfiguredRepo(name) => {
            guard.suspend();
            let mut panel =
                terminal::InstallPanel::new(&name, app.config.ui.adaptive_progress_color);
            let options = opm_core::package_manager::InstallOptions { upgrade: true };
            let data_dir = opm_core::paths::data_dir();
            let res = opm_core::unified_install::install_from_repository(
                &name,
                None,
                &app.root,
                &data_dir,
                &app.config.repositories.sources,
                &options,
                |e| panel.update(e),
            );
            match res {
                Ok(resolved) => {
                    panel.finish_success();
                    app.set_status(
                        PanelTone::Success,
                        format!(
                            "Installed '{}' from '{}'.",
                            resolved.package.name, resolved.repo_name
                        ),
                    );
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
        PendingAction::InstallGitHubPrebuilt(repo) => {
            guard.suspend();
            let mut panel =
                terminal::InstallPanel::new(&repo, app.config.ui.adaptive_progress_color);
            let options = opm_core::package_manager::InstallOptions { upgrade: true };
            let res = opm_core::unified_install::install_github_prebuilt(
                &repo,
                &app.root,
                &options,
                |e| panel.update(e),
            );
            match res {
                Ok(()) => {
                    panel.finish_success();
                    app.set_status(PanelTone::Success, format!("Installed prebuilt '{repo}'."));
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
        PendingAction::RemoveRepoSource(name) => {
            app.config.repositories.sources.retain(|s| s.name != name);
            let data_dir = opm_core::paths::data_dir();
            if let Ok(cache_file) =
                opm_core::repository::cached_index_path_checked(&data_dir, &name)
            {
                let _ = fs::remove_file(cache_file);
            }
            if let Ok(synced_file) =
                opm_core::repository::cached_index_synced_path_checked(&data_dir, &name)
            {
                let _ = fs::remove_file(synced_file);
            }
            match app.save_config() {
                Ok(_) => {
                    app.selected = app.selected.min(app.current_item_count().saturating_sub(1));
                    app.refresh_packages();
                    app.set_status(PanelTone::Success, format!("Removed repository '{name}'."));
                    audio::stage_complete();
                }
                Err(e) => {
                    app.set_status(PanelTone::Error, format!("Save failed: {e}"));
                    audio::failure();
                }
            }
        }
        PendingAction::CleanStaleCache => {
            let data_dir = opm_core::paths::data_dir();
            let summary = opm_core::diagnostics::inspect_cache(&app.root, &data_dir);
            let (removed, errors) =
                opm_core::diagnostics::clean_stale_entries(&summary.stale_staging_entries);
            app.refresh_diagnostics();
            if errors.is_empty() {
                app.set_status(
                    PanelTone::Success,
                    format!("Removed {removed} stale item(s)."),
                );
                audio::stage_complete();
            } else {
                app.set_status(
                    PanelTone::Warning,
                    format!("Removed {removed}, {} failed.", errors.len()),
                );
                audio::failure();
            }
        }
        PendingAction::RunRepairs => {
            let data_dir = opm_core::paths::data_dir();
            let actions = opm_core::diagnostics::plan_repairs(&app.root, &data_dir);
            let (applied, _, errors) = opm_core::diagnostics::execute_repairs(&actions, true);
            app.refresh_diagnostics();
            if errors.is_empty() {
                app.set_status(PanelTone::Success, format!("Applied {applied} repair(s)."));
                audio::stage_complete();
            } else {
                app.set_status(
                    PanelTone::Warning,
                    format!("Applied {applied}, {} failed.", errors.len()),
                );
                audio::failure();
            }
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
        app.apply_config_change(6, 1); // intro_enabled true -> false
        assert!(!app.config.tui.intro_enabled);
        app.apply_config_change(12, 1); // theme console -> abyss
        assert_eq!(app.config.ui.theme, "abyss");

        // Serialized TOML must parse and validate cleanly!
        let toml = serialize_config(&app.config).unwrap();
        let parsed = OpmConfig::parse(&toml).unwrap();
        assert_eq!(parsed.audio.master_volume, 110);
        assert!(!parsed.tui.intro_enabled);
        assert_eq!(parsed.ui.theme, "abyss");
    }

    #[test]
    fn decodes_sgr_mouse_events_and_truncates_ansi_safely() {
        assert_eq!(
            decode_keys(b"\x1b[<0;12;7M\x1b[<64;5;5M\x1b[<65;5;5m"),
            vec![
                Key::Mouse(MouseEvent {
                    button: 0,
                    col: 12,
                    row: 7,
                    press: true
                }),
                Key::Mouse(MouseEvent {
                    button: 64,
                    col: 5,
                    row: 5,
                    press: true
                }),
                Key::Mouse(MouseEvent {
                    button: 65,
                    col: 5,
                    row: 5,
                    press: false
                }),
            ]
        );
        let colored = "\x1b[1;38;5;81mABCDEFGHIJ\x1b[0m";
        let clipped = truncate_ansi_safe(colored, 5);
        assert!(clipped.contains("ABCDE"));
        assert!(!clipped.contains("FGHIJ"));
        assert!(clipped.ends_with("\x1b[0m"));
    }

    #[test]
    fn no_audio_override_prevents_enabling_audio_in_tui() {
        let cfg = OpmConfig::default();
        assert!(!audio_effectively_on(&cfg, true));
        assert!(audio_effectively_on(&cfg, false));
    }

    #[test]
    fn dashboard_renders_plain_and_narrow_without_ansi() {
        let mut app = TuiApp::new(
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
        assert!(frame.contains("Repositories"));
        assert!(frame.contains("Explore GitHub"));
        assert!(frame.contains("System (opm sys)"));
        assert!(frame.contains("Diagnostics"));
        assert!(frame.contains("Settings"));
        assert!(frame.contains("Self-Update"));
        assert!(!app.last_item_rows.is_empty());

        // Exercise rendering every new screen cleanly
        for screen in [
            Screen::Packages,
            Screen::Repositories,
            Screen::Explore,
            Screen::Diagnostics,
            Screen::Config,
            Screen::Help,
        ] {
            app.navigate_to(screen);
            let f = app.render(44, 24);
            assert!(!f.is_empty());
        }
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

    #[test]
    fn ensure_tui_enabled_rejects_disabled_config() {
        let mut cfg = OpmConfig::default();
        assert!(ensure_tui_enabled(&cfg).is_ok());
        cfg.tui.enabled = false;
        let err = ensure_tui_enabled(&cfg).unwrap_err();
        assert!(err.to_string().contains("disabled"));
    }

    #[test]
    fn serialize_config_preserves_custom_ide_settings() {
        let mut cfg = OpmConfig::default();
        cfg.ide.theme = "abyss".into();
        cfg.ide.tab_width = 2;
        cfg.ide.insert_spaces = false;
        cfg.ide.show_hidden_files = true;
        cfg.ide.recent_projects = vec!["/tmp/demo".into()];
        cfg.ide.tasks.push(opm_config::IdeTaskConfig {
            name: "check".into(),
            command: "cargo".into(),
            args: vec!["check".into()],
            cwd: None,
            category: "build".into(),
        });
        cfg.ide.plugins.push(opm_config::IdePluginConfig {
            name: "fmt".into(),
            executable: "rustfmt".into(),
            args: vec!["--check".into()],
            enabled: true,
            description: "Format checker".into(),
            triggers: vec!["save".into()],
        });

        let toml = serialize_config(&cfg).unwrap();
        let reparsed = OpmConfig::parse(&toml).unwrap();
        assert_eq!(reparsed.ide.theme, "abyss");
        assert_eq!(reparsed.ide.tab_width, 2);
        assert!(!reparsed.ide.insert_spaces);
        assert!(reparsed.ide.show_hidden_files);
        assert_eq!(reparsed.ide.recent_projects, vec!["/tmp/demo"]);
        assert_eq!(reparsed.ide.tasks.len(), 1);
        assert_eq!(reparsed.ide.plugins.len(), 1);
    }
}
