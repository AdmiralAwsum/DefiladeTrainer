#![cfg_attr(not(debug_assertions), windows_subsystem = "console")]

mod core;
mod shared;
mod ui;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::aob::scan_all_anchors;
use crate::core::godot::GodotRuntime;
use crate::core::win32::{find_module_by_name, find_process_by_name, ProcessHandle};
use crate::core::{CoreEngine, TARGET_PROCESS_NAME};
use crate::shared::{CheatId, TrainerCommand, TrainerSnapshot};
use crate::ui::TrainerApp;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--verify-live") {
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

fn inspect_soldier_hps_by_team(player_team: i64) -> Result<(Vec<f64>, Vec<f64>), String> {
    let proc_info = find_process_by_name(TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe not found".to_string())?;
    let module = find_module_by_name(proc_info.pid, TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe module not found".to_string())?;
    let proc = ProcessHandle::open(proc_info.pid)?;
    let (anchors_opt, _, err) = scan_all_anchors(&proc, module.base);
    let mut anchors = anchors_opt.ok_or_else(|| err.unwrap_or_else(|| "AOB failed".to_string()))?;
    anchors.refresh_singletons(&proc);

    let mut rt = GodotRuntime::new();
    rt.refresh_scripts(&proc, &anchors)?;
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

fn inspect_fog_shroud_floor() -> Result<(Option<f64>, Option<bool>), String> {
    let proc_info = find_process_by_name(TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe not found".to_string())?;
    let module = find_module_by_name(proc_info.pid, TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe module not found".to_string())?;
    let proc = ProcessHandle::open(proc_info.pid)?;
    let (anchors_opt, _, err) = scan_all_anchors(&proc, module.base);
    let mut anchors = anchors_opt.ok_or_else(|| err.unwrap_or_else(|| "AOB failed".to_string()))?;
    anchors.refresh_singletons(&proc);

    let mut rt = GodotRuntime::new();
    rt.refresh_scripts(&proc, &anchors)?;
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

fn discover_trench_patch_site() -> Result<Option<(usize, i32, i32)>, String> {
    let proc_info = find_process_by_name(TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe not found".to_string())?;
    let module = find_module_by_name(proc_info.pid, TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe module not found".to_string())?;
    let proc = ProcessHandle::open(proc_info.pid)?;
    let (anchors_opt, _, err) = scan_all_anchors(&proc, module.base);
    let mut anchors = anchors_opt.ok_or_else(|| err.unwrap_or_else(|| "AOB failed".to_string()))?;
    anchors.refresh_singletons(&proc);

    let mut rt = GodotRuntime::new();
    rt.refresh_scripts(&proc, &anchors)?;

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

fn inspect_bytecode_hooks(trench_word_idx: Option<usize>) -> Result<(Option<i32>, Option<u64>), String> {
    let proc_info = find_process_by_name(TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe not found".to_string())?;
    let module = find_module_by_name(proc_info.pid, TARGET_PROCESS_NAME)?
        .ok_or_else(|| "Defilade.exe module not found".to_string())?;
    let proc = ProcessHandle::open(proc_info.pid)?;
    let (anchors_opt, _, err) = scan_all_anchors(&proc, module.base);
    let mut anchors = anchors_opt.ok_or_else(|| err.unwrap_or_else(|| "AOB failed".to_string()))?;
    anchors.refresh_singletons(&proc);

    let mut rt = GodotRuntime::new();
    rt.refresh_scripts(&proc, &anchors)?;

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
        "Attached: {} (PID: {:?}, Base: 0x{:X}, Size: {} bytes)",
        base_snap.attached, base_snap.pid, base_snap.module_base, base_snap.module_size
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

    // 1. Verify Game Speed Override + Restore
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
    println!(
        "[Check 1] GameSpeed ON -> current_time_scale={:?} (expected ~2.5)",
        s_speed.telemetry.current_time_scale
    );
    if s_speed
        .telemetry
        .current_time_scale
        .map(|v| (v - 2.5).abs() >= 0.05)
        .unwrap_or(true)
    {
        failures += 1;
    }

    // 2. Verify Bypass Unit Cap (MenCap + ArmyCap)
    let orig_cap = t0.men_cap_limit;
    let orig_army_off = t0.army_cap_disabled;
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::BypassUnitCap, true));
    let s_cap = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
        s.telemetry.men_cap_limit.unwrap_or(0) == 0
            && (orig_army_off.is_none() || s.telemetry.army_cap_disabled == Some(true))
    })
    .unwrap();
    println!(
        "[Check 2] BypassUnitCap ON -> men_cap_limit={:?} (orig={:?}), army_cap_disabled={:?} (orig={:?})",
        s_cap.telemetry.men_cap_limit,
        orig_cap,
        s_cap.telemetry.army_cap_disabled,
        orig_army_off
    );
    if s_cap.telemetry.men_cap_limit.unwrap_or(0) != 0
        || (orig_army_off.is_some() && s_cap.telemetry.army_cap_disabled != Some(true))
    {
        failures += 1;
    }

    // 3. Verify Zero Support Cooldowns (free_strikes)
    if t0.free_strikes_active.is_some() {
        let _ = tx.send(TrainerCommand::SetCheatEnabled(
            CheatId::ZeroSupportCooldowns,
            true,
        ));
        let s_strike = wait_for_snapshot(&snapshot, Duration::from_secs(2), |s| {
            s.telemetry.free_strikes_active == Some(true)
        })
        .unwrap();
        println!(
            "[Check 3] ZeroSupportCooldowns ON -> free_strikes_active={:?}",
            s_strike.telemetry.free_strikes_active
        );
        if s_strike.telemetry.free_strikes_active != Some(true) {
            failures += 1;
        }
    } else {
        println!("[Check 3] ZeroSupportCooldowns skipped (no live CommandLayer in current view)");
    }

    // 4. Verify Reveal Map / Fog of War
    let fog_before = inspect_fog_shroud_floor().ok();
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::RevealMapFog, true));
    thread::sleep(Duration::from_millis(200));
    let fog_during = inspect_fog_shroud_floor().ok();
    println!(
        "[Check 4] RevealMapFog -> before={:?}, during={:?}",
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

    // 5. Verify God Mode + STRICT Faction Isolation (Player vs Enemy)
    let _ = tx.send(TrainerCommand::SetCheatEnabled(CheatId::GodMode, true));
    thread::sleep(Duration::from_millis(220));
    match inspect_soldier_hps_by_team(t0.player_team) {
        Ok((p_hps, e_hps)) => {
            let p_god = p_hps.iter().filter(|&&h| h >= 9999.0).count();
            let e_god = e_hps.iter().filter(|&&h| h > 200.0).count();
            println!(
                "[Check 5] GodMode Faction Isolation -> player_soldiers={} ({} at >=9999 HP), enemy_soldiers={} ({} leaked >200 HP)",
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
            eprintln!("[Check 5] GodMode inspect error: {e}");
            failures += 1;
        }
    }

    // 6. Verify Unlimited Ammo, Unlimited Grenades, Max Morale, No Bleedout, Instant Construction, Unlock Research, Instant Deployment
    let trench_site = discover_trench_patch_site().ok().flatten();
    let trench_word_idx = trench_site.map(|(idx, _, _)| idx);
    let hooks_before = inspect_bytecode_hooks(trench_word_idx).ok();
    for id in [
        CheatId::UnlimitedAmmo,
        CheatId::UnlimitedGrenadesRockets,
        CheatId::NoTrackModuleDamage,
        CheatId::MaxMoraleNoSuppression,
        CheatId::NoBleedout,
        CheatId::InstantDeployment,
        CheatId::InstantConstruction,
        CheatId::UnlockAllResearch,
    ] {
        let _ = tx.send(TrainerCommand::SetCheatEnabled(id, true));
    }
    thread::sleep(Duration::from_millis(250));
    let hooks_during = inspect_bytecode_hooks(trench_word_idx).ok();
    if let Ok(s_mid) = snapshot.lock() {
        if let Some(err) = &s_mid.last_error {
            eprintln!("[Check 6] Tick error with active toggles: {err}");
            failures += 1;
        } else if s_mid.telemetry.research_unlocked != Some(true)
            && hooks_before.and_then(|(_, p)| p).is_some()
        {
            eprintln!(
                "[Check 6] UnlockAllResearch did not report research_unlocked=true: {:?}",
                s_mid.telemetry.research_unlocked
            );
            failures += 1;
        } else {
            println!(
                "[Check 6] Combat/deployment/construction/research active (trench_site={trench_site:?}, hooks before={hooks_before:?}, during={hooks_during:?})."
            );
        }
    }
    if let (Some((t_b, ptr_b)), Some((t_d, ptr_d))) = (hooks_before, hooks_during) {
        if let Some((_, orig_word, fallthrough_ip)) = trench_site {
            if t_b != Some(orig_word) || t_d != Some(fallthrough_ip) {
                eprintln!("[Check 6] Trench bytecode hook mismatch: before={t_b:?} (expected {orig_word}), during={t_d:?} (expected {fallthrough_ip})");
                failures += 1;
            }
        }
        if ptr_b.is_some() && ptr_b == ptr_d {
            eprintln!("[Check 6] Research cave pointer did not change: before={ptr_b:?}, during={ptr_d:?}");
            failures += 1;
        }
    }

    // 7. Verify Disable All / Safe Unhook restores ALL values cleanly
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
    let fog_after = inspect_fog_shroud_floor().ok();
    let hooks_after = inspect_bytecode_hooks(trench_word_idx).ok();
    let hps_after = inspect_soldier_hps_by_team(t0.player_team).ok();
    let p_still_god = hps_after
        .as_ref()
        .map(|(p, _)| p.iter().filter(|&&h| h > 200.0).count())
        .unwrap_or(999);

    println!(
        "[Check 7] After Safe Unhook -> speed={:?} (orig {}), cap={:?} (orig {:?}), army_cap_off={:?} (orig {:?}), free_strikes={:?}, fog={:?}, hooks={:?} (orig {:?}), player_hp_gt_200={}, restored_cleanly={}",
        s_restored.telemetry.current_time_scale,
        orig_speed,
        s_restored.telemetry.men_cap_limit,
        orig_cap,
        s_restored.telemetry.army_cap_disabled,
        orig_army_off,
        s_restored.telemetry.free_strikes_active,
        fog_after,
        hooks_after,
        hooks_before,
        p_still_god,
        s_restored.restored_cleanly
    );

    if s_restored
        .telemetry
        .current_time_scale
        .map(|v| (v - orig_speed).abs() >= 0.05)
        .unwrap_or(true)
        || s_restored.telemetry.men_cap_limit != orig_cap
        || s_restored.telemetry.army_cap_disabled != orig_army_off
        || (t0.free_strikes_active.is_some()
            && s_restored.telemetry.free_strikes_active != Some(false))
        || hooks_after != hooks_before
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
