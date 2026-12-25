use std::collections::{BTreeMap, HashSet};

use crate::core::aob::ResolvedAnchors;
use crate::core::godot::{
    read_array_len, read_array_variants, read_dict_entries, read_function_info,
    read_variant_string, write_array_bool, write_array_f64, write_array_i64, write_dict_entry_f64,
    GdScriptFunctionInfo, GodotRuntime, InstanceView, ScriptMeta, OFF_GDFN_AOT_FN_PTR,
    OFF_GDFN_CODE_PTR, OFF_GDFN_CONSTANTS_PTR, OFF_GDFN_DEFAULT_ARG_PTR, VARIANT_SIZE, VT_BOOL,
    VT_DICTIONARY, VT_FLOAT, VT_INT,
};
use crate::core::patch::{FunctionCaveHook, PatchManager, RestoreTracker, TrenchPatchHook};
use crate::core::win32::{is_valid_user_ptr, ProcessHandle};
use crate::shared::{CheatId, FeatureAvailability, MatchTelemetry, OneShotAction};

const PATH_GAME: &str = "res://scripts/core/game.gd";
const PATH_NET: &str = "res://scripts/core/net.gd";
const PATH_SOLO_SPLIT: &str = "res://scripts/core/solo_split.gd";
const PATH_MP_SPLIT: &str = "res://scripts/core/mp_split.gd";
const PATH_RTS_CONQUEST: &str = "res://scripts/modes/rts_conquest.gd";
const PATH_CONQUEST: &str = "res://scripts/modes/conquest.gd";
const PATH_SUPPLY_NET: &str = "res://scripts/logistics/supply_net.gd";
const PATH_RTS_SETTINGS: &str = "res://scripts/core/rts_settings.gd";
const PATH_FACILITY: &str = "res://scripts/logistics/facility.gd";
const PATH_TUNNEL_QUARTERS: &str = "res://scripts/logistics/tunnel_quarters.gd";
const PATH_FOB: &str = "res://scripts/logistics/fob.gd";
const PATH_SOLDIER: &str = "res://scripts/units/soldier.gd";
const PATH_VEHICLE: &str = "res://scripts/vehicles/vehicle.gd";
const PATH_SURRENDER: &str = "res://scripts/ai/surrender.gd";
const PATH_COMMAND: &str = "res://scripts/ui/command.gd";
const PATH_SCOUT_DRONE: &str = "res://scripts/weapons/scout_drone.gd";
const PATH_TRENCH: &str = "res://scripts/world/trench.gd";
const PATH_MEN_CAP: &str = "res://scripts/logistics/men_cap.gd";
const PATH_ARMY_CAP: &str = "res://scripts/logistics/army_cap.gd";
const PATH_FOG_SHROUD: &str = "res://scripts/ui/fog_shroud.gd";
const PATH_BLACK_FOG: &str = "res://scripts/ui/black_fog.gd";
const PATH_CAMPAIGN: &str = "res://scripts/modes/campaign.gd";
const PATH_CAMPAIGN_WAR: &str = "res://scripts/logistics/campaign_war.gd";
const PATH_CAMPAIGN_UNIT: &str = "res://scripts/logistics/campaign_unit.gd";
const PATH_CAMPAIGN_ECONOMY: &str = "res://scripts/logistics/campaign_economy.gd";
const PATH_CAMPAIGN_FUEL: &str = "res://scripts/logistics/campaign_fuel.gd";
const PATH_CAMPAIGN_AMMO: &str = "res://scripts/logistics/campaign_ammo.gd";
const PATH_CAMPAIGN_AIR: &str = "res://scripts/logistics/campaign_air.gd";
const PATH_FRONT_MORALE: &str = "res://scripts/logistics/front_morale.gd";
const PATH_CAMPAIGN_WILL: &str = "res://scripts/logistics/campaign_will.gd";
const PATH_FRONT_DEFEND: &str = "res://scripts/modes/front_defend.gd";
const PATH_DEFEND: &str = "res://scripts/modes/defend.gd";
const PATH_SURVIVAL: &str = "res://scripts/modes/survival.gd";
const PATH_HUNT: &str = "res://scripts/modes/hunt.gd";
const PATH_ROYALE: &str = "res://scripts/modes/royale.gd";

/// Offsets inside `Engine` singleton verified via `Engine::set_time_scale`.
const OFF_ENGINE_EFFECTIVE_TIME_SCALE: u64 = 0x48;
const OFF_ENGINE_TIME_SCALE: u64 = 0x50;
const OFF_ENGINE_SCALE: u64 = 0x58;

/// Holds toggle state, targets, watermarks, and reversible restore state for all trainer features.
pub struct FeatureState {
    pub enabled: BTreeMap<CheatId, bool>,
    pub game_speed_target: f64,
    pub unlimited_supply_target: f64,
    last_player_supply: Option<f64>,
    last_player_manpower: Option<f64>,
    last_match_key: Option<(i64, bool)>,
    multiplayer_blocked: bool,
    pub restore: RestoreTracker,
}

impl Default for FeatureState {
    fn default() -> Self {
        let mut enabled = BTreeMap::new();
        for &id in CheatId::ALL {
            enabled.insert(id, false);
        }
        Self {
            enabled,
            game_speed_target: 1.0,
            unlimited_supply_target: 5000.0,
            last_player_supply: None,
            last_player_manpower: None,
            last_match_key: None,
            multiplayer_blocked: false,
            restore: RestoreTracker::default(),
        }
    }
}

impl FeatureState {
    pub fn is_enabled(&self, id: CheatId) -> bool {
        self.enabled.get(&id).copied().unwrap_or(false)
    }

    /// Resets local tracking state when the target process exits.
    #[allow(dead_code)]
    pub fn reset_on_process_exit(&mut self) {
        for val in self.enabled.values_mut() {
            *val = false;
        }
        self.game_speed_target = 1.0;
        self.last_player_supply = None;
        self.last_player_manpower = None;
        self.last_match_key = None;
        self.multiplayer_blocked = false;
        self.restore.clear();
    }

    /// Toggles a cheat on or off, restoring saved state immediately when turning off.
    pub fn set_cheat_enabled(
        &mut self,
        id: CheatId,
        enable: bool,
        proc: Option<&ProcessHandle>,
        anchors: Option<&ResolvedAnchors>,
        rt: &mut GodotRuntime,
    ) -> Result<(), String> {
        if enable && self.multiplayer_blocked {
            self.enabled.insert(id, false);
            return Err("Disabled in multiplayer sessions (offline single-player only)".to_string());
        }
        self.enabled.insert(id, enable);
        if !enable {
            if let (Some(p), Some(a)) = (proc, anchors) {
                self.restore_single_cheat(id, p, a, rt)?;
            } else if id == CheatId::FreeDeployment {
                self.last_player_supply = None;
                self.last_player_manpower = None;
            }
        }
        Ok(())
    }

    /// Disables all cheats cleanly when multiplayer is detected or shutting down.
    fn restore_all_cheats_and_disable(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
    ) -> Result<(), String> {
        for val in self.enabled.values_mut() {
            *val = false;
        }
        self.game_speed_target = 1.0;
        self.last_player_supply = None;
        self.last_player_manpower = None;
        self.last_match_key = None;

        let mut first_err: Option<String> = None;
        for &id in CheatId::ALL {
            if let Err(e) = self.restore_single_cheat(id, proc, anchors, rt) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        self.restore.clear();
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Disables every active cheat and restores all tracked native patches, `Engine`, and Godot values.
    pub fn disable_all_and_restore(
        &mut self,
        proc: Option<&ProcessHandle>,
        anchors: Option<&ResolvedAnchors>,
        rt: &mut GodotRuntime,
        patches: &mut PatchManager,
    ) -> Result<(), String> {
        for val in self.enabled.values_mut() {
            *val = false;
        }
        self.game_speed_target = 1.0;
        self.last_player_supply = None;
        self.last_player_manpower = None;
        self.last_match_key = None;

        let (Some(p), Some(a)) = (proc, anchors) else {
            self.restore.clear();
            patches.clear_local();
            return Ok(());
        };
        if !p.is_alive() {
            self.restore.clear();
            patches.clear_local();
            return Ok(());
        }

        let _ = rt.refresh_scripts(p, a);
        let mut first_err: Option<String> = None;

        if let Err(e) = patches.restore_all(p) {
            first_err = Some(e);
        }

        if let Err(e) = self.restore_all_cheats_and_disable(p, a, rt) {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Syncs desired toggle state and targets onto this process's `FeatureState`.
    pub fn sync_from_desired(
        &mut self,
        enabled: &BTreeMap<CheatId, bool>,
        speed: f64,
        supply_target: f64,
        ui_only: bool,
    ) {
        self.game_speed_target = speed.clamp(0.1, 20.0);
        self.unlimited_supply_target = supply_target.max(0.0);
        for &id in CheatId::ALL {
            let want = enabled.get(&id).copied().unwrap_or(false);
            self.enabled
                .insert(id, if ui_only { want && is_ui_companion_cheat(id) } else { want });
        }
    }

    /// Runs UI/visual-only companion hooks on the `SoloSplit` window process (never authoritative sim).
    pub fn tick_ui_companion(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        player_team: i64,
        in_match: bool,
        in_campaign: bool,
    ) -> Result<(), String> {
        rt.refresh_scripts_if_stale(proc, anchors, std::time::Duration::from_secs(2))?;
        let mut dummy = MatchTelemetry::default();
        self.process_engine_speed(proc, anchors, &mut dummy)?;
        if in_match {
            self.process_support_and_drones(proc, anchors, rt, player_team, &mut dummy)?;
            self.process_research(proc, anchors, rt, in_campaign, player_team, &mut dummy)?;
            let eco_insts = if in_campaign {
                rt.instances_of(proc, anchors, PATH_CAMPAIGN_ECONOMY)
            } else {
                Vec::new()
            };
            self.process_unit_cap(proc, anchors, rt, in_campaign, &eco_insts, &mut dummy)?;
            let camp_insts = if in_campaign {
                rt.instances_of(proc, anchors, PATH_CAMPAIGN)
            } else {
                Vec::new()
            };
            self.process_fog_of_war(proc, anchors, rt, in_campaign, &camp_insts)?;
        }
        Ok(())
    }

    /// Runs one continuous tick: refreshes scripts, reads telemetry, updates availability, and applies active cheats.
    pub fn tick(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
    ) -> Result<(MatchTelemetry, BTreeMap<CheatId, FeatureAvailability>), String> {
        rt.refresh_scripts_if_stale(proc, anchors, std::time::Duration::from_secs(2))?;

        let mut telemetry = MatchTelemetry::default();
        let session = classify_session(proc, anchors, rt);
        let mp_blocked = matches!(session, SplitSessionKind::Multiplayer);
        self.multiplayer_blocked = mp_blocked;
        telemetry.multiplayer_blocked = mp_blocked;
        if mp_blocked {
            self.restore_all_cheats_and_disable(proc, anchors, rt)?;
            telemetry.in_match = false;
            telemetry.mode_label = "MULTIPLAYER".to_string();
            let availability = compute_availability(anchors, rt, &telemetry);
            return Ok((telemetry, availability));
        }
        if matches!(session, SplitSessionKind::SoloSplitWindowLoading { .. }) {
            telemetry.solo_split_loading = true;
            telemetry.in_match = false;
            telemetry.mode_label = "LOADING BATTLE".to_string();
            let availability = compute_availability(anchors, rt, &telemetry);
            return Ok((telemetry, availability));
        }

        let game_insts = rt.instances_of(proc, anchors, PATH_GAME);
        let mut player_team = 0i64;
        let mut player_force = 0i64;
        let mut is_backdrop = false;
        let mut cfg_mode: Option<i64> = None;
        let mut cfg_tutorial = false;
        let mut cfg_front_defend = false;
        let mut cfg_defend_kind = 0i64;
        let mut has_command = false;
        let mut has_soldiers_or_vehicles = false;

        if let Some((gs, gv)) = game_insts.first() {
            if let Some(gm) = rt.script_meta(*gs).cloned() {
                player_team = gv.get_i64(&gm, "player_team").unwrap_or(0);
                player_force = gv.get_i64(&gm, "player_force").unwrap_or(0).max(0);
                has_command = gv.get_object_ptr(&gm, "command").is_some();
                let s_len = gv
                    .get_array_priv(&gm, "soldiers")
                    .map(|a| read_array_len(proc, a))
                    .unwrap_or(0);
                let v_len = gv
                    .get_array_priv(&gm, "vehicles")
                    .map(|a| read_array_len(proc, a))
                    .unwrap_or(0);
                has_soldiers_or_vehicles = s_len > 0 || v_len > 0;

                if let Some(cfg_ptr) = gv.get_object_ptr(&gm, "cfg") {
                    if let Some((cs, cv)) = rt.resolve_object_instance(proc, anchors, cfg_ptr) {
                        if let Some(cm) = rt.script_meta(cs) {
                            is_backdrop = cv.get_bool(cm, "backdrop").unwrap_or(false);
                            cfg_mode = cv.get_i64(cm, "mode");
                            cfg_tutorial = cv.get_bool(cm, "tutorial").unwrap_or(false);
                            cfg_front_defend = cv.get_bool(cm, "front_defend").unwrap_or(false);
                            cfg_defend_kind = cv.get_i64(cm, "defend_kind").unwrap_or(0);
                        }
                    }
                }
            }
        }

        let campaign_insts = rt.instances_of(proc, anchors, PATH_CAMPAIGN);
        let in_campaign = !is_backdrop && !campaign_insts.is_empty();
        let mut campaign_live_sector = -1i64;
        let mut player_side = player_team.clamp(0, 1);
        if in_campaign {
            if let Some((cs, cv)) = campaign_insts.first() {
                if let Some(cm) = rt.script_meta(*cs) {
                    campaign_live_sector = cv.get_i64(cm, "live").unwrap_or(-1);
                    if let Some(ps) = cv.get_i64(cm, "player_side") {
                        player_side = ps.clamp(0, 1);
                    }
                }
            }
        }

        let conquest_path = if !rt.instances_of(proc, anchors, PATH_RTS_CONQUEST).is_empty() {
            Some(PATH_RTS_CONQUEST)
        } else if !rt.instances_of(proc, anchors, PATH_CONQUEST).is_empty() {
            Some(PATH_CONQUEST)
        } else {
            None
        };

        let supply_insts = rt.instances_of(proc, anchors, PATH_SUPPLY_NET);
        let eco_insts = if in_campaign {
            rt.instances_of(proc, anchors, PATH_CAMPAIGN_ECONOMY)
        } else {
            Vec::new()
        };

        let hunt_on = rt
            .read_static_var(proc, PATH_HUNT, "on")
            .and_then(|(_, v)| v.as_bool())
            == Some(true);
        let royale_on = rt
            .read_static_var(proc, PATH_ROYALE, "on")
            .and_then(|(_, v)| v.as_bool())
            == Some(true);
        let has_other_mode = has_command
            || has_soldiers_or_vehicles
            || !rt.instances_of(proc, anchors, PATH_SURVIVAL).is_empty()
            || hunt_on
            || royale_on;

        let in_match = !game_insts.is_empty()
            && !is_backdrop
            && cfg_mode != Some(8)
            && (conquest_path.is_some() || !supply_insts.is_empty() || in_campaign || has_other_mode);

        telemetry.in_match = in_match;
        telemetry.in_campaign = in_campaign;
        telemetry.has_conquest = conquest_path.is_some();
        telemetry.has_economy = !supply_insts.is_empty() || !eco_insts.is_empty();
        telemetry.player_team = player_team;
        telemetry.player_force = player_force;
        telemetry.mode_label = if in_match {
            mode_label_for_config(
                cfg_mode,
                cfg_tutorial,
                cfg_front_defend,
                cfg_defend_kind,
                in_campaign,
                campaign_live_sector,
            )
            .to_string()
        } else {
            "MENU".to_string()
        };

        let cur_match_key = in_match.then_some((player_team, in_campaign));
        if self.last_match_key != cur_match_key {
            self.last_player_supply = None;
            self.last_player_manpower = None;
            self.last_match_key = cur_match_key;
        }

        // 1. Engine time scale
        self.process_engine_speed(proc, anchors, &mut telemetry)?;

        if in_match {
            // 2. Tickets telemetry
            if let Some(cpath) = conquest_path {
                Self::read_tickets_telemetry(proc, anchors, rt, cpath, player_team, &mut telemetry);
            }

            // 3. Supplies & manpower (CampaignEconomy-backed in Campaign, SupplyNet otherwise)
            self.process_supply_net(
                proc,
                anchors,
                rt,
                supply_insts,
                &eco_insts,
                in_campaign,
                player_team,
                player_side,
                player_force,
                &mut telemetry,
            )?;

            // 4. Facilities & FOBs
            self.process_facilities_and_fobs(proc, anchors, rt, player_team, &mut telemetry)?;

            // 5. Soldiers & Surrender despair
            self.process_soldiers_and_surrender(proc, anchors, rt, player_team, &mut telemetry)?;

            // 6. Vehicles
            self.process_vehicles(proc, anchors, rt, player_team, &mut telemetry)?;

            // 7. Support call-ins & Scout drones
            self.process_support_and_drones(proc, anchors, rt, player_team, &mut telemetry)?;

            // 8. Instant construction (zero-builder _tick_works bypass + trenches)
            self.process_construction(proc, anchors, rt, player_team)?;

            // 9. Research unlock (player-only supply_net::researched hook + telemetry)
            self.process_research(proc, anchors, rt, in_campaign, player_team, &mut telemetry)?;

            // 10. Unit / pop / army cap
            self.process_unit_cap(proc, anchors, rt, in_campaign, &eco_insts, &mut telemetry)?;

            // 11. Reveal map / Fog of War
            self.process_fog_of_war(proc, anchors, rt, in_campaign, &campaign_insts)?;

            // 12. Campaign strategic & operational systems
            if in_campaign {
                self.process_campaign(
                    proc,
                    anchors,
                    rt,
                    &eco_insts,
                    player_side,
                    &mut telemetry,
                )?;
            }

            // 13. Wave telemetry (Defend / FrontDefend / Survival)
            Self::read_wave_telemetry(proc, anchors, rt, &mut telemetry);
        }

        let availability = compute_availability(anchors, rt, &telemetry);
        Ok((telemetry, availability))
    }

    /// Executes a one-shot command or value setter strictly filtered to player/enemy teams.
    pub fn execute_one_shot(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        action: OneShotKind,
    ) -> Result<String, String> {
        rt.refresh_scripts(proc, anchors)?;
        if matches!(classify_session(proc, anchors, rt), SplitSessionKind::Multiplayer) {
            self.multiplayer_blocked = true;
            return Err("Disabled in multiplayer sessions (offline single-player only)".to_string());
        }
        let game_insts = rt.instances_of(proc, anchors, PATH_GAME);
        if game_insts.is_empty() {
            return Err("No active game instance".to_string());
        }
        let mut player_team = 0i64;
        let mut player_force = 0i64;
        let mut is_backdrop = false;
        if let Some((gs, gv)) = game_insts.first() {
            if let Some(gm) = rt.script_meta(*gs).cloned() {
                player_team = gv.get_i64(&gm, "player_team").unwrap_or(0);
                player_force = gv.get_i64(&gm, "player_force").unwrap_or(0).max(0);
                if let Some(cfg_ptr) = gv.get_object_ptr(&gm, "cfg") {
                    if let Some((cs, cv)) = rt.resolve_object_instance(proc, anchors, cfg_ptr) {
                        if let Some(cm) = rt.script_meta(cs) {
                            is_backdrop = cv.get_bool(cm, "backdrop").unwrap_or(false);
                        }
                    }
                }
            }
        }
        if is_backdrop {
            return Err("Wait until an active match starts".to_string());
        }

        let campaign_insts = rt.instances_of(proc, anchors, PATH_CAMPAIGN);
        let in_campaign = !campaign_insts.is_empty();
        let player_side = campaign_insts
            .first()
            .and_then(|(cs, cv)| rt.script_meta(*cs).and_then(|m| cv.get_i64(m, "player_side")))
            .map(|s| s.clamp(0, 1))
            .unwrap_or_else(|| player_team.clamp(0, 1));
        let eco_insts = if in_campaign {
            rt.instances_of(proc, anchors, PATH_CAMPAIGN_ECONOMY)
        } else {
            Vec::new()
        };

        match action {
            OneShotKind::SetPlayerTickets(val) => {
                let target = val.max(0.0);
                let mut updated = false;
                for cpath in [PATH_RTS_CONQUEST, PATH_CONQUEST] {
                    for (sptr, view) in rt.instances_of(proc, anchors, cpath) {
                        let Some(meta) = rt.script_meta(sptr) else {
                            continue;
                        };
                        if let Some(arr) = view.get_array_priv(meta, "tickets") {
                            if write_array_f64(proc, arr, player_team.max(0) as usize, target)? {
                                updated = true;
                            }
                        }
                    }
                }
                if updated {
                    Ok(format!("Set player tickets to {target:.0}"))
                } else {
                    Err("Conquest tickets array not found in current match".to_string())
                }
            }
            OneShotKind::SetEnemyTickets(val) => {
                let target = val.max(0.0);
                let mut updated = false;
                for cpath in [PATH_RTS_CONQUEST, PATH_CONQUEST] {
                    for (sptr, view) in rt.instances_of(proc, anchors, cpath) {
                        let Some(meta) = rt.script_meta(sptr) else {
                            continue;
                        };
                        if let Some(arr) = view.get_array_priv(meta, "tickets") {
                            let (_, _, vars) = read_array_variants(proc, arr)?;
                            for idx in 0..vars.len() {
                                if idx as i64 != player_team
                                    && write_array_f64(proc, arr, idx, target)?
                                {
                                    updated = true;
                                }
                            }
                        }
                    }
                }
                if updated {
                    Ok(format!("Set enemy tickets to {target:.0}"))
                } else {
                    Err("Conquest tickets array not found in current match".to_string())
                }
            }
            OneShotKind::SetPlayerSupplies(val) => {
                let target = val.max(0.0);
                let mut updated = false;
                let mut camp_offered = false;
                let focus_force = usize::try_from(player_force).ok();
                if in_campaign && !eco_insts.is_empty() {
                    for (sptr, view) in &eco_insts {
                        let Some(meta) = rt.script_meta(*sptr) else {
                            continue;
                        };
                        let (upd, has_off, _) = write_campaign_stock(
                            proc,
                            view,
                            meta,
                            player_side,
                            "supply",
                            target,
                            focus_force,
                        )?;
                        if upd {
                            updated = true;
                        }
                        if has_off {
                            camp_offered = true;
                        }
                    }
                }
                if !in_campaign || !camp_offered {
                    for (sptr, view) in rt.instances_of(proc, anchors, PATH_SUPPLY_NET) {
                        let Some(meta) = rt.script_meta(sptr) else {
                            continue;
                        };
                        if set_supply_net_pool(
                            proc,
                            &view,
                            meta,
                            "supply",
                            "fsupply",
                            |t| t == player_team,
                            target,
                        )? {
                            updated = true;
                        }
                        if in_campaign {
                            if sync_supply_net_camp_purses(
                                proc,
                                &view,
                                meta,
                                "camp_purses",
                                "camp_spent",
                                |t| t == player_side,
                                target,
                                focus_force,
                            )? {
                                updated = true;
                            }
                        }
                    }
                }
                self.last_player_supply = Some(target);
                if updated {
                    Ok(format!("Set player supplies to {target:.0}"))
                } else {
                    Err("Supply pool not active".to_string())
                }
            }
            OneShotKind::SetPlayerManpower(val) => {
                let target = val.max(0.0);
                let mut updated = false;
                let mut camp_offered = false;
                let focus_force = usize::try_from(player_force).ok();
                if in_campaign && !eco_insts.is_empty() {
                    for (sptr, view) in &eco_insts {
                        let Some(meta) = rt.script_meta(*sptr) else {
                            continue;
                        };
                        let (upd, has_off, _) = write_campaign_stock(
                            proc,
                            view,
                            meta,
                            player_side,
                            "manpower",
                            target,
                            focus_force,
                        )?;
                        if upd {
                            updated = true;
                        }
                        if has_off {
                            camp_offered = true;
                        }
                    }
                }
                if !in_campaign || !camp_offered {
                    for (sptr, view) in rt.instances_of(proc, anchors, PATH_SUPPLY_NET) {
                        let Some(meta) = rt.script_meta(sptr) else {
                            continue;
                        };
                        if set_supply_net_pool(
                            proc,
                            &view,
                            meta,
                            "manpower",
                            "fmen",
                            |t| t == player_team,
                            target,
                        )? {
                            updated = true;
                        }
                        if in_campaign {
                            if sync_supply_net_camp_purses(
                                proc,
                                &view,
                                meta,
                                "camp_men",
                                "camp_men_spent",
                                |t| t == player_side,
                                target,
                                focus_force,
                            )? {
                                updated = true;
                            }
                        }
                    }
                }
                self.last_player_manpower = Some(target);
                if updated {
                    Ok(format!("Set player manpower to {target:.0}"))
                } else {
                    Err("Manpower pool not active".to_string())
                }
            }
            OneShotKind::Action(OneShotAction::HealAllPlayerUnits) => {
                let mut healed_soldiers = 0usize;
                let mut repaired_vehicles = 0usize;
                let mut repaired_structures = 0usize;
                let mut healed_campaign_units = 0usize;

                for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") == Some(player_team)
                        && !view.get_bool(&meta, "dead").unwrap_or(true)
                    {
                        let cur_hp = view.get_f64(&meta, "hp").unwrap_or(100.0);
                        let being_dragged = view.get_bool(&meta, "being_dragged").unwrap_or(false);
                        let has_evac_job = view.get_object_ptr(&meta, "evac_job").is_some();
                        let still_downed = view.get_bool(&meta, "downed").unwrap_or(false)
                            && (being_dragged || has_evac_job);
                        let target_hp = if self.is_enabled(CheatId::GodMode) && !still_downed {
                            self.restore
                                .soldier_hp
                                .entry(view.owner_id)
                                .or_insert_with(|| {
                                    if cur_hp > 200.0 {
                                        100.0
                                    } else {
                                        cur_hp.max(100.0)
                                    }
                                });
                            10000.0
                        } else {
                            cur_hp.max(100.0)
                        };
                        let _ = view.set_f64(proc, &meta, "hp", target_hp);
                        let _ = view.set_f64(proc, &meta, "downed_t", 0.0);
                        let _ = view.set_i64(proc, &meta, "down_count", 0);
                        if !being_dragged && !has_evac_job {
                            let _ = view.set_bool(proc, &meta, "downed", false);
                        }
                        healed_soldiers += 1;
                    }
                }

                for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_VEHICLE) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") == Some(player_team)
                        && !view.get_bool(&meta, "dead").unwrap_or(true)
                    {
                        let cur_hp = view.get_f64(&meta, "hp").unwrap_or(300.0);
                        let target_hp = if self.is_enabled(CheatId::GodMode) {
                            self.restore
                                .vehicle_hp
                                .entry(view.owner_id)
                                .or_insert_with(|| {
                                    if cur_hp > 5000.0 {
                                        300.0
                                    } else {
                                        cur_hp.max(300.0)
                                    }
                                });
                            50000.0
                        } else {
                            cur_hp.max(300.0)
                        };
                        let _ = view.set_f64(proc, &meta, "hp", target_hp);
                        let _ = view.set_bool(proc, &meta, "tracks_dead", false);
                        let _ = view.set_f64(proc, &meta, "mobility", 1.0);
                        let _ = view.set_f64(proc, &meta, "_flank_damage", 0.0);
                        let _ = view.set_f64(proc, &meta, "_engine_smoke", 0.0);
                        repaired_vehicles += 1;
                    }
                }

                for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FOB) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") == Some(player_team) {
                        let cur_hp = view.get_f64(&meta, "hp").unwrap_or(900.0);
                        let _ = view.set_f64(proc, &meta, "hp", cur_hp.max(900.0));
                        repaired_structures += 1;
                    }
                }

                for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FACILITY) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") == Some(player_team) {
                        let cur_hp = view.get_f64(&meta, "hp").unwrap_or(700.0);
                        let _ = view.set_f64(proc, &meta, "hp", cur_hp.max(700.0));
                        repaired_structures += 1;
                    }
                }

                for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_TUNNEL_QUARTERS) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") == Some(player_team) {
                        let cur_hp = view.get_f64(&meta, "hp").unwrap_or(700.0);
                        let _ = view.set_f64(proc, &meta, "hp", cur_hp.max(700.0));
                        repaired_structures += 1;
                    }
                }

                if in_campaign {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_UNIT) {
                        let Some(meta) = rt.script_meta(sptr).cloned() else {
                            continue;
                        };
                        if view.get_i64(&meta, "side") != Some(player_side) {
                            continue;
                        }
                        if campaign_unit_is_empty(proc, &view, &meta) {
                            continue;
                        }
                        let _ = heal_campaign_unit_in_place(proc, &mut view, &meta);
                        healed_campaign_units += 1;
                    }
                }

                if healed_campaign_units > 0 {
                    Ok(format!(
                        "Healed {healed_soldiers} soldiers, {healed_campaign_units} front units, repaired {repaired_vehicles} vehicles & {repaired_structures} structures"
                    ))
                } else {
                    Ok(format!(
                        "Healed {healed_soldiers} soldiers, repaired {repaired_vehicles} vehicles & {repaired_structures} structures"
                    ))
                }
            }
        }
    }

    fn process_engine_speed(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let engine = anchors.engine_singleton;
        if !is_valid_user_ptr(engine) {
            return Ok(());
        }
        let cur_ts = proc.read_val::<f64>(engine + OFF_ENGINE_TIME_SCALE)?;
        let cur_eff = proc.read_val::<f64>(engine + OFF_ENGINE_EFFECTIVE_TIME_SCALE)?;
        let raw_eng_scale = proc.read_val::<f64>(engine + OFF_ENGINE_SCALE)?;
        let eng_scale = if (0.01..=100.0).contains(&raw_eng_scale) && raw_eng_scale.is_finite() {
            raw_eng_scale
        } else {
            1.0
        };

        if self.is_enabled(CheatId::GameSpeedOverride) {
            if self.restore.engine_time_scale.is_none() {
                self.restore.engine_time_scale = Some((cur_ts, cur_eff));
            }
            let target = self.game_speed_target.clamp(0.1, 20.0);
            proc.write_val(engine + OFF_ENGINE_TIME_SCALE, &target)?;
            proc.write_val(engine + OFF_ENGINE_EFFECTIVE_TIME_SCALE, &(target * eng_scale))?;
            telemetry.current_time_scale = Some(target);
        } else {
            telemetry.current_time_scale = Some(cur_ts);
        }
        Ok(())
    }

    fn read_tickets_telemetry(
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        cpath: &str,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) {
        let Some((sptr, view)) = rt.instances_of(proc, anchors, cpath).into_iter().next() else {
            return;
        };
        let Some(meta) = rt.script_meta(sptr) else {
            return;
        };
        let Some(arr) = view.get_array_priv(meta, "tickets") else {
            return;
        };
        let Ok((_, _, vars)) = read_array_variants(proc, arr) else {
            return;
        };
        if let Some(pt) = usize::try_from(player_team).ok().and_then(|i| vars.get(i)) {
            telemetry.player_tickets = pt.as_f64();
        }
        for (idx, v) in vars.iter().enumerate() {
            if idx as i64 != player_team {
                if let Some(val) = v.as_f64() {
                    telemetry.enemy_tickets = Some(val);
                    break;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_supply_net(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        supply_insts: Vec<(u64, InstanceView)>,
        eco_insts: &[(u64, InstanceView)],
        in_campaign: bool,
        player_team: i64,
        player_side: i64,
        player_force: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let unlim_sup = self.is_enabled(CheatId::UnlimitedSupplies);
        let unlim_mp = self.is_enabled(CheatId::UnlimitedManpower);
        let free_dep = self.is_enabled(CheatId::FreeDeployment);
        let freeze_enemy = self.is_enabled(CheatId::FreezeEnemySupplies);
        let focus_force = usize::try_from(player_force).ok();

        let mut camp_sup_offered = false;
        let mut camp_mp_offered = false;

        if in_campaign && !eco_insts.is_empty() {
            for (sptr, view) in eco_insts {
                let Some(meta) = rt.script_meta(*sptr).cloned() else {
                    continue;
                };

                if unlim_sup {
                    let target = self.unlimited_supply_target.max(0.0);
                    let (_, has_off, _) = write_campaign_stock(
                        proc,
                        view,
                        &meta,
                        player_side,
                        "supply",
                        target,
                        focus_force,
                    )?;
                    camp_sup_offered |= has_off;
                    self.last_player_supply = Some(target);
                } else if free_dep {
                    if let Some(cur) =
                        read_campaign_stock(proc, view, &meta, player_side, "supply", focus_force)
                    {
                        if let Some(prev) = self.last_player_supply {
                            if cur + 0.001 < prev {
                                let (_, has_off, _) = write_campaign_stock(
                                    proc,
                                    view,
                                    &meta,
                                    player_side,
                                    "supply",
                                    prev,
                                    focus_force,
                                )?;
                                camp_sup_offered |= has_off;
                            } else {
                                self.last_player_supply = Some(cur);
                            }
                        } else {
                            self.last_player_supply = Some(cur);
                        }
                    }
                }

                if unlim_mp {
                    let (_, has_off, _) = write_campaign_stock(
                        proc,
                        view,
                        &meta,
                        player_side,
                        "manpower",
                        999.0,
                        focus_force,
                    )?;
                    camp_mp_offered |= has_off;
                    self.last_player_manpower = Some(999.0);
                } else if free_dep {
                    if let Some(cur) = read_campaign_stock(
                        proc,
                        view,
                        &meta,
                        player_side,
                        "manpower",
                        focus_force,
                    ) {
                        if let Some(prev) = self.last_player_manpower {
                            if cur + 0.001 < prev {
                                let (_, has_off, _) = write_campaign_stock(
                                    proc,
                                    view,
                                    &meta,
                                    player_side,
                                    "manpower",
                                    prev,
                                    focus_force,
                                )?;
                                camp_mp_offered |= has_off;
                            } else {
                                self.last_player_manpower = Some(cur);
                            }
                        } else {
                            self.last_player_manpower = Some(cur);
                        }
                    }
                }

                if freeze_enemy {
                    for enemy_side in [0i64, 1i64] {
                        if enemy_side == player_side {
                            continue;
                        }
                        let (_, has_off_s, _) = write_campaign_stock(
                            proc,
                            view,
                            &meta,
                            enemy_side,
                            "supply",
                            0.0,
                            None,
                        )?;
                        let (_, has_off_m, _) = write_campaign_stock(
                            proc,
                            view,
                            &meta,
                            enemy_side,
                            "manpower",
                            0.0,
                            None,
                        )?;
                        camp_sup_offered |= has_off_s;
                        camp_mp_offered |= has_off_m;
                    }
                }

                telemetry.player_supplies =
                    read_campaign_stock(proc, view, &meta, player_side, "supply", focus_force);
                telemetry.player_manpower =
                    read_campaign_stock(proc, view, &meta, player_side, "manpower", focus_force);
                for enemy_side in [0i64, 1i64] {
                    if enemy_side != player_side {
                        if let Some(es) =
                            read_campaign_stock(proc, view, &meta, enemy_side, "supply", None)
                        {
                            telemetry.enemy_supplies = Some(es);
                            break;
                        }
                    }
                }
            }
        }

        for (sptr, view) in supply_insts {
            let Some(meta) = rt.script_meta(sptr).cloned() else {
                continue;
            };

            if !in_campaign || !camp_sup_offered {
                if unlim_sup {
                    let target = self.unlimited_supply_target.max(0.0);
                    set_supply_net_pool(
                        proc,
                        &view,
                        &meta,
                        "supply",
                        "fsupply",
                        |t| t == player_team,
                        target,
                    )?;
                    if in_campaign {
                        sync_supply_net_camp_purses(
                            proc,
                            &view,
                            &meta,
                            "camp_purses",
                            "camp_spent",
                            |t| t == player_side,
                            target,
                            focus_force,
                        )?;
                    }
                    self.last_player_supply = Some(target);
                } else if free_dep && !in_campaign {
                    if let Some(cur) =
                        read_array_team_f64(proc, &view, &meta, "supply", player_team)
                    {
                        if let Some(prev) = self.last_player_supply {
                            if cur + 0.001 < prev {
                                set_supply_net_pool(
                                    proc,
                                    &view,
                                    &meta,
                                    "supply",
                                    "fsupply",
                                    |t| t == player_team,
                                    prev,
                                )?;
                            } else {
                                self.last_player_supply = Some(cur);
                            }
                        } else {
                            self.last_player_supply = Some(cur);
                        }
                    }
                }

                if freeze_enemy {
                    set_supply_net_pool(
                        proc,
                        &view,
                        &meta,
                        "supply",
                        "fsupply",
                        |t| t != player_team,
                        0.0,
                    )?;
                    if in_campaign {
                        sync_supply_net_camp_purses(
                            proc,
                            &view,
                            &meta,
                            "camp_purses",
                            "camp_spent",
                            |t| t != player_side,
                            0.0,
                            None,
                        )?;
                    }
                }
            }

            if !in_campaign || !camp_mp_offered {
                if unlim_mp {
                    set_supply_net_pool(
                        proc,
                        &view,
                        &meta,
                        "manpower",
                        "fmen",
                        |t| t == player_team,
                        999.0,
                    )?;
                    if in_campaign {
                        sync_supply_net_camp_purses(
                            proc,
                            &view,
                            &meta,
                            "camp_men",
                            "camp_men_spent",
                            |t| t == player_side,
                            999.0,
                            focus_force,
                        )?;
                    }
                    self.last_player_manpower = Some(999.0);
                } else if free_dep && !in_campaign {
                    if let Some(cur) =
                        read_array_team_f64(proc, &view, &meta, "manpower", player_team)
                    {
                        if let Some(prev) = self.last_player_manpower {
                            if cur + 0.001 < prev {
                                set_supply_net_pool(
                                    proc,
                                    &view,
                                    &meta,
                                    "manpower",
                                    "fmen",
                                    |t| t == player_team,
                                    prev,
                                )?;
                            } else {
                                self.last_player_manpower = Some(cur);
                            }
                        } else {
                            self.last_player_manpower = Some(cur);
                        }
                    }
                }

                if freeze_enemy {
                    set_supply_net_pool(
                        proc,
                        &view,
                        &meta,
                        "manpower",
                        "fmen",
                        |t| t != player_team,
                        0.0,
                    )?;
                    if in_campaign {
                        sync_supply_net_camp_purses(
                            proc,
                            &view,
                            &meta,
                            "camp_men",
                            "camp_men_spent",
                            |t| t != player_side,
                            0.0,
                            None,
                        )?;
                    }
                }
            }

            // Read telemetry after mutations so UI reflects active state.
            if telemetry.player_supplies.is_none() {
                telemetry.player_supplies =
                    read_array_team_f64(proc, &view, &meta, "supply", player_team);
            }
            if telemetry.player_manpower.is_none() {
                telemetry.player_manpower =
                    read_array_team_f64(proc, &view, &meta, "manpower", player_team);
            }
            if telemetry.enemy_supplies.is_none() {
                if let Some(arr) = view.get_array_priv(&meta, "supply") {
                    if let Ok((_, _, vars)) = read_array_variants(proc, arr) {
                        for (idx, v) in vars.iter().enumerate() {
                            if idx as i64 != player_team {
                                if let Some(val) = v.as_f64() {
                                    telemetry.enemy_supplies = Some(val);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        if unlim_mp {
            if let Some((_, var)) = rt.read_static_var(proc, PATH_RTS_SETTINGS, "_i") {
                if let Some(obj_ptr) = var.as_object_ptr() {
                    if let Some((sptr, mut rts_view)) = rt.resolve_object_instance(proc, anchors, obj_ptr) {
                        if let Some(rts_meta) = rt.script_meta(sptr).cloned() {
                            if let Some(cur_mp_max) = rts_view.get_f64(&rts_meta, "mp_max") {
                                if self.restore.rts_mp_max.is_none() {
                                    self.restore.rts_mp_max = Some((rts_view.owner_id, cur_mp_max));
                                }
                                if cur_mp_max < 999.0 {
                                    let _ = rts_view.set_f64(proc, &rts_meta, "mp_max", 999.0);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_facilities_and_fobs(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let instant_dep = self.is_enabled(CheatId::InstantDeployment);
        let unlim_ammo = self.is_enabled(CheatId::UnlimitedAmmo);

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FACILITY) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if view.get_i64(meta, "team") != Some(player_team) {
                continue;
            }
            telemetry.player_facilities += 1;

            if instant_dep
                && view.get_bool(meta, "built") == Some(true)
                && view.get_f64(meta, "hp").unwrap_or(0.0) > 0.0
            {
                let has_queue = view
                    .get_array_priv(meta, "queue")
                    .and_then(|arr| read_array_variants(proc, arr).ok())
                    .map(|(_, _, v)| !v.is_empty())
                    .unwrap_or(false);
                let auto = view.get_bool(meta, "auto").unwrap_or(false);
                if has_queue && !auto {
                    let _ = view.set_f64(proc, meta, "_cycle_t", 999.0);
                }
            }
        }

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_TUNNEL_QUARTERS) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if view.get_i64(meta, "team") != Some(player_team) {
                continue;
            }
            telemetry.player_facilities += 1;

            if instant_dep
                && view.get_bool(meta, "built") == Some(true)
                && view.get_f64(meta, "hp").unwrap_or(0.0) > 0.0
            {
                let has_queue = view
                    .get_array_priv(meta, "queue")
                    .and_then(|arr| read_array_variants(proc, arr).ok())
                    .map(|(_, _, v)| !v.is_empty())
                    .unwrap_or(false);
                let auto = view.get_bool(meta, "auto").unwrap_or(false);
                if has_queue && !auto {
                    let _ = view.set_f64(proc, meta, "_cycle_t", 999.0);
                }
            }
        }

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FOB) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if view.get_i64(meta, "team") != Some(player_team) {
                continue;
            }
            telemetry.player_fobs += 1;

            if instant_dep {
                if view.get_f64(meta, "ammo_train_t").unwrap_or(-1.0) >= 0.0 {
                    let _ = view.set_f64(proc, meta, "ammo_train_t", 999.0);
                }
                if view.get_f64(meta, "digger_train_t").unwrap_or(-1.0) >= 0.0 {
                    let _ = view.set_f64(proc, meta, "digger_train_t", 999.0);
                }
            }
            if unlim_ammo {
                let held_sum = view.get_f64(meta, "held_sum").unwrap_or(0.0).max(0.0);
                let _ = view.set_f64(proc, meta, "ammo", (12.0 + held_sum).max(12.0));
            }
        }
        Ok(())
    }

    fn process_soldiers_and_surrender(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let god = self.is_enabled(CheatId::GodMode);
        let ammo = self.is_enabled(CheatId::UnlimitedAmmo);
        let nades = self.is_enabled(CheatId::UnlimitedGrenadesRockets);
        let morale = self.is_enabled(CheatId::MaxMoraleNoSuppression);
        let no_bleed = self.is_enabled(CheatId::NoBleedout);
        let enemy_break = self.is_enabled(CheatId::ForceEnemyMoraleBreak);

        let mut player_soldier_ids = HashSet::new();
        let mut enemy_soldier_ids = HashSet::new();

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
            let Some(meta) = rt.script_meta(sptr).cloned() else {
                continue;
            };
            if view.get_bool(&meta, "dead").unwrap_or(false) {
                continue;
            }
            let Some(team) = view.get_i64(&meta, "team") else {
                continue;
            };
            let downed = view.get_bool(&meta, "downed").unwrap_or(false);
            let surrendered = view.get_bool(&meta, "surrendered").unwrap_or(false);

            if team == player_team {
                telemetry.player_soldiers += 1;
                player_soldier_ids.insert(view.owner_id);

                if god {
                    if !downed {
                        if let Some(cur_hp) = view.get_f64(&meta, "hp") {
                            self.restore
                                .soldier_hp
                                .entry(view.owner_id)
                                .or_insert_with(|| if cur_hp > 200.0 { 100.0 } else { cur_hp });
                        }
                        let _ = view.set_f64(proc, &meta, "hp", 10000.0);
                        let _ = view.set_f64(proc, &meta, "drown_t", -1.0);
                    } else {
                        // Never overwrite `downed` out from under active evac/drag states;
                        // clamping `downed_t = 0.0` prevents bleedout cleanly.
                        let _ = view.set_f64(proc, &meta, "downed_t", 0.0);
                    }
                }

                // Resolve `cls` sub-object once if ammo or grenades are active.
                let cls_obj = if ammo || nades {
                    view.get_object_ptr(&meta, "cls")
                        .and_then(|p| rt.resolve_object_instance(proc, anchors, p))
                        .and_then(|(cs, cv)| rt.script_meta(cs).cloned().map(|cm| (cv, cm)))
                } else {
                    None
                };

                if ammo {
                    let (mag_size, mags) = cls_obj
                        .as_ref()
                        .map(|(cv, cm)| {
                            (
                                cv.get_i64(cm, "mag_size").unwrap_or(30).max(1),
                                cv.get_i64(cm, "mags").unwrap_or(7).max(1),
                            )
                        })
                        .unwrap_or((30, 7));
                    let _ = view.set_i64(proc, &meta, "ammo", mag_size);
                    let _ = view.set_i64(proc, &meta, "spare_mags", mags.max(10));
                    if view.get_bool(&meta, "reloading").unwrap_or(false) {
                        let _ = view.set_f64(proc, &meta, "_reload_t", 0.0);
                    }
                    if view.get_i64(&meta, "jam_state").unwrap_or(0) != 0 {
                        let _ = view.set_f64(proc, &meta, "jam_t", 0.0);
                    }
                }

                if nades {
                    if let Some((ref cv, ref cm)) = cls_obj {
                        let cls_nades = cv.get_i64(cm, "grenades").unwrap_or(0);
                        if cls_nades > 0 {
                            let _ = view.set_i64(proc, &meta, "grenades", cls_nades.max(2));
                            let cur_kit = view.get_i64(&meta, "kit_nades").unwrap_or(0);
                            let _ = view.set_i64(proc, &meta, "kit_nades", cur_kit.max(1));
                        }
                        let cls_rockets = cv.get_i64(cm, "rockets").unwrap_or(0);
                        if cls_rockets > 0 {
                            let _ = view.set_i64(proc, &meta, "rockets", cls_rockets);
                        }
                    }
                    let smokes_issued = view.get_i64(&meta, "smokes_issued").unwrap_or(0);
                    if smokes_issued > 0 {
                        let _ = view.set_i64(proc, &meta, "smokes", smokes_issued);
                    }
                    if let Some(dp) = view.get_object_ptr(&meta, "drone_op") {
                        if let Some((ds, mut dv)) = rt.resolve_object_instance(proc, anchors, dp) {
                            if let Some(dm) = rt.script_meta(ds).cloned() {
                                let _ = dv.set_i64(proc, &dm, "drones_left", 4);
                            }
                        }
                    }
                }

                if morale {
                    if let Some(cur_nerve) = view.get_f64(&meta, "nerve") {
                        self.restore
                            .soldier_nerve
                            .entry(view.owner_id)
                            .or_insert_with(|| if cur_nerve > 50.0 { 1.0 } else { cur_nerve });
                    }
                    let _ = view.set_f64(proc, &meta, "suppression", 0.0);
                    let _ = view.set_f64(proc, &meta, "nerve", 1000.0);
                }

                if no_bleed && downed {
                    let _ = view.set_f64(proc, &meta, "downed_t", 0.0);
                }
            } else {
                telemetry.enemy_soldiers += 1;
                if !downed && !surrendered {
                    enemy_soldier_ids.insert(view.owner_id);
                    if enemy_break {
                        if let Some(cur_nerve) = view.get_f64(&meta, "nerve") {
                            self.restore.enemy_nerve.entry(view.owner_id).or_insert_with(|| {
                                if cur_nerve < 0.05 || cur_nerve > 50.0 {
                                    1.0
                                } else {
                                    cur_nerve
                                }
                            });
                        }
                        let _ = view.set_f64(proc, &meta, "suppression", 1.0);
                        let _ = view.set_f64(proc, &meta, "nerve", 0.01);
                    }
                }
            }
        }

        if morale || enemy_break {
            for (sptr, view) in rt.instances_of(proc, anchors, PATH_SURRENDER) {
                let Some(meta) = rt.script_meta(sptr) else {
                    continue;
                };
                if let Some(dict_priv) = view.get_dict_priv(meta, "_despair") {
                    if let Ok(entries) = read_dict_entries(proc, dict_priv) {
                        for entry in entries {
                            let Some(id_i64) = entry.key.as_i64() else {
                                continue;
                            };
                            let Ok(id_u64) = u64::try_from(id_i64) else {
                                continue;
                            };
                            if morale && player_soldier_ids.contains(&id_u64) {
                                let _ = write_dict_entry_f64(proc, &entry, 0.0);
                            } else if enemy_break && enemy_soldier_ids.contains(&id_u64) {
                                let _ = write_dict_entry_f64(proc, &entry, 99.0);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_vehicles(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let god = self.is_enabled(CheatId::GodMode);
        let ammo = self.is_enabled(CheatId::UnlimitedAmmo);
        let no_dmg = self.is_enabled(CheatId::NoTrackModuleDamage);
        let unlim_fuel = self.is_enabled(CheatId::UnlimitedCampaignFuel);
        let zero_cd = self.is_enabled(CheatId::ZeroSupportCooldowns);

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_VEHICLE) {
            let Some(meta) = rt.script_meta(sptr).cloned() else {
                continue;
            };
            if view.get_bool(&meta, "dead").unwrap_or(false) {
                continue;
            }
            let Some(team) = view.get_i64(&meta, "team") else {
                continue;
            };
            if team != player_team {
                telemetry.enemy_vehicles += 1;
                continue;
            }
            telemetry.player_vehicles += 1;

            if god {
                if let Some(cur_hp) = view.get_f64(&meta, "hp") {
                    self.restore
                        .vehicle_hp
                        .entry(view.owner_id)
                        .or_insert_with(|| if cur_hp > 5000.0 { 300.0 } else { cur_hp });
                }
                let _ = view.set_f64(proc, &meta, "hp", 50000.0);
                let _ = view.set_f64(proc, &meta, "_flank_damage", 0.0);
                let _ = view.set_bool(proc, &meta, "tracks_dead", false);
            }

            if ammo {
                let _ = view.set_f64(proc, &meta, "_reload_t", 0.0);
                let _ = view.set_f64(proc, &meta, "_mg_reload", 0.0);
                let _ = view.set_f64(proc, &meta, "_tow_t", 0.0);
                if let Some(mg_cap) = view.get_i64(&meta, "_mg_cap") {
                    let _ = view.set_i64(proc, &meta, "_mg_belt", mg_cap);
                }

                if let Some(ha_ptr) = view.get_object_ptr(&meta, "hull_ammo") {
                    if let Some((hs, mut hv)) = rt.resolve_object_instance(proc, anchors, ha_ptr) {
                        if let Some(hm) = rt.script_meta(hs).cloned() {
                            if let Some(m) = hv.get_i64(&hm, "shells_max") {
                                let _ = hv.set_i64(proc, &hm, "shells", m);
                            }
                            if let Some(m) = hv.get_i64(&hm, "stow_max") {
                                let _ = hv.set_i64(proc, &hm, "stow", m);
                            }
                            if let Some(m) = hv.get_i64(&hm, "tows_max") {
                                let _ = hv.set_i64(proc, &hm, "tows", m);
                            }
                            let _ = hv.set_i64(proc, &hm, "phase", 0);
                            let _ = hv.set_f64(proc, &hm, "left", 0.0);
                        }
                    }
                }

                if let Some(heli_ptr) = view.get_object_ptr(&meta, "heli") {
                    if let Some((hs, mut hv)) = rt.resolve_object_instance(proc, anchors, heli_ptr) {
                        if let Some(hm) = rt.script_meta(hs).cloned() {
                            if let Some(m) = hv.get_i64(&hm, "rockets_max") {
                                let _ = hv.set_i64(proc, &hm, "rockets", m);
                            }
                            let _ = hv.set_i64(proc, &hm, "flares", 2);
                            let _ = hv.set_bool(proc, &hm, "rearm_short", false);
                            let _ = hv.set_f64(proc, &hm, "_rearm_t", 0.0);
                        }
                    }
                }

                if let Some(truck_ptr) = view.get_object_ptr(&meta, "ammo") {
                    if let Some((ts, mut tv)) = rt.resolve_object_instance(proc, anchors, truck_ptr)
                    {
                        if let Some(tm) = rt.script_meta(ts).cloned() {
                            if let Some(cur_stock) = tv.get_f64(&tm, "stock") {
                                let _ = tv.set_f64(proc, &tm, "stock", cur_stock.max(6.0));
                            }
                        }
                    }
                }
            }

            if ammo || zero_cd {
                if let Some(l_ptr) = view.get_object_ptr(&meta, "launcher") {
                    if let Some((ls, mut lv)) = rt.resolve_object_instance(proc, anchors, l_ptr) {
                        if let Some(lm) = rt.script_meta(ls).cloned() {
                            let _ = lv.set_f64(proc, &lm, "_rearm_t", 0.0);
                            let _ = lv.set_f64(proc, &lm, "_reload_left", 0.0);
                            if ammo {
                                let _ = lv.set_f64(proc, &lm, "_rest_t", 0.0);
                                let _ = lv.set_f64(proc, &lm, "_shot_t", 0.0);
                                if let Some(cur_rounds) = lv.get_i64(&lm, "rounds") {
                                    let max_r = lv
                                        .get_i64(&lm, "rounds_max")
                                        .or_else(|| lv.get_i64(&lm, "ROUNDS"))
                                        .unwrap_or_else(|| cur_rounds.max(6));
                                    let _ = lv.set_i64(proc, &lm, "rounds", max_r.max(6));
                                }
                            }
                        }
                    }
                }
            }

            if no_dmg {
                let _ = view.set_bool(proc, &meta, "tracks_dead", false);
                let _ = view.set_f64(proc, &meta, "_flank_damage", 0.0);
                let _ = view.set_f64(proc, &meta, "mobility", 1.0);
                let _ = view.set_i64(proc, &meta, "_flat_slots", 0);
                let _ = view.set_f64(proc, &meta, "_engine_smoke", 0.0);
                let _ = view.set_i64(proc, &meta, "era_spent", 0);
                let _ = view.set_bool(proc, &meta, "fuel_dry", false);

                if let Some(arr) = view.get_array_priv(&meta, "track_gone") {
                    if let Ok((_, _, vars)) = read_array_variants(proc, arr) {
                        for idx in 0..vars.len() {
                            let _ = write_array_bool(proc, arr, idx, false);
                        }
                    }
                }
                if let Some(arr) = view.get_array_priv(&meta, "tyres_gone") {
                    if let Ok((_, _, vars)) = read_array_variants(proc, arr) {
                        for idx in 0..vars.len() {
                            let _ = write_array_i64(proc, arr, idx, 0);
                        }
                    }
                }
            } else if unlim_fuel {
                let _ = view.set_bool(proc, &meta, "fuel_dry", false);
            }
        }
        Ok(())
    }

    fn process_support_and_drones(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let zero_cd = self.is_enabled(CheatId::ZeroSupportCooldowns);

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_COMMAND) {
            let Some(meta) = rt.script_meta(sptr).cloned() else {
                continue;
            };
            if view.get_i64(&meta, "team") != Some(player_team) {
                continue;
            }
            let cur_free = view.get_bool(&meta, "free_strikes");
            if zero_cd {
                if let Some(orig) = cur_free {
                    self.restore
                        .command_free_strikes
                        .entry(view.owner_id)
                        .or_insert(orig);
                }
                let _ = view.set_bool(proc, &meta, "free_strikes", true);
                telemetry.free_strikes_active = Some(true);
            } else {
                telemetry.free_strikes_active = cur_free;
            }
        }

        if zero_cd {
            for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SCOUT_DRONE) {
                let Some(meta) = rt.script_meta(sptr).cloned() else {
                    continue;
                };
                let is_player = view
                    .get_i64(&meta, "team")
                    .map_or(true, |t| t == player_team);
                if !is_player {
                    continue;
                }
                let _ = view.set_f64(proc, &meta, "ready_in", 0.0);
                let _ = view.set_f64(proc, &meta, "battery", 60.0);
            }

            // Also keep soldier drone_op topped up if ZeroSupportCooldowns is active without UnlimitedGrenadesRockets.
            if !self.is_enabled(CheatId::UnlimitedGrenadesRockets) {
                for (sptr, view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
                    let Some(meta) = rt.script_meta(sptr).cloned() else {
                        continue;
                    };
                    if view.get_i64(&meta, "team") != Some(player_team)
                        || view.get_bool(&meta, "dead").unwrap_or(false)
                    {
                        continue;
                    }
                    if let Some(dp) = view.get_object_ptr(&meta, "drone_op") {
                        if let Some((ds, mut dv)) = rt.resolve_object_instance(proc, anchors, dp) {
                            if let Some(dm) = rt.script_meta(ds).cloned() {
                                let _ = dv.set_i64(proc, &dm, "drones_left", 4);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_construction(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        player_team: i64,
    ) -> Result<(), String> {
        if !self.is_enabled(CheatId::InstantConstruction) {
            return Ok(());
        }

        // Install zero-builder atomic target-ip patch in `trench.gd::_tick_works` so `hands <= 0`
        // falls through to `works[c].has('halt')` once player `works[c]['done']` is raised to `1.0`.
        if self.restore.trench_tick_works_patch.is_none() {
            if let Some(fn_ptr) = rt.find_function_ptr(PATH_TRENCH, "_tick_works") {
                if let Ok(info) = read_function_info(proc, fn_ptr) {
                    if let Some((target_word_idx, fallthrough_ip)) =
                        find_trench_hands_patch(&info.code)
                    {
                        let patch_addr = info.code_ptr + (target_word_idx as u64) * 4;
                        if let Ok(orig_target) = proc.read_val::<i32>(patch_addr) {
                            if proc.write_val(patch_addr, &fallthrough_ip).is_ok() {
                                let aot_ok = if is_valid_user_ptr(info.aot_fn_ptr) {
                                    proc.write_val(fn_ptr + OFF_GDFN_AOT_FN_PTR, &0u64).is_ok()
                                } else {
                                    true
                                };
                                if aot_ok {
                                    self.restore.trench_tick_works_patch = Some(TrenchPatchHook {
                                        fn_ptr,
                                        word_addr: patch_addr,
                                        orig_target_ip: orig_target,
                                        orig_aot_fn_ptr: info.aot_fn_ptr,
                                    });
                                } else {
                                    let _ = proc.write_val(patch_addr, &orig_target);
                                }
                            }
                        }
                    }
                }
            }
        }

        let target_done = if self.restore.trench_tick_works_patch.is_some() {
            1.0
        } else {
            0.999
        };

        for (sptr, view) in rt.instances_of(proc, anchors, PATH_TRENCH) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            let Some(works_dict) = view.get_dict_priv(meta, "works") else {
                continue;
            };
            let Ok(outer_entries) = read_dict_entries(proc, works_dict) else {
                continue;
            };
            for outer in outer_entries {
                if outer.value.vtype != VT_DICTIONARY {
                    continue;
                }
                let Some(inner_dict) = outer.value.as_dict_priv() else {
                    continue;
                };
                let Ok(inner_entries) = read_dict_entries(proc, inner_dict) else {
                    continue;
                };

                let mut is_player_work = false;
                let mut blocked = false;
                let mut done_entry = None;

                for item in inner_entries {
                    let Ok(Some(k)) = read_variant_string(proc, &item.key) else {
                        continue;
                    };
                    match k.as_str() {
                        "team" => {
                            if item.value.as_i64() == Some(player_team) {
                                is_player_work = true;
                            }
                        }
                        "owed" | "halt" => {
                            blocked = true;
                        }
                        "done" => {
                            if item.value.vtype == VT_FLOAT {
                                done_entry = Some(item);
                            }
                        }
                        _ => {}
                    }
                }

                if is_player_work && !blocked {
                    if let Some(done) = done_entry {
                        if done.value.as_f64().unwrap_or(0.0) < target_done {
                            let _ = write_dict_entry_f64(proc, &done, target_done);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_research(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        in_campaign: bool,
        player_team: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let unlock = self.is_enabled(CheatId::UnlockAllResearch);

        if unlock {
            if let Some(existing) = self.restore.research_cave_hook.as_ref() {
                if existing.player_team != player_team {
                    self.teardown_research_hook(proc);
                }
            }

            if self.restore.research_cave_hook.is_none() {
                if let Some(fn_ptr) = rt.find_function_ptr(PATH_SUPPLY_NET, "researched") {
                    let info = read_function_info(proc, fn_ptr)?;
                    let cave_hook = install_researched_cave_hook(proc, &info, player_team)?;
                    self.restore.research_cave_hook = Some(cave_hook);
                }
            }
        }

        if self.restore.research_cave_hook.is_some() {
            telemetry.research_unlocked = Some(true);
        } else if in_campaign {
            telemetry.research_unlocked = Some(true);
        } else {
            let mut has_built_lab = false;
            for (sptr, view) in rt.instances_of(proc, anchors, PATH_FACILITY) {
                let Some(meta) = rt.script_meta(sptr) else {
                    continue;
                };
                if view.get_i64(meta, "team") == Some(player_team)
                    && view.get_i64(meta, "kind") == Some(2) // Facility.Kind.RESEARCH
                    && view.get_bool(meta, "built") == Some(true)
                    && view.get_f64(meta, "hp").unwrap_or(0.0) > 0.0
                {
                    has_built_lab = true;
                    break;
                }
            }
            telemetry.research_unlocked = Some(has_built_lab);
        }

        Ok(())
    }

    fn teardown_research_hook(&mut self, proc: &ProcessHandle) {
        if let Some(hook) = self.restore.research_cave_hook.take() {
            // Restore AOT native dispatch FIRST (if present) so execution switches back atomically.
            if is_valid_user_ptr(hook.orig_aot_fn_ptr) {
                let _ = proc.write_val(
                    hook.fn_ptr + OFF_GDFN_AOT_FN_PTR,
                    &hook.orig_aot_fn_ptr,
                );
            }
            // Restore _default_arg_ptr FIRST so concurrent OP_62 entries route to original code.
            let _ = proc.write_val(
                hook.fn_ptr + OFF_GDFN_DEFAULT_ARG_PTR,
                &hook.orig_default_arg_ptr,
            );
            let _ = proc.write_val(hook.fn_ptr + OFF_GDFN_CODE_PTR, &hook.orig_code_ptr);
            let _ = proc.write_val(
                hook.fn_ptr + OFF_GDFN_CONSTANTS_PTR,
                &hook.orig_constants_ptr,
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
            let _ = proc.virtual_free(hook.cave_base);
        }
    }

    fn process_unit_cap(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        in_campaign: bool,
        eco_insts: &[(u64, InstanceView)],
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let bypass = self.is_enabled(CheatId::BypassUnitCap);

        if let Some((_, var)) = rt.read_static_var(proc, PATH_MEN_CAP, "_lim") {
            if let Some(cur_lim) = var.as_i64() {
                telemetry.men_cap_limit = Some(cur_lim);
                if bypass {
                    if self.restore.men_cap_lim.is_none() && cur_lim > 0 {
                        self.restore.men_cap_lim = Some(cur_lim);
                    }
                    if cur_lim != 0 {
                        let _ = rt.write_static_i64(proc, PATH_MEN_CAP, "_lim", 0);
                        telemetry.men_cap_limit = Some(0);
                    }
                }
            }
        }

        if let Some((_, var)) = rt.read_static_var(proc, PATH_ARMY_CAP, "shell_off") {
            if let Some(cur_off) = var.as_bool() {
                telemetry.army_cap_disabled = Some(cur_off);
                if bypass {
                    if self.restore.army_cap_shell_off.is_none() {
                        self.restore.army_cap_shell_off = Some(cur_off);
                    }
                    if !cur_off {
                        let _ = rt.write_static_bool(proc, PATH_ARMY_CAP, "shell_off", true);
                        telemetry.army_cap_disabled = Some(true);
                    }
                }
            }
        }

        if bypass {
            if in_campaign {
                for (sptr, view) in eco_insts {
                    let Some(meta) = rt.script_meta(*sptr).cloned() else {
                        continue;
                    };
                    if let Some(cur_room_off) = view.get_bool(&meta, "room_off") {
                        self.restore
                            .campaign_room_off
                            .entry(view.owner_id)
                            .or_insert(cur_room_off);
                        if !cur_room_off {
                            if let Some((_, mut v)) =
                                rt.resolve_object_instance(proc, anchors, view.owner_ptr)
                            {
                                let _ = v.set_bool(proc, &meta, "room_off", true);
                            }
                        }
                    }
                }
            }

            if let Some((_, var)) = rt.read_static_var(proc, PATH_RTS_SETTINGS, "_i") {
                if let Some(obj_ptr) = var.as_object_ptr() {
                    if let Some((sptr, mut rts_view)) = rt.resolve_object_instance(proc, anchors, obj_ptr) {
                        if let Some(rts_meta) = rt.script_meta(sptr).cloned() {
                            if self.restore.rts_unit_cap.is_none() {
                                let cap_on = rts_view.get_bool(&rts_meta, "unit_cap_on").unwrap_or(true);
                                let std_cap = rts_view.get_i64(&rts_meta, "base_cap_standard").unwrap_or(12);
                                let lrg_cap = rts_view.get_i64(&rts_meta, "base_cap_large").unwrap_or(16);
                                let huge_cap = rts_view.get_i64(&rts_meta, "base_cap_huge").unwrap_or(20);
                                self.restore.rts_unit_cap =
                                    Some((rts_view.owner_id, cap_on, std_cap, lrg_cap, huge_cap));
                            }
                            let _ = rts_view.set_bool(proc, &rts_meta, "unit_cap_on", false);
                            let _ = rts_view.set_i64(proc, &rts_meta, "base_cap_standard", 99);
                            let _ = rts_view.set_i64(proc, &rts_meta, "base_cap_large", 99);
                            let _ = rts_view.set_i64(proc, &rts_meta, "base_cap_huge", 99);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_fog_of_war(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
        in_campaign: bool,
        campaign_insts: &[(u64, InstanceView)],
    ) -> Result<(), String> {
        if !self.is_enabled(CheatId::RevealMapFog) {
            return Ok(());
        }

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FOG_SHROUD) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if !self.restore.fog_shroud.contains_key(&view.owner_id) {
                let orig_floor = view.get_f64(meta, "_floor").unwrap_or(0.0);
                let orig_black = view.get_bool(meta, "black").unwrap_or(true);
                self.restore
                    .fog_shroud
                    .insert(view.owner_id, (orig_floor, orig_black));
            }
            let _ = view.set_f64(proc, meta, "_floor", -10.0);
            let _ = view.set_bool(proc, meta, "_fading", true);
            let _ = view.set_bool(proc, meta, "black", false);
        }

        if let Some((_, var)) = rt.read_static_var(proc, PATH_BLACK_FOG, "on") {
            if let Some(cur_on) = var.as_bool() {
                if self.restore.black_fog_on.is_none() {
                    self.restore.black_fog_on = Some(cur_on);
                }
                if cur_on {
                    let _ = rt.write_static_bool(proc, PATH_BLACK_FOG, "on", false);
                }
            }
        }

        if in_campaign {
            for (sptr, view) in campaign_insts {
                let Some(meta) = rt.script_meta(*sptr).cloned() else {
                    continue;
                };
                if let Some(cur_fog) = view.get_bool(&meta, "fog") {
                    self.restore
                        .campaign_fog
                        .entry(view.owner_id)
                        .or_insert(cur_fog);
                    if cur_fog {
                        if let Some((_, mut cv)) =
                            rt.resolve_object_instance(proc, anchors, view.owner_ptr)
                        {
                            let _ = cv.set_bool(proc, &meta, "fog", false);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn process_campaign(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        eco_insts: &[(u64, InstanceView)],
        player_side: i64,
        telemetry: &mut MatchTelemetry,
    ) -> Result<(), String> {
        let god = self.is_enabled(CheatId::GodMode);
        let unlim_ammo = self.is_enabled(CheatId::UnlimitedAmmo);
        let max_morale = self.is_enabled(CheatId::MaxMoraleNoSuppression);
        let enemy_break = self.is_enabled(CheatId::ForceEnemyMoraleBreak);
        let instant_dep = self.is_enabled(CheatId::InstantDeployment);
        let instant_const = self.is_enabled(CheatId::InstantConstruction);
        let unlim_fuel = self.is_enabled(CheatId::UnlimitedCampaignFuel);
        let unlim_sorties = self.is_enabled(CheatId::UnlimitedCampaignAirSorties);
        let lock_front_morale = self.is_enabled(CheatId::LockPlayerFrontMorale);

        let mut player_unit_ids = HashSet::new();

        for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_UNIT) {
            let Some(meta) = rt.script_meta(sptr).cloned() else {
                continue;
            };
            if campaign_unit_is_empty(proc, &view, &meta) {
                continue;
            }
            let Some(side) = view.get_i64(&meta, "side") else {
                continue;
            };
            if side == player_side {
                if let Some(uid) = view.get_i64(&meta, "id") {
                    player_unit_ids.insert(uid);
                }
                if god && !view.get_bool(&meta, "live").unwrap_or(false) {
                    let _ = heal_campaign_unit_in_place(proc, &mut view, &meta);
                }
                if unlim_ammo && view.get_f64(&meta, "ammo").unwrap_or(1.0) < 1.0 {
                    let _ = view.set_f64(proc, &meta, "ammo", 1.0);
                }
                if max_morale {
                    let _ = view.set_f64(proc, &meta, "morale", 1.0);
                    let _ = view.set_f64(proc, &meta, "suppression", 0.0);
                }
            } else if enemy_break {
                let _ = view.set_f64(proc, &meta, "morale", 0.05);
                let _ = view.set_f64(proc, &meta, "suppression", 1.0);
            }
        }

        let mut fuel_on = false;
        for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_FUEL) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if view.get_bool(meta, "on") == Some(true) {
                fuel_on = true;
            }
            if fuel_on && unlim_fuel {
                if let Some(dict_priv) = view.get_dict_priv(meta, "tanks") {
                    if let Ok(entries) = read_dict_entries(proc, dict_priv) {
                        for entry in entries {
                            if let Some(uid) = entry.key.as_i64() {
                                if player_unit_ids.contains(&uid)
                                    && entry.value.as_f64().unwrap_or(1.0) < 1.0
                                {
                                    let _ = write_dict_entry_f64(proc, &entry, 1.0);
                                }
                            }
                        }
                    }
                }
            }
        }
        telemetry.campaign_fuel_enabled = fuel_on;

        for (sptr, view) in eco_insts {
            let Some(meta) = rt.script_meta(*sptr) else {
                continue;
            };

            if instant_dep {
                if let Some(q_outer) = view.get_array_priv(meta, "queue") {
                    if let Ok((_, _, q_sides)) = read_array_variants(proc, q_outer) {
                        if let Some(ps_var) = usize::try_from(player_side).ok().and_then(|i| q_sides.get(i)) {
                            if let Some(q_player) = ps_var.as_array_priv() {
                                if let Ok((_, _, items)) = read_array_variants(proc, q_player) {
                                    for item in items {
                                        if let Some(entry_dict) = item.as_dict_priv() {
                                            if read_dict_str_f64(proc, entry_dict, "left").unwrap_or(0.0) > 0.0 {
                                                let _ = write_dict_str_f64(proc, entry_dict, "left", 0.0);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if fuel_on {
                if unlim_fuel {
                    let _ = write_campaign_stock(
                        proc,
                        view,
                        meta,
                        player_side,
                        "fuel",
                        50000.0,
                        None,
                    )?;
                }
                telemetry.player_campaign_fuel =
                    read_campaign_stock(proc, view, meta, player_side, "fuel", None);
            }
        }

        if unlim_ammo {
            for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_AMMO) {
                let Some(meta) = rt.script_meta(sptr) else {
                    continue;
                };
                if let Some(trucks_dict) = view.get_dict_priv(meta, "trucks") {
                    if let Ok(entries) = read_dict_entries(proc, trucks_dict) {
                        for entry in entries {
                            if let Some(uid) = entry.key.as_i64() {
                                if player_unit_ids.contains(&uid) {
                                    if let Some(inner) = entry.value.as_dict_priv() {
                                        if read_dict_str_f64(proc, inner, "cargo").unwrap_or(0.5) < 0.5
                                        {
                                            let _ = write_dict_str_f64(proc, inner, "cargo", 0.5);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if instant_const || unlim_ammo {
            for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_WAR) {
                let Some(meta) = rt.script_meta(sptr) else {
                    continue;
                };
                if let Some(fobs_arr) = view.get_array_priv(meta, "fobs") {
                    if let Ok((_, _, fob_vars)) = read_array_variants(proc, fobs_arr) {
                        for fv in fob_vars {
                            let Some(fdict) = fv.as_dict_priv() else {
                                continue;
                            };
                            if read_dict_str_i64(proc, fdict, "side") != Some(player_side) {
                                continue;
                            }
                            if read_dict_str_bool(proc, fdict, "cut") == Some(true) {
                                continue;
                            }
                            if unlim_ammo
                                && read_dict_str_f64(proc, fdict, "stock").unwrap_or(1.0) < 1.0
                            {
                                let _ = write_dict_str_f64(proc, fdict, "stock", 1.0);
                            }
                            if instant_const
                                && read_dict_str_i64(proc, fdict, "kind") != Some(0)
                                && read_dict_str_f64(proc, fdict, "built").unwrap_or(1.0) < 0.999
                            {
                                if read_dict_str_f64(proc, fdict, "delivered").is_some_and(|d| d < 0.3)
                                {
                                    let _ = write_dict_str_f64(proc, fdict, "delivered", 0.3);
                                }
                                let _ = write_dict_str_f64(proc, fdict, "built", 0.999);
                            }
                        }
                    }
                }
            }
        }

        for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_AIR) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if let Some(fields_arr) = view.get_array_priv(meta, "fields") {
                if let Ok((_, _, field_vars)) = read_array_variants(proc, fields_arr) {
                    let mut total_sorties = 0.0f64;
                    let mut has_player_field = false;
                    for fv in field_vars {
                        let Some(fdict) = fv.as_dict_priv() else {
                            continue;
                        };
                        if read_dict_str_i64(proc, fdict, "side") != Some(player_side) {
                            continue;
                        }
                        if read_dict_str_bool(proc, fdict, "lost") == Some(true) {
                            continue;
                        }
                        has_player_field = true;
                        let cur_built = read_dict_str_f64(proc, fdict, "built").unwrap_or(1.0);
                        if instant_const && cur_built < 0.999 {
                            let _ = write_dict_str_f64(proc, fdict, "built", 0.999);
                        }
                        let is_built = cur_built >= 1.0 || instant_const;
                        let mut sorties = read_dict_str_f64(proc, fdict, "sorties").unwrap_or(0.0);
                        if unlim_sorties && is_built {
                            let kind = read_dict_str_i64(proc, fdict, "kind").unwrap_or(0);
                            let max_s = if kind == 0 { 6.0 } else { 2.0 };
                            if sorties < max_s {
                                let target = sorties.max(max_s);
                                if write_dict_str_f64(proc, fdict, "sorties", target)? {
                                    sorties = target;
                                }
                            }
                        }
                        if is_built {
                            total_sorties += sorties;
                        }
                    }
                    if has_player_field {
                        telemetry.campaign_air_sorties = Some(total_sorties);
                    }
                }
            }
        }

        let front_defend_on = rt
            .read_static_var(proc, PATH_FRONT_DEFEND, "on")
            .and_then(|(_, v)| v.as_bool())
            == Some(true);

        for (sptr, view) in rt.instances_of(proc, anchors, PATH_FRONT_MORALE) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if let Some(arr) = view.get_array_priv(meta, "morale") {
                if let Ok((_, _, vars)) = read_array_variants(proc, arr) {
                    if lock_front_morale {
                        if let Some(cur) = usize::try_from(player_side)
                            .ok()
                            .and_then(|i| vars.get(i))
                            .and_then(|v| v.as_f64())
                        {
                            self.restore
                                .front_morale_player
                                .entry(view.owner_id)
                                .or_insert((player_side, cur));
                            let _ = write_array_f64(proc, arr, player_side as usize, 100.0);
                        }
                    }
                    if !front_defend_on && !telemetry.has_conquest {
                        telemetry.player_front_morale = if lock_front_morale {
                            Some(100.0)
                        } else {
                            usize::try_from(player_side)
                                .ok()
                                .and_then(|i| vars.get(i))
                                .and_then(|v| v.as_f64())
                        };
                        let enemy_side = 1 - player_side;
                        telemetry.enemy_front_morale = usize::try_from(enemy_side)
                            .ok()
                            .and_then(|i| vars.get(i))
                            .and_then(|v| v.as_f64());
                    }
                }
            }
        }

        for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_WILL) {
            let Some(meta) = rt.script_meta(sptr) else {
                continue;
            };
            if let Some(arr) = view.get_array_priv(meta, "will") {
                if let Ok((_, _, vars)) = read_array_variants(proc, arr) {
                    if lock_front_morale {
                        if let Some(cur) = usize::try_from(player_side)
                            .ok()
                            .and_then(|i| vars.get(i))
                            .and_then(|v| v.as_f64())
                        {
                            self.restore
                                .campaign_will_player
                                .entry(view.owner_id)
                                .or_insert((player_side, cur));
                            let _ = write_array_f64(proc, arr, player_side as usize, 1.0);
                        }
                    }
                    if telemetry.player_front_morale.is_none()
                        && !front_defend_on
                        && !telemetry.has_conquest
                    {
                        telemetry.player_front_morale = if lock_front_morale {
                            Some(100.0)
                        } else {
                            usize::try_from(player_side)
                                .ok()
                                .and_then(|i| vars.get(i))
                                .and_then(|v| v.as_f64())
                                .map(|w| w * 100.0)
                        };
                        let enemy_side = 1 - player_side;
                        telemetry.enemy_front_morale = usize::try_from(enemy_side)
                            .ok()
                            .and_then(|i| vars.get(i))
                            .and_then(|v| v.as_f64())
                            .map(|w| w * 100.0);
                    }
                }
            }
        }

        Ok(())
    }

    fn read_wave_telemetry(
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &GodotRuntime,
        telemetry: &mut MatchTelemetry,
    ) {
        if rt
            .read_static_var(proc, PATH_DEFEND, "on")
            .and_then(|(_, v)| v.as_bool())
            == Some(true)
        {
            if let Some((sptr, view)) = rt.instances_of(proc, anchors, PATH_DEFEND).first() {
                if let Some(meta) = rt.script_meta(*sptr) {
                    telemetry.wave = view.get_i64(meta, "wave");
                    return;
                }
            }
        }
        if rt
            .read_static_var(proc, PATH_FRONT_DEFEND, "on")
            .and_then(|(_, v)| v.as_bool())
            == Some(true)
        {
            if let Some((sptr, view)) = rt.instances_of(proc, anchors, PATH_FRONT_DEFEND).first() {
                if let Some(meta) = rt.script_meta(*sptr) {
                    telemetry.wave = view.get_i64(meta, "wave_n");
                    return;
                }
            }
        }
        if let Some((sptr, view)) = rt.instances_of(proc, anchors, PATH_SURVIVAL).first() {
            if let Some(meta) = rt.script_meta(*sptr) {
                telemetry.wave = view.get_i64(meta, "wave");
            }
        }
    }

    fn restore_single_cheat(
        &mut self,
        id: CheatId,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        rt: &mut GodotRuntime,
    ) -> Result<(), String> {
        match id {
            CheatId::GameSpeedOverride => {
                if let Some((orig_ts, orig_eff)) = self.restore.engine_time_scale.take() {
                    let eng = anchors.engine_singleton;
                    if is_valid_user_ptr(eng) {
                        proc.write_val(eng + OFF_ENGINE_TIME_SCALE, &orig_ts)?;
                        proc.write_val(eng + OFF_ENGINE_EFFECTIVE_TIME_SCALE, &orig_eff)?;
                    }
                }
            }
            CheatId::UnlimitedManpower => {
                if let Some((saved_id, orig_mp_max)) = self.restore.rts_mp_max.take() {
                    if let Some((_, var)) = rt.read_static_var(proc, PATH_RTS_SETTINGS, "_i") {
                        if let Some(obj_ptr) = var.as_object_ptr() {
                            if let Some((sptr, mut rts_view)) =
                                rt.resolve_object_instance(proc, anchors, obj_ptr)
                            {
                                if rts_view.owner_id == saved_id {
                                    if let Some(m) = rt.script_meta(sptr).cloned() {
                                        let _ = rts_view.set_f64(proc, &m, "mp_max", orig_mp_max);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            CheatId::FreeDeployment => {
                self.last_player_supply = None;
                self.last_player_manpower = None;
            }
            CheatId::GodMode => {
                let saved_soldiers = std::mem::take(&mut self.restore.soldier_hp);
                if !saved_soldiers.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
                        if let Some(&orig_hp) = saved_soldiers.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if !view.get_bool(meta, "dead").unwrap_or(false) {
                                    let _ = view.set_f64(proc, meta, "hp", orig_hp);
                                }
                            }
                        }
                    }
                }
                let saved_vehicles = std::mem::take(&mut self.restore.vehicle_hp);
                if !saved_vehicles.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_VEHICLE) {
                        if let Some(&orig_hp) = saved_vehicles.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if !view.get_bool(meta, "dead").unwrap_or(false) {
                                    let _ = view.set_f64(proc, meta, "hp", orig_hp);
                                }
                            }
                        }
                    }
                }
            }
            CheatId::MaxMoraleNoSuppression => {
                let saved = std::mem::take(&mut self.restore.soldier_nerve);
                if !saved.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
                        if let Some(&orig_nerve) = saved.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if !view.get_bool(meta, "dead").unwrap_or(false) {
                                    let _ = view.set_f64(proc, meta, "nerve", orig_nerve);
                                }
                            }
                        }
                    }
                }
            }
            CheatId::ForceEnemyMoraleBreak => {
                let saved = std::mem::take(&mut self.restore.enemy_nerve);
                if !saved.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_SOLDIER) {
                        if let Some(&orig_nerve) = saved.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if !view.get_bool(meta, "dead").unwrap_or(false) {
                                    let _ = view.set_f64(proc, meta, "nerve", orig_nerve);
                                }
                            }
                        }
                    }
                }
            }
            CheatId::InstantConstruction => {
                if let Some(hook) = self.restore.trench_tick_works_patch.take() {
                    if is_valid_user_ptr(hook.orig_aot_fn_ptr) {
                        let _ = proc.write_val(
                            hook.fn_ptr + OFF_GDFN_AOT_FN_PTR,
                            &hook.orig_aot_fn_ptr,
                        );
                    }
                    proc.write_val(hook.word_addr, &hook.orig_target_ip)?;
                }
            }
            CheatId::UnlockAllResearch => {
                self.teardown_research_hook(proc);
            }
            CheatId::ZeroSupportCooldowns => {
                let saved = std::mem::take(&mut self.restore.command_free_strikes);
                if !saved.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_COMMAND) {
                        if let Some(&orig_free) = saved.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                let _ = view.set_bool(proc, meta, "free_strikes", orig_free);
                            }
                        }
                    }
                }
            }
            CheatId::BypassUnitCap => {
                // Restore ArmyCap.shell_off FIRST so FrontCap.recount does not re-disable room_off.
                if let Some(orig_shell_off) = self.restore.army_cap_shell_off.take() {
                    let _ = rt.write_static_bool(proc, PATH_ARMY_CAP, "shell_off", orig_shell_off);
                }
                let saved_rooms = std::mem::take(&mut self.restore.campaign_room_off);
                if !saved_rooms.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_ECONOMY) {
                        if let Some(&orig_room_off) = saved_rooms.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                let _ = view.set_bool(proc, meta, "room_off", orig_room_off);
                            }
                        }
                    }
                }
                if let Some(orig_lim) = self.restore.men_cap_lim.take() {
                    let _ = rt.write_static_i64(proc, PATH_MEN_CAP, "_lim", orig_lim);
                }
                if let Some((saved_id, cap_on, std_c, lrg_c, huge_c)) =
                    self.restore.rts_unit_cap.take()
                {
                    if let Some((_, var)) = rt.read_static_var(proc, PATH_RTS_SETTINGS, "_i") {
                        if let Some(obj_ptr) = var.as_object_ptr() {
                            if let Some((sptr, mut rts_view)) =
                                rt.resolve_object_instance(proc, anchors, obj_ptr)
                            {
                                if rts_view.owner_id == saved_id {
                                    if let Some(m) = rt.script_meta(sptr).cloned() {
                                        let _ = rts_view.set_bool(proc, &m, "unit_cap_on", cap_on);
                                        let _ = rts_view.set_i64(
                                            proc,
                                            &m,
                                            "base_cap_standard",
                                            std_c,
                                        );
                                        let _ = rts_view.set_i64(proc, &m, "base_cap_large", lrg_c);
                                        let _ = rts_view.set_i64(proc, &m, "base_cap_huge", huge_c);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            CheatId::RevealMapFog => {
                let saved = std::mem::take(&mut self.restore.fog_shroud);
                if !saved.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_FOG_SHROUD) {
                        if let Some(&(orig_floor, orig_black)) = saved.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                let _ = view.set_f64(proc, meta, "_floor", orig_floor);
                                let _ = view.set_bool(proc, meta, "black", orig_black);
                                let _ = view.set_f64(proc, meta, "_fade", 1.0);
                                let _ = view.set_bool(proc, meta, "_fading", false);
                            }
                        }
                    }
                }
                if let Some(orig_on) = self.restore.black_fog_on.take() {
                    let _ = rt.write_static_bool(proc, PATH_BLACK_FOG, "on", orig_on);
                }
                let saved_cfog = std::mem::take(&mut self.restore.campaign_fog);
                if !saved_cfog.is_empty() {
                    for (sptr, mut view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN) {
                        if let Some(&orig_fog) = saved_cfog.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                let _ = view.set_bool(proc, meta, "fog", orig_fog);
                            }
                        }
                    }
                }
            }
            CheatId::LockPlayerFrontMorale => {
                let saved_fm = std::mem::take(&mut self.restore.front_morale_player);
                if !saved_fm.is_empty() {
                    for (sptr, view) in rt.instances_of(proc, anchors, PATH_FRONT_MORALE) {
                        if let Some(&(side, orig_val)) = saved_fm.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if let Some(arr) = view.get_array_priv(meta, "morale") {
                                    if let Ok(idx) = usize::try_from(side) {
                                        let _ = write_array_f64(proc, arr, idx, orig_val);
                                    }
                                }
                            }
                        }
                    }
                }
                let saved_will = std::mem::take(&mut self.restore.campaign_will_player);
                if !saved_will.is_empty() {
                    for (sptr, view) in rt.instances_of(proc, anchors, PATH_CAMPAIGN_WILL) {
                        if let Some(&(side, orig_val)) = saved_will.get(&view.owner_id) {
                            if let Some(meta) = rt.script_meta(sptr) {
                                if let Some(arr) = view.get_array_priv(meta, "will") {
                                    if let Ok(idx) = usize::try_from(side) {
                                        let _ = write_array_f64(proc, arr, idx, orig_val);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Internal classification of one-shot commands.
pub enum OneShotKind {
    Action(OneShotAction),
    SetPlayerTickets(f64),
    SetEnemyTickets(f64),
    SetPlayerSupplies(f64),
    SetPlayerManpower(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitSessionKind {
    StandaloneOffline,
    SoloSplitWindowLoading { child_pid: u32 },
    SoloSplitWindow { child_pid: u32 },
    SoloSplitSimHost { window_pid: Option<u32> },
    Multiplayer,
}

pub fn is_ui_companion_cheat(id: CheatId) -> bool {
    matches!(
        id,
        CheatId::GameSpeedOverride
            | CheatId::ZeroSupportCooldowns
            | CheatId::UnlockAllResearch
            | CheatId::BypassUnitCap
            | CheatId::RevealMapFog
    )
}

#[allow(clippy::too_many_arguments)]
pub fn classify_session_flags(
    net_role: i64,
    solo_is_child: bool,
    child_pid: i64,
    joined: bool,
    window_pid: i64,
    desc_has_mp: bool,
    mp_split_child: bool,
    mp_split_active: bool,
    net_clients_len: usize,
) -> SplitSessionKind {
    if solo_is_child {
        if !mp_split_child && !desc_has_mp && net_clients_len <= 1 {
            let win = u32::try_from(window_pid).ok().filter(|&p| p > 0);
            SplitSessionKind::SoloSplitSimHost { window_pid: win }
        } else {
            SplitSessionKind::Multiplayer
        }
    } else if !mp_split_active && child_pid > 0 {
        if let Ok(cpid) = u32::try_from(child_pid) {
            if joined {
                SplitSessionKind::SoloSplitWindow { child_pid: cpid }
            } else {
                SplitSessionKind::SoloSplitWindowLoading { child_pid: cpid }
            }
        } else {
            SplitSessionKind::Multiplayer
        }
    } else if net_role == 0 && !mp_split_active {
        SplitSessionKind::StandaloneOffline
    } else {
        SplitSessionKind::Multiplayer
    }
}

pub fn classify_session(
    proc: &ProcessHandle,
    anchors: &ResolvedAnchors,
    rt: &GodotRuntime,
) -> SplitSessionKind {
    let net_role = rt
        .read_static_var(proc, PATH_NET, "role")
        .and_then(|(_, v)| v.as_i64())
        .unwrap_or(0);
    let solo_is_child = rt
        .read_static_var(proc, PATH_SOLO_SPLIT, "is_child")
        .and_then(|(_, v)| v.as_bool())
        .unwrap_or(false);
    let mp_split_child = rt
        .read_static_var(proc, PATH_MP_SPLIT, "child")
        .and_then(|(_, v)| v.as_bool())
        .unwrap_or(false);

    let mut child_pid = -1i64;
    let mut joined = false;
    let mut window_pid = -1i64;
    let mut desc_has_mp = false;
    if let Some((sp, view)) = rt.instances_of(proc, anchors, PATH_SOLO_SPLIT).first() {
        if let Some(meta) = rt.script_meta(*sp) {
            child_pid = view.get_i64(meta, "child_pid").unwrap_or(-1);
            joined = view.get_bool(meta, "_joined").unwrap_or(false);
            window_pid = view.get_i64(meta, "_window_pid").unwrap_or(-1);
            if let Some(desc_dict) = view.get_dict_priv(meta, "_desc") {
                if let Ok(entries) = read_dict_entries(proc, desc_dict) {
                    for entry in entries {
                        if let Ok(Some(k)) = read_variant_string(proc, &entry.key) {
                            if k == "mp" {
                                if let Some(mp_dict) = entry.value.as_dict_priv() {
                                    if dict_is_non_empty(proc, mp_dict) {
                                        desc_has_mp = true;
                                    }
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let mp_split_active = rt
        .instances_of(proc, anchors, PATH_MP_SPLIT)
        .first()
        .and_then(|(sp, view)| {
            rt.script_meta(*sp)
                .and_then(|m| view.get_bool(m, "active"))
        })
        .unwrap_or(false);

    let net_clients_len = rt
        .instances_of(proc, anchors, PATH_NET)
        .first()
        .and_then(|(sp, view)| {
            let meta = rt.script_meta(*sp)?;
            let clients_dict = view.get_dict_priv(meta, "clients")?;
            read_dict_entries(proc, clients_dict).ok().map(|v| v.len())
        })
        .unwrap_or(0);

    classify_session_flags(
        net_role,
        solo_is_child,
        child_pid,
        joined,
        window_pid,
        desc_has_mp,
        mp_split_child,
        mp_split_active,
        net_clients_len,
    )
}

pub fn mode_label_for_config(
    mode: Option<i64>,
    tutorial: bool,
    front_defend: bool,
    defend_kind: i64,
    in_campaign: bool,
    campaign_live_sector: i64,
) -> &'static str {
    match mode {
        Some(0) => "SKIRMISH",
        Some(1) => "CONQUEST",
        Some(2) => "TRENCHES",
        Some(3) => "OPERATION",
        Some(4) => {
            if tutorial {
                "TUTORIAL"
            } else {
                "SKIRMISH RTS"
            }
        }
        Some(5) => "EXPLOSION RANGE",
        Some(6) => "HOLD THE TOWN",
        Some(7) => "SANDBOX",
        Some(8) => "STUDIO",
        Some(9) => "SURVIVAL",
        Some(10) => {
            if front_defend {
                "FRONT DEFEND"
            } else if campaign_live_sector >= 0 {
                "CAMPAIGN BATTLE"
            } else {
                "CAMPAIGN"
            }
        }
        Some(11) => "BATTLE ROYALE",
        Some(12) => {
            if defend_kind > 0 {
                "DEFEND"
            } else {
                "SEARCH & DESTROY"
            }
        }
        _ => {
            if in_campaign {
                if campaign_live_sector >= 0 {
                    "CAMPAIGN BATTLE"
                } else {
                    "CAMPAIGN"
                }
            } else {
                "MATCH"
            }
        }
    }
}

/// Computes updated split-force pool entries and their total without inflating allied AI forces.
pub fn compute_split_pool_update(
    current: &[f64],
    target: f64,
    focus_force: Option<usize>,
) -> (Vec<f64>, f64) {
    if current.len() < 2 {
        return (Vec::new(), target);
    }
    match focus_force {
        Some(pf) => {
            let mut out = current.to_vec();
            let idx = pf.min(out.len() - 1);
            out[idx] = target;
            let sum = out.iter().copied().sum();
            (out, sum)
        }
        None => {
            let out = vec![target; current.len()];
            (out, target * current.len() as f64)
        }
    }
}

fn read_dict_str_f64(proc: &ProcessHandle, dict_priv: u64, key: &str) -> Option<f64> {
    let entries = read_dict_entries(proc, dict_priv).ok()?;
    for entry in entries {
        if let Ok(Some(k)) = read_variant_string(proc, &entry.key) {
            if k == key {
                return entry.value.as_f64();
            }
        }
    }
    None
}

fn read_dict_str_i64(proc: &ProcessHandle, dict_priv: u64, key: &str) -> Option<i64> {
    let entries = read_dict_entries(proc, dict_priv).ok()?;
    for entry in entries {
        if let Ok(Some(k)) = read_variant_string(proc, &entry.key) {
            if k == key {
                return entry.value.as_i64();
            }
        }
    }
    None
}

fn read_dict_str_bool(proc: &ProcessHandle, dict_priv: u64, key: &str) -> Option<bool> {
    let entries = read_dict_entries(proc, dict_priv).ok()?;
    for entry in entries {
        if let Ok(Some(k)) = read_variant_string(proc, &entry.key) {
            if k == key {
                return entry.value.as_bool();
            }
        }
    }
    None
}

fn write_dict_str_f64(
    proc: &ProcessHandle,
    dict_priv: u64,
    key: &str,
    value: f64,
) -> Result<bool, String> {
    let entries = read_dict_entries(proc, dict_priv)?;
    for entry in entries {
        if let Ok(Some(k)) = read_variant_string(proc, &entry.key) {
            if k == key && entry.value.vtype == VT_FLOAT {
                return write_dict_entry_f64(proc, &entry, value);
            }
        }
    }
    Ok(false)
}

fn dict_is_non_empty(proc: &ProcessHandle, dict_priv: u64) -> bool {
    read_dict_entries(proc, dict_priv)
        .map(|entries| !entries.is_empty())
        .unwrap_or(false)
}

fn read_campaign_stock(
    proc: &ProcessHandle,
    eco_view: &InstanceView,
    eco_meta: &ScriptMeta,
    side: i64,
    res_key: &str,
    focus_force: Option<usize>,
) -> Option<f64> {
    let side_idx = usize::try_from(side).ok()?;
    if let Some(pf) = focus_force {
        if let Some(fstock_outer) = eco_view.get_array_priv(eco_meta, "fstock") {
            if let Ok((_, _, f_sides)) = read_array_variants(proc, fstock_outer) {
                if let Some(fs_arr) = f_sides.get(side_idx).and_then(|v| v.as_array_priv()) {
                    if let Ok((_, _, force_vars)) = read_array_variants(proc, fs_arr) {
                        let mut vals = Vec::new();
                        for fv in force_vars {
                            if let Some(d) = fv.as_dict_priv() {
                                if let Some(val) = read_dict_str_f64(proc, d, res_key) {
                                    vals.push(val);
                                }
                            }
                        }
                        if vals.len() >= 2 {
                            return Some(vals[pf.min(vals.len() - 1)]);
                        }
                    }
                }
            }
        }
    }

    let stock_arr = eco_view.get_array_priv(eco_meta, "stock")?;
    let (_, _, sides) = read_array_variants(proc, stock_arr).ok()?;
    let side_dict = sides.get(side_idx)?.as_dict_priv()?;
    read_dict_str_f64(proc, side_dict, res_key)
}

/// Writes a resource stock on `CampaignEconomy`, preserving split-force totals and checking `_offered`.
/// Returns `(updated, has_offered, side_total)`.
fn write_campaign_stock(
    proc: &ProcessHandle,
    eco_view: &InstanceView,
    eco_meta: &ScriptMeta,
    side: i64,
    res_key: &str,
    target: f64,
    focus_force: Option<usize>,
) -> Result<(bool, bool, f64), String> {
    let Ok(side_idx) = usize::try_from(side) else {
        return Ok((false, false, target));
    };
    let Some(stock_arr) = eco_view.get_array_priv(eco_meta, "stock") else {
        return Ok((false, false, target));
    };
    let (_, _, sides) = read_array_variants(proc, stock_arr)?;
    let Some(side_dict) = sides.get(side_idx).and_then(|v| v.as_dict_priv()) else {
        return Ok((false, false, target));
    };
    if read_dict_str_f64(proc, side_dict, res_key).is_none() {
        return Ok((false, false, target));
    }

    let mut updated = false;
    let mut split_dicts: Vec<(u64, f64)> = Vec::new();
    if let Some(fstock_outer) = eco_view.get_array_priv(eco_meta, "fstock") {
        if let Ok((_, _, f_sides)) = read_array_variants(proc, fstock_outer) {
            if let Some(fs_arr) = f_sides.get(side_idx).and_then(|v| v.as_array_priv()) {
                if let Ok((_, _, force_vars)) = read_array_variants(proc, fs_arr) {
                    for fv in force_vars {
                        if let Some(d) = fv.as_dict_priv() {
                            if let Some(cur_val) = read_dict_str_f64(proc, d, res_key) {
                                split_dicts.push((d, cur_val));
                            }
                        }
                    }
                }
            }
        }
    }

    let side_total = if split_dicts.len() >= 2 {
        let cur_vals: Vec<f64> = split_dicts.iter().map(|(_, v)| *v).collect();
        let (new_vals, total) = compute_split_pool_update(&cur_vals, target, focus_force);
        for ((d, cur_v), new_v) in split_dicts.into_iter().zip(new_vals.into_iter()) {
            if (cur_v - new_v).abs() > f64::EPSILON && write_dict_str_f64(proc, d, res_key, new_v)?
            {
                updated = true;
            }
        }
        total
    } else {
        target
    };

    if write_dict_str_f64(proc, side_dict, res_key, side_total)? {
        updated = true;
    }

    let has_offered = eco_view
        .get_array_priv(eco_meta, "_offered")
        .and_then(|arr| read_array_variants(proc, arr).ok())
        .and_then(|(_, _, vars)| vars.get(side_idx).and_then(|v| v.as_dict_priv()))
        .map(|d| dict_is_non_empty(proc, d) && read_dict_str_f64(proc, d, res_key).is_some())
        .unwrap_or(false);

    Ok((updated, has_offered, side_total))
}

#[allow(clippy::too_many_arguments)]
fn sync_supply_net_camp_purses<F>(
    proc: &ProcessHandle,
    view: &InstanceView,
    meta: &ScriptMeta,
    purses_field: &str,
    spent_field: &str,
    side_pred: F,
    target: f64,
    focus_force: Option<usize>,
) -> Result<bool, String>
where
    F: Fn(i64) -> bool,
{
    let mut updated = false;
    if let Some(dict_priv) = view.get_dict_priv(meta, purses_field) {
        if let Ok(entries) = read_dict_entries(proc, dict_priv) {
            for entry in entries {
                let Some(side) = entry.key.as_i64() else {
                    continue;
                };
                if !side_pred(side) {
                    continue;
                }
                let Some(arr) = entry.value.as_array_priv() else {
                    continue;
                };
                let (_, _, vars) = read_array_variants(proc, arr)?;
                let cur_vals: Vec<f64> = vars.iter().filter_map(|v| v.as_f64()).collect();
                if cur_vals.len() >= 2 && cur_vals.len() == vars.len() {
                    let (new_vals, _) = compute_split_pool_update(&cur_vals, target, focus_force);
                    for (idx, val) in new_vals.into_iter().enumerate() {
                        if vars[idx].vtype == VT_FLOAT && write_array_f64(proc, arr, idx, val)? {
                            updated = true;
                        }
                    }
                } else {
                    for idx in 0..vars.len() {
                        if vars[idx].vtype == VT_FLOAT && write_array_f64(proc, arr, idx, target)? {
                            updated = true;
                        }
                    }
                }
            }
        }
    }

    if let Some(spent_dict) = view.get_dict_priv(meta, spent_field) {
        if let Ok(entries) = read_dict_entries(proc, spent_dict) {
            for entry in entries {
                let Some(side) = entry.key.as_i64() else {
                    continue;
                };
                if !side_pred(side) {
                    continue;
                }
                if let Some(inner_dict) = entry.value.as_dict_priv() {
                    if let Ok(inner_entries) = read_dict_entries(proc, inner_dict) {
                        for item in inner_entries {
                            if item.value.vtype == VT_FLOAT {
                                let _ = write_dict_entry_f64(proc, &item, 0.0);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(updated)
}

fn campaign_unit_is_empty(proc: &ProcessHandle, view: &InstanceView, meta: &ScriptMeta) -> bool {
    let men_len = view
        .get_array_priv(meta, "men")
        .map(|a| read_array_len(proc, a))
        .unwrap_or(0);
    let hull_len = view
        .get_array_priv(meta, "hulls")
        .map(|a| read_array_len(proc, a))
        .unwrap_or(0);
    men_len == 0 && hull_len == 0
}

fn heal_campaign_unit_in_place(
    proc: &ProcessHandle,
    view: &mut InstanceView,
    meta: &ScriptMeta,
) -> Result<(), String> {
    let _ = view.set_f64(proc, meta, "hurt", 0.0);
    let _ = view.set_f64(proc, meta, "hull_hurt", 0.0);
    if let Some(hulls_arr) = view.get_array_priv(meta, "hulls") {
        if let Ok((_, _, hull_vars)) = read_array_variants(proc, hulls_arr) {
            for hv in hull_vars {
                if let Some(hdict) = hv.as_dict_priv() {
                    if read_dict_str_f64(proc, hdict, "hp").is_some_and(|hp| hp < 1.0) {
                        let _ = write_dict_str_f64(proc, hdict, "hp", 1.0);
                    }
                }
            }
        }
    }
    Ok(())
}

fn read_array_team_f64(
    proc: &ProcessHandle,
    view: &InstanceView,
    meta: &ScriptMeta,
    field: &str,
    team: i64,
) -> Option<f64> {
    let idx = usize::try_from(team).ok()?;
    let arr = view.get_array_priv(meta, field)?;
    let (_, _, vars) = read_array_variants(proc, arr).ok()?;
    vars.get(idx)?.as_f64()
}

fn set_supply_net_pool<F>(
    proc: &ProcessHandle,
    view: &InstanceView,
    meta: &ScriptMeta,
    array_field: &str,
    dict_field: &str,
    team_pred: F,
    value: f64,
) -> Result<bool, String>
where
    F: Fn(i64) -> bool,
{
    let mut updated = false;
    if let Some(arr) = view.get_array_priv(meta, array_field) {
        let (_, _, vars) = read_array_variants(proc, arr)?;
        for idx in 0..vars.len() {
            if team_pred(idx as i64) && vars[idx].vtype == VT_FLOAT {
                if write_array_f64(proc, arr, idx, value)? {
                    updated = true;
                }
            }
        }
    }
    if let Some(dict_priv) = view.get_dict_priv(meta, dict_field) {
        if let Ok(entries) = read_dict_entries(proc, dict_priv) {
            for entry in entries {
                if let Some(team) = entry.key.as_i64() {
                    if team_pred(team) {
                        if let Some(arr) = entry.value.as_array_priv() {
                            let (_, _, vars) = read_array_variants(proc, arr)?;
                            for idx in 0..vars.len() {
                                if vars[idx].vtype == VT_FLOAT
                                    && write_array_f64(proc, arr, idx, value)?
                                {
                                    updated = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(updated)
}

fn compute_availability(
    anchors: &ResolvedAnchors,
    rt: &GodotRuntime,
    telemetry: &MatchTelemetry,
) -> BTreeMap<CheatId, FeatureAvailability> {
    let mut map = BTreeMap::new();
    if telemetry.multiplayer_blocked {
        for &id in CheatId::ALL {
            map.insert(
                id,
                FeatureAvailability {
                    available: false,
                    reason: "Disabled in multiplayer sessions (offline single-player only)"
                        .to_string(),
                },
            );
        }
        return map;
    }

    let in_match = telemetry.in_match;
    let in_campaign = telemetry.in_campaign;
    let has_supply = rt.has_script(PATH_SUPPLY_NET);
    let has_soldier = rt.has_script(PATH_SOLDIER);
    let has_vehicle = rt.has_script(PATH_VEHICLE);
    let has_facility_or_fob = rt.has_script(PATH_FACILITY) || rt.has_script(PATH_FOB);
    let has_command = rt.has_script(PATH_COMMAND) || rt.has_script(PATH_SCOUT_DRONE);
    let has_construction = rt.has_script(PATH_TRENCH);
    let has_cap =
        rt.has_script(PATH_MEN_CAP) || rt.has_script(PATH_ARMY_CAP) || rt.has_script(PATH_RTS_SETTINGS);
    let has_fog = rt.has_script(PATH_FOG_SHROUD) || rt.has_script(PATH_BLACK_FOG);

    for &id in CheatId::ALL {
        let avail = match id {
            CheatId::GameSpeedOverride => {
                if is_valid_user_ptr(anchors.engine_singleton) {
                    FeatureAvailability {
                        available: true,
                        reason: "Engine::singleton ready".to_string(),
                    }
                } else {
                    FeatureAvailability {
                        available: false,
                        reason: "Waiting for Engine::singleton".to_string(),
                    }
                }
            }
            CheatId::UnlimitedSupplies
            | CheatId::UnlimitedManpower
            | CheatId::FreeDeployment
            | CheatId::FreezeEnemySupplies => {
                if !in_match {
                    FeatureAvailability {
                        available: false,
                        reason: "Waiting for active match".to_string(),
                    }
                } else if !telemetry.has_economy {
                    FeatureAvailability {
                        available: false,
                        reason: "Mode has no supply economy".to_string(),
                    }
                } else {
                    FeatureAvailability {
                        available: true,
                        reason: "Ready".to_string(),
                    }
                }
            }
            CheatId::InstantDeployment => {
                check_script_match(in_match, has_facility_or_fob || in_campaign, "facility.gd / fob.gd")
            }
            CheatId::GodMode | CheatId::UnlimitedAmmo => {
                check_script_match(in_match, has_soldier || has_vehicle || in_campaign, "soldier.gd / vehicle.gd")
            }
            CheatId::UnlimitedGrenadesRockets | CheatId::NoBleedout => {
                check_script_match(in_match, has_soldier, "soldier.gd")
            }
            CheatId::MaxMoraleNoSuppression | CheatId::ForceEnemyMoraleBreak => {
                check_script_match(in_match, has_soldier || in_campaign, "soldier.gd / campaign_unit.gd")
            }
            CheatId::NoTrackModuleDamage => {
                check_script_match(in_match, has_vehicle, "vehicle.gd")
            }
            CheatId::ZeroSupportCooldowns => {
                check_script_match(in_match, has_command, "command.gd / scout_drone.gd")
            }
            CheatId::InstantConstruction => {
                check_script_match(in_match, has_construction || in_campaign, "trench.gd / campaign")
            }
            CheatId::UnlockAllResearch => {
                let has_researched_fn = rt
                    .find_function_ptr(PATH_SUPPLY_NET, "researched")
                    .is_some();
                check_script_match(
                    in_match,
                    has_supply && has_researched_fn,
                    "supply_net.gd::researched",
                )
            }
            CheatId::BypassUnitCap => {
                check_script_match(in_match, has_cap || in_campaign, "army_cap.gd / men_cap.gd")
            }
            CheatId::RevealMapFog => {
                check_script_match(in_match, has_fog || in_campaign, "fog_shroud.gd / black_fog.gd")
            }
            CheatId::UnlimitedCampaignFuel => {
                if !in_match || !in_campaign {
                    FeatureAvailability {
                        available: false,
                        reason: "Requires active Campaign / Front".to_string(),
                    }
                } else if !telemetry.campaign_fuel_enabled {
                    FeatureAvailability {
                        available: false,
                        reason: "Requires Campaign Fuel setting enabled".to_string(),
                    }
                } else {
                    FeatureAvailability {
                        available: true,
                        reason: "Ready".to_string(),
                    }
                }
            }
            CheatId::UnlimitedCampaignAirSorties => {
                if !in_match || !in_campaign {
                    FeatureAvailability {
                        available: false,
                        reason: "Requires active Campaign / Front".to_string(),
                    }
                } else {
                    check_script_match(in_match, rt.has_script(PATH_CAMPAIGN_AIR), "campaign_air.gd")
                }
            }
            CheatId::LockPlayerFrontMorale => {
                if !in_match || !in_campaign {
                    FeatureAvailability {
                        available: false,
                        reason: "Requires active Campaign / Front".to_string(),
                    }
                } else {
                    check_script_match(
                        in_match,
                        rt.has_script(PATH_FRONT_MORALE) || rt.has_script(PATH_CAMPAIGN_WILL),
                        "front_morale.gd / campaign_will.gd",
                    )
                }
            }
        };
        map.insert(id, avail);
    }
    map
}

fn check_script_match(in_match: bool, has_script: bool, script_label: &str) -> FeatureAvailability {
    if !in_match {
        FeatureAvailability {
            available: false,
            reason: "Waiting for active match".to_string(),
        }
    } else if !has_script {
        FeatureAvailability {
            available: false,
            reason: format!("Missing {script_label}"),
        }
    } else {
        FeatureAvailability {
            available: true,
            reason: "Ready".to_string(),
        }
    }
}

/// Scans `trench.gd::_tick_works` bytecode for the `hands <= 0` check inside
/// `if hands <= 0 or works[c].has('halt') or works[c].has('owed'): continue`.
/// Returns `(target_word_index, fallthrough_ip)` so patching `code[target_word_index]`
/// redirects the branch to the next condition (`works[c].has('halt')`) via a single atomic 32-bit write.
pub fn find_trench_hands_patch(code: &[i32]) -> Option<(usize, i32)> {
    const OP_JUMP_IF: i32 = 60;
    const OP_FUSED_LE_CONST: i32 = 195;
    let len = code.len();
    for j in 0..len.saturating_sub(2) {
        if code[j] != OP_JUMP_IF {
            continue;
        }
        let target = code[j + 2];
        if target <= (j as i32) + 2 || (target as usize) >= len {
            continue;
        }
        let start = j.saturating_sub(45);
        // Case 1: Defilade 5-word fused opcode 195: [195, slot, const, target_ip, extra]
        if j >= 5 {
            for i in start..=(j - 5) {
                if code[i] == OP_FUSED_LE_CONST
                    && code[i + 3] == target
                    && (0..100).contains(&code[i + 1])
                    && ((code[i + 2] as u32) >> 24) == 1
                {
                    return Some((i + 3, (i + 5) as i32));
                }
            }
        }
        // Case 2: Standard Godot 3-word OPCODE_JUMP_IF: [60, slot, target_ip]
        if j >= 3 {
            for i in start..=(j - 3) {
                if code[i] == OP_JUMP_IF && code[i + 2] == target {
                    return Some((i + 2, (i + 3) as i32));
                }
            }
        }
    }
    None
}

struct ResearchedCaveLayout {
    buffer: Vec<u8>,
    const_data_offset: usize,
    code_data_offset: usize,
    def_arg_data_offset: usize,
}

fn push_cow_header(buf: &mut Vec<u8>, count: u64) -> usize {
    // Align to 16 bytes
    while buf.len() % 16 != 0 {
        buf.push(0);
    }
    buf.extend_from_slice(&1u64.to_le_bytes()); // CowData refcount (+0x00 / ptr-0x20)
    buf.extend_from_slice(&0u64.to_le_bytes()); // pad (+0x08 / ptr-0x18)
    buf.extend_from_slice(&count.to_le_bytes()); // CowData size (+0x10 / ptr-0x10)
    buf.extend_from_slice(&0u64.to_le_bytes()); // pad (+0x18 / ptr-0x08)
    buf.len()
}

fn build_researched_cave_layout(
    info: &GdScriptFunctionInfo,
    player_team: i64,
) -> Result<ResearchedCaveLayout, String> {
    const OP_JUMP_TO_DEF_ARG: i32 = 62;
    const OP_RETURN: i32 = 64;
    const OP_JUMP_IF_NEQ_INT: i32 = 191;

    if info.arg_count < 1 {
        return Err(format!("Unexpected arg_count={}", info.arg_count));
    }
    if info.stack_size < 4 {
        return Err(format!("Unexpected stack_size={}", info.stack_size));
    }
    if info.code.first().copied() != Some(OP_JUMP_TO_DEF_ARG) || info.default_args.is_empty() {
        return Err("researched() does not start with OPCODE_JUMP_TO_DEF_ARGUMENT".to_string());
    }
    if info.constants_raw.len() % VARIANT_SIZE != 0 {
        return Err("Invalid constants buffer alignment".to_string());
    }

    let orig_const_count = info.constants_raw.len() / VARIANT_SIZE;
    let idx_team = orig_const_count as u32;
    let idx_true = (orig_const_count + 1) as u32;
    let new_const_count = (orig_const_count + 2) as u64;

    let mut new_code = info.code.clone();
    let mut new_def_args = Vec::with_capacity(info.default_args.len());

    let addr_const_team = ((1u32 << 24) | (idx_team & 0x00FF_FFFF)) as i32;
    let addr_const_true = ((1u32 << 24) | (idx_true & 0x00FF_FFFF)) as i32;

    for &orig_target in &info.default_args {
        let block_ip = new_code.len() as i32;
        new_def_args.push(block_ip);
        // Lock-free, read-only 7-word guard:
        // if arg0 (stack slot 3) != player_team -> jump orig_target; else return true
        new_code.extend_from_slice(&[
            OP_JUMP_IF_NEQ_INT, // 191 (5 words)
            3,                  // ADDR_STACK(3) = team
            addr_const_team,    // ADDR_CONST(idx_team) = player_team
            orig_target,        // team != player_team -> original body
            0,                  // unused 5th word of OP 191
            OP_RETURN,          // 64 (2 words)
            addr_const_true,    // ADDR_CONST(idx_true) = true
        ]);
    }

    let mut buf = Vec::with_capacity(
        128 + new_const_count as usize * VARIANT_SIZE + new_code.len() * 4 + new_def_args.len() * 4,
    );

    let const_data_offset = push_cow_header(&mut buf, new_const_count);
    buf.extend_from_slice(&info.constants_raw);
    // Append Variant(VT_INT, player_team)
    buf.extend_from_slice(&VT_INT.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&(player_team as u64).to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes());
    // Append Variant(VT_BOOL, true)
    buf.extend_from_slice(&VT_BOOL.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&1u64.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes());

    let code_data_offset = push_cow_header(&mut buf, new_code.len() as u64);
    for w in &new_code {
        buf.extend_from_slice(&w.to_le_bytes());
    }

    let def_arg_data_offset = push_cow_header(&mut buf, new_def_args.len() as u64);
    for d in &new_def_args {
        buf.extend_from_slice(&d.to_le_bytes());
    }

    Ok(ResearchedCaveLayout {
        buffer: buf,
        const_data_offset,
        code_data_offset,
        def_arg_data_offset,
    })
}

fn install_researched_cave_hook(
    proc: &ProcessHandle,
    info: &GdScriptFunctionInfo,
    player_team: i64,
) -> Result<FunctionCaveHook, String> {
    let layout = build_researched_cave_layout(info, player_team)?;
    let cave_base = proc.alloc_rw(layout.buffer.len().max(64))?;
    if let Err(e) = proc.write_bytes(cave_base, &layout.buffer) {
        let _ = proc.virtual_free(cave_base);
        return Err(e);
    }

    let new_const_ptr = cave_base + layout.const_data_offset as u64;
    let new_code_ptr = cave_base + layout.code_data_offset as u64;
    let new_def_arg_ptr = cave_base + layout.def_arg_data_offset as u64;

    if let Err(e) = proc
        .write_val(info.fn_ptr + OFF_GDFN_CONSTANTS_PTR, &new_const_ptr)
        .and_then(|_| proc.write_val(info.fn_ptr + OFF_GDFN_CODE_PTR, &new_code_ptr))
        .and_then(|_| proc.write_val(info.fn_ptr + OFF_GDFN_DEFAULT_ARG_PTR, &new_def_arg_ptr))
        .and_then(|_| {
            if is_valid_user_ptr(info.aot_fn_ptr) {
                proc.write_val(info.fn_ptr + OFF_GDFN_AOT_FN_PTR, &0u64)
            } else {
                Ok(())
            }
        })
    {
        if is_valid_user_ptr(info.aot_fn_ptr) {
            let _ = proc.write_val(info.fn_ptr + OFF_GDFN_AOT_FN_PTR, &info.aot_fn_ptr);
        }
        let _ = proc.write_val(
            info.fn_ptr + OFF_GDFN_DEFAULT_ARG_PTR,
            &info.default_arg_ptr,
        );
        let _ = proc.write_val(info.fn_ptr + OFF_GDFN_CODE_PTR, &info.code_ptr);
        let _ = proc.write_val(info.fn_ptr + OFF_GDFN_CONSTANTS_PTR, &info.constants_ptr);
        let _ = proc.virtual_free(cave_base);
        return Err(e);
    }

    Ok(FunctionCaveHook {
        fn_ptr: info.fn_ptr,
        orig_code_ptr: info.code_ptr,
        orig_default_arg_ptr: info.default_arg_ptr,
        orig_constants_ptr: info.constants_ptr,
        orig_aot_fn_ptr: info.aot_fn_ptr,
        cave_base,
        player_team,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_trench_hands_jump_in_or_chain() {
        // Standard 3-word JUMP_IF sequence
        let code_std = vec![
            0, 1, 2, 3, // prelude
            60, 10, 20, // index 4: first JUMP_IF -> 20
            15, 1, 2, 3, 4, // has('halt')
            60, 11, 20, // index 12: second JUMP_IF -> 20
            61, 12, 22, // third condition
            59, 2,  // continue jump at 18
            59, 2,  // target 20: continue jump
            64, 0,  // return
        ];
        assert_eq!(find_trench_hands_patch(&code_std), Some((6, 7)));

        // Defilade 5-word fused OP 195 sequence (matches live _tick_works)
        let code_fused = vec![
            0, 1, 2, 3, // prelude
            195, 10, 0x0100_0002, 22, 6, // index 4..8: 5-word fused JUMP_IF_LE_CONST -> 22
            11, 1, 2, 3, 4, 5, 6, // index 9..15: has('halt')
            60, 21, 22, // index 16..18: JUMP_IF -> 22
            61, 26, 24, // JUMP_IF_NOT -> 24
            59, 2,  // target 22: continue
            64, 0,  // return
        ];
        assert_eq!(find_trench_hands_patch(&code_fused), Some((7, 9)));
    }

    #[test]
    fn builds_researched_cave_with_cow_headers_and_player_filter() {
        let info = GdScriptFunctionInfo {
            fn_ptr: 0x12340000,
            arg_count: 2,
            stack_size: 8,
            code_ptr: 0x20000000,
            code: vec![62, 10, 1, 64, 1],
            default_arg_ptr: 0x30000000,
            default_args: vec![1, 3],
            constants_ptr: 0x40000000,
            constants_raw: vec![0u8; VARIANT_SIZE * 2],
            aot_fn_ptr: 0,
        };
        let layout = build_researched_cave_layout(&info, 0).expect("layout");
        // Verify CowData headers before consts (count=4), code (len=5 + 2*7=19), def_args (len=2)
        let rc_const = u64::from_le_bytes(
            layout.buffer[layout.const_data_offset - 0x20..layout.const_data_offset - 0x18]
                .try_into()
                .unwrap(),
        );
        let cnt_const = u64::from_le_bytes(
            layout.buffer[layout.const_data_offset - 0x10..layout.const_data_offset - 0x08]
                .try_into()
                .unwrap(),
        );
        assert_eq!(rc_const, 1);
        assert_eq!(cnt_const, 4);

        let cnt_code = u64::from_le_bytes(
            layout.buffer[layout.code_data_offset - 0x10..layout.code_data_offset - 0x08]
                .try_into()
                .unwrap(),
        );
        assert_eq!(cnt_code, 19);

        let def0 = i32::from_le_bytes(
            layout.buffer[layout.def_arg_data_offset..layout.def_arg_data_offset + 4]
                .try_into()
                .unwrap(),
        );
        let def1 = i32::from_le_bytes(
            layout.buffer[layout.def_arg_data_offset + 4..layout.def_arg_data_offset + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(def0, 5);
        assert_eq!(def1, 12);
    }

    #[test]
    fn computes_split_campaign_pool_without_inflating_allies() {
        assert_eq!(compute_split_pool_update(&[2000.0], 5000.0, Some(0)), (vec![], 5000.0));
        assert_eq!(
            compute_split_pool_update(&[1200.0, 800.0, 900.0], 5000.0, Some(1)),
            (vec![1200.0, 5000.0, 900.0], 7100.0)
        );
        assert_eq!(
            compute_split_pool_update(&[1200.0, 800.0], 5000.0, Some(5)),
            (vec![1200.0, 5000.0], 6200.0)
        );
        assert_eq!(
            compute_split_pool_update(&[1200.0, 800.0], 0.0, None),
            (vec![0.0, 0.0], 0.0)
        );
    }

    #[test]
    fn maps_match_config_modes_to_labels() {
        assert_eq!(mode_label_for_config(Some(4), false, false, 0, false, -1), "SKIRMISH RTS");
        assert_eq!(mode_label_for_config(Some(4), true, false, 0, false, -1), "TUTORIAL");
        assert_eq!(mode_label_for_config(Some(10), false, false, 0, true, -1), "CAMPAIGN");
        assert_eq!(mode_label_for_config(Some(10), false, false, 0, true, 3), "CAMPAIGN BATTLE");
        assert_eq!(mode_label_for_config(Some(10), false, true, 0, true, 0), "FRONT DEFEND");
        assert_eq!(mode_label_for_config(Some(12), false, false, 0, false, -1), "SEARCH & DESTROY");
        assert_eq!(mode_label_for_config(Some(12), false, false, 1, false, -1), "DEFEND");
        assert_eq!(mode_label_for_config(Some(9), false, false, 0, false, -1), "SURVIVAL");
        assert_eq!(mode_label_for_config(Some(11), false, false, 0, false, -1), "BATTLE ROYALE");
        assert_eq!(mode_label_for_config(Some(1), false, false, 0, false, -1), "CONQUEST");
    }

    #[test]
    fn classifies_solo_split_and_multiplayer_sessions() {
        assert_eq!(
            classify_session_flags(0, false, -1, false, -1, false, false, false, 0),
            SplitSessionKind::StandaloneOffline
        );
        assert_eq!(
            classify_session_flags(0, false, 53396, false, -1, false, false, false, 0),
            SplitSessionKind::SoloSplitWindowLoading { child_pid: 53396 }
        );
        assert_eq!(
            classify_session_flags(2, false, 53396, true, -1, false, false, false, 0),
            SplitSessionKind::SoloSplitWindow { child_pid: 53396 }
        );
        assert_eq!(
            classify_session_flags(1, true, -1, false, 45040, false, false, false, 1),
            SplitSessionKind::SoloSplitSimHost {
                window_pid: Some(45040)
            }
        );
        // Direct MP (client / host)
        assert_eq!(
            classify_session_flags(2, false, -1, false, -1, false, false, false, 0),
            SplitSessionKind::Multiplayer
        );
        assert_eq!(
            classify_session_flags(1, false, -1, false, -1, false, false, false, 1),
            SplitSessionKind::Multiplayer
        );
        // MpSplit window & child variants
        assert_eq!(
            classify_session_flags(2, false, 53396, true, -1, false, false, true, 0),
            SplitSessionKind::Multiplayer
        );
        assert_eq!(
            classify_session_flags(1, true, -1, false, 45040, false, true, false, 1),
            SplitSessionKind::Multiplayer
        );
        assert_eq!(
            classify_session_flags(1, true, -1, false, 45040, true, false, false, 1),
            SplitSessionKind::Multiplayer
        );
        assert_eq!(
            classify_session_flags(1, true, -1, false, 45040, false, false, false, 2),
            SplitSessionKind::Multiplayer
        );
    }
}
