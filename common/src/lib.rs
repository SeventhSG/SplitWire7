//! Shared pieces used by the app, the hook DLL and the injector helper.

pub mod adapters;
pub mod envblock;
pub mod inject;

/// Environment variables that carry routing settings into a launched app.
/// They are inherited by child processes, which is how a browser's network
/// process ends up routed too.
pub const ENV_IF_GUID: &str = "SW7_IF_GUID";
pub const ENV_STRICT: &str = "SW7_STRICT";
/// Named event the app signals while routing is switched off.
pub const PAUSE_EVENT: &str = "Local\\SplitWire7.Paused";
pub const ENV_HOME: &str = "SW7_HOME";

pub const HOOK_DLL_32: &str = "sw7hook32.dll";
pub const HOOK_DLL_64: &str = "sw7hook64.dll";
pub const INJECT_EXE_32: &str = "sw7-inject32.exe";
pub const INJECT_EXE_64: &str = "sw7-inject64.exe";

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read a NUL terminated UTF-16 string.
///
/// # Safety
/// `p` must be null or point to a NUL terminated UTF-16 string.
pub unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}
