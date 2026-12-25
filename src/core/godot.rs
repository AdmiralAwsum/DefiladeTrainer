use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::core::aob::ResolvedAnchors;
use crate::core::win32::{is_valid_user_ptr, ProcessHandle};

/// Godot 4.7.1 `Variant::Type` discriminants.
#[allow(dead_code)]
pub const VT_NIL: u32 = 0;
pub const VT_BOOL: u32 = 1;
pub const VT_INT: u32 = 2;
pub const VT_FLOAT: u32 = 3;
pub const VT_STRING: u32 = 4;
#[allow(dead_code)]
pub const VT_VECTOR2: u32 = 5;
#[allow(dead_code)]
pub const VT_VECTOR2I: u32 = 6;
#[allow(dead_code)]
pub const VT_VECTOR3: u32 = 9;
pub const VT_STRING_NAME: u32 = 21;
pub const VT_OBJECT: u32 = 24;
pub const VT_DICTIONARY: u32 = 27;
pub const VT_ARRAY: u32 = 28;

pub const VARIANT_SIZE: usize = 24;
const MAX_COW_COUNT: u64 = 1_000_000;
const MAX_LIST_NODES: usize = 50_000;
const MAX_HASHMAP_ELEMS: usize = 20_000;

/// Godot `GDScript` offsets (Godot 4.7.1 x64 MinGW).
const OFF_GDSCRIPT_PATH_CACHE: u64 = 0xF8;
const OFF_GDSCRIPT_BASE: u64 = 0x168;
const OFF_GDSCRIPT_MEMBER_INDICES: u64 = 0x178;
const OFF_GDSCRIPT_STATIC_INDICES: u64 = 0x1C8;
const OFF_GDSCRIPT_STATIC_VARS: u64 = 0x1F8;
const OFF_GDSCRIPT_MEMBER_FUNCTIONS: u64 = 0x228;
const OFF_GDSCRIPT_INSTANCES: u64 = 0x320;
const OFF_GDSCRIPT_FINGERPRINT_START: u64 = OFF_GDSCRIPT_PATH_CACHE;
const GDSCRIPT_FINGERPRINT_LEN: usize = 0x158;

/// Godot `GDScriptFunction` offsets (Godot 4.7.1 x64 MinGW, verified via disassembly).
pub const OFF_GDFN_ARG_COUNT: u64 = 0xF4;
pub const OFF_GDFN_STACK_SIZE: u64 = 0xFC;
pub const OFF_GDFN_CODE_PTR: u64 = 0x348;
pub const OFF_GDFN_DEFAULT_ARG_PTR: u64 = 0x350;
pub const OFF_GDFN_CONSTANTS_PTR: u64 = 0x358;
pub const OFF_GDFN_AOT_FN_PTR: u64 = 0x3D0;

/// Godot `GDScriptLanguage` offsets.
const OFF_LANG_SCRIPT_LIST: u64 = 0x190;

/// Godot `Object` offsets.
#[allow(dead_code)]
const OFF_OBJECT_INSTANCE_ID: u64 = 0x50;
const OFF_OBJECT_SCRIPT_INSTANCE: u64 = 0x60;

/// Godot `GDScriptInstance` offsets.
const OFF_INST_OWNER_ID: u64 = 0x08;
const OFF_INST_OWNER: u64 = 0x10;
const OFF_INST_SCRIPT: u64 = 0x18;
const OFF_INST_MEMBERS: u64 = 0x28;

/// Godot `ArrayPrivate` / `DictionaryPrivate` offsets.
const OFF_ARRAY_DATA_PTR: u64 = 0x10;
const OFF_DICT_HEAD: u64 = 0x20;
const OFF_DICT_NUM_ELEMENTS: u64 = 0x34;

/// Decoded raw 24-byte `Variant`.
#[derive(Debug, Clone, Copy)]
pub struct RawVariant {
    pub vtype: u32,
    pub payload1: u64,
    pub payload2: u64,
}

impl RawVariant {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let vtype = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let payload1 = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let payload2 = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        Self {
            vtype,
            payload1,
            payload2,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        (self.vtype == VT_BOOL).then_some((self.payload1 & 0xFF) != 0)
    }

    pub fn as_i64(&self) -> Option<i64> {
        (self.vtype == VT_INT).then_some(self.payload1 as i64)
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.vtype {
            VT_FLOAT => Some(f64::from_bits(self.payload1)),
            VT_INT => Some((self.payload1 as i64) as f64),
            _ => None,
        }
    }

    pub fn as_object_ptr(&self) -> Option<u64> {
        if self.vtype == VT_OBJECT && is_valid_user_ptr(self.payload2) {
            Some(self.payload2)
        } else {
            None
        }
    }

    pub fn as_array_priv(&self) -> Option<u64> {
        if self.vtype == VT_ARRAY && is_valid_user_ptr(self.payload1) {
            Some(self.payload1)
        } else {
            None
        }
    }

    pub fn as_dict_priv(&self) -> Option<u64> {
        if self.vtype == VT_DICTIONARY && is_valid_user_ptr(self.payload1) {
            Some(self.payload1)
        } else {
            None
        }
    }
}

/// Reads `(refcount, count)` from a Godot `CowData<T>` header located before `data_ptr`.
pub fn read_cow_header(proc: &ProcessHandle, data_ptr: u64) -> Result<(u64, u64), String> {
    if !is_valid_user_ptr(data_ptr) {
        return Err(format!("Invalid CowData pointer: 0x{data_ptr:X}"));
    }
    let refcount = proc.read_val::<u64>(data_ptr - 0x20)?;
    let count = proc.read_val::<u64>(data_ptr - 0x10)?;
    if count > MAX_COW_COUNT {
        return Err(format!("Implausible CowData count: {count}"));
    }
    Ok((refcount, count))
}

/// Decodes a Godot `String` (`char32_t*` CowData pointer).
pub fn read_godot_string(proc: &ProcessHandle, str_ptr: u64) -> Result<String, String> {
    if str_ptr == 0 {
        return Ok(String::new());
    }
    let (_, count) = read_cow_header(proc, str_ptr)?;
    if count <= 1 {
        return Ok(String::new());
    }
    let char_count = (count - 1).min(4096) as usize;
    let raw = proc.read_bytes(str_ptr, char_count * 4)?;
    let mut out = String::with_capacity(char_count);
    for chunk in raw.chunks_exact(4) {
        let cp = u32::from_le_bytes(chunk.try_into().unwrap());
        if cp == 0 {
            break;
        }
        if let Some(ch) = char::from_u32(cp) {
            out.push(ch);
        }
    }
    Ok(out)
}

/// Decodes a Godot `StringName::_Data*` (`+0x08` dynamic `String`, `+0x10` static C string).
pub fn read_string_name(proc: &ProcessHandle, data_ptr: u64) -> Result<String, String> {
    if !is_valid_user_ptr(data_ptr) {
        return Ok(String::new());
    }
    let dyn_str_ptr = proc.read_val::<u64>(data_ptr + 0x08)?;
    if is_valid_user_ptr(dyn_str_ptr) {
        if let Ok(s) = read_godot_string(proc, dyn_str_ptr) {
            if !s.is_empty() {
                return Ok(s);
            }
        }
    }
    let cstr_ptr = proc.read_val::<u64>(data_ptr + 0x10)?;
    if is_valid_user_ptr(cstr_ptr) {
        return proc.read_c_string(cstr_ptr, 512);
    }
    Ok(String::new())
}

/// Reads a `RawVariant` at `addr`.
pub fn read_variant(proc: &ProcessHandle, addr: u64) -> Result<RawVariant, String> {
    let mut buf = [0u8; VARIANT_SIZE];
    proc.read_into(addr, &mut buf)?;
    Ok(RawVariant::from_bytes(&buf))
}

/// Decodes a `String` or `StringName` `RawVariant` into a Rust `String`.
pub fn read_variant_string(proc: &ProcessHandle, var: &RawVariant) -> Result<Option<String>, String> {
    match var.vtype {
        VT_STRING => {
            if var.payload1 == 0 {
                Ok(Some(String::new()))
            } else {
                Ok(Some(read_godot_string(proc, var.payload1)?))
            }
        }
        VT_STRING_NAME => Ok(Some(read_string_name(proc, var.payload1)?)),
        _ => Ok(None),
    }
}

/// Structural snapshot of a `GDScript` header (`0xF8..0x250`) to detect mid-boot reloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScriptFingerprint {
    pub path_ptr: u64,
    pub base_ptr: u64,
    pub member_head: u64,
    pub member_count: u32,
    pub static_head: u64,
    pub static_count: u32,
    pub fn_head: u64,
    pub fn_count: u32,
}

impl ScriptFingerprint {
    /// Decodes a `ScriptFingerprint` from the 344-byte (`0x158`) slice at `script_ptr + 0xF8`.
    pub fn from_header_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < GDSCRIPT_FINGERPRINT_LEN {
            return None;
        }
        let read_u64 = |off: usize| -> u64 {
            u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap())
        };
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
        };
        Some(Self {
            path_ptr: read_u64((OFF_GDSCRIPT_PATH_CACHE - OFF_GDSCRIPT_FINGERPRINT_START) as usize),
            base_ptr: read_u64((OFF_GDSCRIPT_BASE - OFF_GDSCRIPT_FINGERPRINT_START) as usize),
            member_head: read_u64(
                (OFF_GDSCRIPT_MEMBER_INDICES + 0x10 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
            member_count: read_u32(
                (OFF_GDSCRIPT_MEMBER_INDICES + 0x24 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
            static_head: read_u64(
                (OFF_GDSCRIPT_STATIC_INDICES + 0x10 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
            static_count: read_u32(
                (OFF_GDSCRIPT_STATIC_INDICES + 0x24 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
            fn_head: read_u64(
                (OFF_GDSCRIPT_MEMBER_FUNCTIONS + 0x10 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
            fn_count: read_u32(
                (OFF_GDSCRIPT_MEMBER_FUNCTIONS + 0x24 - OFF_GDSCRIPT_FINGERPRINT_START) as usize,
            ),
        })
    }
}

/// Cached reflection metadata for a single `GDScript*`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ScriptMeta {
    pub script_ptr: u64,
    pub path: String,
    pub path_ptr: u64,
    pub fingerprint: ScriptFingerprint,
    pub members: HashMap<String, usize>,
    pub static_vars: HashMap<String, usize>,
    pub functions: HashMap<String, u64>,
}

/// Snapshot of a `GDScriptFunction` object's bytecode, default-arg table, and constants.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct GdScriptFunctionInfo {
    pub fn_ptr: u64,
    pub arg_count: i32,
    pub stack_size: i32,
    pub code_ptr: u64,
    pub code: Vec<i32>,
    pub default_arg_ptr: u64,
    pub default_args: Vec<i32>,
    pub constants_ptr: u64,
    pub constants_raw: Vec<u8>,
    pub aot_fn_ptr: u64,
}

/// Live `GDScriptInstance` snapshot with preloaded `members` buffer for fast batched reads.
#[allow(dead_code)]
pub struct InstanceView {
    pub inst_ptr: u64,
    pub owner_id: u64,
    pub owner_ptr: u64,
    pub script_ptr: u64,
    pub members_ptr: u64,
    pub members_refcount: u64,
    pub members_count: usize,
    members_buf: Vec<u8>,
}

impl InstanceView {
    /// Returns the `RawVariant` for member `name` from the preloaded buffer.
    pub fn get_variant(&self, meta: &ScriptMeta, name: &str) -> Option<RawVariant> {
        let &idx = meta.members.get(name)?;
        if idx >= self.members_count {
            return None;
        }
        let off = idx * VARIANT_SIZE;
        Some(RawVariant::from_bytes(
            &self.members_buf[off..off + VARIANT_SIZE],
        ))
    }

    pub fn get_bool(&self, meta: &ScriptMeta, name: &str) -> Option<bool> {
        self.get_variant(meta, name)?.as_bool()
    }

    pub fn get_i64(&self, meta: &ScriptMeta, name: &str) -> Option<i64> {
        self.get_variant(meta, name)?.as_i64()
    }

    pub fn get_f64(&self, meta: &ScriptMeta, name: &str) -> Option<f64> {
        self.get_variant(meta, name)?.as_f64()
    }

    pub fn get_object_ptr(&self, meta: &ScriptMeta, name: &str) -> Option<u64> {
        self.get_variant(meta, name)?.as_object_ptr()
    }

    pub fn get_array_priv(&self, meta: &ScriptMeta, name: &str) -> Option<u64> {
        self.get_variant(meta, name)?.as_array_priv()
    }

    pub fn get_dict_priv(&self, meta: &ScriptMeta, name: &str) -> Option<u64> {
        self.get_variant(meta, name)?.as_dict_priv()
    }

    /// Writes a `bool` member in-place if `CowData` refcount == 1 and type is `VT_BOOL`.
    pub fn set_bool(
        &mut self,
        proc: &ProcessHandle,
        meta: &ScriptMeta,
        name: &str,
        value: bool,
    ) -> Result<bool, String> {
        let Some(&idx) = meta.members.get(name) else {
            return Ok(false);
        };
        if idx >= self.members_count || self.members_refcount != 1 {
            return Ok(false);
        }
        let off = idx * VARIANT_SIZE;
        let cur = RawVariant::from_bytes(&self.members_buf[off..off + VARIANT_SIZE]);
        if cur.vtype != VT_BOOL {
            return Ok(false);
        }
        if cur.as_bool() == Some(value) {
            return Ok(true);
        }
        let payload = if value { 1u64 } else { 0u64 };
        proc.write_val(self.members_ptr + off as u64 + 8, &payload)?;
        self.members_buf[off + 8..off + 16].copy_from_slice(&payload.to_le_bytes());
        Ok(true)
    }

    /// Writes an `i64` member in-place if `CowData` refcount == 1 and type is `VT_INT`.
    pub fn set_i64(
        &mut self,
        proc: &ProcessHandle,
        meta: &ScriptMeta,
        name: &str,
        value: i64,
    ) -> Result<bool, String> {
        let Some(&idx) = meta.members.get(name) else {
            return Ok(false);
        };
        if idx >= self.members_count || self.members_refcount != 1 {
            return Ok(false);
        }
        let off = idx * VARIANT_SIZE;
        let cur = RawVariant::from_bytes(&self.members_buf[off..off + VARIANT_SIZE]);
        if cur.vtype != VT_INT {
            return Ok(false);
        }
        if cur.as_i64() == Some(value) {
            return Ok(true);
        }
        let bits = value as u64;
        proc.write_val(self.members_ptr + off as u64 + 8, &bits)?;
        self.members_buf[off + 8..off + 16].copy_from_slice(&bits.to_le_bytes());
        Ok(true)
    }

    /// Writes an `f64` member in-place if `CowData` refcount == 1 and type is `VT_FLOAT`.
    pub fn set_f64(
        &mut self,
        proc: &ProcessHandle,
        meta: &ScriptMeta,
        name: &str,
        value: f64,
    ) -> Result<bool, String> {
        let Some(&idx) = meta.members.get(name) else {
            return Ok(false);
        };
        if idx >= self.members_count || self.members_refcount != 1 {
            return Ok(false);
        }
        let off = idx * VARIANT_SIZE;
        let cur = RawVariant::from_bytes(&self.members_buf[off..off + VARIANT_SIZE]);
        if cur.vtype != VT_FLOAT {
            return Ok(false);
        }
        let bits = value.to_bits();
        if cur.payload1 == bits {
            return Ok(true);
        }
        proc.write_val(self.members_ptr + off as u64 + 8, &bits)?;
        self.members_buf[off + 8..off + 16].copy_from_slice(&bits.to_le_bytes());
        Ok(true)
    }
}

/// An entry yielded while walking a Godot `Dictionary`.
#[derive(Debug, Clone, Copy)]
pub struct DictEntry {
    pub elem_ptr: u64,
    pub key: RawVariant,
    pub value: RawVariant,
}

/// High-level Godot 4.7.1 runtime accessor with script reflection caching.
pub struct GodotRuntime {
    scripts_by_ptr: HashMap<u64, ScriptMeta>,
    ptrs_by_path: HashMap<String, Vec<u64>>,
    last_refresh: Option<Instant>,
}

impl GodotRuntime {
    pub fn new() -> Self {
        Self {
            scripts_by_ptr: HashMap::new(),
            ptrs_by_path: HashMap::new(),
            last_refresh: None,
        }
    }

    #[allow(dead_code)]
    pub fn clear_cache(&mut self) {
        self.scripts_by_ptr.clear();
        self.ptrs_by_path.clear();
        self.last_refresh = None;
    }

    /// Refreshes scripts only if cache is empty or `max_age` has elapsed.
    pub fn refresh_scripts_if_stale(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        max_age: Duration,
    ) -> Result<(), String> {
        if !self.ptrs_by_path.is_empty() {
            if let Some(t) = self.last_refresh {
                if t.elapsed() < max_age {
                    return Ok(());
                }
            }
        }
        self.refresh_scripts(proc, anchors)?;
        self.last_refresh = Some(Instant::now());
        Ok(())
    }

    /// Walks `GDScriptLanguage::script_list` and refreshes `ptrs_by_path`.
    pub fn refresh_scripts(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
    ) -> Result<(), String> {
        self.ptrs_by_path.clear();
        let lang = anchors.gdscript_language_singleton;
        if !is_valid_user_ptr(lang) {
            return Err("GDScriptLanguage::singleton is null".to_string());
        }
        let mut curr_node = proc.read_val::<u64>(lang + OFF_LANG_SCRIPT_LIST)?;
        let mut visited = HashSet::new();
        let mut live_ptrs = HashSet::new();
        let mut reparsed = HashSet::new();

        for _ in 0..MAX_LIST_NODES {
            if !is_valid_user_ptr(curr_node) || !visited.insert(curr_node) {
                break;
            }
            let script_ptr = proc.read_val::<u64>(curr_node + 0x08)?;
            let next_node = proc.read_val::<u64>(curr_node + 0x10)?;
            curr_node = next_node;

            if !is_valid_user_ptr(script_ptr) {
                continue;
            }
            live_ptrs.insert(script_ptr);

            let cur_fp = Self::read_script_fingerprint(proc, script_ptr);
            let needs_parse = match self.scripts_by_ptr.get(&script_ptr) {
                Some(meta) => cur_fp.map(|fp| fp != meta.fingerprint).unwrap_or(true),
                None => true,
            };

            if needs_parse {
                if let Ok(meta) = self.parse_script_meta(proc, script_ptr) {
                    reparsed.insert(script_ptr);
                    if !meta.path.is_empty() {
                        self.ptrs_by_path
                            .entry(meta.path.clone())
                            .or_default()
                            .push(script_ptr);
                        self.scripts_by_ptr.insert(script_ptr, meta);
                    }
                }
            } else if let Some(meta) = self.scripts_by_ptr.get(&script_ptr) {
                if !meta.path.is_empty() {
                    self.ptrs_by_path
                        .entry(meta.path.clone())
                        .or_default()
                        .push(script_ptr);
                }
            }
        }

        self.scripts_by_ptr.retain(|k, _| live_ptrs.contains(k));

        // Propagate base script reloads so derived scripts inherit newly populated members.
        let mut all_reparsed = reparsed.clone();
        let mut pending_bases = reparsed;
        for _ in 0..8 {
            if pending_bases.is_empty() {
                break;
            }
            let derived: Vec<u64> = self
                .scripts_by_ptr
                .iter()
                .filter(|(ptr, meta)| {
                    !all_reparsed.contains(*ptr)
                        && pending_bases.contains(&meta.fingerprint.base_ptr)
                })
                .map(|(&ptr, _)| ptr)
                .collect();
            if derived.is_empty() {
                break;
            }
            let mut next_bases = HashSet::new();
            for dptr in derived {
                if let Ok(meta) = self.parse_script_meta(proc, dptr) {
                    self.scripts_by_ptr.insert(dptr, meta);
                    all_reparsed.insert(dptr);
                    next_bases.insert(dptr);
                }
            }
            pending_bases = next_bases;
        }

        self.last_refresh = Some(Instant::now());
        Ok(())
    }

    /// Returns cached metadata for an exact script path (if loaded).
    pub fn script_ptrs(&self, exact_path: &str) -> &[u64] {
        self.ptrs_by_path
            .get(exact_path)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn script_meta(&self, script_ptr: u64) -> Option<&ScriptMeta> {
        self.scripts_by_ptr.get(&script_ptr)
    }

    /// Checks whether a script path is currently loaded.
    pub fn has_script(&self, exact_path: &str) -> bool {
        !self.script_ptrs(exact_path).is_empty()
    }

    /// Looks up a member/static `GDScriptFunction*` on `exact_path` by function name.
    pub fn find_function_ptr(&self, exact_path: &str, fn_name: &str) -> Option<u64> {
        for &script_ptr in self.script_ptrs(exact_path) {
            if let Some(meta) = self.scripts_by_ptr.get(&script_ptr) {
                if let Some(&fn_ptr) = meta.functions.get(fn_name) {
                    if is_valid_user_ptr(fn_ptr) {
                        return Some(fn_ptr);
                    }
                }
            }
        }
        None
    }

    /// Enumerates all live `GDScriptInstance` objects belonging to `exact_path`.
    pub fn instances_of(
        &self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        exact_path: &str,
    ) -> Vec<(u64, InstanceView)> {
        let mut out = Vec::new();
        for &script_ptr in self.script_ptrs(exact_path) {
            let Ok(mut node) = proc.read_val::<u64>(script_ptr + OFF_GDSCRIPT_INSTANCES) else {
                continue;
            };
            let mut visited = HashSet::new();
            for _ in 0..MAX_LIST_NODES {
                if !is_valid_user_ptr(node) || !visited.insert(node) {
                    break;
                }
                let Ok(inst_ptr) = proc.read_val::<u64>(node + 0x08) else {
                    break;
                };
                let Ok(next_node) = proc.read_val::<u64>(node + 0x10) else {
                    break;
                };
                node = next_node;

                if let Some(view) = self.read_instance_view(proc, anchors, inst_ptr, Some(script_ptr)) {
                    out.push((script_ptr, view));
                }
            }
        }
        out
    }

    /// Resolves an `Object*` (from `VT_OBJECT` payload2) into a verified `GDScriptInstance` + `ScriptMeta`.
    pub fn resolve_object_instance(
        &mut self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        obj_ptr: u64,
    ) -> Option<(u64, InstanceView)> {
        if !is_valid_user_ptr(obj_ptr) {
            return None;
        }
        let inst_ptr = proc.read_val::<u64>(obj_ptr + OFF_OBJECT_SCRIPT_INSTANCE).ok()?;
        let view = self.read_instance_view(proc, anchors, inst_ptr, None)?;
        let cur_fp = Self::read_script_fingerprint(proc, view.script_ptr);
        let needs_parse = match self.scripts_by_ptr.get(&view.script_ptr) {
            Some(meta) => cur_fp.map(|fp| fp != meta.fingerprint).unwrap_or(true),
            None => true,
        };
        if needs_parse {
            if let Ok(meta) = self.parse_script_meta(proc, view.script_ptr) {
                self.scripts_by_ptr.insert(view.script_ptr, meta);
            } else if !self.scripts_by_ptr.contains_key(&view.script_ptr) {
                return None;
            }
        }
        Some((view.script_ptr, view))
    }

    /// Reads an `Object`'s `_instance_id` at `Object + 0x50`.
    #[allow(dead_code)]
    pub fn read_object_id(proc: &ProcessHandle, obj_ptr: u64) -> Option<u64> {
        if !is_valid_user_ptr(obj_ptr) {
            return None;
        }
        proc.read_val::<u64>(obj_ptr + OFF_OBJECT_INSTANCE_ID).ok()
    }

    /// Reads a static variable `RawVariant` on `exact_path` by variable name.
    pub fn read_static_var(
        &self,
        proc: &ProcessHandle,
        exact_path: &str,
        var_name: &str,
    ) -> Option<(u64, RawVariant)> {
        for &script_ptr in self.script_ptrs(exact_path) {
            let meta = self.scripts_by_ptr.get(&script_ptr)?;
            let Some(&idx) = meta.static_vars.get(var_name) else {
                continue;
            };
            let data_ptr = proc.read_val::<u64>(script_ptr + OFF_GDSCRIPT_STATIC_VARS).ok()?;
            let (_, count) = read_cow_header(proc, data_ptr).ok()?;
            if (idx as u64) >= count {
                continue;
            }
            let slot_addr = data_ptr + (idx * VARIANT_SIZE) as u64;
            let var = read_variant(proc, slot_addr).ok()?;
            return Some((slot_addr, var));
        }
        None
    }

    /// Writes a `bool` static variable on `exact_path` if `CowData` refcount == 1 and type is `VT_BOOL`.
    pub fn write_static_bool(
        &self,
        proc: &ProcessHandle,
        exact_path: &str,
        var_name: &str,
        value: bool,
    ) -> Result<bool, String> {
        for &script_ptr in self.script_ptrs(exact_path) {
            let Some(meta) = self.scripts_by_ptr.get(&script_ptr) else {
                continue;
            };
            let Some(&idx) = meta.static_vars.get(var_name) else {
                continue;
            };
            let data_ptr = proc.read_val::<u64>(script_ptr + OFF_GDSCRIPT_STATIC_VARS)?;
            let (rc, count) = read_cow_header(proc, data_ptr)?;
            if rc != 1 || (idx as u64) >= count {
                return Ok(false);
            }
            let slot_addr = data_ptr + (idx * VARIANT_SIZE) as u64;
            let var = read_variant(proc, slot_addr)?;
            if var.vtype != VT_BOOL {
                return Ok(false);
            }
            if var.as_bool() == Some(value) {
                return Ok(true);
            }
            let payload = if value { 1u64 } else { 0u64 };
            proc.write_val(slot_addr + 8, &payload)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Writes an `i64` static variable on `exact_path` if `CowData` refcount == 1 and type is `VT_INT`.
    pub fn write_static_i64(
        &self,
        proc: &ProcessHandle,
        exact_path: &str,
        var_name: &str,
        value: i64,
    ) -> Result<bool, String> {
        for &script_ptr in self.script_ptrs(exact_path) {
            let Some(meta) = self.scripts_by_ptr.get(&script_ptr) else {
                continue;
            };
            let Some(&idx) = meta.static_vars.get(var_name) else {
                continue;
            };
            let data_ptr = proc.read_val::<u64>(script_ptr + OFF_GDSCRIPT_STATIC_VARS)?;
            let (rc, count) = read_cow_header(proc, data_ptr)?;
            if rc != 1 || (idx as u64) >= count {
                return Ok(false);
            }
            let slot_addr = data_ptr + (idx * VARIANT_SIZE) as u64;
            let var = read_variant(proc, slot_addr)?;
            if var.vtype != VT_INT {
                return Ok(false);
            }
            if var.as_i64() == Some(value) {
                return Ok(true);
            }
            let bits = value as u64;
            proc.write_val(slot_addr + 8, &bits)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn read_instance_view(
        &self,
        proc: &ProcessHandle,
        anchors: &ResolvedAnchors,
        inst_ptr: u64,
        expected_script: Option<u64>,
    ) -> Option<InstanceView> {
        if !is_valid_user_ptr(inst_ptr) {
            return None;
        }
        let vtable = proc.read_val::<u64>(inst_ptr).ok()?;
        if vtable != anchors.gdscript_instance_vtable {
            return None;
        }
        let script_ptr = proc.read_val::<u64>(inst_ptr + OFF_INST_SCRIPT).ok()?;
        if let Some(exp) = expected_script {
            if script_ptr != exp {
                return None;
            }
        } else if !is_valid_user_ptr(script_ptr) {
            return None;
        }

        let owner_id = proc.read_val::<u64>(inst_ptr + OFF_INST_OWNER_ID).ok()?;
        let owner_ptr = proc.read_val::<u64>(inst_ptr + OFF_INST_OWNER).ok()?;
        let members_ptr = proc.read_val::<u64>(inst_ptr + OFF_INST_MEMBERS).ok()?;

        let (members_refcount, members_count, members_buf) = if is_valid_user_ptr(members_ptr) {
            let (rc, cnt) = read_cow_header(proc, members_ptr).ok()?;
            let cnt_usize = (cnt as usize).min(4096);
            let buf = if cnt_usize > 0 {
                proc.read_bytes(members_ptr, cnt_usize * VARIANT_SIZE).ok()?
            } else {
                Vec::new()
            };
            (rc, cnt_usize, buf)
        } else {
            (0, 0, Vec::new())
        };

        Some(InstanceView {
            inst_ptr,
            owner_id,
            owner_ptr,
            script_ptr,
            members_ptr,
            members_refcount,
            members_count,
            members_buf,
        })
    }

    fn read_script_fingerprint(
        proc: &ProcessHandle,
        script_ptr: u64,
    ) -> Result<ScriptFingerprint, String> {
        let header = proc.read_bytes(
            script_ptr + OFF_GDSCRIPT_FINGERPRINT_START,
            GDSCRIPT_FINGERPRINT_LEN,
        )?;
        ScriptFingerprint::from_header_bytes(&header)
            .ok_or_else(|| "Short GDScript header read".to_string())
    }

    fn parse_script_meta(&self, proc: &ProcessHandle, script_ptr: u64) -> Result<ScriptMeta, String> {
        let fingerprint = Self::read_script_fingerprint(proc, script_ptr)?;
        let path_ptr = fingerprint.path_ptr;
        let path = read_godot_string(proc, path_ptr)?;

        let mut members = Self::read_member_hashmap(proc, script_ptr + OFF_GDSCRIPT_MEMBER_INDICES)?;
        // Walk base script chain in case derived script omits inherited entries.
        let mut base_ptr = fingerprint.base_ptr;
        let mut seen = HashSet::new();
        seen.insert(script_ptr);
        for _ in 0..8 {
            if !is_valid_user_ptr(base_ptr) || !seen.insert(base_ptr) {
                break;
            }
            if let Ok(base_members) =
                Self::read_member_hashmap(proc, base_ptr + OFF_GDSCRIPT_MEMBER_INDICES)
            {
                for (k, v) in base_members {
                    members.entry(k).or_insert(v);
                }
            }
            base_ptr = proc.read_val::<u64>(base_ptr + OFF_GDSCRIPT_BASE).unwrap_or(0);
        }

        let static_vars =
            Self::read_member_hashmap(proc, script_ptr + OFF_GDSCRIPT_STATIC_INDICES)?;
        let functions =
            Self::read_pointer_hashmap(proc, script_ptr + OFF_GDSCRIPT_MEMBER_FUNCTIONS)
                .unwrap_or_default();

        Ok(ScriptMeta {
            script_ptr,
            path,
            path_ptr,
            fingerprint,
            members,
            static_vars,
            functions,
        })
    }

    fn read_pointer_hashmap(
        proc: &ProcessHandle,
        map_addr: u64,
    ) -> Result<HashMap<String, u64>, String> {
        let head = proc.read_val::<u64>(map_addr + 0x10)?;
        let num_elements = proc.read_val::<u32>(map_addr + 0x24)? as usize;
        if num_elements > MAX_HASHMAP_ELEMS {
            return Err(format!("Implausible pointer HashMap count: {num_elements}"));
        }
        let mut out = HashMap::with_capacity(num_elements);
        let mut curr = head;
        let mut visited = HashSet::new();

        for _ in 0..num_elements {
            if !is_valid_user_ptr(curr) || !visited.insert(curr) {
                break;
            }
            let next = proc.read_val::<u64>(curr)?;
            let key_sn = proc.read_val::<u64>(curr + 0x10)?;
            let ptr_val = proc.read_val::<u64>(curr + 0x18)?;
            if is_valid_user_ptr(ptr_val) {
                if let Ok(name) = read_string_name(proc, key_sn) {
                    if !name.is_empty() {
                        out.insert(name, ptr_val);
                    }
                }
            }
            curr = next;
        }
        Ok(out)
    }

    fn read_member_hashmap(
        proc: &ProcessHandle,
        map_addr: u64,
    ) -> Result<HashMap<String, usize>, String> {
        let head = proc.read_val::<u64>(map_addr + 0x10)?;
        let num_elements = proc.read_val::<u32>(map_addr + 0x24)? as usize;
        if num_elements > MAX_HASHMAP_ELEMS {
            return Err(format!("Implausible MemberInfo HashMap count: {num_elements}"));
        }
        let mut out = HashMap::with_capacity(num_elements);
        let mut curr = head;
        let mut visited = HashSet::new();

        for _ in 0..num_elements {
            if !is_valid_user_ptr(curr) || !visited.insert(curr) {
                break;
            }
            let next = proc.read_val::<u64>(curr)?;
            let key_sn = proc.read_val::<u64>(curr + 0x10)?;
            let index = proc.read_val::<i32>(curr + 0x18)?;
            if index >= 0 {
                if let Ok(name) = read_string_name(proc, key_sn) {
                    if !name.is_empty() {
                        out.insert(name, index as usize);
                    }
                }
            }
            curr = next;
        }
        Ok(out)
    }
}

/// Reads a `GDScriptFunction` structure (bytecode words, default args, and constants).
pub fn read_function_info(
    proc: &ProcessHandle,
    fn_ptr: u64,
) -> Result<GdScriptFunctionInfo, String> {
    if !is_valid_user_ptr(fn_ptr) {
        return Err(format!("Invalid GDScriptFunction ptr: 0x{fn_ptr:X}"));
    }
    let arg_count = proc.read_val::<i32>(fn_ptr + OFF_GDFN_ARG_COUNT)?;
    let stack_size = proc.read_val::<i32>(fn_ptr + OFF_GDFN_STACK_SIZE)?;
    let code_ptr = proc.read_val::<u64>(fn_ptr + OFF_GDFN_CODE_PTR)?;
    let default_arg_ptr = proc.read_val::<u64>(fn_ptr + OFF_GDFN_DEFAULT_ARG_PTR)?;
    let constants_ptr = proc.read_val::<u64>(fn_ptr + OFF_GDFN_CONSTANTS_PTR)?;
    let aot_fn_ptr = proc.read_val::<u64>(fn_ptr + OFF_GDFN_AOT_FN_PTR).unwrap_or(0);

    if !is_valid_user_ptr(code_ptr) {
        return Err(format!("Invalid GDScriptFunction _code_ptr: 0x{code_ptr:X}"));
    }
    let (_, code_count) = read_cow_header(proc, code_ptr)?;
    if code_count == 0 || code_count > 32_768 {
        return Err(format!("Implausible bytecode length: {code_count}"));
    }
    let code_bytes = proc.read_bytes(code_ptr, code_count as usize * 4)?;
    let code = code_bytes
        .chunks_exact(4)
        .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
        .collect();

    let default_args = if is_valid_user_ptr(default_arg_ptr) {
        let (_, def_count) = read_cow_header(proc, default_arg_ptr)?;
        if def_count > 64 {
            return Err(format!("Implausible default_args count: {def_count}"));
        }
        if def_count > 0 {
            let def_bytes = proc.read_bytes(default_arg_ptr, def_count as usize * 4)?;
            def_bytes
                .chunks_exact(4)
                .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let constants_raw = if is_valid_user_ptr(constants_ptr) {
        let (_, const_count) = read_cow_header(proc, constants_ptr)?;
        if const_count > 2048 {
            return Err(format!("Implausible constants count: {const_count}"));
        }
        if const_count > 0 {
            proc.read_bytes(constants_ptr, const_count as usize * VARIANT_SIZE)?
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(GdScriptFunctionInfo {
        fn_ptr,
        arg_count,
        stack_size,
        code_ptr,
        code,
        default_arg_ptr,
        default_args,
        constants_ptr,
        constants_raw,
        aot_fn_ptr,
    })
}

/// Returns the element count of a Godot `Array` (`ArrayPrivate*`) without reading every element.
pub fn read_array_len(proc: &ProcessHandle, array_priv: u64) -> usize {
    if !is_valid_user_ptr(array_priv) {
        return 0;
    }
    let Ok(data_ptr) = proc.read_val::<u64>(array_priv + OFF_ARRAY_DATA_PTR) else {
        return 0;
    };
    if data_ptr == 0 {
        return 0;
    }
    read_cow_header(proc, data_ptr)
        .map(|(_, count)| (count as usize).min(4096))
        .unwrap_or(0)
}

/// Reads an entire Godot `Array` (`ArrayPrivate*`) into `(data_ptr, refcount, Vec<RawVariant>)`.
pub fn read_array_variants(
    proc: &ProcessHandle,
    array_priv: u64,
) -> Result<(u64, u64, Vec<RawVariant>), String> {
    if !is_valid_user_ptr(array_priv) {
        return Err(format!("Invalid ArrayPrivate ptr: 0x{array_priv:X}"));
    }
    let data_ptr = proc.read_val::<u64>(array_priv + OFF_ARRAY_DATA_PTR)?;
    if data_ptr == 0 {
        return Ok((0, 0, Vec::new()));
    }
    let (rc, count) = read_cow_header(proc, data_ptr)?;
    if count == 0 {
        return Ok((data_ptr, rc, Vec::new()));
    }
    let len = (count as usize).min(4096);
    let raw = proc.read_bytes(data_ptr, len * VARIANT_SIZE)?;
    let mut vars = Vec::with_capacity(len);
    for chunk in raw.chunks_exact(VARIANT_SIZE) {
        vars.push(RawVariant::from_bytes(chunk));
    }
    Ok((data_ptr, rc, vars))
}

/// Writes an `f64` to element `index` of a Godot `Array[FLOAT]` if `CowData` refcount == 1.
pub fn write_array_f64(
    proc: &ProcessHandle,
    array_priv: u64,
    index: usize,
    value: f64,
) -> Result<bool, String> {
    let (data_ptr, rc, vars) = read_array_variants(proc, array_priv)?;
    if rc != 1 || index >= vars.len() {
        return Ok(false);
    }
    if vars[index].vtype != VT_FLOAT {
        return Ok(false);
    }
    let bits = value.to_bits();
    if vars[index].payload1 == bits {
        return Ok(true);
    }
    proc.write_val(data_ptr + (index * VARIANT_SIZE) as u64 + 8, &bits)?;
    Ok(true)
}

/// Writes a `bool` to element `index` of a Godot `Array[BOOL]` if `CowData` refcount == 1.
pub fn write_array_bool(
    proc: &ProcessHandle,
    array_priv: u64,
    index: usize,
    value: bool,
) -> Result<bool, String> {
    let (data_ptr, rc, vars) = read_array_variants(proc, array_priv)?;
    if rc != 1 || index >= vars.len() {
        return Ok(false);
    }
    if vars[index].vtype != VT_BOOL {
        return Ok(false);
    }
    if vars[index].as_bool() == Some(value) {
        return Ok(true);
    }
    let payload = if value { 1u64 } else { 0u64 };
    proc.write_val(data_ptr + (index * VARIANT_SIZE) as u64 + 8, &payload)?;
    Ok(true)
}

/// Writes an `i64` to element `index` of a Godot `Array[INT]` if `CowData` refcount == 1.
pub fn write_array_i64(
    proc: &ProcessHandle,
    array_priv: u64,
    index: usize,
    value: i64,
) -> Result<bool, String> {
    let (data_ptr, rc, vars) = read_array_variants(proc, array_priv)?;
    if rc != 1 || index >= vars.len() {
        return Ok(false);
    }
    if vars[index].vtype != VT_INT {
        return Ok(false);
    }
    if vars[index].as_i64() == Some(value) {
        return Ok(true);
    }
    let bits = value as u64;
    proc.write_val(data_ptr + (index * VARIANT_SIZE) as u64 + 8, &bits)?;
    Ok(true)
}

/// Reads all entries from a Godot `Dictionary` (`DictionaryPrivate*`).
pub fn read_dict_entries(
    proc: &ProcessHandle,
    dict_priv: u64,
) -> Result<Vec<DictEntry>, String> {
    if !is_valid_user_ptr(dict_priv) {
        return Err(format!("Invalid DictionaryPrivate ptr: 0x{dict_priv:X}"));
    }
    let head = proc.read_val::<u64>(dict_priv + OFF_DICT_HEAD)?;
    let num_elements = proc.read_val::<u32>(dict_priv + OFF_DICT_NUM_ELEMENTS)? as usize;
    if num_elements > MAX_HASHMAP_ELEMS {
        return Err(format!("Implausible Dictionary count: {num_elements}"));
    }
    let mut entries = Vec::with_capacity(num_elements);
    let mut curr = head;
    let mut visited = HashSet::new();

    for _ in 0..num_elements {
        if !is_valid_user_ptr(curr) || !visited.insert(curr) {
            break;
        }
        let mut buf = [0u8; 0x40];
        proc.read_into(curr, &mut buf)?;
        let next = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let key = RawVariant::from_bytes(&buf[0x10..0x10 + VARIANT_SIZE]);
        let value = RawVariant::from_bytes(&buf[0x28..0x28 + VARIANT_SIZE]);
        entries.push(DictEntry {
            elem_ptr: curr,
            key,
            value,
        });
        curr = next;
    }
    Ok(entries)
}

/// Updates the `FLOAT` value of a `Dictionary` `HashMapElement` in-place at `elem_ptr + 0x28`,
/// re-verifying the slot type immediately before writing to guard against concurrent Dict mutations.
pub fn write_dict_entry_f64(
    proc: &ProcessHandle,
    entry: &DictEntry,
    value: f64,
) -> Result<bool, String> {
    if entry.value.vtype != VT_FLOAT {
        return Ok(false);
    }
    let bits = value.to_bits();
    if entry.value.payload1 == bits {
        return Ok(true);
    }
    let fresh = read_variant(proc, entry.elem_ptr + 0x28)?;
    if fresh.vtype != VT_FLOAT {
        return Ok(false);
    }
    proc.write_val(entry.elem_ptr + 0x28 + 8, &bits)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_variant_decodes_scalars() {
        let mut buf = [0u8; VARIANT_SIZE];
        buf[0..4].copy_from_slice(&VT_FLOAT.to_le_bytes());
        buf[8..16].copy_from_slice(&123.5_f64.to_bits().to_le_bytes());
        let rv = RawVariant::from_bytes(&buf);
        assert_eq!(rv.as_f64(), Some(123.5));
        assert_eq!(rv.as_i64(), None);

        buf[0..4].copy_from_slice(&VT_BOOL.to_le_bytes());
        buf[8..16].copy_from_slice(&1_u64.to_le_bytes());
        let rb = RawVariant::from_bytes(&buf);
        assert_eq!(rb.as_bool(), Some(true));
    }

    #[test]
    fn script_fingerprint_decodes_offsets_and_detects_mid_boot_reload() {
        let mut hdr = vec![0u8; GDSCRIPT_FINGERPRINT_LEN];
        hdr[0x00..0x08].copy_from_slice(&0x1111_2222_3333_4444_u64.to_le_bytes());
        let fp_boot = ScriptFingerprint::from_header_bytes(&hdr).expect("boot fingerprint");
        assert_eq!(fp_boot.path_ptr, 0x1111_2222_3333_4444);
        assert_eq!(fp_boot.base_ptr, 0);
        assert_eq!(fp_boot.member_head, 0);
        assert_eq!(fp_boot.member_count, 0);
        assert_eq!(fp_boot.static_head, 0);
        assert_eq!(fp_boot.static_count, 0);
        assert_eq!(fp_boot.fn_head, 0);
        assert_eq!(fp_boot.fn_count, 0);

        // Simulate GDScript::reload() populating base, member, static, and function tables.
        hdr[0x70..0x78].copy_from_slice(&0xAAAA_0000_0000_0001_u64.to_le_bytes());
        hdr[0x90..0x98].copy_from_slice(&0xBBBB_0000_0000_0002_u64.to_le_bytes());
        hdr[0xA4..0xA8].copy_from_slice(&49_u32.to_le_bytes());
        hdr[0xE0..0xE8].copy_from_slice(&0xCCCC_0000_0000_0003_u64.to_le_bytes());
        hdr[0xF4..0xF8].copy_from_slice(&23_u32.to_le_bytes());
        hdr[0x140..0x148].copy_from_slice(&0xDDDD_0000_0000_0004_u64.to_le_bytes());
        hdr[0x154..0x158].copy_from_slice(&17_u32.to_le_bytes());

        let fp_loaded = ScriptFingerprint::from_header_bytes(&hdr).expect("loaded fingerprint");
        assert_eq!(fp_loaded.path_ptr, 0x1111_2222_3333_4444);
        assert_eq!(fp_loaded.base_ptr, 0xAAAA_0000_0000_0001);
        assert_eq!(fp_loaded.member_head, 0xBBBB_0000_0000_0002);
        assert_eq!(fp_loaded.member_count, 49);
        assert_eq!(fp_loaded.static_head, 0xCCCC_0000_0000_0003);
        assert_eq!(fp_loaded.static_count, 23);
        assert_eq!(fp_loaded.fn_head, 0xDDDD_0000_0000_0004);
        assert_eq!(fp_loaded.fn_count, 17);
        assert_ne!(fp_boot, fp_loaded);
        assert!(ScriptFingerprint::from_header_bytes(&hdr[..GDSCRIPT_FINGERPRINT_LEN - 1]).is_none());
    }
}
