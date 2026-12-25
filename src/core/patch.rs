use std::collections::HashMap;

use windows::Win32::System::Memory::PAGE_EXECUTE_READWRITE;

use crate::core::win32::ProcessHandle;

/// A single reversible native memory patch.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CodePatch {
    pub name: String,
    pub address: u64,
    pub original_bytes: Vec<u8>,
    pub patched_bytes: Vec<u8>,
    pub applied: bool,
}

/// Manages native code/data patches and ensures clean byte restoration.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct PatchManager {
    patches: Vec<CodePatch>,
}

#[allow(dead_code)]
impl PatchManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads original bytes at `address`, writes `new_bytes`, and records the patch.
    pub fn apply_patch(
        &mut self,
        proc: &ProcessHandle,
        name: impl Into<String>,
        address: u64,
        new_bytes: &[u8],
    ) -> Result<usize, String> {
        let name = name.into();
        let original_bytes = proc.read_bytes(address, new_bytes.len())?;
        proc.write_protected(address, new_bytes)?;
        let idx = self.patches.len();
        self.patches.push(CodePatch {
            name,
            address,
            original_bytes,
            patched_bytes: new_bytes.to_vec(),
            applied: true,
        });
        Ok(idx)
    }

    /// Restores original bytes for patch `idx` if currently applied.
    pub fn restore_patch(&mut self, proc: &ProcessHandle, idx: usize) -> Result<(), String> {
        let Some(patch) = self.patches.get_mut(idx) else {
            return Ok(());
        };
        if !patch.applied {
            return Ok(());
        }
        proc.write_protected(patch.address, &patch.original_bytes)?;
        patch.applied = false;
        Ok(())
    }

    /// Restores all applied native patches in reverse application order.
    pub fn restore_all(&mut self, proc: &ProcessHandle) -> Result<(), String> {
        let mut first_err: Option<String> = None;
        for patch in self.patches.iter_mut().rev() {
            if patch.applied {
                match proc.write_protected(patch.address, &patch.original_bytes) {
                    Ok(()) => patch.applied = false,
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("Restore patch '{}' failed: {e}", patch.name));
                        }
                    }
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Drops tracked state without touching remote memory (used when target process exited).
    pub fn clear_local(&mut self) {
        self.patches.clear();
    }
}

/// An allocated remote executable memory cave.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CodeCave {
    pub name: String,
    pub address: u64,
    pub size: usize,
}

/// Manages remote allocations for optional native hooks/caves.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct CodeCaveManager {
    caves: Vec<CodeCave>,
}

#[allow(dead_code)]
impl CodeCaveManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocates RWX remote memory and writes `code` into it.
    pub fn allocate_cave(
        &mut self,
        proc: &ProcessHandle,
        name: impl Into<String>,
        code: &[u8],
    ) -> Result<u64, String> {
        let size = code.len().max(64);
        let addr = proc.virtual_alloc(size, PAGE_EXECUTE_READWRITE)?;
        if let Err(e) = proc.write_bytes(addr, code) {
            let _ = proc.virtual_free(addr);
            return Err(e);
        }
        self.caves.push(CodeCave {
            name: name.into(),
            address: addr,
            size,
        });
        Ok(addr)
    }

    /// Frees all allocated remote caves.
    pub fn free_all(&mut self, proc: &ProcessHandle) -> Result<(), String> {
        let mut first_err: Option<String> = None;
        for cave in self.caves.drain(..) {
            if let Err(e) = proc.virtual_free(cave.address) {
                if first_err.is_none() {
                    first_err = Some(format!("Free cave '{}' failed: {e}", cave.name));
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Clears tracked cave records when target process exited.
    pub fn clear_local(&mut self) {
        self.caves.clear();
    }
}

/// Saved original state for a pointer-swapped `GDScriptFunction` bytecode cave.
#[derive(Debug, Clone)]
pub struct FunctionCaveHook {
    pub fn_ptr: u64,
    pub orig_code_ptr: u64,
    pub orig_default_arg_ptr: u64,
    pub orig_constants_ptr: u64,
    pub orig_aot_fn_ptr: u64,
    pub cave_base: u64,
    pub player_team: i64,
}

/// Saved original state for the `trench.gd::_tick_works` bytecode patch + AOT fallback.
#[derive(Debug, Clone)]
pub struct TrenchPatchHook {
    pub fn_ptr: u64,
    pub word_addr: u64,
    pub orig_target_ip: i32,
    pub orig_aot_fn_ptr: u64,
}

/// Saved original state for Godot properties, static variables, and `Engine` fields.
#[derive(Debug, Default)]
pub struct RestoreTracker {
    /// Original `(time_scale, effective_time_scale)` on `Engine::singleton`.
    pub engine_time_scale: Option<(f64, f64)>,
    /// Original `hp` for player soldiers keyed by `owner_id`.
    pub soldier_hp: HashMap<u64, f64>,
    /// Original `nerve` for player soldiers (`MaxMoraleNoSuppression`) keyed by `owner_id`.
    pub soldier_nerve: HashMap<u64, f64>,
    /// Original `nerve` for enemy soldiers (`ForceEnemyMoraleBreak`) keyed by `owner_id`.
    pub enemy_nerve: HashMap<u64, f64>,
    /// Original `hp` for player vehicles keyed by `owner_id`.
    pub vehicle_hp: HashMap<u64, f64>,
    /// Original `(owner_id, mp_max)` on `RtsSettings._i`.
    pub rts_mp_max: Option<(u64, f64)>,
    /// Original `(owner_id, unit_cap_on, base_cap_standard, base_cap_large, base_cap_huge)`.
    pub rts_unit_cap: Option<(u64, bool, i64, i64, i64)>,
    /// Original `_lim` on `men_cap.gd`.
    pub men_cap_lim: Option<i64>,
    /// Original `shell_off` static variable on `army_cap.gd`.
    pub army_cap_shell_off: Option<bool>,
    /// Original `room_off` on `campaign_economy.gd` instances keyed by `owner_id`.
    pub campaign_room_off: HashMap<u64, bool>,
    /// Original `free_strikes` on `command.gd` instances keyed by `owner_id`.
    pub command_free_strikes: HashMap<u64, bool>,
    /// Original `(_floor, black)` on `fog_shroud.gd` instances keyed by `owner_id`.
    pub fog_shroud: HashMap<u64, (f64, bool)>,
    /// Original `on` static variable on `black_fog.gd`.
    pub black_fog_on: Option<bool>,
    /// Original `fog` on `campaign.gd` instances keyed by `owner_id`.
    pub campaign_fog: HashMap<u64, bool>,
    /// Original `(player_side, morale)` on `front_morale.gd` instances keyed by `owner_id`.
    pub front_morale_player: HashMap<u64, (i64, f64)>,
    /// Original `(player_side, will)` on `campaign_will.gd` instances keyed by `owner_id`.
    pub campaign_will_player: HashMap<u64, (i64, f64)>,
    /// Original bytecode patch + AOT fallback state in `trench.gd::_tick_works` (`if hands <= 0` check).
    pub trench_tick_works_patch: Option<TrenchPatchHook>,
    /// Active pointer-swapped cave for `supply_net.gd::researched`.
    pub research_cave_hook: Option<FunctionCaveHook>,
}

impl RestoreTracker {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
