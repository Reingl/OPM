use crate::icons::Icon;
use opm_core::audit::{AuditStatus, ReleaseChanges};
use opm_core::error::ErrorCode;
use opm_core::package_manager::{InstallProgress, UninstallProgress};
use opm_core::personality;
use opm_core::repo_analysis::{InstallStrategy, RepositoryAnalysis, SecurityStatus};
use opm_core::self_update::{
    ChangelogStatus, RecoveryContext, RecoveryDecision, UpdatePlan, format_bytes,
    platform_display_name,
};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::process::{Command, Output};
use std::sync::{
    Arc, OnceLock, RwLock,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BAR_WIDTH: usize = 32;
const DEFAULT_BOX_WIDTH: usize = 62;
const MIN_BOX_WIDTH: usize = 38;
const MAX_BOX_WIDTH: usize = 74;

static UI_CONFIG: OnceLock<RwLock<opm_config::UiConfig>> = OnceLock::new();

pub fn configure_ui(config: opm_config::UiConfig) {
    let slot = UI_CONFIG.get_or_init(|| RwLock::new(opm_config::UiConfig::default()));
    if let Ok(mut current) = slot.write() {
        *current = config;
    }
}

fn ui_settings() -> opm_config::UiConfig {
    UI_CONFIG
        .get_or_init(|| RwLock::new(opm_config::UiConfig::default()))
        .read()
        .map(|c| c.clone())
        .unwrap_or_default()
}

/// Detected terminal capabilities governing ANSI color, Unicode glyphs, motion, and box width.
#[derive(Debug, Clone, Copy)]
pub struct TerminalCaps {
    pub is_tty: bool,
    pub color: bool,
    pub unicode: bool,
    pub reduced_motion: bool,
    pub width: usize,
}

impl TerminalCaps {
    pub fn detect_stdout() -> Self {
        Self::detect(io::stdout().is_terminal())
    }

    pub fn detect_stderr() -> Self {
        Self::detect(io::stderr().is_terminal())
    }

    fn detect(is_tty: bool) -> Self {
        let ui = ui_settings();
        let term = env::var("TERM").unwrap_or_default();
        let is_dumb = term.eq_ignore_ascii_case("dumb");
        let no_color = env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let force_ascii = env::var("OPM_ASCII")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            || ui.unicode == "never";
        let force_unicode = ui.unicode == "always";

        let color = is_tty && !is_dumb && !no_color && ui.theme != "mono";

        let locale = env::var("LC_ALL")
            .or_else(|_| env::var("LC_CTYPE"))
            .or_else(|_| env::var("LANG"))
            .unwrap_or_default()
            .to_ascii_lowercase();

        let utf8_locale = locale.contains("utf-8") || locale.contains("utf8");
        let modern_term = !term.is_empty() && !is_dumb;
        let is_termux = env::var_os("TERMUX_VERSION").is_some()
            || env::var("PREFIX").is_ok_and(|p| p.contains("com.termux"));

        let unicode = !is_dumb
            && !force_ascii
            && (force_unicode || utf8_locale || is_termux || (is_tty && modern_term));

        let env_reduced = env::var("OPM_REDUCED_MOTION")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let reduced_motion =
            !is_tty || is_dumb || !ui.animation || ui.reduced_motion || env_reduced;

        let width = env::var("COLUMNS")
            .ok()
            .and_then(|val| val.trim().parse::<usize>().ok())
            .map(|cols| cols.saturating_sub(2).clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH))
            .unwrap_or(DEFAULT_BOX_WIDTH);

        Self {
            is_tty,
            color,
            unicode,
            reduced_motion,
            width,
        }
    }

    #[cfg(test)]
    pub fn plain(width: usize) -> Self {
        Self {
            is_tty: false,
            color: false,
            unicode: false,
            reduced_motion: true,
            width: width.clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH),
        }
    }

    #[cfg(test)]
    pub fn rich(width: usize) -> Self {
        Self {
            is_tty: true,
            color: true,
            unicode: true,
            reduced_motion: false,
            width: width.clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH),
        }
    }

    pub fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    // PlayStation 1-4 inspired nocturnal console palette with customizable themes:
    // - "console": cool cobalt/slate borders, luminous ice-silver accents (default)
    // - "abyss":   deep eerie midnight-teal borders, pale spectral accents
    // - "phosphor": warm CRT amber/sage monochrome chrome
    // - "minimal": quiet restrained graphite chrome
    // - "mono":    color disabled (handled in TerminalCaps::detect)
    // Semantic status tones (ok/warn/err/recovery/crimson) remain distinct across all themes.
    fn border(&self, text: &str) -> String {
        let code = match ui_settings().theme.as_str() {
            "abyss" => "38;5;30",
            "phosphor" => "38;5;136",
            "minimal" => "38;5;242",
            _ => "38;5;67",
        };
        self.paint(code, text)
    }

    fn accent(&self, text: &str) -> String {
        let code = match ui_settings().theme.as_str() {
            "abyss" => "1;38;5;122",
            "phosphor" => "1;38;5;222",
            "minimal" => "1;38;5;252",
            _ => "1;38;5;153",
        };
        self.paint(code, text)
    }

    fn ok(&self, text: &str) -> String {
        self.paint("1;38;5;114", text)
    }

    fn warn(&self, text: &str) -> String {
        self.paint("1;38;5;221", text)
    }

    fn err(&self, text: &str) -> String {
        self.paint("1;38;5;203", text)
    }

    fn dim(&self, text: &str) -> String {
        self.paint("38;5;245", text)
    }

    fn bold(&self, text: &str) -> String {
        self.paint("1;38;5;255", text)
    }

    pub fn cyan(&self, text: &str) -> String {
        let code = match ui_settings().theme.as_str() {
            "abyss" => "1;38;5;80",
            "phosphor" => "1;38;5;180",
            "minimal" => "1;38;5;145",
            _ => "1;38;5;81",
        };
        self.paint(code, text)
    }

    pub fn blue_recovery(&self, text: &str) -> String {
        self.paint("1;38;5;75", text)
    }

    pub fn crimson(&self, text: &str) -> String {
        self.paint("1;38;5;160", text)
    }

    pub fn ok_text(&self, text: &str) -> String {
        self.ok(text)
    }

    pub fn warn_text(&self, text: &str) -> String {
        self.warn(text)
    }

    pub fn err_text(&self, text: &str) -> String {
        self.err(text)
    }

    pub fn dim_text(&self, text: &str) -> String {
        self.dim(text)
    }

    pub fn accent_text(&self, text: &str) -> String {
        self.accent(text)
    }

    pub fn border_text(&self, text: &str) -> String {
        self.border(text)
    }

    pub fn bold_text(&self, text: &str) -> String {
        self.bold(text)
    }
}

/// Reusable semantic panel tones matching OPM's color rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTone {
    Neutral,
    Info,
    Success,
    Warning,
    Error,
    Recovery,
    RecoveryFailure,
}

/// Reusable framed status/notification panel shared by CLI and TUI.
pub fn render_panel(
    title: &str,
    icon: Icon,
    tone: PanelTone,
    rows: &[(&str, &str)],
    body: &[String],
    caps: &TerminalCaps,
) -> String {
    let mut b = BoxBuilder::new(*caps);
    let glyph = icon.glyph(caps.unicode);
    let styled_title = match tone {
        PanelTone::Neutral => caps.bold(title),
        PanelTone::Info => caps.cyan(title),
        PanelTone::Success => caps.ok(title),
        PanelTone::Warning => caps.warn(title),
        PanelTone::Error => caps.err(title),
        PanelTone::Recovery => caps.blue_recovery(title),
        PanelTone::RecoveryFailure => caps.crimson(title),
    };
    let styled_glyph = match tone {
        PanelTone::Neutral => caps.accent(glyph),
        PanelTone::Info => caps.cyan(glyph),
        PanelTone::Success => caps.ok(glyph),
        PanelTone::Warning => caps.warn(glyph),
        PanelTone::Error => caps.err(glyph),
        PanelTone::Recovery => caps.blue_recovery(glyph),
        PanelTone::RecoveryFailure => caps.crimson(glyph),
    };

    b.top();
    b.row(&format!(
        "  {styled_glyph}  {}  //  {styled_title}",
        caps.accent("OPM")
    ));
    if !rows.is_empty() || !body.is_empty() {
        b.double_sep();
    }
    for (k, v) in rows {
        b.kv(k, v);
    }
    if !rows.is_empty() && !body.is_empty() {
        b.sep();
    }
    for line in body {
        b.wrapped_row("  ", line, None);
    }
    b.bottom();
    b.finish()
}

/// Compact reusable header line.
#[allow(dead_code)]
pub fn render_header(section: &str, subtitle: &str, caps: &TerminalCaps) -> String {
    let brand = Icon::Brand.glyph(caps.unicode);
    let sep = if caps.unicode { "─" } else { "-" };
    let head = if subtitle.is_empty() {
        format!(
            "{} {} // {}",
            caps.accent(brand),
            caps.accent("OPM"),
            caps.bold(section)
        )
    } else {
        format!(
            "{} {} // {}  {}",
            caps.accent(brand),
            caps.accent("OPM"),
            caps.bold(section),
            caps.dim(subtitle)
        )
    };
    let rule = sep.repeat(caps.width.min(72));
    format!("{head}\n{}", caps.border(&rule))
}

/// Compact reusable footer hint line.
#[allow(dead_code)]
pub fn render_footer(text: &str, caps: &TerminalCaps) -> String {
    let sep = if caps.unicode { "─" } else { "-" };
    let rule = sep.repeat(caps.width.min(72));
    format!("{}\n{}", caps.border(&rule), caps.dim(text))
}

/// Render a status indicator badge with icon + text (never icon alone).
#[allow(dead_code)]
pub fn render_status_badge(icon: Icon, text: &str, tone: PanelTone, caps: &TerminalCaps) -> String {
    let label = format!("{} {text}", icon.compact(caps.unicode));
    match tone {
        PanelTone::Neutral => caps.dim(&label),
        PanelTone::Info => caps.cyan(&label),
        PanelTone::Success => caps.ok(&label),
        PanelTone::Warning => caps.warn(&label),
        PanelTone::Error => caps.err(&label),
        PanelTone::Recovery => caps.blue_recovery(&label),
        PanelTone::RecoveryFailure => caps.crimson(&label),
    }
}

/// Render detected native system package manager status (`opm sys`).
pub fn render_sys_status(
    env: &opm_core::sys_pm::SystemEnvironment,
    backend: Result<&opm_core::sys_pm::DetectedBackend, &opm_core::sys_pm::SysError>,
    configured_backend: &str,
    privilege_helper: &str,
    caps: &TerminalCaps,
) -> String {
    let env_label = if env.is_termux {
        format!("{} / {} (Termux)", env.os, env.arch)
    } else if let Some(distro) = &env.os_release_id {
        format!("{} / {} ({distro})", env.os, env.arch)
    } else {
        format!("{} / {}", env.os, env.arch)
    };
    let available = if env.available_executables.is_empty() {
        "none detected".to_string()
    } else {
        env.available_executables
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let helpers = if env.is_root {
        "running as root".to_string()
    } else if env.privilege_helpers.is_empty() {
        "none detected".to_string()
    } else {
        env.privilege_helpers.join(", ")
    };

    match backend {
        Ok(active) => {
            let mut body = vec![format!("Selection reason: {}", active.reason)];
            for note in &active.notes {
                body.push(format!("Note: {note}"));
            }
            if !active.alternatives.is_empty() {
                body.push(format!(
                    "Other detected backends: {}",
                    active.alternatives.join(", ")
                ));
            }
            body.push(
                "Commands: search, info, install, remove, update, upgrade, list, clean".into(),
            );
            let display = active.kind.display_name();
            render_panel(
                "SYSTEM PACKAGE MANAGER",
                Icon::SystemPackage,
                PanelTone::Info,
                &[
                    ("Environment", &env_label),
                    ("Active backend", &display),
                    ("Executable", &active.executable),
                    ("Config backend", configured_backend),
                    ("Available", &available),
                    ("Priv. helper", &format!("{privilege_helper} ({helpers})")),
                ],
                &body,
                caps,
            )
        }
        Err(err) => {
            let mut body = vec![err.message.clone()];
            if !err.hint.is_empty() {
                body.push(format!("Hint: {}", err.hint));
            }
            render_panel(
                "SYSTEM PACKAGE MANAGER UNAVAILABLE",
                Icon::Warning,
                PanelTone::Warning,
                &[
                    ("Environment", &env_label),
                    ("Config backend", configured_backend),
                    ("Available", &available),
                    ("Priv. helper", &format!("{privilege_helper} ({helpers})")),
                ],
                &body,
                caps,
            )
        }
    }
}

/// Render an explicit pre-execution preview for an `opm sys` operation.
pub fn render_sys_plan(plan: &opm_core::sys_pm::ExecutionPlan, caps: &TerminalCaps) -> String {
    let display = plan.backend.kind.display_name();
    let command = plan.display_command();
    let pkg = plan.package.as_deref().unwrap_or("(all / none)");
    let priv_text = if plan.needs_privileges {
        format!(
            "YES (via {})",
            plan.privilege_helper.as_deref().unwrap_or("root")
        )
    } else {
        "No".into()
    };
    let tone = if plan.destructive {
        PanelTone::Warning
    } else if plan.needs_privileges {
        PanelTone::Warning
    } else {
        PanelTone::Info
    };
    let icon = if plan.destructive {
        Icon::Warning
    } else {
        Icon::SystemPackage
    };
    let mut rows = vec![
        ("Backend", display.as_str()),
        ("Operation", plan.operation.label()),
    ];
    if plan.package.is_some() {
        rows.push(("Package", pkg));
    }
    rows.push(("Command", command.as_str()));
    rows.push(("Privileges", priv_text.as_str()));

    let mut body = Vec::new();
    if plan.destructive {
        body.push("This operation modifies or removes system packages/cache.".into());
    }
    if plan.needs_privileges {
        body.push("This command requests elevated privileges via the configured helper.".into());
    }

    render_panel("SYSTEM PACKAGE OPERATION", icon, tone, &rows, &body, caps)
}

/// Red critical diagnostic screen with background report collection.
pub(crate) fn redact_report_text(value: &str) -> String {
    const TOKEN_PREFIXES: &[&str] = &["ghp_", "github_pat_", "gho_", "ghs_", "ghu_", "ghr_"];
    const SENSITIVE_KEYS: &[&str] = &[
        "password=",
        "password:",
        "token=",
        "token:",
        "authorization:",
        "authorization=",
        "proxy-authorization:",
        "proxy-authorization=",
        "bearer ",
        "cookie:",
        "cookie=",
        "set-cookie:",
        "set-cookie=",
        "api_key=",
        "api_key:",
        "api-key=",
        "api-key:",
        "x-api-key:",
        "x-api-key=",
        "secret=",
        "secret:",
        "access_token=",
        "access_token:",
        "refresh_token=",
        "refresh_token:",
        "opm_github_token",
        "github_token",
    ];

    value
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            let has_sensitive_key = SENSITIVE_KEYS.iter().any(|key| lower.contains(key));
            let has_token_prefix = TOKEN_PREFIXES.iter().any(|prefix| lower.contains(prefix));

            if has_sensitive_key || has_token_prefix {
                "[REDACTED SENSITIVE LINE]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_crash_report(
    code: ErrorCode,
    operation: &str,
    error: &str,
    recovery: &str,
    backtrace: String,
) -> Result<std::path::PathBuf, String> {
    let info = code.info();
    let directory = opm_core::paths::data_dir().join("crash-reports");

    fs::create_dir_all(&directory)
        .map_err(|e| format!("Could not create report directory: {e}"))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    let report_id = format!(
        "OPM-{}-{}-{}",
        now.as_secs(),
        now.subsec_nanos(),
        std::process::id()
    );

    let path = directory.join(format!("{report_id}.txt"));

    let causes = info
        .possible_causes
        .iter()
        .map(|cause| format!("- {cause}"))
        .collect::<Vec<_>>()
        .join("\n");

    let report = format!(
        r#"OPM CRITICAL DIAGNOSTIC REPORT
================================
Report ID: {report_id}
Timestamp Unix: {}
OPM version: {}
Operating system: {}
Architecture: {}
Process ID: {}

Error code: {}
Severity: {:?}
Title: {}

FAILED OPERATION / LAST KNOWN STAGE
{}

CONFIRMED ERROR
{}

POSSIBLE CAUSES (UNCONFIRMED)
{}

RECOVERY INFORMATION
{}

CALLER THREAD BACKTRACE
{}
"#,
        now.as_secs(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id(),
        info.code,
        info.severity,
        info.title,
        redact_report_text(operation),
        redact_report_text(error),
        causes,
        redact_report_text(recovery),
        backtrace,
    );

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("Could not create report file: {e}"))?;

    use std::io::Write;
    file.write_all(report.as_bytes())
        .map_err(|e| format!("Could not write report: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("Could not sync report: {e}"))?;

    Ok(path)
}

pub fn show_critical_failure(code: ErrorCode, operation: &str, error: &str, recovery: &str) {
    let caps = TerminalCaps::detect_stderr();
    let info = code.info();

    crate::audio::failure();

    let (sender, receiver) = std::sync::mpsc::channel::<Result<std::path::PathBuf, String>>();

    let operation_owned = operation.to_string();
    let error_owned = error.to_string();
    let recovery_owned = recovery.to_string();
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();

    thread::spawn(move || {
        let result = write_crash_report(
            code,
            &operation_owned,
            &error_owned,
            &recovery_owned,
            backtrace,
        );
        let _ = sender.send(result);
    });

    let width = env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(80)
        .clamp(40, 160);

    let height = env::var("LINES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(12, 60);

    let background = "\x1b[48;5;124m";
    let foreground = "\x1b[38;5;223m";
    let muted = "\x1b[38;5;245m";
    let warning = "\x1b[38;5;215m";

    let fit = |value: &str| -> String {
        let clean: String = value
            .chars()
            .filter(|c| !c.is_control())
            .take(width.saturating_sub(4))
            .collect();
        format!("{clean:<width$}", width = width)
    };

    let mut report_status = "COLLECTING DIAGNOSTIC REPORT".to_string();
    let mut report_received = false;

    let mut stderr = io::stderr().lock();

    if caps.is_tty && caps.color {
        let _ = write!(stderr, "\x1b[?1049h\x1b[?25l{background}\x1b[2J\x1b[H");

        for row in 1..=height {
            let _ = write!(stderr, "\x1b[{row};1H{background}{}", " ".repeat(width));
        }

        let mut lines: Vec<(&str, String)> = vec![
            (foreground, "OPM // CRITICAL FAILURE".into()),
            (foreground, "SYSTEM INTEGRITY COMPROMISED".into()),
            (muted, format!("ERROR CODE: {}", info.code)),
            (muted, format!("SEVERITY: {:?}", info.severity)),
            (foreground, format!("OPERATION: {operation}")),
            (foreground, format!("CONFIRMED ERROR: {error}")),
            (warning, "POSSIBLE CAUSES (UNCONFIRMED):".into()),
        ];

        for cause in info.possible_causes {
            lines.push((warning, format!("  - {cause}")));
        }

        lines.push((muted, "RECOVERY INSTRUCTIONS:".into()));
        lines.push((foreground, recovery.to_string()));
        lines.push((muted, "DIAGNOSTIC REPORT:".into()));

        for (index, (color, value)) in lines.iter().enumerate() {
            let row = index + 2;
            if row >= height.saturating_sub(3) {
                break;
            }

            let _ = write!(stderr, "\x1b[{row};1H{background}{color}{}", fit(value));
        }

        let _ = stderr.flush();
    } else {
        eprintln!("CRITICAL FAILURE // {}", info.code);
        eprintln!("SEVERITY: {:?}", info.severity);
        eprintln!("OPERATION: {operation}");
        eprintln!("CONFIRMED ERROR: {error}");
        eprintln!("POSSIBLE CAUSES (UNCONFIRMED):");
        for cause in info.possible_causes {
            eprintln!("  - {cause}");
        }
        eprintln!("RECOVERY: {recovery}");
    }

    // The report worker never controls the shutdown deadline.
    let started = Instant::now();
    let duration = Duration::from_secs(15);

    while started.elapsed() < duration {
        if !report_received {
            if let Ok(result) = receiver.try_recv() {
                report_received = true;
                report_status = match result {
                    Ok(path) => format!("SAVED: {}", path.display()),
                    Err(message) => format!("REPORT FAILED: {message}"),
                };
            }
        }

        let remaining = 15u64.saturating_sub(started.elapsed().as_secs());

        if caps.is_tty && caps.color {
            let report_row = height.saturating_sub(3);
            let countdown_row = height.saturating_sub(2);

            let _ = write!(
                stderr,
                "\x1b[{report_row};1H{background}{muted}{}",
                fit(&report_status)
            );

            let countdown = format!("OPM WILL CLOSE IN {remaining} SECONDS");

            let _ = write!(
                stderr,
                "\x1b[{countdown_row};1H{background}{foreground}{}",
                fit(&countdown)
            );

            let _ = stderr.flush();
        }

        thread::sleep(Duration::from_millis(200));
    }

    if !report_received {
        if let Ok(result) = receiver.try_recv() {
            report_status = match result {
                Ok(path) => format!("SAVED: {}", path.display()),
                Err(message) => format!("REPORT FAILED: {message}"),
            };
        } else {
            report_status = "REPORT COLLECTION DID NOT FINISH BEFORE SHUTDOWN".into();
        }
    }

    if caps.is_tty && caps.color {
        let report_row = height.saturating_sub(3);
        let _ = write!(
            stderr,
            "\x1b[{report_row};1H{background}{muted}{}",
            fit(&report_status)
        );
        let _ = write!(stderr, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = stderr.flush();
    } else {
        eprintln!("{report_status}");
    }
}

/// Key events recognized during the recovery cancellation window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKey {
    Cancel,
}

/// Pure, testable state machine for the two-step 3-second recovery cancellation window.
///
/// - Initial window: 3 seconds.
/// - First Ctrl+C / Q / q: displays warning, invokes `on_first_warning` (plays `error-2.mp3`),
///   restarts a 3-second confirmation window.
/// - Second Ctrl+C / Q / q: returns `RecoveryDecision::Abort`.
/// - Expiration without second press: returns `RecoveryDecision::Proceed`.
pub fn evaluate_recovery_cancellation<F, W>(
    keys: &std::sync::mpsc::Receiver<RecoveryKey>,
    window: Duration,
    mut on_tick: F,
    mut on_first_warning: W,
) -> RecoveryDecision
where
    F: FnMut(bool, f64),
    W: FnMut(),
{
    let mut warned = false;
    let mut deadline = Instant::now() + window;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return RecoveryDecision::Proceed;
        }
        let remaining = (deadline - now).as_secs_f64();
        on_tick(warned, remaining);

        let wait = (deadline - now).min(Duration::from_millis(80));
        match keys.recv_timeout(wait) {
            Ok(RecoveryKey::Cancel) => {
                if !warned {
                    warned = true;
                    on_first_warning();
                    deadline = Instant::now() + window;
                } else {
                    return RecoveryDecision::Abort;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if now >= deadline {
                    return RecoveryDecision::Proceed;
                }
                thread::sleep(wait);
            }
        }
    }
}

/// RAII guard switching a Unix TTY into raw non-canonical mode via `stty` and restoring on drop.
#[cfg(unix)]
struct RawTtyGuard {
    saved: Option<String>,
}

#[cfg(unix)]
impl RawTtyGuard {
    fn enter() -> Self {
        let saved = Command::new("stty")
            .arg("-g")
            .stdin(std::process::Stdio::inherit())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

        if saved.is_some() {
            let _ = Command::new("stty")
                .args(["-echo", "-icanon", "-isig", "min", "0", "time", "1"])
                .stdin(std::process::Stdio::inherit())
                .status();
        }
        Self { saved }
    }
}

#[cfg(unix)]
impl Drop for RawTtyGuard {
    fn drop(&mut self) {
        if let Some(ref state) = self.saved {
            let _ = Command::new("stty")
                .arg(state)
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    }
}

fn draw_blue_recovery_frame(
    width: usize,
    height: usize,
    backup_verified: bool,
    status_line: &str,
    sub_line: &str,
    warning_active: bool,
    controls_line: Option<&str>,
) {
    let bg = "\x1b[48;5;18m";
    let fg = "\x1b[38;5;231m";
    let ice = "\x1b[38;5;153m";
    let muted = "\x1b[38;5;117m";
    let warn_bg = "\x1b[48;5;58m";
    let warn_fg = "\x1b[1;38;5;226m";
    let fit = |s: &str| {
        let clean: String = s
            .chars()
            .filter(|c| !c.is_control())
            .take(width.saturating_sub(4))
            .collect();
        format!("  {clean:<w$}", w = width.saturating_sub(2))
    };

    let mut stderr = io::stderr().lock();
    let _ = write!(stderr, "\x1b[?1049h\x1b[?25l{bg}\x1b[H");
    for row in 1..=height {
        let _ = write!(stderr, "\x1b[{row};1H{bg}{}", " ".repeat(width));
    }

    let rule = "=".repeat(width.saturating_sub(4).min(64));
    let mut rows: Vec<(&str, &str, String)> = vec![
        (bg, ice, "OPM // AUTOMATIC RECOVERY".into()),
        (bg, fg, "RESTORING PREVIOUS VERIFIED EXECUTABLE".into()),
        (bg, muted, rule),
        (
            bg,
            if backup_verified { ice } else { warn_fg },
            if backup_verified {
                "BACKUP STATUS: VERIFIED (SHA-256 MATCHED)".into()
            } else {
                "BACKUP STATUS: CHECKING".into()
            },
        ),
        (bg, fg, format!("STAGE: {status_line}")),
        (bg, muted, sub_line.to_string()),
    ];

    if warning_active {
        rows.push((bg, fg, String::new()));
        rows.push((
            warn_bg,
            warn_fg,
            "WARNING: ABORTING RECOVERY LEAVES THE FAILED REPLACEMENT".into(),
        ));
        rows.push((
            warn_bg,
            warn_fg,
            "PRESS Ctrl+C OR Q AGAIN TO CONFIRM ABORT.".into(),
        ));
    }

    for (idx, (row_bg, color, text)) in rows.iter().enumerate() {
        let row = idx + 3;
        if row >= height.saturating_sub(3) {
            break;
        }
        let _ = write!(stderr, "\x1b[{row};1H{row_bg}{color}{}", fit(text));
    }

    if let Some(ctrl) = controls_line {
        let ctrl_row = height.saturating_sub(2);
        let _ = write!(stderr, "\x1b[{ctrl_row};1H{bg}{ice}{}", fit(ctrl));
    }

    let _ = stderr.flush();
}

/// Run the interactive blue recovery screen with a genuine 3-second cancellation window.
///
/// Non-TTY execution proceeds immediately without waiting for keyboard input.
pub fn run_recovery_cancellation_gate(ctx: &RecoveryContext) -> RecoveryDecision {
    let caps = TerminalCaps::detect_stderr();
    let stdin_tty = io::stdin().is_terminal();

    if !caps.is_tty || !caps.color || !stdin_tty {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "OPM // AUTOMATIC RECOVERY");
        let _ = writeln!(
            stderr,
            "Backup verified ({}). Non-interactive or plain session: proceeding immediately.",
            ctx.backup_path.display()
        );
        let _ = stderr.flush();
        return RecoveryDecision::Proceed;
    }

    let mut ambient = crate::audio::AmbientAudio::new();
    ambient.recovery();

    let width = env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(80)
        .clamp(40, 160);
    let height = env::var("LINES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(12, 60);

    #[cfg(unix)]
    let _raw_guard = RawTtyGuard::enter();

    let stop_reader = Arc::new(AtomicBool::new(false));
    let reader_flag = Arc::clone(&stop_reader);
    let (tx, rx) = std::sync::mpsc::channel::<RecoveryKey>();

    let reader_handle = thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 1];
        while !reader_flag.load(Ordering::Relaxed) {
            match stdin.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let b = buf[0];
                    if b == 0x03 || b == b'q' || b == b'Q' {
                        let _ = tx.send(RecoveryKey::Cancel);
                    }
                }
                Ok(_) => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
    });

    let decision = evaluate_recovery_cancellation(
        &rx,
        Duration::from_secs(3),
        |warned, remaining| {
            let secs = remaining.ceil().max(0.0) as u64;
            let ctrl = if warned {
                format!("Confirm abort with Ctrl+C or Q ({secs}s remaining)...")
            } else {
                format!("Press Ctrl+C or Q to abort recovery ({secs}s remaining)...")
            };
            let stage = if warned {
                "Waiting for abort confirmation"
            } else {
                "Preparing automatic rollback"
            };
            let sub = format!("Target: {}", ctx.installed_path.display());
            draw_blue_recovery_frame(width, height, true, stage, &sub, warned, Some(&ctrl));
        },
        || {
            crate::audio::error_two();
        },
    );

    stop_reader.store(true, Ordering::Relaxed);
    drop(reader_handle);

    if decision == RecoveryDecision::Proceed {
        // Cancellation controls disappear once actual restoration begins.
        draw_blue_recovery_frame(
            width,
            height,
            true,
            "Restoring verified backup (non-interruptible)",
            "Checking restored executable SHA-256 checksum. Do not close this terminal.",
            false,
            None,
        );
    }

    // Brief transition cue before handing back or switching to dark crimson.
    ambient.stop();
    if decision == RecoveryDecision::Abort {
        // Leave alternate screen cleanly so dark-crimson screen takes over deliberately.
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = stderr.flush();
    }

    decision
}

/// Display the blue recovery-in-progress screen without cancellation controls (non-interruptible).
pub fn show_recovery_progress() {
    let caps = TerminalCaps::detect_stderr();
    if !caps.is_tty || !caps.color {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "OPM // AUTOMATIC RECOVERY");
        let _ = writeln!(
            stderr,
            "Restoring the previous executable and verifying its checksum..."
        );
        let _ = stderr.flush();
        return;
    }

    let width = env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(80)
        .clamp(40, 160);
    let height = env::var("LINES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(12, 60);
    draw_blue_recovery_frame(
        width,
        height,
        true,
        "Restoring verified backup (non-interruptible)",
        "Checking the restored executable SHA-256 checksum. Please do not close this terminal.",
        false,
        None,
    );
}

/// Restore the normal terminal after the recovery attempt, showing a brief confirmation transition on success.
pub fn close_recovery_progress() {
    let caps = TerminalCaps::detect_stderr();
    if caps.is_tty && caps.color {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = stderr.flush();
    }
}

/// Close the blue recovery screen with a deliberate success transition before returning to normal UI.
pub fn finish_recovery_success_transition() {
    let caps = TerminalCaps::detect_stderr();
    if caps.is_tty && caps.color && !caps.reduced_motion {
        let width = env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(80)
            .clamp(40, 160);
        let height = env::var("LINES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(24)
            .clamp(12, 60);
        draw_blue_recovery_frame(
            width,
            height,
            true,
            "Restoration verified",
            "Previous executable checksum matched. Returning to OPM.",
            false,
            None,
        );
        thread::sleep(Duration::from_millis(650));
    }
    close_recovery_progress();
}

/// Dedicated recovery-failure screen. This is separate from the red critical-failure screen.
pub fn show_recovery_failure(code: ErrorCode, operation: &str, error: &str, recovery: &str) {
    let caps = TerminalCaps::detect_stderr();
    let info = code.info();

    crate::audio::recovery_failed();

    let width = env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(80)
        .clamp(40, 160);

    let height = env::var("LINES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(12, 60);

    let background = "\x1b[48;5;52m";
    let foreground = "\x1b[38;5;223m";
    let muted = "\x1b[38;5;245m";
    let warning = "\x1b[38;5;215m";

    let fit = |value: &str| -> String {
        let clean: String = value
            .chars()
            .filter(|character| !character.is_control())
            .take(width.saturating_sub(1))
            .collect();
        format!("{clean:<width$}", width = width)
    };

    let mut stderr = io::stderr().lock();

    if !caps.is_tty || !caps.color {
        let _ = writeln!(stderr, "OPM // RECOVERY FAILURE");
        let _ = writeln!(stderr, "{}", info.code);
        let _ = writeln!(stderr, "OPERATION: {operation}");
        let _ = writeln!(stderr, "ERROR: {error}");
        let _ = writeln!(stderr, "RECOVERY INSTRUCTIONS: {recovery}");
        let _ = stderr.flush();
        return;
    }

    let _ = write!(stderr, "\x1b[?1049h\x1b[?25l{background}\x1b[2J\x1b[H");

    for row in 1..=height {
        let _ = write!(stderr, "\x1b[{row};1H{background}{}", " ".repeat(width));
    }

    let mut lines: Vec<(&str, String)> = vec![
        (foreground, "OPM // RECOVERY FAILURE".into()),
        (foreground, "AUTOMATIC RECOVERY COULD NOT COMPLETE".into()),
        (muted, format!("ERROR CODE: {}", info.code)),
        (muted, format!("ERROR: {}", info.title)),
        (muted, format!("SEVERITY: {:?}", info.severity)),
        (foreground, format!("OPERATION: {operation}")),
        (warning, format!("CONFIRMED FAILURE: {error}")),
        (warning, "POSSIBLE CAUSES:".into()),
    ];

    for cause in info.possible_causes {
        lines.push((warning, format!("  - {cause}")));
    }

    lines.push((muted, "RECOVERY INSTRUCTIONS:".into()));
    for rec_line in recovery.lines() {
        lines.push((foreground, rec_line.to_string()));
    }
    lines.push((
        warning,
        "DO NOT DELETE OR OVERWRITE RECOVERY BACKUPS.".into(),
    ));

    for (index, (color, value)) in lines.iter().enumerate() {
        let row = index + 2;
        if row >= height.saturating_sub(3) {
            break;
        }

        let _ = write!(stderr, "\x1b[{row};1H{background}{color}{}", fit(value));
    }

    let _ = stderr.flush();

    let started = Instant::now();
    let duration = Duration::from_secs(15);

    while started.elapsed() < duration {
        let remaining = 15u64.saturating_sub(started.elapsed().as_secs());
        let countdown_row = height.saturating_sub(2);
        let countdown = format!("RECOVERY SCREEN WILL CLOSE IN {remaining} SECONDS");

        let _ = write!(
            stderr,
            "\x1b[{countdown_row};1H{background}{foreground}{}",
            fit(&countdown)
        );
        let _ = stderr.flush();

        thread::sleep(Duration::from_millis(200));
    }

    let _ = write!(stderr, "\x1b[0m\x1b[?25h\x1b[?1049l");
    let _ = stderr.flush();
}

struct BoxGlyphs {
    tl: &'static str,
    tr: &'static str,
    bl: &'static str,
    br: &'static str,
    ml: &'static str,
    mr: &'static str,
    h: char,
    v: &'static str,
    arrow: &'static str,
    double_bar: char,
}

impl BoxGlyphs {
    fn for_caps(caps: &TerminalCaps) -> Self {
        if caps.unicode {
            Self {
                tl: "╭",
                tr: "╮",
                bl: "╰",
                br: "╯",
                ml: "├",
                mr: "┤",
                h: '─',
                v: "│",
                arrow: "──»",
                double_bar: '═',
            }
        } else {
            Self {
                tl: "+",
                tr: "+",
                bl: "+",
                br: "+",
                ml: "+",
                mr: "+",
                h: '-',
                v: "|",
                arrow: "->",
                double_bar: '=',
            }
        }
    }
}

/// Measure visible terminal width of a string, ignoring ANSI CSI escape sequences.
fn visible_len(s: &str) -> usize {
    let mut len = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some(next) = chars.next() {
                if next == '[' {
                    for esc_c in chars.by_ref() {
                        if ('@'..='~').contains(&esc_c) {
                            break;
                        }
                    }
                }
            }
        } else {
            len += 1;
        }
    }
    len
}

/// Word-wrap plain text to fit within `max_width` visible characters.
fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![text.to_string()];
    }

    let mut lines = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let mut current = String::new();
        for word in trimmed.split_whitespace() {
            let word_len = word.chars().count();
            if current.is_empty() {
                if word_len <= max_width {
                    current.push_str(word);
                } else {
                    // Hard-break single overlong tokens (e.g. long URLs/hashes).
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        chunk.push(ch);
                        if chunk.chars().count() == max_width {
                            lines.push(std::mem::take(&mut chunk));
                        }
                    }
                    if !chunk.is_empty() {
                        current = chunk;
                    }
                }
            } else if current.chars().count() + 1 + word_len <= max_width {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(std::mem::take(&mut current));
                if word_len <= max_width {
                    current.push_str(word);
                } else {
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        chunk.push(ch);
                        if chunk.chars().count() == max_width {
                            lines.push(std::mem::take(&mut chunk));
                        }
                    }
                    if !chunk.is_empty() {
                        current = chunk;
                    }
                }
            }
        }

        if !current.is_empty() {
            lines.push(current);
        }
    }

    if lines.is_empty() {
        lines.push(String::new());
    }

    lines
}

struct BoxBuilder {
    caps: TerminalCaps,
    glyphs: BoxGlyphs,
    inner_width: usize,
    lines: Vec<String>,
}

impl BoxBuilder {
    fn new(caps: TerminalCaps) -> Self {
        let inner_width = caps.width.saturating_sub(2);
        Self {
            caps,
            glyphs: BoxGlyphs::for_caps(&caps),
            inner_width,
            lines: Vec::new(),
        }
    }

    fn top(&mut self) {
        let h: String = std::iter::repeat_n(self.glyphs.h, self.inner_width).collect();
        self.lines.push(
            self.caps
                .border(&format!("{}{h}{}", self.glyphs.tl, self.glyphs.tr)),
        );
    }

    fn sep(&mut self) {
        let h: String = std::iter::repeat_n(self.glyphs.h, self.inner_width).collect();
        self.lines.push(
            self.caps
                .border(&format!("{}{h}{}", self.glyphs.ml, self.glyphs.mr)),
        );
    }

    fn double_sep(&mut self) {
        let h: String = std::iter::repeat_n(self.glyphs.double_bar, self.inner_width).collect();
        self.lines.push(
            self.caps
                .border(&format!("{}{h}{}", self.glyphs.ml, self.glyphs.mr)),
        );
    }

    fn bottom(&mut self) {
        let h: String = std::iter::repeat_n(self.glyphs.h, self.inner_width).collect();
        self.lines.push(
            self.caps
                .border(&format!("{}{h}{}", self.glyphs.bl, self.glyphs.br)),
        );
    }

    fn blank(&mut self) {
        self.row("");
    }

    fn row(&mut self, content: &str) {
        let vis = visible_len(content);
        let pad = self.inner_width.saturating_sub(vis);
        let left = self.caps.border(self.glyphs.v);
        let right = self.caps.border(self.glyphs.v);
        self.lines
            .push(format!("{left}{content}{}{right}", " ".repeat(pad)));
    }

    fn kv(&mut self, label: &str, value: &str) {
        let prefix = format!("  {label:<11}:  ");
        let max_val = self.inner_width.saturating_sub(visible_len(&prefix) + 1);
        let plain_val_len = visible_len(value);
        if plain_val_len <= max_val {
            let styled_label = self.caps.dim(&format!("  {label:<11}:"));
            self.row(&format!("{styled_label}  {value}"));
        } else {
            // Styled values wrap only when plain; truncate gracefully with ellipsis.
            let mut clipped = String::new();
            let mut vis = 0usize;
            let ellipsis = if self.caps.unicode { "…" } else { "..." };
            let target = max_val.saturating_sub(ellipsis.chars().count());
            for ch in value.chars() {
                if vis >= target {
                    break;
                }
                clipped.push(ch);
                vis += 1;
            }
            clipped.push_str(ellipsis);
            let styled_label = self.caps.dim(&format!("  {label:<11}:"));
            self.row(&format!("{styled_label}  {clipped}"));
        }
    }

    fn wrapped_row(&mut self, indent: &str, text: &str, color_code: Option<&str>) {
        let indent_len = visible_len(indent);
        let avail = self.inner_width.saturating_sub(indent_len + 2);
        for (idx, line) in wrap_text(text, avail).into_iter().enumerate() {
            let lead = if idx == 0 {
                indent.to_string()
            } else {
                " ".repeat(indent_len)
            };
            let styled = match color_code {
                Some(code) => self.caps.paint(code, &line),
                None => line,
            };
            self.row(&format!("{lead}{styled}"));
        }
    }

    fn finish(self) -> String {
        self.lines.join("\n")
    }
}

fn render_changelog_sections(
    b: &mut BoxBuilder,
    caps: &TerminalCaps,
    features: &[String],
    fixes: &[String],
    improvements: &[String],
    breaking_changes: &[String],
    security: &[String],
    deprecated: &[String],
    removed: &[String],
    other: &[String],
) {
    let has_critical = !breaking_changes.is_empty() || !security.is_empty();
    if has_critical {
        let alert = match (!security.is_empty(), !breaking_changes.is_empty()) {
            (true, true) => "ATTENTION: Includes security and breaking changes.",
            (true, false) => "ATTENTION: Includes security fixes.",
            (false, true) => "ATTENTION: Includes breaking changes.",
            (false, false) => "",
        };
        let badge = caps.warn("  [!] ");
        b.row(&format!("{badge}{}", caps.warn(alert)));
        b.sep();
    }

    let sections: [(&str, &str, &str, &str, &[String]); 8] = [
        ("[NEW]", "NEW FEATURES", "1;38;5;82", "+", features),
        ("[FIX]", "BUG FIXES", "1;38;5;45", "+", fixes),
        ("[IMP]", "IMPROVEMENTS", "1;38;5;75", "+", improvements),
        ("[SEC]", "SECURITY FIXES", "1;38;5;214", "!", security),
        (
            "[BRK]",
            "BREAKING CHANGES",
            "1;38;5;203",
            "!",
            breaking_changes,
        ),
        ("[DEP]", "DEPRECATED", "1;38;5;221", "~", deprecated),
        ("[REM]", "REMOVED", "1;38;5;176", "-", removed),
        ("[OTH]", "OTHER CHANGES", "1;38;5;249", "*", other),
    ];

    let mut printed_any = false;
    for (tag, title, color, bullet, items) in sections {
        if items.is_empty() {
            continue;
        }
        if printed_any {
            b.blank();
        }
        printed_any = true;

        let header = format!("  {}  {}", caps.paint(color, tag), caps.paint(color, title));
        b.row(&header);

        let bullet_prefix = format!("    {} ", caps.paint(color, bullet));
        for item in items {
            b.wrapped_row(&bullet_prefix, item, None);
        }
    }

    if !printed_any {
        b.row(&format!(
            "  {}",
            caps.dim("No categorized change entries were listed.")
        ));
    }
}

fn render_changelog_block(b: &mut BoxBuilder, caps: &TerminalCaps, status: &ChangelogStatus) {
    match status {
        ChangelogStatus::Structured(cl) => {
            let summary_lead = format!("  {} ", caps.accent("Summary:"));
            b.wrapped_row(&summary_lead, &cl.summary, None);
            b.sep();
            render_changelog_sections(
                b,
                caps,
                &cl.changes.features,
                &cl.changes.fixes,
                &cl.changes.improvements,
                &cl.changes.breaking_changes,
                &cl.changes.security,
                &cl.changes.deprecated,
                &cl.changes.removed,
                &cl.changes.other,
            );
        }
        ChangelogStatus::ReleaseNotes(notes) => {
            render_release_notes_block(b, caps, notes);
        }
        ChangelogStatus::Missing => {
            b.row(&format!(
                "  {}  {}",
                caps.warn("[!]"),
                caps.warn("RELEASE NOTES UNAVAILABLE")
            ));
            b.wrapped_row(
                "       ",
                "No changelog was provided for this release.",
                Some("38;5;249"),
            );
            b.wrapped_row(
                "       ",
                "No changes have been fabricated or assumed.",
                Some("38;5;244"),
            );
        }
        ChangelogStatus::Invalid { reason, source } => {
            b.row(&format!(
                "  {}  {}",
                caps.err("[X]"),
                caps.err("INVALID OR UNTRUSTED CHANGELOG")
            ));
            b.wrapped_row("       ", &format!("Source: {source}"), Some("38;5;249"));
            b.wrapped_row("       ", &format!("Reason: {reason}"), Some("38;5;203"));
            b.wrapped_row(
                "       ",
                "Review the upstream release page before updating.",
                Some("38;5;244"),
            );
        }
    }
}

fn render_release_notes_block(b: &mut BoxBuilder, caps: &TerminalCaps, notes: &ReleaseChanges) {
    b.row(&format!(
        "  {}",
        caps.dim("Source: release notes (no opm-changelog.toml attached)")
    ));
    b.sep();
    render_changelog_sections(
        b,
        caps,
        &notes.features,
        &notes.fixes,
        &notes.improvements,
        &notes.breaking_changes,
        &notes.security,
        &notes.deprecated,
        &notes.removed,
        &notes.other,
    );
}

/// Render the full, rich OPM self-update preview box (zero emojis, ANSI + ASCII fallback).
pub fn render_update_preview(plan: &UpdatePlan, caps: &TerminalCaps) -> String {
    let mut b = BoxBuilder::new(*caps);
    let glyphs = BoxGlyphs::for_caps(caps);

    b.top();
    let title = match plan.status {
        AuditStatus::UpdateAvailable => {
            if plan.compatible {
                format!(
                    "  {}  //  {}",
                    caps.accent(":: OPM"),
                    caps.ok("UPDATE AVAILABLE")
                )
            } else {
                format!(
                    "  {}  //  {}",
                    caps.accent(":: OPM"),
                    caps.err("UPDATE INCOMPATIBLE")
                )
            }
        }
        AuditStatus::UpToDate => {
            format!("  {}  //  {}", caps.accent(":: OPM"), caps.ok("UP TO DATE"))
        }
        AuditStatus::InstalledVersionNewer => {
            format!(
                "  {}  //  {}",
                caps.accent(":: OPM"),
                caps.accent("AHEAD OF LATEST RELEASE")
            )
        }
        AuditStatus::CheckFailed => {
            format!(
                "  {}  //  {}",
                caps.accent(":: OPM"),
                caps.warn("UPDATE CHECK UNAVAILABLE")
            )
        }
    };
    b.row(&title);
    b.double_sep();

    if plan.status == AuditStatus::CheckFailed {
        let reason = plan
            .error
            .as_deref()
            .unwrap_or("Could not reach the release provider.");
        b.kv("Current", &format!("v{}", plan.installed_version));
        b.kv(
            "Platform",
            &platform_display_name(&plan.target_os, &plan.target_arch),
        );
        b.sep();
        b.wrapped_row("  ", reason, Some("38;5;214"));
        b.wrapped_row(
            "  ",
            "Normal package commands remain fully available.",
            Some("38;5;244"),
        );
        b.bottom();
        return b.finish();
    }

    if let Some(available) = &plan.available_version {
        let version_line = match plan.status {
            AuditStatus::UpdateAvailable => format!(
                "{}  {}  {}",
                caps.dim(&format!("v{}", plan.installed_version)),
                caps.accent(glyphs.arrow),
                caps.ok(&format!("v{available}"))
            ),
            AuditStatus::UpToDate => caps.ok(&format!("v{available} (latest)")),
            _ => format!(
                "{}  (latest: v{available})",
                caps.bold(&format!("v{}", plan.installed_version))
            ),
        };
        b.kv("Version", &version_line);
    } else {
        b.kv("Version", &format!("v{}", plan.installed_version));
    }

    if let Some(date) = &plan.release_date {
        b.kv("Released", date);
    }

    let platform_label = platform_display_name(&plan.target_os, &plan.target_arch);
    let platform_status = if plan.compatible {
        format!("{platform_label}  {}", caps.ok("[compatible]"))
    } else {
        format!("{platform_label}  {}", caps.err("[incompatible]"))
    };
    b.kv("Platform", &platform_status);

    if let Some(asset) = &plan.asset {
        b.kv("Artifact", &asset.name);
        if asset.size > 0 {
            b.kv("Download", &format_bytes(asset.size));
        }
    }

    if plan.compatible {
        if let Some(hash) = &plan.checksum_sha256 {
            let short = if hash.len() > 20 {
                format!("{}...{}", &hash[..12], &hash[hash.len() - 8..])
            } else {
                hash.clone()
            };
            b.kv("SHA-256", &short);
        }
        if let Some(source) = &plan.checksum_source {
            b.kv("Integrity", &format!("SHA-256 ({source})"));
        } else {
            b.kv("Integrity", &caps.err("MISSING SHA-256 (update blocked)"));
        }
    }

    if plan.status == AuditStatus::UpdateAvailable {
        b.sep();
        render_changelog_block(&mut b, caps, &plan.changelog);

        if !plan.compatible {
            b.sep();
            b.row(&format!(
                "  {}  {}",
                caps.err("[X]"),
                caps.err("PLATFORM NOT SUPPORTED BY THIS RELEASE")
            ));
            if let Some(reason) = &plan.incompatibility_reason {
                b.wrapped_row("       ", reason, Some("38;5;203"));
            }
        }

        b.sep();
        let line = match &plan.changelog {
            ChangelogStatus::Missing => {
                personality::line(personality::Event::SelfUpdateMissingNotes)
            }
            _ if !plan.compatible => "Keeping your current binary safe. No compatible build found.",
            _ => personality::line(personality::Event::UpdateStarted),
        };
        let marker = if caps.unicode { "  » " } else { "  >> " };
        b.wrapped_row(&caps.accent(marker), line, Some("38;5;250"));
    } else if plan.status == AuditStatus::UpToDate {
        b.sep();
        let marker = if caps.unicode { "  » " } else { "  >> " };
        b.wrapped_row(
            &caps.ok(marker),
            personality::line(personality::Event::SelfUpdateUpToDate),
            Some("38;5;250"),
        );
    } else if plan.status == AuditStatus::InstalledVersionNewer {
        b.sep();
        let marker = if caps.unicode { "  » " } else { "  >> " };
        b.wrapped_row(
            &caps.accent(marker),
            "Installed version is newer than the latest published release. OPM will not downgrade automatically.",
            Some("38;5;250"),
        );
    }

    b.bottom();
    b.finish()
}

/// Render release notes only (used by `opm self-update --changelog`).
pub fn render_changelog_only(plan: &UpdatePlan, caps: &TerminalCaps) -> String {
    let mut b = BoxBuilder::new(*caps);
    b.top();
    let heading = match &plan.available_version {
        Some(ver) => format!(
            "  {}  //  {} {}",
            caps.accent(":: OPM"),
            caps.bold("RELEASE NOTES"),
            caps.ok(&format!("v{ver}"))
        ),
        None => format!(
            "  {}  //  {}",
            caps.accent(":: OPM"),
            caps.bold("RELEASE NOTES")
        ),
    };
    b.row(&heading);
    b.double_sep();

    if plan.status == AuditStatus::CheckFailed {
        b.wrapped_row(
            "  ",
            plan.error
                .as_deref()
                .unwrap_or("Could not retrieve release notes."),
            Some("38;5;214"),
        );
        b.bottom();
        return b.finish();
    }

    b.kv("Current", &format!("v{}", plan.installed_version));
    if let Some(available) = &plan.available_version {
        b.kv("Release", &format!("v{available}"));
    }
    if let Some(date) = &plan.release_date {
        b.kv("Released", date);
    }
    b.kv(
        "Platform",
        &platform_display_name(&plan.target_os, &plan.target_arch),
    );
    b.sep();
    render_changelog_block(&mut b, caps, &plan.changelog);
    if let Some(url) = &plan.release_url {
        b.sep();
        b.wrapped_row("  URL: ", url, Some("38;5;244"));
    }
    b.bottom();
    b.finish()
}

/// Render the framed post-update completion summary card.
pub fn render_completion_card(
    old_version: &str,
    new_version: &str,
    sha256: &str,
    elapsed_seconds: f64,
    caps: &TerminalCaps,
) -> String {
    let mut b = BoxBuilder::new(*caps);
    let glyphs = BoxGlyphs::for_caps(caps);

    let short_hash = if sha256.len() >= 16 {
        format!("{}...{}", &sha256[..10], &sha256[sha256.len() - 6..])
    } else {
        sha256.to_string()
    };

    b.top();
    let status_mark = if caps.unicode { "✔" } else { "[OK]" };
    b.row(&format!(
        "  {}  {}  {}",
        caps.ok(status_mark),
        caps.accent(":: OPM"),
        caps.ok("SELF-UPDATE COMPLETE")
    ));
    b.double_sep();
    b.kv(
        "Version",
        &format!(
            "{}  {}  {}",
            caps.dim(&format!("v{old_version}")),
            caps.accent(glyphs.arrow),
            caps.ok(&format!("v{new_version}"))
        ),
    );
    b.kv("SHA-256", &short_hash);
    b.kv(
        "Verified",
        &caps.ok(&format!("opm {new_version} (--version check passed)")),
    );
    b.kv("Duration", &format!("{elapsed_seconds:.2}s"));
    b.sep();
    let marker = if caps.unicode { "  » " } else { "  >> " };
    b.wrapped_row(
        &caps.ok(marker),
        personality::line(personality::Event::UpgradeSucceeded),
        Some("38;5;250"),
    );
    b.bottom();
    b.finish()
}

/// Render the universal GitHub repository analysis panel.
pub fn render_repo_analysis(analysis: &RepositoryAnalysis, caps: &TerminalCaps) -> String {
    let mut b = BoxBuilder::new(*caps);
    let marker = if caps.unicode { "◈" } else { "*" };

    b.top();
    b.row(&format!(
        "  {}  {}  //  {}",
        caps.accent(marker),
        caps.accent("OPM"),
        caps.bold("REPOSITORY ANALYSIS")
    ));
    b.double_sep();

    b.kv(
        "Repository",
        &format!("{}/{}", analysis.owner, analysis.name),
    );
    if let Some(desc) = &analysis.description {
        if !desc.trim().is_empty() {
            b.wrapped_row("  Description: ", desc, Some("38;5;252"));
        }
    }
    b.kv(
        "Category",
        &format!(
            "{} ({} confidence)",
            analysis.category.label(),
            analysis.confidence.label()
        ),
    );
    if let Some(subtype) = &analysis.subtype {
        b.kv("Type", subtype);
    }
    if !analysis.secondary_categories.is_empty() {
        let labels: Vec<&str> = analysis
            .secondary_categories
            .iter()
            .map(|c| c.label())
            .collect();
        b.kv("Contains", &labels.join(", "));
    }
    if !analysis.languages.is_empty() {
        b.kv("Language", &analysis.languages.join(", "));
    }
    if !analysis.build_systems.is_empty() {
        let systems: Vec<&str> = analysis.build_systems.iter().map(|s| s.label()).collect();
        b.kv("Build", &systems.join(", "));
    }
    if let Some(rel) = &analysis.available_releases {
        let rel_str = match &analysis.release_date {
            Some(d) => format!("v{rel} ({d})"),
            None => format!("v{rel}"),
        };
        b.kv("Release", &rel_str);
    } else {
        b.kv("Release", "None published");
    }
    if !analysis.supported_architectures.is_empty() {
        b.kv("Platforms", &analysis.supported_architectures.join(", "));
    }
    if let Some(artifact) = &analysis.selected_artifact {
        let integrity = artifact.checksum_source.as_deref().unwrap_or("NO CHECKSUM");
        b.kv(
            "Artifact",
            &format!(
                "{} ({}) [{}]",
                artifact.name,
                format_bytes(artifact.size),
                integrity
            ),
        );
    } else if !analysis.release_artifacts.is_empty() {
        b.kv(
            "Artifacts",
            &format!(
                "{} available (none match host)",
                analysis.release_artifacts.len()
            ),
        );
    }

    b.kv("Method", &analysis.install_strategy.label());

    if !analysis.prerequisites.is_empty() {
        b.kv("Requires", &analysis.prerequisites.join(", "));
    }
    if !analysis.dependencies.is_empty() {
        let sample: Vec<String> = analysis
            .dependencies
            .iter()
            .take(5)
            .map(|d| d.name.clone())
            .collect();
        let extra = analysis.dependencies.len().saturating_sub(sample.len());
        let dep_text = if extra > 0 {
            format!("{} (+{extra} more)", sample.join(", "))
        } else {
            sample.join(", ")
        };
        b.kv("Deps", &dep_text);
    }

    // Maintenance & prominent archived banner
    b.sep();
    let maint_label = analysis.maintenance_status.label();
    match &analysis.maintenance_status {
        opm_core::repo_analysis::MaintenanceStatus::Archived {
            last_commit,
            last_release,
        } => {
            b.row(&format!("  {}", caps.warn("!!! ARCHIVED REPOSITORY !!!")));
            b.wrapped_row(
                "  ",
                &format!(
                    "Last commit: {}  |  Last release: {}",
                    last_commit.as_deref().unwrap_or("unknown"),
                    last_release.as_deref().unwrap_or("none")
                ),
                Some("38;5;245"),
            );
            b.wrapped_row(
                "  ",
                "Upstream development and maintenance have stopped. Archival does not prove malware, but unpatched flaws may exist.",
                Some("38;5;221"),
            );
        }
        opm_core::repo_analysis::MaintenanceStatus::Stale {
            last_commit,
            months_inactive,
            ..
        } => {
            b.kv(
                "Maintenance",
                &format!(
                    "{maint_label} ({months_inactive}m; last: {})",
                    last_commit.as_deref().unwrap_or("unknown")
                ),
            );
        }
        _ => {
            b.kv("Maintenance", maint_label);
        }
    }

    if analysis.partial_analysis {
        b.row(&format!(
            "  {}  {}",
            caps.warn("[!]"),
            caps.warn("PARTIAL ANALYSIS (some upstream checks were incomplete)")
        ));
    }

    // Security classification
    let sec_label = analysis.security_status.label();
    let styled_sec = match analysis.security_status {
        SecurityStatus::NoKnownIssuesFound => caps.ok(sec_label),
        SecurityStatus::MaintenanceWarning | SecurityStatus::Unverified => caps.warn(sec_label),
        SecurityStatus::SecurityWarning
        | SecurityStatus::KnownVulnerability
        | SecurityStatus::Blocked => caps.err(sec_label),
    };
    b.kv("Security", &styled_sec);

    if analysis.security_status == SecurityStatus::NoKnownIssuesFound {
        b.wrapped_row(
            "  ",
            "No issues found by performed checks (not a guarantee of safety).",
            Some("38;5;245"),
        );
    }

    for ev in analysis.security_evidence.iter().take(6) {
        b.wrapped_row("    - ", &ev.detail, Some("38;5;250"));
    }

    // Suitability summary
    b.sep();
    let suit_label = analysis.suitability.label();
    let styled_suit = match analysis.suitability {
        opm_core::repo_analysis::InstallSuitability::ReadyNativeOpm
        | opm_core::repo_analysis::InstallSuitability::ReadyPrebuilt
        | opm_core::repo_analysis::InstallSuitability::ReadySourceBuild => caps.ok(suit_label),
        opm_core::repo_analysis::InstallSuitability::RequiresReview => caps.warn(suit_label),
        opm_core::repo_analysis::InstallSuitability::NotInstallable
        | opm_core::repo_analysis::InstallSuitability::Blocked => caps.err(suit_label),
    };
    b.kv("Suitability", &styled_suit);
    b.wrapped_row("  ", &analysis.suitability_reason, Some("38;5;252"));

    if let InstallStrategy::GuidedSourceBuild { commands, .. } = &analysis.install_strategy {
        if !commands.is_empty() {
            b.sep();
            b.row(&format!(
                "  {}",
                caps.dim("Suggested build steps (not auto-executed):")
            ));
            for cmd in commands {
                b.wrapped_row("    $ ", cmd, Some("38;5;153"));
            }
        }
    }

    if !analysis.warnings.is_empty() {
        b.sep();
        b.row(&format!("  {}", caps.warn("WARNINGS")));
        for w in analysis.warnings.iter().take(6) {
            b.wrapped_row("    ! ", w, Some("38;5;221"));
        }
    }

    if !analysis.limitations.is_empty() {
        b.sep();
        b.row(&format!(
            "  {}",
            caps.dim("LIMITATIONS / UNAVAILABLE CHECKS")
        ));
        for l in analysis.limitations.iter().take(5) {
            b.wrapped_row("    . ", l, Some("38;5;245"));
        }
    }

    b.bottom();
    b.finish()
}

/// Play a short, smooth completion sweep on capable terminals and print the summary card.
pub fn show_completion_animation(
    old_version: &str,
    new_version: &str,
    sha256: &str,
    elapsed_seconds: f64,
    caps: &TerminalCaps,
) {
    if caps.is_tty && caps.color && caps.unicode && !caps.reduced_motion {
        let steps = 14usize;
        let width = 26usize;
        for step in 0..=steps {
            let filled = (step * width) / steps;
            let empty = width - filled;
            let bar = format!(
                "\x1b[38;5;67m{}\x1b[38;5;153m{}\x1b[38;5;238m{}\x1b[0m",
                "█".repeat(filled.saturating_sub(1)),
                if filled > 0 { "▓" } else { "" },
                "░".repeat(empty)
            );
            let label = if step < steps {
                "Finalizing update"
            } else {
                "Update verified! "
            };
            eprint!("\r\x1b[2K  \x1b[1;38;5;153m◈\x1b[0m {label}  [{bar}]");
            let _ = io::stderr().flush();
            thread::sleep(Duration::from_millis(18));
        }
        eprintln!("\r\x1b[2K");
    }

    println!(
        "{}",
        render_completion_card(old_version, new_version, sha256, elapsed_seconds, caps)
    );
}

/// Display a security warning and require explicit approval.
/// Unlike ordinary confirmations, Enter never accepts this prompt.
pub fn security_confirmation(
    operation: &str,
    risk: &str,
    consequence: &str,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> io::Result<bool> {
    let caps = TerminalCaps::detect_stdout();
    crate::audio::security_warning();

    fn wrap_text(value: &str, width: usize) -> Vec<String> {
        let clean: String = value.chars().filter(|c| !c.is_control()).collect();

        let mut lines = Vec::new();
        let mut current = String::new();

        for word in clean.split_whitespace() {
            if !current.is_empty() && current.chars().count() + 1 + word.chars().count() > width {
                lines.push(current);
                current = String::new();
            }

            if !current.is_empty() {
                current.push(' ');
            }

            for character in word.chars() {
                if current.chars().count() >= width {
                    lines.push(current);
                    current = String::new();
                }
                current.push(character);
            }
        }

        if !current.is_empty() {
            lines.push(current);
        }

        if lines.is_empty() {
            lines.push(String::new());
        }

        lines
    }

    if caps.is_tty && caps.color {
        let width = caps.width.clamp(46, 74);
        let inner = width - 4;
        let screen_width = env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(width)
            .max(width);
        let height = env::var("LINES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(24);

        let amber = "\x1b[38;5;220m";
        let bright = "\x1b[1;38;5;255m";
        let muted = "\x1b[38;5;245m";
        let body = "\x1b[38;5;252m";
        let background = "\x1b[48;5;235m";

        let mut lines: Vec<(&str, String)> = Vec::new();

        lines.push((amber, "OPM // SECURITY PROTOCOL".into()));
        lines.push((bright, "SECURITY WARNING".into()));
        lines.push((muted, "Review this operation before continuing.".into()));
        lines.push((amber, "────────────────────────────────────────".into()));
        lines.push((muted, "OPERATION".into()));
        for line in wrap_text(operation, inner) {
            lines.push((body, line));
        }
        lines.push((amber, "────────────────────────────────────────".into()));
        lines.push((muted, "DETECTED RISK".into()));
        for line in wrap_text(risk, inner) {
            lines.push((amber, line));
        }
        lines.push((muted, "POTENTIAL CONSEQUENCE".into()));
        for line in wrap_text(consequence, inner) {
            lines.push((body, line));
        }
        lines.push((amber, "────────────────────────────────────────".into()));
        lines.push((
            muted,
            "Proceed only if you understand and accept this risk.".into(),
        ));
        lines.push((bright, "PROCEED? [y/N]".into()));

        let panel_height = lines.len() + 2;
        let top = height.saturating_sub(panel_height) / 2 + 1;
        let left = screen_width.saturating_sub(width) / 2;

        write!(writer, "\x1b[?1049h\x1b[?25l{background}\x1b[2J")?;

        for row in 1..=height {
            write!(
                writer,
                "\x1b[{row};1H{background}{}",
                " ".repeat(screen_width)
            )?;
        }

        let border = "─".repeat(width - 2);
        write!(writer, "\x1b[{top};{}H{amber}┌{border}┐", left + 1)?;

        for (index, (color, value)) in lines.iter().enumerate() {
            let row = top + index + 1;
            let clean = value.chars().take(inner).collect::<String>();
            let padding = inner.saturating_sub(clean.chars().count());

            write!(
                writer,
                "\x1b[{row};{}H{amber}│ {color}{clean}{}{amber} │",
                left + 1,
                " ".repeat(padding)
            )?;
        }

        write!(
            writer,
            "\x1b[{};{}H{amber}└{border}┘",
            top + panel_height - 1,
            left + 1
        )?;

        let prompt_row = top + panel_height - 2;
        write!(
            writer,
            "\x1b[{prompt_row};{}H{bright}PROCEED? [y/N] ",
            left + 3
        )?;
    } else {
        writeln!(writer, "OPM // SECURITY PROTOCOL")?;
        writeln!(writer, "SECURITY WARNING")?;
        writeln!(writer, "OPERATION: {operation}")?;
        writeln!(writer, "DETECTED RISK: {risk}")?;
        writeln!(writer, "POTENTIAL CONSEQUENCE: {consequence}")?;
        write!(writer, "PROCEED? [y/N] ")?;
    }

    writer.flush()?;

    let mut input = String::new();
    let read_result = reader.read_line(&mut input);

    if caps.is_tty && caps.color {
        write!(writer, "\x1b[0m\x1b[?25h\x1b[?1049l")?;
        writer.flush()?;
    }

    let read = read_result?;
    if read == 0 {
        return Ok(false);
    }

    let answer = input.trim().to_ascii_lowercase();
    let approved = matches!(answer.as_str(), "y" | "yes");

    if approved {
        crate::audio::confirm();
    }

    Ok(approved)
}

/// Prompt the user for explicit yes/no confirmation.
///
/// EOF (0 bytes read) and unrecognized responses always decline for safety.
pub fn prompt_confirmation(
    prompt: &str,
    default_yes: bool,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> io::Result<bool> {
    write!(writer, "{prompt}")?;
    writer.flush()?;

    let mut input = String::new();
    let read = reader.read_line(&mut input)?;
    if read == 0 {
        return Ok(false);
    }

    let answer = input.trim().to_ascii_lowercase();
    if answer.is_empty() {
        return Ok(default_yes);
    }

    let approved = matches!(answer.as_str(), "y" | "yes");
    if approved {
        crate::audio::confirm();
    }
    Ok(approved)
}

/// Live installation dashboard. Core progress events are rendered here,
/// keeping terminal-specific behavior out of opm-core.
pub struct InstallPanel {
    caps: TerminalCaps,
    repository: String,
    completed: Vec<String>,
    current: String,
    detail: String,
    failure: Option<String>,
    critical_failure: Option<(String, String)>,
    success: Option<String>,
    previous_lines: usize,
    last_percent: Option<u8>,
    download_percent: Option<u8>,
    download_detail: String,
    completion_frame: Option<usize>,
    adaptive_progress_color: bool,
    completion_audio: Option<crate::audio::PreloadedCompletion>,
    progress_audio: crate::audio::ProgressAudio,
    ambient_audio: crate::audio::AmbientAudio,
}

impl InstallPanel {
    pub fn new(repository: &str, adaptive_progress_color: bool) -> Self {
        let mut panel = Self {
            caps: TerminalCaps::detect_stderr(),
            repository: repository.to_string(),
            completed: Vec::new(),
            current: "Resolving GitHub release".into(),
            detail: String::new(),
            failure: None,
            critical_failure: None,
            success: None,
            previous_lines: 0,
            last_percent: None,
            download_percent: None,
            download_detail: String::new(),
            completion_frame: None,
            adaptive_progress_color,
            completion_audio: crate::audio::preload_completion(),
            progress_audio: crate::audio::ProgressAudio::new(),
            ambient_audio: crate::audio::AmbientAudio::new(),
        };
        panel.ambient_audio.operation();
        panel.draw();
        panel
    }

    fn next_stage(&mut self, label: &str) {
        if !self.current.is_empty() {
            crate::audio::stage_complete();
            self.completed.push(self.current.clone());
        }
        // Keep operation ambience playing continuously across stages without restarting.
        self.current = label.to_string();
        self.detail.clear();
        self.last_percent = None;
    }

    pub fn update(&mut self, event: InstallProgress) {
        let mut should_draw = true;

        match event {
            InstallProgress::ResolvingRelease => {
                self.current = "Resolving GitHub release".into();
            }
            InstallProgress::FetchingManifest => {
                self.next_stage("Fetching package manifest");
            }
            InstallProgress::FetchingChecksum => {
                self.next_stage("Fetching SHA-256 checksum");
            }
            InstallProgress::Downloading { current, total } => {
                self.progress_audio.update(current);
                if self.current != "Downloading package" {
                    self.next_stage("Downloading package");
                }

                if let Some(total) = total.filter(|n| *n > 0) {
                    let percent = ((current as u128 * 100) / total as u128).min(100) as u8;

                    let previous = self.download_percent.unwrap_or(0);
                    self.download_detail =
                        format!("{} / {}", format_bytes(current), format_bytes(total));

                    if self.last_percent == Some(percent) {
                        return;
                    }

                    self.last_percent = Some(percent);
                    self.detail = self.download_detail.clone();

                    if self.caps.is_tty && !self.caps.reduced_motion && percent > previous {
                        // Interpolate real progress updates into short,
                        // smooth phosphor steps with a moving pixel highlight.
                        const BAR_WIDTH: usize = 20;
                        const FRAME_DELAY_MS: u64 = 14;

                        let frames = ((percent - previous) as usize * 2).clamp(1, 8);

                        for frame in 1..=frames {
                            let intermediate = previous as u16
                                + ((percent - previous) as u16 * frame as u16 / frames as u16);

                            let intermediate = intermediate as u8;
                            let filled = intermediate as usize * BAR_WIDTH / 100;

                            self.download_percent = Some(intermediate);
                            self.completion_frame = Some(filled.min(BAR_WIDTH - 1));

                            self.draw();
                            std::thread::sleep(std::time::Duration::from_millis(FRAME_DELAY_MS));
                        }

                        self.download_percent = Some(percent);
                        self.completion_frame = None;
                        should_draw = false;
                        self.draw();
                    } else {
                        self.download_percent = Some(percent);

                        // Avoid flooding redirected output.
                        if !self.caps.is_tty && percent % 10 != 0 && percent != 100 {
                            should_draw = false;
                        }
                    }
                } else {
                    self.download_detail = format!("{} downloaded", format_bytes(current));
                    self.detail = self.download_detail.clone();
                    if !self.caps.is_tty {
                        should_draw = false;
                    }
                }
            }
            InstallProgress::Verifying => {
                self.next_stage("Verifying SHA-256 checksum");
            }
            InstallProgress::Extracting => {
                self.next_stage("Extracting package archive");
            }
            InstallProgress::Extracted { files } => {
                self.detail = format!("Extracted {files} file(s)");
            }
            InstallProgress::Installing { current, total } => {
                if self.current != "Installing package files" {
                    self.next_stage("Installing package files");
                }
                self.detail = format!("File {current} of {total}");
            }
            InstallProgress::Recording => {
                self.next_stage("Recording installation");
            }
            InstallProgress::Completed {
                name,
                version,
                files,
            } => {
                crate::audio::stage_complete();
                self.ambient_audio.stop();
                self.download_percent = Some(100);
                if self.download_detail.is_empty() {
                    self.download_detail = "Download complete".into();
                }

                if !self.current.is_empty() {
                    self.completed.push(self.current.clone());
                    self.current.clear();
                }
                self.success = Some(format!(
                    "Successfully installed {name} {version} ({files} file(s))"
                ));
            }
        }

        if should_draw {
            self.draw();
        }
    }

    pub fn finish_success(&mut self) {
        self.ambient_audio.stop();
        if let Some(mut audio) = self.completion_audio.take() {
            audio.play();
        } else {
            crate::audio::completion();
        }

        if self.caps.is_tty && !self.caps.reduced_motion && self.success.is_some() {
            // Smooth highlight sweep across the completed progress bar.
            let width = 20;
            for frame in 0..width {
                self.completion_frame = Some(frame);
                self.draw();
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            self.completion_frame = None;
        }

        self.draw();
    }

    pub fn finish_failure(&mut self, error: &str) {
        self.ambient_audio.stop();
        self.failure = Some(error.to_string());
        crate::audio::failure();
        self.draw();
    }

    pub fn finish_critical_failure(&mut self, code: ErrorCode, error: &str, recovery: &str) {
        self.ambient_audio.stop();
        show_critical_failure(code, "PACKAGE INSTALLATION", error, recovery);
    }

    fn draw(&mut self) {
        if !self.caps.is_tty {
            if let Some((error, recovery)) = &self.critical_failure {
                eprintln!("CRITICAL INSTALLATION FAILURE: {error}");
                eprintln!("RECOVERY REQUIRED: {recovery}");
            } else if let Some(error) = &self.failure {
                eprintln!("✖ Installation failed: {error}");
            } else if let Some(success) = &self.success {
                eprintln!("✓ {success}");
            } else if !self.current.is_empty() {
                let detail = if self.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", self.detail)
                };
                eprintln!("◈ {}{}", self.current, detail);
            }
            return;
        }

        let mut b = BoxBuilder::new(self.caps);

        b.top();
        b.row(
            &self
                .caps
                .paint("1;38;5;223", "  OPM // PACKAGE INSTALLATION"),
        );
        b.wrapped_row("  ", &format!("Repository: {}", self.repository), None);
        b.sep();

        // Completed stages use muted phosphor.
        for stage in &self.completed {
            b.wrapped_row("  ", &format!("{} {}", self.caps.ok("✔"), stage), None);
        }

        // Keep the progress bar visible, including at 100%.
        if let Some(percent) = self.download_percent {
            let width = 20usize;
            let filled = percent as usize * width / 100;

            let (full, empty, sheen) = if self.caps.unicode {
                ("█", "░", "▓")
            } else {
                ("#", "-", "=")
            };

            let mut bar_contents = String::new();
            for i in 0..width {
                if self.completion_frame == Some(i) {
                    bar_contents.push_str(sheen);
                } else if i < filled {
                    bar_contents.push_str(full);
                } else {
                    bar_contents.push_str(empty);
                }
            }

            let bar = format!(
                "[{}] {:>3}%  {}",
                bar_contents, percent, self.download_detail
            );

            let bar_color = if percent == 100 {
                Some("1;38;5;114")
            } else if self.adaptive_progress_color {
                if percent >= 70 {
                    Some("1;38;5;153")
                } else if percent >= 30 {
                    Some("1;38;5;75")
                } else {
                    Some("1;38;5;67")
                }
            } else {
                None
            };

            b.wrapped_row("  DOWNLOAD ", &bar, bar_color);
        }

        if !self.current.is_empty() {
            let marker = if self.caps.unicode { "◈" } else { "*" };

            let stage_color =
                if self.current.contains("Verifying") || self.current.contains("checksum") {
                    "1;38;5;136"
                } else {
                    "1;38;5;223"
                };

            b.wrapped_row(
                "  ",
                &format!("{} {}", self.caps.paint(stage_color, marker), self.current),
                None,
            );

            if !self.detail.is_empty() && self.current != "Downloading package" {
                b.wrapped_row("    ", &self.caps.dim(&self.detail), None);
            }
        }

        // Failures use oxidised crimson, with no fake crash effects.
        if let Some((error, recovery)) = &self.critical_failure {
            b.double_sep();
            b.wrapped_row(
                "  ",
                &self.caps.paint("1;38;5;124", "!!! CRITICAL FAILURE !!!"),
                None,
            );
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("1;38;5;223", "INSTALLATION STATE MAY BE INCOMPLETE"),
                None,
            );
            b.sep();
            b.wrapped_row("  ", "OPERATION FAILED", Some("1;38;5;124"));
            b.wrapped_row("  ", error, Some("38;5;223"));
            b.sep();
            b.wrapped_row("  ", "RECOVERY REQUIRED", Some("1;38;5;214"));
            b.wrapped_row("  ", recovery, Some("38;5;223"));
            b.wrapped_row(
                "  ",
                &self.caps.paint(
                    "38;5;245",
                    "Do not retry until the affected files have been inspected.",
                ),
                None,
            );
        } else if let Some(error) = &self.failure {
            b.double_sep();
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("1;38;5;160", "!!! INSTALLATION ABORTED !!!"),
                None,
            );
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("1;38;5;203", "DANGER // OPERATION DID NOT COMPLETE"),
                None,
            );
            b.sep();
            b.wrapped_row("  ", error, Some("38;5;223"));
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("38;5;245", "Inspect the package state before retrying."),
                None,
            );
        }

        // Success uses subdued phosphor rather than bright neon green.
        if let Some(success) = &self.success {
            b.double_sep();
            b.wrapped_row(
                "  ",
                &format!(
                    "{} {}",
                    self.caps.paint("1;38;5;108", "✓"),
                    self.caps.paint("1;38;5;223", success)
                ),
                None,
            );
            b.wrapped_row(
                "  ",
                &self.caps.paint("38;5;245", "OPERATION COMPLETE"),
                None,
            );
        }

        b.bottom();

        let rendered = b.finish();
        let line_count = rendered.lines().count();

        let mut stderr = io::stderr().lock();

        if self.previous_lines > 0 {
            let _ = write!(stderr, "\x1b[{}A\x1b[J", self.previous_lines);
        }

        let _ = writeln!(stderr, "{rendered}");
        self.previous_lines = line_count + 1;
        let _ = stderr.flush();
    }
}

/// Live terminal dashboard for package removal.
pub struct UninstallPanel {
    caps: TerminalCaps,
    name: String,
    current: String,
    detail: String,
    removed: usize,
    missing: usize,
    directories: usize,
    total: usize,
    success: Option<String>,
    failure: Option<String>,
    previous_lines: usize,
    completion_frame: Option<usize>,
    ambient_audio: crate::audio::AmbientAudio,
}

impl UninstallPanel {
    pub fn new(name: &str) -> Self {
        let mut panel = Self {
            caps: TerminalCaps::detect_stderr(),
            name: name.to_string(),
            current: "Inspecting installed package".into(),
            detail: String::new(),
            removed: 0,
            missing: 0,
            directories: 0,
            total: 0,
            success: None,
            failure: None,
            previous_lines: 0,
            completion_frame: None,
            ambient_audio: crate::audio::AmbientAudio::new(),
        };
        panel.ambient_audio.operation();
        panel.draw();
        panel
    }

    pub fn update(&mut self, event: UninstallProgress) {
        match event {
            UninstallProgress::Inspecting { name } => {
                self.name = name;
                self.current = "Inspecting package receipt".into();
                self.detail.clear();
            }
            UninstallProgress::RemovingFile {
                current,
                total,
                path,
            } => {
                self.current = "Removing package-owned files".into();
                self.total = total;
                self.detail = format!("File {current}/{total}: {path}");
            }
            UninstallProgress::CleaningDirectories => {
                self.current = "Cleaning empty directories".into();
                self.detail.clear();
            }
            UninstallProgress::Recording => {
                self.current = "Updating package database".into();
                self.detail = "Removing installed-package record".into();
            }
            UninstallProgress::Completed {
                name,
                version,
                removed,
                missing,
                directories,
            } => {
                self.name = name;
                self.removed = removed;
                self.missing = missing;
                self.directories = directories;
                self.current.clear();
                self.detail.clear();
                self.success = Some(format!("Uninstalled {version}"));
            }
        }
        self.draw();
    }

    pub fn finish_success(&mut self) {
        self.ambient_audio.stop();
        crate::audio::stage_complete();

        if !self.caps.is_tty {
            eprintln!(
                "Removed {}: {} file(s) deleted, {} already missing, {} empty directorie(s) cleaned.",
                self.name, self.removed, self.missing, self.directories
            );
            return;
        }

        if !self.caps.reduced_motion {
            for frame in 0..20 {
                self.completion_frame = Some(frame);
                self.draw();
                std::thread::sleep(Duration::from_millis(16));
            }
            self.completion_frame = None;
        }
        self.draw();
    }

    pub fn finish_failure(&mut self, error: &str) {
        self.ambient_audio.stop();
        self.failure = Some(error.to_string());
        crate::audio::failure();
        self.draw();

        if !self.caps.is_tty {
            eprintln!("Uninstall failed for {}: {error}", self.name);
        }
    }

    fn draw(&mut self) {
        if !self.caps.is_tty {
            return;
        }

        let mut b = BoxBuilder::new(self.caps);
        b.top();
        b.row(
            &self
                .caps
                .paint("1;38;5;160", "  OPM // PACKAGE UNINSTALLATION"),
        );
        b.wrapped_row("  ", &format!("Package: {}", self.name), None);
        b.sep();

        if !self.current.is_empty() {
            let marker = if self.caps.unicode { "◈" } else { "*" };
            b.wrapped_row(
                "  ",
                &format!("{} {}", self.caps.paint("1;38;5;203", marker), self.current),
                None,
            );
        }

        if !self.detail.is_empty() {
            b.wrapped_row("    ", &self.caps.paint("38;5;167", &self.detail), None);
        }

        if self.total > 0 {
            b.wrapped_row(
                "  ",
                &format!(
                    "Files processed: {}/{}",
                    self.removed + self.missing,
                    self.total
                ),
                None,
            );
        }

        if let Some(error) = &self.failure {
            b.double_sep();
            b.wrapped_row(
                "  ",
                &self.caps.paint("1;38;5;160", "!!! UNINSTALL ABORTED !!!"),
                None,
            );
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("1;38;5;203", "DANGER // FILESYSTEM STATE NEEDS ATTENTION"),
                None,
            );
            b.sep();
            b.wrapped_row("  ", error, Some("38;5;223"));
            b.wrapped_row(
                "  ",
                &self.caps.paint(
                    "38;5;245",
                    "Some files or records may remain. Inspect before retrying.",
                ),
                None,
            );
        } else if let Some(success) = &self.success {
            b.double_sep();
            b.wrapped_row(
                "  ",
                &format!("{} {}", self.caps.paint("1;38;5;167", "✓"), success),
                None,
            );
            b.wrapped_row("  ", &format!("Files deleted: {}", self.removed), None);
            b.wrapped_row(
                "  ",
                &format!("Files already missing: {}", self.missing),
                None,
            );
            b.wrapped_row(
                "  ",
                &format!("Empty directories cleaned: {}", self.directories),
                None,
            );
            b.wrapped_row(
                "  ",
                &self
                    .caps
                    .paint("1;38;5;160", "PACKAGE RECORD REMOVED // OPERATION COMPLETE"),
                None,
            );
        }

        if let Some(frame) = self.completion_frame {
            let mut sweep = vec!["─"; 20];
            sweep[frame.min(19)] = "◆";
            b.sep();
            b.wrapped_row("  ", &self.caps.paint("1;38;5;160", &sweep.join("")), None);
        }

        b.bottom();
        let rendered = b.finish();
        let line_count = rendered.lines().count();
        let mut stderr = io::stderr().lock();

        if self.previous_lines > 0 {
            let _ = write!(stderr, "\x1b[{}A\x1b[J", self.previous_lines);
        }

        let _ = writeln!(stderr, "{rendered}");
        self.previous_lines = line_count + 1;
        let _ = stderr.flush();
    }
}

pub struct ProgressBar {
    label: String,
    total: u64,
    last_milestone: u8,
    caps: TerminalCaps,
}

impl ProgressBar {
    pub fn new(label: impl Into<String>, total: u64) -> Self {
        Self {
            label: label.into(),
            total,
            last_milestone: 0,
            caps: TerminalCaps::detect_stderr(),
        }
    }

    pub fn update(&mut self, current: u64, detail: &str) {
        if self.total == 0 {
            return;
        }

        let current = current.min(self.total);
        let percent = ((current as u128 * 100) / self.total as u128) as u8;

        if self.caps.is_tty {
            let filled = (percent as usize * BAR_WIDTH) / 100;
            let empty = BAR_WIDTH - filled;

            if self.caps.color && self.caps.unicode {
                let lead = if filled > 0 && percent < 100 {
                    "▓"
                } else {
                    ""
                };
                let solid = if !lead.is_empty() {
                    filled.saturating_sub(1)
                } else {
                    filled
                };
                let bar = format!(
                    "\x1b[38;5;45m{}\x1b[38;5;82m{lead}\x1b[38;5;238m{}\x1b[0m",
                    "█".repeat(solid),
                    "░".repeat(empty)
                );

                eprint!(
                    "\r\x1b[2K\x1b[1m{}\x1b[0m  [{bar}] \x1b[1;38;5;82m{percent:3}%\x1b[0m  {detail}",
                    self.label
                );
            } else {
                let bar = format!("{}{}", "#".repeat(filled), "-".repeat(empty));
                eprint!("\r{}  [{bar}] {percent:3}%  {detail}", self.label);
            }

            let _ = io::stderr().flush();
        }

        if let Some(milestone) = [10, 30, 50, 70, 90]
            .into_iter()
            .rev()
            .find(|milestone| percent >= *milestone && self.last_milestone < *milestone)
        {
            self.last_milestone = milestone;

            if self.caps.is_tty {
                if self.caps.color && self.caps.unicode {
                    eprintln!(
                        "\n\x1b[38;5;82m✦ {}\x1b[0m",
                        personality::progress_line(milestone)
                    );
                } else {
                    eprintln!("\n* {}", personality::progress_line(milestone));
                }
            }
        }

        if percent == 100 && self.caps.is_tty {
            eprintln!();
        }
    }
}

pub struct Spinner {
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    label: String,
    caps: TerminalCaps,
}

impl Spinner {
    pub fn start(label: &str) -> Self {
        let caps = TerminalCaps::detect_stderr();
        let running = Arc::new(AtomicBool::new(true));

        let thread = if caps.is_tty {
            let flag = Arc::clone(&running);
            let spinner_label = label.to_string();

            Some(thread::spawn(move || {
                let unicode_frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let ascii_frames = ["|", "/", "-", "\\"];
                let mut index = 0;

                while flag.load(Ordering::Relaxed) {
                    if caps.unicode && caps.color {
                        eprint!(
                            "\r\x1b[2K\x1b[38;5;45m{}\x1b[0m {spinner_label}",
                            unicode_frames[index % unicode_frames.len()]
                        );
                    } else if caps.unicode {
                        eprint!(
                            "\r{} {spinner_label}",
                            unicode_frames[index % unicode_frames.len()]
                        );
                    } else {
                        eprint!(
                            "\r[{}] {spinner_label}",
                            ascii_frames[index % ascii_frames.len()]
                        );
                    }

                    let _ = io::stderr().flush();
                    index += 1;
                    thread::sleep(Duration::from_millis(85));
                }
            }))
        } else {
            eprintln!("{label}...");
            None
        };

        Self {
            running,
            thread,
            label: label.to_string(),
            caps,
        }
    }

    pub fn finish(mut self, success: bool) {
        self.running.store(false, Ordering::Relaxed);

        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }

        if self.caps.is_tty {
            if self.caps.color && self.caps.unicode {
                if success {
                    eprintln!("\r\x1b[2K\x1b[38;5;82m✔\x1b[0m {}", self.label);
                } else {
                    eprintln!("\r\x1b[2K\x1b[38;5;203m✖\x1b[0m {}", self.label);
                }
            } else if success {
                eprintln!("\r[OK] {}", self.label);
            } else {
                eprintln!("\r[ERR] {}", self.label);
            }
        } else if success {
            eprintln!("{} complete.", self.label);
        } else {
            eprintln!("{} failed.", self.label);
        }
    }
}

pub fn run_with_spinner(label: &str, command: &mut Command) -> io::Result<Output> {
    if !io::stderr().is_terminal() {
        return command.output();
    }

    let spinner = Spinner::start(label);
    let result = command.output();

    let success = matches!(&result, Ok(output) if output.status.success());
    spinner.finish(success);

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use opm_core::audit::UpstreamReleaseAsset;
    use opm_core::changelog::{ChangelogChanges, PackageChangelog};
    use std::io::Cursor;

    fn sample_plan(changelog: ChangelogStatus, compatible: bool) -> UpdatePlan {
        UpdatePlan {
            status: AuditStatus::UpdateAvailable,
            installed_version: "0.1.0".into(),
            available_version: Some("0.2.0".into()),
            release_title: Some("OPM 0.2.0".into()),
            release_date: Some("2026-12-21".into()),
            release_url: Some("https://github.com/Reingl/OPM/releases/tag/v0.2.0".into()),
            target_os: "android".into(),
            target_arch: "aarch64".into(),
            compatible,
            incompatibility_reason: if compatible {
                None
            } else {
                Some("No compatible build for Android ARM64. Available: Linux x86_64".into())
            },
            available_platforms: if compatible {
                vec!["Android ARM64".into()]
            } else {
                vec!["Linux x86_64".into()]
            },
            asset: if compatible {
                Some(UpstreamReleaseAsset {
                    name: "opm-0.2.0-android-aarch64.tar.gz".into(),
                    size: 4_487_168,
                    download_url: "https://example.com/opm.tar.gz".into(),
                    content_type: None,
                    digest: None,
                })
            } else {
                None
            },
            checksum_asset: None,
            checksum_available: compatible,
            checksum_source: if compatible {
                Some("opm-0.2.0-android-aarch64.tar.gz.sha256".into())
            } else {
                None
            },
            checksum_sha256: if compatible {
                Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into())
            } else {
                None
            },
            changelog,
            error: None,
        }
    }

    fn structured_changelog() -> ChangelogStatus {
        ChangelogStatus::Structured(PackageChangelog {
            format_version: 1,
            package: "opm".into(),
            version: "0.2.0".into(),
            summary: "Transparent self-update preview and verified replacement.".into(),
            changes: ChangelogChanges {
                features: vec!["Dependency resolution".into(), "Changelog preview".into()],
                fixes: vec!["Fixed asset verification".into()],
                improvements: vec!["Faster download progress rendering".into()],
                breaking_changes: vec!["Removed deprecated --legacy flag".into()],
                security: vec!["Hardened archive path validation".into()],
                deprecated: vec!["Old config alias".into()],
                removed: vec!["Unused helper".into()],
                other: vec!["Updated documentation".into()],
            },
        })
    }

    #[test]
    fn renders_all_changelog_sections_and_breaking_warning() {
        let plan = sample_plan(structured_changelog(), true);
        let out = render_update_preview(&plan, &TerminalCaps::plain(62));

        assert!(out.contains("UPDATE AVAILABLE"));
        assert!(out.contains("v0.1.0"));
        assert!(out.contains("v0.2.0"));
        assert!(out.contains("2026-12-21"));
        assert!(out.contains("Android ARM64"));
        assert!(out.contains("opm-0.2.0-android-aarch64.tar.gz"));
        assert!(out.contains("4.28 MB"));
        assert!(out.contains("0123456789ab...89abcdef"));
        assert!(out.contains("ATTENTION: Includes security and breaking changes."));
        assert!(out.contains("[NEW]  NEW FEATURES"));
        assert!(out.contains("[FIX]  BUG FIXES"));
        assert!(out.contains("[IMP]  IMPROVEMENTS"));
        assert!(out.contains("[SEC]  SECURITY FIXES"));
        assert!(out.contains("[BRK]  BREAKING CHANGES"));
        assert!(out.contains("[DEP]  DEPRECATED"));
        assert!(out.contains("[REM]  REMOVED"));
        assert!(out.contains("[OTH]  OTHER CHANGES"));
        assert!(out.contains("Removed deprecated --legacy flag"));
        // Plain mode must emit zero ANSI escape sequences and strictly ASCII chars.
        assert!(!out.contains('\x1b'));
        assert!(out.is_ascii());
    }

    #[test]
    fn rich_mode_contains_ansi_and_unicode_without_emojis() {
        let plan = sample_plan(structured_changelog(), true);
        let out = render_update_preview(&plan, &TerminalCaps::rich(62));

        assert!(out.contains("\x1b["));
        assert!(out.contains('╭'));
        assert!(out.contains('╰'));
        // Verify no emoji codepoints slipped in.
        assert!(out.chars().all(|c| (c as u32) < 0x1F000));
    }

    #[test]
    fn renders_missing_changelog_honestly() {
        let plan = sample_plan(ChangelogStatus::Missing, true);
        let out = render_update_preview(&plan, &TerminalCaps::plain(62));

        assert!(out.contains("RELEASE NOTES UNAVAILABLE"));
        assert!(out.contains("No changes have been fabricated"));
        assert!(!out.contains("NEW FEATURES"));
    }

    #[test]
    fn renders_invalid_changelog_warning() {
        let plan = sample_plan(
            ChangelogStatus::Invalid {
                reason: "Malformed TOML syntax".into(),
                source: "opm-changelog.toml".into(),
            },
            true,
        );
        let out = render_update_preview(&plan, &TerminalCaps::plain(62));

        assert!(out.contains("INVALID OR UNTRUSTED CHANGELOG"));
        assert!(out.contains("Malformed TOML syntax"));
    }

    #[test]
    fn renders_incompatible_platform_warning() {
        let plan = sample_plan(ChangelogStatus::Missing, false);
        let out = render_update_preview(&plan, &TerminalCaps::plain(62));

        assert!(out.contains("[incompatible]"));
        assert!(out.contains("PLATFORM NOT SUPPORTED"));
        assert!(out.contains("Linux x86_64"));
    }

    #[test]
    fn confirmation_prompt_handles_yes_no_enter_and_eof() {
        let mut out = Vec::new();
        assert!(
            prompt_confirmation("Update? [Y/n] ", true, &mut Cursor::new("y\n"), &mut out).unwrap()
        );
        assert!(
            prompt_confirmation("Update? [Y/n] ", true, &mut Cursor::new("\n"), &mut out).unwrap()
        );
        assert!(
            !prompt_confirmation("Update? [Y/n] ", true, &mut Cursor::new("n\n"), &mut out)
                .unwrap()
        );
        assert!(
            !prompt_confirmation(
                "Update? [Y/n] ",
                true,
                &mut Cursor::new("maybe\n"),
                &mut out
            )
            .unwrap()
        );
        // EOF must always decline so non-interactive runs never auto-update without --yes.
        assert!(
            !prompt_confirmation("Update? [Y/n] ", true, &mut Cursor::new(""), &mut out).unwrap()
        );
    }

    #[test]
    fn security_confirmation_requires_explicit_yes() {
        let cases = [
            ("y\n", true),
            ("yes\n", true),
            ("n\n", false),
            ("\n", false),
            ("maybe\n", false),
            ("", false),
        ];

        for (input, expected) in cases {
            let mut output = Vec::new();
            let actual = security_confirmation(
                "Install repository build",
                "Repository is archived and no longer maintained",
                "It may contain unpatched vulnerabilities",
                &mut Cursor::new(input),
                &mut output,
            )
            .unwrap();

            assert_eq!(actual, expected, "unexpected result for {input:?}");
            let rendered = String::from_utf8(output).unwrap();
            assert!(rendered.contains("SECURITY WARNING"));
            assert!(rendered.contains("archived and no longer maintained"));
            assert!(rendered.contains("unpatched vulnerabilities"));
            assert!(rendered.contains("[y/N]"));
        }
    }

    #[test]
    fn box_borders_align_across_ansi_and_plain() {
        let plan = sample_plan(structured_changelog(), true);
        let plain = render_update_preview(&plan, &TerminalCaps::plain(62));
        for line in plain.lines() {
            assert_eq!(visible_len(line), 62, "Misaligned plain line: {line}");
        }

        let rich = render_update_preview(&plan, &TerminalCaps::rich(62));
        for line in rich.lines() {
            assert_eq!(visible_len(line), 62, "Misaligned rich line: {line}");
        }
    }

    #[test]
    fn renders_repo_analysis_with_archived_and_narrow_width() {
        use opm_core::repo_analysis::{
            InspectionData, RepoFileEntry, RepositoryMetadata, RepositorySnapshot,
            analyze_repository,
        };
        use std::collections::BTreeMap;

        let mut file_contents = BTreeMap::new();
        file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n".into(),
        );
        let snap = RepositorySnapshot {
            metadata: RepositoryMetadata {
                owner: "Reingl".into(),
                name: "old-tool".into(),
                description: Some("Archived sample Rust utility".into()),
                archived: true,
                ..RepositoryMetadata::default()
            },
            tree: InspectionData::Available(vec![
                RepoFileEntry {
                    path: "Cargo.toml".into(),
                    is_dir: false,
                    size: 50,
                    executable: false,
                },
                RepoFileEntry {
                    path: "src/main.rs".into(),
                    is_dir: false,
                    size: 50,
                    executable: false,
                },
            ]),
            file_contents,
            latest_release: InspectionData::Available(None),
            latest_commit_date: InspectionData::Available(Some("2024-01-01T00:00:00Z".into())),
            advisories: InspectionData::Available(Vec::new()),
            dependabot_alerts: InspectionData::Available(Vec::new()),
            target_os: "android".into(),
            target_arch: "aarch64".into(),
            reference_date: Some("2026-12-23".into()),
        };

        let report = analyze_repository(&snap);
        let out = render_repo_analysis(&report, &TerminalCaps::plain(40));
        assert!(out.contains("Reingl/old-tool"));
        assert!(out.contains("ARCHIVED REPOSITORY"));
        assert!(out.contains("MAINTENANCE WARNING"));
        assert!(!out.contains('\x1b'));
        assert!(out.is_ascii());
    }

    #[test]
    fn recovery_cancellation_requires_two_presses_and_warns_once() {
        use std::sync::mpsc;

        // 1. No key pressed -> proceeds automatically.
        let (_tx1, rx1) = mpsc::channel();
        let d1 = evaluate_recovery_cancellation(
            &rx1,
            Duration::from_millis(40),
            |_, _| {},
            || {
                panic!("should not warn");
            },
        );
        assert_eq!(d1, RecoveryDecision::Proceed);

        // 2. Single cancel press without confirmation -> warns once, still proceeds.
        let (tx2, rx2) = mpsc::channel();
        let warnings2 = std::cell::Cell::new(0usize);
        tx2.send(RecoveryKey::Cancel).unwrap();
        let d2 = evaluate_recovery_cancellation(
            &rx2,
            Duration::from_millis(50),
            |_, _| {},
            || warnings2.set(warnings2.get() + 1),
        );
        assert_eq!(d2, RecoveryDecision::Proceed);
        assert_eq!(warnings2.get(), 1);

        // 3. Two cancel presses -> warns once, then returns Abort.
        let (tx3, rx3) = mpsc::channel();
        let warnings3 = std::cell::Cell::new(0usize);
        tx3.send(RecoveryKey::Cancel).unwrap();
        tx3.send(RecoveryKey::Cancel).unwrap();
        let d3 = evaluate_recovery_cancellation(
            &rx3,
            Duration::from_millis(200),
            |_, _| {},
            || warnings3.set(warnings3.get() + 1),
        );
        assert_eq!(d3, RecoveryDecision::Abort);
        assert_eq!(warnings3.get(), 1);
    }

    #[test]
    fn ahead_of_release_preview_preserves_artifact_size_and_checksum() {
        let mut plan = sample_plan(ChangelogStatus::Missing, true);
        plan.status = AuditStatus::InstalledVersionNewer;
        plan.installed_version = "0.1.13".into();
        plan.available_version = Some("0.1.12".into());

        let out = render_update_preview(&plan, &TerminalCaps::plain(62));
        assert!(out.contains("AHEAD OF LATEST RELEASE"));
        assert!(out.contains("opm-0.2.0-android-aarch64.tar.gz"));
        assert!(out.contains("4.28 MB"));
        assert!(out.contains("0123456789ab...89abcdef"));
        assert!(out.contains("will not downgrade"));
        for line in out.lines() {
            assert_eq!(visible_len(line), 62, "Misaligned line: {line}");
        }
    }

    #[test]
    fn redact_report_text_masks_github_and_bearer_tokens() {
        let raw = "\
normal diagnostic line
ghp_1234567890abcdefABCDEF1234567890
GITHUB_PAT_11AABBCC_exampletoken
gho_oauthTokenValue
ghs_serverTokenValue
Authorization: Bearer secret-jwt-token
bearer another-secret-token
Cookie: session_id=super-secret-cookie
Set-Cookie: sid=another-secret-cookie; HttpOnly
cookie=inline-secret-cookie
set-cookie=inline-set-cookie
X-API-Key: top-secret-key
Proxy-Authorization: Basic dXNlcjpwYXNz
OPM_GITHUB_TOKEN = \"hidden\"
Password: my-password
safe trailing line";

        let redacted = redact_report_text(raw);
        assert!(redacted.contains("normal diagnostic line"));
        assert!(redacted.contains("safe trailing line"));
        for secret in [
            "ghp_1234567890",
            "GITHUB_PAT_11",
            "gho_oauthTokenValue",
            "ghs_serverTokenValue",
            "secret-jwt-token",
            "another-secret-token",
            "super-secret-cookie",
            "another-secret-cookie",
            "inline-secret-cookie",
            "inline-set-cookie",
            "top-secret-key",
            "dXNlcjpwYXNz",
            "hidden",
            "my-password",
        ] {
            assert!(
                !redacted.contains(secret),
                "Secret leaked in redacted output: {secret}\n{redacted}"
            );
        }
    }
}
