pub mod arp;
pub mod ble;
pub mod config;
pub mod discovery;
pub mod engine;
pub mod proto;
pub mod ukey2;

use config::{AppConfig, VisibilityMode};
use engine::Engine;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};

static ENGINE: OnceLock<Mutex<Option<Arc<Engine>>>> = OnceLock::new();

fn engine_slot() -> &'static Mutex<Option<Arc<Engine>>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_string()) }
}

fn with_engine<R>(f: impl FnOnce(&Arc<Engine>) -> R) -> Option<R> {
    let guard = engine_slot().lock().unwrap();
    guard.as_ref().map(f)
}

#[no_mangle]
pub extern "C" fn qs_init(callback: Option<extern "C" fn(*const c_char)>) -> bool {
    let mut guard = engine_slot().lock().unwrap();
    if guard.is_some() {
        return true;
    }
    let cb: Option<Box<dyn Fn(String) + Send + Sync>> = callback.map(|func| {
        Box::new(move |json: String| {
            if let Ok(cstr) = CString::new(json) {
                func(cstr.as_ptr());
            }
        }) as Box<dyn Fn(String) + Send + Sync>
    });

    match Engine::start(AppConfig::default_path(), cb) {
        Ok(eng) => {
            *guard = Some(eng);
            true
        }
        Err(_) => false,
    }
}

#[no_mangle]
pub extern "C" fn qs_shutdown() {
    let mut guard = engine_slot().lock().unwrap();
    *guard = None;
}

#[no_mangle]
pub extern "C" fn qs_get_state_json() -> *mut c_char {
    let json = with_engine(|e| e.snapshot_json()).unwrap_or_else(|| "{}".to_string());
    CString::new(json)
        .map(|c| c.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn qs_free_string(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            let _ = CString::from_raw(s);
        }
    }
}

#[no_mangle]
pub extern "C" fn qs_set_visibility(mode: u8) -> bool {
    let Some(vis) = VisibilityMode::from_u8(mode) else {
        return false;
    };
    with_engine(|e| e.set_visibility(vis)).is_some()
}

#[no_mangle]
pub extern "C" fn qs_set_device_name(name: *const c_char) -> bool {
    let Some(s) = cstr_to_string(name) else {
        return false;
    };
    with_engine(|e| e.set_device_name(s)).is_some()
}

#[no_mangle]
pub extern "C" fn qs_set_save_dir(path: *const c_char) -> bool {
    let Some(s) = cstr_to_string(path) else {
        return false;
    };
    with_engine(|e| e.set_save_dir(s)).is_some()
}

#[no_mangle]
pub extern "C" fn qs_set_debug_logging(enabled: bool) -> bool {
    with_engine(|e| e.set_debug_logging(enabled)).is_some()
}

#[no_mangle]
pub extern "C" fn qs_set_auto_accept_paired(enabled: bool) -> bool {
    with_engine(|e| e.set_auto_accept_paired(enabled)).is_some()
}

#[no_mangle]
pub extern "C" fn qs_remove_paired_device(device_id: *const c_char) -> bool {
    let Some(id) = cstr_to_string(device_id) else {
        return false;
    };
    with_engine(|e| e.remove_paired_device(&id)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn qs_send_files(target_device_id: *const c_char, paths_json: *const c_char) -> bool {
    let (Some(target), Some(json)) = (cstr_to_string(target_device_id), cstr_to_string(paths_json)) else {
        return false;
    };
    let Ok(paths) = serde_json::from_str::<Vec<String>>(&json) else {
        return false;
    };
    with_engine(|e| e.send_files(target, paths).is_ok()).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn qs_accept_transfer(transfer_id: *const c_char, pair_device: bool) -> bool {
    let Some(id) = cstr_to_string(transfer_id) else {
        return false;
    };
    with_engine(|e| e.accept_transfer(&id, pair_device)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn qs_decline_transfer(transfer_id: *const c_char) -> bool {
    let Some(id) = cstr_to_string(transfer_id) else {
        return false;
    };
    with_engine(|e| e.decline_transfer(&id)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn qs_cancel_transfer(transfer_id: *const c_char) -> bool {
    let Some(id) = cstr_to_string(transfer_id) else {
        return false;
    };
    with_engine(|e| e.cancel_transfer(&id)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn qs_dismiss_transfer(transfer_id: *const c_char) -> bool {
    let Some(id) = cstr_to_string(transfer_id) else {
        return false;
    };
    with_engine(|e| e.dismiss_transfer(&id)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineSnapshot, TransferStatus};
    use std::time::Duration;
    use uuid::Uuid;

    #[test]
    fn end_to_end_encrypted_transfer_and_pairing() {
        let dir = std::env::temp_dir().join(format!("qs_e2e_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg1_path = dir.join("sender.json");
        let cfg2_path = dir.join("receiver.json");
        let recv_dir = dir.join("received");
        std::fs::create_dir_all(&recv_dir).unwrap();

        let src_file = dir.join("hello.bin");
        let payload = vec![0xABu8; 256 * 1024];
        std::fs::write(&src_file, &payload).unwrap();

        let sender = Engine::start(cfg1_path, None).unwrap();
        let receiver = Engine::start(cfg2_path, None).unwrap();
        receiver.set_save_dir(recv_dir.to_string_lossy().to_string());
        receiver.set_visibility(VisibilityMode::Everyone);

        // Wait briefly for mDNS discovery on localhost
        let mut target_id = None;
        let recv_snap: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
        let recv_ep_id = discovery::endpoint_id_from_device_id(&recv_snap.device_id);
        for _ in 0..30 {
            let snap: EngineSnapshot = serde_json::from_str(&sender.snapshot_json()).unwrap();
            if let Some(d) = snap.nearby_devices.iter().find(|d| d.id == recv_ep_id) {
                target_id = Some(d.id.clone());
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if let Some(tid) = target_id {
            sender
                .send_files(tid, vec![src_file.to_string_lossy().to_string()])
                .unwrap();

            // Wait for receiver pending approval
            let mut transfer_id = None;
            for _ in 0..30 {
                let rs: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
                if let Some(t) = rs.transfers.iter().find(|t| t.status == TransferStatus::WaitingForPinAcceptance) {
                    transfer_id = Some(t.transfer_id.clone());
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let tid = transfer_id.expect("receiver should receive offer");
            assert!(receiver.accept_transfer(&tid, true));

            // Wait for completion
            let mut completed = false;
            for _ in 0..40 {
                let rs: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
                if rs.transfers.iter().any(|t| t.status == TransferStatus::Completed) {
                    completed = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(completed);
            let received_data = std::fs::read(recv_dir.join("hello.bin")).unwrap();
            assert_eq!(received_data, payload);

            // Verify device was paired
            let rs: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
            assert_eq!(rs.paired_devices.len(), 1);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn end_to_end_multi_file_pipelined_transfer() {
        let dir = std::env::temp_dir().join(format!("qs_multi_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg1_path = dir.join("sender.json");
        let cfg2_path = dir.join("receiver.json");
        let recv_dir = dir.join("received");
        std::fs::create_dir_all(&recv_dir).unwrap();

        let files_spec: Vec<(&str, Vec<u8>)> = vec![
            ("empty.txt", Vec::new()),
            ("small.bin", vec![0x11u8; 4096]),
            ("large.bin", vec![0x7Eu8; 1_200_000]),
            ("tail.txt", b"quickshare_pipelined_ok".to_vec()),
        ];

        let mut src_paths = Vec::new();
        for (name, data) in &files_spec {
            let p = dir.join(name);
            std::fs::write(&p, data).unwrap();
            src_paths.push(p.to_string_lossy().to_string());
        }

        let sender = Engine::start(cfg1_path, None).unwrap();
        let receiver = Engine::start(cfg2_path, None).unwrap();
        receiver.set_save_dir(recv_dir.to_string_lossy().to_string());
        receiver.set_visibility(VisibilityMode::Everyone);

        let mut target_id = None;
        let recv_snap: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
        let recv_ep_id = discovery::endpoint_id_from_device_id(&recv_snap.device_id);
        for _ in 0..30 {
            let snap: EngineSnapshot = serde_json::from_str(&sender.snapshot_json()).unwrap();
            if let Some(d) = snap.nearby_devices.iter().find(|d| d.id == recv_ep_id) {
                target_id = Some(d.id.clone());
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if let Some(tid) = target_id {
            sender.send_files(tid, src_paths).unwrap();

            let mut transfer_id = None;
            for _ in 0..30 {
                let rs: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
                if let Some(t) = rs.transfers.iter().find(|t| t.status == TransferStatus::WaitingForPinAcceptance) {
                    transfer_id = Some(t.transfer_id.clone());
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let tid = transfer_id.expect("receiver should receive multi-file offer");
            assert!(receiver.accept_transfer(&tid, false));

            let mut completed = false;
            for _ in 0..60 {
                let rs: EngineSnapshot = serde_json::from_str(&receiver.snapshot_json()).unwrap();
                if rs.transfers.iter().any(|t| t.status == TransferStatus::Completed) {
                    completed = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(completed, "multi-file transfer should complete");

            for (name, expected) in &files_spec {
                let actual = std::fs::read(recv_dir.join(name)).unwrap();
                assert_eq!(&actual, expected, "content mismatch for {name}");
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
