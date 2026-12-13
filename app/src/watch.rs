//! Catch every process that belongs to a routed app, however it was started:
//! helpers, updaters, background services, a copy started from the Start
//! menu. A process "belongs" to a rule when its executable sits in the same
//! folder as the rule's program (or below it).
//!
//! Processes caught this way get the hook after they started, so their new
//! connections are routed; ones they opened before that stay where they are.

use std::collections::{HashMap, HashSet};
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw7_common::inject;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FALSE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// What the watcher needs to know about one rule.
#[derive(Clone, Debug)]
pub struct Target {
    pub rule_id: String,
    pub scope: Scope,
    /// Resolved adapter GUID; empty when the adapter is not connected.
    pub guid: String,
    pub strict: bool,
}

#[derive(Clone, Debug)]
pub enum Scope {
    /// Everything under this folder (lowercase, with trailing backslash).
    Folder(String),
    /// Only this exact executable (lowercase).
    Exe(String),
}

impl Scope {
    /// Folder scope, unless the folder is shared with unrelated programs
    /// (Windows itself, a drive root, Program Files), then exact exe only.
    pub fn for_exe(path: &str) -> Scope {
        let exe = path.to_lowercase();
        let Some(dir) = Path::new(path).parent() else { return Scope::Exe(exe) };
        let dir_l = format!("{}\\", dir.to_string_lossy().to_lowercase().trim_end_matches('\\'));
        let mut shared: Vec<String> = ["WINDIR", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "LOCALAPPDATA", "APPDATA", "USERPROFILE"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .map(|p| format!("{}\\", p.to_lowercase().trim_end_matches('\\')))
            .collect();
        shared.push(format!("{}\\programs\\", std::env::var("LOCALAPPDATA").unwrap_or_default().to_lowercase()));
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "c:\\windows".into()).to_lowercase();
        let is_root = dir.parent().is_none() || dir_l.len() <= 3;
        if is_root || shared.contains(&dir_l) || dir_l.starts_with(&format!("{windir}\\")) {
            Scope::Exe(exe)
        } else {
            Scope::Folder(dir_l)
        }
    }

    fn matches(&self, image_lower: &str) -> bool {
        match self {
            Scope::Folder(d) => image_lower.starts_with(d.as_str()),
            Scope::Exe(e) => image_lower == e,
        }
    }
}

pub enum Event {
    /// Live process count per rule id.
    Counts(HashMap<String, usize>),
    /// A process could not be routed. `admin` when elevation would fix it.
    Missed { rule_id: String, image: String, admin: bool },
}

pub fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn pids() -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == -1 {
            return out;
        }
        let mut e: PROCESSENTRY32W = zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            out.push(e.th32ProcessID);
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// Hook an already running process. Settings go through a small file next
/// to the hook, named after the process id, because the process has its
/// environment already. Returns Err(true) when access was denied.
pub fn attach(pid: u32, guid: &str, strict: bool, home: &Path) -> Result<(), (String, bool)> {
    let dir = home.join("attach");
    std::fs::create_dir_all(&dir).map_err(|e| (e.to_string(), false))?;
    let file = dir.join(format!("{pid}.cfg"));
    let body = format!("{guid}\n{}\n{}\n", if strict { 1 } else { 0 }, home.display());
    std::fs::write(&file, body).map_err(|e| (e.to_string(), false))?;

    let access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    let result = unsafe {
        let h = OpenProcess(access, FALSE, pid);
        if h.is_null() {
            let e = inject::last_error();
            Err((format!("cannot open process (error {e})"), e == ERROR_ACCESS_DENIED))
        } else {
            let r = inject::inject_any(h, pid, home).map_err(|e| (e, false));
            CloseHandle(h);
            r
        }
    };
    let _ = std::fs::remove_file(&file);
    result
}

/// Route running processes that belong to `target` right now (used before a
/// launch, so a copy that is already open is routed too).
pub fn attach_now(target: &Target, home: &Path) {
    if target.guid.is_empty() {
        return;
    }
    let me = std::process::id();
    for pid in pids() {
        if pid == me {
            continue;
        }
        if let Some(img) = image_path(pid) {
            if target.scope.matches(&img.to_lowercase()) {
                let _ = attach(pid, &target.guid, target.strict, home);
            }
        }
    }
}

/// Background loop. `targets` is replaced by the UI whenever rules or
/// adapters change; events go back over `tx`.
pub fn spawn(targets: Arc<Mutex<Vec<Target>>>, home: PathBuf, tx: Sender<Event>) {
    std::thread::spawn(move || {
        // pid -> image path (lowercase), for processes already looked at.
        let mut seen: HashMap<u32, Option<String>> = HashMap::new();
        // (pid, rule id) pairs already handled.
        let mut done: HashSet<(u32, String)> = HashSet::new();
        let me = std::process::id();
        loop {
            let list = targets.lock().map(|t| t.clone()).unwrap_or_default();
            let live = pids();
            let live_set: HashSet<u32> = live.iter().copied().collect();
            seen.retain(|p, _| live_set.contains(p));
            done.retain(|(p, _)| live_set.contains(p));

            let mut counts: HashMap<String, usize> = HashMap::new();
            for &pid in &live {
                if pid == 0 || pid == 4 || pid == me {
                    continue;
                }
                let image = seen
                    .entry(pid)
                    .or_insert_with(|| image_path(pid).map(|s| s.to_lowercase()))
                    .clone();
                let Some(image) = image else { continue };
                for t in &list {
                    if !t.scope.matches(&image) {
                        continue;
                    }
                    *counts.entry(t.rule_id.clone()).or_default() += 1;
                    if t.guid.is_empty() || done.contains(&(pid, t.rule_id.clone())) {
                        continue;
                    }
                    done.insert((pid, t.rule_id.clone()));
                    // Loading the hook into a process that already has it is
                    // a no-op, so processes started by Launch are safe here.
                    if let Err((_, admin)) = attach(pid, &t.guid, t.strict, &home) {
                        let _ = tx.send(Event::Missed {
                            rule_id: t.rule_id.clone(),
                            image: image.clone(),
                            admin,
                        });
                    }
                    break;
                }
            }
            if tx.send(Event::Counts(counts)).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}
