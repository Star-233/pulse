use std::net::{Ipv4Addr, UdpSocket};
use std::str::FromStr;

use crate::config::Network;

#[derive(Clone, Copy)]
struct Cidr {
    net: u32,
    mask: u32,
}

impl Cidr {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (ip_str, prefix_str) = match s.split_once('/') {
            Some(pair) => pair,
            None => (s, "32"),
        };
        let ip = Ipv4Addr::from_str(ip_str.trim()).ok()?;
        let prefix: u32 = prefix_str.trim().parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        let net = u32::from(ip) & mask;
        Some(Self { net, mask })
    }

    fn contains(&self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) & self.mask) == self.net
    }
}

fn parse_ignored(list: &[String]) -> Vec<Cidr> {
    list.iter().filter_map(|s| Cidr::parse(s)).collect()
}

fn is_usable(ip: Ipv4Addr, ignored: &[Cidr]) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    !ignored.iter().any(|c| c.contains(ip))
}

fn probe_udp_route(target_ip: &str) -> Option<Ipv4Addr> {
    let target = Ipv4Addr::from_str(target_ip.trim()).ok()?;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect((target, 80)).ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) => Some(v4),
        _ => None,
    }
}

pub fn detect_ip(net_cfg: &Network) -> Result<String, String> {
    let manual = net_cfg.interface_ip.trim();
    if !manual.is_empty() {
        let ip = Ipv4Addr::from_str(manual)
            .map_err(|_| format!("配置中的 interface_ip 无效：{}", manual))?;
        return Ok(ip.to_string());
    }

    let ignored = parse_ignored(&net_cfg.ignore_cidrs);

    // 1. 优先按 AC IP 路由表探测本机出口 IPv4（不发任何数据包）
    if let Some(ip) = probe_udp_route(&net_cfg.wlanacip)
        && is_usable(ip, &ignored)
    {
        return Ok(ip.to_string());
    }

    // 2. 枚举真实物理网卡（排除 Wintun / TUN / TAP / Loopback / 虚拟网卡）
    #[cfg(windows)]
    if let Some(ip) = detect_windows_physical_ip(&ignored) {
        return Ok(ip.to_string());
    }

    // 3. 回退到探测默认公网路由出口
    if let Some(ip) = probe_udp_route("223.5.5.5")
        && is_usable(ip, &ignored)
    {
        return Ok(ip.to_string());
    }

    Err("未找到可用的物理网卡 IPv4（请在 config.toml 中手动填写 interface_ip）".into())
}

#[cfg(windows)]
fn is_virtual_adapter(name: &str, desc: &str) -> bool {
    let hay = format!("{} {}", name, desc).to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "wintun",
        "tun",
        "tap",
        "vnt",
        "clash",
        "tailscale",
        "zerotier",
        "wireguard",
        "virtual",
        "vmware",
        "hyper-v",
        "vethernet",
        "loopback",
        "bluetooth",
        "npcap",
        "openvpn",
    ];
    KEYWORDS.iter().any(|k| hay.contains(k))
}

#[cfg(windows)]
unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(windows)]
fn detect_windows_physical_ip(ignored: &[Cidr]) -> Option<Ipv4Addr> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    for _ in 0..3 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut buf_len,
            )
        };
        if ret == NO_ERROR {
            let mut candidates: Vec<(u32, Ipv4Addr)> = Vec::new();
            let mut curr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !curr.is_null() {
                let adapter = unsafe { &*curr };
                if adapter.OperStatus == IfOperStatusUp
                    && (adapter.IfType == IF_TYPE_ETHERNET_CSMACD
                        || adapter.IfType == IF_TYPE_IEEE80211)
                {
                    let friendly = unsafe { pwstr_to_string(adapter.FriendlyName) };
                    let desc = unsafe { pwstr_to_string(adapter.Description) };
                    if !is_virtual_adapter(&friendly, &desc) {
                        let mut uaddr = adapter.FirstUnicastAddress;
                        while !uaddr.is_null() {
                            let ua = unsafe { &*uaddr };
                            let sa = ua.Address.lpSockaddr;
                            if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                                let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                                let bytes = unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes();
                                let ip = Ipv4Addr::from(bytes);
                                if is_usable(ip, ignored) {
                                    // 优先有线网卡 (6) 再无线 (71)
                                    let prio = if adapter.IfType == IF_TYPE_ETHERNET_CSMACD {
                                        0
                                    } else {
                                        1
                                    };
                                    candidates.push((prio, ip));
                                }
                            }
                            uaddr = ua.Next;
                        }
                    }
                }
                curr = adapter.Next;
            }
            candidates.sort_by_key(|(prio, _)| *prio);
            return candidates.first().map(|(_, ip)| *ip);
        } else if ret == ERROR_BUFFER_OVERFLOW {
            buf.resize(buf_len as usize, 0);
        } else {
            return None;
        }
    }
    None
}
