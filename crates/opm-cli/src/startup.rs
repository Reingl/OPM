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
        &[
            "  ╔═╗  ╔═╗  ╔╗ ╔╗",
            "  ║ ║  ╠═╝  ║╚═╝║",
            "  ╚═╝  ╩    ╩   ╩",
        ]
    } else {
        &[
            "  +---+  +---+  |\\ /|",
            "  |   |  +---+  | V |",
            "  +---+  |      +   +",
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

/// Configuration options governing the cinematic TUI startup introduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntroOptions {
    pub enabled: bool,
    pub animation: bool,
    pub sound: bool,
}

impl Default for IntroOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            animation: true,
            sound: true,
        }
    }
}

/// Total duration of the synchronized cinematic startup intro (matches `assets/audio/intro.mp3`).
pub const CINEMATIC_INTRO_MS: u64 = 7400;

/// Big stylized OPM wordmark blocks (3 letters revealed independently for the 4-note motif).
fn logo_letter(index: usize, unicode: bool) -> &'static [&'static str] {
    if unicode {
        match index {
            0 => &["╔═══╗", "║   ║", "║   ║", "╚═══╝"],
            1 => &["╔═══╗", "╠═══╝", "║    ", "╩    "],
            _ => &["╔╗ ╔╗", "║╚═╝║", "║   ║", "╩   ╩"],
        }
    } else {
        match index {
            0 => &["+---+", "|   |", "|   |", "+---+"],
            1 => &["+---+", "+---+", "|    ", "+    "],
            _ => &["|\\ /|", "| V |", "|   |", "+   +"],
        }
    }
}

/// Cleaner symmetrical M glyph with a true central V-valley for the cinematic wordmark.
fn cinematic_wordmark_letter(index: usize, unicode: bool) -> &'static [&'static str] {
    if unicode {
        match index {
            0 => &[" ╔═══╗ ", " ║   ║ ", " ║   ║ ", " ╚═══╝ "],
            1 => &[" ╔═══╗ ", " ║   ║ ", " ╠═══╝ ", " ╩     "],
            _ => &["╔╗   ╔╗", "║╚╗ ╔╝║", "║ ╚═╝ ║", "╩     ╩"],
        }
    } else {
        logo_letter(index, false)
    }
}

/// Deterministic pseudo-random helper for repeatable particles and electrical flicker.
#[inline]
fn intro_hash(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Render a single frame of the cinematic OPM startup introduction at `elapsed_ms`.
///
/// Pure and deterministic so tests can verify every phase, ASCII fallback, `NO_COLOR`,
/// and narrow-terminal safety without sleeping or spawning processes.
pub fn render_cinematic_frame(
    elapsed_ms: u64,
    cols: usize,
    rows: usize,
    version: &str,
    stages: &[BootStage],
    caps: &TerminalCaps,
) -> String {
    let cols = cols.max(30);
    let rows = rows.max(10);
    let color = caps.color;
    let unicode = caps.unicode;
    let mid_r = rows / 2;
    let mid_c = cols / 2;
    let frame_idx = elapsed_ms / 45;

    let mut out = String::with_capacity(cols * rows / 2 + 512);
    let bg = if color { "\x1b[48;5;232m" } else { "" };
    let rst = if color { "\x1b[0m" } else { "" };
    let paint = |buf: &mut String, row: usize, col: usize, code: &str, s: &str| {
        if row == 0 || row > rows || col == 0 || col > cols || s.is_empty() {
            return;
        }
        let max_chars = cols.saturating_sub(col - 1);
        let clipped: String = s.chars().take(max_chars).collect();
        if color && !code.is_empty() {
            buf.push_str(&format!("\x1b[{row};{col}H{bg}\x1b[{code}m{clipped}"));
        } else {
            buf.push_str(&format!("\x1b[{row};{col}H{clipped}"));
        }
    };

    out.push_str(bg);
    out.push_str("\x1b[H\x1b[2J");

    // ------------------------------------------------------------------
    // Phase 1: Darkness & subtle electrical ambience (0..1150 ms)
    // ------------------------------------------------------------------
    if elapsed_ms < 1150 {
        let flicker = (intro_hash(frame_idx) % 7) == 0;
        let pulse_on = (elapsed_ms / 180) % 2 == 0;
        let c_dim = if flicker { "38;5;239" } else { "38;5;235" };
        let corner_tl = if unicode { "┌─" } else { "+-" };
        let corner_tr = if unicode { "─┐" } else { "-+" };
        let corner_bl = if unicode { "└─" } else { "+-" };
        let corner_br = if unicode { "─┘" } else { "-+" };
        paint(&mut out, 2, 2, c_dim, corner_tl);
        paint(&mut out, 2, cols.saturating_sub(2), c_dim, corner_tr);
        paint(&mut out, rows.saturating_sub(1), 2, c_dim, corner_bl);
        paint(
            &mut out,
            rows.saturating_sub(1),
            cols.saturating_sub(2),
            c_dim,
            corner_br,
        );

        // Faint drifting voltage specks in darkness.
        let speck = if unicode { "·" } else { "." };
        for i in 0..8u64 {
            let h = intro_hash(i.wrapping_mul(131).wrapping_add(frame_idx / 3));
            if h % 4 == 0 {
                let r = 2 + (h as usize % rows.saturating_sub(3).max(1));
                let c = 2 + ((h >> 12) as usize % cols.saturating_sub(3).max(1));
                paint(&mut out, r, c, "38;5;236", speck);
            }
        }

        // Subtle center power dot winking awake around 450ms+
        if elapsed_ms >= 380 && (pulse_on || flicker) {
            let dot = if unicode { "◌" } else { "." };
            let c_dot = if elapsed_ms > 850 {
                "38;5;67"
            } else {
                "38;5;238"
            };
            paint(&mut out, mid_r.max(1), mid_c.max(1), c_dot, dot);
        }
        out.push_str(rst);
        return out;
    }

    // ------------------------------------------------------------------
    // Phase 2: CRT signal activation & scanline bloom (1150..2450 ms)
    // ------------------------------------------------------------------
    if elapsed_ms < 2450 {
        let p = (elapsed_ms - 1150) as f32 / 1300.0; // 0..1
        let beam_ch = if unicode { "─" } else { "-" };
        let thick_ch = if unicode { "━" } else { "=" };
        let scan_ch = if unicode { "┄" } else { "-" };

        if p < 0.32 {
            // Horizontal beam snap
            let span = ((cols as f32) * (p / 0.32)).clamp(2.0, cols as f32) as usize;
            let start = mid_c.saturating_sub(span / 2).max(1);
            let beam = thick_ch.repeat(span.min(cols.saturating_sub(start - 1)));
            paint(&mut out, mid_r, start, "1;38;5;153", &beam);
            let core = if unicode { "◈" } else { "*" };
            paint(&mut out, mid_r, mid_c, "1;38;5;231", core);
        } else {
            // Vertical phosphor curtain opening + scanlines + drifting particles
            let vp = ((p - 0.32) / 0.68).clamp(0.0, 1.0);
            let half_h = (((rows as f32) * 0.45) * vp) as usize;
            let top = mid_r.saturating_sub(half_h).max(1);
            let bot = (mid_r + half_h).min(rows);
            let rule_w = cols.saturating_sub(4).max(10);
            let scan_line = scan_ch.repeat(rule_w);
            let beam_line = beam_ch.repeat(rule_w);

            for r in top..=bot {
                if r == top || r == bot {
                    paint(&mut out, r, 3, "38;5;67", &beam_line);
                } else if r % 2 == 0 {
                    paint(&mut out, r, 3, "38;5;234", &scan_line);
                }
            }

            // Brief CRT static shimmer that settles before logo reveal
            let noise_count = ((1.0 - vp) * 18.0) as u64 + 4;
            let glyphs = if unicode {
                &["·", "∙", "░", "┼"][..]
            } else {
                &[".", ":", "+", "-"][..]
            };
            for i in 0..noise_count {
                let h = intro_hash(i.wrapping_mul(73).wrapping_add(frame_idx));
                let r = top + (h as usize % (bot - top + 1).max(1));
                let c = 3 + ((h >> 16) as usize % rule_w.max(1));
                let g = glyphs[(h >> 8) as usize % glyphs.len()];
                let tone = if h % 5 == 0 { "38;5;60" } else { "38;5;237" };
                paint(&mut out, r, c, tone, g);
            }

            // Reticle converging at center
            let spread = (((1.0 - vp) * 12.0) as usize).max(2);
            let sym_l = if unicode { "⟨" } else { "<" };
            let sym_r = if unicode { "⟩" } else { ">" };
            paint(
                &mut out,
                mid_r,
                mid_c.saturating_sub(spread),
                "1;38;5;81",
                sym_l,
            );
            paint(&mut out, mid_r, mid_c + spread, "1;38;5;81", sym_r);
        }

        out.push_str(rst);
        return out;
    }

    // ------------------------------------------------------------------
    // Phase 3 & 4: Machinery, Particles, 4-Note Logo Reveal & Settle (2450..6450 ms)
    // Phase 5: Smooth iris dissolve into TUI dashboard (6450..7400 ms)
    // ------------------------------------------------------------------
    let dissolving = elapsed_ms >= 6450;
    let dissolve_p = if dissolving {
        ((elapsed_ms - 6450) as f32 / 950.0).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Outer subtle CRT frame + scanlines
    let frame_w = cols.saturating_sub(4).min(68);
    let frame_l = cols.saturating_sub(frame_w) / 2 + 1;
    let frame_h = rows.saturating_sub(2).min(18);
    let frame_t = rows.saturating_sub(frame_h) / 2 + 1;
    let frame_b = (frame_t + frame_h.saturating_sub(1)).min(rows);
    let frame_r = (frame_l + frame_w.saturating_sub(1)).min(cols);

    let border_tone = if dissolving && dissolve_p > 0.55 {
        "38;5;235"
    } else if dissolving {
        "38;5;239"
    } else {
        "38;5;60"
    };

    let (tl, tr, bl, br, hz, vt) = if unicode {
        ("┌", "┐", "└", "┘", "─", "│")
    } else {
        ("+", "+", "+", "+", "-", "|")
    };
    let hbar = hz.repeat(frame_w.saturating_sub(2));
    paint(
        &mut out,
        frame_t,
        frame_l,
        border_tone,
        &format!("{tl}{hbar}{tr}"),
    );
    paint(
        &mut out,
        frame_b,
        frame_l,
        border_tone,
        &format!("{bl}{hbar}{br}"),
    );

    if !dissolving || dissolve_p < 0.7 {
        for r in (frame_t + 1)..frame_b {
            paint(&mut out, r, frame_l, border_tone, vt);
            paint(&mut out, r, frame_r, border_tone, vt);
            // Subtle atmospheric horizontal scanline shimmer
            if r % 3 == (frame_idx as usize % 3) && !dissolving {
                let sline = (if unicode { "╌" } else { "-" }).repeat(frame_w.saturating_sub(4));
                paint(&mut out, r, frame_l + 2, "38;5;233", &sline);
            }
        }
    }

    // Animated machinery / rotating corner glyphs (subtle retro-futuristic clockwork)
    if !dissolving || dissolve_p < 0.5 {
        let spin_u = ["◈", "◇", "◎", "◌"];
        let spin_a = ["*", "+", "o", "."];
        let spin = if unicode { &spin_u[..] } else { &spin_a[..] };
        let g = spin[(frame_idx as usize / 3) % spin.len()];
        let g2 = spin[((frame_idx as usize / 3) + 2) % spin.len()];
        paint(&mut out, frame_t + 1, frame_l + 2, "38;5;67", g);
        paint(
            &mut out,
            frame_t + 1,
            frame_r.saturating_sub(2),
            "38;5;67",
            g2,
        );
        paint(
            &mut out,
            frame_b.saturating_sub(1),
            frame_l + 2,
            "38;5;67",
            g2,
        );
        paint(
            &mut out,
            frame_b.saturating_sub(1),
            frame_r.saturating_sub(2),
            "38;5;67",
            g,
        );

        // Ambient drifting particles around the wordmark
        let pchar = if unicode { "·" } else { "." };
        for i in 0..10u64 {
            let drift = (frame_idx / 2).wrapping_add(i * 19);
            let h = intro_hash(i * 97);
            let r = (frame_t + 2)
                + ((h as usize + (drift as usize / 4)) % frame_h.saturating_sub(4).max(1));
            let c = (frame_l + 3) + ((h >> 10) as usize % frame_w.saturating_sub(6).max(1));
            // Keep center wordmark region clean
            let in_center = r >= mid_r.saturating_sub(3)
                && r <= mid_r + 2
                && c >= mid_c.saturating_sub(14)
                && c <= mid_c + 14;
            if !in_center {
                let tone = if i % 3 == 0 { "38;5;60" } else { "38;5;238" };
                paint(&mut out, r, c, tone, pchar);
            }
        }
    }

    // 4-note synchronized OPM wordmark reveal:
    //   2450ms -> Note 1 (D3): O illuminates
    //   3150ms -> Note 2 (F3): P illuminates
    //   3850ms -> Note 3 (C4): M illuminates
    //   4650ms -> Note 4 (A3): Full bloom + eerie shadow echo + subtitle
    let show_o = elapsed_ms >= 2450;
    let show_p = elapsed_ms >= 3150;
    let show_m = elapsed_ms >= 3850;
    let full_bloom = elapsed_ms >= 4650;

    let use_big = cols >= 38 && rows >= 14;
    if use_big {
        let letter_w = if unicode { 7 } else { 5 };
        let gap = 2;
        let total_w = letter_w * 3 + gap * 2;
        let start_c = cols.saturating_sub(total_w) / 2 + 1;
        let logo_top = mid_r.saturating_sub(3).max(frame_t + 1);

        let reveals = [(show_o, 2450u64), (show_p, 3150u64), (show_m, 3850u64)];

        for (idx, (visible, start_ms)) in reveals.iter().enumerate() {
            if !*visible {
                continue;
            }
            let age = elapsed_ms.saturating_sub(*start_ms);
            let tone = if dissolving {
                if dissolve_p > 0.6 {
                    "38;5;238"
                } else {
                    "38;5;67"
                }
            } else if full_bloom {
                // Gentle eerie phosphor pulse on settle
                if (elapsed_ms / 420) % 2 == 0 {
                    "1;38;5;153"
                } else {
                    "1;38;5;195"
                }
            } else if age < 140 {
                "1;38;5;231"
            } else if age < 320 {
                "1;38;5;153"
            } else {
                "1;38;5;111"
            };

            let col = start_c + idx * (letter_w + gap);
            let glyph_lines = cinematic_wordmark_letter(idx, unicode);
            for (row_off, gline) in glyph_lines.iter().enumerate() {
                // Subtle unsettling crimson/violet echo flash briefly at bloom
                if full_bloom && !dissolving && elapsed_ms < 4950 && row_off < 3 {
                    paint(&mut out, logo_top + row_off, col + 1, "38;5;53", gline);
                }
                paint(&mut out, logo_top + row_off, col, tone, gline);
            }
        }

        // Subtitle & version reveal synced to Note 4 (4650ms)
        if full_bloom && !dissolving {
            let sub = format!("OPEN PACKAGE MANAGER  //  v{version}");
            let sub_c = cols.saturating_sub(sub.len()) / 2 + 1;
            let sub_r = (logo_top + 5).min(frame_b.saturating_sub(2));
            let sub_tone = if elapsed_ms < 5100 {
                "38;5;67"
            } else {
                "38;5;250"
            };
            paint(&mut out, sub_r, sub_c, sub_tone, &sub);

            // Real compact status summary line (no fake checks!)
            if elapsed_ms >= 5250 && !stages.is_empty() {
                let ok_count = stages.iter().filter(|s| s.ok).count();
                let real_status =
                    format!("SYS READY: {ok_count}/{} subsystems verified", stages.len());
                let sr = (sub_r + 1).min(frame_b.saturating_sub(1));
                let sc = cols.saturating_sub(real_status.len()) / 2 + 1;
                paint(&mut out, sr, sc, "38;5;114", &real_status);
            }
        }
    } else {
        // Ultra-compact narrow-terminal layout
        let word = match (show_o, show_p, show_m) {
            (true, true, true) => "O  P  M",
            (true, true, false) => "O  P",
            (true, false, false) => "O",
            _ => "",
        };
        let wc = cols.saturating_sub(word.len()) / 2 + 1;
        paint(&mut out, mid_r, wc, "1;38;5;153", word);
        if full_bloom && !dissolving {
            let sub = format!("OPM v{version}");
            let sc = cols.saturating_sub(sub.len()) / 2 + 1;
            paint(&mut out, mid_r + 1, sc, "38;5;250", &sub);
        }
    }

    // Subtle skip hint at bottom edge (never clutters the artwork)
    if !dissolving {
        let hint = "[Enter / Esc] Skip";
        let hc = cols.saturating_sub(hint.len()) / 2 + 1;
        paint(&mut out, rows, hc, "38;5;239", hint);
    }

    out.push_str(rst);
    out
}

/// Check non-blockingly whether the user pressed `Esc` or `Enter` to skip the intro.
fn poll_skip_key() -> bool {
    #[cfg(unix)]
    {
        use std::io::Read;
        // Poll fd 0 using POSIX `libc`-free shell? Wait: avoid spawning per frame.
        // We set `stty min 0 time 0` inside the intro temporarily so read() is non-blocking!
        let mut buf = [0u8; 8];
        if let Ok(n) = io::stdin().read(&mut buf) {
            if n > 0 {
                return buf[..n]
                    .iter()
                    .any(|b| matches!(*b, 0x1b | 0x0d | 0x0a | 0x03));
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Play the full cinematic OPM startup introduction (called ONLY by `opm tui`).
///
/// - Synchronizes ~7.4s animation with `assets/audio/intro.mp3` via existing `audio` engine.
/// - Independently respects `intro_enabled`, `intro_animation`, `intro_sound`, `--no-audio`,
///   `NO_COLOR`, and reduced-motion.
/// - Skippable at any time with `Esc` or `Enter`, immediately halting intro audio.
pub fn play_cinematic_intro(
    version: &str,
    stages: &[BootStage],
    caps: &TerminalCaps,
    opts: IntroOptions,
    no_audio_override: bool,
) -> bool {
    if !opts.enabled {
        return false;
    }

    let play_sound = opts.sound && !no_audio_override;
    let animate = opts.animation && caps.is_tty && !caps.reduced_motion;

    // Non-TTY / reduced-motion / animation disabled: show crisp static intro frame cleanly.
    if !animate {
        if !caps.is_tty {
            let _ = writeln!(
                io::stderr(),
                "{}",
                render_boot_summary(version, stages, caps)
            );
            return false;
        }
        let mut intro_audio = crate::audio::IntroAudioGuard::start(play_sound);
        let (cols, rows) = query_terminal_size();
        let frame = render_cinematic_frame(5400, cols, rows, version, stages, caps);
        let mut out = io::stdout().lock();
        let _ = write!(out, "{frame}");
        let _ = out.flush();
        drop(out);

        let wait_ms = if play_sound { 2600 } else { 450 };
        let skipped = wait_skippable(wait_ms);
        intro_audio.stop();
        return skipped;
    }

    let (cols, rows) = query_terminal_size();

    // Temporarily switch tty to non-blocking reads (`min 0 time 0`) for instant Esc/Enter skip.
    #[cfg(unix)]
    let saved_nonblock = std::process::Command::new("stty")
        .arg("-g")
        .stdin(std::process::Stdio::inherit())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    #[cfg(unix)]
    if saved_nonblock.is_some() {
        let _ = std::process::Command::new("stty")
            .args(["-echo", "-icanon", "min", "0", "time", "0"])
            .stdin(std::process::Stdio::inherit())
            .status();
    }

    let mut intro_audio = crate::audio::IntroAudioGuard::start(play_sound);
    let started = std::time::Instant::now();
    let frame_step = Duration::from_millis(50);
    let mut skipped = false;

    loop {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= CINEMATIC_INTRO_MS {
            break;
        }
        if poll_skip_key() {
            skipped = true;
            break;
        }

        let frame = render_cinematic_frame(elapsed, cols, rows, version, stages, caps);
        {
            let mut out = io::stdout().lock();
            let _ = out.write_all(frame.as_bytes());
            let _ = out.flush();
        }
        thread::sleep(frame_step);
    }

    // Stop intro audio immediately before handing off to TUI dashboard & ambience.
    intro_audio.stop();

    #[cfg(unix)]
    if let Some(ref st) = saved_nonblock {
        let _ = std::process::Command::new("stty")
            .arg(st)
            .stdin(std::process::Stdio::inherit())
            .status();
    }

    let _ = write!(io::stdout(), "\x1b[0m\x1b[2J\x1b[H");
    let _ = io::stdout().flush();
    skipped
}

fn wait_skippable(duration_ms: u64) -> bool {
    #[cfg(unix)]
    let saved = std::process::Command::new("stty")
        .arg("-g")
        .stdin(std::process::Stdio::inherit())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    #[cfg(unix)]
    if saved.is_some() {
        let _ = std::process::Command::new("stty")
            .args(["-echo", "-icanon", "min", "0", "time", "0"])
            .stdin(std::process::Stdio::inherit())
            .status();
    }

    let start = std::time::Instant::now();
    let mut skipped = false;
    while start.elapsed().as_millis() < duration_ms as u128 {
        if poll_skip_key() {
            skipped = true;
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }

    #[cfg(unix)]
    if let Some(ref st) = saved {
        let _ = std::process::Command::new("stty")
            .arg(st)
            .stdin(std::process::Stdio::inherit())
            .status();
    }
    skipped
}

/// Run the atmospheric OPM boot sequence inside an interactive alternate screen (for the TUI).
///
/// Superseded by `play_cinematic_intro` for the default TUI launch; retained for callers/tests.
#[allow(dead_code)]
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

    #[test]
    fn cinematic_intro_renders_all_phases_plain_narrow_and_rich() {
        let stages = vec![
            BootStage::ok("Terminal", "color / unicode"),
            BootStage::ok("Backend", "pkg (Termux)"),
        ];
        let rich = TerminalCaps::rich(62);
        let plain = TerminalCaps::plain(40);

        // Phase 1: Darkness
        let p1 = render_cinematic_frame(300, 80, 24, "0.1.13", &stages, &rich);
        assert!(p1.contains("\x1b[48;5;232m"));

        // Phase 2: CRT beam snap
        let p2 = render_cinematic_frame(1300, 80, 24, "0.1.13", &stages, &rich);
        assert!(p2.contains('━'));

        // Phase 3: 4-note logo bloom + real status line
        let p3 = render_cinematic_frame(5400, 80, 24, "0.1.13", &stages, &rich);
        assert!(p3.contains("OPEN PACKAGE MANAGER"));
        assert!(p3.contains("2/2 subsystems verified"));
        assert!(p3.contains("[Enter / Esc] Skip"));

        // Plain / NO_COLOR / narrow fallback must emit zero color SGR codes
        let p_plain = render_cinematic_frame(5400, 36, 12, "0.1.13", &stages, &plain);
        assert!(!p_plain.contains("38;5;"));
        assert!(!p_plain.contains("48;5;"));
        assert!(p_plain.contains("O  P  M"));

        // Phase 5: iris dissolve clears skip hint
        let p5 = render_cinematic_frame(7000, 80, 24, "0.1.13", &stages, &rich);
        assert!(!p5.contains("[Enter / Esc] Skip"));
    }
}
