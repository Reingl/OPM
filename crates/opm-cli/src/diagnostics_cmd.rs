//! CLI handlers for `opm doctor`, `opm audit`, `opm repair`, `opm cache`, `opm clean`, and `opm logs`.

use crate::icons::Icon;
use crate::terminal::{self, PanelTone, TerminalCaps};
use anyhow::{Context, Result, bail};
use opm_config::OpmConfig;
use opm_core::diagnostics::{
    CheckStatus, DoctorContext, clean_stale_entries, execute_repairs, inspect_cache, list_logs,
    plan_repairs, run_audit, run_doctor,
};
use std::fs;
use std::path::Path;

pub fn cmd_doctor(
    config: &OpmConfig,
    config_path: Option<&Path>,
    install_root: &Path,
) -> Result<()> {
    let caps = TerminalCaps::detect_stdout();
    let exe = std::env::current_exe().ok();
    let data_dir = opm_core::paths::data_dir();
    let env_audio_dir = std::env::var("OPM_AUDIO_DIR").ok();
    let cwd = std::env::current_dir().ok();

    let report = run_doctor(&DoctorContext {
        opm_version: env!("CARGO_PKG_VERSION"),
        executable: exe.as_deref(),
        config,
        config_path,
        install_root,
        data_dir: &data_dir,
        env_audio_dir: env_audio_dir.as_deref(),
        cwd: cwd.as_deref(),
    });

    println!(
        "{}",
        terminal::render_header("OPM DOCTOR", "System & Ecosystem Diagnostics", &caps)
    );
    for check in &report.checks {
        let (icon, tone) = match check.status {
            CheckStatus::Ok => (Icon::Success, PanelTone::Success),
            CheckStatus::Warning => (Icon::Warning, PanelTone::Warning),
            CheckStatus::Error => (Icon::Error, PanelTone::Error),
        };
        let badge = terminal::render_status_badge(icon, check.status.label(), tone, &caps);
        println!("  {badge}  {:<18} {}", check.name, check.summary);
        for detail in &check.details {
            println!("         {} {}", caps.dim_text("->"), detail);
        }
    }

    println!();
    println!(
        "Summary: {} warning(s), {} error(s).",
        report.warning_count(),
        report.error_count()
    );
    if report.has_errors() {
        crate::audio::failure();
        bail!("opm doctor detected error(s) requiring attention.");
    }
    Ok(())
}

pub fn cmd_audit(install_root: &Path) -> Result<()> {
    let report = run_audit(install_root).map_err(anyhow::Error::msg)?;
    if report.packages.is_empty() && report.errors.is_empty() {
        println!(
            "No OPM-managed packages installed in {}.",
            install_root.display()
        );
        return Ok(());
    }

    for pkg in &report.packages {
        let status = if pkg.is_ok() { "OK" } else { "FAILED" };
        println!(
            "[{status}] {} {} ({}/{} files OK, receipt={})",
            pkg.name,
            pkg.version,
            pkg.ok_files,
            pkg.checked_files,
            if pkg.receipt_present {
                "present"
            } else {
                "missing"
            }
        );
        if !pkg.missing_files.is_empty() {
            println!("  missing: {}", pkg.missing_files.join(", "));
        }
        if !pkg.modified_files.is_empty() {
            println!("  modified: {}", pkg.modified_files.join(", "));
        }
        if !pkg.symlink_violations.is_empty() {
            println!(
                "  unexpected symlinks: {}",
                pkg.symlink_violations.join(", ")
            );
        }
    }
    for (name, err) in &report.errors {
        println!("[ERROR] {name}: {err}");
    }

    if !report.is_ok() {
        crate::audio::failure();
        bail!("Audit detected package integrity issues.");
    }
    crate::audio::stage_complete();
    println!(
        "Audit passed: all {} package(s) verified.",
        report.packages.len()
    );
    Ok(())
}

pub fn cmd_repair(install_root: &Path, yes: bool) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    let actions = plan_repairs(install_root, &data_dir);
    if actions.is_empty() {
        println!("No repairs needed.");
        return Ok(());
    }

    println!("Planned repair action(s):");
    let mut has_destructive = false;
    for action in &actions {
        let tag = if action.destructive {
            has_destructive = true;
            "[DESTRUCTIVE]"
        } else {
            "[SAFE]"
        };
        println!("  {tag} {}", action.description);
    }

    let allow_destructive = if has_destructive {
        if yes {
            true
        } else {
            let mut stdin = std::io::stdin().lock();
            let mut stdout = std::io::stdout();
            terminal::prompt_confirmation(
                "\nApply destructive repair actions as well? [y/N] ",
                false,
                &mut stdin,
                &mut stdout,
            )
            .context("Failed to read confirmation input")?
        }
    } else {
        false
    };

    let (applied, skipped, errors) = execute_repairs(&actions, allow_destructive);
    println!("Applied {applied} action(s), skipped {skipped}.");
    if !errors.is_empty() {
        for err in &errors {
            eprintln!("Repair error: {err}");
        }
        bail!("One or more repair actions failed.");
    }
    Ok(())
}

pub fn cmd_cache(install_root: &Path) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    let summary = inspect_cache(install_root, &data_dir);
    println!("OPM Cache & State Summary");
    println!("  State dir: {}", summary.state_dir.display());
    println!("  Data dir: {}", summary.data_dir.display());
    println!(
        "  Stale staging entries: {}",
        summary.stale_staging_entries.len()
    );
    println!("  Crash reports: {}", summary.crash_report_count);
    println!("  Tracked size: {} bytes", summary.total_bytes);
    for entry in &summary.stale_staging_entries {
        println!("  - {}", entry.display());
    }
    Ok(())
}

pub fn cmd_clean(install_root: &Path, yes: bool) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    let summary = inspect_cache(install_root, &data_dir);
    if summary.stale_staging_entries.is_empty() {
        println!("Nothing to clean.");
        return Ok(());
    }

    println!("Stale staging artifact(s) to remove:");
    for entry in &summary.stale_staging_entries {
        println!("  - {}", entry.display());
    }

    if !yes {
        let mut stdin = std::io::stdin().lock();
        let mut stdout = std::io::stdout();
        let approved = terminal::prompt_confirmation(
            "\nRemove these stale staging artifacts? [y/N] ",
            false,
            &mut stdin,
            &mut stdout,
        )
        .context("Failed to read confirmation input")?;
        if !approved {
            println!("Cleanup cancelled.");
            return Ok(());
        }
    }

    let (removed, failures) = clean_stale_entries(&summary.stale_staging_entries);
    println!("Removed {removed} stale staging item(s).");
    if !failures.is_empty() {
        for f in &failures {
            eprintln!("Cleanup error: {f}");
        }
        bail!("Some stale staging items could not be removed.");
    }
    Ok(())
}

pub fn cmd_logs(limit: usize, latest: bool) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    let logs = list_logs(&data_dir, if latest { 1 } else { limit.max(1) });
    if logs.is_empty() {
        println!(
            "No crash reports or diagnostic logs found in {}.",
            data_dir.join("crash-reports").display()
        );
        return Ok(());
    }

    if latest {
        let content = fs::read_to_string(&logs[0])
            .with_context(|| format!("Cannot read log {}", logs[0].display()))?;
        println!("=== {} ===", logs[0].display());
        println!("{}", terminal::redact_report_text(&content));
        return Ok(());
    }

    println!("Crash reports (newest first):");
    for path in logs {
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        println!("  {} ({} bytes)", path.display(), size);
    }
    Ok(())
}

/// Fastfetch-style real host and OPM ecosystem readout (`opm sysinfo` / `opm fetch`).
pub fn cmd_sysinfo(config: &OpmConfig, install_root: &Path) -> Result<()> {
    let caps = TerminalCaps::detect_stdout();
    let installed_count = opm_core::package_manager::list_installed_records(install_root)
        .map(|v| v.len())
        .unwrap_or(0);
    let env = opm_core::sys_pm::SystemEnvironment::detect_live();
    let backend = opm_core::sys_pm::detect_backend(&env, &config.sys)
        .map(|b| b.kind.display_name())
        .unwrap_or_else(|e| format!("unavailable ({})", e.kind.label()));

    let info = opm_core::sysinfo::SystemInfo::collect(
        env!("CARGO_PKG_VERSION"),
        installed_count,
        config.repositories.sources.len(),
        &backend,
    );

    let logo = if caps.unicode {
        [
            "  ╔═══╗ ╔═══╗ ╔╗   ╔╗",
            "  ║   ║ ║   ║ ║╚╗ ╔╝║",
            "  ║   ║ ╠═══╝ ║ ╚═╝ ║",
            "  ╚═══╝ ╩     ╩     ╩",
            "   OPEN PKG MGR",
        ]
    } else {
        [
            "  +---+ +---+ |\\ /|",
            "  |   | |   | | V |",
            "  |   | +---+ |   |",
            "  +---+ |     +   +",
            "   OPEN PKG MGR",
        ]
    };

    let rows = info.rows();
    let max_lines = logo.len().max(rows.len());
    for i in 0..max_lines {
        let left = logo.get(i).copied().unwrap_or("");
        let left_styled = format!("{:<22}", left);
        let right = rows
            .get(i)
            .map(|(k, v)| format!("{:<10} {}", caps.cyan(&format!("{k}:")), v))
            .unwrap_or_default();
        println!("{}  {right}", caps.accent_text(&left_styled));
    }

    if let Some(note) = opm_core::platform_env::describe_distro_family(env.os_release_id.as_deref())
    {
        println!("\nNote: {note}");
    }
    if caps.color {
        let swatches = [
            "38;5;67", "38;5;81", "38;5;114", "38;5;221", "38;5;203", "38;5;160",
        ];
        let bar: String = swatches
            .iter()
            .map(|c| caps.paint(c, if caps.unicode { "███ " } else { "### " }))
            .collect();
        println!("\n  {bar}");
    }
    Ok(())
}

/// Inspect preserved self-update recovery backups near the active executable (`opm rollback`).
pub fn cmd_rollback() -> Result<()> {
    let exe = std::env::current_exe().context("Cannot locate current OPM executable")?;
    let backups = opm_core::diagnostics::list_recovery_backups(&exe);
    if backups.is_empty() {
        println!(
            "No preserved recovery backups found alongside {}.",
            exe.display()
        );
        println!("(Automatic self-update removes temporary backups after verification passes.)");
        return Ok(());
    }

    println!(
        "Preserved recovery artifact(s) alongside {}:",
        exe.display()
    );
    for (path, size) in &backups {
        println!("  - {} ({} bytes)", path.display(), size);
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".backup"))
        {
            println!(
                "    Restore: {}",
                opm_core::self_update::manual_restore_command(path, &exe)
            );
        }
    }
    Ok(())
}

/// Check configured repositories for OPM package upgrades and apply them transactionally.
pub fn cmd_upgrade(
    config: &OpmConfig,
    install_root: &Path,
    check_only: bool,
    yes: bool,
) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    if config.repositories.sources.is_empty() {
        println!("No binary repositories configured. Add one with `opm repo add ...`.");
        return Ok(());
    }
    let records = opm_core::package_manager::list_installed_records(install_root)
        .map_err(anyhow::Error::msg)?;
    let installed: std::collections::BTreeMap<String, opm_core::semver::Version> = records
        .iter()
        .filter_map(|r| {
            opm_core::semver::Version::parse(&r.version)
                .ok()
                .map(|v| (r.name.clone(), v))
        })
        .collect();

    if installed.is_empty() {
        println!(
            "No OPM-managed packages installed in {}.",
            install_root.display()
        );
        return Ok(());
    }

    let upgrades = opm_core::repository::find_available_upgrades(
        &data_dir,
        &config.repositories.sources,
        &installed,
        opm_core::host_os(),
        opm_core::host_architecture(),
        Some(env!("CARGO_PKG_VERSION")),
    );

    if upgrades.is_empty() {
        println!(
            "All {} installed OPM package(s) are up to date.",
            installed.len()
        );
        return Ok(());
    }

    println!("Available OPM package upgrade(s):");
    for u in &upgrades {
        println!(
            "  - {}: {} -> {}  [repo={}, prio={}]",
            u.name, u.installed_version, u.available_version, u.repo_name, u.repo_priority
        );
    }

    if check_only {
        return Ok(());
    }

    if !yes {
        let mut stdin = std::io::stdin().lock();
        let mut stdout = std::io::stdout();
        let ok = terminal::prompt_confirmation(
            "\nApply these package upgrade(s)? [y/N] ",
            false,
            &mut stdin,
            &mut stdout,
        )
        .context("Failed to read confirmation input")?;
        if !ok {
            println!("Upgrade cancelled.");
            return Ok(());
        }
    }

    let opts = opm_core::package_manager::InstallOptions { upgrade: true };
    let mut failed = Vec::new();
    for u in upgrades {
        let mut panel = terminal::InstallPanel::new(&u.name, config.ui.adaptive_progress_color);
        match opm_core::unified_install::install_from_repository(
            &u.name,
            None,
            install_root,
            &data_dir,
            &config.repositories.sources,
            &opts,
            |e| panel.update(e),
        ) {
            Ok(_) => panel.finish_success(),
            Err(err) => {
                panel.finish_failure(&err.message);
                failed.push(format!("{}: {}", u.name, err.message));
            }
        }
    }
    if !failed.is_empty() {
        bail!("One or more upgrades failed: {}", failed.join("; "));
    }
    Ok(())
}
