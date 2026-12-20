use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, VirtualProtectEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
    PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// Minimum plausible user-mode virtual address on Windows x64.
pub const MIN_USER_ADDR: u64 = 0x1_0000;
/// Maximum plausible user-mode virtual address on Windows x64.
pub const MAX_USER_ADDR: u64 = 0x0000_8000_0000_0000;

/// Checks whether `addr` falls within the Windows x64 user-mode address range.
#[inline]
pub fn is_valid_user_ptr(addr: u64) -> bool {
    addr >= MIN_USER_ADDR && addr < MAX_USER_ADDR
}

/// Metadata for a discovered running process.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
}

/// Metadata for a loaded module in a remote process.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ModuleInfo {
    pub base: u64,
    pub size: usize,
    pub name: String,
}

/// RAII wrapper around a Win32 process `HANDLE`.
pub struct ProcessHandle {
    handle: HANDLE,
    pid: u32,
}

unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl ProcessHandle {
    /// Opens an existing process with read/write/query/operation rights.
    pub fn open(pid: u32) -> Result<Self, String> {
        let access = PROCESS_VM_READ
            | PROCESS_VM_WRITE
            | PROCESS_VM_OPERATION
            | PROCESS_QUERY_INFORMATION
            | PROCESS_SYNCHRONIZE;
        let handle = unsafe { OpenProcess(access, false, pid) }
            .map_err(|e| format!("OpenProcess(pid={pid}) failed: {e}"))?;
        if handle.is_invalid() {
            return Err(format!("OpenProcess(pid={pid}) returned invalid handle"));
        }
        Ok(Self { handle, pid })
    }

    /// Returns the process ID associated with this handle.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Checks whether the target process is still running.
    pub fn is_alive(&self) -> bool {
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(self.handle, &mut exit_code) };
        ok.is_ok() && exit_code == STILL_ACTIVE.0 as u32
    }

    /// Reads exact bytes from `addr` into `buf`.
    pub fn read_into(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        if buf.is_empty() {
            return Ok(());
        }
        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid read address: 0x{addr:X}"));
        }
        let mut bytes_read: usize = 0;
        unsafe {
            ReadProcessMemory(
                self.handle,
                addr as *const c_void,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                Some(&mut bytes_read),
            )
        }
        .map_err(|e| format!("ReadProcessMemory(0x{addr:X}, len={}) failed: {e}", buf.len()))?;
        if bytes_read != buf.len() {
            return Err(format!(
                "Short read at 0x{addr:X}: expected {}, got {bytes_read}",
                buf.len()
            ));
        }
        Ok(())
    }

    /// Reads `len` bytes from `addr` into a newly allocated buffer.
    pub fn read_bytes(&self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; len];
        self.read_into(addr, &mut buf)?;
        Ok(buf)
    }

    /// Reads a large memory region in chunks, zero-filling any isolated unreadable pages.
    pub fn read_bytes_chunked(&self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        const CHUNK_SIZE: usize = 4 * 1024 * 1024;
        const PAGE_SIZE: usize = 4096;

        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid chunked read address: 0x{addr:X}"));
        }
        let mut out = vec![0u8; len];
        let mut offset = 0usize;
        let mut any_page_read = false;

        while offset < len {
            let chunk_len = (len - offset).min(CHUNK_SIZE);
            let target = addr + offset as u64;
            if self.read_into(target, &mut out[offset..offset + chunk_len]).is_ok() {
                any_page_read = true;
            } else {
                // Fall back to page-by-page reads so a single guard page does not abort the scan.
                let mut page_off = 0usize;
                while page_off < chunk_len {
                    let page_len = (chunk_len - page_off).min(PAGE_SIZE);
                    let page_slice = &mut out[offset + page_off..offset + page_off + page_len];
                    if self.read_into(target + page_off as u64, page_slice).is_ok() {
                        any_page_read = true;
                    }
                    page_off += page_len;
                }
            }
            offset += chunk_len;
        }

        if !any_page_read && len > 0 {
            return Err(format!(
                "Failed to read any pages in range 0x{addr:X}..0x{:X}",
                addr + len as u64
            ));
        }
        Ok(out)
    }

    /// Reads a POD value `T` from remote memory.
    pub fn read_val<T: Copy>(&self, addr: u64) -> Result<T, String> {
        let mut val: T = unsafe { zeroed() };
        let slice = unsafe {
            std::slice::from_raw_parts_mut(&mut val as *mut T as *mut u8, size_of::<T>())
        };
        self.read_into(addr, slice)?;
        Ok(val)
    }

    /// Reads a NUL-terminated UTF-8/ASCII C string from remote memory.
    pub fn read_c_string(&self, addr: u64, max_len: usize) -> Result<String, String> {
        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid C-string address: 0x{addr:X}"));
        }
        let mut bytes = Vec::with_capacity(max_len.min(256));
        let step = 64usize;
        let mut off = 0usize;
        while off < max_len {
            let to_read = (max_len - off).min(step);
            let mut chunk = vec![0u8; to_read];
            if self.read_into(addr + off as u64, &mut chunk).is_err() {
                if off == 0 {
                    // Try byte-by-byte at start in case near end of page.
                    for i in 0..to_read {
                        let Ok(b) = self.read_val::<u8>(addr + i as u64) else {
                            break;
                        };
                        if b == 0 {
                            return Ok(String::from_utf8_lossy(&bytes).into_owned());
                        }
                        bytes.push(b);
                    }
                }
                break;
            }
            if let Some(nul_pos) = chunk.iter().position(|&b| b == 0) {
                bytes.extend_from_slice(&chunk[..nul_pos]);
                return Ok(String::from_utf8_lossy(&bytes).into_owned());
            }
            bytes.extend_from_slice(&chunk);
            off += to_read;
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Writes `data` to remote memory at `addr`.
    pub fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid write address: 0x{addr:X}"));
        }
        let mut written: usize = 0;
        unsafe {
            WriteProcessMemory(
                self.handle,
                addr as *const c_void,
                data.as_ptr() as *const c_void,
                data.len(),
                Some(&mut written),
            )
        }
        .map_err(|e| format!("WriteProcessMemory(0x{addr:X}, len={}) failed: {e}", data.len()))?;
        if written != data.len() {
            return Err(format!(
                "Short write at 0x{addr:X}: expected {}, got {written}",
                data.len()
            ));
        }
        Ok(())
    }

    /// Writes a POD value `T` to remote memory.
    pub fn write_val<T: Copy>(&self, addr: u64, val: &T) -> Result<(), String> {
        let slice =
            unsafe { std::slice::from_raw_parts(val as *const T as *const u8, size_of::<T>()) };
        self.write_bytes(addr, slice)
    }

    /// Changes memory protection on `[addr, addr + size)` and returns the previous protection.
    #[allow(dead_code)]
    pub fn virtual_protect(
        &self,
        addr: u64,
        size: usize,
        new_protect: PAGE_PROTECTION_FLAGS,
    ) -> Result<PAGE_PROTECTION_FLAGS, String> {
        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid VirtualProtectEx address: 0x{addr:X}"));
        }
        let mut old_protect = PAGE_PROTECTION_FLAGS(0);
        unsafe {
            VirtualProtectEx(
                self.handle,
                addr as *const c_void,
                size,
                new_protect,
                &mut old_protect,
            )
        }
        .map_err(|e| format!("VirtualProtectEx(0x{addr:X}, size={size}) failed: {e}"))?;
        Ok(old_protect)
    }

    /// Temporarily makes `[addr, addr + data.len())` writable, writes `data`, and restores protection.
    #[allow(dead_code)]
    pub fn write_protected(&self, addr: u64, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let old = self.virtual_protect(addr, data.len(), PAGE_EXECUTE_READWRITE)?;
        let write_res = self.write_bytes(addr, data);
        let _ = self.virtual_protect(addr, data.len(), old);
        write_res
    }

    /// Allocates committed virtual memory in the remote process.
    #[allow(dead_code)]
    pub fn virtual_alloc(
        &self,
        size: usize,
        protect: PAGE_PROTECTION_FLAGS,
    ) -> Result<u64, String> {
        let ptr = unsafe {
            VirtualAllocEx(
                self.handle,
                None,
                size,
                MEM_COMMIT | MEM_RESERVE,
                protect,
            )
        };
        if ptr.is_null() {
            return Err(format!("VirtualAllocEx(size={size}) returned null"));
        }
        Ok(ptr as u64)
    }

    /// Allocates read-write virtual memory in the remote process.
    pub fn alloc_rw(&self, size: usize) -> Result<u64, String> {
        self.virtual_alloc(size, PAGE_READWRITE)
    }

    /// Frees a remote allocation previously created with `virtual_alloc`.
    pub fn virtual_free(&self, addr: u64) -> Result<(), String> {
        if !is_valid_user_ptr(addr) {
            return Err(format!("Invalid VirtualFreeEx address: 0x{addr:X}"));
        }
        unsafe { VirtualFreeEx(self.handle, addr as *mut c_void, 0, MEM_RELEASE) }
            .map_err(|e| format!("VirtualFreeEx(0x{addr:X}) failed: {e}"))
    }

    /// Parses the remote PE header at `module_base` and locates the `.text` section `(va, virtual_size)`.
    pub fn parse_pe_text_section(&self, module_base: u64) -> Result<(u64, usize), String> {
        let dos_magic: u16 = self.read_val(module_base)?;
        if dos_magic != 0x5A4D {
            return Err(format!("Invalid DOS signature at 0x{module_base:X}: 0x{dos_magic:04X}"));
        }
        let e_lfanew: i32 = self.read_val(module_base + 0x3C)?;
        if e_lfanew <= 0 || e_lfanew > 0x10000 {
            return Err(format!("Invalid e_lfanew: {e_lfanew}"));
        }
        let pe_hdr = module_base + e_lfanew as u64;
        let pe_sig: u32 = self.read_val(pe_hdr)?;
        if pe_sig != 0x0000_4550 {
            return Err(format!("Invalid PE signature at 0x{pe_hdr:X}: 0x{pe_sig:08X}"));
        }

        // IMAGE_FILE_HEADER starts at pe_hdr + 4 (20 bytes).
        let num_sections: u16 = self.read_val(pe_hdr + 6)?;
        let size_of_opt_header: u16 = self.read_val(pe_hdr + 20)?;
        if num_sections == 0 || num_sections > 128 {
            return Err(format!("Unexpected PE section count: {num_sections}"));
        }

        let sections_start = pe_hdr + 24 + size_of_opt_header as u64;
        for idx in 0..num_sections as u64 {
            let sec_addr = sections_start + idx * 40;
            let sec_hdr = self.read_bytes(sec_addr, 40)?;
            let name_bytes = &sec_hdr[0..8];
            let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(8);
            if &name_bytes[..name_end] == b".text" {
                let virtual_size = u32::from_le_bytes(sec_hdr[8..12].try_into().unwrap()) as usize;
                let virtual_addr = u32::from_le_bytes(sec_hdr[12..16].try_into().unwrap()) as u64;
                if virtual_size == 0 {
                    return Err(".text section has zero VirtualSize".to_string());
                }
                return Ok((module_base + virtual_addr, virtual_size));
            }
        }
        Err("PE .text section not found".to_string())
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

/// Finds all running processes whose executable name matches `target_name` (case-insensitive).
pub fn find_all_processes_by_name(target_name: &str) -> Result<Vec<ProcessInfo>, String> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|e| format!("CreateToolhelp32Snapshot(PROCESS) failed: {e}"))?;
    let _guard = HandleGuard(snap);

    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    loop {
        let name = utf16_cstr(&entry.szExeFile);
        if name.eq_ignore_ascii_case(target_name) {
            out.push(ProcessInfo {
                pid: entry.th32ProcessID,
                name,
            });
        }
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
    Ok(out)
}

/// Finds the first running process whose executable name matches `target_name` (case-insensitive).
#[allow(dead_code)]
pub fn find_process_by_name(target_name: &str) -> Result<Option<ProcessInfo>, String> {
    Ok(find_all_processes_by_name(target_name)?
        .into_iter()
        .next())
}

/// Finds a loaded module in `pid` matching `module_name` (case-insensitive).
pub fn find_module_by_name(pid: u32, module_name: &str) -> Result<Option<ModuleInfo>, String> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }
        .map_err(|e| format!("CreateToolhelp32Snapshot(MODULE, pid={pid}) failed: {e}"))?;
    let _guard = HandleGuard(snap);

    let mut entry: MODULEENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<MODULEENTRY32W>() as u32;

    if unsafe { Module32FirstW(snap, &mut entry) }.is_err() {
        return Ok(None);
    }

    loop {
        let name = utf16_cstr(&entry.szModule);
        if name.eq_ignore_ascii_case(module_name) {
            return Ok(Some(ModuleInfo {
                base: entry.modBaseAddr as u64,
                size: entry.modBaseSize as usize,
                name,
            }));
        }
        if unsafe { Module32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
    Ok(None)
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn utf16_cstr(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}
