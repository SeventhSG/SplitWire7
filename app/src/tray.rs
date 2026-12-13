//! Notification area icon, hide to tray, single instance, start with Windows.
//!
//! Closing or minimizing the window only hides it: the watcher keeps routing
//! apps. "Quit SplitWire7" in the tray menu really exits.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{LoadIconMetric, LIM_SMALL};
use windows::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE,
    NIF_SHOWTIP, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, FindWindowW,
    IsIconic, PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetMenuDefaultItem, ShowWindow, TrackPopupMenuEx, HICON, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, SC_MINIMIZE, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_NULL,
    WM_SIZE, WM_SYSCOMMAND, WNDCLASSW, WS_OVERLAPPED,
};

pub enum Action {
    Open,
    Quit,
    ToggleAutostart,
    ToggleRouting,
    /// The main window was just hidden (closed or minimized).
    Hidden,
}

const CLASS: PCWSTR = w!("SplitWire7.Tray");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_MAIN: u32 = WM_APP + 2;
const WM_QUIT_APP: u32 = WM_APP + 3;
const NIN_SELECT: u32 = 0x400;
const NIN_KEYSELECT: u32 = 0x401;
const ID_OPEN: usize = 1;
const ID_AUTOSTART: usize = 2;
const ID_QUIT: usize = 3;
const ID_ROUTING: usize = 4;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("SplitWire7");

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Fn(Action)>>> = RefCell::new(None);
    static TRAY: Cell<(isize, isize)> = const { Cell::new((0, 0)) }; // (hwnd, hicon)
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static ICONS: Cell<(isize, isize)> = const { Cell::new((0, 0)) }; // (on, off)
    static ON: Cell<bool> = const { Cell::new(true) };
    static PAUSE: Cell<isize> = const { Cell::new(0) };
}

fn dispatch(a: Action) {
    HANDLER.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(a);
        }
    });
}

/// Claim the single instance. When SplitWire7 already runs, ask that copy
/// to show its window and return false.
pub fn claim_single_instance(wait: bool) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    unsafe {
        // The handle is kept for the life of the process on purpose.
        let mut mutex = CreateMutexW(None, true, w!("Local\\SplitWire7.Instance"));
        // After "Restart as administrator" the old copy is still closing.
        let mut tries = 0;
        while wait && GetLastError() == ERROR_ALREADY_EXISTS && tries < 50 {
            if let Ok(h) = mutex {
                let _ = CloseHandle(h);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            mutex = CreateMutexW(None, true, w!("Local\\SplitWire7.Instance"));
            tries += 1;
        }
        let _ = mutex;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
                let _ = PostMessageW(h, WM_SHOW_MAIN, WPARAM(0), LPARAM(0));
            }
            return false;
        }
    }
    true
}

/// True when no other copy holds the instance lock (does not keep it).
pub fn claim_single_instance_probe() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    unsafe {
        let m = CreateMutexW(None, false, w!("Local\\SplitWire7.Instance"));
        let free = GetLastError() != ERROR_ALREADY_EXISTS;
        if let Ok(h) = m {
            let _ = CloseHandle(h);
        }
        free
    }
}

/// Ask a running copy to quit (used by the installer). True if one was found.
pub fn quit_running() -> bool {
    unsafe {
        match FindWindowW(CLASS, PCWSTR::null()) {
            Ok(h) if !h.0.is_null() => PostMessageW(h, WM_QUIT_APP, WPARAM(0), LPARAM(0)).is_ok(),
            _ => false,
        }
    }
}

/// Menus follow the app's dark look. Uses the uxtheme switch Explorer and
/// most dark Win32 apps use; when it is missing, menus stay light.
fn dark_menus() {
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set_mode) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            f(2); // force dark
        }
        if let Some(flush) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let f: unsafe extern "system" fn() = std::mem::transmute(flush);
            f();
        }
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

fn add_icon(hwnd: HWND, icon: HICON) {
    unsafe {
        let mut nid = notify_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = icon;
        copy_into(&mut nid.szTip, if ON.with(|o| o.get()) { "SplitWire7" } else { "SplitWire7 (off)" });
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

/// Create the tray icon. `handler` runs on the UI thread.
pub fn create(handler: impl Fn(Action) + 'static) -> bool {
    dark_menus();
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return false };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("SplitWire7"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            module,
            None,
        ) else {
            return false;
        };
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
        // When running as administrator, Windows drops messages from normal
        // processes (Explorer's tray clicks, a second copy, the installer).
        // Let just these through.
        {
            use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW};
            let taskbar = TASKBAR_CREATED.with(|t| t.get());
            for m in [WM_TRAY, WM_SHOW_MAIN, WM_QUIT_APP, taskbar] {
                let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
            }
        }
        // Icon resource 1, embedded by build.rs, at the size the tray wants.
        let icon = LoadIconMetric(module, PCWSTR(1 as *const u16), LIM_SMALL).unwrap_or_default();
        let off = LoadIconMetric(module, PCWSTR(2 as *const u16), LIM_SMALL).unwrap_or(icon);
        ICONS.with(|i| i.set((icon.0 as isize, off.0 as isize)));
        TRAY.with(|t| t.set((hwnd.0 as isize, icon.0 as isize)));
        add_icon(hwnd, icon);
    }
    true
}

fn tray_hwnd() -> HWND {
    HWND(TRAY.with(|t| t.get().0) as *mut c_void)
}

pub fn is_on() -> bool {
    ON.with(|o| o.get())
}

/// Show on or off in the tray icon and its tooltip.
pub fn set_on(on: bool) {
    ON.with(|o| o.set(on));
    let (i_on, i_off) = ICONS.with(|i| i.get());
    let icon = if on { i_on } else { i_off };
    TRAY.with(|t| {
        let (h, _) = t.get();
        t.set((h, icon));
    });
    let hwnd = tray_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let mut nid = notify_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.hIcon = HICON(icon as *mut c_void);
        copy_into(&mut nid.szTip, if on { "SplitWire7" } else { "SplitWire7 (off)" });
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Routed apps poll this named event: signalled means switched off.
pub fn set_paused_signal(paused: bool) {
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};
    unsafe {
        let mut h = PAUSE.with(|p| p.get());
        if h == 0 {
            let name: Vec<u16> = sw7_common::PAUSE_EVENT.encode_utf16().chain([0]).collect();
            match CreateEventW(None, true, paused, PCWSTR(name.as_ptr())) {
                Ok(e) => {
                    h = e.0 as isize;
                    PAUSE.with(|p| p.set(h));
                }
                Err(_) => return,
            }
        }
        let e = windows::Win32::Foundation::HANDLE(h as *mut c_void);
        let _ = if paused { SetEvent(e) } else { ResetEvent(e) };
    }
}

/// Remove the icon (on quit).
pub fn remove() {
    let hwnd = tray_hwnd();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &notify_data(hwnd));
        }
    }
}

/// A one-line notification from the tray icon.
pub fn balloon(title: &str, text: &str) {
    let hwnd = tray_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let mut nid = notify_data(hwnd);
        nid.uFlags = NIF_INFO;
        copy_into(&mut nid.szInfoTitle, title);
        copy_into(&mut nid.szInfo, text);
        nid.dwInfoFlags = NIIF_NONE;
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn show_menu(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Open SplitWire7"));
        let _ = SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let on = if is_on() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | on, ID_ROUTING, w!("Routing on"));
        let check = if autostart_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, ID_AUTOSTART, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit SplitWire7"));
        // Required so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0, x, y, hwnd, None);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_OPEN => dispatch(Action::Open),
            ID_AUTOSTART => dispatch(Action::ToggleAutostart),
            ID_ROUTING => dispatch(Action::ToggleRouting),
            ID_QUIT => dispatch(Action::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TRAY {
        let event = (lp.0 & 0xFFFF) as u32;
        match event {
            NIN_SELECT | NIN_KEYSELECT => dispatch(Action::Open),
            WM_CONTEXTMENU => {
                let x = (wp.0 & 0xFFFF) as i16 as i32;
                let y = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                show_menu(hwnd, x, y);
            }
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == WM_SHOW_MAIN {
        dispatch(Action::Open);
        return LRESULT(0);
    }
    if msg == WM_QUIT_APP {
        dispatch(Action::Quit);
        return LRESULT(0);
    }
    if msg != 0 && msg == TASKBAR_CREATED.with(|t| t.get()) {
        // Explorer restarted: put the icon back.
        let icon = HICON(TRAY.with(|t| t.get().1) as *mut c_void);
        add_icon(hwnd, icon);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Make close and minimize hide the main window instead.
pub fn hide_on_close(main: isize) {
    unsafe {
        let _ = SetWindowSubclass(HWND(main as *mut c_void), Some(main_proc), 1, 0);
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let hide = match msg {
        WM_CLOSE => true,
        WM_SYSCOMMAND => (wp.0 & 0xFFF0) as u32 == SC_MINIMIZE,
        WM_SIZE => wp.0 as u32 == SIZE_MINIMIZED,
        _ => false,
    };
    if hide {
        let _ = ShowWindow(hwnd, SW_HIDE);
        dispatch(Action::Hidden);
        if msg != WM_SIZE {
            return LRESULT(0);
        }
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub fn show_main(main: isize) {
    let hwnd = HWND(main as *mut c_void);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn hide_main(main: isize) {
    unsafe {
        let _ = ShowWindow(HWND(main as *mut c_void), SW_HIDE);
    }
}

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

/// Register or remove the login entry. It starts SplitWire7 in the tray.
pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd: Vec<u16> = format!("\"{}\" --tray", exe.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(cmd.as_ptr() as *const c_void),
                (cmd.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// Keep the login entry pointing at this copy if the folder was moved.
pub fn refresh_autostart() {
    if autostart_enabled() {
        set_autostart(true);
    }
}

