use std::collections::BTreeMap;

/// All continuous/toggleable trainer features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheatId {
    UnlimitedSupplies,
    UnlimitedManpower,
    InstantDeployment,
    FreeDeployment,
    GodMode,
    UnlimitedAmmo,
    UnlimitedGrenadesRockets,
    NoTrackModuleDamage,
    MaxMoraleNoSuppression,
    NoBleedout,
    ZeroSupportCooldowns,
    InstantConstruction,
    UnlockAllResearch,
    BypassUnitCap,
    RevealMapFog,
    GameSpeedOverride,
    FreezeEnemySupplies,
    ForceEnemyMoraleBreak,
    UnlimitedCampaignFuel,
    UnlimitedCampaignAirSorties,
    LockPlayerFrontMorale,
}

impl CheatId {
    pub const ALL: &'static [CheatId] = &[
        CheatId::UnlimitedSupplies,
        CheatId::UnlimitedManpower,
        CheatId::InstantDeployment,
        CheatId::FreeDeployment,
        CheatId::GodMode,
        CheatId::UnlimitedAmmo,
        CheatId::UnlimitedGrenadesRockets,
        CheatId::NoTrackModuleDamage,
        CheatId::MaxMoraleNoSuppression,
        CheatId::NoBleedout,
        CheatId::ZeroSupportCooldowns,
        CheatId::InstantConstruction,
        CheatId::UnlockAllResearch,
        CheatId::BypassUnitCap,
        CheatId::RevealMapFog,
        CheatId::GameSpeedOverride,
        CheatId::UnlimitedCampaignFuel,
        CheatId::UnlimitedCampaignAirSorties,
        CheatId::LockPlayerFrontMorale,
        CheatId::FreezeEnemySupplies,
        CheatId::ForceEnemyMoraleBreak,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CheatId::UnlimitedSupplies => "Unlimited Supplies (Player)",
            CheatId::UnlimitedManpower => "Unlimited Manpower (Player)",
            CheatId::InstantDeployment => "Instant Deployment (Player)",
            CheatId::FreeDeployment => "Free Deployment (Player)",
            CheatId::GodMode => "God Mode — Infantry & Vehicles (Player)",
            CheatId::UnlimitedAmmo => "Unlimited Ammo / No Reload (Player)",
            CheatId::UnlimitedGrenadesRockets => "Unlimited Grenades, Rockets & Drones (Player)",
            CheatId::NoTrackModuleDamage => "No Track / Module Damage (Player)",
            CheatId::MaxMoraleNoSuppression => "Max Morale & Immune to Suppression (Player)",
            CheatId::NoBleedout => "No Bleedout / Prevent Wounded Death (Player)",
            CheatId::ZeroSupportCooldowns => "Zero Cooldown Support Call-ins (Player)",
            CheatId::InstantConstruction => "Instant FOB / Bunker / Trench Build (Player)",
            CheatId::UnlockAllResearch => "Unlock All Research (Player)",
            CheatId::BypassUnitCap => "Bypass Unit / Soldier Pop Cap",
            CheatId::RevealMapFog => "Reveal Map / Disable Fog of War",
            CheatId::GameSpeedOverride => "Game Speed Multiplier",
            CheatId::UnlimitedCampaignFuel => "Unlimited Campaign Fuel & Tanks (Player)",
            CheatId::UnlimitedCampaignAirSorties => "Unlimited Campaign Air Sorties (Player)",
            CheatId::LockPlayerFrontMorale => "Max Front Morale / War Will (Player)",
            CheatId::FreezeEnemySupplies => "Freeze / Zero Enemy Supplies & Manpower",
            CheatId::ForceEnemyMoraleBreak => "Force Enemy Morale Break & Suppression",
        }
    }

    pub fn category(self) -> CheatCategory {
        match self {
            CheatId::UnlimitedSupplies
            | CheatId::UnlimitedManpower
            | CheatId::InstantDeployment
            | CheatId::FreeDeployment
            | CheatId::InstantConstruction
            | CheatId::UnlockAllResearch
            | CheatId::BypassUnitCap => CheatCategory::EconomyAndDeployment,

            CheatId::GodMode
            | CheatId::UnlimitedAmmo
            | CheatId::UnlimitedGrenadesRockets
            | CheatId::NoTrackModuleDamage
            | CheatId::MaxMoraleNoSuppression
            | CheatId::NoBleedout => CheatCategory::UnitsAndVehicles,

            CheatId::ZeroSupportCooldowns
            | CheatId::RevealMapFog
            | CheatId::GameSpeedOverride => CheatCategory::SupportAndTactical,

            CheatId::UnlimitedCampaignFuel
            | CheatId::UnlimitedCampaignAirSorties
            | CheatId::LockPlayerFrontMorale => CheatCategory::CampaignAndFront,

            CheatId::FreezeEnemySupplies | CheatId::ForceEnemyMoraleBreak => {
                CheatCategory::EnemyDebuffs
            }
        }
    }

    pub fn default_vk(self) -> Option<u32> {
        match self {
            CheatId::UnlimitedSupplies => Some(0x70),        // F1
            CheatId::InstantDeployment => Some(0x71),        // F2
            CheatId::FreeDeployment => Some(0x72),           // F3
            CheatId::GodMode => Some(0x73),                  // F4
            CheatId::UnlimitedAmmo => Some(0x74),            // F5
            CheatId::UnlimitedGrenadesRockets => Some(0x75), // F6
            CheatId::NoTrackModuleDamage => Some(0x76),      // F7
            CheatId::MaxMoraleNoSuppression => Some(0x77),   // F8
            CheatId::ZeroSupportCooldowns => Some(0x78),     // F9
            CheatId::RevealMapFog => Some(0x79),             // F10
            CheatId::GameSpeedOverride => Some(0x7A),        // F11
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheatCategory {
    EconomyAndDeployment,
    UnitsAndVehicles,
    SupportAndTactical,
    CampaignAndFront,
    EnemyDebuffs,
}

impl CheatCategory {
    pub const ALL: &'static [CheatCategory] = &[
        CheatCategory::EconomyAndDeployment,
        CheatCategory::UnitsAndVehicles,
        CheatCategory::SupportAndTactical,
        CheatCategory::CampaignAndFront,
        CheatCategory::EnemyDebuffs,
    ];

    pub fn title(self) -> &'static str {
        match self {
            CheatCategory::EconomyAndDeployment => "Economy & Deployment",
            CheatCategory::UnitsAndVehicles => "Units & Vehicles",
            CheatCategory::SupportAndTactical => "Support & Tactical",
            CheatCategory::CampaignAndFront => "Campaign & Front",
            CheatCategory::EnemyDebuffs => "Enemy Debuffs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OneShotAction {
    HealAllPlayerUnits,
}

/// Commands sent from GUI / signal handler to the core trainer engine.
#[derive(Debug, Clone)]
pub enum TrainerCommand {
    SetCheatEnabled(CheatId, bool),
    TriggerOneShot(OneShotAction),
    SetPlayerTickets(f64),
    SetEnemyTickets(f64),
    SetPlayerSupplies(f64),
    SetPlayerManpower(f64),
    SetGameSpeed(f64),
    SetUnlimitedSupplyTarget(f64),
    #[allow(dead_code)]
    SetTickIntervalMs(u64),
    DisableAllAndRestore,
    ShutdownAndRestore,
}

#[derive(Debug, Clone, Default)]
pub struct AobAnchorStatus {
    pub name: String,
    pub matched: bool,
    pub match_count: usize,
    pub resolved_rva: Option<u64>,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct FeatureAvailability {
    pub available: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct MatchTelemetry {
    pub in_match: bool,
    pub solo_split_loading: bool,
    pub multiplayer_blocked: bool,
    pub in_campaign: bool,
    pub has_conquest: bool,
    pub has_economy: bool,
    pub mode_label: String,
    pub player_team: i64,
    pub player_force: i64,
    pub player_tickets: Option<f64>,
    pub enemy_tickets: Option<f64>,
    pub player_supplies: Option<f64>,
    pub enemy_supplies: Option<f64>,
    pub player_manpower: Option<f64>,
    pub current_time_scale: Option<f64>,
    pub player_soldiers: usize,
    pub enemy_soldiers: usize,
    pub player_vehicles: usize,
    pub enemy_vehicles: usize,
    pub player_fobs: usize,
    pub player_facilities: usize,
    pub men_cap_limit: Option<i64>,
    pub army_cap_disabled: Option<bool>,
    pub free_strikes_active: Option<bool>,
    pub research_unlocked: Option<bool>,
    pub campaign_fuel_enabled: bool,
    pub player_campaign_fuel: Option<f64>,
    pub campaign_air_sorties: Option<f64>,
    pub player_front_morale: Option<f64>,
    pub enemy_front_morale: Option<f64>,
    pub wave: Option<i64>,
}

/// Thread-safe snapshot pushed from core engine to UI.
#[derive(Debug, Clone)]
pub struct TrainerSnapshot {
    pub attached: bool,
    pub pid: Option<u32>,
    pub ui_pid: Option<u32>,
    pub is_solo_split: bool,
    pub process_name: String,
    pub module_base: u64,
    pub module_size: usize,
    pub status_message: String,
    pub last_error: Option<String>,
    pub aob_anchors: Vec<AobAnchorStatus>,
    pub enabled: BTreeMap<CheatId, bool>,
    pub availability: BTreeMap<CheatId, FeatureAvailability>,
    pub telemetry: MatchTelemetry,
    pub game_speed_target: f64,
    pub unlimited_supply_target: f64,
    pub restored_cleanly: bool,
}

impl Default for TrainerSnapshot {
    fn default() -> Self {
        let mut enabled = BTreeMap::new();
        let mut availability = BTreeMap::new();
        for &id in CheatId::ALL {
            enabled.insert(id, false);
            availability.insert(
                id,
                FeatureAvailability {
                    available: false,
                    reason: "Waiting for Defilade.exe...".to_string(),
                },
            );
        }
        Self {
            attached: false,
            pid: None,
            ui_pid: None,
            is_solo_split: false,
            process_name: "Defilade.exe".to_string(),
            module_base: 0,
            module_size: 0,
            status_message: "Searching for Defilade.exe...".to_string(),
            last_error: None,
            aob_anchors: Vec::new(),
            enabled,
            availability,
            telemetry: MatchTelemetry::default(),
            game_speed_target: 1.0,
            unlimited_supply_target: 5000.0,
            restored_cleanly: true,
        }
    }
}

pub const DEFAULT_MASTER_UNHOOK_VK: u32 = 0x7B; // F12
