//! Which connection is in use: Wi-Fi, Ethernet, ... Looks at the interface of
//! the default route, so an idle second connection is never shown.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Wifi,
    Ethernet,
    Mobile,
    Vpn,
    /// A bridge, bond or anything else that does not say what is below it.
    Other,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::Wifi => "Wi-Fi",
            LinkKind::Ethernet => "Ethernet",
            LinkKind::Mobile => "Mobile",
            LinkKind::Vpn => "VPN",
            LinkKind::Other => "Other",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Link {
    pub kind: LinkKind,
    /// As the system calls it, e.g. "wlan0" or "Ethernet 2".
    pub name: String,
}

/// "Ethernet (eth0)", or just "Wi-Fi" when the name says nothing new.
impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let label = self.kind.label();
        if self.name.is_empty() || self.name.eq_ignore_ascii_case(label) {
            f.write_str(label)
        } else {
            write!(f, "{label} ({})", self.name)
        }
    }
}

/// The connection in use; `None` without a default route. Blocks briefly.
pub fn current() -> Option<Link> {
    describe(&crate::path::default_interface()?)
}

#[cfg(target_os = "linux")]
pub fn describe(interface: &str) -> Option<Link> {
    let kind = linux_kind(&std::path::Path::new("/sys/class/net").join(interface));
    Some(Link { kind, name: interface.into() })
}

#[cfg(any(target_os = "linux", test))]
fn linux_kind(dir: &std::path::Path) -> LinkKind {
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let uevent = read("uevent");
    let devtype = uevent.lines().find_map(|l| l.strip_prefix("DEVTYPE=")).unwrap_or("");
    if devtype == "wlan" || dir.join("wireless").exists() || dir.join("phy80211").exists() {
        LinkKind::Wifi
    } else if devtype == "wwan" {
        LinkKind::Mobile
    } else if devtype == "wireguard" || dir.join("tun_flags").exists() {
        LinkKind::Vpn
    } else if read("type").trim() == "1" && dir.join("device").exists() {
        // Real hardware; bridges and the like have no device.
        LinkKind::Ethernet
    } else {
        LinkKind::Other
    }
}

#[cfg(target_os = "macos")]
pub fn describe(interface: &str) -> Option<Link> {
    let ports = std::process::Command::new("networksetup")
        .arg("-listallhardwareports")
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    Some(Link { kind: macos_kind(interface, &ports), name: interface.into() })
}

/// `ports` has pairs of lines: "Hardware Port: Wi-Fi", "Device: en0".
#[cfg(any(target_os = "macos", test))]
fn macos_kind(interface: &str, ports: &str) -> LinkKind {
    if ["utun", "ipsec", "ppp"].iter().any(|p| interface.starts_with(p)) {
        return LinkKind::Vpn;
    }
    let mut port = "";
    for line in ports.lines() {
        if let Some(p) = line.strip_prefix("Hardware Port:") {
            port = p.trim();
        } else if line.strip_prefix("Device:").is_some_and(|d| d.trim() == interface) {
            return match port {
                "Wi-Fi" | "AirPort" => LinkKind::Wifi,
                p if p.starts_with("iPhone") || p.starts_with("iPad") => LinkKind::Mobile,
                p if p.contains("Bluetooth") || p.contains("Bridge") => LinkKind::Other,
                // Adapters are listed by product name.
                _ if interface.starts_with("en") => LinkKind::Ethernet,
                _ => LinkKind::Other,
            };
        }
    }
    LinkKind::Other
}

/// Windows names the interface of a route by its IPv4 address.
#[cfg(windows)]
pub fn describe(address: &str) -> Option<Link> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let wanted: std::net::Ipv4Addr = address.parse().ok()?;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    // The list can grow between two calls.
    for _ in 0..3 {
        // u64 for the alignment the structures need.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first: *mut IP_ADAPTER_ADDRESSES_LH = buffer.as_mut_ptr().cast();
        // SAFETY: `first` points to `size` writable, aligned bytes.
        let status =
            unsafe { GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), first, &mut size) };
        if status == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if status != NO_ERROR {
            return None;
        }
        let mut adapter = first.cast_const();
        // SAFETY: after success these are null-terminated lists inside
        // `buffer`, which outlives the loop. Only AF_INET was asked for, so
        // every address is a SOCKADDR_IN.
        unsafe {
            while let Some(a) = adapter.as_ref() {
                let mut unicast = a.FirstUnicastAddress.cast_const();
                while let Some(u) = unicast.as_ref() {
                    let socket = u.Address.lpSockaddr.cast::<SOCKADDR_IN>().cast_const();
                    if let Some(s) = socket.as_ref() {
                        // Network byte order in memory.
                        if s.sin_addr.S_un.S_addr.to_ne_bytes() == wanted.octets() {
                            return Some(Link { kind: windows_kind(a.IfType), name: wide(a.FriendlyName) });
                        }
                    }
                    unicast = u.Next.cast_const();
                }
                adapter = a.Next.cast_const();
            }
        }
        return None;
    }
    None
}

/// # Safety
/// `text` is null or a null-terminated UTF-16 string.
#[cfg(windows)]
unsafe fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let len = (0..).take_while(|i| *text.add(*i) != 0).count();
    String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
}

/// IANA interface types.
#[cfg(any(windows, test))]
fn windows_kind(if_type: u32) -> LinkKind {
    match if_type {
        6 => LinkKind::Ethernet,
        71 => LinkKind::Wifi,
        243 | 244 => LinkKind::Mobile,
        // PPP, virtual (WireGuard and others), tunnel.
        23 | 53 | 131 => LinkKind::Vpn,
        _ => LinkKind::Other,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn describe(interface: &str) -> Option<Link> {
    Some(Link { kind: LinkKind::Other, name: interface.into() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn linux_interfaces() {
        let root = std::env::temp_dir().join(format!("network_tool-link-{}", std::process::id()));
        for (name, files, expected) in [
            ("eth0", &[("type", "1\n"), ("device", ""), ("uevent", "INTERFACE=eth0\n")][..], LinkKind::Ethernet),
            ("wlan0", &[("type", "1\n"), ("device", ""), ("uevent", "DEVTYPE=wlan\n")], LinkKind::Wifi),
            ("wlan1", &[("type", "1\n"), ("device", ""), ("wireless", "")], LinkKind::Wifi),
            ("wwan0", &[("type", "1\n"), ("device", ""), ("uevent", "DEVTYPE=wwan\n")], LinkKind::Mobile),
            ("tun0", &[("type", "65534\n"), ("tun_flags", "0x1\n")], LinkKind::Vpn),
            ("wg0", &[("type", "65534\n"), ("uevent", "DEVTYPE=wireguard\n")], LinkKind::Vpn),
            ("br0", &[("type", "1\n"), ("uevent", "DEVTYPE=bridge\n")], LinkKind::Other),
            ("gone", &[], LinkKind::Other),
        ] {
            let dir = root.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, text) in files {
                fs::write(dir.join(file), text).unwrap();
            }
            assert_eq!(linux_kind(&dir), expected, "{name}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn macos_interfaces() {
        let ports = "\nHardware Port: Wi-Fi\nDevice: en0\nEthernet Address: 00:00:00:00:00:01\n\n\
                     Hardware Port: USB 10/100/1000 LAN\nDevice: en7\n\nHardware Port: iPhone USB\nDevice: en8\n\n\
                     Hardware Port: Thunderbolt Bridge\nDevice: bridge0\n";
        for (name, expected) in [
            ("en0", LinkKind::Wifi),
            ("en7", LinkKind::Ethernet),
            ("en8", LinkKind::Mobile),
            ("bridge0", LinkKind::Other),
            ("utun3", LinkKind::Vpn),
            ("en99", LinkKind::Other),
        ] {
            assert_eq!(macos_kind(name, ports), expected, "{name}");
        }
    }

    #[test]
    fn windows_interface_types() {
        assert_eq!(windows_kind(6), LinkKind::Ethernet);
        assert_eq!(windows_kind(71), LinkKind::Wifi);
        assert_eq!(windows_kind(53), LinkKind::Vpn);
        assert_eq!(windows_kind(1), LinkKind::Other);
    }

    #[test]
    fn the_name_is_shown_only_when_it_adds_something() {
        let show = |kind, name: &str| Link { kind, name: name.into() }.to_string();
        assert_eq!(show(LinkKind::Ethernet, "eth0"), "Ethernet (eth0)");
        assert_eq!(show(LinkKind::Wifi, "Wi-Fi"), "Wi-Fi");
        assert_eq!(show(LinkKind::Wifi, ""), "Wi-Fi");
    }
}
