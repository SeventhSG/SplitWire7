//! sw7hook: loaded into a launched app, it pins the app's sockets to one
//! network adapter.
//!
//! How: before a socket talks to the internet it gets bound to the chosen
//! adapter's address. Windows uses the strong host send model, so a packet
//! whose source is that address leaves through that adapter, using the
//! adapter's own gateway. Sockets the app binds to "any" are bound to the
//! adapter instead. Child processes get the hook too, which covers browsers
//! whose networking runs in a helper process.
//!
//! Strict mode (the default): when the adapter is gone, connections fail
//! instead of quietly falling back to another adapter.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sw7_common::adapters::sockaddr_to_ip_len;
use sw7_common::{envblock, inject, to_wide, ENV_HOME, ENV_IF_GUID, ENV_STRICT, PAUSE_EVENT};
use minhook::MinHook;
use windows_sys::Win32::Foundation::{BOOL, HANDLE, HINSTANCE, TRUE};
use windows_sys::Win32::Networking::WinSock::{
    getsockname, WSAGetLastError, WSASetLastError, AF_INET, AF_INET6, SOCKADDR,
    SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_STORAGE, SOCKET, SOCKET_ERROR, WSAEADDRNOTAVAIL,
    WSAENETUNREACH,
};
use windows_sys::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, ResumeThread, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
};

struct Config {
    guid: String,
    strict: bool,
    home: PathBuf,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

struct AddrCache {
    at: Instant,
    v4: Option<Ipv4Addr>,
    v6: Option<Ipv6Addr>,
}

static ADDRS: Mutex<Option<AddrCache>> = Mutex::new(None);
const ADDR_TTL: Duration = Duration::from_secs(2);

fn log(msg: &str) {
    let w = to_wide(&format!("[sw7] {msg}\n"));
    unsafe { OutputDebugStringW(w.as_ptr()) };
}

/// Current addresses of the chosen adapter, refreshed every two seconds so a
/// tether that reconnects with a new DHCP lease keeps working.
fn adapter_addrs(cfg: &Config) -> (Option<Ipv4Addr>, Option<Ipv6Addr>) {
    let Ok(mut guard) = ADDRS.lock() else {
        return (None, None);
    };
    let fresh = guard.as_ref().is_some_and(|c| c.at.elapsed() < ADDR_TTL);
    if !fresh {
        let (v4, v6) = match sw7_common::adapters::find(&cfg.guid) {
            Some(a) if a.up => (a.ipv4, a.ipv6),
            _ => (None, None),
        };
        *guard = Some(AddrCache { at: Instant::now(), v4, v6 });
    }
    let c = guard.as_ref().map(|c| (c.v4, c.v6));
    c.unwrap_or((None, None))
}

// ---------------------------------------------------------------------------
// Socket address helpers

fn bypass_v4(a: Ipv4Addr) -> bool {
    a.is_loopback()
        || a.is_unspecified()
        || a.is_private()
        || a.is_link_local()
        || a.is_multicast()
        || a.is_broadcast()
}

/// Local network and loopback traffic is left alone, so routers, printers
/// and casting devices on the home network keep working.
fn bypass(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => bypass_v4(a),
        IpAddr::V6(a) => {
            if let Some(m) = a.to_ipv4_mapped() {
                return bypass_v4(m);
            }
            let s = a.segments()[0];
            a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s & 0xffc0) == 0xfe80
                || (s & 0xfe00) == 0xfc00
        }
    }
}

/// Write `ip:port` (port in network byte order) into `out`, return its length.
unsafe fn write_sockaddr(ip: IpAddr, port_be: u16, out: &mut SOCKADDR_STORAGE) -> i32 {
    *out = zeroed();
    match ip {
        IpAddr::V4(a) => {
            let sin = &mut *(out as *mut _ as *mut SOCKADDR_IN);
            sin.sin_family = AF_INET;
            sin.sin_port = port_be;
            sin.sin_addr.S_un.S_addr = u32::from(a).to_be();
            size_of::<SOCKADDR_IN>() as i32
        }
        IpAddr::V6(a) => {
            let sin6 = &mut *(out as *mut _ as *mut SOCKADDR_IN6);
            sin6.sin6_family = AF_INET6;
            sin6.sin6_port = port_be;
            sin6.sin6_addr.u.Byte = a.octets();
            size_of::<SOCKADDR_IN6>() as i32
        }
    }
}

unsafe fn port_of(sa: *const SOCKADDR) -> u16 {
    // sin_port and sin6_port share the same offset.
    (*(sa as *const SOCKADDR_IN)).sin_port
}

unsafe fn is_bound(s: SOCKET) -> bool {
    let mut st: SOCKADDR_STORAGE = zeroed();
    let mut len = size_of::<SOCKADDR_STORAGE>() as i32;
    getsockname(s, &mut st as *mut _ as *mut SOCKADDR, &mut len) == 0
}

// ---------------------------------------------------------------------------
// Hooks

type BindFn = unsafe extern "system" fn(SOCKET, *const SOCKADDR, i32) -> i32;
type ConnectFn = unsafe extern "system" fn(SOCKET, *const SOCKADDR, i32) -> i32;
type WsaConnectFn = unsafe extern "system" fn(
    SOCKET, *const SOCKADDR, i32, *const c_void, *mut c_void, *const c_void, *const c_void,
) -> i32;
type SendToFn = unsafe extern "system" fn(SOCKET, *const u8, i32, i32, *const SOCKADDR, i32) -> i32;
type WsaSendToFn = unsafe extern "system" fn(
    SOCKET, *const c_void, u32, *mut u32, u32, *const SOCKADDR, i32, *mut c_void, *const c_void,
) -> i32;
type CreateProcessInternalWFn = unsafe extern "system" fn(
    HANDLE,
    *const u16,
    *mut u16,
    *const c_void,
    *const c_void,
    BOOL,
    u32,
    *const c_void,
    *const u16,
    *const c_void,
    *mut PROCESS_INFORMATION,
    *mut HANDLE,
) -> BOOL;

static T_BIND: AtomicUsize = AtomicUsize::new(0);
static T_CONNECT: AtomicUsize = AtomicUsize::new(0);
static T_WSACONNECT: AtomicUsize = AtomicUsize::new(0);
static T_SENDTO: AtomicUsize = AtomicUsize::new(0);
static T_WSASENDTO: AtomicUsize = AtomicUsize::new(0);
static T_CREATEPROC: AtomicUsize = AtomicUsize::new(0);

macro_rules! orig {
    ($slot:expr, $ty:ty) => {
        std::mem::transmute::<usize, $ty>($slot.load(Relaxed))
    };
}

static PAUSED: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// SplitWire7 is switched off: the app holds a signalled named event.
/// Checked at most once a second. No app running means routing stays on.
fn paused() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenEventW, WaitForSingleObject};
    let mut g = PAUSED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = *g {
        if at.elapsed() < Duration::from_secs(1) {
            return v;
        }
    }
    let name = to_wide(PAUSE_EVENT);
    let v = unsafe {
        let h = OpenEventW(0x0010_0000 /* SYNCHRONIZE */, 0, name.as_ptr());
        if h.is_null() {
            false
        } else {
            let r = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
            CloseHandle(h);
            r
        }
    };
    *g = Some((Instant::now(), v));
    v
}

/// Bind an unbound socket to the adapter before it reaches `dest`.
/// Returns a WinSock error code when the call must fail.
unsafe fn prepare(s: SOCKET, dest: *const SOCKADDR, dest_len: i32) -> Result<(), i32> {
    let Some(cfg) = CONFIG.get() else { return Ok(()) };
    if paused() {
        return Ok(());
    }
    if dest.is_null() || dest_len < size_of::<SOCKADDR_IN>() as i32 {
        return Ok(());
    }
    let Some(ip) = sockaddr_to_ip_len(dest, dest_len) else { return Ok(()) };
    if bypass(ip) || is_bound(s) {
        return Ok(());
    }
    let (v4, v6) = adapter_addrs(cfg);
    let local: Option<IpAddr> = match ip {
        IpAddr::V4(_) => v4.map(IpAddr::from),
        IpAddr::V6(a) if a.to_ipv4_mapped().is_some() => {
            v4.map(|x| IpAddr::from(x.to_ipv6_mapped()))
        }
        IpAddr::V6(_) => v6.map(IpAddr::from),
    };
    let Some(local) = local else {
        // No address of this family on the adapter. In strict mode this fails
        // the connection, and apps fall back to the other IP family.
        return if cfg.strict { Err(WSAENETUNREACH) } else { Ok(()) };
    };
    let mut st: SOCKADDR_STORAGE = zeroed();
    let len = write_sockaddr(local, 0, &mut st);
    let bind = orig!(T_BIND, BindFn);
    if bind(s, &st as *const _ as *const SOCKADDR, len) == 0 {
        Ok(())
    } else if cfg.strict {
        Err(WSAGetLastError())
    } else {
        Ok(())
    }
}

unsafe extern "system" fn hk_bind(s: SOCKET, name: *const SOCKADDR, len: i32) -> i32 {
    let bind = orig!(T_BIND, BindFn);
    let Some(cfg) = CONFIG.get() else { return bind(s, name, len) };
    if paused() || name.is_null() || len < size_of::<SOCKADDR_IN>() as i32 {
        return bind(s, name, len);
    }
    match sockaddr_to_ip_len(name, len) {
        Some(ip) if ip.is_unspecified() => {}
        _ => return bind(s, name, len),
    }
    let (v4, v6) = adapter_addrs(cfg);
    let local: Option<IpAddr> = if (*name).sa_family == AF_INET {
        v4.map(IpAddr::from)
    } else {
        v6.map(IpAddr::from).or(v4.map(|a| IpAddr::from(a.to_ipv6_mapped())))
    };
    match local {
        Some(local) => {
            let mut st: SOCKADDR_STORAGE = zeroed();
            let new_len = write_sockaddr(local, port_of(name), &mut st);
            let r = bind(s, &st as *const _ as *const SOCKADDR, new_len);
            if r == 0 || cfg.strict {
                r
            } else {
                bind(s, name, len)
            }
        }
        None if cfg.strict => {
            WSASetLastError(WSAEADDRNOTAVAIL);
            SOCKET_ERROR
        }
        None => bind(s, name, len),
    }
}

unsafe extern "system" fn hk_connect(s: SOCKET, name: *const SOCKADDR, len: i32) -> i32 {
    if let Err(e) = prepare(s, name, len) {
        WSASetLastError(e);
        return SOCKET_ERROR;
    }
    orig!(T_CONNECT, ConnectFn)(s, name, len)
}

unsafe extern "system" fn hk_wsaconnect(
    s: SOCKET,
    name: *const SOCKADDR,
    len: i32,
    caller: *const c_void,
    callee: *mut c_void,
    sqos: *const c_void,
    gqos: *const c_void,
) -> i32 {
    if let Err(e) = prepare(s, name, len) {
        WSASetLastError(e);
        return SOCKET_ERROR;
    }
    orig!(T_WSACONNECT, WsaConnectFn)(s, name, len, caller, callee, sqos, gqos)
}

unsafe extern "system" fn hk_sendto(
    s: SOCKET,
    buf: *const u8,
    blen: i32,
    flags: i32,
    to: *const SOCKADDR,
    tolen: i32,
) -> i32 {
    if let Err(e) = prepare(s, to, tolen) {
        WSASetLastError(e);
        return SOCKET_ERROR;
    }
    orig!(T_SENDTO, SendToFn)(s, buf, blen, flags, to, tolen)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn hk_wsasendto(
    s: SOCKET,
    bufs: *const c_void,
    count: u32,
    sent: *mut u32,
    flags: u32,
    to: *const SOCKADDR,
    tolen: i32,
    ov: *mut c_void,
    cr: *const c_void,
) -> i32 {
    if let Err(e) = prepare(s, to, tolen) {
        WSASetLastError(e);
        return SOCKET_ERROR;
    }
    orig!(T_WSASENDTO, WsaSendToFn)(s, bufs, count, sent, flags, to, tolen, ov, cr)
}

thread_local! {
    static IN_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Every CreateProcess variant ends up here. The child is started suspended,
/// gets the hook, and is then resumed unless the caller wanted it suspended.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn hk_create_process(
    token: HANDLE,
    app: *const u16,
    cmd: *mut u16,
    pattr: *const c_void,
    tattr: *const c_void,
    inherit: BOOL,
    flags: u32,
    env: *const c_void,
    cwd: *const u16,
    si: *const c_void,
    pi: *mut PROCESS_INFORMATION,
    new_token: *mut HANDLE,
) -> BOOL {
    let create = orig!(T_CREATEPROC, CreateProcessInternalWFn);
    let reentrant = IN_SPAWN.with(|f| f.replace(true));
    let Some(cfg) = CONFIG.get().filter(|_| !reentrant) else {
        let r = create(token, app, cmd, pattr, tattr, inherit, flags, env, cwd, si, pi, new_token);
        if !reentrant {
            IN_SPAWN.with(|f| f.set(false));
        }
        return r;
    };

    // Always pass our settings explicitly: a custom environment block would
    // drop them, and a process hooked after it started never had them.
    let entries = if env.is_null() {
        envblock::current()
    } else {
        envblock::parse(env, flags & CREATE_UNICODE_ENVIRONMENT != 0)
    };
    let merged = envblock::build(
        entries,
        &[
            (ENV_IF_GUID, cfg.guid.clone()),
            (ENV_STRICT, if cfg.strict { "1" } else { "0" }.into()),
            (ENV_HOME, cfg.home.to_string_lossy().into_owned()),
        ],
    );
    let env_ptr = merged.as_ptr() as *const c_void;
    let new_flags = flags | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    let r = create(token, app, cmd, pattr, tattr, inherit, new_flags, env_ptr, cwd, si, pi, new_token);
    if r != 0 && !pi.is_null() {
        let info = &*pi;
        if let Err(e) = inject::inject_any(info.hProcess, info.dwProcessId, &cfg.home) {
            // Sandboxed children (browser renderers) often refuse; they do
            // not open network connections themselves.
            log(&format!("child {} not hooked: {e}", info.dwProcessId));
        }
        if flags & CREATE_SUSPENDED == 0 {
            ResumeThread(info.hThread);
        }
    }
    IN_SPAWN.with(|f| f.set(false));
    r
}

// ---------------------------------------------------------------------------
// Setup

unsafe fn install(module: &str, func: &str, detour: *const (), slot: &AtomicUsize) -> bool {
    let m = GetModuleHandleW(to_wide(module).as_ptr());
    if m.is_null() {
        return false;
    }
    let name = format!("{func}\0");
    let Some(target) = GetProcAddress(m, name.as_ptr()) else {
        return false;
    };
    let target = target as *mut c_void;
    match MinHook::create_hook(target, detour as *mut c_void) {
        Ok(trampoline) => {
            slot.store(trampoline as usize, Relaxed);
            // Hooks stay for the life of the process.
            MinHook::enable_hook(target).is_ok()
        }
        Err(_) => false,
    }
}

/// Settings for a process the app attached to after it started: written by
/// the app to `<hook folder>\attach\<pid>.cfg` as guid, strict, home lines.
unsafe fn attach_config(module: HINSTANCE) -> Option<Config> {
    let mut buf = [0u16; 1024];
    let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let dll = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    let file = dll.parent()?.join("attach").join(format!("{}.cfg", GetCurrentProcessId()));
    let text = std::fs::read_to_string(file).ok()?;
    let mut lines = text.lines();
    let guid = lines.next()?.trim().to_string();
    if guid.is_empty() {
        return None;
    }
    let strict = lines.next().map(|v| v.trim() != "0").unwrap_or(true);
    let home = PathBuf::from(lines.next().unwrap_or("").trim());
    Some(Config { guid, strict, home })
}

unsafe fn init(module: HINSTANCE) {
    let cfg = match std::env::var(ENV_IF_GUID) {
        Ok(guid) => Config {
            guid,
            strict: std::env::var(ENV_STRICT).map(|v| v != "0").unwrap_or(true),
            home: std::env::var(ENV_HOME).map(PathBuf::from).unwrap_or_default(),
        },
        Err(_) => match attach_config(module) {
            Some(c) => c,
            None => return,
        },
    };
    let _ = CONFIG.set(cfg);

    let mut ok = true;
    ok &= install("ws2_32.dll", "bind", hk_bind as *const (), &T_BIND);
    ok &= install("ws2_32.dll", "connect", hk_connect as *const (), &T_CONNECT);
    ok &= install("ws2_32.dll", "WSAConnect", hk_wsaconnect as *const (), &T_WSACONNECT);
    ok &= install("ws2_32.dll", "sendto", hk_sendto as *const (), &T_SENDTO);
    ok &= install("ws2_32.dll", "WSASendTo", hk_wsasendto as *const (), &T_WSASENDTO);
    let cp = hk_create_process as *const ();
    if !install("kernelbase.dll", "CreateProcessInternalW", cp, &T_CREATEPROC)
        && !install("kernel32.dll", "CreateProcessInternalW", cp, &T_CREATEPROC)
    {
        log("child processes will not be routed: CreateProcessInternalW hook failed");
    }
    log(if ok { "socket hooks installed" } else { "some socket hooks failed" });
}

#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(module: HINSTANCE, reason: u32, _: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        DisableThreadLibraryCalls(module);
        init(module);
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_and_loopback_bypass() {
        assert!(bypass("127.0.0.1".parse().unwrap()));
        assert!(bypass("192.168.1.1".parse().unwrap()));
        assert!(bypass("::ffff:10.0.0.2".parse().unwrap()));
        assert!(bypass("fe80::1".parse().unwrap()));
        assert!(!bypass("1.1.1.1".parse().unwrap()));
        assert!(!bypass("2606:4700::1111".parse().unwrap()));
        assert!(!bypass("::ffff:8.8.8.8".parse().unwrap()));
    }
}
