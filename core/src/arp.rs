use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::NetworkManagement::IpHelper::SendARP;

static MAC_CACHE: OnceLock<Mutex<HashMap<String, (Option<String>, Instant)>>> = OnceLock::new();
const CACHE_TTL: Duration = Duration::from_secs(30);

pub fn resolve_mac_for_ip(ip_str: &str) -> Option<String> {
    let ipv4: Ipv4Addr = ip_str.parse().ok()?;
    if ipv4.is_loopback() || ipv4.is_unspecified() {
        return None;
    }

    let cache = MAC_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap();
        if let Some((cached, ts)) = guard.get(ip_str) {
            if ts.elapsed() < CACHE_TTL {
                return cached.clone();
            }
        }
    }

    let dest_ip = u32::from_ne_bytes(ipv4.octets());
    let mut mac = [0u8; 8];
    let mut len: u32 = 6;
    let ret = unsafe { SendARP(dest_ip, 0, mac.as_mut_ptr() as *mut _, &mut len) };
    let result = if ret == 0 && len == 6 {
        Some(format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        ))
    } else {
        None
    };

    let mut guard = cache.lock().unwrap();
    guard.insert(ip_str.to_string(), (result.clone(), Instant::now()));
    result
}
