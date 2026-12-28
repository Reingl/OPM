//! Multiple integrated terminal sessions with command history, bounded scrollback,
//! stdout/stderr separation, background execution, and clean process termination.

use crate::ide::redact_secrets;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

/// Maximum scrollback lines kept per terminal session (memory-conscious for Termux).
pub const MAX_SCROLLBACK_LINES: usize = 500;
/// Maximum command history entries kept per session.
pub const MAX_HISTORY_LEN: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputKind {
    Command,
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLine {
    pub kind: OutputKind,
    pub text: String,
}

/// One independent shell session inside the IDE.
pub struct TerminalSession {
    pub id: usize,
    pub name: String,
    pub cwd: PathBuf,
    pub lines: VecDeque<TerminalLine>,
    pub history: Vec<String>,
    pub history_cursor: Option<usize>,
    pub running: bool,
    active_child: Arc<Mutex<Option<Child>>>,
    rx: Option<mpsc::Receiver<SessionEvent>>,
}

enum SessionEvent {
    Line(OutputKind, String),
    Finished(Option<i32>),
}

impl TerminalSession {
    pub fn new(id: usize, name: impl Into<String>, cwd: PathBuf) -> Self {
        let mut s = Self {
            id,
            name: name.into(),
            cwd: cwd.clone(),
            lines: VecDeque::new(),
            history: Vec::new(),
            history_cursor: None,
            running: false,
            active_child: Arc::new(Mutex::new(None)),
            rx: None,
        };
        s.push_line(
            OutputKind::System,
            format!("Session {} ready in {}", s.id, cwd.display()),
        );
        s
    }

    pub fn push_line(&mut self, kind: OutputKind, text: String) {
        if self.lines.len() >= MAX_SCROLLBACK_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(TerminalLine {
            kind,
            text: redact_secrets(&text),
        });
    }

    /// Execute a shell command inside `self.cwd` asynchronously (supports `cd` built-in).
    pub fn run_command(&mut self, raw_cmd: &str) -> Result<(), String> {
        let cmd = raw_cmd.trim();
        if cmd.is_empty() {
            return Ok(());
        }
        if self.running {
            return Err("A command is already running in this session. Stop it first.".into());
        }
        if self.history.last().map(String::as_str) != Some(cmd) {
            self.history.push(cmd.to_string());
            if self.history.len() > MAX_HISTORY_LEN {
                self.history.remove(0);
            }
        }
        self.history_cursor = None;
        self.push_line(OutputKind::Command, format!("$ {cmd}"));

        // Handle built-in `cd` directly so cwd persists across commands.
        if cmd == "cd" || cmd.starts_with("cd ") {
            let target = cmd.strip_prefix("cd").unwrap_or("").trim();
            let dest = if target.is_empty() || target == "~" {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.cwd.clone())
            } else {
                let p = Path::new(target);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    self.cwd.join(p)
                }
            };
            match std::fs::canonicalize(&dest) {
                Ok(c) if c.is_dir() => {
                    self.cwd = c;
                    self.push_line(OutputKind::System, format!("cwd -> {}", self.cwd.display()));
                }
                _ => {
                    self.push_line(
                        OutputKind::Stderr,
                        format!("cd: directory not found: {}", dest.display()),
                    );
                }
            }
            return Ok(());
        }

        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut child = Command::new(shell)
            .arg("-c")
            .arg(cmd)
            .current_dir(&self.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to launch shell command: {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.running = true;

        let tx_out = tx.clone();
        let out_thread = stdout.map(|s| {
            thread::spawn(move || {
                for line in BufReader::new(s).lines().map_while(Result::ok) {
                    let _ = tx_out.send(SessionEvent::Line(OutputKind::Stdout, line));
                }
            })
        });
        let tx_err = tx.clone();
        let err_thread = stderr.map(|s| {
            thread::spawn(move || {
                for line in BufReader::new(s).lines().map_while(Result::ok) {
                    let _ = tx_err.send(SessionEvent::Line(OutputKind::Stderr, line));
                }
            })
        });

        let slot = Arc::clone(&self.active_child);
        *slot.lock().unwrap() = Some(child);

        thread::spawn(move || {
            let status = loop {
                thread::sleep(std::time::Duration::from_millis(25));
                let mut guard = slot.lock().unwrap();
                let Some(ref mut c) = *guard else {
                    break None;
                };
                match c.try_wait() {
                    Ok(Some(st)) => {
                        *guard = None;
                        break st.code();
                    }
                    Ok(None) => {}
                    Err(_) => {
                        *guard = None;
                        break None;
                    }
                }
            };
            if let Some(t) = out_thread {
                let _ = t.join();
            }
            if let Some(t) = err_thread {
                let _ = t.join();
            }
            let _ = tx.send(SessionEvent::Finished(status));
        });

        Ok(())
    }

    /// Drain pending output lines from the running child process.
    pub fn poll(&mut self) {
        let mut events = Vec::new();
        if let Some(ref rx) = self.rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        let mut finished = false;
        for ev in events {
            match ev {
                SessionEvent::Line(kind, text) => self.push_line(kind, text),
                SessionEvent::Finished(code) => {
                    if let Some(c) = code {
                        if c != 0 {
                            self.push_line(OutputKind::System, format!("[exited with status {c}]"));
                        }
                    }
                    finished = true;
                }
            }
        }
        if finished {
            self.running = false;
            self.rx = None;
        }
    }

    /// Block briefly until the active command completes (useful for tests & synchronous flows).
    pub fn wait_until_idle(&mut self, timeout_ms: u64) {
        let start = std::time::Instant::now();
        while self.running && start.elapsed().as_millis() < timeout_ms as u128 {
            self.poll();
            if self.running {
                thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        self.poll();
    }

    /// Terminate any running child process cleanly.
    pub fn terminate(&mut self) {
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(ref mut child) = *guard {
                let _ = child.kill();
                let _ = child.wait();
            }
            *guard = None;
        }
        if self.running {
            self.push_line(OutputKind::System, "[process terminated]".into());
        }
        self.running = false;
        self.rx = None;
    }

    pub fn history_prev(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        let idx = match self.history_cursor {
            None => self.history.len() - 1,
            Some(i) => i.saturating_sub(1),
        };
        self.history_cursor = Some(idx);
        self.history.get(idx).cloned()
    }

    pub fn history_next(&mut self) -> Option<String> {
        let idx = self.history_cursor?;
        if idx + 1 >= self.history.len() {
            self.history_cursor = None;
            return Some(String::new());
        }
        self.history_cursor = Some(idx + 1);
        self.history.get(idx + 1).cloned()
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Manages multiple concurrent IDE terminal sessions.
pub struct TerminalManager {
    pub sessions: Vec<TerminalSession>,
    pub active: usize,
    next_id: usize,
    default_cwd: PathBuf,
}

impl TerminalManager {
    pub fn new(default_cwd: PathBuf) -> Self {
        Self {
            sessions: vec![TerminalSession::new(1, "term-1", default_cwd.clone())],
            active: 0,
            next_id: 2,
            default_cwd,
        }
    }

    pub fn active_mut(&mut self) -> &mut TerminalSession {
        &mut self.sessions[self.active]
    }

    pub fn active_ref(&self) -> &TerminalSession {
        &self.sessions[self.active]
    }

    pub fn new_session(&mut self, cwd: Option<PathBuf>) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let dir = cwd.unwrap_or_else(|| self.default_cwd.clone());
        self.sessions
            .push(TerminalSession::new(id, format!("term-{id}"), dir));
        self.active = self.sessions.len() - 1;
        self.active
    }

    pub fn next_session(&mut self) {
        if !self.sessions.is_empty() {
            self.active = (self.active + 1) % self.sessions.len();
        }
    }

    pub fn close_active(&mut self) {
        self.sessions[self.active].terminate();
        if self.sessions.len() == 1 {
            self.sessions[0] = TerminalSession::new(
                self.next_id,
                format!("term-{}", self.next_id),
                self.default_cwd.clone(),
            );
            self.next_id += 1;
            self.active = 0;
            return;
        }
        self.sessions.remove(self.active);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len() - 1;
        }
    }

    pub fn poll_all(&mut self) {
        for s in &mut self.sessions {
            s.poll();
        }
    }

    pub fn terminate_all(&mut self) {
        for s in &mut self.sessions {
            s.terminate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_commands_tracks_history_and_terminates_cleanly() {
        let cwd = std::env::temp_dir();
        let mut mgr = TerminalManager::new(cwd);
        mgr.active_mut().run_command("echo opm-ide-ok").unwrap();
        mgr.active_mut().wait_until_idle(3000);
        assert!(
            mgr.active_ref()
                .lines
                .iter()
                .any(|l| l.kind == OutputKind::Stdout && l.text.contains("opm-ide-ok"))
        );
        assert_eq!(
            mgr.active_mut().history_prev().as_deref(),
            Some("echo opm-ide-ok")
        );

        // Second independent session + termination of long sleep
        mgr.new_session(None);
        assert_eq!(mgr.sessions.len(), 2);
        mgr.active_mut().run_command("sleep 10").unwrap();
        assert!(mgr.active_ref().running);
        mgr.terminate_all();
        assert!(!mgr.active_ref().running);
    }
}
