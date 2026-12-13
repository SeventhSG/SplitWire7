//! Helper used when the target process has a different architecture from the
//! caller (for example a 32-bit uTorrent started from the 64-bit app).
//! Usage: sw7-inject <pid> <dll path>
#![windows_subsystem = "windows"]

use std::path::PathBuf;

use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION,
    PROCESS_VM_READ, PROCESS_VM_WRITE,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(pid), Some(dll)) = (args.next(), args.next()) else {
        std::process::exit(2);
    };
    let Ok(pid) = pid.parse::<u32>() else {
        std::process::exit(2);
    };
    let dll = PathBuf::from(dll);
    let file_name = dll.file_name().and_then(|n| n.to_str()).unwrap_or("");
    // Only ever load our own hook, never an arbitrary DLL.
    if file_name != sw7_common::inject::Arch::current().dll() || !dll.is_file() {
        std::process::exit(3);
    }
    let access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    let process = unsafe { OpenProcess(access, FALSE, pid) };
    if process.is_null() {
        std::process::exit(4);
    }
    let result = sw7_common::inject::inject_same_arch(process, &dll);
    unsafe { CloseHandle(process) };
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}
