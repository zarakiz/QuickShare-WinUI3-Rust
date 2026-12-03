use std::net::Ipv4Addr;
use windows::Win32::NetworkManagement::IpHelper::SendARP;

pub fn resolve_mac_for_ip(ip_str: &str) -> Option<String> {
    let ipv4: Ipv4Addr = ip_str.parse().ok()?;
    if ipv4.is_loopback() || ipv4.is_unspecified() {
        return None;
    }
    let dest_ip = u32::from_ne_bytes(ipv4.octets());
    let mut mac = [0u8; 8];
    let mut len: u32 = 6;
    let ret = unsafe { SendARP(dest_ip, 0, mac.as_mut_ptr() as *mut _, &mut len) };
    if ret == 0 && len == 6 {
        Some(format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        ))
    } else {
        None
    }
}
