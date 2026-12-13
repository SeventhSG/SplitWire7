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
    /// The app's own scope first, then one per companion program.
    pub scopes: Vec<Scope>,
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
        let Some(mut dir) = Path::new(path).parent() else { return Scope::Exe(exe) };
        // Apps that install each update into a new folder ("app-1.0.9",
        // "phoenix-2.0.101321") are scoped from the folder above, so a rule
        // keeps working after the next update.
        if dir.file_name().is_some_and(|n| looks_versioned(&n.to_string_lossy())) {
            if let Some(up) = dir.parent() {
                dir = up;
            }
        }
        let dir_l = format!("{}\\", dir.to_string_lossy().to_lowercase().trim_end_matches('\\'));
        let env = |v: &str| std::env::var(v).unwrap_or_default().to_lowercase();
        let mut shared: Vec<String> = ["WINDIR", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "LOCALAPPDATA", "APPDATA", "USERPROFILE"]
            .iter()
            .map(|v| env(v))
            .filter(|p| !p.is_empty())
            .map(|p| format!("{}\\", p.trim_end_matches('\\')))
            .collect();
        shared.push(format!("{}\\programs\\", env("LOCALAPPDATA")));
        shared.push(format!("{}\\windowsapps\\", env("ProgramFiles")));
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "c:\\windows".into()).to_lowercase();
        let is_root = dir.parent().is_none() || dir_l.len() <= 3;
        if is_root || shared.contains(&dir_l) || dir_l.starts_with(&format!("{windir}\\")) {
            Scope::Exe(exe)
        } else {
            Scope::Folder(dir_l)
        }
    }

    /// A companion is matched by its folder when that folder is its own
    /// (BraveSoftware\\Update\\), and by exact path when it sits directly in a
    /// vendor folder shared with other products.
    pub fn for_companion(path: &str) -> Scope {
        let exe = path.to_lowercase();
        match (Scope::for_exe(path), vendor_root(path)) {
            (Scope::Folder(d), Some(v)) if d == v => Scope::Exe(exe),
            (s, _) => s,
        }
    }

    pub fn matches(&self, image_lower: &str) -> bool {
        match self {
            Scope::Folder(d) => image_lower.starts_with(d.as_str()),
            Scope::Exe(e) => image_lower == e,
        }
    }
}

/// Folders that hold many unrelated programs.
pub fn shared_roots() -> Vec<String> {
    let env = |v: &str| std::env::var(v).unwrap_or_default().to_lowercase();
    let mut v: Vec<String> = Vec::new();
    for base in ["ProgramFiles", "ProgramFiles(x86)", "ProgramData", "APPDATA", "LOCALAPPDATA"] {
        let b = env(base);
        if !b.is_empty() {
            v.push(format!("{}\\", b.trim_end_matches('\\')));
        }
    }
    let local = env("LOCALAPPDATA");
    if !local.is_empty() {
        v.push(format!("{}\\programs\\", local.trim_end_matches('\\')));
    }
    let pf = env("ProgramFiles");
    if !pf.is_empty() {
        v.push(format!("{}\\windowsapps\\", pf.trim_end_matches('\\')));
    }
    // Longest first, so "...\\local\\programs\\" wins over "...\\local\\".
    v.sort_by_key(|s| std::cmp::Reverse(s.len()));
    v
}

/// The vendor folder of a program: the first folder below a shared root,
/// e.g. `c:\\program files\\bravesoftware\\`. Lowercase.
pub fn vendor_root(path: &str) -> Option<String> {
    let l = path.to_lowercase();
    for root in shared_roots() {
        if let Some(rest) = l.strip_prefix(&root) {
            let first = rest.split('\\').next()?;
            if rest.len() > first.len() {
                return Some(format!("{root}{first}\\"));
            }
        }
    }
    None
}

/// True for names containing a version number such as "2.0" or "1.0.9".
fn looks_versioned(name: &str) -> bool {
    let b = name.as_bytes();
    (1..b.len().saturating_sub(1)).any(|i| b[i] == b'.' && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit())
}

impl Target {
    pub fn new(rule_id: &str, path: &str, extras: &[String], guid: String, strict: bool) -> Target {
        let mut scopes = vec![Scope::for_exe(path)];
        scopes.extend(extras.iter().map(|e| Scope::for_companion(e)));
        Target { rule_id: rule_id.to_string(), scopes, guid, strict }
    }

    pub fn matches(&self, image_lower: &str) -> bool {
        self.scopes.iter().any(|s| s.matches(image_lower))
    }
}

pub enum Event {
    /// Live process count per rule id.
    Counts(HashMap<String, usize>),
    /// Rule id of every live process that belongs to a rule.
    Pids(HashMap<u32, String>),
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

pub fn all_pids() -> Vec<u32> {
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
    for pid in all_pids() {
        if pid == me {
            continue;
        }
        if let Some(img) = image_path(pid) {
            if target.matches(&img.to_lowercase()) {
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
            let live = all_pids();
            let live_set: HashSet<u32> = live.iter().copied().collect();
            seen.retain(|p, _| live_set.contains(p));
            done.retain(|(p, _)| live_set.contains(p));

            let mut counts: HashMap<String, usize> = HashMap::new();
            let mut owners: HashMap<u32, String> = HashMap::new();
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
                    if !t.matches(&image) {
                        continue;
                    }
                    *counts.entry(t.rule_id.clone()).or_default() += 1;
                    owners.entry(pid).or_insert_with(|| t.rule_id.clone());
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
            let _ = tx.send(Event::Pids(owners));
            if tx.send(Event::Counts(counts)).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_folders() {
        assert!(looks_versioned("phoenix-2.0.101321"));
        assert!(looks_versioned("app-1.0.9"));
        assert!(!looks_versioned("Steam"));
        assert!(!looks_versioned("Python311"));
    }

    #[test]
    fn scope_climbs_out_of_version_folder() {
        let s = Scope::for_exe(r"D:\Apps\Discord\app-1.0.9\Discord.exe");
        assert!(s.matches(r"d:\apps\discord\update.exe"));
        assert!(s.matches(r"d:\apps\discord\app-1.0.10\discord.exe"));
        assert!(!s.matches(r"d:\apps\other\x.exe"));
    }
}
