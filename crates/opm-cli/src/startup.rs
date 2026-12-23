//! OPM original startup sequence, boot animation, and state-driven transitions.
//!
//! Design principles:
//! - PlayStation 1/2 nocturnal atmosphere with PlayStation 3/4 polish.
//! - Every displayed boot stage corresponds to actual initialization work; no fabricated progress.
//! - Restrained, smooth timing; instant static output in reduced-motion or non-TTY modes.
//! - Never delays or corrupts non-interactive or scripted CLI output.

use crate::icons::Icon;
use crate::terminal::{PanelTone, TerminalCaps};
use std::io::{self, Write};
use std::thread;
use std::time::Duration;

/// Distinct lifecycle state transitions communicated visually across CLI and TUI.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionState {
    Initializing,
    Ready,
    Working,
    Completed,
    Failed,
    SecurityWarning,
    Recovery,
    Restored,
    RecoveryFailure,
}

impl TransitionState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Initializing => "INITIALIZING",
            Self::Ready => "READY",
            Self::Working => "WORKING",
            Self::Completed => "COMPLETED",
            Self::Failed => "FAILED",
            Self::SecurityWarning => "SECURITY WARNING",
            Self::Recovery => "RECOVERY IN PROGRESS",
            Self::Restored => "RESTORED",
            Self::RecoveryFailure => "RECOVERY FAILURE",
        }
    }

    pub const fn tone(self) -> PanelTone {
        match self {
            Self::Initializing | Self::Working => PanelTone::Info,
            Self::Ready | Self::Completed | Self::Restored => PanelTone::Success,
            Self::Failed => PanelTone::Error,
            Self::SecurityWarning => PanelTone::Warning,
            Self::Recovery => PanelTone::Recovery,
            Self::RecoveryFailure => PanelTone::RecoveryFailure,
        }
    }

    pub const fn icon(self) -> Icon {
        match self {
            Self::Initializing | Self::Working => Icon::Progress,
            Self::Ready | Self::Completed | Self::Restored => Icon::Success,
            Self::Failed => Icon::Error,
            Self::SecurityWarning => Icon::Security,
            Self::Recovery => Icon::Recovery,
            Self::RecoveryFailure => Icon::Blocked,
        }
    }
}

/// Real status recorded for a single initialization stage during startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootStage {
    pub name: &'static str,
    pub detail: String,
    pub ok: bool,
}

impl BootStage {
    pub fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            detail: detail.into(),
            ok: true,
        }
    }

    pub fn warn(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            detail: detail.into(),
            ok: false,
        }
    }
}

/// Original OPM wordmark lines (unicode-clean and ASCII-safe).
pub fn logo_lines(unicode: bool) -> &'static [&'static str] {
    if unicode {
        &["  ╔═╗  ╔═╗  ╔╦╗", "  ║ ║  ╠═╝  ║║║", "  ╚═╝  ╩    ╩ ╩"]
    } else {
        &[
            "  +---+  +---+  +-+-+",
            "  |   |  +---+  | | |",
            "  +---+  |      + + +",
        ]
    }
}

/// Render a compact CLI identity banner (fast, no sleep, zero interference on non-TTY).
pub fn render_cli_banner(version: &str, subtitle: &str, caps: &TerminalCaps) -> String {
    let brand = Icon::Brand.glyph(caps.unicode);
    if subtitle.is_empty() {
        format!(
            "{} {} {}  {}",
            caps.accent_text(brand),
            caps.bold_text("OPM"),
            caps.dim_text(&format!("v{version}")),
            caps.dim_text("Open Package Manager")
        )
    } else {
        format!(
            "{} {} {}  {}  {}",
            caps.accent_text(brand),
            caps.bold_text("OPM"),
            caps.dim_text(&format!("v{version}")),
            caps.dim_text("//"),
            caps.cyan(subtitle)
        )
    }
}

/// Render a state transition line (e.g. `WORKING -> COMPLETED`, `FAILURE -> RECOVERY`).
pub fn render_transition(
    from: TransitionState,
    to: TransitionState,
    caps: &TerminalCaps,
) -> String {
    let arrow = Icon::Arrow.glyph(caps.unicode);
    let to_glyph = to.icon().compact(caps.unicode);
    let to_label = format!("{to_glyph} {}", to.label());
    let styled_to = match to.tone() {
        PanelTone::Neutral => caps.bold_text(&to_label),
        PanelTone::Info => caps.cyan(&to_label),
        PanelTone::Success => caps.ok_text(&to_label),
        PanelTone::Warning => caps.warn_text(&to_label),
        PanelTone::Error => caps.err_text(&to_label),
        PanelTone::Recovery => caps.blue_recovery(&to_label),
        PanelTone::RecoveryFailure => caps.crimson(&to_label),
    };
    format!(
        "{}  {}  {styled_to}",
        caps.dim_text(from.label()),
        caps.accent_text(arrow)
    )
}

/// Render a static reduced-motion or plain boot summary showing real stages.
pub fn render_boot_summary(version: &str, stages: &[BootStage], caps: &TerminalCaps) -> String {
    let mut out = String::new();
    for line in logo_lines(caps.unicode) {
        out.push_str(&caps.accent_text(line));
        out.push('\n');
    }
    out.push_str(&format!(
        "  {}  {}\n",
        caps.bold_text(&format!("OPM v{version}")),
        caps.dim_text("OPEN PACKAGE MANAGER")
    ));
    let rule = if caps.unicode { "─" } else { "-" };
    out.push_str(&caps.border_text(&rule.repeat(caps.width.min(54))));
    out.push('\n');
    for stage in stages {
        let (icon, label) = if stage.ok {
            (
                Icon::Success,
                caps.ok_text(Icon::Success.compact(caps.unicode)),
            )
        } else {
            (
                Icon::Warning,
                caps.warn_text(Icon::Warning.compact(caps.unicode)),
            )
        };
        let _ = icon;
        out.push_str(&format!(
            "  {label} {:<16} {}\n",
            caps.bold_text(stage.name),
            caps.dim_text(&stage.detail)
        ));
    }
    out.push_str(&format!(
        "  {}\n",
        render_transition(TransitionState::Initializing, TransitionState::Ready, caps)
    ));
    out
}

/// Run the atmospheric OPM boot sequence inside an interactive alternate screen (for the TUI).
///
/// In reduced-motion, non-TTY, or `TERM=dumb` environments, prints/returns immediately
/// without artificial delays or escape-sequence animations while preserving every real stage.
pub fn play_tui_boot_sequence(version: &str, stages: &[BootStage], caps: &TerminalCaps) {
    if !caps.is_tty || !caps.color || caps.reduced_motion {
        // Static clear transition — no sleeps, no full-screen animation.
        let _ = writeln!(
            io::stderr(),
            "{}",
            render_boot_summary(version, stages, caps)
        );
        return;
    }

    let (cols, rows) = query_terminal_size();
    let mut out = io::stdout().lock();

    let bg = "\x1b[48;5;233m";
    let logo_fade = [
        "\x1b[38;5;238m",
        "\x1b[38;5;60m",
        "\x1b[38;5;67m",
        "\x1b[1;38;5;153m",
    ];
    let logo = logo_lines(caps.unicode);
    let total_content_height = logo.len() + 4 + stages.len() + 2;
    let start_row = rows.saturating_sub(total_content_height) / 2 + 1;
    let panel_width = 48usize.min(cols.saturating_sub(4));
    let left_col = cols.saturating_sub(panel_width) / 2 + 1;

    let _ = write!(out, "\x1b[?25l{bg}\x1b[2J\x1b[H");
    let _ = out.flush();

    // 1. Subtle nocturnal wordmark fade-in.
    for color in logo_fade {
        for (i, line) in logo.iter().enumerate() {
            let r = start_row + i;
            let pad = panel_width.saturating_sub(line.chars().count()) / 2;
            let _ = write!(
                out,
                "\x1b[{r};{}H{bg}{color}{}{line}",
                left_col,
                " ".repeat(pad)
            );
        }
        let _ = out.flush();
        thread::sleep(Duration::from_millis(55));
    }

    // 2. Subtitle and quiet divider sweep.
    let title_row = start_row + logo.len() + 1;
    let subtitle = format!("OPM v{version}  //  OPEN PACKAGE MANAGER");
    let sub_pad = panel_width.saturating_sub(subtitle.len()) / 2;
    let _ = write!(
        out,
        "\x1b[{title_row};{}H{bg}\x1b[38;5;248m{}{subtitle}",
        left_col,
        " ".repeat(sub_pad)
    );
    let rule_row = title_row + 1;
    let bar_char = if caps.unicode { "─" } else { "-" };
    let sweep_steps = 8usize;
    for s in 1..=sweep_steps {
        let len = (panel_width * s) / sweep_steps;
        let pad = (panel_width - len) / 2;
        let _ = write!(
            out,
            "\x1b[{rule_row};{}H{bg}\x1b[38;5;67m{}{}",
            left_col + pad,
            bar_char.repeat(len),
            ""
        );
        let _ = out.flush();
        thread::sleep(Duration::from_millis(18));
    }

    // 3. Real initialization stages revealed one by one.
    let stage_start = rule_row + 2;
    for (idx, stage) in stages.iter().enumerate() {
        let r = stage_start + idx;
        if r >= rows.saturating_sub(2) {
            break;
        }
        let mark = if stage.ok {
            format!("\x1b[1;38;5;114m{}", Icon::Success.compact(caps.unicode))
        } else {
            format!("\x1b[1;38;5;221m{}", Icon::Warning.compact(caps.unicode))
        };
        let detail_limit = panel_width.saturating_sub(20);
        let detail: String = stage.detail.chars().take(detail_limit).collect();
        let _ = write!(
            out,
            "\x1b[{r};{}H{bg}  {mark} \x1b[38;5;252m{:<15}\x1b[38;5;244m{detail}",
            left_col, stage.name
        );
        let _ = out.flush();
        thread::sleep(Duration::from_millis(50));
    }

    // 4. Transition into READY.
    let ready_row = stage_start + stages.len() + 1;
    if ready_row < rows {
        let trans = render_transition(TransitionState::Initializing, TransitionState::Ready, caps);
        let _ = write!(out, "\x1b[{ready_row};{}H{bg}  {trans}", left_col);
        let _ = out.flush();
        thread::sleep(Duration::from_millis(160));
    }

    let _ = write!(out, "\x1b[0m");
    let _ = out.flush();
}

/// Detect live terminal size (columns, rows) with safe fallbacks.
pub fn query_terminal_size() -> (usize, usize) {
    #[cfg(unix)]
    {
        if let Ok(output) = std::process::Command::new("stty")
            .arg("size")
            .stdin(std::process::Stdio::inherit())
            .output()
        {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut parts = text.split_whitespace();
                if let (Some(r), Some(c)) = (parts.next(), parts.next()) {
                    if let (Ok(rows), Ok(cols)) = (r.parse::<usize>(), c.parse::<usize>()) {
                        if rows >= 10 && cols >= 30 {
                            return (cols, rows);
                        }
                    }
                }
            }
        }
    }

    let cols = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(80)
        .max(30);
    let rows = std::env::var("LINES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(24)
        .max(10);
    (cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_summary_includes_all_real_stages_and_ascii_fallback() {
        let stages = vec![
            BootStage::ok("Terminal", "plain ASCII"),
            BootStage::ok("Config", "loaded defaults"),
            BootStage::ok("Audio", "disabled (--no-audio)"),
            BootStage::ok("Backend", "pkg (Termux)"),
        ];
        let caps = TerminalCaps::plain(62);
        let summary = render_boot_summary("0.1.3", &stages, &caps);
        assert!(summary.contains("OPM v0.1.3"));
        assert!(summary.contains("Terminal"));
        assert!(summary.contains("Config"));
        assert!(summary.contains("Audio"));
        assert!(summary.contains("Backend"));
        assert!(summary.contains("INITIALIZING"));
        assert!(summary.contains("READY"));
        assert!(!summary.contains('\x1b'));
        assert!(summary.is_ascii());
    }

    #[test]
    fn transition_states_preserve_distinct_semantic_tones() {
        assert_eq!(TransitionState::Recovery.tone(), PanelTone::Recovery);
        assert_eq!(
            TransitionState::RecoveryFailure.tone(),
            PanelTone::RecoveryFailure
        );
        assert_eq!(TransitionState::Failed.tone(), PanelTone::Error);
        assert_eq!(TransitionState::SecurityWarning.tone(), PanelTone::Warning);
        assert_eq!(TransitionState::Completed.tone(), PanelTone::Success);
        assert_eq!(TransitionState::Working.tone(), PanelTone::Info);

        let caps = TerminalCaps::rich(62);
        let rec = render_transition(TransitionState::Failed, TransitionState::Recovery, &caps);
        let rec_fail = render_transition(
            TransitionState::Recovery,
            TransitionState::RecoveryFailure,
            &caps,
        );
        assert_ne!(rec, rec_fail);
        assert!(rec.contains("RECOVERY IN PROGRESS"));
        assert!(rec_fail.contains("RECOVERY FAILURE"));
    }

    #[test]
    fn cli_banner_works_in_plain_and_rich_modes() {
        let plain = render_cli_banner("0.1.2", "opm sys", &TerminalCaps::plain(62));
        assert!(plain.contains("OPM v0.1.2"));
        assert!(plain.contains("opm sys"));
        assert!(!plain.contains('\x1b'));
        assert!(plain.is_ascii());
    }
}
