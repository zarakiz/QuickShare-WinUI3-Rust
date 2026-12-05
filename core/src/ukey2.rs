use crate::proto::{
    ukey2_type, CipherCommitment, DeviceToDeviceMessage, EcP256PublicKey, GcmMetadata,
    GenericPublicKey, HeaderAndBody, SecureHeader, SecureMessage, Ukey2ClientFinished,
    Ukey2ClientInit, Ukey2Message, Ukey2ServerInit,
};
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::{
    ecdh::EphemeralSecret,
    elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint},
    EncodedPoint, PublicKey,
};
use prost::encoding::{decode_key, decode_varint, skip_field, DecodeContext, WireType};
use prost::Message;
use rand::RngCore;
use sha2::{Digest, Sha256, Sha512};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
type HmacSha256 = Hmac<Sha256>;

const NEXT_PROTOCOL: &str = "AES_256_CBC-HMAC_SHA256";
const P256_SHA512_CIPHER: i32 = 100;
const MAX_FRAME_SIZE: usize = 32 * 1024 * 1024;

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
    let len = payload.len() as u32;
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(payload);
    writer.write_all(&buf).await?;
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

fn to_signed_be_bytes(coord: &[u8]) -> Vec<u8> {
    if !coord.is_empty() && (coord[0] & 0x80) != 0 {
        let mut out = Vec::with_capacity(coord.len() + 1);
        out.push(0x00);
        out.extend_from_slice(coord);
        out
    } else {
        coord.to_vec()
    }
}

fn from_signed_be_bytes(bytes: &[u8]) -> Result<[u8; 32], String> {
    let stripped = if bytes.len() > 32 && bytes[0] == 0x00 {
        &bytes[bytes.len() - 32..]
    } else {
        bytes
    };
    if stripped.len() > 32 {
        return Err("Invalid P-256 coordinate length".into());
    }
    let mut out = [0u8; 32];
    let offset = 32 - stripped.len();
    out[offset..].copy_from_slice(stripped);
    Ok(out)
}

fn encode_generic_p256(pub_key: &PublicKey) -> Vec<u8> {
    let pt = pub_key.to_encoded_point(false);
    let x = to_signed_be_bytes(pt.x().expect("x"));
    let y = to_signed_be_bytes(pt.y().expect("y"));
    GenericPublicKey {
        r#type: Some(1), // EC_P256
        ec_p256_public_key: Some(EcP256PublicKey {
            x: Some(x),
            y: Some(y),
        }),
    }
    .encode_to_vec()
}

fn decode_generic_p256(bytes: &[u8]) -> Result<PublicKey, String> {
    let gpk = GenericPublicKey::decode(bytes).map_err(|e| format!("GenericPublicKey decode: {e}"))?;
    let ec = gpk.ec_p256_public_key.ok_or("Missing ec_p256_public_key")?;
    let x = from_signed_be_bytes(&ec.x.ok_or("Missing x")?)?;
    let y = from_signed_be_bytes(&ec.y.ok_or("Missing y")?)?;
    let pt = EncodedPoint::from_affine_coordinates(&x.into(), &y.into(), false);
    Option::from(PublicKey::from_encoded_point(&pt)).ok_or_else(|| "Invalid P-256 point".into())
}

pub struct D2DSession {
    send_enc_key: [u8; 32],
    send_hmac: HmacSha256,
    recv_enc_key: [u8; 32],
    recv_hmac: HmacSha256,
    send_seq: i32,
    recv_seq: i32,
    pub pin_code: String,
}

impl D2DSession {
    pub async fn handshake_initiator<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
    ) -> Result<Self, String> {
        let my_secret = EphemeralSecret::random(&mut rand::thread_rng());
        let my_pub = PublicKey::from(&my_secret);
        let my_gpk = encode_generic_p256(&my_pub);

        let client_finish = Ukey2ClientFinished {
            public_key: Some(my_gpk),
        };
        let client_finish_raw = Ukey2Message {
            message_type: Some(ukey2_type::CLIENT_FINISH),
            message_data: Some(client_finish.encode_to_vec()),
        }
        .encode_to_vec();

        let commitment = Sha512::digest(&client_finish_raw).to_vec();
        let mut random = vec![0u8; 32];
        rand::thread_rng().fill_bytes(&mut random);

        let client_init = Ukey2ClientInit {
            version: Some(1),
            random: Some(random),
            cipher_commitments: vec![CipherCommitment {
                handshake_cipher: Some(P256_SHA512_CIPHER),
                commitment: Some(commitment),
            }],
            next_protocol: Some(NEXT_PROTOCOL.to_string()),
        };
        let client_init_raw = Ukey2Message {
            message_type: Some(ukey2_type::CLIENT_INIT),
            message_data: Some(client_init.encode_to_vec()),
        }
        .encode_to_vec();

        write_frame(stream, &client_init_raw)
            .await
            .map_err(|e| format!("send client_init: {e}"))?;

        let server_init_raw = read_frame(stream)
            .await
            .map_err(|e| format!("read server_init: {e}"))?;
        let server_msg = Ukey2Message::decode(server_init_raw.as_slice())
            .map_err(|e| format!("decode server_init msg: {e}"))?;
        if server_msg.message_type != Some(ukey2_type::SERVER_INIT) {
            return Err("Expected SERVER_INIT".into());
        }
        let server_init = Ukey2ServerInit::decode(
            server_msg.message_data.unwrap_or_default().as_slice(),
        )
        .map_err(|e| format!("decode server_init: {e}"))?;
        let peer_pub = decode_generic_p256(&server_init.public_key.unwrap_or_default())?;

        write_frame(stream, &client_finish_raw)
            .await
            .map_err(|e| format!("send client_finish: {e}"))?;

        Ok(Self::derive_keys(
            my_secret,
            peer_pub,
            &client_init_raw,
            &server_init_raw,
            true,
        ))
    }

    pub async fn handshake_responder<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
    ) -> Result<Self, String> {
        let client_init_raw = read_frame(stream)
            .await
            .map_err(|e| format!("read client_init: {e}"))?;
        let client_msg = Ukey2Message::decode(client_init_raw.as_slice())
            .map_err(|e| format!("decode client_init msg: {e}"))?;
        if client_msg.message_type != Some(ukey2_type::CLIENT_INIT) {
            return Err("Expected CLIENT_INIT".into());
        }
        let client_init = Ukey2ClientInit::decode(
            client_msg.message_data.unwrap_or_default().as_slice(),
        )
        .map_err(|e| format!("decode client_init: {e}"))?;

        let commitment = client_init
            .cipher_commitments
            .into_iter()
            .find(|c| c.handshake_cipher == Some(P256_SHA512_CIPHER))
            .and_then(|c| c.commitment)
            .ok_or("No P256_SHA512 commitment")?;

        let my_secret = EphemeralSecret::random(&mut rand::thread_rng());
        let my_pub = PublicKey::from(&my_secret);
        let my_gpk = encode_generic_p256(&my_pub);

        let mut random = vec![0u8; 32];
        rand::thread_rng().fill_bytes(&mut random);
        let server_init = Ukey2ServerInit {
            version: Some(1),
            random: Some(random),
            handshake_cipher: Some(P256_SHA512_CIPHER),
            public_key: Some(my_gpk),
        };
        let server_init_raw = Ukey2Message {
            message_type: Some(ukey2_type::SERVER_INIT),
            message_data: Some(server_init.encode_to_vec()),
        }
        .encode_to_vec();

        write_frame(stream, &server_init_raw)
            .await
            .map_err(|e| format!("send server_init: {e}"))?;

        let client_finish_raw = read_frame(stream)
            .await
            .map_err(|e| format!("read client_finish: {e}"))?;
        let actual_hash = Sha512::digest(&client_finish_raw).to_vec();
        if actual_hash != commitment {
            return Err("UKEY2 commitment mismatch".into());
        }

        let finish_msg = Ukey2Message::decode(client_finish_raw.as_slice())
            .map_err(|e| format!("decode client_finish msg: {e}"))?;
        let client_finish = Ukey2ClientFinished::decode(
            finish_msg.message_data.unwrap_or_default().as_slice(),
        )
        .map_err(|e| format!("decode client_finish: {e}"))?;
        let peer_pub = decode_generic_p256(&client_finish.public_key.unwrap_or_default())?;

        Ok(Self::derive_keys(
            my_secret,
            peer_pub,
            &client_init_raw,
            &server_init_raw,
            false,
        ))
    }

    fn derive_keys(
        my_secret: EphemeralSecret,
        peer_pub: PublicKey,
        client_init_raw: &[u8],
        server_init_raw: &[u8],
        is_initiator: bool,
    ) -> Self {
        let shared = my_secret.diffie_hellman(&peer_pub);
        let ikm_hash = Sha256::digest(shared.raw_secret_bytes());
        let ikm = ikm_hash.as_slice();

        let mut ukey_info = Vec::with_capacity(client_init_raw.len() + server_init_raw.len());
        ukey_info.extend_from_slice(client_init_raw);
        ukey_info.extend_from_slice(server_init_raw);

        let hk_auth = Hkdf::<Sha256>::new(Some(b"UKEY2 v1 auth"), ikm);
        let mut auth_str = [0u8; 32];
        let _ = hk_auth.expand(&ukey_info, &mut auth_str);

        // Nearby Share 4-digit PIN from 32-byte auth_string (ToFourDigitString)
        let pin_code = to_four_digit_string(&auth_str);

        let hk_next = Hkdf::<Sha256>::new(Some(b"UKEY2 v1 next"), ikm);
        let mut next_secret = [0u8; 32];
        let _ = hk_next.expand(&ukey_info, &mut next_secret);

        let d2d_salt = Sha256::digest(b"D2D");
        let hk_d2d = Hkdf::<Sha256>::new(Some(&d2d_salt), &next_secret);
        let mut client_key = [0u8; 32];
        let mut server_key = [0u8; 32];
        let _ = hk_d2d.expand(b"client", &mut client_key);
        let _ = hk_d2d.expand(b"server", &mut server_key);

        let sm_salt = Sha256::digest(b"SecureMessage");
        let (c_enc, c_hmac) = Self::derive_sm_pair(&sm_salt, &client_key);
        let (s_enc, s_hmac) = Self::derive_sm_pair(&sm_salt, &server_key);

        let (send_enc_key, send_hmac_key, recv_enc_key, recv_hmac_key) = if is_initiator {
            (c_enc, c_hmac, s_enc, s_hmac)
        } else {
            (s_enc, s_hmac, c_enc, c_hmac)
        };

        let send_hmac = <HmacSha256 as Mac>::new_from_slice(&send_hmac_key)
            .expect("HMAC key length is always 32 bytes");
        let recv_hmac = <HmacSha256 as Mac>::new_from_slice(&recv_hmac_key)
            .expect("HMAC key length is always 32 bytes");

        Self {
            send_enc_key,
            send_hmac,
            recv_enc_key,
            recv_hmac,
            send_seq: 1,
            recv_seq: 1,
            pin_code,
        }
    }

    fn derive_sm_pair(salt: &[u8], key: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
        let hk = Hkdf::<Sha256>::new(Some(salt), key);
        let mut enc = [0u8; 32];
        let mut hmac = [0u8; 32];
        let _ = hk.expand(b"ENC:2", &mut enc);
        let _ = hk.expand(b"SIG:1", &mut hmac);
        (enc, hmac)
    }

    fn encrypt_secure_message(&mut self, plaintext: Vec<u8>) -> Result<SecureMessage, String> {
        let d2d = DeviceToDeviceMessage {
            message: Some(plaintext),
            sequence_number: Some(self.send_seq),
        };
        self.send_seq += 1;

        let d2d_len = d2d.encoded_len();
        let mut aes_buf = Vec::with_capacity(d2d_len + 16);
        d2d.encode(&mut aes_buf)
            .map_err(|e| format!("d2d encode: {e}"))?;
        aes_buf.resize(d2d_len + 16, 0);

        let mut iv = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut iv);
        let enc_len = Aes256CbcEnc::new_from_slices(&self.send_enc_key, &iv)
            .map_err(|e| format!("aes init: {e}"))?
            .encrypt_padded_mut::<Pkcs7>(&mut aes_buf, d2d_len)
            .map_err(|e| format!("aes pad: {e}"))?
            .len();
        aes_buf.truncate(enc_len);

        let meta = GcmMetadata {
            r#type: Some(13), // DEVICE_TO_DEVICE_MESSAGE = 13
            version: Some(1),
        }
        .encode_to_vec();

        let hb = HeaderAndBody {
            header: Some(SecureHeader {
                signature_scheme: Some(1),  // HMAC_SHA256
                encryption_scheme: Some(2), // AES_256_CBC
                verification_key_id: None,
                decryption_key_id: None,
                iv: Some(iv.to_vec()),
                public_metadata: Some(meta),
            }),
            body: Some(aes_buf),
        }
        .encode_to_vec();

        let mut mac = self.send_hmac.clone();
        mac.update(&hb);
        let sig = mac.finalize().into_bytes().to_vec();

        Ok(SecureMessage {
            header_and_body: Some(hb),
            signature: Some(sig),
        })
    }

    pub fn encrypt_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        Ok(self.encrypt_secure_message(plaintext.to_vec())?.encode_to_vec())
    }

    pub fn encrypt_framed(&mut self, plaintext: Vec<u8>) -> Result<Vec<u8>, String> {
        let sm = self.encrypt_secure_message(plaintext)?;
        let mut out = Vec::with_capacity(4 + sm.encoded_len());
        out.extend_from_slice(&[0u8; 4]);
        sm.encode(&mut out)
            .map_err(|e| format!("sm encode: {e}"))?;
        let payload_len = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&payload_len.to_be_bytes());
        Ok(out)
    }

    pub fn decrypt_frame_in_place<'a>(&mut self, raw: &'a mut [u8]) -> Result<&'a [u8], String> {
        let mut hb_range: Option<(usize, usize)> = None;
        let mut sig_range: Option<(usize, usize)> = None;
        scan_len_fields(raw, 0, |tag, start, end| {
            match tag {
                1 => hb_range = Some((start, end)),
                2 => sig_range = Some((start, end)),
                _ => {}
            }
        })
        .map_err(|e| format!("SecureMessage decode: {e}"))?;

        let (hb_start, hb_end) = hb_range.ok_or("Missing header_and_body")?;
        let (sig_start, sig_end) = sig_range.ok_or("Missing signature")?;

        let mut mac = self.recv_hmac.clone();
        mac.update(&raw[hb_start..hb_end]);
        mac.verify_slice(&raw[sig_start..sig_end])
            .map_err(|_| "HMAC verification failed")?;

        let mut hdr_range: Option<(usize, usize)> = None;
        let mut body_range: Option<(usize, usize)> = None;
        scan_len_fields(&raw[hb_start..hb_end], hb_start, |tag, start, end| {
            match tag {
                1 => hdr_range = Some((start, end)),
                2 => body_range = Some((start, end)),
                _ => {}
            }
        })
        .map_err(|e| format!("HeaderAndBody decode: {e}"))?;

        let (hdr_start, hdr_end) = hdr_range.ok_or("Missing header")?;
        let (body_start, body_end) = body_range.ok_or("Missing body")?;

        let mut iv_range: Option<(usize, usize)> = None;
        scan_len_fields(&raw[hdr_start..hdr_end], hdr_start, |tag, start, end| {
            if tag == 5 {
                iv_range = Some((start, end));
            }
        })
        .map_err(|e| format!("SecureHeader decode: {e}"))?;

        let (iv_start, iv_end) = iv_range.ok_or("Missing iv")?;
        let mut iv = [0u8; 16];
        let iv_slice = &raw[iv_start..iv_end];
        if iv_slice.len() != 16 {
            return Err("Invalid iv length".into());
        }
        iv.copy_from_slice(iv_slice);

        let dec_len = Aes256CbcDec::new_from_slices(&self.recv_enc_key, &iv)
            .map_err(|e| format!("aes dec init: {e}"))?
            .decrypt_padded_mut::<Pkcs7>(&mut raw[body_start..body_end])
            .map_err(|e| format!("aes pad error: {e}"))?
            .len();
        let dec_end = body_start + dec_len;

        let mut msg_range: Option<(usize, usize)> = None;
        scan_len_fields(&raw[body_start..dec_end], body_start, |tag, start, end| {
            if tag == 1 {
                msg_range = Some((start, end));
            }
        })
        .map_err(|e| format!("D2D decode: {e}"))?;

        self.recv_seq += 1;
        let (msg_start, msg_end) = msg_range.ok_or("Missing D2D message")?;
        Ok(&raw[msg_start..msg_end])
    }

    pub fn decrypt_frame(&mut self, raw: &[u8]) -> Result<Vec<u8>, String> {
        let mut buf = raw.to_vec();
        self.decrypt_frame_in_place(&mut buf).map(|s| s.to_vec())
    }
}

fn scan_len_fields(
    slice: &[u8],
    base_offset: usize,
    mut on_field: impl FnMut(u32, usize, usize),
) -> Result<(), String> {
    let total = slice.len();
    let mut cur = slice;
    while !cur.is_empty() {
        let (tag, wire_type) = decode_key(&mut cur).map_err(|e| e.to_string())?;
        if wire_type == WireType::LengthDelimited {
            let len = decode_varint(&mut cur).map_err(|e| e.to_string())? as usize;
            if len > cur.len() {
                return Err("truncated length-delimited field".into());
            }
            let start = base_offset + (total - cur.len());
            let end = start + len;
            cur = &cur[len..];
            on_field(tag, start, end);
        } else {
            skip_field(wire_type, tag, &mut cur, DecodeContext::default())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Google Nearby Connections `byte_utils::ToFourDigitString`
fn to_four_digit_string(bytes: &[u8]) -> String {
    let mut hash: i32 = 0;
    let mut multiplier: i32 = 1;
    for &b in bytes {
        hash = (hash + (b as i8 as i32) * multiplier) % 9973;
        multiplier = (multiplier * 31) % 9973;
    }
    format!("{:04}", hash.abs())
}

#[cfg(test)]
mod tests {
    use super::to_four_digit_string;

    #[test]
    fn test_to_four_digit_string() {
        // 1*1 + 2*31 + 3*961 + 4*(29791%9973=9845) = 42326 % 9973 = 2434
        assert_eq!(to_four_digit_string(&[1, 2, 3, 4]), "2434");
        // Signed negative byte: 0xFF = -1 -> |-1| = 1 -> "0001"
        assert_eq!(to_four_digit_string(&[0xFF]), "0001");
    }
}
