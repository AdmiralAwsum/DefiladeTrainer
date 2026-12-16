# Defilade Single-Player Trainer

Standalone Windows x64 offline single-player trainer written in Rust (`eframe`/`egui` + `windows` crate) for **Defilade** (`Defilade.exe`, Godot 4.7.1, including the OpenGL launcher).

## Scope & Safety
- **Offline Single-Player Only:** Automatically monitors `Net.role` and immediately restores and disables all active features if a multiplayer session is detected.
- **Non-Invasive External Memory Access:** Uses dynamic `.text` AOB signature scanning and Win32 process memory APIs (`ReadProcessMemory` / `WriteProcessMemory`) with strict faction filtering (`team == player_team`). Does not modify any game files on disk.
- **Clean Restoration:** Tracks original values and bytecode hooks and restores them on toggle OFF, `F12` (`Disable All / Safe Unhook`), Ctrl-C, or window close.
- **Full-Release Mode Support:** Works across Skirmish RTS, Campaign / Front, Conquest, Defend, Front Defend, Survival, Search & Destroy, Battle Royale, Sandbox, Trenches, Operation, Hold the Town, and Tutorial.

## Features

- **Resource Setters & Quick Actions:** Set Player/Enemy Tickets (Conquest modes), Player Supplies, Player Manpower, Unlimited Supply Target, Game Speed Multiplier slider/presets, and `Heal & Repair All Player Units`.
- **Economy & Deployment:** Unlimited Supplies (Player), Unlimited Manpower (Player), Instant Deployment (Player), Free Deployment (Player), Instant FOB / Bunker / Trench Build (Player), Unlock All Research (Player), Bypass Unit / Soldier Pop Cap.
- **Units & Vehicles:** God Mode — Infantry & Vehicles (Player), Unlimited Ammo / No Reload (Player), Unlimited Grenades, Rockets & Drones (Player), No Track / Module Damage (Player), Max Morale & Immune to Suppression (Player), No Bleedout / Prevent Wounded Death (Player).
- **Support & Tactical:** Zero Cooldown Support Call-ins (Player), Reveal Map / Disable Fog of War, Game Speed Multiplier.
- **Campaign & Front:** Unlimited Campaign Fuel & Tanks (Player, active when Campaign Fuel is enabled in match settings), Unlimited Campaign Air Sorties (Player), Max Front Morale / War Will (Player).
- **Enemy Debuffs:** Freeze / Zero Enemy Supplies & Manpower, Force Enemy Morale Break & Suppression.

## Default Hotkeys

All hotkeys are global and can be rebound (or cleared with `Esc`) by clicking the hotkey pill in the UI:

| Key | Action |
| :--- | :--- |
| `F1` | Unlimited Supplies (Player) |
| `F2` | Instant Deployment (Player) |
| `F3` | Free Deployment (Player) |
| `F4` | God Mode — Infantry & Vehicles (Player) |
| `F5` | Unlimited Ammo / No Reload (Player) |
| `F6` | Unlimited Grenades, Rockets & Drones (Player) |
| `F7` | No Track / Module Damage (Player) |
| `F8` | Max Morale & Immune to Suppression (Player) |
| `F9` | Zero Cooldown Support Call-ins (Player) |
| `F10` | Reveal Map / Disable Fog of War |
| `F11` | Game Speed Multiplier |
| `F12` | Disable All / Safe Unhook (Master Restore) |

## Build & Run

Requires a stable Windows x64 MSVC Rust toolchain:

```powershell
cargo test
cargo build --release
```

The compiled binary is output to `target\release\defilade_trainer.exe`.

Optional headless live verification while in an active single-player match:

```powershell
.\target\release\defilade_trainer.exe --verify-live
```
