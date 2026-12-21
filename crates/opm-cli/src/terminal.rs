use opm_core::personality;
use std::io::{self, IsTerminal, Write};
use std::process::{Command, Output};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const BAR_WIDTH: usize = 32;

pub struct ProgressBar {
    label: String,
    total: u64,
    last_milestone: u8,
    terminal: bool,
}

impl ProgressBar {
    pub fn new(label: impl Into<String>, total: u64) -> Self {
        Self {
            label: label.into(),
            total,
            last_milestone: 0,
            terminal: io::stderr().is_terminal(),
        }
    }

    pub fn update(&mut self, current: u64, detail: &str) {
        if self.total == 0 {
            return;
        }

        let current = current.min(self.total);
        let percent = ((current as u128 * 100) / self.total as u128) as u8;

        if self.terminal {
            let filled = (percent as usize * BAR_WIDTH) / 100;
            let empty = BAR_WIDTH - filled;

            let bar = format!(
                "\x1b[38;5;82m{}\x1b[38;5;240m{}\x1b[0m",
                "█".repeat(filled),
                "░".repeat(empty)
            );

            eprint!(
                "\r\x1b[2K\x1b[1m{}\x1b[0m  [{}] \x1b[1;38;5;82m{:3}%\x1b[0m  {}",
                self.label, bar, percent, detail
            );

            let _ = io::stderr().flush();
        }

        if let Some(milestone) = [10, 30, 50, 70, 90]
            .into_iter()
            .rev()
            .find(|milestone| percent >= *milestone && self.last_milestone < *milestone)
        {
            self.last_milestone = milestone;

            if self.terminal {
                eprintln!(
                    "\n\x1b[38;5;82m✦ {}\x1b[0m",
                    personality::progress_line(milestone)
                );
            }
        }

        if percent == 100 && self.terminal {
            eprintln!();
        }
    }
}

pub struct Spinner {
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    label: String,
    terminal: bool,
}

impl Spinner {
    pub fn start(label: &str) -> Self {
        let terminal = io::stderr().is_terminal();
        let running = Arc::new(AtomicBool::new(true));

        let thread = if terminal {
            let flag = Arc::clone(&running);
            let spinner_label = label.to_string();

            Some(thread::spawn(move || {
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let mut index = 0;

                while flag.load(Ordering::Relaxed) {
                    eprint!(
                        "\r\x1b[2K\x1b[38;5;45m{} \x1b[0m{}",
                        frames[index % frames.len()],
                        spinner_label
                    );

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
            terminal,
        }
    }

    pub fn finish(mut self, success: bool) {
        self.running.store(false, Ordering::Relaxed);

        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }

        if self.terminal {
            if success {
                eprintln!("\r\x1b[2K\x1b[38;5;82m✔\x1b[0m {}", self.label);
            } else {
                eprintln!("\r\x1b[2K\x1b[38;5;196m✖\x1b[0m {}", self.label);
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
