//! Start an app with the hook loaded before its first instruction runs.

use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr::null;

use sw7_common::adapters::{self, Adapter};
use sw7_common::{envblock, inject, to_wide, ENV_HOME, ENV_IF_GUID, ENV_STRICT};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, ResumeThread, TerminateProcess, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

use crate::config::Rule;

const ERROR_ELEVATION_REQUIRED: u32 = 740;

/// A process this app started. The handle is closed on drop.
pub struct Running {
    pub process: HANDLE,
}

impl Drop for Running {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.process) };
    }
}

/// Folder holding the hook DLLs and helpers: next to the executable.
pub fn home() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// The adapter a rule points to: same id, or the same device under a new id.
pub fn resolve<'a>(rule: &Rule, list: &'a [Adapter]) -> Option<&'a Adapter> {
    list.iter()
        .find(|a| a.guid.eq_ignore_ascii_case(&rule.adapter_guid))
        .filter(|a| a.usable())
        .or_else(|| {
            list.iter().find(|a| {
                a.usable()
                    && !rule.adapter_description.is_empty()
                    && a.description == rule.adapter_description
            })
        })
}

pub fn launch(rule: &Rule, strict: bool) -> Result<Running, String> {
    let list = adapters::list();
    let adapter = resolve(rule, &list).ok_or("The adapter is not connected.")?;
    let exe = Path::new(&rule.path);
    if !exe.is_file() {
        return Err(format!("{} no longer exists.", rule.path));
    }
    let home = home();
    let env = envblock::build(
        envblock::current(),
        &[
            (ENV_IF_GUID, adapter.guid.clone()),
            (ENV_STRICT, if strict { "1" } else { "0" }.into()),
            (ENV_HOME, home.to_string_lossy().into_owned()),
        ],
    );
    let app = to_wide(&rule.path);
    let mut cmd = to_wide(&format!("\"{}\" {}", rule.path, rule.args).trim_end().to_string());
    let cwd = exe.parent().map(|p| to_wide(&p.to_string_lossy()));

    unsafe {
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr() as *const _,
            cwd.as_ref().map_or(null(), |c| c.as_ptr()),
            &si,
            &mut pi,
        );
        if ok == 0 {
            let e = inject::last_error();
            return Err(if e == ERROR_ELEVATION_REQUIRED {
                "This app asks for administrator rights. Run SplitWire7 as administrator to route it.".into()
            } else {
                format!("Windows could not start it (error {e}).")
            });
        }
        if let Err(e) = inject::inject_any(pi.hProcess, pi.dwProcessId, &home) {
            // Never let it run unrouted.
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            return Err(format!("Stopped before it started: {e}."));
        }
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
        Ok(Running { process: pi.hProcess })
    }
}
