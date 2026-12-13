//! Build Unicode environment blocks for CreateProcessW.

use std::ffi::c_void;

use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};

fn key_of(entry: &str) -> &str {
    // Entries like "=C:=C:\dir" start with '=', so search from index 1.
    match entry.get(1..).and_then(|s| s.find('=')) {
        Some(i) => &entry[..i + 1],
        None => entry,
    }
}

/// Merge `vars` into a list of `KEY=VALUE` entries, replacing existing keys
/// case insensitively, and return a double NUL terminated UTF-16 block.
pub fn build(entries: impl IntoIterator<Item = String>, vars: &[(&str, String)]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for e in entries {
        let k = key_of(&e);
        if vars.iter().any(|(vk, _)| vk.eq_ignore_ascii_case(k)) {
            continue;
        }
        out.extend(e.encode_utf16());
        out.push(0);
    }
    for (k, v) in vars {
        out.extend(format!("{k}={v}").encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

/// The current process environment as `KEY=VALUE` strings.
pub fn current() -> Vec<String> {
    std::env::vars_os()
        .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
        .collect()
}

/// Parse an environment block handed to CreateProcess.
///
/// # Safety
/// `block` must point to a valid double NUL terminated environment block,
/// UTF-16 when `unicode` is true and ANSI otherwise.
pub unsafe fn parse(block: *const c_void, unicode: bool) -> Vec<String> {
    let mut out = Vec::new();
    if block.is_null() {
        return out;
    }
    if unicode {
        let mut p = block as *const u16;
        loop {
            let mut len = 0usize;
            while *p.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            out.push(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
            p = p.add(len + 1);
        }
    } else {
        let mut p = block as *const u8;
        loop {
            let mut len = 0usize;
            while *p.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let n = MultiByteToWideChar(CP_ACP, 0, p, len as i32, std::ptr::null_mut(), 0);
            if n > 0 {
                let mut w = vec![0u16; n as usize];
                MultiByteToWideChar(CP_ACP, 0, p, len as i32, w.as_mut_ptr(), n);
                out.push(String::from_utf16_lossy(&w));
            }
            p = p.add(len + 1);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_keys_case_insensitively() {
        let block = build(
            vec!["Path=C:\\x".into(), "sw7_if_guid=old".into(), "=C:=C:\\".into()],
            &[("SW7_IF_GUID", "{new}".into())],
        );
        let s = String::from_utf16_lossy(&block);
        assert!(s.contains("Path=C:\\x\0"));
        assert!(s.contains("=C:=C:\\\0"));
        assert!(s.contains("SW7_IF_GUID={new}\0"));
        assert!(!s.contains("old"));
        assert!(s.ends_with("\0\0"));
    }
}
