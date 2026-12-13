//! Load the hook DLL into a process (normally one created suspended).

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, IsWow64Process, WaitForSingleObject,
};

use crate::{to_wide, HOOK_DLL_32, HOOK_DLL_64, INJECT_EXE_32, INJECT_EXE_64};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    X86,
    X64,
}

impl Arch {
    pub fn current() -> Arch {
        if cfg!(target_pointer_width = "64") {
            Arch::X64
        } else {
            Arch::X86
        }
    }
    pub fn dll(self) -> &'static str {
        match self {
            Arch::X86 => HOOK_DLL_32,
            Arch::X64 => HOOK_DLL_64,
        }
    }
    pub fn helper(self) -> &'static str {
        match self {
            Arch::X86 => INJECT_EXE_32,
            Arch::X64 => INJECT_EXE_64,
        }
    }
}

/// Architecture of another process. Assumes a 64-bit Windows.
pub fn process_arch(process: HANDLE) -> Arch {
    let mut wow = FALSE;
    let ok = unsafe { IsWow64Process(process, &mut wow) };
    if ok != 0 && wow != 0 {
        Arch::X86
    } else {
        Arch::X64
    }
}

/// Inject `dll` into a process of the same architecture as this one.
pub fn inject_same_arch(process: HANDLE, dll: &Path) -> Result<(), String> {
    let wide = to_wide(&dll.to_string_lossy());
    let bytes = wide.len() * 2;
    unsafe {
        let k32 = GetModuleHandleW(to_wide("kernel32.dll").as_ptr());
        let load = GetProcAddress(k32, b"LoadLibraryW\0".as_ptr())
            .ok_or("LoadLibraryW not found")?;

        let mem = VirtualAllocEx(process, null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if mem.is_null() {
            return Err(format!("VirtualAllocEx failed ({})", last_error()));
        }
        let free = |m: *mut c_void| {
            VirtualFreeEx(process, m, 0, MEM_RELEASE);
        };
        if WriteProcessMemory(process, mem, wide.as_ptr() as *const c_void, bytes, null_mut()) == 0 {
            let e = last_error();
            free(mem);
            return Err(format!("WriteProcessMemory failed ({e})"));
        }

        // LoadLibraryW has the same shape as a thread start routine.
        let start: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(load);
        let thread = CreateRemoteThread(process, null(), 0, Some(start), mem, 0, null_mut());
        if thread.is_null() {
            let e = last_error();
            free(mem);
            return Err(format!("CreateRemoteThread failed ({e})"));
        }
        let waited = WaitForSingleObject(thread, 15_000);
        let mut code = 0u32;
        GetExitCodeThread(thread, &mut code);
        CloseHandle(thread);
        if waited != WAIT_OBJECT_0 {
            // The thread may still read the path, so the buffer is left alone.
            return Err("the target did not finish loading the hook in time".into());
        }
        free(mem);
        if code == 0 {
            return Err("the target refused to load the hook DLL".into());
        }
    }
    Ok(())
}

/// Inject the right hook DLL from `home` into `process`, using the helper
/// executable when the target has a different architecture.
pub fn inject_any(process: HANDLE, pid: u32, home: &Path) -> Result<(), String> {
    let arch = process_arch(process);
    let dll = home.join(arch.dll());
    if !dll.is_file() {
        return Err(format!("{} is missing", dll.display()));
    }
    if arch == Arch::current() {
        return inject_same_arch(process, &dll);
    }
    let helper = home.join(arch.helper());
    if !helper.is_file() {
        return Err(format!("{} is missing", helper.display()));
    }
    let status = std::process::Command::new(&helper)
        .arg(pid.to_string())
        .arg(&dll)
        .status()
        .map_err(|e| format!("could not start {}: {e}", arch.helper()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} failed (exit {:?})", arch.helper(), status.code()))
    }
}

pub fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}
