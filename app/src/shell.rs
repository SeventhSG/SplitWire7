//! Windows shell pieces: file picker, desktop shortcuts, app names, title bar.

use std::ffi::c_void;
use std::path::Path;

use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FOLDERID_Desktop, IFileOpenDialog, IShellLinkW, SHGetKnownFolderPath,
    ShellLink, KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};

pub fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// Ask for an .exe. `None` when cancelled.
pub fn pick_exe(owner: Option<isize>) -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [COMDLG_FILTERSPEC { pszName: w!("Programs"), pszSpec: w!("*.exe") }];
        dlg.SetFileTypes(&filters).ok()?;
        dlg.SetTitle(w!("Choose an app to route")).ok()?;
        let owner = owner.map(|h| HWND(h as *mut c_void)).unwrap_or_default();
        dlg.Show(owner).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// "Google Chrome" for chrome.exe, from the file's version resource.
pub fn app_name(path: &str) -> String {
    let fallback = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string());
    file_description(path).filter(|s| !s.trim().is_empty()).unwrap_or(fallback)
}

fn file_description(path: &str) -> Option<String> {
    unsafe {
        let h = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&h, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(&h, 0, size, buf.as_mut_ptr() as *mut c_void).ok()?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(buf.as_ptr() as *const c_void, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool()
            || len < 4
        {
            return None;
        }
        let lang = *(ptr as *const u16);
        let cp = *(ptr as *const u16).add(1);
        let key = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
        if !VerQueryValueW(buf.as_ptr() as *const c_void, PCWSTR(key.as_ptr()), &mut ptr, &mut len).as_bool()
            || len == 0
        {
            return None;
        }
        let s = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        Some(String::from_utf16_lossy(&s[..end]).trim().to_string())
    }
}

/// Put "<name> (routed).lnk" on the desktop. Returns the file name.
pub fn create_shortcut(name: &str, rule_id: &str, icon_from: &str, adapter: &str) -> Result<String, String> {
    unsafe {
        let desktop = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)
            .map_err(|e| e.message())?;
        let dir = desktop.to_string().map_err(|e| e.to_string())?;
        CoTaskMemFree(Some(desktop.0 as *const c_void));

        let safe: String = name
            .chars()
            .map(|c| if "\\/:*?\"<>|".contains(c) { ' ' } else { c })
            .collect();
        let file = format!("{} (routed).lnk", safe.trim());
        let full = Path::new(&dir).join(&file);

        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| e.message())?;
        link.SetPath(&HSTRING::from(exe.as_os_str())).map_err(|e| e.message())?;
        link.SetArguments(&HSTRING::from(format!("--launch {rule_id}"))).map_err(|e| e.message())?;
        if let Some(d) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(d.as_os_str())).map_err(|e| e.message())?;
        }
        link.SetIconLocation(&HSTRING::from(icon_from), 0).map_err(|e| e.message())?;
        link.SetDescription(&HSTRING::from(format!("Starts {name} through {adapter}")))
            .map_err(|e| e.message())?;
        let pf: IPersistFile = link.cast().map_err(|e| e.message())?;
        pf.Save(&HSTRING::from(full.as_os_str()), true).map_err(|e| e.message())?;
        Ok(file)
    }
}

/// Primary screen size in pixels.
pub fn screen_size() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

pub fn message(title: &str, text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONWARNING);
    }
}

/// Dark title bar whose colour matches the window background (Windows 11;
/// Windows 10 ignores the colour and keeps the dark bar).
pub fn style_title_bar(hwnd: isize, rgb: (u8, u8, u8)) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
    const DWMWA_CAPTION_COLOR: i32 = 35;
    const DWMWA_BORDER_COLOR: i32 = 34;
    let hwnd = HWND(hwnd as *mut c_void);
    let dark: i32 = 1;
    let colorref: u32 = rgb.0 as u32 | (rgb.1 as u32) << 8 | (rgb.2 as u32) << 16;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE), &dark as *const _ as *const c_void, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(DWMWA_CAPTION_COLOR), &colorref as *const _ as *const c_void, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(DWMWA_BORDER_COLOR), &colorref as *const _ as *const c_void, 4);
    }
}

/// Attach to the console of the shell that started us, for CLI output.
pub fn attach_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// The program's own icon as RGBA pixels, `size` x `size`.
pub fn exe_icon(path: &str, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO,
    };
    unsafe {
        let mut wide: Vec<u16> = path.encode_utf16().collect();
        wide.resize(260, 0);
        let name: &[u16; 260] = wide.as_slice().try_into().ok()?;
        let mut icon = [HICON::default()];
        let n = PrivateExtractIconsW(name, 0, size as i32, size as i32, Some(&mut icon), None, 0);
        if n == 0 || icon[0].is_invalid() {
            return None;
        }
        let mut info = ICONINFO::default();
        let got = GetIconInfo(icon[0], &mut info).is_ok();
        let mut out = None;
        if got && !info.hbmColor.is_invalid() {
            let dc = CreateCompatibleDC(None);
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut px = vec![0u8; (size * size * 4) as usize];
            let lines = GetDIBits(dc, info.hbmColor, 0, size, Some(px.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            if lines == size as i32 {
                // Old icons have no alpha channel at all: treat them as opaque.
                let has_alpha = px.chunks(4).any(|p| p[3] != 0);
                for p in px.chunks_mut(4) {
                    p.swap(0, 2); // BGRA to RGBA
                    if !has_alpha {
                        p[3] = 255;
                    }
                }
                out = Some(px);
            }
        }
        if got {
            let _ = DeleteObject(info.hbmColor);
            let _ = DeleteObject(info.hbmMask);
        }
        let _ = DestroyIcon(icon[0]);
        out
    }
}

/// Show the program in Explorer with its file selected.
pub fn reveal(path: &str) {
    let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{path}")).spawn();
}
