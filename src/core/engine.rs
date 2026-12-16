use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::core::aob::{scan_all_anchors, ResolvedAnchors};
use crate::core::features::{FeatureState, OneShotKind};
use crate::core::godot::GodotRuntime;
use crate::core::patch::{CodeCaveManager, PatchManager};
use crate::core::win32::{find_module_by_name, find_process_by_name, ModuleInfo, ProcessHandle};
use crate::shared::{
    AobAnchorStatus, CheatId, FeatureAvailability, MatchTelemetry, TrainerCommand, TrainerSnapshot,
};

pub const TARGET_PROCESS_NAME: &str = "Defilade.exe";
const DEFAULT_TICK_MS: u64 = 100;
const REATTACH_POLL_MS: u64 = 750;

/// Spawns the background core trainer engine thread and returns its command sender and join handle.
pub fn spawn_core_engine(
    snapshot: Arc<Mutex<TrainerSnapshot>>,
) -> (Sender<TrainerCommand>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .name("defilade-core-engine".to_string())
        .spawn(move || {
            let mut engine = EngineLoop::new(snapshot, rx);
            engine.run();
        })
        .expect("Failed to spawn core engine thread");
    (tx, handle)
}

/// RAII handle for the background core trainer engine; ensures clean restore and shutdown on `Drop`.
#[allow(dead_code)]
pub struct CoreEngine {
    tx: Option<Sender<TrainerCommand>>,
    handle: Option<JoinHandle<()>>,
}

#[allow(dead_code)]
impl CoreEngine {
    /// Starts the background core engine bound to `snapshot`.
    pub fn start(snapshot: Arc<Mutex<TrainerSnapshot>>) -> Self {
        let (tx, handle) = spawn_core_engine(snapshot);
        Self {
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    /// Returns a reference to the command channel sender if still active.
    pub fn sender(&self) -> Option<&Sender<TrainerCommand>> {
        self.tx.as_ref()
    }

    /// Sends a command to the core engine, ignoring channel errors if already stopped.
    pub fn send(&self, cmd: TrainerCommand) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// Signals `ShutdownAndRestore` and waits for the engine thread to exit cleanly.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(TrainerCommand::ShutdownAndRestore);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CoreEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Performs a synchronous, read-only live verification pass against `Defilade.exe`.
#[allow(dead_code)]
pub fn verify_live_once() -> TrainerSnapshot {
    let mut snap = TrainerSnapshot::default();
    let mut state = EngineState::new();
    state.try_attach(&mut snap);
    if state.is_ready() {
        state.run_tick(&mut snap);
    }
    snap
}

struct EngineState {
    proc: Option<ProcessHandle>,
    module: Option<ModuleInfo>,
    anchors: Option<ResolvedAnchors>,
    anchor_statuses: Vec<AobAnchorStatus>,
    rt: GodotRuntime,
    patches: PatchManager,
    caves: CodeCaveManager,
    features: FeatureState,
    last_action_msg: Option<String>,
    last_error: Option<String>,
    restored_cleanly: bool,
}

impl EngineState {
    fn new() -> Self {
        Self {
            proc: None,
            module: None,
            anchors: None,
            anchor_statuses: Vec::new(),
            rt: GodotRuntime::new(),
            patches: PatchManager::new(),
            caves: CodeCaveManager::new(),
            features: FeatureState::default(),
            last_action_msg: None,
            last_error: None,
            restored_cleanly: true,
        }
    }

    fn is_ready(&self) -> bool {
        self.proc.is_some() && self.anchors.is_some()
    }

    fn reset_disconnected(&mut self, msg: impl Into<String>) {
        self.proc = None;
        self.module = None;
        self.anchors = None;
        self.anchor_statuses.clear();
        self.rt.clear_cache();
        self.patches.clear_local();
        self.caves.clear_local();
        self.features.reset_on_process_exit();
        self.last_action_msg = Some(msg.into());
        self.restored_cleanly = true;
    }

    fn try_attach(&mut self, snap_out: &mut TrainerSnapshot) {
        let proc_info = match find_process_by_name(TARGET_PROCESS_NAME) {
            Ok(Some(p)) => p,
            Ok(None) => {
                self.last_error = None;
                snap_out.attached = false;
                snap_out.pid = None;
                snap_out.module_base = 0;
                snap_out.module_size = 0;
                snap_out.status_message = format!("Searching for {TARGET_PROCESS_NAME}...");
                snap_out.last_error = None;
                return;
            }
            Err(e) => {
                self.last_error = Some(e.clone());
                snap_out.last_error = Some(e);
                return;
            }
        };

        let module = match find_module_by_name(proc_info.pid, TARGET_PROCESS_NAME) {
            Ok(Some(m)) => m,
            Ok(None) => {
                snap_out.attached = false;
                snap_out.pid = Some(proc_info.pid);
                snap_out.status_message =
                    format!("Found PID {}, waiting for main module...", proc_info.pid);
                return;
            }
            Err(e) => {
                self.last_error = Some(e.clone());
                snap_out.last_error = Some(e);
                return;
            }
        };

        let proc = match ProcessHandle::open(proc_info.pid) {
            Ok(h) => h,
            Err(e) => {
                self.last_error = Some(e.clone());
                snap_out.last_error = Some(e);
                snap_out.status_message =
                    format!("Failed to open {TARGET_PROCESS_NAME} (PID {})", proc_info.pid);
                return;
            }
        };

        let (anchors_opt, statuses, scan_err) = scan_all_anchors(&proc, module.base);
        self.anchor_statuses = statuses.clone();
        snap_out.aob_anchors = statuses;
        snap_out.pid = Some(proc_info.pid);
        snap_out.module_base = module.base;
        snap_out.module_size = module.size;

        if let Some(anchors) = anchors_opt {
            self.proc = Some(proc);
            self.module = Some(module);
            self.anchors = Some(anchors);
            self.last_error = None;
            self.last_action_msg = None;
            snap_out.attached = true;
            snap_out.last_error = None;
        } else {
            self.last_error = scan_err.clone();
            snap_out.attached = false;
            snap_out.last_error = scan_err;
            snap_out.status_message = format!(
                "Found {TARGET_PROCESS_NAME} (PID {}), AOB scan incomplete",
                proc_info.pid
            );
        }
    }

    fn run_tick(&mut self, snap_out: &mut TrainerSnapshot) {
        let (Some(proc), Some(anchors)) = (self.proc.as_ref(), self.anchors.as_mut()) else {
            return;
        };
        if !proc.is_alive() {
            self.reset_disconnected(format!("{TARGET_PROCESS_NAME} exited. Searching..."));
            self.write_snapshot(snap_out, MatchTelemetry::default(), waiting_availability("Waiting for Defilade.exe..."));
            return;
        }

        anchors.refresh_singletons(proc);
        match self.features.tick(proc, anchors, &mut self.rt) {
            Ok((telemetry, availability)) => {
                self.last_error = None;
                self.write_snapshot(snap_out, telemetry, availability);
            }
            Err(e) => {
                self.last_error = Some(e);
                self.write_snapshot(
                    snap_out,
                    MatchTelemetry::default(),
                    waiting_availability("Waiting for Godot runtime..."),
                );
            }
        }
    }

    fn handle_command(&mut self, cmd: TrainerCommand) -> bool {
        match cmd {
            TrainerCommand::SetCheatEnabled(id, enable) => {
                if let Some(anchors) = self.anchors.as_mut() {
                    if let Some(proc) = self.proc.as_ref() {
                        anchors.refresh_singletons(proc);
                    }
                }
                match self.features.set_cheat_enabled(
                    id,
                    enable,
                    self.proc.as_ref(),
                    self.anchors.as_ref(),
                    &mut self.rt,
                ) {
                    Ok(()) => {
                        self.last_error = None;
                        self.last_action_msg = Some(format!(
                            "{}: {}",
                            id.label(),
                            if enable { "ON" } else { "OFF (restored)" }
                        ));
                    }
                    Err(e) => self.last_error = Some(e),
                }
            }
            TrainerCommand::TriggerOneShot(action) => {
                self.run_one_shot(OneShotKind::Action(action));
            }
            TrainerCommand::SetPlayerTickets(v) => {
                self.run_one_shot(OneShotKind::SetPlayerTickets(v));
            }
            TrainerCommand::SetEnemyTickets(v) => {
                self.run_one_shot(OneShotKind::SetEnemyTickets(v));
            }
            TrainerCommand::SetPlayerSupplies(v) => {
                self.run_one_shot(OneShotKind::SetPlayerSupplies(v));
            }
            TrainerCommand::SetPlayerManpower(v) => {
                self.run_one_shot(OneShotKind::SetPlayerManpower(v));
            }
            TrainerCommand::SetGameSpeed(v) => {
                let clamped = v.clamp(0.1, 20.0);
                self.features.game_speed_target = clamped;
                self.last_action_msg = Some(format!("Game speed target set to {clamped:.2}x"));
            }
            TrainerCommand::SetUnlimitedSupplyTarget(v) => {
                let clamped = v.max(0.0);
                self.features.unlimited_supply_target = clamped;
                self.last_action_msg = Some(format!("Unlimited supply target set to {clamped:.0}"));
            }
            TrainerCommand::SetTickIntervalMs(_) => {}
            TrainerCommand::DisableAllAndRestore => {
                self.restore_everything("All features disabled and restored cleanly");
            }
            TrainerCommand::ShutdownAndRestore => {
                self.restore_everything("Restored all features and shut down cleanly");
                return true;
            }
        }
        false
    }

    fn run_one_shot(&mut self, kind: OneShotKind) {
        let (Some(proc), Some(anchors)) = (self.proc.as_ref(), self.anchors.as_mut()) else {
            self.last_error = Some("Not attached to Defilade.exe".to_string());
            return;
        };
        anchors.refresh_singletons(proc);
        match self.features.execute_one_shot(proc, anchors, &mut self.rt, kind) {
            Ok(msg) => {
                self.last_error = None;
                self.last_action_msg = Some(msg);
            }
            Err(e) => {
                self.last_error = Some(e);
            }
        }
    }

    fn restore_everything(&mut self, ok_msg: &str) {
        let feat_res = self.features.disable_all_and_restore(
            self.proc.as_ref(),
            self.anchors.as_ref(),
            &mut self.rt,
            &mut self.patches,
        );
        let cave_res = if let Some(proc) = self.proc.as_ref() {
            if proc.is_alive() {
                self.caves.free_all(proc)
            } else {
                self.caves.clear_local();
                Ok(())
            }
        } else {
            self.caves.clear_local();
            Ok(())
        };

        match (feat_res, cave_res) {
            (Ok(()), Ok(())) => {
                self.restored_cleanly = true;
                self.last_error = None;
                self.last_action_msg = Some(ok_msg.to_string());
            }
            (Err(e), _) | (_, Err(e)) => {
                self.restored_cleanly = false;
                self.last_error = Some(e);
            }
        }
    }

    fn write_snapshot(
        &self,
        snap: &mut TrainerSnapshot,
        telemetry: MatchTelemetry,
        availability: BTreeMap<CheatId, FeatureAvailability>,
    ) {
        snap.attached = self.proc.is_some() && self.anchors.is_some();
        snap.pid = self.proc.as_ref().map(ProcessHandle::pid);
        snap.process_name = TARGET_PROCESS_NAME.to_string();
        snap.module_base = self.module.as_ref().map(|m| m.base).unwrap_or(0);
        snap.module_size = self.module.as_ref().map(|m| m.size).unwrap_or(0);
        snap.aob_anchors = self.anchor_statuses.clone();
        snap.enabled = self.features.enabled.clone();
        snap.availability = availability;
        snap.telemetry = telemetry;
        snap.game_speed_target = self.features.game_speed_target;
        snap.unlimited_supply_target = self.features.unlimited_supply_target;
        snap.last_error = self.last_error.clone();
        snap.restored_cleanly = self.restored_cleanly;

        snap.status_message = if let Some(msg) = &self.last_action_msg {
            msg.clone()
        } else if snap.attached {
            if snap.telemetry.multiplayer_blocked {
                format!(
                    "Attached (PID {}) — Multiplayer detected (offline-only)",
                    snap.pid.unwrap_or(0)
                )
            } else if snap.telemetry.in_match {
                let mode = if snap.telemetry.mode_label.is_empty() {
                    "Match"
                } else {
                    &snap.telemetry.mode_label
                };
                format!("Attached (PID {}) — {mode} active", snap.pid.unwrap_or(0))
            } else {
                format!("Attached (PID {}) — Waiting for match", snap.pid.unwrap_or(0))
            }
        } else {
            format!("Searching for {TARGET_PROCESS_NAME}...")
        };
    }
}

struct EngineLoop {
    snapshot: Arc<Mutex<TrainerSnapshot>>,
    rx: Receiver<TrainerCommand>,
    tick_interval: Duration,
    state: EngineState,
    last_attach_try: Instant,
}

impl EngineLoop {
    fn new(snapshot: Arc<Mutex<TrainerSnapshot>>, rx: Receiver<TrainerCommand>) -> Self {
        Self {
            snapshot,
            rx,
            tick_interval: Duration::from_millis(DEFAULT_TICK_MS),
            state: EngineState::new(),
            last_attach_try: Instant::now() - Duration::from_millis(REATTACH_POLL_MS),
        }
    }

    fn run(&mut self) {
        loop {
            let tick_start = Instant::now();
            let mut should_exit = false;

            while let Ok(cmd) = self.rx.try_recv() {
                if let TrainerCommand::SetTickIntervalMs(ms) = cmd {
                    self.tick_interval = Duration::from_millis(ms.clamp(16, 1000));
                } else if self.state.handle_command(cmd) {
                    should_exit = true;
                    break;
                }
            }

            if should_exit {
                let mut guard = self.snapshot.lock().unwrap();
                self.state.write_snapshot(
                    &mut guard,
                    MatchTelemetry::default(),
                    waiting_availability("Trainer shut down"),
                );
                break;
            }

            {
                let mut guard = self.snapshot.lock().unwrap();
                if !self.state.is_ready() {
                    if self.last_attach_try.elapsed() >= Duration::from_millis(REATTACH_POLL_MS) {
                        self.last_attach_try = Instant::now();
                        self.state.try_attach(&mut guard);
                    }
                }
                if self.state.is_ready() {
                    self.state.run_tick(&mut guard);
                } else {
                    guard.enabled = self.state.features.enabled.clone();
                    guard.game_speed_target = self.state.features.game_speed_target;
                    guard.unlimited_supply_target = self.state.features.unlimited_supply_target;
                    guard.restored_cleanly = self.state.restored_cleanly;
                }
            }

            let elapsed = tick_start.elapsed();
            let wait = self.tick_interval.saturating_sub(elapsed);
            if !wait.is_zero() {
                match self.rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        let shutdown = if let TrainerCommand::SetTickIntervalMs(ms) = cmd {
                            self.tick_interval = Duration::from_millis(ms.clamp(16, 1000));
                            false
                        } else {
                            self.state.handle_command(cmd)
                        };
                        if shutdown {
                            let mut guard = self.snapshot.lock().unwrap();
                            self.state.write_snapshot(
                                &mut guard,
                                MatchTelemetry::default(),
                                waiting_availability("Trainer shut down"),
                            );
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        self.state
                            .restore_everything("Command channel closed; restored all features");
                        let mut guard = self.snapshot.lock().unwrap();
                        self.state.write_snapshot(
                            &mut guard,
                            MatchTelemetry::default(),
                            waiting_availability("Trainer shut down"),
                        );
                        break;
                    }
                }
            }
        }
    }
}

fn waiting_availability(reason: &str) -> BTreeMap<CheatId, FeatureAvailability> {
    let mut map = BTreeMap::new();
    for &id in CheatId::ALL {
        map.insert(
            id,
            FeatureAvailability {
                available: false,
                reason: reason.to_string(),
            },
        );
    }
    map
}
