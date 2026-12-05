use crate::arp::resolve_mac_for_ip;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// Official Google Nearby Share / Quick Share mDNS service type
/// SHA256("NearbySharing")[0..3] = FC9F5E, plus D42C8A
pub const SERVICE_TYPE: &str = "_FC9F5ED42C8A._tcp.local.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyDevice {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub ip: String,
    pub port: u16,
    pub visibility: u8,
    pub is_paired: bool,
}

pub fn endpoint_id_from_device_id(device_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(device_id.as_bytes());
    let digest = hasher.finalize();
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    (0..4)
        .map(|i| ALPHABET[(digest[i] as usize) % ALPHABET.len()] as char)
        .collect()
}

pub fn encode_endpoint_name(endpoint_id: &str) -> String {
    let mut buf = [0u8; 10];
    buf[0] = 0x23; // PCP=3 (P2P_POINT_TO_POINT), Version=1
    let ep_bytes = endpoint_id.as_bytes();
    for i in 0..4 {
        buf[1 + i] = *ep_bytes.get(i).unwrap_or(&b'A');
    }
    // SHA256("NearbySharing")[0..3] = [0xFC, 0x9F, 0x5E]
    buf[5] = 0xFC;
    buf[6] = 0x9F;
    buf[7] = 0x5E;
    buf[8] = 0x00;
    buf[9] = 0x00;
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn decode_endpoint_name(instance_name: &str) -> Option<String> {
    let raw = instance_name.split('.').next().unwrap_or(instance_name);
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    if bytes.len() < 8 {
        return None;
    }
    let ep = std::str::from_utf8(&bytes[1..5]).ok()?.to_string();
    Some(ep)
}

pub fn encode_endpoint_info(device_name: &str, visible: bool) -> Vec<u8> {
    // Byte 0: (version=0 << 5) | (invisible_bit << 4) | (device_type=3 (Laptop) << 1)
    let vis_bit: u8 = if visible { 0 } else { 1 };
    let header: u8 = (vis_bit << 4) | (3 << 1);
    let name_bytes = device_name.as_bytes();
    let name_len = name_bytes.len().min(200);

    let mut out = Vec::with_capacity(18 + name_len);
    out.push(header);
    out.extend_from_slice(&[0u8; 16]); // 16-byte salt/key (zeros when unauthenticated)
    out.push(name_len as u8);
    out.extend_from_slice(&name_bytes[..name_len]);
    out
}

pub fn decode_endpoint_info(n_txt: &str) -> Option<(String, String, bool)> {
    let trimmed = n_txt.trim().trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .ok()?;
    if bytes.len() < 18 {
        return None;
    }
    let header = bytes[0];
    let invisible = (header & 0x10) != 0;
    let dev_type_code = (header >> 1) & 0x07;
    let device_type = match dev_type_code {
        1 => "phone",
        2 => "tablet",
        3 => "desktop",
        _ => "unknown",
    }
    .to_string();

    let name_len = bytes[17] as usize;
    if name_len == 0 || bytes.len() < 18 + name_len {
        return None;
    }
    let name = String::from_utf8_lossy(&bytes[18..18 + name_len]).trim().to_string();
    if name.is_empty() {
        return None;
    }
    Some((name, device_type, !invisible))
}

pub struct DiscoveryService {
    daemon: ServiceDaemon,
    my_endpoint_id: String,
    port: u16,
    devices: Arc<Mutex<HashMap<String, NearbyDevice>>>,
    current_fullname: Mutex<Option<String>>,
}

impl DiscoveryService {
    pub fn start(
        my_device_id: String,
        my_name: String,
        port: u16,
        visible_to_everyone: bool,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Result<Arc<Self>, String> {
        let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS daemon error: {e}"))?;
        let devices = Arc::new(Mutex::new(HashMap::new()));
        let my_endpoint_id = endpoint_id_from_device_id(&my_device_id);

        let svc = Arc::new(Self {
            daemon,
            my_endpoint_id: my_endpoint_id.clone(),
            port,
            devices: devices.clone(),
            current_fullname: Mutex::new(None),
        });

        svc.update_advertisement(&my_name, visible_to_everyone)?;

        let receiver = svc
            .daemon
            .browse(SERVICE_TYPE)
            .map_err(|e| format!("mDNS browse error: {e}"))?;

        let my_ep = my_endpoint_id;
        let devices_clone = devices;
        let local_ips: std::collections::HashSet<String> = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .map(|iface| iface.ip().to_string())
            .collect();

        std::thread::spawn(move || {
            while let Ok(event) = receiver.recv() {
                let mut changed = false;
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let Some(ep_id) = decode_endpoint_name(info.get_fullname()) else {
                            continue;
                        };
                        if ep_id == my_ep {
                            continue;
                        }
                        let props = info.get_properties();
                        let Some(n_val) = props.get_property_val_str("n") else {
                            continue;
                        };
                        let (name, device_type, is_visible) = decode_endpoint_info(n_val)
                            .unwrap_or_else(|| {
                                let host = info.get_hostname().trim_end_matches('.').trim_end_matches(".local");
                                let friendly = if let Some(rest) = host.strip_prefix("Android_") {
                                    format!("Android 裝置 ({rest})")
                                } else {
                                    host.to_string()
                                };
                                (friendly, "phone".to_string(), true)
                            });

                        let v4_addrs: Vec<String> = info
                            .get_addresses()
                            .iter()
                            .filter_map(|ip| match ip {
                                IpAddr::V4(v4) if !v4.is_loopback() => {
                                    let s = v4.to_string();
                                    if local_ips.contains(&s) { None } else { Some(s) }
                                }
                                _ => None,
                            })
                            .collect();

                        let ip_opt = v4_addrs
                            .iter()
                            .find(|ip| resolve_mac_for_ip(ip).is_some())
                            .or_else(|| {
                                v4_addrs.iter().find(|ip| {
                                    ip.starts_with("192.168.") || ip.starts_with("10.") || ip.starts_with("172.")
                                })
                            })
                            .or_else(|| v4_addrs.first())
                            .cloned();

                        if let Some(ip) = ip_opt {
                            let mut map = devices_clone.lock().unwrap();
                            let final_name = if name.starts_with("Android 裝置") {
                                map.get(&ip)
                                    .filter(|old| !old.name.starts_with("Android 裝置"))
                                    .map(|old| old.name.clone())
                                    .unwrap_or(name)
                            } else {
                                name
                            };
                            let dev = NearbyDevice {
                                id: ep_id,
                                name: final_name,
                                device_type,
                                ip: ip.clone(),
                                port: info.get_port(),
                                visibility: if is_visible { 1 } else { 0 },
                                is_paired: false,
                            };
                            map.insert(ip, dev);
                            changed = true;
                        }
                    }
                    ServiceEvent::ServiceRemoved(_ty, fullname) => {
                        // Ignore transient mDNS ServiceRemoved events during TXT refreshes
                        // so nearby devices list does not flicker.
                        let _ = fullname;
                    }
                    _ => {}
                }
                if changed {
                    on_change();
                }
            }
        });

        Ok(svc)
    }

    fn build_service_info(&self, device_name: &str, visible_to_everyone: bool) -> Result<ServiceInfo, String> {
        let instance = encode_endpoint_name(&self.my_endpoint_id);
        let host = format!("{}.local.", self.my_endpoint_id);
        let n_b64 = URL_SAFE_NO_PAD.encode(encode_endpoint_info(device_name, visible_to_everyone));
        let props = [("n", n_b64.as_str())];

        ServiceInfo::new(
            SERVICE_TYPE,
            &instance,
            &host,
            "",
            self.port,
            &props[..],
        )
        .map_err(|e| format!("ServiceInfo error: {e}"))
        .map(|info| info.enable_addr_auto())
    }

    pub fn update_advertisement(&self, device_name: &str, visible_to_everyone: bool) -> Result<(), String> {
        let mut guard = self.current_fullname.lock().unwrap();
        if let Some(old) = guard.take() {
            let _ = self.daemon.unregister(&old);
        }

        let info = self.build_service_info(device_name, visible_to_everyone)?;
        let fullname = info.get_fullname().to_string();
        self.daemon
            .register(info)
            .map_err(|e| format!("mDNS register error: {e}"))?;
        *guard = Some(fullname);
        Ok(())
    }

    pub fn refresh_advertisement(&self, device_name: &str, visible_to_everyone: bool) -> Result<(), String> {
        let mut guard = self.current_fullname.lock().unwrap();
        let info = self.build_service_info(device_name, visible_to_everyone)?;
        let fullname = info.get_fullname().to_string();
        self.daemon
            .register(info)
            .map_err(|e| format!("mDNS register error: {e}"))?;
        *guard = Some(fullname);
        Ok(())
    }

    pub fn list_devices(&self) -> Vec<NearbyDevice> {
        let map = self.devices.lock().unwrap();
        let mut list: Vec<_> = map.values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}
