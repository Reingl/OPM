//! Fastfetch-style real host & OPM ecosystem system information collector.
//!
//! Strictly reports observable host facts — never fabricates or guesses missing values.

use crate::platform_env::PlatformEnv;
use std::env;
use std::fs;
use std::process::Command;

/// Structured snapshot of host hardware, OS, terminal, and OPM ecosystem metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemInfo {
    pub os_pretty: String,
    pub host_model: Option<String>,
    pub kernel: Option<String>,
    pub arch: String,
    pub is_termux: bool,
    pub termux_version: Option<String>,
    pub personality: String,
    pub uptime: Option<String>,
    pub cpu_model: Option<String>,
    pub cpu_cores: Option<usize>,
    pub memory: Option<String>,
    pub disk_root: Option<String>,
    pub shell: Option<String>,
    pub terminal: Option<String>,
    pub opm_version: String,
    pub installed_opm_packages: usize,
    pub configured_repos: usize,
    pub sys_backend: String,
}

impl SystemInfo {
    /// Collect live system information using fast `/proc` reads and bounded queries.
    pub fn collect(
        opm_version: &str,
        installed_opm_packages: usize,
        configured_repos: usize,
        sys_backend: &str,
    ) -> Self {
        let plat = PlatformEnv::detect_live();
        let termux_version = env::var("TERMUX_VERSION").ok().filter(|v| !v.is_empty());

        let os_pretty = if plat.is_termux {
            match &termux_version {
                Some(v) => format!("Android (Termux {v})"),
                None => "Android (Termux)".into(),
            }
        } else {
            fs::read_to_string("/etc/os-release")
                .ok()
                .and_then(|s| parse_os_pretty_name(&s))
                .unwrap_or_else(|| plat.os.clone())
        };

        let host_model = detect_host_model(plat.is_termux);
        let kernel = detect_kernel();
        let uptime = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| parse_uptime(&s));
        let cpu_model = fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| parse_cpu_model(&s));
        let cpu_cores = std::thread::available_parallelism().ok().map(|n| n.get());
        let memory = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| parse_meminfo(&s));
        let disk_root = detect_disk_usage(if plat.is_termux {
            plat.prefix
                .as_deref()
                .unwrap_or("/data/data/com.termux/files")
        } else {
            "/"
        });
        let shell = env::var("SHELL")
            .ok()
            .map(|s| s.rsplit('/').next().unwrap_or(&s).to_string())
            .filter(|s| !s.is_empty());
        let terminal = env::var("TERM_PROGRAM")
            .or_else(|_| env::var("TERM"))
            .ok()
            .filter(|s| !s.is_empty());

        Self {
            os_pretty,
            host_model,
            kernel,
            arch: plat.arch.clone(),
            is_termux: plat.is_termux,
            termux_version,
            personality: plat.personality_id().to_string(),
            uptime,
            cpu_model,
            cpu_cores,
            memory,
            disk_root,
            shell,
            terminal,
            opm_version: opm_version.to_string(),
            installed_opm_packages,
            configured_repos,
            sys_backend: sys_backend.to_string(),
        }
    }

    /// Return ordered `(label, value)` rows suitable for Fastfetch-style CLI/TUI rendering.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::with_capacity(14);
        out.push(("OS", self.os_pretty.clone()));
        if let Some(host) = &self.host_model {
            out.push(("Host", host.clone()));
        }
        if let Some(kernel) = &self.kernel {
            out.push(("Kernel", kernel.clone()));
        }
        out.push(("Arch", self.arch.clone()));
        if let Some(up) = &self.uptime {
            out.push(("Uptime", up.clone()));
        }
        if let Some(cpu) = &self.cpu_model {
            let label = match self.cpu_cores {
                Some(n) => format!("{cpu} ({n} cores)"),
                None => cpu.clone(),
            };
            out.push(("CPU", label));
        } else if let Some(n) = self.cpu_cores {
            out.push(("CPU", format!("{n} logical core(s)")));
        }
        if let Some(mem) = &self.memory {
            out.push(("Memory", mem.clone()));
        }
        if let Some(disk) = &self.disk_root {
            out.push(("Disk", disk.clone()));
        }
        if let Some(sh) = &self.shell {
            out.push(("Shell", sh.clone()));
        }
        if let Some(term) = &self.terminal {
            out.push(("Terminal", term.clone()));
        }
        out.push((
            "OPM",
            format!("v{} (personality: {})", self.opm_version, self.personality),
        ));
        out.push(("Sys PM", self.sys_backend.clone()));
        out.push((
            "Packages",
            format!(
                "{} OPM installed, {} repo(s)",
                self.installed_opm_packages, self.configured_repos
            ),
        ));
        out
    }
}

pub fn parse_os_pretty_name(content: &str) -> Option<String> {
    content
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .or_else(|| content.lines().find_map(|line| line.strip_prefix("NAME=")))
        .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|v| !v.is_empty())
}

pub fn parse_uptime(content: &str) -> Option<String> {
    let secs_f: f64 = content.split_whitespace().next()?.parse().ok()?;
    let total = secs_f.max(0.0) as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let mins = (total % 3_600) / 60;
    let formatted = if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    };
    Some(formatted)
}

pub fn parse_cpu_model(content: &str) -> Option<String> {
    for key in ["model name", "Hardware", "Processor"] {
        if let Some(val) = content.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim().eq_ignore_ascii_case(key)).then(|| v.trim())
        }) {
            if !val.is_empty() && !val.chars().all(|c| c.is_ascii_digit()) {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub fn parse_meminfo(content: &str) -> Option<String> {
    let mut total_kib = None;
    let mut avail_kib = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
    }
    let total = total_kib?;
    if total == 0 {
        return None;
    }
    let avail = avail_kib?;
    let used = total.saturating_sub(avail);
    let to_mib = |k: u64| k as f64 / 1024.0;
    let pct = (used as f64 / total as f64) * 100.0;
    if total >= 1024 * 1024 {
        Some(format!(
            "{:.2} GiB / {:.2} GiB ({:.0}%)",
            to_mib(used) / 1024.0,
            to_mib(total) / 1024.0,
            pct
        ))
    } else {
        Some(format!(
            "{:.0} MiB / {:.0} MiB ({:.0}%)",
            to_mib(used),
            to_mib(total),
            pct
        ))
    }
}

fn detect_host_model(is_termux: bool) -> Option<String> {
    if is_termux {
        let out = Command::new("getprop")
            .arg("ro.product.model")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        if out.is_some() {
            return out;
        }
    }
    for path in [
        "/sys/devices/virtual/dmi/id/product_name",
        "/proc/device-tree/model",
        "/etc/hostname",
    ] {
        if let Ok(s) = fs::read_to_string(path) {
            let trimmed = s.trim_matches(|c: char| c.is_control() || c.is_whitespace());
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn detect_kernel() -> Option<String> {
    Command::new("uname")
        .arg("-sr")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn detect_disk_usage(path: &str) -> Option<String> {
    let out = Command::new("df")
        .args(["-Pk", path])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 5 {
        return None;
    }
    let total_kib: u64 = cols[1].parse().ok()?;
    let used_kib: u64 = cols[2].parse().ok()?;
    let pct = cols[4];
    let to_gib = |k: u64| k as f64 / (1024.0 * 1024.0);
    Some(format!(
        "{:.1} GiB / {:.1} GiB ({pct})",
        to_gib(used_kib),
        to_gib(total_kib)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_and_os_release_fields_accurately() {
        assert_eq!(
            parse_os_pretty_name("NAME=\"Arch\"\nPRETTY_NAME=\"Arch Linux\"\n"),
            Some("Arch Linux".into())
        );
        assert_eq!(parse_uptime("90061.42 12345.0\n"), Some("1d 1h 1m".into()));
        assert_eq!(parse_uptime("3720.0 0.0\n"), Some("1h 2m".into()));
        assert_eq!(parse_uptime("185.0 0.0\n"), Some("3m".into()));
        assert_eq!(
            parse_cpu_model("processor\t: 0\nmodel name\t: Cortex-A78\n"),
            Some("Cortex-A78".into())
        );
        assert_eq!(
            parse_meminfo("MemTotal:       8388608 kB\nMemAvailable:   4194304 kB\n"),
            Some("4.00 GiB / 8.00 GiB (50%)".into())
        );
    }

    #[test]
    fn collect_returns_honest_non_empty_core_fields() {
        let info = SystemInfo::collect("0.1.13", 3, 1, "pkg (Termux)");
        let rows = info.rows();
        assert!(rows.iter().any(|(k, v)| *k == "OS" && !v.is_empty()));
        assert!(rows.iter().any(|(k, v)| *k == "Arch" && !v.is_empty()));
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "OPM" && v.contains("0.1.13"))
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "Packages" && v.contains("3 OPM installed"))
        );
    }
}
