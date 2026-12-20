#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod shared;
mod ui;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::aob::{scan_all_anchors, ResolvedAnchors};
use crate::core::godot::{read_array_variants, write_array_f64, GodotRuntime};
use crate::core::win32::{find_module_by_name, ProcessHandle};
use crate::core::{CoreEngine, TARGET_PROCESS_NAME};
use crate::shared::{CheatId, OneShotAction, TrainerCommand, TrainerSnapshot};
use crate::ui::TrainerApp;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--verify-live") {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        std::process::exit(run_verify_live());
    }

    let snapshot = Arc::new(Mutex::new(TrainerSnapshot::default()));
    let mut engine = CoreEngine::start(Arc::clone(&snapshot));
    let cmd_tx = engine
        .sender()
        .cloned()
        .expect("Core engine command channel missing");

    let ctrlc_tx = cmd_tx.clone();
    let ctrlc_snap = Arc::clone(&snapshot);
    let signal_sent = Arc::new(AtomicBool::new(false));
    let _ = ctrlc::set_handler(move || {
        if !signal_sent.swap(true, Ordering::SeqCst) {
            let _ = ctrlc_tx.send(TrainerCommand::ShutdownAndRestore);
            for _ in 0..40 {
                if let Ok(s) = ctrlc_snap.lock() {
                    if s.restored_cleanly {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        std::process::exit(0);
    });

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([940.0, 820.0])
            .with_min_inner_size([720.0, 560.0])
            .with_title("Defilade Single-Player Trainer"),
        ..Default::default()
    };

    let run_res = eframe::run_native(
        "Defilade Single-Player Trainer",
        native_options,
        Box::new(move |_cc| Ok(Box::new(TrainerApp::new(snapshot, cmd_tx)))),
    );

    engine.shutdown();
    if let Err(e) = run_res {
        eprintln!("GUI error: {e}");
    }
}

fn wait_for_snapshot<F>(
    snapshot: &Arc<Mutex<TrainerSnapshot>>,
    timeout: Duration,
    mut pred: F,
) -> Option<TrainerSnapshot>
where
    F: FnMut(&TrainerSnapshot) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(s) = snapshot.lock() {
            if pred(&s) {
                return Some(s.clone());
            }
        }
        if Instant::now() >= deadline {
            return snapshot.lock().ok().map(|s| s.clone());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn open_pid_runtime(pid: u32) -> Result<(ProcessHandle, ResolvedAnchors, GodotRuntime), String> {
    let module = find_module_by_name(pid, TARGET_PROCESS_NAME)?
        .ok_or_else(|| format!("Defilade.exe module not found in PID {pid}"))?;
    let proc = ProcessHandle::open(pid)?;
    let (anchors_opt, _, err) = scan_all_anchors(&proc, module.base);
    let mut anchors = anchors_opt.ok_or_else(|| err.unwrap_or_else(|| "AOB failed".to_string()))?;
    anchors.refresh_singletons(&proc);
    let mut rt = GodotRuntime::new();
    rt.refresh_scripts(&proc, &anchors)?;
    Ok((proc, anchors, rt))
}

fn inspect_soldier_hps_by_team(pid: u32, player_team: i64) -> Result<(Vec<f64>, Vec<f64>), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    let instances = rt.instances_of(&proc, &anchors, "res://scripts/units/soldier.gd");

    let mut player_hps = Vec::new();
    let mut enemy_hps = Vec::new();
    for (sp, inst) in instances {
        let Some(meta) = rt.script_meta(sp) else {
            continue;
        };
        if inst.get_bool(meta, "dead") == Some(true) {
            continue;
        }
        let Some(team) = inst.get_i64(meta, "team") else {
            continue;
        };
        let Some(hp) = inst.get_f64(meta, "hp") else {
            continue;
        };
        if team == player_team {
            player_hps.push(hp);
        } else {
            enemy_hps.push(hp);
        }
    }
    Ok((player_hps, enemy_hps))
}

fn inspect_soldier_nerves_by_team(pid: u32, player_team: i64) -> Result<(Vec<f64>, Vec<f64>), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    let mut p_nerves = Vec::new();
    let mut e_nerves = Vec::new();
    for (sp, inst) in rt.instances_of(&proc, &anchors, "res://scripts/units/soldier.gd") {
        let Some(meta) = rt.script_meta(sp) else {
            continue;
        };
        if inst.get_bool(meta, "dead") == Some(true) {
            continue;
        }
        let Some(team) = inst.get_i64(meta, "team") else {
            continue;
        };
        let Some(nerve) = inst.get_f64(meta, "nerve") else {
            continue;
        };
        if team == player_team {
            p_nerves.push(nerve);
        } else {
            e_nerves.push(nerve);
        }
    }
    Ok((p_nerves, e_nerves))
}

fn inspect_vehicle_hps_by_team(pid: u32, player_team: i64) -> Result<(Vec<f64>, Vec<f64>), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    let mut p_hps = Vec::new();
    let mut e_hps = Vec::new();
    for (sp, inst) in rt.instances_of(&proc, &anchors, "res://scripts/vehicles/vehicle.gd") {
        let Some(meta) = rt.script_meta(sp) else {
            continue;
        };
        if inst.get_bool(meta, "dead") == Some(true) {
            continue;
        }
        let Some(team) = inst.get_i64(meta, "team") else {
            continue;
        };
        let Some(hp) = inst.get_f64(meta, "hp") else {
            continue;
        };
        if team == player_team {
            p_hps.push(hp);
        } else {
            e_hps.push(hp);
        }
    }
    Ok((p_hps, e_hps))
}

fn inspect_fog_shroud_floor(pid: u32) -> Result<(Option<f64>, Option<bool>), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    let floor = rt
        .instances_of(&proc, &anchors, "res://scripts/ui/fog_shroud.gd")
        .into_iter()
        .next()
        .and_then(|(sp, i)| {
            let meta = rt.script_meta(sp)?;
            i.get_f64(meta, "_floor")
        });
    let black_on = rt
        .read_static_var(&proc, "res://scripts/ui/black_fog.gd", "on")
        .and_then(|(_, v)| v.as_bool());
    Ok((floor, black_on))
}

fn inspect_engine_time_scale(pid: u32) -> Result<f64, String> {
    let (proc, anchors, _) = open_pid_runtime(pid)?;
    proc.read_val::<f64>(anchors.engine_singleton + 0x50)
}

fn inspect_army_cap_shell_off(pid: u32) -> Result<Option<bool>, String> {
    let (proc, _, rt) = open_pid_runtime(pid)?;
    Ok(rt
        .read_static_var(&proc, "res://scripts/logistics/army_cap.gd", "shell_off")
        .and_then(|(_, v)| v.as_bool()))
}

fn inspect_command_free_strikes(pid: u32) -> Result<Option<bool>, String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    Ok(rt
        .instances_of(&proc, &anchors, "res://scripts/ui/command.gd")
        .into_iter()
        .next()
        .and_then(|(sp, i)| {
            let meta = rt.script_meta(sp)?;
            i.get_bool(meta, "free_strikes")
        }))
}

fn inspect_supply_manpower(pid: u32, player_team: i64) -> Result<(Option<f64>, Option<f64>, Option<f64>, Option<f64>), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    let Some((sp, view)) = rt
        .instances_of(&proc, &anchors, "res://scripts/logistics/supply_net.gd")
        .into_iter()
        .next()
    else {
        return Ok((None, None, None, None));
    };
    let Some(meta) = rt.script_meta(sp) else {
        return Ok((None, None, None, None));
    };
    let read_team = |field: &str, want_player: bool| -> Option<f64> {
        let arr = view.get_array_priv(meta, field)?;
        let (_, _, vars) = read_array_variants(&proc, arr).ok()?;
        for (i, v) in vars.iter().enumerate() {
            if (i as i64 == player_team) == want_player {
                if let Some(val) = v.as_f64() {
                    return Some(val);
                }
            }
        }
        None
    };
    Ok((
        read_team("supply", true),
        read_team("supply", false),
        read_team("manpower", true),
        read_team("manpower", false),
    ))
}

fn restore_enemy_supply_manpower_direct(
    pid: u32,
    player_team: i64,
    orig_es: Option<f64>,
    orig_emp: Option<f64>,
) -> Result<(), String> {
    let (proc, anchors, rt) = open_pid_runtime(pid)?;
    for (sp, view) in rt.instances_of(&proc, &anchors, "res://scripts/logistics/supply_net.gd") {
        let Some(meta) = rt.script_meta(sp) else {
            continue;
        };
        if let Some(es) = orig_es {
            if let Some(arr) = view.get_array_priv(meta, "supply") {
                if let Ok((_, _, vars)) = read_array_variants(&proc, arr) {
                    for i in 0..vars.len() {
                        if i as i64 != player_team {
                            let _ = write_array_f64(&proc, arr, i, es);
                        }
                    }
                }
            }
        }
        if let Some(emp) = orig_emp {
            if let Some(arr) = view.get_array_priv(meta, "manpower") {
                if let Ok((_, _, vars)) = read_array_variants(&proc, arr) {
                    for i in 0..vars.len() {
                        if i as i64 != player_team {
                            let _ = write_array_f64(&proc, arr, i, emp);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn discover_trench_patch_site(pid: u32) -> Result<Option<(usize, i32, i32)>, String> {
    let (proc, _, rt) = open_pid_runtime(pid)?;

    let Some(fn_ptr) = rt.find_function_ptr("res://scripts/world/trench.gd", "_tick_works") else {
        return Ok(None);
    };
    let info = crate::core::godot::read_function_info(&proc, fn_ptr)?;
    let Some((word_idx, fallthrough_ip)) = crate::core::features::find_trench_hands_patch(&info.code) else {
        return Ok(None);
    };
    let orig_word = info
        .code
        .get(word_idx)
        .copied()
        .ok_or_else(|| "trench word_idx out of bounds".to_string())?;
    Ok(Some((word_idx, orig_word, fallthrough_ip)))
}

fn inspect_bytecode_hooks(pid: u32, trench_word_idx: Option<usize>) -> Result<(Option<i32>, Option<u64>), String> {
    let (proc, _, rt) = open_pid_runtime(pid)?;

    let trench_target = trench_word_idx.and_then(|idx| {
        rt.find_function_ptr("res://scripts/world/trench.gd", "_tick_works")
            .and_then(|p| crate::core::godot::read_function_info(&proc, p).ok())
            .and_then(|info| info.code.get(idx).copied())
    });

    let researched_code_ptr = rt
        .find_function_ptr("res://scripts/logistics/supply_net.gd", "researched")
        .and_then(|p| crate::core::godot::read_function_info(&proc, p).ok())
        .map(|info| info.code_ptr);

    Ok((trench_target, researched_code_ptr))
}

fn run_verify_live() -> i32 {
    println!("=== Defilade Trainer Live Verification ===");
    let snapshot = Arc::new(Mutex::new(TrainerSnapshot::default()));
    let mut engine = CoreEngine::start(Arc::clone(&snapshot));
    let Some(tx) = engine.sender().cloned() else {
        eprintln!("FAIL: Could not obtain CoreEngine sender");
        return 1;
    };

    let attached = wait_for_snapshot(&snapshot, Duration::from_secs(6), |s| {
        s.attached && (s.telemetry.in_match || s.telemetry.multiplayer_blocked)
    });
    let Some(base_snap) = attached else {
        eprintln!("FAIL: Snapshot lock failed");
        return 1;
    };

    println!(
        "Attached: {} (SIM PID: {:?}, UI PID: {:?}, SoloSplit: {}, Base: 0x{:X}, Size: {} bytes)",
        base_snap.attached,
        base_snap.pid,
        base_snap.ui_pid,
        base_snap.is_solo_split,
        base_snap.module_base,
        base_snap.module_size
    );
    for a in &base_snap.aob_anchors {
        println!(
            "  AOB [{}]: matched={}, count={}, rva={:?}, detail={}",
            a.name,
            a.matched,
            a.match_count,
            a.resolved_rva.map(|r| format!("0x{r:X}")),
            a.detail
        );
    }

    if !base_snap.attached {
        eprintln!("FAIL: Did not attach to Defilade.exe ({})", base_snap.status_message);
        engine.shutdown();
        return 1;
    }

    let Some(sim_pid) = base_snap.pid else {
        eprintln!("FAIL: Missing primary PID");
        engine.shutdown();
        return 1;
    };
    let ui_pid = base_snap.ui_pid;

    let t0 = &base_snap.telemetry;
    println!(
        "Baseline Telemetry: in_match={}, mode={}, in_campaign={}, mp_blocked={}, team={}, force={}, tickets=({:?} vs {:?}), supply=({:?} vs {:?}), manpower={:?}, fuel={:?}, sorties={:?}, front_morale=({:?} vs {:?}), speed={:?}, soldiers=({} vs {}), vehicles=({} vs {}), fobs={}, facs={}, men_cap={:?}, army_cap_disabled={:?}, free_strikes={:?}",
        t0.in_match,
        t0.mode_label,
        t0.in_campaign,
        t0.multiplayer_blocked,
        t0.player_team,
        t0.player_force,
        t0.player_tickets,
        t0.enemy_tickets,
        t0.player_supplies,
        t0.enemy_supplies,
        t0.player_manpower,
        t0.player_campaign_fuel,
        t0.campaign_air_sorties,
        t0.player_front_morale,
        t0.enemy_front_morale,
        t0.current_time_scale,
        t0.player_soldiers,
        t0.enemy_soldiers,
        t0.player_vehicles,
        t0.enemy_vehicles,
        t0.player_fobs,
        t0.player_facilities,
        t0.men_cap_limit,
        t0.army_cap_disabled,
        t0.free_strikes_active
    );

    if t0.multiplayer_blocked {
        println!("NOTE: Multiplayer session detected; trainer is offline single-player only. Verified auto-block.");
        engine.shutdown();
        return 0;
    }

    if !t0.in_match {
        println!("NOTE: Game is currently not in an active match; AOB verification passed.");
        engine.shutdown();
        return 0;
    }

    let mut failures = 0usize;

    // 1. Verify Game Speed Override + Restore (SIM + UI)
    let orig_speed = t0.current_time_scale.unwrap_or(1.0);
    let _ = tx.send(TrainerCommand::SetGameSpeed(2.5));
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::GameSpeedOverride, true));
    let s_speed = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
        s.telemetry
            .current_time_scale
            .map(|v| (v - 2.5).abs() < 0.05)
            .unwrap_or(false)
    })
    .unwrap();
    let ui_speed = ui_pid.and_then(|up| inspect_engine_time_scale(up).ok());
    println!(
        "[Check 1] GameSpeed ON -> sim={:?}, ui={:?} (expected ~2.5)",
        s_speed.telemetry.current_time_scale, ui_speed
    );
    if s_speed
        .telemetry
        .current_time_scale
        .map(|v| (v - 2.5).abs() >= 0.05)
        .unwrap_or(true)
        || ui_speed.is_some_and(|v| (v - 2.5).abs() >= 0.05)
    {
        failures += 1;
    }

    // 2. Verify Bypass Unit Cap (MenCap + ArmyCap on SIM + UI)
    let orig_cap = t0.men_cap_limit;
    let orig_army_off = t0.army_cap_disabled;
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::BypassUnitCap, true));
    let s_cap = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
        s.telemetry.men_cap_limit.unwrap_or(0) == 0
            && (orig_army_off.is_none() || s.telemetry.army_cap_disabled == Some(true))
    })
    .unwrap();
    let ui_army_off = ui_pid.and_then(|up| inspect_army_cap_shell_off(up).ok().flatten());
    println!(
        "[Check 2] BypassUnitCap ON -> men_cap_limit={:?} (orig={:?}), sim_army_cap_off={:?}, ui_army_cap_off={:?} (orig={:?})",
        s_cap.telemetry.men_cap_limit,
        orig_cap,
        s_cap.telemetry.army_cap_disabled,
        ui_army_off,
        orig_army_off
    );
    if s_cap.telemetry.men_cap_limit.unwrap_or(0) != 0
        || (orig_army_off.is_some() && s_cap.telemetry.army_cap_disabled != Some(true))
        || (ui_pid.is_some() && ui_army_off == Some(false))
    {
        failures += 1;
    }

    // 3. Verify Zero Support Cooldowns (free_strikes on SIM + UI)
    if t0.free_strikes_active.is_some() {
        let _ = tx.send(TrainerCommand::SetCheatEnabled(
            CheatId::ZeroSupportCooldowns,
            true,
        ));
        let s_strike = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
            s.telemetry.free_strikes_active == Some(true)
        })
        .unwrap();
        let ui_free = ui_pid.and_then(|up| inspect_command_free_strikes(up).ok().flatten());
        println!(
            "[Check 3] ZeroSupportCooldowns ON -> sim_free={:?}, ui_free={:?}",
            s_strike.telemetry.free_strikes_active, ui_free
        );
        if s_strike.telemetry.free_strikes_active != Some(true)
            || (ui_pid.is_some() && ui_free != Some(true))
        {
            failures += 1;
        }
    } else {
        println!("[Check 3] ZeroSupportCooldowns skipped (no live CommandLayer in current view)");
    }

    // 4. Verify Reveal Map / Fog of War (check UI PID if SoloSplit, else SIM PID)
    let fog_pid = ui_pid.unwrap_or(sim_pid);
    let fog_before = inspect_fog_shroud_floor(fog_pid).ok();
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::RevealMapFog, true));
    thread::sleep(Duration::from_millis(220));
    let fog_during = inspect_fog_shroud_floor(fog_pid).ok();
    println!(
        "[Check 4] RevealMapFog (pid={fog_pid}) -> before={:?}, during={:?}",
        fog_before, fog_during
    );
    if matches!(fog_before, Some((Some(_), _))) {
        if let Some((Some(fl), _)) = fog_during {
            if fl > -5.0 {
                failures += 1;
            }
        } else {
            failures += 1;
        }
    }

    // 5. Verify God Mode + STRICT Faction Isolation (Soldiers + Vehicles on SIM)
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::GodMode, true));
    thread::sleep(Duration::from_millis(220));
    match inspect_soldier_hps_by_team(sim_pid, t0.player_team) {
        Ok((p_hps, e_hps)) => {
            let p_god = p_hps.iter().filter(|&&h| h >= 9999.0).count();
            let e_god = e_hps.iter().filter(|&&h| h > 200.0).count();
            println!(
                "[Check 5a] GodMode Soldiers -> player={} ({} >=9999 HP), enemy={} ({} leaked >200 HP)",
                p_hps.len(),
                p_god,
                e_hps.len(),
                e_god
            );
            if e_god > 0 || (!t0.in_campaign && (p_hps.is_empty() || p_god == 0)) {
                failures += 1;
            }
        }
        Err(e) => {
            eprintln!("[Check 5a] GodMode soldiers error: {e}");
            failures += 1;
        }
    }
    match inspect_vehicle_hps_by_team(sim_pid, t0.player_team) {
        Ok((pv_hps, ev_hps)) => {
            let pv_god = pv_hps.iter().filter(|&&h| h >= 49999.0).count();
            let ev_god = ev_hps.iter().filter(|&&h| h > 5000.0).count();
            println!(
                "[Check 5b] GodMode Vehicles -> player={} ({} >=49999 HP), enemy={} ({} leaked >5000 HP)",
                pv_hps.len(),
                pv_god,
                ev_hps.len(),
                ev_god
            );
            if ev_god > 0 || (!pv_hps.is_empty() && pv_god == 0) {
                failures += 1;
            }
        }
        Err(e) => {
            eprintln!("[Check 5b] GodMode vehicles error: {e}");
            failures += 1;
        }
    }

    // 6. Verify Economy Setters + Freeze Enemy Supplies + Restore
    let (orig_ps, orig_es, orig_pm, orig_em) =
        inspect_supply_manpower(sim_pid, t0.player_team).unwrap_or((None, None, None, None));
    if let Some(ps0) = orig_ps {
        let _ = tx.send(TrainerCommand::SetPlayerSupplies(ps0 + 1000.0));
        let s_ps = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
            s.telemetry
                .player_supplies
                .is_some_and(|v| (v - (ps0 + 1000.0)).abs() < 25.0)
        });
        thread::sleep(Duration::from_millis(350));
        let ui_ps = ui_pid
            .and_then(|up| inspect_supply_manpower(up, t0.player_team).ok())
            .and_then(|(s, _, _, _)| s);
        let sim_ps = s_ps.as_ref().and_then(|s| s.telemetry.player_supplies);
        println!(
            "[Check 6a] SetPlayerSupplies -> orig={ps0:.1}, sim={sim_ps:?}, ui_replicated={ui_ps:?}"
        );
        if sim_ps.is_none_or(|v| v < ps0 + 900.0) {
            failures += 1;
        }
        let _ = tx.send(TrainerCommand::SetPlayerSupplies(ps0));
    }
    if let Some(pm0) = orig_pm {
        let _ = tx.send(TrainerCommand::SetPlayerManpower(pm0 + 10.0));
        let s_pm = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
            s.telemetry
                .player_manpower
                .is_some_and(|v| v >= pm0 + 9.0)
        });
        let sim_pm = s_pm.as_ref().and_then(|s| s.telemetry.player_manpower);
        println!("[Check 6b] SetPlayerManpower -> orig={pm0:.1}, sim={sim_pm:?}");
        if sim_pm.is_none_or(|v| v < pm0 + 9.0) {
            failures += 1;
        }
        let _ = tx.send(TrainerCommand::SetPlayerManpower(pm0));
    }
    if t0.has_conquest {
        if let (Some(pt0), Some(et0)) = (t0.player_tickets, t0.enemy_tickets) {
            let _ = tx.send(TrainerCommand::SetPlayerTickets(pt0 + 25.0));
            let _ = tx.send(TrainerCommand::SetEnemyTickets(et0 + 25.0));
            let s_tk = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
                s.telemetry.player_tickets.is_some_and(|v| (v - (pt0 + 25.0)).abs() < 5.0)
                    && s.telemetry.enemy_tickets.is_some_and(|v| (v - (et0 + 25.0)).abs() < 5.0)
            });
            println!(
                "[Check 6c] SetTickets -> sim=({:?} vs {:?}) (orig={pt0} vs {et0})",
                s_tk.as_ref().and_then(|s| s.telemetry.player_tickets),
                s_tk.as_ref().and_then(|s| s.telemetry.enemy_tickets)
            );
            let _ = tx.send(TrainerCommand::SetPlayerTickets(pt0));
            let _ = tx.send(TrainerCommand::SetEnemyTickets(et0));
        }
    }
    if t0.has_economy {
        let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::FreezeEnemySupplies, true));
        let s_frz = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
            s.telemetry.enemy_supplies.is_some_and(|v| v < 0.1)
        });
        let sim_es = s_frz.as_ref().and_then(|s| s.telemetry.enemy_supplies);
        println!("[Check 6d] FreezeEnemySupplies ON -> sim_enemy_supplies={sim_es:?}");
        if sim_es.is_none_or(|v| v >= 0.1) {
            failures += 1;
        }
        let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::FreezeEnemySupplies, false));
        thread::sleep(Duration::from_millis(120));
    }

    // 7. Verify Combat, Deployment, Construction, Research Hooks (SIM + UI) & Heal One-Shot
    let trench_site = discover_trench_patch_site(sim_pid).ok().flatten();
    let trench_word_idx = trench_site.map(|(idx, _, _)| idx);
    let hooks_before = inspect_bytecode_hooks(sim_pid, trench_word_idx).ok();
    let ui_hooks_before = ui_pid.and_then(|up| inspect_bytecode_hooks(up, None).ok());
    for id in [
        CheatId::UnlimitedSupplies,
        CheatId::UnlimitedManpower,
        CheatId::FreeDeployment,
        CheatId::UnlimitedAmmo,
        CheatId::UnlimitedGrenadesRockets,
        CheatId::NoTrackModuleDamage,
        CheatId::MaxMoraleNoSuppression,
        CheatId::NoBleedout,
        CheatId::InstantDeployment,
        CheatId::InstantConstruction,
        CheatId::UnlockAllResearch,
        CheatId::ForceEnemyMoraleBreak,
    ] {
        let _ = tx.send(TrainerCommand::SetCheatEnabled(id, true));
    }
    thread::sleep(Duration::from_millis(260));
    let _ = tx.send(TrainerCommand::TriggerOneShot(OneShotAction::HealAllPlayerUnits));
    thread::sleep(Duration::from_millis(150));

    let hooks_during = inspect_bytecode_hooks(sim_pid, trench_word_idx).ok();
    let ui_hooks_during = ui_pid.and_then(|up| inspect_bytecode_hooks(up, None).ok());
    if let Ok((p_n, e_n)) = inspect_soldier_nerves_by_team(sim_pid, t0.player_team) {
        let p_max = p_n.iter().filter(|&&v| v >= 500.0).count();
        let e_brk = e_n.iter().filter(|&&v| v <= 0.05).count();
        println!(
            "[Check 7a] Morale/Break -> player={} ({} >=500), enemy={} ({} <=0.05)",
            p_n.len(),
            p_max,
            e_n.len(),
            e_brk
        );
        if (!p_n.is_empty() && p_max == 0) || (!e_n.is_empty() && e_brk == 0) {
            failures += 1;
        }
    }
    if let Ok(s_mid) = snapshot.lock() {
        if let Some(err) = &s_mid.last_error {
            eprintln!("[Check 7b] Tick error with active toggles: {err}");
            failures += 1;
        } else if s_mid.telemetry.research_unlocked != Some(true)
            && hooks_before.and_then(|(_, p)| p).is_some()
        {
            eprintln!(
                "[Check 7b] UnlockAllResearch did not report research_unlocked=true: {:?}",
                s_mid.telemetry.research_unlocked
            );
            failures += 1;
        } else {
            println!(
                "[Check 7b] Hooks active (trench_site={trench_site:?}, sim before={hooks_before:?}, sim during={hooks_during:?}, ui before={ui_hooks_before:?}, ui during={ui_hooks_during:?})."
            );
        }
    }
    if let (Some((t_b, ptr_b)), Some((t_d, ptr_d))) = (hooks_before, hooks_during) {
        if let Some((_, orig_word, fallthrough_ip)) = trench_site {
            if t_b != Some(orig_word) || t_d != Some(fallthrough_ip) {
                eprintln!("[Check 7b] Trench bytecode hook mismatch: before={t_b:?} (expected {orig_word}), during={t_d:?} (expected {fallthrough_ip})");
                failures += 1;
            }
        }
        if ptr_b.is_some() && ptr_b == ptr_d {
            eprintln!("[Check 7b] SIM research cave pointer did not change: before={ptr_b:?}, during={ptr_d:?}");
            failures += 1;
        }
    }
    if let (Some((_, uptr_b)), Some((_, uptr_d))) = (ui_hooks_before, ui_hooks_during) {
        if uptr_b.is_some() && uptr_b == uptr_d {
            eprintln!("[Check 7b] UI research cave pointer did not change: before={uptr_b:?}, during={uptr_d:?}");
            failures += 1;
        }
    }

    // 8. Verify Disable All / Safe Unhook restores ALL values cleanly on BOTH SIM & UI
    let _ = tx.send(TrainerCommand::DisableAllAndRestore);
    let s_restored = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
        !s.enabled.values().any(|&v| v)
            && s.telemetry
                .current_time_scale
                .map(|v| (v - orig_speed).abs() < 0.05)
                .unwrap_or(false)
            && s.telemetry.men_cap_limit == orig_cap
            && s.telemetry.army_cap_disabled == orig_army_off
            && (t0.free_strikes_active.is_none() || s.telemetry.free_strikes_active == Some(false))
    })
    .unwrap();

    if let Some(ps0) = orig_ps {
        let _ = tx.send(TrainerCommand::SetPlayerSupplies(ps0));
    }
    if let Some(pm0) = orig_pm {
        let _ = tx.send(TrainerCommand::SetPlayerManpower(pm0));
    }
    let _ = restore_enemy_supply_manpower_direct(sim_pid, t0.player_team, orig_es, orig_em);
    thread::sleep(Duration::from_millis(120));

    let ui_speed_after = ui_pid.and_then(|up| inspect_engine_time_scale(up).ok());
    let ui_army_after = ui_pid.and_then(|up| inspect_army_cap_shell_off(up).ok().flatten());
    let ui_free_after = ui_pid.and_then(|up| inspect_command_free_strikes(up).ok().flatten());
    let fog_after = inspect_fog_shroud_floor(fog_pid).ok();
    let hooks_after = inspect_bytecode_hooks(sim_pid, trench_word_idx).ok();
    let ui_hooks_after = ui_pid.and_then(|up| inspect_bytecode_hooks(up, None).ok());
    let hps_after = inspect_soldier_hps_by_team(sim_pid, t0.player_team).ok();
    let p_still_god = hps_after
        .as_ref()
        .map(|(p, _)| p.iter().filter(|&&h| h > 200.0).count())
        .unwrap_or(999);

    println!(
        "[Check 8] After Safe Unhook -> sim_speed={:?}, ui_speed={:?} (orig {}), cap={:?} (orig {:?}), sim_army_off={:?}, ui_army_off={:?}, sim_free={:?}, ui_free={:?}, fog={:?}, sim_hooks={:?} (orig {:?}), ui_hooks={:?} (orig {:?}), player_hp_gt_200={}, restored_cleanly={}",
        s_restored.telemetry.current_time_scale,
        ui_speed_after,
        orig_speed,
        s_restored.telemetry.men_cap_limit,
        orig_cap,
        s_restored.telemetry.army_cap_disabled,
        ui_army_after,
        s_restored.telemetry.free_strikes_active,
        ui_free_after,
        fog_after,
        hooks_after,
        hooks_before,
        ui_hooks_after,
        ui_hooks_before,
        p_still_god,
        s_restored.restored_cleanly
    );

    if s_restored
        .telemetry
        .current_time_scale
        .map(|v| (v - orig_speed).abs() >= 0.05)
        .unwrap_or(true)
        || ui_speed_after.is_some_and(|v| (v - orig_speed).abs() >= 0.05)
        || s_restored.telemetry.men_cap_limit != orig_cap
        || s_restored.telemetry.army_cap_disabled != orig_army_off
        || ui_army_after.is_some_and(|v| Some(v) != orig_army_off)
        || (t0.free_strikes_active.is_some()
            && s_restored.telemetry.free_strikes_active != Some(false))
        || (ui_pid.is_some() && t0.free_strikes_active.is_some() && ui_free_after != Some(false))
        || hooks_after != hooks_before
        || ui_hooks_after != ui_hooks_before
        || p_still_god > 0
        || !s_restored.restored_cleanly
    {
        failures += 1;
    }

    engine.shutdown();
    println!("=== Verification Finished: failures={failures} ===");
    if failures == 0 {
        0
    } else {
        1
    }
}
