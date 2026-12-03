use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const TEN_MINUTES_SECS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityMode {
    PairedDevices = 0,
    Everyone = 1,
    EveryoneTenMinutes = 2,
}

impl VisibilityMode {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::PairedDevices),
            1 => Some(Self::Everyone),
            2 => Some(Self::EveryoneTenMinutes),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub public_key_hex: String,
    pub paired_at_unix: u64,
    #[serde(default)]
    pub mac_address: String,
    #[serde(default)]
    pub last_ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub save_dir: String,
    pub visibility_mode: VisibilityMode,
    pub ten_min_expires_at_unix: Option<u64>,
    pub paired_devices: Vec<PairedDevice>,
    pub identity_secret_hex: String,
    pub identity_public_hex: String,
    #[serde(default)]
    pub debug_logging: bool,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl AppConfig {
    pub fn default_path() -> PathBuf {
        let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("QuickShareClone").join("config.json")
    }

    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&text) {
                if cfg.enforce_ten_min_timeout(now_unix()) {
                    let _ = cfg.save(path);
                }
                return cfg;
            }
        }

        let host = hostname::get()
            .ok()
            .and_then(|s| s.into_string().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Windows-PC".to_string());

        let downloads = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join("Downloads"));

        let mut secret_bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut secret_bytes);
        let secret = x25519_dalek::StaticSecret::from(secret_bytes);
        let public = x25519_dalek::PublicKey::from(&secret);

        let cfg = Self {
            device_id: Uuid::new_v4().to_string(),
            device_name: host,
            save_dir: downloads.to_string_lossy().to_string(),
            visibility_mode: VisibilityMode::PairedDevices,
            ten_min_expires_at_unix: None,
            paired_devices: Vec::new(),
            identity_secret_hex: hex_encode(&secret_bytes),
            identity_public_hex: hex_encode(public.as_bytes()),
            debug_logging: false,
        };
        let _ = cfg.save(path);
        cfg
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }

    pub fn set_visibility(&mut self, mode: VisibilityMode, now: u64) {
        self.visibility_mode = mode;
        match mode {
            VisibilityMode::EveryoneTenMinutes => {
                self.ten_min_expires_at_unix = Some(now + TEN_MINUTES_SECS);
            }
            _ => {
                self.ten_min_expires_at_unix = None;
            }
        }
    }

    /// Returns true if the 10-minute timer expired and reverted to PairedDevices.
    pub fn enforce_ten_min_timeout(&mut self, now: u64) -> bool {
        if self.visibility_mode == VisibilityMode::EveryoneTenMinutes {
            if let Some(exp) = self.ten_min_expires_at_unix {
                if now >= exp {
                    self.visibility_mode = VisibilityMode::PairedDevices;
                    self.ten_min_expires_at_unix = None;
                    return true;
                }
            } else {
                self.visibility_mode = VisibilityMode::PairedDevices;
                return true;
            }
        }
        false
    }

    pub fn remaining_ten_min_seconds(&self, now: u64) -> u64 {
        if self.visibility_mode == VisibilityMode::EveryoneTenMinutes {
            if let Some(exp) = self.ten_min_expires_at_unix {
                return exp.saturating_sub(now);
            }
        }
        0
    }

    pub fn is_paired_verified(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        peer_mac: Option<&str>,
    ) -> bool {
        self.paired_devices.iter().any(|d| {
            // If both sides have a MAC address, require BOTH MAC and name to match (prevents name spoofing).
            if let Some(mac) = peer_mac.filter(|m| !m.is_empty()) {
                if !d.mac_address.is_empty() {
                    let name_ok = device_name
                        .map(|n| !n.is_empty() && d.name == n)
                        .unwrap_or(true);
                    return d.mac_address.eq_ignore_ascii_case(mac) && name_ok;
                }
            }
            // Fallback for loopback / unit tests where ARP MAC is unavailable: match exact device_id.
            d.id == device_id
        })
    }

    pub fn upsert_paired_device(
        &mut self,
        id: String,
        name: String,
        public_key_hex: String,
        mac_address: String,
        last_ip: String,
        now: u64,
    ) {
        let existing = if !mac_address.is_empty() {
            self.paired_devices
                .iter_mut()
                .find(|d| d.mac_address.eq_ignore_ascii_case(&mac_address) || (d.mac_address.is_empty() && d.name == name))
        } else {
            self.paired_devices.iter_mut().find(|d| d.id == id)
        };

        if let Some(existing) = existing {
            existing.id = id;
            existing.name = name;
            existing.public_key_hex = public_key_hex;
            if !mac_address.is_empty() {
                existing.mac_address = mac_address;
            }
            if !last_ip.is_empty() {
                existing.last_ip = last_ip;
            }
            existing.paired_at_unix = now;
        } else {
            self.paired_devices.push(PairedDevice {
                id,
                name,
                public_key_hex,
                paired_at_unix: now,
                mac_address,
                last_ip,
            });
        }
    }

    pub fn remove_paired_device(&mut self, id: &str) -> bool {
        let before = self.paired_devices.len();
        self.paired_devices.retain(|d| d.id != id);
        self.paired_devices.len() != before
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_minute_mode_reverts_to_paired_devices() {
        let tmp = std::env::temp_dir().join(format!("qs_cfg_test_{}.json", Uuid::new_v4()));
        let mut cfg = AppConfig::load_or_create(&tmp);
        assert_eq!(cfg.visibility_mode, VisibilityMode::PairedDevices);

        cfg.set_visibility(VisibilityMode::EveryoneTenMinutes, 1000);
        assert_eq!(cfg.visibility_mode, VisibilityMode::EveryoneTenMinutes);
        assert_eq!(cfg.remaining_ten_min_seconds(1120), 480);
        assert!(!cfg.enforce_ten_min_timeout(1599));

        assert!(cfg.enforce_ten_min_timeout(1600));
        assert_eq!(cfg.visibility_mode, VisibilityMode::PairedDevices);
        assert_eq!(cfg.ten_min_expires_at_unix, None);
        let _ = fs::remove_file(tmp);
    }
}
