//! Network adapter discovery through GetAdaptersAddresses.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GetBestInterface, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};

use crate::from_wide_ptr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ethernet,
    WiFi,
    UsbTether,
    Cellular,
    Virtual,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ethernet => "Ethernet",
            Kind::WiFi => "Wi-Fi",
            Kind::UsbTether => "USB tether",
            Kind::Cellular => "Cellular",
            Kind::Virtual => "Virtual",
            Kind::Other => "Network",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Adapter {
    /// Stable id, e.g. `{4D36E972-...}`.
    pub guid: String,
    /// The name shown in Windows settings, e.g. `Ethernet 3`.
    pub name: String,
    /// Driver description, e.g. `Remote NDIS based Internet Sharing Device`.
    pub description: String,
    pub kind: Kind,
    /// Interface index, as used by the routing table.
    pub if_index: u32,
    pub up: bool,
    pub has_gateway: bool,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
}

impl Adapter {
    /// Usable for routing: connected and holding an address.
    pub fn usable(&self) -> bool {
        self.up && (self.ipv4.is_some() || self.ipv6.is_some())
    }
}

const IF_TYPE_ETHERNET: u32 = 6;
const IF_TYPE_LOOPBACK: u32 = 24;
const IF_TYPE_WIFI: u32 = 71;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_TYPE_WWAN_PP: u32 = 243;
const IF_TYPE_WWAN_PP2: u32 = 244;
const OPER_UP: i32 = 1;

fn classify(if_type: u32, description: &str) -> Kind {
    let d = description.to_ascii_lowercase();
    if d.contains("remote ndis") || d.contains("rndis") || d.contains("usb") || d.contains("tether") {
        return Kind::UsbTether;
    }
    let virtual_hints = [
        "hyper-v", "virtual", "vmware", "virtualbox", "tap-", "wintun", "wireguard",
        "vpn", "loopback", "bluetooth", "zerotier", "tailscale",
    ];
    if virtual_hints.iter().any(|h| d.contains(h)) {
        return Kind::Virtual;
    }
    match if_type {
        IF_TYPE_ETHERNET => Kind::Ethernet,
        IF_TYPE_WIFI => Kind::WiFi,
        IF_TYPE_WWAN_PP | IF_TYPE_WWAN_PP2 => Kind::Cellular,
        _ => Kind::Other,
    }
}

/// List adapters, skipping loopback and tunnel pseudo interfaces.
pub fn list() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 32 * 1024;
    for _ in 0..4 {
        // u64 storage keeps the buffer aligned for the structs inside it.
        let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let rc = unsafe {
            GetAdaptersAddresses(AF_UNSPEC as u32, flags, null_mut(), first, &mut size)
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if rc != NO_ERROR {
            return Vec::new();
        }
        return unsafe { walk(first) };
    }
    Vec::new()
}

/// Interface index Windows would use for internet traffic right now.
pub fn default_if_index() -> Option<u32> {
    let mut idx = 0u32;
    // 1.1.1.1 stands for "the internet"; nothing is sent.
    let dest = u32::from(Ipv4Addr::new(1, 1, 1, 1)).to_be();
    (unsafe { GetBestInterface(dest, &mut idx) } == NO_ERROR).then_some(idx)
}

/// Find one adapter by its GUID string (case insensitive).
pub fn find(guid: &str) -> Option<Adapter> {
    list().into_iter().find(|a| a.guid.eq_ignore_ascii_case(guid))
}

unsafe fn walk(mut cur: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
    let mut out = Vec::new();
    while !cur.is_null() {
        let a = &*cur;
        cur = a.Next;
        if a.IfType == IF_TYPE_LOOPBACK || a.IfType == IF_TYPE_TUNNEL {
            continue;
        }
        let guid = std::ffi::CStr::from_ptr(a.AdapterName as *const i8)
            .to_string_lossy()
            .into_owned();
        let description = from_wide_ptr(a.Description);
        let name = from_wide_ptr(a.FriendlyName);

        let mut ipv4 = None;
        let mut ipv6 = None;
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            let ua = &*u;
            u = ua.Next;
            match sockaddr_to_ip(ua.Address.lpSockaddr) {
                Some(std::net::IpAddr::V4(v4)) if ipv4.is_none() && !v4.is_link_local() => {
                    ipv4 = Some(v4)
                }
                Some(std::net::IpAddr::V6(v6)) if ipv6.is_none() && is_global_v6(&v6) => {
                    ipv6 = Some(v6)
                }
                _ => {}
            }
        }

        out.push(Adapter {
            kind: classify(a.IfType, &description),
            if_index: a.Anonymous1.Anonymous.IfIndex,
            guid,
            name,
            description,
            up: a.OperStatus == OPER_UP,
            has_gateway: !a.FirstGatewayAddress.is_null(),
            ipv4,
            ipv6,
        });
    }
    out
}

fn is_global_v6(v6: &Ipv6Addr) -> bool {
    let s = v6.segments()[0];
    !v6.is_loopback() && !v6.is_unspecified() && (s & 0xffc0) != 0xfe80 && (s & 0xfe00) != 0xfc00
}

/// # Safety
/// `sa` must be null or point to a valid socket address.
pub unsafe fn sockaddr_to_ip(sa: *const SOCKADDR) -> Option<std::net::IpAddr> {
    sockaddr_to_ip_len(sa, i32::MAX)
}

/// Like `sockaddr_to_ip`, but never reads past `len` bytes.
pub unsafe fn sockaddr_to_ip_len(sa: *const SOCKADDR, len: i32) -> Option<std::net::IpAddr> {
    if sa.is_null() || len < 2 {
        return None;
    }
    match (*sa).sa_family {
        AF_INET if len >= std::mem::size_of::<SOCKADDR_IN>() as i32 => {
            let sin = &*(sa as *const SOCKADDR_IN);
            Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr)).into())
        }
        AF_INET6 if len >= std::mem::size_of::<SOCKADDR_IN6>() as i32 => {
            let sin6 = &*(sa as *const SOCKADDR_IN6);
            Some(Ipv6Addr::from(sin6.sin6_addr.u.Byte).into())
        }
        _ => None,
    }
}
