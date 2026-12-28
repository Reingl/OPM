use std::env;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// Maximum concurrent important one-shot SFX processes (separate from ambient, nav, UI, and completion).
pub const MAX_CONCURRENT_SFX: usize = 3;
/// Number of warm persistent `mpv` IPC voices dedicated strictly to rapid TUI navigation feedback.
pub const NAV_VOICE_COUNT: usize = 2;

/// Continuous TUI ambience track (measured 117.956s / 1:57.956, calm melodic menu loop).
pub const TUI_AMBIENCE_TRACK: &str = "TUI/login_menu-loop.mp3";
/// Continuous operation ambience track (measured 600.000s / 10:00.000, atmospheric background drone).
pub const OPERATION_AMBIENCE_TRACK: &str = "ambience.mp3";

/// Relative gain for `TUI/login_menu-loop.mp3` (raw mean is -45.2 dB / max -21.7 dB).
const TUI_AMBIENCE_GAIN_PERCENT: u16 = 90;
/// Relative gain for `ambience.mp3` during normal operations (raw mean is -39.5 dB / max -17.9 dB).
const OP_AMBIENCE_GAIN_PERCENT: u16 = 75;
/// Relative gain for `ambience.mp3` during automatic recovery.
const RECOVERY_AMBIENCE_GAIN_PERCENT: u16 = 130;

/// Relative gain for `TUI/approved.mp3` (raw mean is -8.8 dB — much louder than other SFX).
const APPROVED_GAIN_PERCENT: u16 = 60;

/// Duration of each fade-out step when switching between distinct ambient tracks.
const AMBIENT_FADE_STEP_MS: u64 = 30;
const AMBIENT_FADE_STEPS: u16 = 3;

static FAILURE_VARIANT: AtomicUsize = AtomicUsize::new(0);
static UNIQUE_SOCKET_ID: AtomicUsize = AtomicUsize::new(0);
static FORCE_DISABLED: AtomicBool = AtomicBool::new(false);
/// Bumped whenever `force_disable()` or `stop_all()` runs so ambient playback stops immediately.
static GLOBAL_DISABLE_EPOCH: AtomicU64 = AtomicU64::new(0);

static AUDIO_CONFIG: OnceLock<RwLock<opm_config::AudioConfig>> = OnceLock::new();
static ACTIVE_SFX_POOL: OnceLock<Mutex<Vec<Child>>> = OnceLock::new();
static ACTIVE_COMPLETION_SLOT: OnceLock<Mutex<Option<Child>>> = OnceLock::new();
static NAV_ENGINE: OnceLock<Mutex<Option<NavEngineHandle>>> = OnceLock::new();
static AMBIENT_COORDINATOR: OnceLock<Mutex<AmbientCoordinator>> = OnceLock::new();

// Keep active audio assets resident in memory after startup.
// MPV still uses the original files; this warms their OS page cache.
static AUDIO_ASSET_CACHE: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

fn sfx_pool() -> &'static Mutex<Vec<Child>> {
    ACTIVE_SFX_POOL.get_or_init(|| Mutex::new(Vec::with_capacity(MAX_CONCURRENT_SFX)))
}

fn completion_slot() -> &'static Mutex<Option<Child>> {
    ACTIVE_COMPLETION_SLOT.get_or_init(|| Mutex::new(None))
}

fn nav_engine_slot() -> &'static Mutex<Option<NavEngineHandle>> {
    NAV_ENGINE.get_or_init(|| Mutex::new(None))
}

fn ambient_coordinator() -> &'static Mutex<AmbientCoordinator> {
    AMBIENT_COORDINATOR.get_or_init(|| Mutex::new(AmbientCoordinator::new()))
}

/// Pure, testable bounded concurrency helper used by the important SFX pool.
///
/// Drops finished items first, then evicts the oldest active item only when at `limit`.
#[cfg_attr(not(test), allow(dead_code))]
fn insert_bounded<T>(
    slots: &mut Vec<T>,
    item: T,
    limit: usize,
    mut is_done: impl FnMut(&mut T) -> bool,
) -> Vec<T> {
    let mut evicted = Vec::new();
    let mut i = 0;
    while i < slots.len() {
        if is_done(&mut slots[i]) {
            evicted.push(slots.remove(i));
        } else {
            i += 1;
        }
    }
    while slots.len() >= limit && !slots.is_empty() {
        evicted.push(slots.remove(0));
    }
    slots.push(item);
    evicted
}

// ---------------------------------------------------------------------------
// Global lifecycle & control
// ---------------------------------------------------------------------------

/// Stop and reap all active important one-shot SFX processes without touching ambience or nav.
pub fn stop_sfx() {
    if let Ok(mut guard) = sfx_pool().lock() {
        for mut child in guard.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Stop and reap any active completion chime process without touching other categories.
pub fn stop_completion() {
    if let Ok(mut guard) = completion_slot().lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Stop and reap the active ambient player immediately (zero fade delay) and reset ownership state.
pub fn stop_ambient() {
    if let Ok(mut coord) = ambient_coordinator().lock() {
        coord.force_stop_all();
    }
}

/// Stop all five audio categories immediately:
/// 1. TUI ambience
/// 2. Operation ambience
/// 3. Navigation & instant UI voices
/// 4. Important one-shot SFX
/// 5. Completion SFX
pub fn stop_all() {
    GLOBAL_DISABLE_EPOCH.fetch_add(1, Ordering::SeqCst);
    stop_ambient();
    stop_nav_voices();
    stop_sfx();
    stop_completion();
}

/// Unconditionally disable all audio for this process (used by `--no-audio`).
/// Stops every active category and prevents any category from starting afterwards.
pub fn force_disable() {
    FORCE_DISABLED.store(true, Ordering::SeqCst);
    stop_all();
}

pub fn preload_assets() -> usize {
    if !enabled() || volume() == 0 {
        return 0;
    }

    let Some(directory) = audio_directory() else {
        return 0;
    };

    let assets = [
        "ambience.mp3",
        "charging-chime.mp3",
        "completion-chime.mp3",
        "confirm.mp3",
        "error-1.mp3",
        "error-2.mp3",
        "error-3-semi-critical_security-flaw.mp3",
        "failed-to-send_can't-be-reached_something-went-wrong.mp3",
        "intro.mp3",
        "invalid.mp3",
        "missing.mp3",
        "progress-tick.mp3",
        "recovery-failed.mp3",
        "stage-complete.mp3",
        "TUI/approved.mp3",
        "TUI/click-download_send_upload.mp3",
        "TUI/login_menu-loop.mp3",
        "TUI/option-select.mp3",
        "TUI/toggles-on.mp3",
        "TUI/unavailable.mp3",
        "TUI/upload-successful.mp3",
    ];

    AUDIO_ASSET_CACHE
        .get_or_init(|| {
            assets
                .iter()
                .filter_map(|relative| std::fs::read(directory.join(relative)).ok())
                .collect()
        })
        .len()
}

pub fn configure(config: opm_config::AudioConfig) {
    let slot = AUDIO_CONFIG.get_or_init(|| RwLock::new(opm_config::AudioConfig::default()));
    if let Ok(mut current) = slot.write() {
        *current = config;
    }
}

fn settings() -> opm_config::AudioConfig {
    AUDIO_CONFIG
        .get_or_init(|| RwLock::new(opm_config::AudioConfig::default()))
        .read()
        .map(|config| config.clone())
        .unwrap_or_default()
}

fn sound_enabled(subdirectory: &str, filename: &str) -> bool {
    let config = settings();

    if subdirectory == "TUI" {
        return config.stage_sounds;
    }

    match filename {
        "completion-chime.mp3" => config.completion_sound,
        "stage-complete.mp3" => config.stage_sounds,
        "progress-blip.mp3" => config.progress_blips,
        "progress-tick.mp3" => false,
        _ => config.error_sounds,
    }
}

fn enabled() -> bool {
    if FORCE_DISABLED.load(Ordering::SeqCst) {
        return false;
    }

    if !std::io::stderr().is_terminal() && !std::io::stdout().is_terminal() {
        return false;
    }

    env::var("OPM_AUDIO")
        .map(|value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
        .unwrap_or_else(|_| settings().enabled)
}

fn volume() -> u8 {
    env::var("OPM_AUDIO_VOLUME")
        .ok()
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or_else(|| settings().master_volume)
        .min(150)
}

fn audio_directory() -> Option<PathBuf> {
    static WARNED_INVALID_OVERRIDE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    let env_dir = env::var("OPM_AUDIO_DIR").ok();
    let cfg_dir = settings().directory;
    let exe_path = env::current_exe().ok();
    let data_dir = opm_core::paths::data_dir();
    let cwd = env::current_dir().ok();

    let result = opm_core::audio_assets::resolve_audio_directory(
        env_dir.as_deref(),
        cfg_dir.as_deref(),
        exe_path.as_deref(),
        &data_dir,
        cwd.as_deref(),
    );

    if !result.warnings.is_empty() && !WARNED_INVALID_OVERRIDE.swap(true, Ordering::SeqCst) {
        for warning in &result.warnings {
            eprintln!("Audio warning: {warning}");
        }
    }

    result.directory
}

fn next_socket_path(prefix: &str) -> PathBuf {
    env::temp_dir().join(format!(
        "opm-{prefix}-{}-{}.sock",
        std::process::id(),
        UNIQUE_SOCKET_ID.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(unix)]
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn reap(mut child: Child) {
    let _ = thread::Builder::new()
        .name("opm-audio-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

// ---------------------------------------------------------------------------
// Categories 1 & 2: Single-player Ambient Coordinator (TUI + Operation)
// ---------------------------------------------------------------------------

/// Effective ambient playback state.
/// At most one ambient player process can ever exist across all callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmbientMode {
    Stopped,
    /// Normal TUI browsing/navigation (`TUI/login_menu-loop.mp3`, looped continuously).
    Tui,
    /// Substantial operation (`ambience.mp3`, looped continuously).
    Operation,
    /// Automatic recovery (`ambience.mp3`, looped continuously at higher gain).
    Recovery,
    /// Legacy optional charging layer (`charging-layer.mp3`, looped if present and configured).
    Charging,
}

impl AmbientMode {
    /// Return `(relative_path, gain_percent)` for this mode, or `None` when stopped.
    pub fn track_spec(self) -> Option<(&'static str, u16)> {
        match self {
            AmbientMode::Stopped => None,
            AmbientMode::Tui => Some((TUI_AMBIENCE_TRACK, TUI_AMBIENCE_GAIN_PERCENT)),
            AmbientMode::Operation => Some((OPERATION_AMBIENCE_TRACK, OP_AMBIENCE_GAIN_PERCENT)),
            AmbientMode::Recovery => {
                Some((OPERATION_AMBIENCE_TRACK, RECOVERY_AMBIENCE_GAIN_PERCENT))
            }
            AmbientMode::Charging => Some(("charging-layer.mp3", 24)),
        }
    }
}

/// Pure priority resolver: guarantees the two ambience tracks can NEVER play simultaneously.
/// Priority: `Recovery` > `Operation` > `Charging` > `Tui` > `Stopped`.
fn resolve_ambient_mode(
    tui_active: bool,
    op_depth: usize,
    recovery_depth: usize,
    charging_active: bool,
) -> AmbientMode {
    if recovery_depth > 0 {
        AmbientMode::Recovery
    } else if op_depth > 0 {
        AmbientMode::Operation
    } else if charging_active {
        AmbientMode::Charging
    } else if tui_active {
        AmbientMode::Tui
    } else {
        AmbientMode::Stopped
    }
}

struct AmbientPlayer {
    child: Child,
    mode: AmbientMode,
    track: &'static str,
    volume: u16,
    #[cfg(unix)]
    socket: PathBuf,
}

impl AmbientPlayer {
    fn spawn(
        mode: AmbientMode,
        track: &'static str,
        path: &Path,
        playback_volume: u16,
    ) -> Option<Self> {
        #[cfg(unix)]
        let socket = next_socket_path("amb");
        #[cfg(unix)]
        let _ = std::fs::remove_file(&socket);

        let mut cmd = Command::new("mpv");
        cmd.arg("--no-video")
            .arg("--really-quiet")
            .arg("--no-terminal")
            .arg("--loop-file=inf")
            .arg("--volume-max=200")
            .arg(format!("--volume={playback_volume}"));
        #[cfg(unix)]
        cmd.arg(format!("--input-ipc-server={}", socket.display()));
        cmd.arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd.spawn().ok()?;
        Some(Self {
            child,
            mode,
            track,
            volume: playback_volume,
            #[cfg(unix)]
            socket,
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(unix)]
    fn send_volume(&self, vol: u16) -> bool {
        let Ok(mut stream) = UnixStream::connect(&self.socket) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(30)));
        let msg = format!("{{\"command\":[\"set_property\",\"volume\",{vol}]}}\n");
        stream.write_all(msg.as_bytes()).is_ok()
    }

    /// Gently fade out when transitioning between distinct ambient tracks.
    fn fade_out_and_stop(mut self) {
        #[cfg(unix)]
        if self.is_alive() && self.volume > 0 && self.socket.exists() {
            for step in 1..=AMBIENT_FADE_STEPS {
                let remaining = AMBIENT_FADE_STEPS - step;
                let v = (self.volume * remaining) / AMBIENT_FADE_STEPS;
                if !self.send_volume(v) {
                    break;
                }
                thread::sleep(Duration::from_millis(AMBIENT_FADE_STEP_MS));
            }
        }
        self.kill_immediate();
    }

    /// Immediately terminate and reap this ambient player (no fade delay).
    fn kill_immediate(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

struct AmbientCoordinator {
    tui_active: bool,
    op_depth: usize,
    recovery_depth: usize,
    charging_active: bool,
    player: Option<AmbientPlayer>,
}

impl AmbientCoordinator {
    fn new() -> Self {
        Self {
            tui_active: false,
            op_depth: 0,
            recovery_depth: 0,
            charging_active: false,
            player: None,
        }
    }

    fn desired_mode(&self) -> AmbientMode {
        resolve_ambient_mode(
            self.tui_active,
            self.op_depth,
            self.recovery_depth,
            self.charging_active,
        )
    }

    fn mode_configured(mode: AmbientMode) -> bool {
        let cfg = settings();
        match mode {
            AmbientMode::Stopped => false,
            AmbientMode::Tui | AmbientMode::Operation | AmbientMode::Recovery => {
                cfg.waiting_ambience
            }
            AmbientMode::Charging => cfg.charging_layer,
        }
    }

    /// Reconcile the single ambient player process with current ownership state.
    ///
    /// - Guarantees at most ONE ambient player process at any moment.
    /// - Does NOT restart if the same track is already playing (only adjusts volume via IPC).
    /// - Smoothly fades out the outgoing track before spawning a different incoming track.
    fn reconcile(&mut self, allow_fade: bool) {
        let desired = self.desired_mode();
        let Some((track, gain)) = desired.track_spec() else {
            if let Some(p) = self.player.take() {
                if allow_fade {
                    p.fade_out_and_stop();
                } else {
                    p.kill_immediate();
                }
            }
            return;
        };

        if !Self::mode_configured(desired) || !enabled() || volume() == 0 {
            if let Some(p) = self.player.take() {
                p.kill_immediate();
            }
            return;
        }

        let target_volume = ((volume() as u16 * gain) / 100).min(200);

        if let Some(player) = self.player.as_mut() {
            if player.is_alive() && player.track == track {
                player.mode = desired;
                if player.volume != target_volume {
                    #[cfg(unix)]
                    let _ = player.send_volume(target_volume);
                    player.volume = target_volume;
                }
                return;
            }
        }

        // Stop outgoing player COMPLETELY before spawning the replacement so two
        // ambient players can never run simultaneously.
        if let Some(old) = self.player.take() {
            if allow_fade {
                old.fade_out_and_stop();
            } else {
                old.kill_immediate();
            }
        }

        let Some(directory) = audio_directory() else {
            return;
        };
        let path = directory.join(track);
        if !path.is_file() {
            return;
        }

        self.player = AmbientPlayer::spawn(desired, track, &path, target_volume);
    }

    fn force_stop_all(&mut self) {
        self.tui_active = false;
        self.op_depth = 0;
        self.recovery_depth = 0;
        self.charging_active = false;
        if let Some(p) = self.player.take() {
            p.kill_immediate();
        }
    }
}

/// Active ambient mode across the whole process.
#[cfg(test)]
pub fn current_ambient_mode() -> AmbientMode {
    ambient_coordinator()
        .lock()
        .map(|c| c.desired_mode())
        .unwrap_or(AmbientMode::Stopped)
}

/// Number of live ambient player processes currently tracked (must always be 0 or 1).
#[cfg(test)]
pub fn active_ambient_player_count() -> usize {
    ambient_coordinator()
        .lock()
        .map(|c| usize::from(c.player.is_some()))
        .unwrap_or(0)
}

/// RAII guard for substantial operations (downloads, installs, upgrades, repo retrieval, etc.).
///
/// Acquires operation ambience (`ambience.mp3`, 10 min, looped) when created.
/// Nested guards share the same running operation player without restarting it.
/// Dropping the outermost guard cleanly restores TUI ambience if the TUI session is still active,
/// or stops ambience completely in CLI mode.
pub struct OperationAmbienceGuard {
    recovery: bool,
    released: bool,
}

impl OperationAmbienceGuard {
    /// Enter normal operation ambience (`ambience.mp3`).
    pub fn start() -> Self {
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.op_depth = coord.op_depth.saturating_add(1);
            coord.reconcile(true);
        }
        Self {
            recovery: false,
            released: false,
        }
    }

    /// Enter automatic recovery ambience (`ambience.mp3` at recovery volume).
    #[allow(dead_code)]
    pub fn start_recovery() -> Self {
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.recovery_depth = coord.recovery_depth.saturating_add(1);
            coord.reconcile(true);
        }
        Self {
            recovery: true,
            released: false,
        }
    }

    /// Explicitly release this guard early (idempotent; also happens on `Drop`).
    pub fn finish(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Ok(mut coord) = ambient_coordinator().lock() {
            if self.recovery {
                coord.recovery_depth = coord.recovery_depth.saturating_sub(1);
            } else {
                coord.op_depth = coord.op_depth.saturating_sub(1);
            }
            coord.reconcile(true);
        }
    }
}

impl Drop for OperationAmbienceGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Handle representing a caller's hold on the single shared ambient coordinator.
///
/// Preserved for compatibility with `InstallPanel` and recovery screens while guaranteeing
/// that duplicate simultaneous ambient players can never be spawned.
pub struct AmbientAudio {
    held: Option<HeldAmbient>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeldAmbient {
    Tui,
    Operation,
    Recovery,
    Charging,
}

impl AmbientAudio {
    pub fn new() -> Self {
        Self { held: None }
    }

    /// Start (or keep running) operation ambience (`ambience.mp3`, 10 min, looped).
    #[allow(dead_code)]
    pub fn waiting(&mut self) {
        self.operation();
    }

    /// Start (or keep running) operation ambience (`ambience.mp3`, 10 min, looped).
    pub fn operation(&mut self) {
        if self.held == Some(HeldAmbient::Operation) {
            return;
        }
        self.stop();
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.op_depth = coord.op_depth.saturating_add(1);
            coord.reconcile(true);
        }
        self.held = Some(HeldAmbient::Operation);
    }

    /// Loop `ambience.mp3` at recovery volume during automatic recovery.
    pub fn recovery(&mut self) {
        if self.held == Some(HeldAmbient::Recovery) {
            return;
        }
        self.stop();
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.recovery_depth = coord.recovery_depth.saturating_add(1);
            coord.reconcile(true);
        }
        self.held = Some(HeldAmbient::Recovery);
    }

    #[allow(dead_code)]
    pub fn charging(&mut self) {
        if self.held == Some(HeldAmbient::Charging) {
            return;
        }
        self.stop();
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.charging_active = true;
            coord.reconcile(true);
        }
        self.held = Some(HeldAmbient::Charging);
    }

    /// Start (or keep running) the continuous TUI ambience loop (`TUI/login_menu-loop.mp3`).
    pub fn tui_session(&mut self) {
        if self.held == Some(HeldAmbient::Tui) {
            if let Ok(mut coord) = ambient_coordinator().lock() {
                coord.reconcile(false);
            }
            return;
        }
        self.stop();
        if let Ok(mut coord) = ambient_coordinator().lock() {
            coord.tui_active = true;
            coord.reconcile(true);
        }
        self.held = Some(HeldAmbient::Tui);
    }

    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.held.is_some()
            && ambient_coordinator()
                .lock()
                .is_ok_and(|c| c.player.is_some())
    }

    pub fn stop(&mut self) {
        let Some(prev) = self.held.take() else {
            return;
        };
        if let Ok(mut coord) = ambient_coordinator().lock() {
            match prev {
                HeldAmbient::Tui => coord.tui_active = false,
                HeldAmbient::Operation => coord.op_depth = coord.op_depth.saturating_sub(1),
                HeldAmbient::Recovery => {
                    coord.recovery_depth = coord.recovery_depth.saturating_sub(1);
                }
                HeldAmbient::Charging => coord.charging_active = false,
            }
            coord.reconcile(true);
        }
    }
}

impl Drop for AmbientAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Default for AmbientAudio {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Category 3: Low-latency Navigation & Instant UI SFX (latest-wins coalescing)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PendingInstant {
    path: PathBuf,
    volume: u16,
}

/// Latest-wins bounded state shared between the TUI thread and the nav audio worker.
///
/// Separate slots keep rapid navigation (`option-select.mp3`) from overwriting an immediately
/// following toggle/click, while ensuring stale navigation presses coalesce instead of piling up
/// in a deep FIFO queue.
#[derive(Debug, Default)]
struct NavQueueState {
    warm_up: Option<(PathBuf, PathBuf, u16)>,
    pending_nav: Option<PendingInstant>,
    pending_ui: Option<PendingInstant>,
    stop: bool,
}

impl NavQueueState {
    fn has_work(&self) -> bool {
        self.stop
            || self.warm_up.is_some()
            || self.pending_nav.is_some()
            || self.pending_ui.is_some()
    }
}

struct NavEngineHandle {
    state: std::sync::Arc<(Mutex<NavQueueState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

struct WarmVoice {
    child: Child,
    loaded_path: PathBuf,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(unix)]
    stream: Option<UnixStream>,
}

impl WarmVoice {
    #[cfg(unix)]
    fn spawn(prefix: &str, initial_file: &Path, volume: u16) -> Option<Self> {
        let socket = next_socket_path(prefix);
        let _ = std::fs::remove_file(&socket);

        let abs = initial_file
            .canonicalize()
            .unwrap_or_else(|_| initial_file.to_path_buf());

        let child = Command::new("mpv")
            .arg("--no-video")
            .arg("--really-quiet")
            .arg("--no-terminal")
            .arg("--idle=yes")
            .arg("--keep-open=yes")
            .arg("--pause=yes")
            .arg("--volume-max=200")
            .arg(format!("--volume={volume}"))
            .arg(format!("--input-ipc-server={}", socket.display()))
            .arg(&abs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        // Wait briefly for the Unix IPC socket to appear (off the TUI thread).
        for _ in 0..80 {
            if socket.exists() {
                if let Ok(stream) = UnixStream::connect(&socket) {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
                    return Some(Self {
                        child,
                        loaded_path: abs,
                        socket,
                        stream: Some(stream),
                    });
                }
            }
            thread::sleep(Duration::from_millis(10));
        }

        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&socket);
        None
    }

    #[cfg(unix)]
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(unix)]
    fn write_ipc(&mut self, payload: &[u8]) -> bool {
        if let Some(stream) = self.stream.as_mut() {
            if stream.write_all(payload).is_ok() {
                return true;
            }
        }
        // Reconnect once if the stream dropped while mpv is still alive.
        self.stream = None;
        if let Ok(mut stream) = UnixStream::connect(&self.socket) {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
            if stream.write_all(payload).is_ok() {
                self.stream = Some(stream);
                return true;
            }
        }
        false
    }

    /// Re-trigger playback immediately.
    ///
    /// - When the requested file is already loaded (always true for `TUI/option-select.mp3`
    ///   on the dedicated nav voices), sends `seek 0 absolute` + `pause false` (~0ms reload overhead).
    /// - When switching files (or when `force_reload` is set for ultra-short EOF clips like
    ///   `TUI/toggles-on.mp3`), sends `loadfile ... replace` + `pause false`.
    #[cfg(unix)]
    fn play(&mut self, path: &Path, volume: u16, force_reload: bool) -> bool {
        if !self.is_alive() {
            return false;
        }
        let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let same_file = !force_reload && abs == self.loaded_path;

        let payload = if same_file {
            format!(
                "{{\"command\":[\"set_property\",\"volume\",{volume}]}}\n\
                 {{\"command\":[\"seek\",0,\"absolute\"]}}\n\
                 {{\"command\":[\"set_property\",\"pause\",false]}}\n"
            )
        } else {
            let Some(path_str) = abs.to_str() else {
                return false;
            };
            let escaped = json_escape(path_str);
            format!(
                "{{\"command\":[\"set_property\",\"volume\",{volume}]}}\n\
                 {{\"command\":[\"loadfile\",\"{escaped}\",\"replace\"]}}\n\
                 {{\"command\":[\"set_property\",\"pause\",false]}}\n"
            )
        };

        if self.write_ipc(payload.as_bytes()) {
            self.loaded_path = abs;
            true
        } else {
            false
        }
    }

    fn shutdown(&mut self) {
        #[cfg(unix)]
        {
            self.stream = None;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for WarmVoice {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Pure round-robin voice selector for rapid overlapping navigation events.
#[derive(Debug, Default)]
struct VoiceRoundRobin {
    next: usize,
    count: usize,
}

impl VoiceRoundRobin {
    fn new(count: usize) -> Self {
        Self {
            next: 0,
            count: count.max(1),
        }
    }

    fn next_voice(&mut self) -> usize {
        let idx = self.next % self.count;
        self.next = self.next.wrapping_add(1);
        idx
    }
}

fn ensure_nav_engine() -> Option<std::sync::Arc<(Mutex<NavQueueState>, Condvar)>> {
    let mut slot = nav_engine_slot().lock().ok()?;
    if let Some(handle) = slot.as_ref() {
        return Some(std::sync::Arc::clone(&handle.state));
    }

    let state = std::sync::Arc::new((Mutex::new(NavQueueState::default()), Condvar::new()));
    let worker_state = std::sync::Arc::clone(&state);

    let worker = thread::Builder::new()
        .name("opm-nav-audio".into())
        .spawn(move || {
            let mut nav_voices: [Option<WarmVoice>; NAV_VOICE_COUNT] = [None, None];
            let mut ui_voice: Option<WarmVoice> = None;
            let mut rr = VoiceRoundRobin::new(NAV_VOICE_COUNT);

            loop {
                let (warm_up, pending_nav, pending_ui, stop) = {
                    let (lock, cvar) = &*worker_state;
                    let Ok(mut q) = lock.lock() else {
                        break;
                    };
                    while !q.has_work() {
                        match cvar.wait(q) {
                            Ok(guard) => q = guard,
                            Err(_) => return,
                        }
                    }
                    (
                        q.warm_up.take(),
                        q.pending_nav.take(),
                        q.pending_ui.take(),
                        q.stop,
                    )
                };

                if stop {
                    break;
                }

                if let Some((nav_path, ui_path, vol)) = warm_up {
                    #[cfg(unix)]
                    if enabled() && vol > 0 {
                        for (i, v) in nav_voices.iter_mut().enumerate() {
                            if v.is_none() && nav_path.is_file() {
                                *v = WarmVoice::spawn(&format!("nav-{i}"), &nav_path, vol);
                            }
                        }
                        if ui_voice.is_none() && ui_path.is_file() {
                            ui_voice = WarmVoice::spawn("ui", &ui_path, vol);
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = (nav_path, ui_path, vol);
                }

                // Trigger latest navigation sound immediately on the next warm nav voice.
                if let Some(req) = pending_nav {
                    if enabled() && req.volume > 0 && req.path.is_file() {
                        #[cfg(unix)]
                        {
                            let idx = rr.next_voice();
                            let played = nav_voices[idx]
                                .as_mut()
                                .is_some_and(|v| v.play(&req.path, req.volume, false));
                            if !played {
                                // Voice not ready yet or died: respawn warm voice lazily, and play
                                // immediately via bounded fallback ONLY while warming so the first
                                // keypress is still audible.
                                if nav_voices[idx].as_mut().is_none_or(|v| !v.is_alive()) {
                                    nav_voices[idx] = WarmVoice::spawn(
                                        &format!("nav-{idx}"),
                                        &req.path,
                                        req.volume,
                                    );
                                    if let Some(v) = nav_voices[idx].as_mut() {
                                        let _ = v.play(&req.path, req.volume, false);
                                    } else {
                                        spawn_sfx_process(&req.path, req.volume);
                                    }
                                }
                            }
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = rr.next_voice();
                            spawn_sfx_process(&req.path, req.volume);
                        }
                    }
                }

                // Trigger latest instant UI sound (toggle/click) on the dedicated UI voice.
                if let Some(req) = pending_ui {
                    if enabled() && req.volume > 0 && req.path.is_file() {
                        #[cfg(unix)]
                        {
                            // Force reload on UI voice so ultra-short clips (e.g. 0.24s toggles-on)
                            // reliably restart from 0 after hitting EOF on Android OpenSL ES.
                            let played = ui_voice
                                .as_mut()
                                .is_some_and(|v| v.play(&req.path, req.volume, true));
                            if !played {
                                ui_voice = WarmVoice::spawn("ui", &req.path, req.volume);
                                if let Some(v) = ui_voice.as_mut() {
                                    let _ = v.play(&req.path, req.volume, true);
                                } else {
                                    spawn_sfx_process(&req.path, req.volume);
                                }
                            }
                        }
                        #[cfg(not(unix))]
                        spawn_sfx_process(&req.path, req.volume);
                    }
                }
            }

            // Guarantee cleanup on exit or unexpected disconnect.
            for v in nav_voices.iter_mut() {
                if let Some(mut voice) = v.take() {
                    voice.shutdown();
                }
            }
            if let Some(mut voice) = ui_voice.take() {
                voice.shutdown();
            }
        })
        .ok()?;

    let cloned = std::sync::Arc::clone(&state);
    *slot = Some(NavEngineHandle {
        state,
        worker: Some(worker),
    });
    Some(cloned)
}

/// Pre-warm the 2 navigation `mpv` IPC voices + 1 UI voice off the TUI input thread.
pub fn warm_nav_voices() {
    if !enabled() || volume() == 0 || !settings().stage_sounds {
        return;
    }
    let Some(directory) = audio_directory() else {
        return;
    };
    let nav_path = directory.join("TUI").join("option-select.mp3");
    let ui_path = directory.join("TUI").join("toggles-on.mp3");
    if !nav_path.is_file() && !ui_path.is_file() {
        return;
    }
    if let Some(state) = ensure_nav_engine() {
        let (lock, cvar) = &*state;
        if let Ok(mut q) = lock.lock() {
            q.warm_up = Some((nav_path, ui_path, volume() as u16));
            cvar.notify_one();
        }
    }
}

/// Shut down all warm navigation & UI voices and remove their IPC sockets.
pub fn stop_nav_voices() {
    let taken = nav_engine_slot().lock().ok().and_then(|mut s| s.take());
    if let Some(mut handle) = taken {
        let (lock, cvar) = &*handle.state;
        if let Ok(mut q) = lock.lock() {
            q.pending_nav = None;
            q.pending_ui = None;
            q.warm_up = None;
            q.stop = true;
            cvar.notify_all();
        }
        if let Some(worker) = handle.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Non-blocking latest-wins trigger for rapid navigation (`TUI/option-select.mp3`).
fn enqueue_nav_sound(filename: &str, gain_percent: u16) {
    if !enabled() || volume() == 0 || !sound_enabled("TUI", filename) {
        return;
    }
    let Some(directory) = audio_directory() else {
        return;
    };
    let path = directory.join("TUI").join(filename);
    if !path.is_file() {
        return;
    }
    let playback_volume = ((volume() as u16 * gain_percent) / 100).min(200);
    if let Some(state) = ensure_nav_engine() {
        let (lock, cvar) = &*state;
        if let Ok(mut q) = lock.lock() {
            q.pending_nav = Some(PendingInstant {
                path,
                volume: playback_volume,
            });
            cvar.notify_one();
        }
    }
}

/// Non-blocking latest-wins trigger for rapid UI toggle/click sounds.
fn enqueue_ui_sound(filename: &str, gain_percent: u16) {
    if !enabled() || volume() == 0 || !sound_enabled("TUI", filename) {
        return;
    }
    let Some(directory) = audio_directory() else {
        return;
    };
    let path = directory.join("TUI").join(filename);
    if !path.is_file() {
        return;
    }
    let playback_volume = ((volume() as u16 * gain_percent) / 100).min(200);
    if let Some(state) = ensure_nav_engine() {
        let (lock, cvar) = &*state;
        if let Ok(mut q) = lock.lock() {
            q.pending_ui = Some(PendingInstant {
                path,
                volume: playback_volume,
            });
            cvar.notify_one();
        }
    }
}

// ---------------------------------------------------------------------------
// RAII TUI Audio Session
// ---------------------------------------------------------------------------

/// RAII session owning TUI ambience + warm navigation/UI voices for the lifetime of the TUI.
/// Dropping it (normal exit, Ctrl+C, error, or panic) stops & reaps every audio process.
pub struct TuiAudioSession {
    ambient: AmbientAudio,
}

impl TuiAudioSession {
    pub fn start() -> Self {
        let mut ambient = AmbientAudio::new();
        ambient.tui_session();
        warm_nav_voices();
        Self { ambient }
    }

    /// Apply live config changes made inside the TUI Configuration screen.
    pub fn sync_config(&mut self, config: &opm_config::AudioConfig, no_audio_override: bool) {
        let mut effective = config.clone();
        if no_audio_override {
            effective.enabled = false;
        }
        configure(effective.clone());

        if no_audio_override || !effective.enabled || effective.master_volume == 0 {
            stop_all();
            self.ambient.held = None;
            return;
        }

        if effective.waiting_ambience {
            self.ambient.tui_session();
        } else {
            self.ambient.stop();
        }

        if effective.stage_sounds {
            warm_nav_voices();
        } else {
            stop_nav_voices();
        }
    }

    #[cfg(test)]
    pub fn ambient_active(&self) -> bool {
        self.ambient.is_active()
    }
}

impl Drop for TuiAudioSession {
    fn drop(&mut self) {
        self.ambient.stop();
        stop_all();
    }
}

// ---------------------------------------------------------------------------
// Adaptive progress audio (progress-tick.mp3 stays disabled)
// ---------------------------------------------------------------------------

/// Adaptive progress cues based on measured download throughput (`progress-tick.mp3` stays disabled).
pub struct ProgressAudio {
    last_bytes: u64,
    last_sample: Option<std::time::Instant>,
    last_cue: Option<std::time::Instant>,
    smoothed_bytes_per_second: f64,
}

impl ProgressAudio {
    pub fn new() -> Self {
        Self {
            last_bytes: 0,
            last_sample: None,
            last_cue: None,
            smoothed_bytes_per_second: 0.0,
        }
    }

    pub fn update(&mut self, current: u64) {
        if !enabled() || volume() == 0 || !settings().progress_blips {
            return;
        }

        let now = std::time::Instant::now();
        let Some(previous_sample) = self.last_sample else {
            self.last_bytes = current;
            self.last_sample = Some(now);
            return;
        };

        let elapsed = now.duration_since(previous_sample).as_secs_f64();
        if elapsed < 0.25 {
            return;
        }

        let bytes = current.saturating_sub(self.last_bytes);
        let measured = bytes as f64 / elapsed;
        self.smoothed_bytes_per_second = if self.smoothed_bytes_per_second == 0.0 {
            measured
        } else {
            self.smoothed_bytes_per_second * 0.65 + measured * 0.35
        };

        self.last_bytes = current;
        self.last_sample = Some(now);

        let interval = if self.smoothed_bytes_per_second >= 8.0 * 1024.0 * 1024.0 {
            return;
        } else if self.smoothed_bytes_per_second >= 2.0 * 1024.0 * 1024.0 {
            Duration::from_millis(450)
        } else if self.smoothed_bytes_per_second >= 256.0 * 1024.0 {
            Duration::from_millis(750)
        } else if self.smoothed_bytes_per_second >= 16.0 * 1024.0 {
            Duration::from_millis(1200)
        } else {
            Duration::from_millis(2000)
        };

        if self
            .last_cue
            .is_some_and(|last| now.duration_since(last) < interval)
        {
            return;
        }

        self.last_cue = Some(now);

        let _ = thread::Builder::new()
            .name("opm-progress-audio".into())
            .spawn(|| play_file_in_with_gain("", "progress-blip.mp3", 32));
    }
}

impl Default for ProgressAudio {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Category 4: Important one-shot SFX pool (never interrupted by nav/UI)
// ---------------------------------------------------------------------------

fn spawn_mpv_or_fallback(path: &Path, playback_volume: u16) -> Option<Child> {
    if !enabled() || playback_volume == 0 {
        return None;
    }
    Command::new("mpv")
        .arg("--no-video")
        .arg("--really-quiet")
        .arg("--no-terminal")
        .arg("--volume-max=200")
        .arg(format!("--volume={playback_volume}"))
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("termux-media-player")
                .arg("play")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .ok()
}

/// Handle for the cinematic startup intro audio (`intro.mp3`).
/// Reuses the existing `mpv` playback engine and stops immediately when dropped or skipped.
pub struct IntroAudioGuard {
    child: Option<Child>,
}

impl IntroAudioGuard {
    pub fn start(sound_enabled: bool) -> Self {
        if !sound_enabled || !enabled() {
            return Self { child: None };
        }
        let vol = volume();
        if vol == 0 {
            return Self { child: None };
        }
        let Some(path) = audio_directory().map(|dir| dir.join("intro.mp3")) else {
            return Self { child: None };
        };
        if !path.is_file() {
            return Self { child: None };
        }
        let child = spawn_mpv_or_fallback(&path, (vol as u16).min(150));
        Self { child }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            reap(child);
        }
    }
}

impl Drop for IntroAudioGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn an important one-shot SFX inside the bounded `ACTIVE_SFX_POOL`.
/// Never touches ambient, navigation, UI, or completion players.
fn spawn_sfx_process(path: &Path, playback_volume: u16) {
    if let Some(child) = spawn_mpv_or_fallback(path, playback_volume) {
        let evicted = if let Ok(mut guard) = sfx_pool().lock() {
            insert_bounded(&mut guard, child, MAX_CONCURRENT_SFX, |c| {
                matches!(c.try_wait(), Ok(Some(_)))
            })
        } else {
            reap(child);
            Vec::new()
        };

        for mut old in evicted {
            if !matches!(old.try_wait(), Ok(Some(_))) {
                let _ = old.kill();
            }
            reap(old);
        }
    }
}

fn play_file(filename: &str) {
    play_file_with_gain(filename, 100);
}

fn play_file_with_gain(filename: &str, gain_percent: u16) {
    play_file_in_with_gain("", filename, gain_percent);
}

fn play_file_in_with_gain(subdirectory: &str, filename: &str, gain_percent: u16) {
    if !enabled() || volume() == 0 || !sound_enabled(subdirectory, filename) {
        return;
    }

    let Some(directory) = audio_directory() else {
        return;
    };

    let path = directory.join(subdirectory).join(filename);
    if !path.is_file() {
        return;
    }

    let playback_volume = ((volume() as u16 * gain_percent) / 100).min(200);
    spawn_sfx_process(&path, playback_volume);
}

// ---------------------------------------------------------------------------
// Category 5: Dedicated Completion SFX (restricted to major milestones)
// ---------------------------------------------------------------------------

pub struct PreloadedCompletion {
    child: Option<Child>,
    #[cfg(unix)]
    socket: PathBuf,
}

impl PreloadedCompletion {
    pub fn play(&mut self) {
        if !enabled() || volume() == 0 || !settings().completion_sound {
            self.cancel();
            return;
        }

        #[cfg(unix)]
        {
            let sent = UnixStream::connect(&self.socket)
                .and_then(|mut stream| {
                    stream.write_all(br#"{"command":["set_property","pause",false]}"#)?;
                    stream.write_all(b"\n")?;
                    Ok(())
                })
                .is_ok();

            if sent {
                if let Some(child) = self.child.take() {
                    if let Ok(mut slot) = completion_slot().lock() {
                        if let Some(mut old) = slot.replace(child) {
                            if !matches!(old.try_wait(), Ok(Some(_))) {
                                let _ = old.kill();
                            }
                            reap(old);
                        }
                    } else {
                        reap(child);
                    }
                }
                let _ = std::fs::remove_file(&self.socket);
                return;
            }
        }

        self.cancel();
        completion();
    }

    fn cancel(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for PreloadedCompletion {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn preload_completion() -> Option<PreloadedCompletion> {
    if !enabled() || volume() == 0 || !settings().completion_sound {
        return None;
    }

    let directory = audio_directory()?;
    let path = directory.join("completion-chime.mp3");
    if !path.is_file() {
        return None;
    }

    #[cfg(unix)]
    {
        let socket = next_socket_path("cmp");
        let _ = std::fs::remove_file(&socket);

        let child = Command::new("mpv")
            .arg("--no-video")
            .arg("--really-quiet")
            .arg("--no-terminal")
            .arg("--pause=yes")
            .arg("--volume-max=200")
            .arg(format!("--volume={}", volume()))
            .arg(format!("--input-ipc-server={}", socket.display()))
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        for _ in 0..50 {
            if socket.exists() && UnixStream::connect(&socket).is_ok() {
                return Some(PreloadedCompletion {
                    child: Some(child),
                    socket,
                });
            }
            thread::sleep(Duration::from_millis(10));
        }

        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&socket);
    }

    None
}

/// Play the restricted completion chime (`completion-chime.mp3`) inside its dedicated slot.
///
/// Only call for genuinely significant acquisition/completion milestones:
/// - Successful package download & verification/install completion.
/// - Verified self-update completion.
pub fn completion() {
    if !enabled() || volume() == 0 || !sound_enabled("", "completion-chime.mp3") {
        return;
    }
    let Some(directory) = audio_directory() else {
        return;
    };
    let path = directory.join("completion-chime.mp3");
    if !path.is_file() {
        return;
    }
    let playback_volume = (volume() as u16).min(200);
    if let Some(child) = spawn_mpv_or_fallback(&path, playback_volume) {
        let old = completion_slot()
            .lock()
            .ok()
            .and_then(|mut s| s.replace(child));
        if let Some(mut old) = old {
            if !matches!(old.try_wait(), Ok(Some(_))) {
                let _ = old.kill();
            }
            reap(old);
        }
    }
}

// ---------------------------------------------------------------------------
// Public Semantic Event API
// ---------------------------------------------------------------------------

pub fn stage_complete() {
    play_file("stage-complete.mp3");
}

pub fn confirm() {
    play_file_with_gain("confirm.mp3", 200);
}

/// Play a randomized ordinary error sound (`error-1.mp3` or `error-2.mp3`).
pub fn failure() {
    let pick = FAILURE_VARIANT.fetch_add(1, Ordering::Relaxed)
        ^ (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as usize);
    if pick % 2 == 0 {
        play_file("error-1.mp3");
    } else {
        play_file("error-2.mp3");
    }
}

/// Play `error-2.mp3` specifically (used for the recovery cancellation warning).
pub fn error_two() {
    play_file("error-2.mp3");
}

pub fn invalid() {
    play_file_with_gain("invalid.mp3", 150);
}

pub fn missing() {
    play_file_with_gain("missing.mp3", 150);
}

pub fn network_unavailable() {
    play_file("failed-to-send_can't-be-reached_something-went-wrong.mp3");
}

pub fn security_warning() {
    play_file("error-3-semi-critical_security-flaw.mp3");
}

pub fn recovery_failed() {
    play_file("recovery-failed.mp3");
}

/// Immediate repetitive navigation sound (`TUI/option-select.mp3`, warm dual-voice `seek 0`).
pub fn tui_select() {
    enqueue_nav_sound("option-select.mp3", 100);
}

/// Immediate action/input click (`TUI/click-download_send_upload.mp3`, warm UI voice).
pub fn tui_click() {
    enqueue_ui_sound("click-download_send_upload.mp3", 100);
}

/// Immediate toggle switch sound (`TUI/toggles-on.mp3`, warm UI voice).
pub fn tui_toggle() {
    enqueue_ui_sound("toggles-on.mp3", 100);
}

/// Important approval chime (`TUI/approved.mp3`, isolated from nav voices so it is never cut off).
pub fn tui_approved() {
    play_file_in_with_gain("TUI", "approved.mp3", APPROVED_GAIN_PERCENT);
}

/// Important unavailable cue (`TUI/unavailable.mp3`, isolated from nav voices so it is never cut off).
pub fn tui_unavailable() {
    play_file_in_with_gain("TUI", "unavailable.mp3", 100);
}

/// Dedicated upload/publish success cue (`TUI/upload-successful.mp3`, important SFX pool).
#[allow(dead_code)]
pub fn tui_upload_successful() {
    play_file_in_with_gain("TUI", "upload-successful.mp3", 100);
}

// ---------------------------------------------------------------------------
// Foreground sequential test runner (`OPM_TEST_AUDIO=...`)
// ---------------------------------------------------------------------------

/// Play a test asset in the foreground so test tracks cannot overlap.
fn play_test_file(filename: &str, gain_percent: u16) -> bool {
    if !enabled() || volume() == 0 {
        eprintln!("Audio testing is disabled (check audio.enabled, master_volume, or OPM_AUDIO).");
        return false;
    }

    let Some(directory) = audio_directory() else {
        eprintln!("Could not locate the OPM audio asset directory.");
        return false;
    };

    let path = directory.join(filename);
    if !path.is_file() {
        eprintln!("Audio test asset is missing: {}", path.display());
        return false;
    }

    let playback_volume = ((volume() as u16 * gain_percent) / 100).min(200);

    match Command::new("mpv")
        .arg("--no-video")
        .arg("--really-quiet")
        .arg("--no-terminal")
        .arg("--volume-max=200")
        .arg(format!("--volume={playback_volume}"))
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(error) => {
            eprintln!("Could not run MPV: {error}. Sequential audio tests require MPV.");
            false
        }
    }
}

/// Play one named asset, or the complete test set sequentially.
pub fn test_sound(name: &str) -> bool {
    let name = name.to_ascii_lowercase();

    if name == "all" {
        let tracks = [
            ("TUI/option-select.mp3", 100),
            ("TUI/click-download_send_upload.mp3", 100),
            ("TUI/toggles-on.mp3", 100),
            ("TUI/approved.mp3", APPROVED_GAIN_PERCENT),
            ("TUI/unavailable.mp3", 100),
            ("TUI/upload-successful.mp3", 100),
            ("error-1.mp3", 100),
            ("error-2.mp3", 100),
            ("invalid.mp3", 150),
            ("missing.mp3", 150),
            (
                "failed-to-send_can't-be-reached_something-went-wrong.mp3",
                100,
            ),
            ("error-3-semi-critical_security-flaw.mp3", 100),
            ("recovery-failed.mp3", 100),
            ("stage-complete.mp3", 100),
            ("completion-chime.mp3", 100),
            ("confirm.mp3", 200),
            ("charging-chime.mp3", 100),
        ];

        for (index, (filename, gain)) in tracks.iter().enumerate() {
            eprintln!("Audio test {}/{}: {}", index + 1, tracks.len(), filename);

            if !play_test_file(filename, *gain) {
                return false;
            }

            if index + 1 < tracks.len() {
                thread::sleep(Duration::from_millis(250));
            }
        }

        return true;
    }

    let (filename, gain) = match name.as_str() {
        "tui-ambience" => (TUI_AMBIENCE_TRACK, TUI_AMBIENCE_GAIN_PERCENT),
        "operation-ambience" => (OPERATION_AMBIENCE_TRACK, OP_AMBIENCE_GAIN_PERCENT),
        "nav" | "select" => ("TUI/option-select.mp3", 100),
        "click" => ("TUI/click-download_send_upload.mp3", 100),
        "toggle" => ("TUI/toggles-on.mp3", 100),
        "approved" => ("TUI/approved.mp3", APPROVED_GAIN_PERCENT),
        "unavailable" => ("TUI/unavailable.mp3", 100),
        "upload-successful" => ("TUI/upload-successful.mp3", 100),
        "error-1" => ("error-1.mp3", 100),
        "error-2" => ("error-2.mp3", 100),
        "failure" => ("error-2.mp3", 100),
        "invalid" => ("invalid.mp3", 150),
        "missing" => ("missing.mp3", 150),
        "network" => (
            "failed-to-send_can't-be-reached_something-went-wrong.mp3",
            100,
        ),
        "security" => ("error-3-semi-critical_security-flaw.mp3", 100),
        "recovery" => ("recovery-failed.mp3", 100),
        "stage" => ("stage-complete.mp3", 100),
        "completion" => ("completion-chime.mp3", 100),
        "confirm" => ("confirm.mp3", 200),
        "charging-chime" => ("charging-chime.mp3", 100),
        _ => return false,
    };

    play_test_file(filename, gain)
}

#[cfg(test)]
mod tests {
    use super::*;

    static AUDIO_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn progress_tick_remains_disabled() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!sound_enabled("", "progress-tick.mp3"));
        configure(opm_config::AudioConfig {
            enabled: true,
            progress_blips: true,
            stage_sounds: true,
            completion_sound: true,
            error_sounds: true,
            ..opm_config::AudioConfig::default()
        });
        assert!(!sound_enabled("", "progress-tick.mp3"));
        configure(opm_config::AudioConfig::default());
    }

    #[test]
    fn ambience_asset_selection_matches_audited_tracks() {
        assert_eq!(TUI_AMBIENCE_TRACK, "TUI/login_menu-loop.mp3");
        assert_eq!(OPERATION_AMBIENCE_TRACK, "ambience.mp3");
        assert_eq!(
            AmbientMode::Tui.track_spec(),
            Some(("TUI/login_menu-loop.mp3", TUI_AMBIENCE_GAIN_PERCENT))
        );
        assert_eq!(
            AmbientMode::Operation.track_spec(),
            Some(("ambience.mp3", OP_AMBIENCE_GAIN_PERCENT))
        );
        assert_eq!(
            AmbientMode::Recovery.track_spec(),
            Some(("ambience.mp3", RECOVERY_AMBIENCE_GAIN_PERCENT))
        );
        assert_eq!(AmbientMode::Stopped.track_spec(), None);
    }

    #[test]
    fn ambient_mode_resolution_prevents_simultaneous_ambience() {
        assert_eq!(
            resolve_ambient_mode(false, 0, 0, false),
            AmbientMode::Stopped
        );
        assert_eq!(resolve_ambient_mode(true, 0, 0, false), AmbientMode::Tui);
        assert_eq!(
            resolve_ambient_mode(true, 1, 0, false),
            AmbientMode::Operation
        );
        assert_eq!(
            resolve_ambient_mode(false, 1, 0, false),
            AmbientMode::Operation
        );
        assert_eq!(
            resolve_ambient_mode(true, 2, 1, false),
            AmbientMode::Recovery
        );
        assert_eq!(
            resolve_ambient_mode(true, 0, 1, true),
            AmbientMode::Recovery
        );
        assert_eq!(
            resolve_ambient_mode(true, 0, 0, true),
            AmbientMode::Charging
        );
    }

    #[test]
    fn operation_guard_switches_and_restores_tui_ambience_without_overlap() {
        let mut coord = AmbientCoordinator::new();
        assert_eq!(coord.desired_mode(), AmbientMode::Stopped);

        // TUI boots -> TUI ambience active
        coord.tui_active = true;
        assert_eq!(coord.desired_mode(), AmbientMode::Tui);

        // Long operation starts -> switches to Operation ambience (never both)
        coord.op_depth = 1;
        assert_eq!(coord.desired_mode(), AmbientMode::Operation);

        // Nested operation / progress update -> stays Operation ambience
        coord.op_depth = 2;
        assert_eq!(coord.desired_mode(), AmbientMode::Operation);

        // First nested finishes -> still Operation ambience
        coord.op_depth = 1;
        assert_eq!(coord.desired_mode(), AmbientMode::Operation);

        // Operation completes -> restores TUI ambience automatically
        coord.op_depth = 0;
        assert_eq!(coord.desired_mode(), AmbientMode::Tui);

        // Recovery interrupts TUI -> Recovery ambience (same file ambience.mp3)
        coord.recovery_depth = 1;
        assert_eq!(coord.desired_mode(), AmbientMode::Recovery);
        coord.recovery_depth = 0;
        assert_eq!(coord.desired_mode(), AmbientMode::Tui);

        // TUI exits -> Stopped
        coord.force_stop_all();
        assert_eq!(coord.desired_mode(), AmbientMode::Stopped);
        assert!(coord.player.is_none());
    }

    #[test]
    fn operation_ambience_guard_is_idempotent_and_restores_tui_mode() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        configure(opm_config::AudioConfig {
            enabled: false,
            master_volume: 0,
            ..opm_config::AudioConfig::default()
        });
        stop_all();

        let session = TuiAudioSession::start();
        assert_eq!(current_ambient_mode(), AmbientMode::Tui);

        let mut op = OperationAmbienceGuard::start();
        assert_eq!(current_ambient_mode(), AmbientMode::Operation);

        // Nested guard keeps operation mode without resetting.
        let nested = OperationAmbienceGuard::start();
        assert_eq!(current_ambient_mode(), AmbientMode::Operation);
        drop(nested);
        assert_eq!(current_ambient_mode(), AmbientMode::Operation);

        // Explicit finish + subsequent drop must be idempotent.
        op.finish();
        assert_eq!(current_ambient_mode(), AmbientMode::Tui);
        op.finish();
        drop(op);
        assert_eq!(current_ambient_mode(), AmbientMode::Tui);

        drop(session);
        assert_eq!(current_ambient_mode(), AmbientMode::Stopped);
        assert_eq!(active_ambient_player_count(), 0);
        configure(opm_config::AudioConfig::default());
    }

    #[test]
    fn panic_unwind_cleans_up_tui_and_operation_guards() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        configure(opm_config::AudioConfig {
            enabled: false,
            master_volume: 0,
            ..opm_config::AudioConfig::default()
        });
        stop_all();

        let result = std::panic::catch_unwind(|| {
            let _session = TuiAudioSession::start();
            let _op = OperationAmbienceGuard::start();
            assert_eq!(current_ambient_mode(), AmbientMode::Operation);
            panic!("simulated panic");
        });
        assert!(result.is_err());
        assert_eq!(current_ambient_mode(), AmbientMode::Stopped);
        assert_eq!(active_ambient_player_count(), 0);
        configure(opm_config::AudioConfig::default());
    }

    #[test]
    fn force_disable_stops_every_category_and_overrides_env() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            env::set_var("OPM_AUDIO", "1");
        }
        let before = GLOBAL_DISABLE_EPOCH.load(Ordering::SeqCst);
        force_disable();
        assert!(!enabled());
        assert!(GLOBAL_DISABLE_EPOCH.load(Ordering::SeqCst) > before);
        assert_eq!(current_ambient_mode(), AmbientMode::Stopped);
        assert_eq!(active_ambient_player_count(), 0);

        // Calling any category while force-disabled must stay silent & stopped.
        let _op = OperationAmbienceGuard::start();
        assert_eq!(active_ambient_player_count(), 0);
        drop(_op);
        tui_select();
        tui_toggle();
        tui_click();
        tui_approved();
        tui_unavailable();
        failure();
        completion();
        assert_eq!(active_ambient_player_count(), 0);

        FORCE_DISABLED.store(false, Ordering::SeqCst);
        stop_all();
        unsafe {
            env::remove_var("OPM_AUDIO");
        }
    }

    #[test]
    fn rapid_nav_queue_coalesces_stale_inputs_and_preserves_ui_slot() {
        let mut q = NavQueueState::default();
        assert!(!q.has_work());

        // Simulate 50 rapid navigation inputs before worker wakes.
        for i in 0..50 {
            q.pending_nav = Some(PendingInstant {
                path: PathBuf::from(format!("nav-{i}.mp3")),
                volume: 100,
            });
        }
        assert!(q.has_work());
        // Only the latest navigation request is retained — stale ones never pile up!
        assert_eq!(
            q.pending_nav.as_ref().unwrap().path,
            PathBuf::from("nav-49.mp3")
        );

        // A quick toggle right after navigation does NOT overwrite the nav slot.
        q.pending_ui = Some(PendingInstant {
            path: PathBuf::from("TUI/toggles-on.mp3"),
            volume: 100,
        });
        assert_eq!(
            q.pending_nav.as_ref().unwrap().path,
            PathBuf::from("nav-49.mp3")
        );
        assert_eq!(
            q.pending_ui.as_ref().unwrap().path,
            PathBuf::from("TUI/toggles-on.mp3")
        );
    }

    #[test]
    fn sfx_pool_is_strictly_bounded_and_reaps_finished_first() {
        let mut slots: Vec<(usize, bool)> = Vec::new();
        assert!(insert_bounded(&mut slots, (1, false), 3, |x| x.1).is_empty());
        assert!(insert_bounded(&mut slots, (2, false), 3, |x| x.1).is_empty());
        assert!(insert_bounded(&mut slots, (3, false), 3, |x| x.1).is_empty());
        assert_eq!(slots.len(), 3);

        // 4th active sound evicts oldest (1), keeping total <= 3
        let evicted = insert_bounded(&mut slots, (4, false), 3, |x| x.1);
        assert_eq!(evicted, vec![(1, false)]);
        assert_eq!(slots.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 3, 4]);

        // Mark slot 3 done; adding 5 reaps finished 3 instead of evicting active 2
        slots[1].1 = true;
        let evicted2 = insert_bounded(&mut slots, (5, false), 3, |x| x.1);
        assert_eq!(evicted2, vec![(3, true)]);
        assert_eq!(slots.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 4, 5]);
    }

    #[test]
    fn nav_voice_round_robin_alternates_for_rapid_inputs() {
        let mut rr = VoiceRoundRobin::new(NAV_VOICE_COUNT);
        let seq: Vec<usize> = (0..6).map(|_| rr.next_voice()).collect();
        assert_eq!(seq, vec![0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn stop_helpers_are_idempotent_when_idle() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        stop_sfx();
        stop_completion();
        stop_ambient();
        stop_nav_voices();
        stop_all();
        stop_all();
    }

    #[test]
    fn ambient_audio_stop_is_idempotent_when_inactive() {
        let mut ambient = AmbientAudio::new();
        assert!(!ambient.is_active());
        ambient.stop();
        ambient.stop();
        assert!(!ambient.is_active());
    }

    #[test]
    fn tui_audio_session_cleanup_and_disabled_config() {
        let _g = AUDIO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        configure(opm_config::AudioConfig {
            enabled: false,
            master_volume: 0,
            ..opm_config::AudioConfig::default()
        });
        stop_all();

        let mut session = TuiAudioSession::start();
        assert!(!session.ambient_active());

        for _ in 0..20 {
            tui_select();
            tui_toggle();
            tui_click();
            tui_approved();
            tui_unavailable();
            failure();
            completion();
        }
        session.sync_config(
            &opm_config::AudioConfig {
                enabled: false,
                waiting_ambience: true,
                ..opm_config::AudioConfig::default()
            },
            true,
        );
        assert!(!session.ambient_active());
        drop(session);

        assert_eq!(active_ambient_player_count(), 0);
        configure(opm_config::AudioConfig::default());
    }

    #[test]
    fn completion_chime_restricted_to_major_milestones() {
        // Verify source-level discipline: completion() is only called from major
        // acquisition/completion milestones (InstallPanel::finish_success and self_update_github).
        let tui_src = include_str!("tui.rs");
        assert!(
            !tui_src.contains("audio::completion()"),
            "tui.rs must not trigger completion-chime.mp3 for ordinary TUI events"
        );
        let main_src = include_str!("main.rs");
        let main_calls = main_src.matches("audio::completion()").count();
        assert_eq!(
            main_calls, 1,
            "main.rs should only call audio::completion() once (verified self-update)"
        );
        let terminal_src = include_str!("terminal.rs");
        let term_calls = terminal_src.matches("crate::audio::completion()").count();
        assert_eq!(
            term_calls, 1,
            "terminal.rs should only call crate::audio::completion() once (InstallPanel::finish_success)"
        );
    }
}
