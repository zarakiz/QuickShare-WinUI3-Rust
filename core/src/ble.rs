use std::sync::Mutex;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisement, BluetoothLEAdvertisementDataSection,
    BluetoothLEAdvertisementPublisher, BluetoothLEAdvertisementPublisherStatus,
};
use windows::Storage::Streams::DataWriter;

pub struct BleAdvertiser {
    publisher: Mutex<Option<BluetoothLEAdvertisementPublisher>>,
}

impl BleAdvertiser {
    pub fn new() -> Self {
        Self {
            publisher: Mutex::new(None),
        }
    }

    pub fn set_active(&self, active: bool) {
        let mut guard = self.publisher.lock().unwrap();
        if !active {
            if let Some(pub_inst) = guard.take() {
                let _ = pub_inst.Stop();
            }
            return;
        }
        if guard.is_some() {
            return;
        }

        // Best-effort Windows BLE 0xFEF3 Fast Initiation / Nearby Share advertisement
        if let Ok(pub_inst) = Self::create_publisher() {
            if pub_inst.Start().is_ok() {
                *guard = Some(pub_inst);
            }
        }
    }

    pub fn ensure_active(&self) {
        let mut guard = self.publisher.lock().unwrap();
        let needs_restart = match guard.as_ref() {
            Some(pub_inst) => match pub_inst.Status() {
                Ok(
                    BluetoothLEAdvertisementPublisherStatus::Started
                    | BluetoothLEAdvertisementPublisherStatus::Waiting,
                ) => false,
                _ => true,
            },
            None => true,
        };
        if !needs_restart {
            return;
        }
        if let Some(old) = guard.take() {
            let _ = old.Stop();
        }
        if let Ok(pub_inst) = Self::create_publisher() {
            if pub_inst.Start().is_ok() {
                *guard = Some(pub_inst);
            }
        }
    }

    fn create_publisher() -> windows::core::Result<BluetoothLEAdvertisementPublisher> {
        let adv = BluetoothLEAdvertisement::new()?;
        let writer = DataWriter::new()?;

        // 16-bit Service UUID 0xFEF3 (little-endian: 0xF3, 0xFE) + Nearby Fast Initiation payload
        // Version=0, Type=0 (Notify), metadata bytes
        let payload: [u8; 10] = [
            0xF3, 0xFE, // UUID 0xFEF3
            0xFC, 0x12, // Nearby Fast Initiation header
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        writer.WriteBytes(&payload)?;
        let buffer = writer.DetachBuffer()?;

        let section = BluetoothLEAdvertisementDataSection::Create(0x16, &buffer)?;
        adv.DataSections()?.Append(&section)?;
        BluetoothLEAdvertisementPublisher::Create(&adv)
    }
}

impl Drop for BleAdvertiser {
    fn drop(&mut self) {
        self.set_active(false);
    }
}
