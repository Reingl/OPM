use opm_core::audit::{AuditStatus, ReleaseChanges};
use opm_core::personality;
use opm_core::self_update::{ChangelogStatus, UpdatePlan, format_bytes, platform_display_name};
use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::process::{Command, Output};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const BAR_WIDTH: usize = 32;
const DEFAULT_BOX_WIDTH: usize = 62;
const MIN_BOX_WIDTH: usize = 46;
const MAX_BOX_WIDTH: usize = 74;

/// Detected terminal capabilities governing ANSI color, Unicode glyphs, and box width.
#[derive(Debug, Clone, Copy)]
pub struct TerminalCaps {
    pub is_tty: bool,
    pub color: bool,
    pub unicode: bool,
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
        let term = env::var("TERM").unwrap_or_default();
        let is_dumb = term.eq_ignore_ascii_case("dumb");
        let no_color = env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let force_ascii =
            env::var("OPM_ASCII").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        let color = is_tty && !is_dumb && !no_color;

        let locale = env::var("LC_ALL")
            .or_else(|_| env::var("LC_CTYPE"))
            .or_else(|_| env::var("LANG"))
            .unwrap_or_default()
            .to_ascii_lowercase();

        let utf8_locale = locale.contains("utf-8") || locale.contains("utf8");
        let modern_term = !term.is_empty() && !is_dumb;
        let is_termux = env::var_os("TERMUX_VERSION").is_some()
            || env::var("PREFIX").is_ok_and(|p| p.contains("com.termux"));

        let unicode =
            !is_dumb && !force_ascii && (utf8_locale || is_termux || (is_tty && modern_term));

        let width = env::var("COLUMNS")
            .ok()
            .and_then(|val| val.trim().parse::<usize>().ok())
            .map(|cols| cols.saturating_sub(2).clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH))
            .unwrap_or(DEFAULT_BOX_WIDTH);

        Self {
            is_tty,
            color,
            unicode,
            width,
        }
    }

    #[cfg(test)]
    pub fn plain(width: usize) -> Self {
        Self {
            is_tty: false,
            color: false,
            unicode: false,
            width: width.clamp(MIN_BOX_WIDTH, MAX_BOX_WIDTH),
        }
    }

    #[cfg(test)]
    pub fn rich(width: usize) -> Self {
        Self {
            is_tty: true,
            color: true,
            unicode: true,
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

    fn border(&self, text: &str) -> String {
        self.paint("38;5;67", text)
    }

    fn accent(&self, text: &str) -> String {
        self.paint("1;38;5;51", text)
    }

    fn ok(&self, text: &str) -> String {
        self.paint("1;38;5;82", text)
    }

    fn warn(&self, text: &str) -> String {
        self.paint("1;38;5;214", text)
    }

    fn err(&self, text: &str) -> String {
        self.paint("1;38;5;203", text)
    }

    fn dim(&self, text: &str) -> String {
        self.paint("38;5;244", text)
    }

    fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }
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
        if asset.size > 0 {
            b.kv("Download", &format_bytes(asset.size));
        }
    }

    if plan.compatible {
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

/// Play a short, smooth completion sweep on capable terminals and print the summary card.
pub fn show_completion_animation(
    old_version: &str,
    new_version: &str,
    sha256: &str,
    elapsed_seconds: f64,
    caps: &TerminalCaps,
) {
    if caps.is_tty && caps.color && caps.unicode {
        let steps = 16usize;
        let width = 28usize;
        for step in 0..=steps {
            let filled = (step * width) / steps;
            let empty = width - filled;
            let bar = format!(
                "\x1b[38;5;45m{}\x1b[38;5;82m{}\x1b[38;5;238m{}\x1b[0m",
                "█".repeat(filled.saturating_sub(1)),
                if filled > 0 { "▓" } else { "" },
                "░".repeat(empty)
            );
            let label = if step < steps {
                "Finalizing update"
            } else {
                "Update verified! "
            };
            eprint!("\r\x1b[2K  \x1b[1;38;5;51m::\x1b[0m {label}  [{bar}]");
            let _ = io::stderr().flush();
            thread::sleep(Duration::from_millis(22));
        }
        eprintln!("\r\x1b[2K");
    }

    println!(
        "{}",
        render_completion_card(old_version, new_version, sha256, elapsed_seconds, caps)
    );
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

    Ok(matches!(answer.as_str(), "y" | "yes"))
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
        assert!(out.contains("4.28 MB"));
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
}
