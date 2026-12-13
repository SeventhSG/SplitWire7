//! Traffic numbers.
//!
//! Connections: Windows interface counters, readable without admin rights.
//! Apps: the Microsoft-Windows-Kernel-Network event provider, which reports
//! the bytes every process sends and receives. Listening to it needs
//! administrator rights; without them per-app numbers are simply not shown.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Mutex;

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
    WNODE_FLAG_TRACED_GUID,
};

const SESSION: &str = "SplitWire7 Traffic";
const KERNEL_NETWORK: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);

/// Bytes received and sent by one interface since it came up, and its link
/// speeds in bits per second.
pub struct IfCounters {
    pub rx: u64,
    pub tx: u64,
    pub rx_speed: u64,
    pub tx_speed: u64,
}

pub fn interface(if_index: u32) -> Option<IfCounters> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIfEntry2, MIB_IF_ROW2};
    unsafe {
        let mut row: MIB_IF_ROW2 = std::mem::zeroed();
        row.InterfaceIndex = if_index;
        if GetIfEntry2(&mut row) != 0 {
            return None;
        }
        Some(IfCounters {
            rx: row.InOctets,
            tx: row.OutOctets,
            rx_speed: row.ReceiveLinkSpeed,
            tx_speed: row.TransmitLinkSpeed,
        })
    }
}

pub fn is_admin() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// pid -> (received, sent) bytes since the session started.
static PER_PID: Mutex<Option<HashMap<u32, (u64, u64)>>> = Mutex::new(None);

pub fn per_pid() -> HashMap<u32, (u64, u64)> {
    PER_PID.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

/// Properties block: the struct followed by room for the session name.
fn properties() -> Vec<u8> {
    let name_bytes = (SESSION.len() + 1) * 2;
    let size = size_of::<EVENT_TRACE_PROPERTIES>() + name_bytes;
    let mut buf = vec![0u8; size];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = size as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 1; // QueryPerformanceCounter timestamps
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*p).FlushTimer = 1;
        (*p).LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    }
    buf
}

fn name() -> Vec<u16> {
    SESSION.encode_utf16().chain([0]).collect()
}

/// Stop our session (left over from a crash, or on quit).
pub fn stop() {
    let mut props = properties();
    let n = name();
    unsafe {
        let _ = ControlTraceW(
            CONTROLTRACE_HANDLE::default(),
            PCWSTR(n.as_ptr()),
            props.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let r = &*rec;
    if r.EventHeader.ProviderId != KERNEL_NETWORK || r.UserDataLength < 8 || r.UserData.is_null() {
        return;
    }
    // TCP and UDP, IPv4 and IPv6. Every one of these starts with PID, size.
    let sent = match r.EventHeader.EventDescriptor.Id {
        10 | 26 | 42 | 58 => true,
        11 | 27 | 43 | 59 => false,
        _ => return,
    };
    let data = r.UserData as *const u32;
    let pid = data.read_unaligned();
    let size = data.add(1).read_unaligned() as u64;
    if let Ok(mut g) = PER_PID.lock() {
        let e = g.get_or_insert_with(HashMap::new).entry(pid).or_default();
        if sent {
            e.1 += size;
        } else {
            e.0 += size;
        }
    }
}

/// Start counting per-process traffic. Returns false without admin rights.
pub fn start() -> bool {
    if !is_admin() {
        return false;
    }
    stop();
    let n = name();
    let mut props = properties();
    unsafe {
        let mut handle = CONTROLTRACE_HANDLE::default();
        if StartTraceW(&mut handle, PCWSTR(n.as_ptr()), props.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) != ERROR_SUCCESS {
            return false;
        }
        // Level 4 (information), all keywords.
        if EnableTraceEx2(handle, &KERNEL_NETWORK, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, 4, 0, 0, 0, None) != ERROR_SUCCESS {
            stop();
            return false;
        }
        let mut log = EVENT_TRACE_LOGFILEW::default();
        let mut n2 = name();
        log.LoggerName = PWSTR(n2.as_mut_ptr());
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        let trace = OpenTraceW(&mut log);
        if trace.Value == u64::MAX {
            stop();
            return false;
        }
        let _ = n2;
        std::thread::spawn(move || {
            // Blocks until the session stops.
            let _ = ProcessTrace(&[trace], None, None);
            let _ = CloseTrace(trace);
        });
    }
    true
}

/// Relaunch elevated. True when the new copy was started.
pub fn relaunch_as_admin() -> bool {
    use windows::core::w;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_DEFAULT, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else { return false };
    let file: Vec<u16> = exe.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_DEFAULT,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: w!("--restarted"),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info).is_ok() }
}

/// Live rate and running total, fed one cumulative sample per second.
#[derive(Default, Clone, Copy)]
pub struct Meter {
    pub last: Option<(u64, u64)>,
    pub rx_rate: u64,
    pub tx_rate: u64,
    pub rx_total: u64,
    pub tx_total: u64,
}

impl Meter {
    /// `secs` is the time since the previous sample.
    pub fn sample(&mut self, rx: u64, tx: u64, secs: f64) {
        if let Some((lr, lt)) = self.last {
            // Counters reset when an adapter reconnects: skip that sample.
            let dr = rx.checked_sub(lr).unwrap_or(0);
            let dt = tx.checked_sub(lt).unwrap_or(0);
            self.add(dr, dt, secs);
        }
        self.last = Some((rx, tx));
    }

    pub fn add(&mut self, dr: u64, dt: u64, secs: f64) {
        let secs = secs.max(0.2);
        self.rx_rate = (dr as f64 / secs) as u64;
        self.tx_rate = (dt as f64 / secs) as u64;
        self.rx_total += dr;
        self.tx_total += dt;
    }
}

pub fn bytes(n: u64) -> String {
    let n = n as f64;
    if n < 1024.0 * 1024.0 {
        format!("{:.0} KB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", n / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", n / 1024.0 / 1024.0 / 1024.0)
    }
}

pub fn rate(n: u64) -> String {
    format!("{}/s", bytes(n))
}

pub fn link(bits: u64) -> String {
    if bits == 0 || bits == u64::MAX {
        return String::new();
    }
    if bits >= 1_000_000_000 {
        let g = bits as f64 / 1e9;
        if (g - g.round()).abs() < 0.05 { format!("{:.0} Gbps", g) } else { format!("{:.1} Gbps", g) }
    } else {
        format!("{:.0} Mbps", bits as f64 / 1e6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(600), "1 KB");
        assert_eq!(bytes(5 * 1024 * 1024 + 300_000), "5.3 MB");
        assert_eq!(rate(2048), "2 KB/s");
        assert_eq!(link(1_000_000_000), "1 Gbps");
        assert_eq!(link(2_500_000_000), "2.5 Gbps");
        assert_eq!(link(425_000_000), "425 Mbps");
        assert_eq!(link(0), "");
    }

    #[test]
    fn meter_handles_reset() {
        let mut m = Meter::default();
        m.sample(1000, 500, 1.0);
        m.sample(3000, 1500, 1.0);
        assert_eq!((m.rx_rate, m.tx_rate, m.rx_total), (2000, 1000, 2000));
        m.sample(100, 100, 1.0); // counter reset
        assert_eq!(m.rx_rate, 0);
        assert_eq!(m.rx_total, 2000);
    }
}
