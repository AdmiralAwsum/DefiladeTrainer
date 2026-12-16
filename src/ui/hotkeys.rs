use std::collections::{BTreeMap, HashMap};

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::shared::{CheatId, DEFAULT_MASTER_UNHOOK_VK};

/// Identifies which action a hotkey binding targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyTarget {
    Cheat(CheatId),
    MasterUnhook,
}

/// Manages global edge-triggered Windows hotkeys and interactive key rebinding.
pub struct HotkeyManager {
    pub bindings: BTreeMap<CheatId, Option<u32>>,
    pub master_unhook_vk: Option<u32>,
    pub capturing_target: Option<HotkeyTarget>,
    prev_down: HashMap<u32, bool>,
    capture_prev_down: HashMap<u32, bool>,
}

impl Default for HotkeyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyManager {
    /// Initializes hotkey bindings from `CheatId::default_vk()` and `DEFAULT_MASTER_UNHOOK_VK`.
    pub fn new() -> Self {
        let mut bindings = BTreeMap::new();
        for &id in CheatId::ALL {
            bindings.insert(id, id.default_vk());
        }
        Self {
            bindings,
            master_unhook_vk: Some(DEFAULT_MASTER_UNHOOK_VK),
            capturing_target: None,
            prev_down: HashMap::new(),
            capture_prev_down: HashMap::new(),
        }
    }

    /// Returns the currently bound virtual-key code for `target`.
    pub fn get_vk(&self, target: HotkeyTarget) -> Option<u32> {
        match target {
            HotkeyTarget::Cheat(id) => self.bindings.get(&id).copied().flatten(),
            HotkeyTarget::MasterUnhook => self.master_unhook_vk,
        }
    }

    /// Assigns a virtual-key code to `target`, clearing any conflicting duplicate binding.
    pub fn set_vk(&mut self, target: HotkeyTarget, vk: Option<u32>) {
        if let Some(new_vk) = vk {
            for (&id, bound) in &mut self.bindings {
                if HotkeyTarget::Cheat(id) != target && *bound == Some(new_vk) {
                    *bound = None;
                }
            }
            if target != HotkeyTarget::MasterUnhook && self.master_unhook_vk == Some(new_vk) {
                self.master_unhook_vk = None;
            }
            // Mark key as currently down so releasing after rebind doesn't trigger immediately.
            self.prev_down.insert(new_vk, true);
        }

        match target {
            HotkeyTarget::Cheat(id) => {
                self.bindings.insert(id, vk);
            }
            HotkeyTarget::MasterUnhook => {
                self.master_unhook_vk = vk;
            }
        }
    }

    /// Begins interactive key-capture mode for `target`, snapshotting already-held keys.
    pub fn start_capture(&mut self, target: HotkeyTarget) {
        self.capturing_target = Some(target);
        self.capture_prev_down.clear();
        for vk in Self::bindable_vks() {
            self.capture_prev_down.insert(vk, is_vk_down(vk));
        }
        // Snapshot Escape separately so held Escape doesn't immediately clear.
        self.capture_prev_down.insert(0x1B, is_vk_down(0x1B));
    }

    /// Cancels interactive key-capture mode without modifying existing bindings.
    pub fn cancel_capture(&mut self) {
        self.capturing_target = None;
        self.capture_prev_down.clear();
    }

    /// Polls for a newly pressed key while in capture mode.
    ///
    /// Returns `Some(Some(vk))` when a key is bound, `Some(None)` when cleared via `Esc`,
    /// or `None` if still waiting for input.
    pub fn poll_capture(&mut self) -> Option<Option<u32>> {
        let target = self.capturing_target?;

        let esc_down = is_vk_down(0x1B);
        let esc_was_down = self.capture_prev_down.insert(0x1B, esc_down).unwrap_or(false);
        if esc_down && !esc_was_down {
            self.set_vk(target, None);
            self.capturing_target = None;
            self.capture_prev_down.clear();
            return Some(None);
        }

        for vk in Self::bindable_vks() {
            let down = is_vk_down(vk);
            let was_down = self.capture_prev_down.insert(vk, down).unwrap_or(false);
            if down && !was_down {
                self.set_vk(target, Some(vk));
                self.capturing_target = None;
                self.capture_prev_down.clear();
                return Some(Some(vk));
            }
        }

        None
    }

    /// Polls all bound hotkeys on rising key-down edges.
    ///
    /// Does nothing while key-capture mode is active.
    pub fn poll_triggered(&mut self) -> Vec<HotkeyTarget> {
        if self.capturing_target.is_some() {
            return Vec::new();
        }

        let mut triggered = Vec::new();

        if let Some(vk) = self.master_unhook_vk {
            let down = is_vk_down(vk);
            let was_down = self.prev_down.insert(vk, down).unwrap_or(false);
            if down && !was_down {
                triggered.push(HotkeyTarget::MasterUnhook);
            }
        }

        for (&id, &opt_vk) in &self.bindings {
            if let Some(vk) = opt_vk {
                let down = is_vk_down(vk);
                let was_down = self.prev_down.insert(vk, down).unwrap_or(false);
                if down && !was_down {
                    triggered.push(HotkeyTarget::Cheat(id));
                }
            }
        }

        triggered
    }

    /// Formats a virtual-key code into a human-readable key label.
    pub fn vk_name(vk: u32) -> String {
        match vk {
            0x08 => "Backspace".to_string(),
            0x09 => "Tab".to_string(),
            0x0D => "Enter".to_string(),
            0x13 => "Pause".to_string(),
            0x14 => "CapsLock".to_string(),
            0x1B => "Esc".to_string(),
            0x20 => "Space".to_string(),
            0x21 => "PgUp".to_string(),
            0x22 => "PgDn".to_string(),
            0x23 => "End".to_string(),
            0x24 => "Home".to_string(),
            0x25 => "Left".to_string(),
            0x26 => "Up".to_string(),
            0x27 => "Right".to_string(),
            0x28 => "Down".to_string(),
            0x2D => "Insert".to_string(),
            0x2E => "Delete".to_string(),
            0x30..=0x39 => format!("{}", (vk as u8) as char),
            0x41..=0x5A => format!("{}", (vk as u8) as char),
            0x60..=0x69 => format!("Numpad {}", vk - 0x60),
            0x6A => "Numpad *".to_string(),
            0x6B => "Numpad +".to_string(),
            0x6D => "Numpad -".to_string(),
            0x6E => "Numpad .".to_string(),
            0x6F => "Numpad /".to_string(),
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            0x90 => "NumLock".to_string(),
            0x91 => "ScrollLock".to_string(),
            0xBA => ";".to_string(),
            0xBB => "=".to_string(),
            0xBC => ",".to_string(),
            0xBD => "-".to_string(),
            0xBE => ".".to_string(),
            0xBF => "/".to_string(),
            0xC0 => "`".to_string(),
            0xDB => "[".to_string(),
            0xDC => "\\".to_string(),
            0xDD => "]".to_string(),
            0xDE => "'".to_string(),
            other => format!("VK_{other:02X}"),
        }
    }

    /// Formats an optional virtual-key code as `[F4]` or `[--]`.
    pub fn format_pill(vk: Option<u32>) -> String {
        match vk {
            Some(code) => format!("[{}]", Self::vk_name(code)),
            None => "[--]".to_string(),
        }
    }

    fn bindable_vks() -> impl Iterator<Item = u32> {
        // Excludes mouse buttons (0x01..=0x06), Esc (handled separately), and modifier-only keys.
        (0x08..=0xFE).filter(|&vk| {
            !matches!(
                vk,
                0x10..=0x12 | 0x1B | 0x5B..=0x5D | 0xA0..=0xA5 | 0x07 | 0x0A..=0x0C | 0x0E..=0x0F
            )
        })
    }
}

fn is_vk_down(vk: u32) -> bool {
    // SAFETY: GetAsyncKeyState is safe to call with any i32 virtual-key code on Windows.
    let state = unsafe { GetAsyncKeyState(vk as i32) };
    (state as u16 & 0x8000) != 0
}
