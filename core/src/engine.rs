use crate::arp::resolve_mac_for_ip;
use crate::ble::BleAdvertiser;
use crate::config::{now_unix, AppConfig, PairedDevice, VisibilityMode};
use crate::discovery::{
    encode_endpoint_info, endpoint_id_from_device_id, DiscoveryService, NearbyDevice,
};
use crate::proto::{
    offline_type, sharing_type, ConnectionRequestFrame, ConnectionResponseFrame,
    DisconnectionFrame, FileMetadata, IntroductionFrame, KeepAliveFrame, OfflineFrame,
    OfflineV1Frame, OsInfo, PairedKeyEncryptionFrame, PairedKeyResultFrame, PayloadChunk,
    PayloadHeader, PayloadTransferFrame, SharingConnectionResponseFrame, SharingFrame,
    SharingV1Frame,
};
use crate::ukey2::{read_frame, write_frame, D2DSession};
use prost::Message;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Semaphore};
use uuid::Uuid;
use walkdir::WalkDir;

const CHUNK_SIZE: usize = 512 * 1024;
const MAX_CONCURRENT_INCOMING: usize = 16;
const HANDSHAKE_TIMEOUT_SECS: u64 = 15;
const IO_TIMEOUT_SECS: u64 = 60;
const MAX_BYTES_PAYLOAD: usize = 1024 * 1024;
const MAX_BYTES_BUFFERS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Incoming,
    Outgoing,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Connecting,
    WaitingForPinAcceptance,
    Transferring,
    Completed,
    Declined,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferSnapshot {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub status: TransferStatus,
    pub peer_id: String,
    pub peer_name: String,
    pub is_paired: bool,
    pub pin_code: String,
    pub files_done: usize,
    pub total_files: usize,
    pub current_file: String,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub speed_bps: f64,
    pub eta_seconds: u64,
    pub error_message: Option<String>,
    pub saved_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub device_id: String,
    pub device_name: String,
    pub save_dir: String,
    pub visibility_mode: VisibilityMode,
    pub remaining_ten_min_seconds: u64,
    pub debug_logging: bool,
    pub auto_accept_paired: bool,
    pub paired_devices: Vec<PairedDevice>,
    pub nearby_devices: Vec<NearbyDevice>,
    pub transfers: Vec<TransferSnapshot>,
}

struct PendingApproval {
    resp_tx: oneshot::Sender<(bool, bool)>,
}

struct SpeedTracker {
    window_start: Instant,
    window_bytes: u64,
    smoothed_bps: f64,
}

impl SpeedTracker {
    fn new() -> Self {
        Self {
            window_start: Instant::now(),
            window_bytes: 0,
            smoothed_bps: 0.0,
        }
    }

    fn record(&mut self, bytes: u64) -> Option<f64> {
        self.window_bytes += bytes;
        let elapsed = self.window_start.elapsed().as_secs_f64();
        if elapsed >= 0.25 {
            let instant_bps = self.window_bytes as f64 / elapsed;
            if self.smoothed_bps == 0.0 {
                self.smoothed_bps = instant_bps;
            } else {
                self.smoothed_bps = self.smoothed_bps * 0.6 + instant_bps * 0.4;
            }
            self.window_start = Instant::now();
            self.window_bytes = 0;
            Some(self.smoothed_bps)
        } else {
            None
        }
    }
}

pub struct Engine {
    runtime: tokio::runtime::Runtime,
    config_path: PathBuf,
    config: Arc<Mutex<AppConfig>>,
    discovery: Arc<Mutex<Option<Arc<DiscoveryService>>>>,
    ble: BleAdvertiser,
    transfers: Arc<Mutex<Vec<TransferSnapshot>>>,
    pending_approvals: Arc<Mutex<HashMap<String, PendingApproval>>>,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    notify_cb: Arc<Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>>,
}

impl Engine {
    pub fn start(
        config_path: PathBuf,
        notify_cb: Option<Box<dyn Fn(String) + Send + Sync>>,
    ) -> Result<Arc<Self>, String> {
        let cfg = AppConfig::load_or_create(&config_path);
        DEBUG_ENABLED.store(cfg.debug_logging, Ordering::Relaxed);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime error: {e}"))?;

        let engine = Arc::new(Self {
            runtime,
            config_path,
            config: Arc::new(Mutex::new(cfg)),
            discovery: Arc::new(Mutex::new(None)),
            ble: BleAdvertiser::new(),
            transfers: Arc::new(Mutex::new(Vec::new())),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            cancel_flags: Arc::new(Mutex::new(HashMap::new())),
            notify_cb: Arc::new(Mutex::new(notify_cb)),
        });

        let listener = engine
            .runtime
            .block_on(TcpListener::bind("0.0.0.0:0"))
            .map_err(|e| format!("TCP bind error: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local_addr error: {e}"))?
            .port();

        let (my_id, my_name) = {
            let g = engine.config.lock().unwrap();
            (g.device_id.clone(), g.device_name.clone())
        };

        // Keep BLE 0xFEF3 and mDNS active across all 3 modes so paired phones
        // do not treat the PC as sleeping/screen-off; enforce PairedDevices in handle_incoming.
        engine.ble.set_active(true);

        let eng_for_mdns = Arc::downgrade(&engine);
        let disc = DiscoveryService::start(my_id, my_name, port, true, move || {
            if let Some(e) = eng_for_mdns.upgrade() {
                e.emit_snapshot();
            }
        })?;
        *engine.discovery.lock().unwrap() = Some(disc);

        // TCP accept loop with concurrency cap
        let eng_accept = Arc::downgrade(&engine);
        let conn_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_INCOMING));
        engine.runtime.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        let Ok(permit) = conn_semaphore.clone().try_acquire_owned() else {
                            debug_log("accept_loop: max concurrent incoming connections reached, dropping");
                            drop(stream);
                            continue;
                        };
                        if let Some(eng) = eng_accept.upgrade() {
                            tokio::spawn(async move {
                                let _permit = permit;
                                eng.handle_incoming(stream).await;
                            });
                        } else {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // 1-second timer for 10-minute mode countdown & auto-revert, plus 30s presence refresh
        let eng_timer = Arc::downgrade(&engine);
        engine.runtime.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            let mut ticks: u64 = 0;
            loop {
                interval.tick().await;
                ticks = ticks.wrapping_add(1);
                let Some(eng) = eng_timer.upgrade() else {
                    break;
                };
                let (should_emit, expired_name) = {
                    let mut cfg = eng.config.lock().unwrap();
                    let was_ten_min = cfg.visibility_mode == VisibilityMode::EveryoneTenMinutes;
                    let expired = cfg.enforce_ten_min_timeout(now_unix());
                    if expired {
                        let _ = cfg.save(&eng.config_path);
                        (true, Some(cfg.device_name.clone()))
                    } else {
                        (was_ten_min, None)
                    }
                };
                if let Some(_name) = expired_name {
                    // Keep BLE and mDNS active; visibility enforcement is handled in handle_incoming
                }
                if ticks % 30 == 0 {
                    eng.refresh_presence();
                }
                if should_emit {
                    eng.emit_snapshot();
                }
            }
        });

        engine.emit_snapshot();
        Ok(engine)
    }

    pub fn snapshot_json(&self) -> String {
        let now = now_unix();
        let cfg = self.config.lock().unwrap().clone();
        let mut nearby = self
            .discovery
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.list_devices())
            .unwrap_or_default();
        for d in &mut nearby {
            let mac = if is_private_lan_ip(&d.ip) {
                resolve_mac_for_ip(&d.ip)
            } else {
                None
            };
            if cfg.is_paired_verified(&d.id, Some(&d.name), mac.as_deref()) {
                d.is_paired = true;
            } else if let Some(m) = mac.as_deref() {
                if let Some(pd) = cfg
                    .paired_devices
                    .iter()
                    .find(|p| !p.mac_address.is_empty() && p.mac_address.eq_ignore_ascii_case(m))
                {
                    d.is_paired = true;
                    if d.name.starts_with("Android 裝置") && !pd.name.is_empty() {
                        d.name = pd.name.clone();
                    }
                } else {
                    d.is_paired = false;
                }
            } else {
                d.is_paired = false;
            }
        }

        // Deduplicate devices with the same display name (e.g., phone advertising multiple
        // virtual/hotspot/carrier interfaces), preferring paired > ARP-reachable > private LAN IPs.
        let mut deduped: Vec<NearbyDevice> = Vec::with_capacity(nearby.len());
        for d in nearby {
            if let Some(existing) = deduped.iter_mut().find(|x| x.name == d.name) {
                let score = |dev: &NearbyDevice| -> (bool, bool, bool) {
                    (
                        dev.is_paired,
                        is_private_lan_ip(&dev.ip) && resolve_mac_for_ip(&dev.ip).is_some(),
                        is_private_lan_ip(&dev.ip),
                    )
                };
                if score(&d) > score(existing) {
                    *existing = d;
                }
            } else {
                deduped.push(d);
            }
        }
        let nearby = deduped;
        let transfers = self.transfers.lock().unwrap().clone();
        let snap = EngineSnapshot {
            device_id: cfg.device_id.clone(),
            device_name: cfg.device_name.clone(),
            save_dir: cfg.save_dir.clone(),
            visibility_mode: cfg.visibility_mode,
            remaining_ten_min_seconds: cfg.remaining_ten_min_seconds(now),
            debug_logging: cfg.debug_logging,
            auto_accept_paired: cfg.auto_accept_paired,
            paired_devices: cfg.paired_devices.clone(),
            nearby_devices: nearby,
            transfers,
        };
        serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string())
    }

    fn emit_snapshot(&self) {
        let json = self.snapshot_json();
        if let Some(cb) = self.notify_cb.lock().unwrap().as_ref() {
            cb(json);
        }
    }

    fn refresh_presence(&self) {
        self.ble.ensure_active();
    }

    pub fn set_visibility(&self, mode: VisibilityMode) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.set_visibility(mode, now_unix());
            let _ = cfg.save(&self.config_path);
        }
        self.refresh_presence();
        self.emit_snapshot();
    }

    pub fn set_device_name(&self, name: String) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let visible = {
            let mut cfg = self.config.lock().unwrap();
            cfg.device_name = trimmed.clone();
            let _ = cfg.save(&self.config_path);
            cfg.visibility_mode != VisibilityMode::PairedDevices
        };
        if let Some(disc) = self.discovery.lock().unwrap().as_ref() {
            let _ = disc.update_advertisement(&trimmed, visible);
        }
        self.emit_snapshot();
    }

    pub fn set_save_dir(&self, dir: String) {
        if dir.trim().is_empty() {
            return;
        }
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.save_dir = dir;
            let _ = cfg.save(&self.config_path);
        }
        self.emit_snapshot();
    }

    pub fn set_debug_logging(&self, enabled: bool) {
        DEBUG_ENABLED.store(enabled, Ordering::Relaxed);
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.debug_logging = enabled;
            let _ = cfg.save(&self.config_path);
        }
        self.emit_snapshot();
    }

    pub fn set_auto_accept_paired(&self, enabled: bool) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.auto_accept_paired = enabled;
            let _ = cfg.save(&self.config_path);
        }
        self.emit_snapshot();
    }

    pub fn remove_paired_device(&self, id: &str) -> bool {
        let removed = {
            let mut cfg = self.config.lock().unwrap();
            let r = cfg.remove_paired_device(id);
            if r {
                let _ = cfg.save(&self.config_path);
            }
            r
        };
        if removed {
            self.emit_snapshot();
        }
        removed
    }

    pub fn accept_transfer(&self, transfer_id: &str, pair_device: bool) -> bool {
        if let Some(pending) = self.pending_approvals.lock().unwrap().remove(transfer_id) {
            let _ = pending.resp_tx.send((true, pair_device));
            return true;
        }
        false
    }

    pub fn decline_transfer(&self, transfer_id: &str) -> bool {
        if let Some(pending) = self.pending_approvals.lock().unwrap().remove(transfer_id) {
            let _ = pending.resp_tx.send((false, false));
            return true;
        }
        false
    }

    pub fn cancel_transfer(&self, transfer_id: &str) -> bool {
        if let Some(flag) = self.cancel_flags.lock().unwrap().get(transfer_id) {
            flag.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    pub fn dismiss_transfer(&self, transfer_id: &str) -> bool {
        let removed = {
            let mut g = self.transfers.lock().unwrap();
            let before = g.len();
            g.retain(|t| t.transfer_id != transfer_id);
            g.len() != before
        };
        if removed {
            self.emit_snapshot();
        }
        removed
    }

    fn upsert_transfer(&self, snap: TransferSnapshot) {
        let mut g = self.transfers.lock().unwrap();
        if let Some(existing) = g.iter_mut().find(|t| t.transfer_id == snap.transfer_id) {
            *existing = snap;
        } else {
            g.insert(0, snap);
        }
    }

    pub fn send_files(self: &Arc<Self>, target_device_id: String, paths: Vec<String>) -> Result<(), String> {
        let target = {
            let disc = self.discovery.lock().unwrap();
            let d = disc.as_ref().ok_or("Discovery not initialized")?;
            d.list_devices()
                .into_iter()
                .find(|x| x.id == target_device_id)
                .ok_or("找不到目標裝置")?
        };
        self.send_to_addr(target.id, target.name, format!("{}:{}", target.ip, target.port), paths)
    }

    pub fn send_to_addr(
        self: &Arc<Self>,
        target_id: String,
        target_name: String,
        addr: String,
        paths: Vec<String>,
    ) -> Result<(), String> {
        let files = collect_files(&paths)?;
        if files.is_empty() {
            return Err("沒有可傳送的檔案".to_string());
        }
        let total_bytes: u64 = files.iter().map(|(_, _, s)| *s).sum();
        let transfer_id = Uuid::new_v4().to_string();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_flags
            .lock()
            .unwrap()
            .insert(transfer_id.clone(), cancel_flag.clone());

        let is_paired = self
            .config
            .lock()
            .unwrap()
            .is_paired_verified(&target_id, Some(&target_name), None);
        self.upsert_transfer(TransferSnapshot {
            transfer_id: transfer_id.clone(),
            direction: TransferDirection::Outgoing,
            status: TransferStatus::Connecting,
            peer_id: target_id.clone(),
            peer_name: target_name.clone(),
            is_paired,
            pin_code: "----".to_string(),
            files_done: 0,
            total_files: files.len(),
            current_file: files[0].1.clone(),
            bytes_transferred: 0,
            total_bytes,
            speed_bps: 0.0,
            eta_seconds: 0,
            error_message: None,
            saved_dir: None,
        });
        self.emit_snapshot();

        let eng = Arc::clone(self);
        self.runtime.spawn(async move {
            eng.run_outgoing(transfer_id, addr, files, total_bytes, cancel_flag).await;
        });

        Ok(())
    }

    async fn run_outgoing(
        self: Arc<Self>,
        transfer_id: String,
        addr: String,
        files: Vec<(PathBuf, String, u64)>,
        total_bytes: u64,
        cancel_flag: Arc<AtomicBool>,
    ) {
        let res: Result<(), String> = async {
            let mut stream = TcpStream::connect(&addr)
                .await
                .map_err(|e| format!("連線失敗: {e}"))?;
            let _ = stream.set_nodelay(true);

            let (my_ep, my_name) = {
                let cfg = self.config.lock().unwrap();
                (
                    endpoint_id_from_device_id(&cfg.device_id),
                    cfg.device_name.clone(),
                )
            };

            let ep_info = encode_endpoint_info(&my_name, true);
            let conn_req = OfflineFrame {
                version: Some(1),
                v1: Some(OfflineV1Frame {
                    r#type: Some(offline_type::CONNECTION_REQUEST),
                    connection_request: Some(ConnectionRequestFrame {
                        endpoint_id: Some(my_ep),
                        endpoint_name: Some(my_name),
                        handshake_data: None,
                        nonce: Some(rand::thread_rng().gen()),
                        mediums: vec![5], // WIFI_LAN
                        endpoint_info: Some(ep_info),
                        keep_alive_interval_millis: Some(5000),
                        keep_alive_timeout_millis: Some(30000),
                    }),
                    ..Default::default()
                }),
            };
            write_frame(&mut stream, &conn_req.encode_to_vec())
                .await
                .map_err(|e| format!("傳送連線請求失敗: {e}"))?;

            let mut session = D2DSession::handshake_initiator(&mut stream).await?;
            let pin = session.pin_code.clone();

            // Plaintext ConnectionResponse exchange
            let conn_resp = OfflineFrame {
                version: Some(1),
                v1: Some(OfflineV1Frame {
                    r#type: Some(offline_type::CONNECTION_RESPONSE),
                    connection_response: Some(ConnectionResponseFrame {
                        status: Some(0),
                        handshake_data: None,
                        response: Some(1),
                        os_info: Some(OsInfo { r#type: Some(3) }), // WINDOWS
                    }),
                    ..Default::default()
                }),
            };
            write_frame(&mut stream, &conn_resp.encode_to_vec())
                .await
                .map_err(|e| format!("傳送連線回應失敗: {e}"))?;

            let peer_resp_raw = read_frame(&mut stream)
                .await
                .map_err(|e| format!("讀取連線回應失敗: {e}"))?;
            let peer_resp = OfflineFrame::decode(peer_resp_raw.as_slice())
                .map_err(|e| format!("解析連線回應失敗: {e}"))?;
            if peer_resp
                .v1
                .and_then(|v| v.connection_response)
                .and_then(|c| c.status)
                != Some(0)
            {
                return Err("對方拒絕連線（可能僅限已配對過的裝置）".into());
            }

            {
                let mut g = self.transfers.lock().unwrap();
                if let Some(t) = g.iter_mut().find(|t| t.transfer_id == transfer_id) {
                    t.pin_code = pin;
                    t.status = TransferStatus::WaitingForPinAcceptance;
                }
            }
            self.emit_snapshot();

            debug_log("run_outgoing: ConnectionResponse ok, starting PKE");
            // PairedKeyEncryption exchange (unauthenticated)
            let pke = SharingFrame {
                version: Some(1),
                v1: Some(SharingV1Frame {
                    r#type: Some(sharing_type::PAIRED_KEY_ENCRYPTION),
                    paired_key_encryption: Some(PairedKeyEncryptionFrame {
                        signed_data: Some(vec![]),
                        secret_id_hash: Some(vec![]),
                        optional_signed_data: None,
                    }),
                    ..Default::default()
                }),
            };
            send_sharing_bytes(&mut stream, &mut session, &pke).await?;
            debug_log("run_outgoing: PKE sent, waiting peer PKE");
            let _ = recv_sharing_frame(&mut stream, &mut session).await?; // Peer PairedKeyEncryption
            debug_log("run_outgoing: peer PKE received, sending PKR");

            let pkr = SharingFrame {
                version: Some(1),
                v1: Some(SharingV1Frame {
                    r#type: Some(sharing_type::PAIRED_KEY_RESULT),
                    paired_key_result: Some(PairedKeyResultFrame { status: Some(3) }), // UNABLE
                    ..Default::default()
                }),
            };
            send_sharing_bytes(&mut stream, &mut session, &pkr).await?;
            debug_log("run_outgoing: PKR sent, waiting peer PKR");
            let _ = recv_sharing_frame(&mut stream, &mut session).await?; // Peer PairedKeyResult
            debug_log("run_outgoing: peer PKR received, sending Introduction");

            // Send IntroductionFrame
            let mut file_metas = Vec::with_capacity(files.len());
            let mut payload_ids = Vec::with_capacity(files.len());
            for (idx, (_, name, size)) in files.iter().enumerate() {
                let pid: i64 = rand::thread_rng().gen_range(100_000..i64::MAX);
                payload_ids.push(pid);
                file_metas.push(FileMetadata {
                    name: Some(name.clone()),
                    r#type: Some(guess_file_type(name)),
                    payload_id: Some(pid),
                    size: Some(*size as i64),
                    mime_type: Some(guess_mime_type(name).to_string()),
                    id: Some((idx + 1) as i64),
                    parent_folder: None,
                });
            }

            let intro = SharingFrame {
                version: Some(1),
                v1: Some(SharingV1Frame {
                    r#type: Some(sharing_type::INTRODUCTION),
                    introduction: Some(IntroductionFrame {
                        file_metadata: file_metas,
                        text_metadata: vec![],
                        required_package: None,
                    }),
                    ..Default::default()
                }),
            };
            send_sharing_bytes(&mut stream, &mut session, &intro).await?;

            // Wait for Acceptance Response
            let resp_frame = recv_sharing_frame(&mut stream, &mut session).await?;
            let accepted = resp_frame
                .v1
                .and_then(|v| v.connection_response)
                .and_then(|r| r.status)
                == Some(1);
            if !accepted {
                self.update_transfer_status(&transfer_id, TransferStatus::Declined, None);
                return Ok(());
            }

            self.update_transfer_status(&transfer_id, TransferStatus::Transferring, None);
            let mut tracker = SpeedTracker::new();
            let mut sent_total: u64 = 0;

            struct OutgoingChunk {
                file_idx: usize,
                pid: i64,
                name: String,
                size: u64,
                offset: i64,
                data: Vec<u8>,
                is_last: bool,
            }

            let (tx, mut rx) = mpsc::channel::<Result<OutgoingChunk, String>>(32);
            let total_files_count = files.len();
            let reader_files = files.clone();
            let reader_pids = payload_ids.clone();
            let reader_cancel = cancel_flag.clone();
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = vec![0u8; CHUNK_SIZE];
                for (idx, (path, name, size)) in reader_files.into_iter().enumerate() {
                    let pid = reader_pids[idx];
                    let mut f = match std::fs::File::open(&path) {
                        Ok(f) => f,
                        Err(e) => {
                            let _ = tx.blocking_send(Err(format!("開啟檔案失敗: {e}")));
                            return;
                        }
                    };
                    let mut offset: i64 = 0;

                    loop {
                        if reader_cancel.load(Ordering::SeqCst) {
                            return;
                        }
                        let n = match f.read(&mut buf) {
                            Ok(n) => n,
                            Err(e) => {
                                let _ = tx.blocking_send(Err(format!("讀取檔案失敗: {e}")));
                                return;
                            }
                        };
                        if n == 0 {
                            break;
                        }
                        if tx
                            .blocking_send(Ok(OutgoingChunk {
                                file_idx: idx,
                                pid,
                                name: name.clone(),
                                size,
                                offset,
                                data: buf[..n].to_vec(),
                                is_last: false,
                            }))
                            .is_err()
                        {
                            return;
                        }
                        offset += n as i64;
                    }

                    if tx
                        .blocking_send(Ok(OutgoingChunk {
                            file_idx: idx,
                            pid,
                            name,
                            size,
                            offset,
                            data: Vec::new(),
                            is_last: true,
                        }))
                        .is_err()
                    {
                        return;
                    }
                }
            });

            struct OutgoingMeta {
                file_idx: usize,
                name: String,
                data_len: u64,
                is_last: bool,
            }

            let (enc_tx, mut enc_rx) = mpsc::channel::<Result<(OutgoingMeta, Vec<u8>), String>>(8);
            let enc_cancel = cancel_flag.clone();
            let enc_handle = tokio::spawn(async move {
                while let Some(item) = rx.recv().await {
                    if enc_cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let chunk = match item {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = enc_tx.send(Err(e)).await;
                            return Err("讀取取消".to_string());
                        }
                    };
                    let data_len = chunk.data.len() as u64;
                    let meta = OutgoingMeta {
                        file_idx: chunk.file_idx,
                        name: chunk.name.clone(),
                        data_len,
                        is_last: chunk.is_last,
                    };
                    let frame = OfflineFrame {
                        version: Some(1),
                        v1: Some(OfflineV1Frame {
                            r#type: Some(offline_type::PAYLOAD_TRANSFER),
                            payload_transfer: Some(PayloadTransferFrame {
                                packet_type: Some(1), // DATA
                                payload_header: Some(PayloadHeader {
                                    id: Some(chunk.pid),
                                    r#type: Some(2), // FILE
                                    total_size: Some(chunk.size as i64),
                                    is_sensitive: Some(false),
                                    file_name: Some(chunk.name),
                                    parent_folder: None,
                                }),
                                payload_chunk: Some(PayloadChunk {
                                    offset: Some(chunk.offset),
                                    flags: Some(if chunk.is_last { 1 } else { 0 }),
                                    body: Some(chunk.data),
                                }),
                                control_message: None,
                            }),
                            ..Default::default()
                        }),
                    };
                    match session.encrypt_framed(frame.encode_to_vec()) {
                        Ok(framed) => {
                            if enc_tx.send(Ok((meta, framed))).await.is_err() {
                                return Err("傳送工作已中止".to_string());
                            }
                        }
                        Err(e) => {
                            let _ = enc_tx.send(Err(e.clone())).await;
                            return Err(e);
                        }
                    }
                }
                Ok::<D2DSession, String>(session)
            });

            let mut last_out_ui_emit = Instant::now();
            while let Some(item) = enc_rx.recv().await {
                if cancel_flag.load(Ordering::SeqCst) {
                    self.update_transfer_status(&transfer_id, TransferStatus::Cancelled, None);
                    return Ok(());
                }
                let (meta, framed) = item?;
                stream
                    .write_all(&framed)
                    .await
                    .map_err(|e| format!("send offline frame: {e}"))?;

                if meta.is_last {
                    if meta.file_idx + 1 >= total_files_count
                        || last_out_ui_emit.elapsed() >= Duration::from_millis(200)
                    {
                        self.update_transfer_progress(
                            &transfer_id,
                            meta.file_idx + 1,
                            &meta.name,
                            sent_total,
                            tracker.smoothed_bps,
                            0,
                        );
                        last_out_ui_emit = Instant::now();
                    }
                } else {
                    sent_total += meta.data_len;
                    if let Some(speed) = tracker.record(meta.data_len) {
                        let rem = total_bytes.saturating_sub(sent_total);
                        let eta = if speed > 1.0 { (rem as f64 / speed).ceil() as u64 } else { 0 };
                        self.update_transfer_progress(
                            &transfer_id,
                            meta.file_idx,
                            &meta.name,
                            sent_total,
                            speed,
                            eta,
                        );
                        last_out_ui_emit = Instant::now();
                    }
                }
            }

            let mut session = enc_handle
                .await
                .map_err(|e| format!("加密工作異常: {e}"))??;

            // Gracefully notify peer and wait briefly for peer to finish reading / ack disconnect
            let disc = OfflineFrame {
                version: Some(1),
                v1: Some(OfflineV1Frame {
                    r#type: Some(offline_type::DISCONNECTION),
                    disconnection: Some(DisconnectionFrame {
                        request_safe_to_disconnect: Some(true),
                        ack_safe_to_disconnect: Some(false),
                    }),
                    ..Default::default()
                }),
            };
            let _ = send_encrypted_offline(&mut stream, &mut session, &disc).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                while let Ok(frame) = recv_encrypted_offline(&mut stream, &mut session).await {
                    if let Some(v1) = frame.v1 {
                        if v1.r#type == Some(offline_type::DISCONNECTION) {
                            break;
                        }
                    }
                }
            })
            .await;

            self.update_transfer_status(&transfer_id, TransferStatus::Completed, None);
            Ok(())
        }
        .await;

        if let Err(err) = res {
            self.update_transfer_status(&transfer_id, TransferStatus::Failed, Some(err));
        }
        self.cancel_flags.lock().unwrap().remove(&transfer_id);
    }

    async fn handle_incoming(self: Arc<Self>, mut stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        debug_log("handle_incoming: new TCP connection");
        let Ok(Ok(req_raw)) = tokio::time::timeout(
            Duration::from_secs(HANDSHAKE_TIMEOUT_SECS),
            read_frame(&mut stream),
        )
        .await
        else {
            debug_log("handle_incoming: failed or timed out reading ConnectionRequest");
            return;
        };
        let Ok(req_frame) = OfflineFrame::decode(req_raw.as_slice()) else {
            debug_log("handle_incoming: failed to decode OfflineFrame");
            return;
        };
        let Some(conn_req) = req_frame.v1.and_then(|v| v.connection_request) else {
            debug_log("handle_incoming: missing connection_request");
            return;
        };
        debug_log(&format!("handle_incoming: ConnectionRequest from {:?}", conn_req.endpoint_name));

        let peer_id = conn_req.endpoint_id.unwrap_or_else(|| "UNKNOWN".into());
        let raw_ep_name = conn_req.endpoint_name.unwrap_or_default();
        let peer_name = if let Some(ei) = conn_req.endpoint_info.as_deref() {
            extract_name_from_endpoint_info(ei)
        } else {
            None
        }
        .or_else(|| extract_name_from_endpoint_info(raw_ep_name.as_bytes()))
        .unwrap_or_else(|| {
            let cleaned: String = raw_ep_name.chars().filter(|c| !c.is_control()).collect();
            if cleaned.is_empty() { "Android 裝置".to_string() } else { cleaned }
        });

        let peer_ip = stream
            .peer_addr()
            .map(|a| a.ip().to_string())
            .unwrap_or_default();
        let peer_mac = resolve_mac_for_ip(&peer_ip);

        let (allowed, is_paired, save_dir) = {
            let mut cfg = self.config.lock().unwrap();
            let expired = cfg.enforce_ten_min_timeout(now_unix());
            if expired {
                let _ = cfg.save(&self.config_path);
            }
            let paired = cfg.is_paired_verified(&peer_id, Some(&peer_name), peer_mac.as_deref());
            let ok = match cfg.visibility_mode {
                VisibilityMode::PairedDevices => paired,
                VisibilityMode::Everyone | VisibilityMode::EveryoneTenMinutes => true,
            };
            (ok, paired, cfg.save_dir.clone())
        };

        let mut session = match tokio::time::timeout(
            Duration::from_secs(HANDSHAKE_TIMEOUT_SECS),
            D2DSession::handshake_responder(&mut stream),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                debug_log(&format!("handle_incoming: UKEY2 failed: {e}"));
                return;
            }
            Err(_) => {
                debug_log("handle_incoming: UKEY2 timed out");
                return;
            }
        };
        debug_log(&format!("handle_incoming: UKEY2 ok, pin={}", session.pin_code));

        // Plaintext ConnectionResponse
        let Ok(Ok(_)) = tokio::time::timeout(
            Duration::from_secs(HANDSHAKE_TIMEOUT_SECS),
            read_frame(&mut stream),
        )
        .await
        else {
            return;
        };
        let my_resp = OfflineFrame {
            version: Some(1),
            v1: Some(OfflineV1Frame {
                r#type: Some(offline_type::CONNECTION_RESPONSE),
                connection_response: Some(ConnectionResponseFrame {
                    status: Some(if allowed { 0 } else { 1 }),
                    handshake_data: None,
                    response: Some(if allowed { 1 } else { 2 }),
                    os_info: Some(OsInfo { r#type: Some(3) }),
                }),
                ..Default::default()
            }),
        };
        if write_frame(&mut stream, &my_resp.encode_to_vec()).await.is_err() {
            return;
        }
        if !allowed {
            return;
        }

        // Reactive OfflineFrame loop (matching quick_share_receiver) with strict bounds & timeouts
        let mut bytes_buffers: HashMap<i64, Vec<u8>> = HashMap::new();
        let mut paired_done = false;
        let mut transfer_id_opt: Option<String> = None;
        let mut cancel_flag_opt: Option<Arc<AtomicBool>> = None;
        let mut expected_files_meta: HashMap<i64, (String, u64)> = HashMap::new();
        let mut open_files_state: HashMap<i64, (u64, u64)> = HashMap::new();
        let mut tracker = SpeedTracker::new();
        let mut total_bytes: u64 = 0;
        let mut recv_total: u64 = 0;
        let mut files_done: usize = 0;
        let mut expected_files: usize = 0;
        let save_root = PathBuf::from(&save_dir);
        let _ = fs::create_dir_all(&save_root).await;

        const WRITE_WORKERS: usize = 8;
        enum IncomingWriteCmd {
            Open { pid: i64, name: String, declared_size: u64 },
            Write { pid: i64, data: Vec<u8> },
            Close { pid: i64 },
        }

        let mut write_txs: Vec<mpsc::Sender<IncomingWriteCmd>> = Vec::with_capacity(WRITE_WORKERS);
        let mut writer_handles: Vec<std::thread::JoinHandle<Result<(), String>>> = Vec::with_capacity(WRITE_WORKERS);
        for _ in 0..WRITE_WORKERS {
            let (tx, mut rx) = mpsc::channel::<IncomingWriteCmd>(64);
            let worker_root = save_root.clone();
            let handle = std::thread::spawn(move || {
                use std::io::Write;
                let mut writers: HashMap<i64, std::io::BufWriter<std::fs::File>> = HashMap::new();
                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        IncomingWriteCmd::Open { pid, name, declared_size } => {
                            let f = open_unique_file_sync(&worker_root, &name)?;
                            let cap = (declared_size as usize).clamp(4096, 2 * 1024 * 1024);
                            writers.insert(pid, std::io::BufWriter::with_capacity(cap, f));
                        }
                        IncomingWriteCmd::Write { pid, data } => {
                            if let Some(writer) = writers.get_mut(&pid) {
                                writer
                                    .write_all(&data)
                                    .map_err(|e| format!("寫入失敗: {e}"))?;
                            }
                        }
                        IncomingWriteCmd::Close { pid } => {
                            if let Some(mut writer) = writers.remove(&pid) {
                                writer
                                    .flush()
                                    .map_err(|e| format!("寫入緩衝失敗: {e}"))?;
                            }
                        }
                    }
                }
                Ok(())
            });
            write_txs.push(tx);
            writer_handles.push(handle);
        }
        let mut write_txs_opt = Some(write_txs);
        let mut writer_handles_opt = Some(writer_handles);
        let mut last_file_ui_emit = Instant::now();

        let (tcp_read, mut tcp_write) = stream.into_split();
        let (frame_tx, mut frame_rx) = mpsc::channel::<Result<Vec<u8>, String>>(64);
        tokio::spawn(async move {
            let mut buf_reader = BufReader::with_capacity(2 * 1024 * 1024, tcp_read);
            loop {
                match tokio::time::timeout(
                    Duration::from_secs(IO_TIMEOUT_SECS),
                    read_frame(&mut buf_reader),
                )
                .await
                {
                    Ok(Ok(raw)) => {
                        if frame_tx.send(Ok(raw)).await.is_err() {
                            break;
                        }
                    }
                    Ok(Err(e)) => {
                        let _ = frame_tx.send(Err(format!("read offline frame: {e}"))).await;
                        break;
                    }
                    Err(_) => {
                        let _ = frame_tx.send(Err("TIMEOUT".to_string())).await;
                        break;
                    }
                }
            }
        });

        loop {
            if let Some(cf) = &cancel_flag_opt {
                if cf.load(Ordering::SeqCst) {
                    if let Some(tid) = &transfer_id_opt {
                        self.update_transfer_status(tid, TransferStatus::Cancelled, None);
                    }
                    break;
                }
            }
            let mut raw = match frame_rx.recv().await {
                Some(Ok(r)) => r,
                Some(Err(e)) if e == "TIMEOUT" => {
                    debug_log("handle_incoming: read timed out");
                    if let Some(tid) = &transfer_id_opt {
                        if files_done < expected_files {
                            self.update_transfer_status(tid, TransferStatus::Failed, Some("連線讀取逾時".into()));
                        }
                    }
                    break;
                }
                Some(Err(e)) => {
                    debug_log(&format!("handle_incoming: read_frame ended: {e}"));
                    if let Some(tid) = &transfer_id_opt {
                        if files_done < expected_files {
                            self.update_transfer_status(tid, TransferStatus::Failed, Some(e));
                        }
                    }
                    break;
                }
                None => {
                    if let Some(tid) = &transfer_id_opt {
                        if files_done < expected_files {
                            self.update_transfer_status(tid, TransferStatus::Failed, Some("連線已中斷".into()));
                        }
                    }
                    break;
                }
            };
            let frame = match session
                .decrypt_frame_in_place(&mut raw)
                .and_then(|plain| {
                    OfflineFrame::decode(plain)
                        .map_err(|e| format!("decode offline frame: {e}"))
                }) {
                Ok(f) => f,
                Err(e) => {
                    debug_log(&format!("handle_incoming: decrypt/decode ended: {e}"));
                    if let Some(tid) = &transfer_id_opt {
                        if files_done < expected_files {
                            self.update_transfer_status(tid, TransferStatus::Failed, Some(e));
                        }
                    }
                    break;
                }
            };
            let Some(v1) = frame.v1 else { continue };
            let ftype = v1.r#type.unwrap_or(0);

            if ftype == offline_type::KEEP_ALIVE {
                let is_ack = v1.keep_alive.as_ref().and_then(|k| k.ack).unwrap_or(false);
                if !is_ack {
                    let ka = OfflineFrame {
                        version: Some(1),
                        v1: Some(OfflineV1Frame {
                            r#type: Some(offline_type::KEEP_ALIVE),
                            keep_alive: Some(KeepAliveFrame {
                                ack: Some(true),
                                seq_num: None,
                            }),
                            ..Default::default()
                        }),
                    };
                    let _ = send_encrypted_offline(&mut tcp_write, &mut session, &ka).await;
                }
                continue;
            }

            if ftype == offline_type::DISCONNECTION {
                debug_log("handle_incoming: DISCONNECTION received");
                break;
            }

            if ftype != offline_type::PAYLOAD_TRANSFER {
                continue;
            }

            let Some(pt) = v1.payload_transfer else { continue };
            let Some(header) = pt.payload_header else { continue };
            let pid = header.id.unwrap_or(0);
            let ptype = header.r#type.unwrap_or(0);
            let Some(chunk) = pt.payload_chunk else { continue };
            let flags = chunk.flags.unwrap_or(0);
            let body = chunk.body.unwrap_or_default();

            if ptype == 1 {
                // BYTES (SharingFrame) with memory cap
                if !bytes_buffers.contains_key(&pid) && bytes_buffers.len() >= MAX_BYTES_BUFFERS {
                    debug_log("handle_incoming: too many concurrent BYTES buffers");
                    break;
                }
                let buf = bytes_buffers.entry(pid).or_default();
                if buf.len().saturating_add(body.len()) > MAX_BYTES_PAYLOAD {
                    debug_log("handle_incoming: BYTES payload exceeded 1 MB cap");
                    break;
                }
                buf.extend_from_slice(&body);
                if (flags & 1) != 0 {
                    let msg_bytes = bytes_buffers.remove(&pid).unwrap_or_default();
                    let Ok(sf) = SharingFrame::decode(msg_bytes.as_slice()) else { continue };
                    let st = sf.v1.as_ref().and_then(|v| v.r#type).unwrap_or(0);
                    debug_log(&format!("handle_incoming: SharingFrame type={st}"));

                    if st == sharing_type::PAIRED_KEY_ENCRYPTION {
                        let pke = SharingFrame {
                            version: Some(1),
                            v1: Some(SharingV1Frame {
                                r#type: Some(sharing_type::PAIRED_KEY_ENCRYPTION),
                                paired_key_encryption: Some(PairedKeyEncryptionFrame {
                                    signed_data: Some(vec![]),
                                    secret_id_hash: Some(vec![]),
                                    optional_signed_data: None,
                                }),
                                ..Default::default()
                            }),
                        };
                        let _ = send_sharing_bytes(&mut tcp_write, &mut session, &pke).await;
                    } else if st == sharing_type::PAIRED_KEY_RESULT {
                        if !paired_done {
                            paired_done = true;
                            let pkr = SharingFrame {
                                version: Some(1),
                                v1: Some(SharingV1Frame {
                                    r#type: Some(sharing_type::PAIRED_KEY_RESULT),
                                    paired_key_result: Some(PairedKeyResultFrame { status: Some(3) }),
                                    ..Default::default()
                                }),
                            };
                            let _ = send_sharing_bytes(&mut tcp_write, &mut session, &pkr).await;
                        }
                    } else if st == sharing_type::INTRODUCTION {
                        let Some(intro) = sf.v1.and_then(|v| v.introduction) else { continue };
                        let files = intro.file_metadata;
                        if files.is_empty() {
                            continue;
                        }
                        expected_files = files.len();
                        total_bytes = files.iter().map(|f| f.size.unwrap_or(0).max(0) as u64).sum();
                        for f in &files {
                            if let (Some(fpid), Some(name)) = (f.payload_id, f.name.clone()) {
                                let sz = f.size.unwrap_or(0).max(0) as u64;
                                expected_files_meta.insert(fpid, (name, sz));
                            }
                        }

                        let transfer_id = Uuid::new_v4().to_string();
                        let cancel_flag = Arc::new(AtomicBool::new(false));
                        self.cancel_flags.lock().unwrap().insert(transfer_id.clone(), cancel_flag.clone());
                        transfer_id_opt = Some(transfer_id.clone());
                        cancel_flag_opt = Some(cancel_flag);

                        let auto_accept = is_paired && self.config.lock().unwrap().auto_accept_paired;
                        let (accepted, pair_device) = if auto_accept {
                            self.upsert_transfer(TransferSnapshot {
                                transfer_id: transfer_id.clone(),
                                direction: TransferDirection::Incoming,
                                status: TransferStatus::Transferring,
                                peer_id: peer_id.clone(),
                                peer_name: peer_name.clone(),
                                is_paired,
                                pin_code: session.pin_code.clone(),
                                files_done: 0,
                                total_files: expected_files,
                                current_file: files.first().and_then(|f| f.name.clone()).unwrap_or_default(),
                                bytes_transferred: 0,
                                total_bytes,
                                speed_bps: 0.0,
                                eta_seconds: 0,
                                error_message: None,
                                saved_dir: Some(save_dir.clone()),
                            });
                            self.emit_snapshot();
                            (true, false)
                        } else {
                            let (tx, rx) = oneshot::channel();
                            self.pending_approvals
                                .lock()
                                .unwrap()
                                .insert(transfer_id.clone(), PendingApproval { resp_tx: tx });

                            self.upsert_transfer(TransferSnapshot {
                                transfer_id: transfer_id.clone(),
                                direction: TransferDirection::Incoming,
                                status: TransferStatus::WaitingForPinAcceptance,
                                peer_id: peer_id.clone(),
                                peer_name: peer_name.clone(),
                                is_paired,
                                pin_code: session.pin_code.clone(),
                                files_done: 0,
                                total_files: expected_files,
                                current_file: files.first().and_then(|f| f.name.clone()).unwrap_or_default(),
                                bytes_transferred: 0,
                                total_bytes,
                                speed_bps: 0.0,
                                eta_seconds: 0,
                                error_message: None,
                                saved_dir: Some(save_dir.clone()),
                            });
                            self.emit_snapshot();
                            rx.await.unwrap_or((false, false))
                        };
                        let resp_frame = SharingFrame {
                            version: Some(1),
                            v1: Some(SharingV1Frame {
                                r#type: Some(sharing_type::RESPONSE),
                                connection_response: Some(SharingConnectionResponseFrame {
                                    status: Some(if accepted { 1 } else { 2 }),
                                }),
                                ..Default::default()
                            }),
                        };
                        if send_sharing_bytes(&mut tcp_write, &mut session, &resp_frame).await.is_err() {
                            self.update_transfer_status(&transfer_id, TransferStatus::Failed, Some("傳送確認回應失敗".into()));
                            break;
                        }
                        if !accepted {
                            self.update_transfer_status(&transfer_id, TransferStatus::Declined, None);
                            break;
                        }
                        if pair_device {
                            let mut cfg = self.config.lock().unwrap();
                            cfg.upsert_paired_device(
                                peer_id.clone(),
                                peer_name.clone(),
                                String::new(),
                                peer_mac.clone().unwrap_or_default(),
                                peer_ip.clone(),
                                now_unix(),
                            );
                            let _ = cfg.save(&self.config_path);
                        }
                        self.update_transfer_status(&transfer_id, TransferStatus::Transferring, None);
                    }
                }
            } else if ptype == 2 {
                // FILE with strict payload_id, offset, and declared size enforcement
                let Some(transfer_id) = transfer_id_opt.as_ref() else { continue };
                let Some((name, declared_size)) = expected_files_meta.get(&pid).cloned() else {
                    self.update_transfer_status(transfer_id, TransferStatus::Failed, Some("收到未經核准的檔案識別碼".into()));
                    break;
                };

                let worker_idx = (pid as u64 as usize) % WRITE_WORKERS;
                if !open_files_state.contains_key(&pid) {
                    open_files_state.insert(pid, (0, declared_size));
                    if let Some(txs) = write_txs_opt.as_ref() {
                        if txs[worker_idx]
                            .send(IncomingWriteCmd::Open {
                                pid,
                                name: name.clone(),
                                declared_size,
                            })
                            .await
                            .is_err()
                        {
                            drop(write_txs_opt.take());
                            let mut err_msg = "建立檔案失敗".to_string();
                            if let Some(handles) = writer_handles_opt.take() {
                                for h in handles {
                                    if let Ok(Err(e)) = h.join() {
                                        err_msg = e;
                                        break;
                                    }
                                }
                            }
                            self.update_transfer_status(transfer_id, TransferStatus::Failed, Some(err_msg));
                            break;
                        }
                    }
                }

                let chunk_offset = chunk.offset.unwrap_or(-1);
                let Some((received_bytes, max_size)) = open_files_state.get_mut(&pid) else {
                    continue;
                };

                if !body.is_empty() {
                    if chunk_offset != *received_bytes as i64 {
                        self.update_transfer_status(transfer_id, TransferStatus::Failed, Some("檔案區塊位移不一致（可能為重複或亂序封包）".into()));
                        break;
                    }
                    let next_bytes = received_bytes.saturating_add(body.len() as u64);
                    if next_bytes > *max_size {
                        self.update_transfer_status(transfer_id, TransferStatus::Failed, Some("接收資料量超過宣稱檔案大小".into()));
                        break;
                    }
                    let body_len = body.len() as u64;
                    if let Some(txs) = write_txs_opt.as_ref() {
                        if txs[worker_idx].send(IncomingWriteCmd::Write { pid, data: body }).await.is_err() {
                            drop(write_txs_opt.take());
                            let mut err_msg = "寫入失敗".to_string();
                            if let Some(handles) = writer_handles_opt.take() {
                                for h in handles {
                                    if let Ok(Err(e)) = h.join() {
                                        err_msg = e;
                                        break;
                                    }
                                }
                            }
                            self.update_transfer_status(transfer_id, TransferStatus::Failed, Some(err_msg));
                            break;
                        }
                    }
                    *received_bytes = next_bytes;
                    recv_total += body_len;
                    if let Some(speed) = tracker.record(body_len) {
                        let rem = total_bytes.saturating_sub(recv_total);
                        let eta = if speed > 1.0 { (rem as f64 / speed).ceil() as u64 } else { 0 };
                        self.update_transfer_progress(transfer_id, files_done, &name, recv_total, speed, eta);
                        last_file_ui_emit = Instant::now();
                    }
                }

                if (flags & 1) != 0 {
                    if let Some((received_bytes, max_size)) = open_files_state.remove(&pid) {
                        if received_bytes != max_size {
                            self.update_transfer_status(transfer_id, TransferStatus::Failed, Some("檔案接收不完整（實際大小與宣稱不符）".into()));
                            break;
                        }
                        if let Some(txs) = write_txs_opt.as_ref() {
                            if txs[worker_idx].send(IncomingWriteCmd::Close { pid }).await.is_err() {
                                drop(write_txs_opt.take());
                                let mut err_msg = "寫入緩衝失敗".to_string();
                                if let Some(handles) = writer_handles_opt.take() {
                                    for h in handles {
                                        if let Ok(Err(e)) = h.join() {
                                            err_msg = e;
                                            break;
                                        }
                                    }
                                }
                                self.update_transfer_status(transfer_id, TransferStatus::Failed, Some(err_msg));
                                break;
                            }
                        }
                    }
                    files_done += 1;
                    if files_done >= expected_files || last_file_ui_emit.elapsed() >= Duration::from_millis(200) {
                        self.update_transfer_progress(transfer_id, files_done, &name, recv_total, tracker.smoothed_bps, 0);
                        last_file_ui_emit = Instant::now();
                    }
                    if files_done >= expected_files && expected_files > 0 {
                        drop(write_txs_opt.take());
                        if let Some(handles) = writer_handles_opt.take() {
                            let join_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                                for h in handles {
                                    match h.join() {
                                        Ok(Ok(())) => {}
                                        Ok(Err(e)) => return Err(e),
                                        Err(_) => return Err("寫入執行緒異常終止".into()),
                                    }
                                }
                                Ok(())
                            })
                            .await;
                            match join_res {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => {
                                    self.update_transfer_status(transfer_id, TransferStatus::Failed, Some(e));
                                    break;
                                }
                                Err(e) => {
                                    self.update_transfer_status(transfer_id, TransferStatus::Failed, Some(format!("寫入工作異常: {e}")));
                                    break;
                                }
                            }
                        }
                        self.update_transfer_status(transfer_id, TransferStatus::Completed, None);
                        // Wait briefly for peer's DISCONNECTION frame and ack cleanly
                        let _ = tokio::time::timeout(Duration::from_millis(1500), async {
                            while let Some(Ok(raw)) = frame_rx.recv().await {
                                if let Ok(plain) = session.decrypt_frame(&raw) {
                                    if let Ok(f) = OfflineFrame::decode(plain.as_slice()) {
                                        if f.v1.as_ref().and_then(|v| v.r#type) == Some(offline_type::DISCONNECTION) {
                                            let ack = OfflineFrame {
                                                version: Some(1),
                                                v1: Some(OfflineV1Frame {
                                                    r#type: Some(offline_type::DISCONNECTION),
                                                    disconnection: Some(DisconnectionFrame {
                                                        request_safe_to_disconnect: Some(false),
                                                        ack_safe_to_disconnect: Some(true),
                                                    }),
                                                    ..Default::default()
                                                }),
                                            };
                                            let _ = send_encrypted_offline(&mut tcp_write, &mut session, &ack).await;
                                            break;
                                        }
                                    }
                                }
                            }
                        })
                        .await;
                        break;
                    }
                }
            }
        }

        drop(write_txs_opt.take());
        if let Some(handles) = writer_handles_opt.take() {
            let _ = tokio::task::spawn_blocking(move || {
                for h in handles {
                    let _ = h.join();
                }
            })
            .await;
        }

        if let Some(tid) = &transfer_id_opt {
            self.cancel_flags.lock().unwrap().remove(tid);
        }
    }

    fn update_transfer_status(&self, id: &str, status: TransferStatus, error: Option<String>) {
        {
            let mut g = self.transfers.lock().unwrap();
            if let Some(t) = g.iter_mut().find(|t| t.transfer_id == id) {
                t.status = status;
                t.error_message = error;
                if t.status == TransferStatus::Completed {
                    t.bytes_transferred = t.total_bytes;
                    t.eta_seconds = 0;
                }
            }
        }
        self.emit_snapshot();
    }

    fn update_transfer_progress(
        &self,
        id: &str,
        files_done: usize,
        current_file: &str,
        bytes_transferred: u64,
        speed_bps: f64,
        eta_seconds: u64,
    ) {
        {
            let mut g = self.transfers.lock().unwrap();
            if let Some(t) = g.iter_mut().find(|t| t.transfer_id == id) {
                t.files_done = files_done;
                t.current_file = current_file.to_string();
                t.bytes_transferred = bytes_transferred;
                t.speed_bps = speed_bps;
                t.eta_seconds = eta_seconds;
            }
        }
        self.emit_snapshot();
    }
}

fn is_private_lan_ip(ip: &str) -> bool {
    ip.starts_with("192.168.") || ip.starts_with("10.") || ip.starts_with("172.")
}

fn extract_name_from_endpoint_info(ei: &[u8]) -> Option<String> {
    if ei.len() <= 18 {
        return None;
    }
    let nlen = ei[17] as usize;
    if nlen == 0 || 18 + nlen > ei.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&ei[18..18 + nlen]).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);

fn debug_log(msg: &str) {
    if !DEBUG_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(base) = dirs::data_local_dir() {
        let p = base.join("QuickShareClone").join("debug.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            use std::io::Write;
            let _ = writeln!(f, "[{}] {}", now_unix(), msg);
        }
    }
}

async fn send_encrypted_offline<W: AsyncWrite + Unpin>(
    stream: &mut W,
    session: &mut D2DSession,
    frame: &OfflineFrame,
) -> Result<(), String> {
    let framed = session.encrypt_framed(frame.encode_to_vec())?;
    stream
        .write_all(&framed)
        .await
        .map_err(|e| format!("send offline frame: {e}"))
}

async fn recv_encrypted_offline(
    stream: &mut TcpStream,
    session: &mut D2DSession,
) -> Result<OfflineFrame, String> {
    let mut raw = read_frame(stream)
        .await
        .map_err(|e| format!("read offline frame: {e}"))?;
    let plain = session.decrypt_frame_in_place(&mut raw)?;
    OfflineFrame::decode(plain).map_err(|e| format!("decode offline frame: {e}"))
}

async fn send_sharing_bytes<W: AsyncWrite + Unpin>(
    stream: &mut W,
    session: &mut D2DSession,
    sharing: &SharingFrame,
) -> Result<(), String> {
    let bytes = sharing.encode_to_vec();
    let pid: i64 = rand::thread_rng().gen_range(100_000..i64::MAX);
    let data_frame = OfflineFrame {
        version: Some(1),
        v1: Some(OfflineV1Frame {
            r#type: Some(offline_type::PAYLOAD_TRANSFER),
            payload_transfer: Some(PayloadTransferFrame {
                packet_type: Some(1),
                payload_header: Some(PayloadHeader {
                    id: Some(pid),
                    r#type: Some(1), // BYTES
                    total_size: Some(bytes.len() as i64),
                    is_sensitive: Some(false),
                    file_name: None,
                    parent_folder: None,
                }),
                payload_chunk: Some(PayloadChunk {
                    offset: Some(0),
                    flags: Some(0),
                    body: Some(bytes.clone()),
                }),
                control_message: None,
            }),
            ..Default::default()
        }),
    };
    send_encrypted_offline(stream, session, &data_frame).await?;

    let end_frame = OfflineFrame {
        version: Some(1),
        v1: Some(OfflineV1Frame {
            r#type: Some(offline_type::PAYLOAD_TRANSFER),
            payload_transfer: Some(PayloadTransferFrame {
                packet_type: Some(1),
                payload_header: Some(PayloadHeader {
                    id: Some(pid),
                    r#type: Some(1),
                    total_size: Some(bytes.len() as i64),
                    is_sensitive: Some(false),
                    file_name: None,
                    parent_folder: None,
                }),
                payload_chunk: Some(PayloadChunk {
                    offset: Some(bytes.len() as i64),
                    flags: Some(1), // LAST_CHUNK
                    body: Some(vec![]),
                }),
                control_message: None,
            }),
            ..Default::default()
        }),
    };
    send_encrypted_offline(stream, session, &end_frame).await
}

async fn recv_sharing_frame(
    stream: &mut TcpStream,
    session: &mut D2DSession,
) -> Result<SharingFrame, String> {
    let mut acc = Vec::new();
    loop {
        let frame = recv_encrypted_offline(stream, session).await?;
        let Some(v1) = frame.v1 else { continue };
        debug_log(&format!("recv_sharing_frame: offline v1 type={:?}", v1.r#type));
        if v1.r#type == Some(offline_type::KEEP_ALIVE) {
            let is_ack = v1.keep_alive.as_ref().and_then(|k| k.ack).unwrap_or(false);
            if !is_ack {
                let ka = OfflineFrame {
                    version: Some(1),
                    v1: Some(OfflineV1Frame {
                        r#type: Some(offline_type::KEEP_ALIVE),
                        keep_alive: Some(KeepAliveFrame {
                            ack: Some(true),
                            seq_num: None,
                        }),
                        ..Default::default()
                    }),
                };
                let _ = send_encrypted_offline(stream, session, &ka).await;
            }
            continue;
        }
        if v1.r#type == Some(offline_type::DISCONNECTION) {
            return Err("對方已中斷連線（請確認手機端已開啟「快速分享」接收）".into());
        }
        if let Some(pt) = v1.payload_transfer {
            debug_log(&format!(
                "recv_sharing_frame: pt packet_type={:?} hdr_id={:?} hdr_type={:?} chunk_flags={:?} chunk_len={:?}",
                pt.packet_type,
                pt.payload_header.as_ref().and_then(|h| h.id),
                pt.payload_header.as_ref().and_then(|h| h.r#type),
                pt.payload_chunk.as_ref().and_then(|c| c.flags),
                pt.payload_chunk.as_ref().and_then(|c| c.body.as_ref().map(|b| b.len()))
            ));
            if let Some(chunk) = pt.payload_chunk {
                if let Some(body) = chunk.body {
                    acc.extend_from_slice(&body);
                }
                if (chunk.flags.unwrap_or(0) & 1) != 0 {
                    return SharingFrame::decode(acc.as_slice())
                        .map_err(|e| format!("decode SharingFrame: {e}"));
                }
            }
        }
    }
}

fn guess_mime_type(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".mov") {
        "video/quicktime"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".txt") {
        "text/plain"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else {
        "application/octet-stream"
    }
}

fn guess_file_type(name: &str) -> i32 {
    let lower = name.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png") || lower.ends_with(".webp") {
        1
    } else if lower.ends_with(".mp4") || lower.ends_with(".mov") || lower.ends_with(".mkv") {
        2
    } else if lower.ends_with(".apk") {
        3
    } else if lower.ends_with(".mp3") || lower.ends_with(".wav") || lower.ends_with(".flac") {
        4
    } else {
        5
    }
}

fn collect_files(paths: &[String]) -> Result<Vec<(PathBuf, String, u64)>, String> {
    let mut out = Vec::new();
    for raw in paths {
        let p = PathBuf::from(raw);
        if !p.exists() {
            return Err(format!("路徑不存在: {}", raw));
        }
        if p.is_file() {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            out.push((p, name, size));
        } else if p.is_dir() {
            let base_parent = p.parent().unwrap_or(&p);
            for entry in WalkDir::new(&p).into_iter().filter_map(|e| e.ok()) {
                if entry.file_type().is_file() {
                    let full = entry.path().to_path_buf();
                    let rel = full
                        .strip_prefix(base_parent)
                        .unwrap_or(&full)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((full, rel, size));
                }
            }
        }
    }
    Ok(out)
}

fn open_unique_file_sync(root: &Path, rel_path: &str) -> Result<std::fs::File, String> {
    let mut clean = PathBuf::new();
    for comp in Path::new(rel_path).components() {
        if let Component::Normal(s) = comp {
            clean.push(s);
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push("received_file");
    }
    let candidate = root.join(&clean);
    if let Some(parent) = candidate.parent() {
        if parent != root {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&candidate)
    {
        Ok(f) => return Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("建立檔案失敗: {e}")),
    }

    let stem = candidate
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = candidate
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    let parent = candidate.parent().unwrap_or(root);
    for i in 1..10000 {
        let next = parent.join(format!("{} ({}){}", stem, i, ext));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&next)
        {
            Ok(f) => return Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("建立檔案失敗: {e}")),
        }
    }
    Err("無法建立唯一檔名".into())
}
