use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use x25519_dalek::{EphemeralSecret, PublicKey};

pub const CHUNK_SIZE: usize = 64 * 1024;
const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub rel_path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    Hello {
        device_id: String,
        device_name: String,
        device_type: String,
        eph_pub_hex: String,
        identity_pub_hex: String,
    },
    HelloAck {
        device_id: String,
        device_name: String,
        eph_pub_hex: String,
        identity_pub_hex: String,
        allowed: bool,
        reason: Option<String>,
    },
    TransferOffer {
        transfer_id: String,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
    TransferResponse {
        accepted: bool,
    },
    FileStart {
        rel_path: String,
        size: u64,
    },
    FileEnd,
    TransferComplete,
    TransferCancelled,
}

pub struct SessionCrypto {
    cipher: ChaCha20Poly1305,
    send_seq: u64,
    recv_seq: u64,
    pub pin_code: String,
}

impl SessionCrypto {
    pub fn derive(my_secret: EphemeralSecret, peer_pub_bytes: [u8; 32], is_initiator: bool) -> Self {
        let peer_pub = PublicKey::from(peer_pub_bytes);
        let shared = my_secret.diffie_hellman(&peer_pub);

        let mut hasher = Sha256::new();
        hasher.update(b"QuickShareClone-SessionKey-v1");
        hasher.update(shared.as_bytes());
        let key_bytes = hasher.finalize();

        let mut pin_hasher = Sha256::new();
        pin_hasher.update(b"QuickShareClone-PIN-v1");
        pin_hasher.update(shared.as_bytes());
        let pin_digest = pin_hasher.finalize();
        let pin_num = u16::from_be_bytes([pin_digest[0], pin_digest[1]]) % 10000;
        let pin_code = format!("{:04}", pin_num);

        let _ = is_initiator;
        let cipher = ChaCha20Poly1305::new_from_slice(&key_bytes).expect("32-byte key");
        Self {
            cipher,
            send_seq: 0,
            recv_seq: 0,
            pin_code,
        }
    }

    fn make_nonce(direction: u8, seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[0] = direction;
        n[4..12].copy_from_slice(&seq.to_le_bytes());
        n
    }

    pub fn encrypt_send(&mut self, is_initiator: bool, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let dir = if is_initiator { 1 } else { 2 };
        let nonce_bytes = Self::make_nonce(dir, self.send_seq);
        self.send_seq += 1;
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| format!("encrypt error: {e}"))
    }

    pub fn decrypt_recv(&mut self, is_initiator: bool, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let dir = if is_initiator { 2 } else { 1 };
        let nonce_bytes = Self::make_nonce(dir, self.recv_seq);
        self.recv_seq += 1;
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| format!("decrypt error: {e}"))
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Frame exceeds max size",
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

pub async fn write_json_plain<W: AsyncWrite + Unpin>(writer: &mut W, msg: &ControlMessage) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    write_frame(writer, &bytes).await
}

pub async fn read_json_plain<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<ControlMessage> {
    let bytes = read_frame(reader).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub async fn write_encrypted_json<W: AsyncWrite + Unpin>(
    writer: &mut W,
    crypto: &mut SessionCrypto,
    is_initiator: bool,
    msg: &ControlMessage,
) -> std::io::Result<()> {
    let plain = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let enc = crypto
        .encrypt_send(is_initiator, &plain)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    write_frame(writer, &enc).await
}

pub async fn read_encrypted_json<R: AsyncRead + Unpin>(
    reader: &mut R,
    crypto: &mut SessionCrypto,
    is_initiator: bool,
) -> std::io::Result<ControlMessage> {
    let enc = read_frame(reader).await?;
    let plain = crypto
        .decrypt_recv(is_initiator, &enc)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    serde_json::from_slice(&plain)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
