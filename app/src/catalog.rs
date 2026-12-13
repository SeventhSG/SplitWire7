//! Apps offered in the "Add app" panel: programs with network connections
//! right now, and programs from the Start menu.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use windows::core::{Interface, HSTRING};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QueryServiceConfigW,
    ENUM_SERVICE_STATUS_PROCESSW, QUERY_SERVICE_CONFIGW, SC_ENUM_PROCESS_INFO,
    SC_MANAGER_ENUMERATE_SERVICE, SERVICE_QUERY_CONFIG, SERVICE_STATE_ALL, SERVICE_WIN32,
};

use crate::{shell, watch};

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: String,
    /// Arguments from the Start menu shortcut (Discord needs them).
    pub args: String,
    /// Has network connections right now.
    pub live: bool,
    /// 32x32 RGBA, when the program has an icon.
    pub icon: Option<Vec<u8>>,
    /// Services and helpers of this app that live outside its folder.
    pub extras: Vec<Companion>,
}

#[derive(Clone)]
pub struct Companion {
    pub path: String,
    pub name: String,
}

pub const ICON: u32 = 32;

/// Process ids that own a TCP or UDP endpoint.
fn network_pids() -> HashSet<u32> {
    let mut pids = HashSet::new();
    // Each table is a u32 row count followed by fixed size rows. The buffer
    // is made of u32 so the rows are properly aligned.
    fn rows<T>(buf: &[u32]) -> &[T] {
        let Some(&n) = buf.first() else { return &[] };
        let max = (buf.len() - 1) * 4 / std::mem::size_of::<T>();
        unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1) as *const T, (n as usize).min(max)) }
    }
    fn fetch(tcp: bool, family: u16) -> Vec<u32> {
        let mut size = 0u32;
        for _ in 0..4 {
            let mut buf = vec![0u32; (size as usize).div_ceil(4)];
            let p = if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr() as *mut _ };
            let rc = unsafe {
                if tcp {
                    GetExtendedTcpTable(p, &mut size, 0, family as u32, TCP_TABLE_OWNER_PID_ALL, 0)
                } else {
                    GetExtendedUdpTable(p, &mut size, 0, family as u32, UDP_TABLE_OWNER_PID, 0)
                }
            };
            if rc == 0 && !buf.is_empty() {
                return buf;
            }
            size += 4096;
        }
        Vec::new()
    }
    let t4 = fetch(true, AF_INET);
    pids.extend(rows::<MIB_TCPROW_OWNER_PID>(&t4).iter().map(|r| r.dwOwningPid));
    let t6 = fetch(true, AF_INET6);
    pids.extend(rows::<MIB_TCP6ROW_OWNER_PID>(&t6).iter().map(|r| r.dwOwningPid));
    let u4 = fetch(false, AF_INET);
    pids.extend(rows::<MIB_UDPROW_OWNER_PID>(&u4).iter().map(|r| r.dwOwningPid));
    let u6 = fetch(false, AF_INET6);
    pids.extend(rows::<MIB_UDP6ROW_OWNER_PID>(&u6).iter().map(|r| r.dwOwningPid));
    pids.remove(&0);
    pids.remove(&4);
    pids
}

fn windir() -> String {
    let w = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{}\\", w.to_lowercase().trim_end_matches('\\'))
}

/// Programs worth offering: real executables outside the Windows folder.
fn offerable(path: &str, windir: &str, me: &str) -> bool {
    let l = path.to_lowercase();
    // WebView2 is a runtime shared by many apps, never an app of its own.
    l.ends_with(".exe") && !l.starts_with(windir) && l != me && !l.contains("webview")
}

fn is_noise(name: &str, target: &str) -> bool {
    let n = name.to_lowercase();
    let file = Path::new(target)
        .file_name()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    ["uninstall", "readme", "help", "documentation", "website", "release notes", "license"]
        .iter()
        .any(|w| n.contains(w))
        || file.starts_with("unins")
        || file.starts_with("uninst")
}

fn resolve_link(link: &IShellLinkW, lnk: &Path) -> Option<(String, String)> {
    unsafe {
        let pf: IPersistFile = link.cast().ok()?;
        pf.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        let mut fd = WIN32_FIND_DATAW::default();
        link.GetPath(&mut buf, &mut fd, 0).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        let mut abuf = [0u16; 1024];
        let args = match link.GetArguments(&mut abuf) {
            Ok(()) => {
                let e = abuf.iter().position(|&c| c == 0).unwrap_or(abuf.len());
                String::from_utf16_lossy(&abuf[..e])
            }
            Err(_) => String::new(),
        };
        (!s.is_empty()).then_some((s, args))
    }
}

fn start_menu_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("ProgramData") {
        v.push(PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(p) = std::env::var("APPDATA") {
        v.push(PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    v
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 4 {
                walk(&p, depth + 1, out);
            }
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            out.push(p);
        }
    }
}

/// Executables of installed Windows services (running or not).
fn service_binaries() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ENUMERATE_SERVICE);
        if scm.is_null() {
            return out;
        }
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut resume = 0u32;
        EnumServicesStatusExW(scm, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, std::ptr::null_mut(), 0, &mut needed, &mut count, &mut resume, std::ptr::null());
        let mut buf = vec![0u64; (needed as usize).div_ceil(8) + 1];
        resume = 0;
        let ok = EnumServicesStatusExW(
            scm,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            buf.as_mut_ptr() as *mut u8,
            (buf.len() * 8) as u32,
            &mut needed,
            &mut count,
            &mut resume,
            std::ptr::null(),
        );
        if ok != 0 {
            let list = std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for svc in list {
                let h = OpenServiceW(scm, svc.lpServiceName, SERVICE_QUERY_CONFIG);
                if h.is_null() {
                    continue;
                }
                let mut need = 0u32;
                QueryServiceConfigW(h, std::ptr::null_mut(), 0, &mut need);
                let mut cbuf = vec![0u64; (need as usize).div_ceil(8) + 1];
                let cfg = cbuf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
                if QueryServiceConfigW(h, cfg, (cbuf.len() * 8) as u32, &mut need) != 0 {
                    let cmd = sw7_common::from_wide_ptr((*cfg).lpBinaryPathName);
                    if let Some(exe) = exe_from_command(&cmd) {
                        out.push(exe);
                    }
                }
                CloseServiceHandle(h);
            }
        }
        CloseServiceHandle(scm);
    }
    out
}

/// `"C:\x\svc.exe" -k` or `C:\x\svc.exe -k` to `C:\x\svc.exe`.
fn exe_from_command(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        return rest.split('"').next().map(str::to_string);
    }
    let l = cmd.to_lowercase();
    l.find(".exe").map(|i| cmd[..i + 4].to_string())
}

const STOP: &[&str] = &[
    "microsoft", "google", "software", "browser", "client", "service", "services", "update",
    "updater", "launcher", "helper", "windows", "program", "files", "application", "apps",
    "corporation", "systems", "tools", "setup", "common", "desktop", "crash", "handler",
    "elevation", "host", "runtime", "broker", "notification", "shared", "x64", "x86", "data",
    "local", "roaming", "programs", "bin", "games", "studio", "current", "version", "versions",
];

/// Lowercase alphanumeric words with filler removed, including filler
/// glued to a name ("microsoftedgeupdate" becomes "edge").
fn clean(word: &str) -> Option<String> {
    let mut w = word.to_string();
    let mut fillers: Vec<&&str> = STOP.iter().collect();
    fillers.sort_by_key(|f| std::cmp::Reverse(f.len()));
    for f in fillers {
        if w.len() > f.len() {
            w = w.replace(*f, "");
        }
    }
    (w.len() >= 4 && !STOP.contains(&w.as_str()) && !w.chars().all(|c| c.is_ascii_digit())).then_some(w)
}

fn tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(clean)
        .collect()
}

/// Folder names between the vendor folder and the file, plus the file stem.
fn path_tokens(path_lower: &str, root: &str) -> Vec<String> {
    let rest = path_lower.strip_prefix(root).unwrap_or(path_lower);
    let rest = rest.strip_suffix(".exe").unwrap_or(rest);
    tokens(rest)
}

/// Same word, or one starts or ends with the other ("msedge" and "edge",
/// "braveupdate" and "brave"), never a match in the middle of a word.
fn related(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| {
        b.iter().any(|y| {
            x == y || x.starts_with(y.as_str()) || y.starts_with(x.as_str()) || x.ends_with(y.as_str()) || y.ends_with(x.as_str())
        })
    })
}

fn common_roots() -> Vec<String> {
    ["CommonProgramFiles", "CommonProgramFiles(x86)"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|p| format!("{}\\", p.to_lowercase().trim_end_matches('\\')))
        .collect()
}

/// Programs that belong to the app at `path` but sit outside its folder: in
/// the same vendor folder or in Common Files, with a matching name. Shared
/// runtimes (WebView2) are never bundled.
fn companions(path: &str, name: &str, candidates: &[String], commons: &[String]) -> Vec<Companion> {
    let pl = path.to_lowercase();
    let own = watch::Scope::for_exe(path);
    let vendor = watch::vendor_root(path);
    let root = vendor.clone().unwrap_or_else(|| {
        Path::new(&pl).parent().map(|p| format!("{}\\", p.to_string_lossy())).unwrap_or_default()
    });
    let mut main = tokens(name);
    main.extend(path_tokens(&pl, &root));
    if main.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Companion> = Vec::new();
    for c in candidates {
        let cl = c.to_lowercase();
        if cl == pl || own.matches(&cl) || cl.contains("webview") {
            continue;
        }
        let base = if vendor.as_deref().is_some_and(|v| cl.starts_with(v)) {
            root.clone()
        } else if let Some(cr) = commons.iter().find(|r| cl.starts_with(r.as_str())) {
            cr.clone()
        } else {
            continue;
        };
        if related(&main, &path_tokens(&cl, &base))
            && !out.iter().any(|o| o.path.eq_ignore_ascii_case(c))
        {
            out.push(Companion { path: c.clone(), name: shell::app_name(c) });
        }
    }
    out
}

/// True when `l` (lowercase path) is the app itself, inside its folder, or
/// one of its companions.
fn covers(e: &Entry, l: &str) -> bool {
    watch::Scope::for_exe(&e.path).matches(l)
        || e.extras.iter().any(|x| x.path.eq_ignore_ascii_case(l) || watch::Scope::for_companion(&x.path).matches(l))
}

fn is_aux(path: &str) -> bool {
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["update", "service", "helper", "crash", "elevation", "host", "broker", "agent", "daemon", "tray"]
        .iter()
        .any(|w| stem.contains(w))
}

/// Build the list. Slow-ish (icons, shortcut resolution): call off the UI
/// thread. COM must be initialised on the calling thread.
pub fn collect() -> Vec<Entry> {
    let windir = windir();
    let me = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // Start menu first: its shortcuts point at stable launchers and carry
    // the right arguments.
    let mut installed: Vec<Entry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut links = Vec::new();
    for d in start_menu_dirs() {
        walk(&d, 0, &mut links);
    }
    let link: Option<IShellLinkW> = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok() };
    if let Some(link) = link {
        for lnk in links {
            let name = lnk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let Some((target, args)) = resolve_link(&link, &lnk) else { continue };
            if !offerable(&target, &windir, &me) || is_noise(&name, &target) || !Path::new(&target).is_file() {
                continue;
            }
            if !seen.insert(target.to_lowercase()) {
                continue;
            }
            installed.push(Entry { name, path: target, args, live: false, icon: None, extras: Vec::new() });
        }
    }

    // Everything that could be a companion: running programs and services.
    let mut candidates: Vec<String> = watch::all_pids()
        .into_iter()
        .filter_map(watch::image_path)
        .chain(service_binaries())
        .filter(|p| offerable(p, &windir, &me))
        .collect();
    candidates.sort_by_key(|p| p.to_lowercase());
    candidates.dedup_by_key(|p| p.to_lowercase());
    let commons = common_roots();
    for e in &mut installed {
        e.extras = companions(&e.path, &e.name, &candidates, &commons);
    }

    // Programs with connections right now. One that belongs to a listed app
    // marks that app live instead of showing as its own row. Main programs
    // go before updaters and services, so those fold into the app.
    let mut net: Vec<String> = network_pids()
        .into_iter()
        .filter_map(watch::image_path)
        .filter(|p| offerable(p, &windir, &me))
        .collect();
    net.sort_by_key(|p| (is_aux(p), p.matches('\\').count(), p.to_lowercase()));
    net.dedup_by_key(|p| p.to_lowercase());
    let mut live: Vec<Entry> = Vec::new();
    for path in net {
        let l = path.to_lowercase();
        if let Some(e) = installed.iter_mut().find(|e| covers(e, &l)) {
            e.live = true;
            continue;
        }
        if live.iter().any(|e| covers(e, &l)) {
            continue;
        }
        let name = shell::app_name(&path);
        let extras = companions(&path, &name, &candidates, &commons);
        live.push(Entry { name, path, args: String::new(), live: true, icon: None, extras });
    }

    // A Start menu entry that is itself a companion of another one (an
    // updater with its own shortcut) folds into it too.
    let snapshot = installed.clone();
    installed.retain(|e| {
        let l = e.path.to_lowercase();
        !snapshot.iter().any(|o| o.path != e.path && !is_aux(&o.path) && o.extras.iter().any(|x| x.path.eq_ignore_ascii_case(&l)))
    });

    let (now, rest): (Vec<Entry>, Vec<Entry>) = installed.into_iter().partition(|e| e.live);
    live.extend(now);
    let mut installed = rest;
    live.sort_by_key(|e| e.name.to_lowercase());
    installed.sort_by_key(|e| e.name.to_lowercase());
    let mut all: Vec<Entry> = live.into_iter().chain(installed).collect();
    for e in &mut all {
        e.icon = shell::exe_icon(&e.path, ICON);
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Vec<String> {
        tokens(s)
    }

    #[test]
    fn companion_names() {
        assert!(related(&t("Microsoft Edge msedge"), &t("EdgeUpdate MicrosoftEdgeUpdate")));
        assert!(related(&t("Brave Brave-Browser"), &t("Update BraveUpdate")));
        assert!(related(&t("Steam"), &t("Steam steamservice")));
        assert!(related(&t("Medal current Medal"), &t("recorder-2650.4361.1 MedalEncoder")));
        assert!(!related(&t("Microsoft Teams ms-teams"), &t("Steam steamservice")));
        assert!(!related(&t("Microsoft Edge msedge"), &t("Copilot Application copilotapp")));
    }
}
