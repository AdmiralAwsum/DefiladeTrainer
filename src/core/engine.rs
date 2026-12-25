use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::core::aob::{scan_all_anchors, ResolvedAnchors};
use crate::core::features::{
    classify_session, is_ui_companion_cheat, FeatureState, OneShotKind, SplitSessionKind,
};
use crate::core::godot::GodotRuntime;
use crate::core::patch::{CodeCaveManager, PatchManager};
use crate::core::win32::{
    find_all_processes_by_name, find_module_by_name, ModuleInfo, ProcessHandle,
};
use crate::shared::{
    AobAnchorStatus, CheatId, FeatureAvailability, MatchTelemetry, TrainerCommand, TrainerSnapshot,
};

pub const TARGET_PROCESS_NAME: &str = "Defilade.exe";
const DEFAULT_TICK_MS: u64 = 100;
const REATTACH_POLL_MS: u64 = 750;
const COMPANION_POLL_MS: u64 = 600;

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

struct AttachedTarget {
    proc: ProcessHandle,
    module: ModuleInfo,
    anchors: ResolvedAnchors,
    anchor_statuses: Vec<AobAnchorStatus>,
    rt: GodotRuntime,
    patches: PatchManager,
    caves: CodeCaveManager,
    features: FeatureState,
}

impl AttachedTarget {
    fn attach_pid(pid: u32) -> Result<Self, (Option<Vec<AobAnchorStatus>>, String)> {
        let module = find_module_by_name(pid, TARGET_PROCESS_NAME)
            .map_err(|e| (None, e))?
            .ok_or_else(|| (None, format!("Waiting for main module in PID {pid}...")))?;
        let proc = ProcessHandle::open(pid).map_err(|e| (None, e))?;
        let (anchors_opt, statuses, scan_err) = scan_all_anchors(&proc, module.base);
        let Some(mut anchors) = anchors_opt else {
            return Err((
                Some(statuses),
                scan_err.unwrap_or_else(|| format!("AOB scan incomplete for PID {pid}")),
            ));
        };
        anchors.refresh_singletons(&proc);
        let mut rt = GodotRuntime::new();
        let _ = rt.refresh_scripts(&proc, &anchors);
        Ok(Self {
            proc,
            module,
            anchors,
            anchor_statuses: statuses,
            rt,
            patches: PatchManager::new(),
            caves: CodeCaveManager::new(),
            features: FeatureState::default(),
        })
    }

    fn restore_and_disable(&mut self) -> Result<(), String> {
        let feat_res = self.features.disable_all_and_restore(
            Some(&self.proc),
            Some(&self.anchors),
            &mut self.rt,
            &mut self.patches,
        );
        let cave_res = if self.proc.is_alive() {
            self.caves.free_all(&self.proc)
        } else {
            self.caves.clear_local();
            Ok(())
        };
        match (feat_res, cave_res) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    }
}

struct EngineState {
    sim: Option<AttachedTarget>,
    ui: Option<AttachedTarget>,
    anchor_statuses: Vec<AobAnchorStatus>,
    desired_enabled: BTreeMap<CheatId, bool>,
    desired_game_speed: f64,
    desired_supply_target: f64,
    last_companion_try: Instant,
    last_action_msg: Option<String>,
    last_error: Option<String>,
    restored_cleanly: bool,
}

impl EngineState {
    fn new() -> Self {
        let mut desired_enabled = BTreeMap::new();
        for &id in CheatId::ALL {
            desired_enabled.insert(id, false);
        }
        Self {
            sim: None,
            ui: None,
            anchor_statuses: Vec::new(),
            desired_enabled,
            desired_game_speed: 1.0,
            desired_supply_target: 5000.0,
            last_companion_try: Instant::now() - Duration::from_millis(COMPANION_POLL_MS),
            last_action_msg: None,
            last_error: None,
            restored_cleanly: true,
        }
    }

    fn is_ready(&self) -> bool {
        self.sim.is_some() || self.ui.is_some()
    }

    fn clear_desired(&mut self) {
        for val in self.desired_enabled.values_mut() {
            *val = false;
        }
        self.desired_game_speed = 1.0;
    }

    fn sync_desired_to_targets(&mut self) {
        if let Some(sim) = self.sim.as_mut() {
            sim.features.sync_from_desired(
                &self.desired_enabled,
                self.desired_game_speed,
                self.desired_supply_target,
                false,
            );
        }
        if let Some(ui) = self.ui.as_mut() {
            ui.features.sync_from_desired(
                &self.desired_enabled,
                self.desired_game_speed,
                self.desired_supply_target,
                true,
            );
        }
    }

    fn primary_target(&self) -> Option<&AttachedTarget> {
        self.sim.as_ref().or(self.ui.as_ref())
    }

    fn reset_disconnected(&mut self, msg: impl Into<String>) {
        self.sim = None;
        self.ui = None;
        self.anchor_statuses.clear();
        self.clear_desired();
        self.last_action_msg = Some(msg.into());
        self.restored_cleanly = true;
    }

    fn try_attach(&mut self, snap_out: &mut TrainerSnapshot) {
        let procs = match find_all_processes_by_name(TARGET_PROCESS_NAME) {
            Ok(list) => list,
            Err(e) => {
                self.last_error = Some(e.clone());
                snap_out.last_error = Some(e);
                return;
            }
        };

        if procs.is_empty() {
            self.last_error = None;
            snap_out.attached = false;
            snap_out.pid = None;
            snap_out.ui_pid = None;
            snap_out.is_solo_split = false;
            snap_out.module_base = 0;
            snap_out.module_size = 0;
            snap_out.status_message = format!("Searching for {TARGET_PROCESS_NAME}...");
            snap_out.last_error = None;
            return;
        }

        let mut attached_target: Option<AttachedTarget> = None;
        let mut fallback_target: Option<AttachedTarget> = None;
        let mut last_statuses: Option<Vec<AobAnchorStatus>> = None;
        let mut last_err: Option<String> = None;
        let mut last_pid: Option<u32> = None;

        for p in &procs {
            last_pid = Some(p.pid);
            match AttachedTarget::attach_pid(p.pid) {
                Ok(t) => {
                    let is_split_ahead_sleeping = procs.len() > 1
                        && t.rt
                            .read_static_var(&t.proc, "res://scripts/core/split_ahead.gd", "waits")
                            .and_then(|(_, v)| v.as_bool())
                            == Some(true);
                    if is_split_ahead_sleeping {
                        if fallback_target.is_none() {
                            fallback_target = Some(t);
                        }
                        continue;
                    }
                    attached_target = Some(t);
                    break;
                }
                Err((statuses, err)) => {
                    if statuses.is_some() {
                        last_statuses = statuses;
                    }
                    last_err = Some(err);
                }
            }
        }
        if attached_target.is_none() {
            attached_target = fallback_target;
        }

        let Some(target) = attached_target else {
            if let Some(st) = last_statuses {
                self.anchor_statuses = st.clone();
                snap_out.aob_anchors = st;
            }
            self.last_error = last_err.clone();
            snap_out.attached = false;
            snap_out.pid = last_pid;
            snap_out.ui_pid = None;
            snap_out.is_solo_split = false;
            snap_out.last_error = last_err;
            snap_out.status_message = format!(
                "Found {TARGET_PROCESS_NAME} (PID {}), AOB scan incomplete",
                last_pid.unwrap_or(0)
            );
            return;
        };

        let pid = target.proc.pid();
        let session = classify_session(&target.proc, &target.anchors, &target.rt);
        match session {
            SplitSessionKind::SoloSplitWindow { child_pid } if child_pid != pid => {
                if let Ok(child) = AttachedTarget::attach_pid(child_pid) {
                    self.sim = Some(child);
                    self.ui = Some(target);
                } else {
                    self.sim = None;
                    self.ui = Some(target);
                }
            }
            SplitSessionKind::SoloSplitWindowLoading { .. } => {
                self.sim = None;
                self.ui = Some(target);
            }
            SplitSessionKind::SoloSplitSimHost { window_pid } => {
                self.ui = window_pid
                    .filter(|&wp| wp != pid)
                    .and_then(|wp| AttachedTarget::attach_pid(wp).ok());
                self.sim = Some(target);
            }
            _ => {
                self.sim = Some(target);
                self.ui = None;
            }
        }

        self.sync_desired_to_targets();

        if let Some(primary) = self.primary_target() {
            let statuses = primary.anchor_statuses.clone();
            let pid = primary.proc.pid();
            let base = primary.module.base;
            let size = primary.module.size;
            self.anchor_statuses = statuses.clone();
            snap_out.aob_anchors = statuses;
            snap_out.attached = true;
            snap_out.pid = Some(pid);
            snap_out.ui_pid = self.ui.as_ref().map(|u| u.proc.pid());
            snap_out.is_solo_split = self.sim.is_some() && self.ui.is_some();
            snap_out.module_base = base;
            snap_out.module_size = size;
        }
        self.last_error = None;
        self.last_action_msg = None;
        snap_out.last_error = None;
    }

    fn run_tick(&mut self, snap_out: &mut TrainerSnapshot) {
        if let Some(ui) = self.ui.as_ref() {
            if !ui.proc.is_alive() {
                self.ui = None;
            }
        }

        if let Some(sim) = self.sim.as_ref() {
            if !sim.proc.is_alive() {
                self.sim = None;
                if let Some(mut ui_t) = self.ui.take() {
                    let _ = ui_t.restore_and_disable();
                    self.clear_desired();
                    self.anchor_statuses = ui_t.anchor_statuses.clone();
                    self.sim = Some(ui_t);
                    self.last_action_msg = Some("Battle ended; returned to game window".to_string());
                } else {
                    self.reset_disconnected(format!("{TARGET_PROCESS_NAME} exited. Searching..."));
                    self.write_snapshot(
                        snap_out,
                        MatchTelemetry::default(),
                        waiting_availability("Waiting for Defilade.exe..."),
                    );
                    return;
                }
            }
        }

        // Handle transitions when only one process is currently attached.
        if let (Some(sim), None) = (self.sim.as_mut(), self.ui.as_ref()) {
            sim.anchors.refresh_singletons(&sim.proc);
            let _ = sim
                .rt
                .refresh_scripts_if_stale(&sim.proc, &sim.anchors, Duration::from_secs(1));
            match classify_session(&sim.proc, &sim.anchors, &sim.rt) {
                SplitSessionKind::SoloSplitWindow { child_pid }
                | SplitSessionKind::SoloSplitWindowLoading { child_pid }
                    if child_pid != sim.proc.pid() =>
                {
                    let mut moved = self.sim.take().unwrap();
                    let _ = moved.restore_and_disable();
                    moved.features.sync_from_desired(
                        &self.desired_enabled,
                        self.desired_game_speed,
                        self.desired_supply_target,
                        true,
                    );
                    self.ui = Some(moved);
                }
                SplitSessionKind::SoloSplitSimHost {
                    window_pid: Some(wp),
                } if wp != sim.proc.pid()
                    && self.last_companion_try.elapsed() >= Duration::from_millis(REATTACH_POLL_MS) =>
                {
                    self.last_companion_try = Instant::now();
                    if let Ok(mut ui_t) = AttachedTarget::attach_pid(wp) {
                        ui_t.features.sync_from_desired(
                            &self.desired_enabled,
                            self.desired_game_speed,
                            self.desired_supply_target,
                            true,
                        );
                        self.ui = Some(ui_t);
                    }
                }
                _ => {}
            }
        }

        if let (None, Some(ui)) = (self.sim.as_mut(), self.ui.as_mut()) {
            ui.anchors.refresh_singletons(&ui.proc);
            let _ = ui
                .rt
                .refresh_scripts_if_stale(&ui.proc, &ui.anchors, Duration::from_millis(500));
            match classify_session(&ui.proc, &ui.anchors, &ui.rt) {
                SplitSessionKind::SoloSplitWindow { child_pid }
                | SplitSessionKind::SoloSplitWindowLoading { child_pid }
                    if child_pid != ui.proc.pid() =>
                {
                    if self.last_companion_try.elapsed()
                        >= Duration::from_millis(COMPANION_POLL_MS)
                    {
                        self.last_companion_try = Instant::now();
                        if let Ok(mut child) = AttachedTarget::attach_pid(child_pid) {
                            child.features.sync_from_desired(
                                &self.desired_enabled,
                                self.desired_game_speed,
                                self.desired_supply_target,
                                false,
                            );
                            if let Some(ui_t) = self.ui.as_mut() {
                                ui_t.features.sync_from_desired(
                                    &self.desired_enabled,
                                    self.desired_game_speed,
                                    self.desired_supply_target,
                                    true,
                                );
                            }
                            self.anchor_statuses = child.anchor_statuses.clone();
                            self.sim = Some(child);
                        }
                    }
                    if self.sim.is_none() {
                        let telemetry = MatchTelemetry {
                            solo_split_loading: true,
                            mode_label: "LOADING BATTLE".to_string(),
                            ..Default::default()
                        };
                        self.write_snapshot(
                            snap_out,
                            telemetry,
                            waiting_availability("Waiting for SoloSplit battle host..."),
                        );
                        return;
                    }
                }
                _ => {
                    if let Some(mut promoted) = self.ui.take() {
                        promoted.features.sync_from_desired(
                            &self.desired_enabled,
                            self.desired_game_speed,
                            self.desired_supply_target,
                            false,
                        );
                        self.anchor_statuses = promoted.anchor_statuses.clone();
                        self.sim = Some(promoted);
                    }
                }
            }
        }

        // Check if UI companion unexpectedly entered a multiplayer session.
        let mut ui_mp_detected = false;
        if let Some(ui_t) = self.ui.as_mut() {
            ui_t.anchors.refresh_singletons(&ui_t.proc);
            let _ = ui_t
                .rt
                .refresh_scripts_if_stale(&ui_t.proc, &ui_t.anchors, Duration::from_secs(2));
            if matches!(
                classify_session(&ui_t.proc, &ui_t.anchors, &ui_t.rt),
                SplitSessionKind::Multiplayer
            ) {
                ui_mp_detected = true;
            }
        }

        if ui_mp_detected {
            self.restore_everything("Multiplayer session detected — all cheats restored & disabled");
            let telemetry = MatchTelemetry {
                multiplayer_blocked: true,
                mode_label: "MULTIPLAYER".to_string(),
                ..Default::default()
            };
            self.write_snapshot(
                snap_out,
                telemetry,
                waiting_availability("Disabled in multiplayer sessions (offline single-player only)"),
            );
            return;
        }

        let Some(sim) = self.sim.as_mut() else {
            self.write_snapshot(
                snap_out,
                MatchTelemetry::default(),
                waiting_availability("Waiting for Godot runtime..."),
            );
            return;
        };

        sim.anchors.refresh_singletons(&sim.proc);
        match sim.features.tick(&sim.proc, &sim.anchors, &mut sim.rt) {
            Ok((telemetry, availability)) => {
                if telemetry.multiplayer_blocked || telemetry.solo_split_loading {
                    if telemetry.multiplayer_blocked {
                        self.clear_desired();
                    }
                    if let Some(ui_t) = self.ui.as_mut() {
                        let _ = ui_t.restore_and_disable();
                    }
                    self.last_error = None;
                } else if let Some(ui_t) = self.ui.as_mut() {
                    ui_t.anchors.refresh_singletons(&ui_t.proc);
                    match ui_t.features.tick_ui_companion(
                        &ui_t.proc,
                        &ui_t.anchors,
                        &mut ui_t.rt,
                        telemetry.player_team,
                        telemetry.in_match,
                        telemetry.in_campaign,
                    ) {
                        Ok(()) => self.last_error = None,
                        Err(e) => self.last_error = Some(e),
                    }
                } else {
                    self.last_error = None;
                }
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
                if enable
                    && self
                        .sim
                        .as_ref()
                        .map(|s| s.anchors.engine_singleton)
                        .is_none()
                    && self.ui.is_none()
                {
                    self.desired_enabled.insert(id, enable);
                    self.last_action_msg = Some(format!("{}: ON (queued)", id.label()));
                    return false;
                }

                let mut err_out: Option<String> = None;
                if let Some(sim) = self.sim.as_mut() {
                    sim.anchors.refresh_singletons(&sim.proc);
                    if let Err(e) = sim.features.set_cheat_enabled(
                        id,
                        enable,
                        Some(&sim.proc),
                        Some(&sim.anchors),
                        &mut sim.rt,
                    ) {
                        err_out = Some(e);
                    }
                }

                if err_out.is_none() {
                    self.desired_enabled.insert(id, enable);
                    if let Some(ui) = self.ui.as_mut() {
                        if !enable || is_ui_companion_cheat(id) {
                            ui.anchors.refresh_singletons(&ui.proc);
                            let _ = ui.features.set_cheat_enabled(
                                id,
                                enable,
                                Some(&ui.proc),
                                Some(&ui.anchors),
                                &mut ui.rt,
                            );
                        }
                    }
                    self.last_error = None;
                    self.last_action_msg = Some(format!(
                        "{}: {}",
                        id.label(),
                        if enable { "ON" } else { "OFF (restored)" }
                    ));
                } else {
                    self.desired_enabled.insert(id, false);
                    self.last_error = err_out;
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
                self.desired_game_speed = clamped;
                if let Some(sim) = self.sim.as_mut() {
                    sim.features.game_speed_target = clamped;
                }
                if let Some(ui) = self.ui.as_mut() {
                    ui.features.game_speed_target = clamped;
                }
                self.last_action_msg = Some(format!("Game speed target set to {clamped:.2}x"));
            }
            TrainerCommand::SetUnlimitedSupplyTarget(v) => {
                let clamped = v.max(0.0);
                self.desired_supply_target = clamped;
                if let Some(sim) = self.sim.as_mut() {
                    sim.features.unlimited_supply_target = clamped;
                }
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
        let Some(sim) = self.sim.as_mut() else {
            self.last_error = Some(if self.ui.is_some() {
                "Waiting for SoloSplit battle host...".to_string()
            } else {
                "Not attached to Defilade.exe".to_string()
            });
            return;
        };
        sim.anchors.refresh_singletons(&sim.proc);
        match sim
            .features
            .execute_one_shot(&sim.proc, &sim.anchors, &mut sim.rt, kind)
        {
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
        self.clear_desired();
        let sim_res = if let Some(sim) = self.sim.as_mut() {
            sim.restore_and_disable()
        } else {
            Ok(())
        };
        let ui_res = if let Some(ui) = self.ui.as_mut() {
            ui.restore_and_disable()
        } else {
            Ok(())
        };

        match (sim_res, ui_res) {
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
        let primary = self.primary_target();
        snap.attached = primary.is_some();
        snap.pid = self
            .sim
            .as_ref()
            .map(|t| t.proc.pid())
            .or_else(|| self.ui.as_ref().map(|t| t.proc.pid()));
        snap.ui_pid = self.ui.as_ref().map(|t| t.proc.pid());
        snap.is_solo_split = self.sim.is_some() && self.ui.is_some();
        snap.process_name = TARGET_PROCESS_NAME.to_string();
        snap.module_base = primary.map(|t| t.module.base).unwrap_or(0);
        snap.module_size = primary.map(|t| t.module.size).unwrap_or(0);
        snap.aob_anchors = self.anchor_statuses.clone();
        snap.enabled = self
            .sim
            .as_ref()
            .map(|s| s.features.enabled.clone())
            .unwrap_or_else(|| self.desired_enabled.clone());
        snap.availability = availability;
        snap.telemetry = telemetry;
        snap.game_speed_target = self.desired_game_speed;
        snap.unlimited_supply_target = self.desired_supply_target;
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
            } else if snap.telemetry.solo_split_loading {
                format!(
                    "Attached (UI PID {}) — Waiting for SoloSplit battle host...",
                    snap.ui_pid.unwrap_or(0)
                )
            } else if snap.telemetry.in_match {
                let mode = if snap.telemetry.mode_label.is_empty() {
                    "Match"
                } else {
                    &snap.telemetry.mode_label
                };
                if let (Some(sp), Some(up)) = (snap.pid, snap.ui_pid) {
                    format!("Attached (SIM {sp} | UI {up}) — {mode} active")
                } else {
                    format!("Attached (PID {}) — {mode} active", snap.pid.unwrap_or(0))
                }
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
                    guard.enabled = self.state.desired_enabled.clone();
                    guard.game_speed_target = self.state.desired_game_speed;
                    guard.unlimited_supply_target = self.state.desired_supply_target;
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
