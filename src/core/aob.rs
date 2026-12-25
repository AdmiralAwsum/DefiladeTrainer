use crate::core::win32::{is_valid_user_ptr, ProcessHandle};
use crate::shared::AobAnchorStatus;

/// Compiled AOB pattern supporting exact bytes and `??` wildcards.
#[derive(Debug, Clone)]
pub struct AobPattern {
    bytes: Vec<Option<u8>>,
    anchor_idx: usize,
    anchor_byte: u8,
}

impl AobPattern {
    /// Parses a space-separated hex pattern string (e.g. `"48 8B 05 ?? ?? ?? ??"`).
    pub fn parse(pattern: &str) -> Result<Self, String> {
        let mut bytes = Vec::new();
        for tok in pattern.split_whitespace() {
            if tok == "?" || tok == "??" {
                bytes.push(None);
            } else {
                let val = u8::from_str_radix(tok, 16)
                    .map_err(|e| format!("Invalid AOB byte '{tok}': {e}"))?;
                bytes.push(Some(val));
            }
        }
        if bytes.is_empty() {
            return Err("Empty AOB pattern".to_string());
        }
        // Prefer an unusual byte (neither 0x00 nor 0x48) as the fast pre-filter anchor.
        let anchor_idx = bytes
            .iter()
            .position(|b| matches!(b, Some(v) if *v != 0x00 && *v != 0x48 && *v != 0xFF))
            .or_else(|| bytes.iter().position(|b| b.is_some()))
            .ok_or_else(|| "AOB pattern contains only wildcards".to_string())?;
        let anchor_byte = bytes[anchor_idx].unwrap();
        Ok(Self {
            bytes,
            anchor_idx,
            anchor_byte,
        })
    }

    /// Scans `haystack` and returns all start offsets where this pattern matches.
    pub fn scan(&self, haystack: &[u8]) -> Vec<usize> {
        let pat_len = self.bytes.len();
        if haystack.len() < pat_len {
            return Vec::new();
        }
        let mut matches = Vec::new();
        let max_start = haystack.len() - pat_len;
        let mut search_from = self.anchor_idx;
        let search_limit = max_start + self.anchor_idx;

        while search_from <= search_limit {
            let Some(rel) = haystack[search_from..=search_limit]
                .iter()
                .position(|&b| b == self.anchor_byte)
            else {
                break;
            };
            let hit = search_from + rel;
            let start = hit - self.anchor_idx;
            if self.matches_at(&haystack[start..start + pat_len]) {
                matches.push(start);
            }
            search_from = hit + 1;
        }
        matches
    }

    #[inline]
    fn matches_at(&self, window: &[u8]) -> bool {
        for (idx, pat) in self.bytes.iter().enumerate() {
            if let Some(expected) = pat {
                if window[idx] != *expected {
                    return false;
                }
            }
        }
        true
    }
}

/// All verified Godot 4.7.1 runtime anchors resolved from `.text`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ResolvedAnchors {
    pub module_base: u64,
    pub engine_ptr_va: u64,
    pub engine_singleton: u64,
    pub engine_set_time_scale_va: u64,
    pub objectdb_slot_max_va: u64,
    pub objectdb_slots_va: u64,
    pub objectdb_slot_count_va: u64,
    pub gdscript_instance_vtable: u64,
    pub gdscript_language_ptr_va: u64,
    pub gdscript_language_singleton: u64,
    pub scenetree_ptr_va: u64,
    pub scenetree_singleton: u64,
}

impl ResolvedAnchors {
    /// Refreshes lazily-initialized singleton pointers (`Engine`, `GDScriptLanguage`, `SceneTree`).
    pub fn refresh_singletons(&mut self, proc: &ProcessHandle) {
        if !is_valid_user_ptr(self.engine_singleton) {
            if let Ok(ptr) = proc.read_val::<u64>(self.engine_ptr_va) {
                if is_valid_user_ptr(ptr) {
                    self.engine_singleton = ptr;
                }
            }
        }
        if !is_valid_user_ptr(self.gdscript_language_singleton) {
            if let Ok(ptr) = proc.read_val::<u64>(self.gdscript_language_ptr_va) {
                if is_valid_user_ptr(ptr) {
                    self.gdscript_language_singleton = ptr;
                }
            }
        }
        if !is_valid_user_ptr(self.scenetree_singleton) {
            if let Ok(ptr) = proc.read_val::<u64>(self.scenetree_ptr_va) {
                if is_valid_user_ptr(ptr) {
                    self.scenetree_singleton = ptr;
                }
            }
        }
    }
}

const PAT_ENGINE_SINGLETON: &str =
    "48 8B 05 ?? ?? ?? ?? C3 0F 1F 84 00 00 00 00 00 83 B9 D8 00 00 00 05 0F 9F C0";
const PAT_ENGINE_SET_TIME_SCALE: &str =
    "F2 0F 10 1D ?? ?? ?? ?? F2 0F 10 41 58 F2 0F 11 49 50 F2 0F 59 C8 F2 0F 11 49 48 66 0F EF C9 F2 0F 2A 49 28";
const PAT_OBJECTDB: &str =
    "44 8B 0D ?? ?? ?? ?? 4C 8B ?? ?? ?? ?? ?? 8B 15 ?? ?? ?? ?? 4C 89 ?? 44 39 CA 0F 84 ?? ?? ?? ?? 48 C1 E2 ?? 48 8B 0C 10 48 C1 E9 27";
const PAT_GDSCRIPT_INSTANCE_VTABLE: &str =
    "B9 88 00 00 00 44 89 C3 4C 89 CD E8 ?? ?? ?? ?? 48 89 C7 48 8D 05 ?? ?? ?? ?? 48 89 07 4C 8D 6F 28 48 C7 47 30 00 00 00 00";
const PAT_GDSCRIPT_LANGUAGE_SINGLETON: &str =
    "4C 8D B6 20 03 00 00 48 8D 6F 68 E8 ?? ?? ?? ?? 48 8B 05 ?? ?? ?? ?? 4C 8B ?? ?? ?? ?? ?? 4C 8D ?? 68 01 00 00";
const PAT_SCENETREE_SINGLETON: &str =
    "C7 84 24 ?? ?? 00 00 06 00 00 00 E9 ?? ?? ?? ?? 48 89 1D ?? ?? ?? ?? E9 ?? ?? ?? ?? 0F 1F 40 00 48 89 57 08 E9";

/// Reads a little-endian `i32` displacement at `buf[offset..offset+4]` and resolves RIP-relative VA.
#[inline]
fn resolve_rip(text_bytes: &[u8], text_va: u64, match_off: usize, instr_end_off: usize, disp_off: usize) -> u64 {
    let disp = i32::from_le_bytes(
        text_bytes[match_off + disp_off..match_off + disp_off + 4]
            .try_into()
            .unwrap(),
    );
    let instr_end_va = text_va + match_off as u64 + instr_end_off as u64;
    (instr_end_va as i64 + disp as i64) as u64
}

/// Parses `.text` from `module_base`, scans all 6 AOB anchors, and reports detailed per-anchor status.
pub fn scan_all_anchors(
    proc: &ProcessHandle,
    module_base: u64,
) -> (Option<ResolvedAnchors>, Vec<AobAnchorStatus>, Option<String>) {
    let (text_va, text_size) = match proc.parse_pe_text_section(module_base) {
        Ok(v) => v,
        Err(e) => {
            return (
                None,
                Vec::new(),
                Some(format!("PE .text parse failed: {e}")),
            )
        }
    };

    let text_bytes = match proc.read_bytes_chunked(text_va, text_size) {
        Ok(b) => b,
        Err(e) => {
            return (
                None,
                Vec::new(),
                Some(format!("Failed reading .text section: {e}")),
            )
        }
    };

    let mut statuses = Vec::with_capacity(6);
    let mut all_unique = true;

    // 1. Engine::singleton
    let engine_ptr_va = scan_single(
        "Engine::singleton",
        PAT_ENGINE_SINGLETON,
        &text_bytes,
        text_va,
        module_base,
        &mut statuses,
        &mut all_unique,
        |off| resolve_rip(&text_bytes, text_va, off, 7, 3),
        |ptr_va| {
            let ptr = proc.read_val::<u64>(ptr_va).unwrap_or(0);
            format!("ptr_va=0x{ptr_va:X}, Engine*=0x{ptr:X}")
        },
    );

    // 2. Engine::set_time_scale
    let engine_set_time_scale_va = scan_single(
        "Engine::set_time_scale",
        PAT_ENGINE_SET_TIME_SCALE,
        &text_bytes,
        text_va,
        module_base,
        &mut statuses,
        &mut all_unique,
        |off| text_va + off as u64,
        |fn_va| format!("fn_va=0x{fn_va:X} (+0x48/+0x50/+0x58 layout verified)"),
    );

    // 3. ObjectDB
    let mut objectdb_slot_max_va = 0u64;
    let mut objectdb_slots_va = 0u64;
    let mut objectdb_slot_count_va = 0u64;
    match AobPattern::parse(PAT_OBJECTDB) {
        Ok(pat) => {
            let hits = pat.scan(&text_bytes);
            if hits.len() == 1 {
                let off = hits[0];
                objectdb_slot_max_va = resolve_rip(&text_bytes, text_va, off, 7, 3);
                objectdb_slots_va = resolve_rip(&text_bytes, text_va, off, 14, 10);
                objectdb_slot_count_va = resolve_rip(&text_bytes, text_va, off, 20, 16);
                let count = proc.read_val::<u32>(objectdb_slot_count_va).unwrap_or(0);
                statuses.push(AobAnchorStatus {
                    name: "ObjectDB".to_string(),
                    matched: true,
                    match_count: 1,
                    resolved_rva: Some(objectdb_slots_va.saturating_sub(module_base)),
                    detail: format!(
                        "slots_va=0x{objectdb_slots_va:X}, slot_count={count}"
                    ),
                });
            } else {
                all_unique = false;
                statuses.push(AobAnchorStatus {
                    name: "ObjectDB".to_string(),
                    matched: false,
                    match_count: hits.len(),
                    resolved_rva: None,
                    detail: format!("Expected 1 match, found {}", hits.len()),
                });
            }
        }
        Err(e) => {
            all_unique = false;
            statuses.push(AobAnchorStatus {
                name: "ObjectDB".to_string(),
                matched: false,
                match_count: 0,
                resolved_rva: None,
                detail: e,
            });
        }
    }

    // 4. GDScriptInstance vtable
    let gdscript_instance_vtable = scan_single(
        "GDScriptInstance::vtable",
        PAT_GDSCRIPT_INSTANCE_VTABLE,
        &text_bytes,
        text_va,
        module_base,
        &mut statuses,
        &mut all_unique,
        |off| resolve_rip(&text_bytes, text_va, off, 0x1A, 0x16),
        |vt| format!("vtable_va=0x{vt:X}"),
    );

    // 5. GDScriptLanguage::singleton
    let gdscript_language_ptr_va = scan_single(
        "GDScriptLanguage::singleton",
        PAT_GDSCRIPT_LANGUAGE_SINGLETON,
        &text_bytes,
        text_va,
        module_base,
        &mut statuses,
        &mut all_unique,
        |off| resolve_rip(&text_bytes, text_va, off, 0x17, 0x13),
        |ptr_va| {
            let ptr = proc.read_val::<u64>(ptr_va).unwrap_or(0);
            format!("ptr_va=0x{ptr_va:X}, GDScriptLanguage*=0x{ptr:X}")
        },
    );

    // 6. SceneTree::singleton
    let scenetree_ptr_va = scan_single(
        "SceneTree::singleton",
        PAT_SCENETREE_SINGLETON,
        &text_bytes,
        text_va,
        module_base,
        &mut statuses,
        &mut all_unique,
        |off| resolve_rip(&text_bytes, text_va, off, 0x17, 0x13),
        |ptr_va| {
            let ptr = proc.read_val::<u64>(ptr_va).unwrap_or(0);
            format!("ptr_va=0x{ptr_va:X}, SceneTree*=0x{ptr:X}")
        },
    );

    if !all_unique {
        return (
            None,
            statuses,
            Some("One or more AOB anchors did not resolve uniquely".to_string()),
        );
    }

    let mut anchors = ResolvedAnchors {
        module_base,
        engine_ptr_va,
        engine_singleton: proc.read_val::<u64>(engine_ptr_va).unwrap_or(0),
        engine_set_time_scale_va,
        objectdb_slot_max_va,
        objectdb_slots_va,
        objectdb_slot_count_va,
        gdscript_instance_vtable,
        gdscript_language_ptr_va,
        gdscript_language_singleton: proc.read_val::<u64>(gdscript_language_ptr_va).unwrap_or(0),
        scenetree_ptr_va,
        scenetree_singleton: proc.read_val::<u64>(scenetree_ptr_va).unwrap_or(0),
    };
    anchors.refresh_singletons(proc);

    (Some(anchors), statuses, None)
}

#[allow(clippy::too_many_arguments)]
fn scan_single<F, D>(
    name: &str,
    pattern: &str,
    text_bytes: &[u8],
    text_va: u64,
    module_base: u64,
    statuses: &mut Vec<AobAnchorStatus>,
    all_unique: &mut bool,
    resolve_fn: F,
    detail_fn: D,
) -> u64
where
    F: FnOnce(usize) -> u64,
    D: FnOnce(u64) -> String,
{
    match AobPattern::parse(pattern) {
        Ok(pat) => {
            let hits = pat.scan(text_bytes);
            if hits.len() == 1 {
                let resolved = resolve_fn(hits[0]);
                statuses.push(AobAnchorStatus {
                    name: name.to_string(),
                    matched: true,
                    match_count: 1,
                    resolved_rva: Some(resolved.saturating_sub(module_base)),
                    detail: detail_fn(resolved),
                });
                resolved
            } else {
                *all_unique = false;
                let first_rva = hits.first().map(|&o| text_va + o as u64 - module_base);
                statuses.push(AobAnchorStatus {
                    name: name.to_string(),
                    matched: false,
                    match_count: hits.len(),
                    resolved_rva: first_rva,
                    detail: format!("Expected 1 match, found {}", hits.len()),
                });
                0
            }
        }
        Err(e) => {
            *all_unique = false;
            statuses.push(AobAnchorStatus {
                name: name.to_string(),
                matched: false,
                match_count: 0,
                resolved_rva: None,
                detail: e,
            });
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aob_pattern_wildcard_and_rip_scan() {
        let pat = AobPattern::parse("48 8B 05 ?? ?? ?? ?? C3").unwrap();
        let bytes = [
            0x90, 0x48, 0x8B, 0x05, 0x10, 0x00, 0x00, 0x00, 0xC3, 0xCC,
        ];
        let hits = pat.scan(&bytes);
        assert_eq!(hits, vec![1]);
        let va = resolve_rip(&bytes, 0x1400_00000, hits[0], 7, 3);
        assert_eq!(va, 0x1400_00001 + 7 + 0x10);
    }

    #[test]
    fn aob_pattern_rejects_empty_or_all_wildcards() {
        assert!(AobPattern::parse("").is_err());
        assert!(AobPattern::parse("?? ??").is_err());
        assert!(AobPattern::parse("ZZ").is_err());
    }
}
