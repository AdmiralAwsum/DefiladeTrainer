use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, Vec2};

use crate::shared::{
    CheatCategory, CheatId, FeatureAvailability, OneShotAction, TrainerCommand, TrainerSnapshot,
};
use crate::ui::hotkeys::{HotkeyManager, HotkeyTarget};

const BG_WINDOW: Color32 = Color32::from_rgb(15, 19, 24);
const BG_CARD: Color32 = Color32::from_rgb(22, 28, 36);
const BG_ELEVATED: Color32 = Color32::from_rgb(30, 38, 49);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 55, 70);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(230, 237, 243);
const TEXT_MUTED: Color32 = Color32::from_rgb(139, 148, 158);
const ACCENT_GREEN: Color32 = Color32::from_rgb(63, 185, 80);
const ACCENT_GREEN_DIM: Color32 = Color32::from_rgb(30, 74, 43);
const ACCENT_AMBER: Color32 = Color32::from_rgb(227, 179, 65);
const ACCENT_AMBER_DIM: Color32 = Color32::from_rgb(77, 59, 21);
const ACCENT_RED: Color32 = Color32::from_rgb(248, 81, 73);
const ACCENT_RED_FILL: Color32 = Color32::from_rgb(142, 34, 32);
const ACCENT_CYAN: Color32 = Color32::from_rgb(88, 166, 255);

/// Main egui/eframe GUI application for the Defilade trainer.
pub struct TrainerApp {
    snapshot: Arc<Mutex<TrainerSnapshot>>,
    cmd_tx: Sender<TrainerCommand>,
    hotkeys: HotkeyManager,
    theme_applied: bool,

    // Numeric input buffers
    player_tickets_input: String,
    enemy_tickets_input: String,
    player_supplies_input: String,
    player_manpower_input: String,
    unlimited_supply_target_input: String,
    speed_slider: f64,

    // Transient UI feedback
    ui_feedback: Option<(String, Color32, Instant)>,
}

impl TrainerApp {
    /// Creates a new `TrainerApp` wired to the shared snapshot and command channel.
    pub fn new(snapshot: Arc<Mutex<TrainerSnapshot>>, cmd_tx: Sender<TrainerCommand>) -> Self {
        Self {
            snapshot,
            cmd_tx,
            hotkeys: HotkeyManager::new(),
            theme_applied: false,
            player_tickets_input: "250".to_string(),
            enemy_tickets_input: "150".to_string(),
            player_supplies_input: "5000".to_string(),
            player_manpower_input: "50".to_string(),
            unlimited_supply_target_input: "5000".to_string(),
            speed_slider: 1.0,
            ui_feedback: None,
        }
    }

    fn apply_dark_tactical_theme(&mut self, ctx: &egui::Context) {
        if self.theme_applied {
            return;
        }
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_WINDOW;
        visuals.window_fill = BG_CARD;
        visuals.extreme_bg_color = Color32::from_rgb(11, 14, 18);
        visuals.faint_bg_color = BG_ELEVATED;
        visuals.widgets.noninteractive.bg_fill = BG_CARD;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        visuals.widgets.inactive.bg_fill = BG_ELEVATED;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(41, 52, 67);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
        visuals.widgets.active.bg_fill = Color32::from_rgb(48, 62, 80);
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_GREEN);
        visuals.selection.bg_fill = Color32::from_rgb(31, 79, 128);
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
        visuals.widgets.noninteractive.rounding = Rounding::same(6.0);
        visuals.widgets.inactive.rounding = Rounding::same(5.0);
        visuals.widgets.hovered.rounding = Rounding::same(5.0);
        visuals.widgets.active.rounding = Rounding::same(5.0);
        ctx.set_visuals(visuals);
        self.theme_applied = true;
    }

    fn send_cmd(&self, cmd: TrainerCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    fn set_feedback(&mut self, msg: impl Into<String>, color: Color32) {
        self.ui_feedback = Some((msg.into(), color, Instant::now()));
    }

    fn process_hotkeys(&mut self, ctx: &egui::Context, snap: &TrainerSnapshot) {
        if self.hotkeys.capturing_target.is_some() {
            if let Some(result) = self.hotkeys.poll_capture() {
                match result {
                    Some(vk) => self.set_feedback(
                        format!("Bound hotkey [{}]", HotkeyManager::vk_name(vk)),
                        ACCENT_GREEN,
                    ),
                    None => self.set_feedback("Hotkey cleared", ACCENT_AMBER),
                }
            }
            return;
        }

        if ctx.wants_keyboard_input() {
            return;
        }

        for target in self.hotkeys.poll_triggered() {
            match target {
                HotkeyTarget::MasterUnhook => {
                    self.send_cmd(TrainerCommand::DisableAllAndRestore);
                    self.speed_slider = 1.0;
                    self.set_feedback("Master Unhook triggered — all cheats restored", ACCENT_RED);
                }
                HotkeyTarget::Cheat(id) => {
                    let avail = snap
                        .availability
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| unavailable_default());
                    if avail.available {
                        let currently_on = snap.enabled.get(&id).copied().unwrap_or(false);
                        let next = !currently_on;
                        self.send_cmd(TrainerCommand::SetCheatEnabled(id, next));
                        let state_str = if next { "ON" } else { "OFF" };
                        self.set_feedback(
                            format!("{}: {state_str}", id.label()),
                            if next { ACCENT_GREEN } else { ACCENT_AMBER },
                        );
                    } else {
                        self.set_feedback(
                            format!("{} unavailable: {}", id.label(), avail.reason),
                            ACCENT_AMBER,
                        );
                    }
                }
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, snap: &TrainerSnapshot) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("DEFILADE SINGLE-PLAYER TRAINER")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    badge(ui, "OFFLINE SINGLE-PLAYER", ACCENT_CYAN, Color32::from_rgb(20, 44, 70));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.render_hotkey_pill(ui, HotkeyTarget::MasterUnhook);

                        let unhook_label = format!(
                            "Disable All / Safe Unhook {}",
                            HotkeyManager::format_pill(self.hotkeys.master_unhook_vk)
                        );
                        let unhook_btn = egui::Button::new(
                            RichText::new(unhook_label).strong().color(Color32::WHITE),
                        )
                        .fill(ACCENT_RED_FILL)
                        .stroke(Stroke::new(1.0_f32, ACCENT_RED))
                        .rounding(Rounding::same(5.0));

                        if ui
                            .add(unhook_btn)
                            .on_hover_text("Immediately disables all active cheats and restores original game memory")
                            .clicked()
                        {
                            self.send_cmd(TrainerCommand::DisableAllAndRestore);
                            self.speed_slider = 1.0;
                            self.set_feedback("Disabled all cheats & restored memory", ACCENT_RED);
                        }
                    });
                });

                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    if snap.attached {
                        let pid_txt = if snap.is_solo_split {
                            match (snap.pid, snap.ui_pid) {
                                (Some(sp), Some(up)) => format!("ATTACHED (SIM {sp} | UI {up})"),
                                (Some(sp), None) => format!("ATTACHED (PID {sp})"),
                                _ => "ATTACHED".to_string(),
                            }
                        } else {
                            snap.pid
                                .map(|p| format!("ATTACHED (PID {p})"))
                                .unwrap_or_else(|| "ATTACHED".to_string())
                        };
                        badge(ui, &pid_txt, ACCENT_GREEN, ACCENT_GREEN_DIM);
                    } else {
                        badge(ui, "WAITING FOR DEFILADE.EXE", ACCENT_AMBER, ACCENT_AMBER_DIM);
                    }

                    if snap.telemetry.multiplayer_blocked {
                        badge(
                            ui,
                            "MULTIPLAYER — DISABLED",
                            ACCENT_RED,
                            Color32::from_rgb(66, 22, 24),
                        );
                    } else if snap.telemetry.solo_split_loading {
                        badge(ui, "LOADING BATTLE...", ACCENT_AMBER, ACCENT_AMBER_DIM);
                    } else if snap.telemetry.in_match {
                        let mode = if snap.telemetry.mode_label.is_empty() {
                            "IN MATCH"
                        } else {
                            &snap.telemetry.mode_label
                        };
                        let match_txt = format!("{mode} — TEAM {}", snap.telemetry.player_team);
                        badge(ui, &match_txt, ACCENT_GREEN, ACCENT_GREEN_DIM);
                    } else {
                        badge(ui, "MENU / NO ACTIVE MATCH", ACCENT_AMBER, ACCENT_AMBER_DIM);
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&snap.status_message)
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                });

                if let Some(err) = &snap.last_error {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(66, 22, 24))
                        .stroke(Stroke::new(1.0_f32, ACCENT_RED))
                        .rounding(Rounding::same(4.0))
                        .inner_margin(Margin::symmetric(8.0, 4.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("Error: {err}"))
                                    .size(12.0)
                                    .color(Color32::from_rgb(255, 180, 176)),
                            );
                        });
                }

                if let Some((msg, color, since)) = &self.ui_feedback {
                    if since.elapsed() < Duration::from_secs(4) {
                        ui.add_space(4.0);
                        ui.label(RichText::new(msg).size(12.0).color(*color));
                    }
                }
            });
    }

    fn render_telemetry_strip(&self, ui: &mut egui::Ui, snap: &TrainerSnapshot) {
        let t = &snap.telemetry;
        card_frame().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;

                if t.has_conquest || !t.in_campaign {
                    let p_tickets = fmt_opt_num(t.player_tickets);
                    let e_tickets = fmt_opt_num(t.enemy_tickets);
                    telemetry_item(ui, "TICKETS", &format!("{p_tickets} vs {e_tickets}"), ACCENT_CYAN);
                }

                if t.player_front_morale.is_some() || t.enemy_front_morale.is_some() {
                    telemetry_item(
                        ui,
                        "FRONT MORALE",
                        &format!(
                            "{} vs {}",
                            fmt_opt_num(t.player_front_morale),
                            fmt_opt_num(t.enemy_front_morale)
                        ),
                        ACCENT_CYAN,
                    );
                }

                let p_sup = fmt_opt_num(t.player_supplies);
                let e_sup = fmt_opt_num(t.enemy_supplies);
                telemetry_item(ui, "SUPPLIES", &format!("{p_sup} (Enemy {e_sup})"), ACCENT_GREEN);

                let p_mp = fmt_opt_num(t.player_manpower);
                telemetry_item(ui, "MANPOWER", &p_mp, ACCENT_GREEN);

                if t.player_campaign_fuel.is_some() {
                    telemetry_item(
                        ui,
                        "FUEL",
                        &format!("{} L", fmt_opt_num(t.player_campaign_fuel)),
                        ACCENT_AMBER,
                    );
                }

                if t.campaign_air_sorties.is_some() {
                    telemetry_item(
                        ui,
                        "SORTIES",
                        &fmt_opt_num(t.campaign_air_sorties),
                        ACCENT_CYAN,
                    );
                }

                if let Some(w) = t.wave {
                    telemetry_item(ui, "WAVE", &w.to_string(), ACCENT_AMBER);
                }

                let spd = t
                    .current_time_scale
                    .map(|v| format!("{v:.2}x"))
                    .unwrap_or_else(|| "--".to_string());
                telemetry_item(ui, "SPEED", &spd, ACCENT_AMBER);

                telemetry_item(
                    ui,
                    "SOLDIERS",
                    &format!("P {} / E {}", t.player_soldiers, t.enemy_soldiers),
                    TEXT_PRIMARY,
                );
                telemetry_item(
                    ui,
                    "VEHICLES",
                    &format!("P {} / E {}", t.player_vehicles, t.enemy_vehicles),
                    TEXT_PRIMARY,
                );
                telemetry_item(
                    ui,
                    "BASE",
                    &format!("FOB {} | Fac {}", t.player_fobs, t.player_facilities),
                    TEXT_PRIMARY,
                );

                let (cap_str, cap_col) = if t.army_cap_disabled == Some(true) {
                    ("BYPASS".to_string(), ACCENT_GREEN)
                } else {
                    match t.men_cap_limit {
                        Some(0) => ("NONE".to_string(), TEXT_MUTED),
                        Some(c) => (c.to_string(), TEXT_PRIMARY),
                        None => ("--".to_string(), TEXT_PRIMARY),
                    }
                };
                telemetry_item(ui, "POP CAP", &cap_str, cap_col);

                if let Some(free) = t.free_strikes_active {
                    telemetry_item(
                        ui,
                        "FREE STRIKES",
                        if free { "YES" } else { "NO" },
                        if free { ACCENT_GREEN } else { TEXT_MUTED },
                    );
                }

                if let Some(res_open) = t.research_unlocked {
                    telemetry_item(
                        ui,
                        "RESEARCH",
                        if res_open { "OPEN" } else { "LOCKED" },
                        if res_open { ACCENT_GREEN } else { ACCENT_AMBER },
                    );
                }
            });
        });
    }

    fn render_numeric_and_quick_actions(&mut self, ui: &mut egui::Ui, snap: &TrainerSnapshot) {
        let in_match = snap.attached && snap.telemetry.in_match && !snap.telemetry.multiplayer_blocked;
        let can_tickets = in_match && snap.telemetry.has_conquest;
        let tickets_reason = if !in_match {
            "Requires active match"
        } else {
            "Requires Conquest mode"
        };
        let can_eco = in_match && snap.telemetry.has_economy;
        let eco_reason = if !in_match {
            "Requires active match"
        } else {
            "Mode has no supply economy"
        };

        card_frame().show(ui, |ui| {
            ui.label(
                RichText::new("RESOURCE SETTERS & QUICK ACTIONS")
                    .size(13.0)
                    .strong()
                    .color(ACCENT_CYAN),
            );
            ui.add_space(6.0);

            egui::Grid::new("numeric_setters_grid")
                .num_columns(6)
                .spacing([10.0, 8.0])
                .show(ui, |ui| {
                    let mut p_tkt_cmd = None;
                    Self::numeric_setter_cell(
                        ui,
                        "Player Tickets",
                        &mut self.player_tickets_input,
                        can_tickets,
                        tickets_reason,
                        |v| p_tkt_cmd = Some(TrainerCommand::SetPlayerTickets(v)),
                    );

                    let mut e_tkt_cmd = None;
                    Self::numeric_setter_cell(
                        ui,
                        "Enemy Tickets",
                        &mut self.enemy_tickets_input,
                        can_tickets,
                        tickets_reason,
                        |v| e_tkt_cmd = Some(TrainerCommand::SetEnemyTickets(v)),
                    );
                    ui.end_row();

                    let mut p_sup_cmd = None;
                    Self::numeric_setter_cell(
                        ui,
                        "Player Supplies",
                        &mut self.player_supplies_input,
                        can_eco,
                        eco_reason,
                        |v| p_sup_cmd = Some(TrainerCommand::SetPlayerSupplies(v)),
                    );

                    let mut p_mp_cmd = None;
                    Self::numeric_setter_cell(
                        ui,
                        "Player Manpower",
                        &mut self.player_manpower_input,
                        can_eco,
                        eco_reason,
                        |v| p_mp_cmd = Some(TrainerCommand::SetPlayerManpower(v)),
                    );
                    ui.end_row();

                    let mut lock_sup_cmd = None;
                    Self::numeric_setter_cell(
                        ui,
                        "Unlimited Supply Target",
                        &mut self.unlimited_supply_target_input,
                        true,
                        "",
                        |v| lock_sup_cmd = Some(TrainerCommand::SetUnlimitedSupplyTarget(v)),
                    );

                    ui.label("");
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let heal_btn = egui::Button::new(
                            RichText::new("Heal & Repair All Player Units")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(31, 95, 53))
                        .stroke(Stroke::new(1.0_f32, ACCENT_GREEN))
                        .rounding(Rounding::same(5.0));

                        let resp = ui
                            .add_enabled(in_match, heal_btn)
                            .on_disabled_hover_text("Attach to Defilade.exe and enter a match first")
                            .on_hover_text("Instantly heals all player infantry and repairs all player vehicles");
                        if resp.clicked() {
                            self.send_cmd(TrainerCommand::TriggerOneShot(
                                OneShotAction::HealAllPlayerUnits,
                            ));
                            self.set_feedback("Triggered Heal & Repair All Player Units", ACCENT_GREEN);
                        }
                    });
                    ui.end_row();

                    for cmd in [p_tkt_cmd, e_tkt_cmd, p_sup_cmd, p_mp_cmd, lock_sup_cmd]
                        .into_iter()
                        .flatten()
                    {
                        self.send_cmd(cmd);
                        self.set_feedback("Applied value to game", ACCENT_GREEN);
                    }
                });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            self.render_game_speed_controls(ui, snap);
        });
    }

    fn numeric_setter_cell(
        ui: &mut egui::Ui,
        label: &str,
        buf: &mut String,
        enabled: bool,
        disabled_reason: &str,
        mut on_apply: impl FnMut(f64),
    ) {
        ui.label(RichText::new(label).color(TEXT_PRIMARY));
        let parsed = buf.trim().parse::<f64>().ok().filter(|v| v.is_finite());
        let edit = egui::TextEdit::singleline(buf).desired_width(80.0);
        let edit_resp = ui.add(edit);
        if parsed.is_none() {
            ui.painter().rect_stroke(
                edit_resp.rect,
                Rounding::same(4.0),
                Stroke::new(1.0_f32, ACCENT_RED),
            );
        }

        let can_apply = enabled && parsed.is_some();
        let reason = if !enabled {
            disabled_reason
        } else {
            "Enter a valid finite number"
        };

        let btn_resp = ui
            .add_enabled(can_apply, egui::Button::new("Apply"))
            .on_disabled_hover_text(reason);
        if btn_resp.clicked() {
            if let Some(val) = parsed {
                on_apply(val);
            }
        }
    }

    fn render_game_speed_controls(&mut self, ui: &mut egui::Ui, snap: &TrainerSnapshot) {
        let speed_avail = snap
            .availability
            .get(&CheatId::GameSpeedOverride)
            .cloned()
            .unwrap_or_else(unavailable_default);
        let mut speed_enabled = snap
            .enabled
            .get(&CheatId::GameSpeedOverride)
            .copied()
            .unwrap_or(false);

        ui.horizontal_wrapped(|ui| {
            let toggle_resp = ui
                .add_enabled(speed_avail.available, ToggleSwitch(&mut speed_enabled))
                .on_disabled_hover_text(&speed_avail.reason)
                .on_hover_text("Enable or disable Game Speed Override");
            if toggle_resp.changed() {
                self.send_cmd(TrainerCommand::SetCheatEnabled(
                    CheatId::GameSpeedOverride,
                    speed_enabled,
                ));
            }

            ui.label(
                RichText::new("Game Speed Multiplier")
                    .strong()
                    .color(if speed_avail.available {
                        TEXT_PRIMARY
                    } else {
                        TEXT_MUTED
                    }),
            );

            let slider_resp = ui.add(
                egui::Slider::new(&mut self.speed_slider, 0.25..=5.0)
                    .step_by(0.05)
                    .fixed_decimals(2)
                    .suffix("x"),
            );
            if slider_resp.changed() {
                self.send_cmd(TrainerCommand::SetGameSpeed(self.speed_slider));
            }

            for (preset, label) in [
                (0.5_f64, "0.5x"),
                (1.0_f64, "1.0x"),
                (2.0_f64, "2.0x"),
                (3.0_f64, "3.0x"),
                (5.0_f64, "5.0x"),
            ] {
                let selected = (self.speed_slider - preset).abs() < 0.01;
                let btn = egui::Button::new(label).fill(if selected {
                    Color32::from_rgb(38, 79, 120)
                } else {
                    BG_ELEVATED
                });
                if ui.add(btn).clicked() {
                    self.speed_slider = preset;
                    self.send_cmd(TrainerCommand::SetGameSpeed(preset));
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.render_hotkey_pill(ui, HotkeyTarget::Cheat(CheatId::GameSpeedOverride));
            });
        });
    }

    fn render_category_cards(&mut self, ui: &mut egui::Ui, snap: &TrainerSnapshot) {
        for &category in CheatCategory::ALL {
            let cheats: Vec<CheatId> = CheatId::ALL
                .iter()
                .copied()
                .filter(|c| c.category() == category)
                .collect();

            let active_count = cheats
                .iter()
                .filter(|c| snap.enabled.get(c).copied().unwrap_or(false))
                .count();

            card_frame().show(ui, |ui| {
                let header_text = format!("{}  ({active_count}/{})", category.title(), cheats.len());
                egui::CollapsingHeader::new(
                    RichText::new(header_text).size(14.0).strong().color(TEXT_PRIMARY),
                )
                .id_salt(category.title())
                .default_open(true)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    for (idx, cheat) in cheats.into_iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(3.0);
                        }
                        self.render_cheat_row(ui, snap, cheat);
                    }
                });
            });
            ui.add_space(8.0);
        }
    }

    fn render_cheat_row(&mut self, ui: &mut egui::Ui, snap: &TrainerSnapshot, cheat: CheatId) {
        let mut enabled = snap.enabled.get(&cheat).copied().unwrap_or(false);
        let avail = snap
            .availability
            .get(&cheat)
            .cloned()
            .unwrap_or_else(unavailable_default);

        let hover_text = if avail.available {
            match cheat {
                CheatId::InstantConstruction => "Instantly finishes player FOBs, Barracks, Factories, Research Labs, Bunkers, Trenches & Campaign FOBs/airstrips with zero builders required".to_string(),
                CheatId::UnlockAllResearch => "Unlocks all research-gated buildings, units & radar feed strictly for the player (no Research Lab needed)".to_string(),
                CheatId::BypassUnitCap => "Disables Army Cap & Soldier Pop Cap across Skirmish RTS and Campaign / Front modes".to_string(),
                CheatId::NoTrackModuleDamage => "Prevents track/tyre/engine damage, ERA expenditure, and vehicle fuel-dry stalls on player vehicles".to_string(),
                CheatId::UnlimitedCampaignFuel => "Keeps player strategic fuel reserve and vehicle tanks full when Campaign Fuel is enabled".to_string(),
                CheatId::UnlimitedCampaignAirSorties => "Keeps player airfields and airstrips topped up to full sortie capacity in Campaign / Front".to_string(),
                CheatId::LockPlayerFrontMorale => "Locks player Front Morale (100%) and War Will (1.0) in Campaign / Front without forcing an instant end".to_string(),
                _ => format!("Toggle {}", cheat.label()),
            }
        } else {
            avail.reason.clone()
        };

        ui.horizontal(|ui| {
            let resp = ui
                .add_enabled(avail.available, ToggleSwitch(&mut enabled))
                .on_disabled_hover_text(&avail.reason)
                .on_hover_text(&hover_text);

            if resp.changed() {
                self.send_cmd(TrainerCommand::SetCheatEnabled(cheat, enabled));
            }

            let label_color = if !avail.available {
                TEXT_MUTED
            } else if enabled {
                ACCENT_GREEN
            } else {
                TEXT_PRIMARY
            };

            let label_resp = ui.label(RichText::new(cheat.label()).color(label_color));
            if avail.available {
                label_resp.on_hover_text(&hover_text);
            } else {
                label_resp.on_hover_text(format!("Unavailable: {}", avail.reason));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.render_hotkey_pill(ui, HotkeyTarget::Cheat(cheat));
            });
        });
    }

    fn render_hotkey_pill(&mut self, ui: &mut egui::Ui, target: HotkeyTarget) {
        let is_capturing = self.hotkeys.capturing_target == Some(target);
        let (text, fill, stroke, text_color) = if is_capturing {
            (
                "[Press Key / Esc]".to_string(),
                ACCENT_AMBER_DIM,
                Stroke::new(1.0_f32, ACCENT_AMBER),
                ACCENT_AMBER,
            )
        } else {
            let vk = self.hotkeys.get_vk(target);
            let pill = HotkeyManager::format_pill(vk);
            let color = if vk.is_some() { ACCENT_CYAN } else { TEXT_MUTED };
            (pill, BG_ELEVATED, Stroke::new(1.0_f32, BORDER_SUBTLE), color)
        };

        let btn = egui::Button::new(RichText::new(text).monospace().size(11.5).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .rounding(Rounding::same(4.0))
            .min_size(Vec2::new(46.0, 20.0));

        let tip = if is_capturing {
            "Press any key to assign hotkey, or Esc to clear"
        } else {
            "Click to rebind hotkey (Esc clears)"
        };

        if ui.add(btn).on_hover_text(tip).clicked() {
            if is_capturing {
                self.hotkeys.cancel_capture();
            } else {
                self.hotkeys.start_capture(target);
            }
        }
    }

    fn render_diagnostics_panel(&self, ui: &mut egui::Ui, snap: &TrainerSnapshot) {
        card_frame().show(ui, |ui| {
            egui::CollapsingHeader::new(
                RichText::new("Diagnostics & AOB Status")
                    .size(14.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            )
            .default_open(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    ui.label(
                        RichText::new(format!("Process: {}", snap.process_name))
                            .monospace()
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!("Module Base: 0x{:X}", snap.module_base))
                            .monospace()
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!("Module Size: 0x{:X} ({} B)", snap.module_size, snap.module_size))
                            .monospace()
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    if snap.is_solo_split {
                        if let Some(up) = snap.ui_pid {
                            ui.label(
                                RichText::new(format!("UI PID: {up} (SoloSplit)"))
                                    .monospace()
                                    .size(12.0)
                                    .color(ACCENT_CYAN),
                            );
                        }
                    }
                });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Status: {}", snap.status_message))
                        .size(12.0)
                        .color(TEXT_PRIMARY),
                );
                if let Some(err) = &snap.last_error {
                    ui.label(
                        RichText::new(format!("Last Error: {err}"))
                            .size(12.0)
                            .color(ACCENT_RED),
                    );
                }

                ui.add_space(8.0);
                if snap.aob_anchors.is_empty() {
                    ui.label(RichText::new("No AOB anchors scanned yet.").color(TEXT_MUTED));
                } else {
                    egui::Grid::new("aob_status_table")
                        .striped(true)
                        .num_columns(5)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            for hdr in ["Anchor", "Status", "Matches", "RVA", "Detail"] {
                                ui.label(RichText::new(hdr).strong().size(12.0).color(ACCENT_CYAN));
                            }
                            ui.end_row();

                            for anchor in &snap.aob_anchors {
                                ui.label(RichText::new(&anchor.name).monospace().size(12.0));
                                if anchor.matched {
                                    ui.label(
                                        RichText::new("MATCHED")
                                            .strong()
                                            .size(12.0)
                                            .color(ACCENT_GREEN),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("FAILED")
                                            .strong()
                                            .size(12.0)
                                            .color(ACCENT_RED),
                                    );
                                }
                                ui.label(
                                    RichText::new(anchor.match_count.to_string())
                                        .monospace()
                                        .size(12.0),
                                );
                                let rva_str = anchor
                                    .resolved_rva
                                    .map(|r| format!("0x{r:08X}"))
                                    .unwrap_or_else(|| "--".to_string());
                                ui.label(RichText::new(rva_str).monospace().size(12.0));
                                ui.label(RichText::new(&anchor.detail).size(12.0).color(TEXT_MUTED));
                                ui.end_row();
                            }
                        });
                }
            });
        });
    }
}

impl eframe::App for TrainerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_dark_tactical_theme(ctx);
        ctx.request_repaint_after(Duration::from_millis(50));

        let snap = self
            .snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        self.process_hotkeys(ctx, &snap);

        self.render_top_bar(ctx, &snap);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG_WINDOW)
                    .inner_margin(Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.render_telemetry_strip(ui, &snap);
                    ui.add_space(8.0);
                    self.render_numeric_and_quick_actions(ui, &snap);
                    ui.add_space(8.0);
                    self.render_category_cards(ui, &snap);
                    self.render_diagnostics_panel(ui, &snap);
                    ui.add_space(8.0);
                });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let was_dirty = self
            .snapshot
            .lock()
            .map(|s| !s.restored_cleanly || s.enabled.values().any(|&v| v))
            .unwrap_or(false);

        self.send_cmd(TrainerCommand::ShutdownAndRestore);

        let start = Instant::now();
        let max_wait = Duration::from_millis(500);
        if was_dirty {
            while start.elapsed() < max_wait {
                let done = self
                    .snapshot
                    .lock()
                    .map(|s| s.restored_cleanly && !s.enabled.values().any(|&v| v))
                    .unwrap_or(true);
                if done {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        } else {
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

struct ToggleSwitch<'a>(&'a mut bool);

impl egui::Widget for ToggleSwitch<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let desired_size = ui.spacing().interact_size.y * egui::vec2(1.9, 0.95);
        let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
        if response.clicked() {
            *self.0 = !*self.0;
            response.mark_changed();
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *self.0, "")
        });

        if ui.is_rect_visible(rect) {
            let how_on = ui.ctx().animate_bool_responsive(response.id, *self.0);
            let visuals = ui.style().interact_selectable(&response, *self.0);
            let rect = rect.expand(visuals.expansion);
            let radius = 0.5 * rect.height();

            let off_fill = Color32::from_rgb(48, 56, 68);
            let on_fill = if ui.is_enabled() {
                ACCENT_GREEN_DIM
            } else {
                off_fill
            };
            let bg_fill = lerp_color(off_fill, on_fill, how_on);
            let border_color = if !ui.is_enabled() {
                BORDER_SUBTLE
            } else if *self.0 {
                ACCENT_GREEN
            } else {
                visuals.bg_stroke.color
            };

            ui.painter().rect(
                rect,
                Rounding::same(radius),
                bg_fill,
                Stroke::new(1.0_f32, border_color),
            );

            let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
            let center = egui::pos2(circle_x, rect.center().y);
            let knob_color = if !ui.is_enabled() {
                TEXT_MUTED
            } else if *self.0 {
                ACCENT_GREEN
            } else {
                Color32::from_rgb(190, 200, 212)
            };
            ui.painter()
                .circle(center, 0.72 * radius, knob_color, Stroke::NONE);
        }

        response
    }
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(12.0, 10.0))
}

fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg))
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(7.0, 2.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(fg));
        });
}

fn telemetry_item(ui: &mut egui::Ui, label: &str, value: &str, value_color: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(RichText::new(label).size(10.0).color(TEXT_MUTED));
        ui.label(
            RichText::new(value)
                .size(13.0)
                .strong()
                .monospace()
                .color(value_color),
        );
    });
}

fn fmt_opt_num(val: Option<f64>) -> String {
    match val {
        Some(v) if v.is_finite() => {
            if (v - v.round()).abs() < 0.05 {
                format!("{:.0}", v.round())
            } else {
                format!("{v:.1}")
            }
        }
        _ => "--".to_string(),
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { ((x as f32) + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

fn unavailable_default() -> FeatureAvailability {
    FeatureAvailability {
        available: false,
        reason: "Unavailable".to_string(),
    }
}
