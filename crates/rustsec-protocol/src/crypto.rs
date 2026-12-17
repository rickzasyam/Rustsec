use crate::packet::{PacketError, PacketHeader, FLAG_ENCRYPTED};
use crate::{AEAD_TAG_SIZE, PACKET_HEADER_SIZE};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("packet framing error: {0}")]
    Packet(#[from] PacketError),
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD decryption/authentication failed")]
    DecryptFailed,
    #[error("replay or stale packet rejected: seq={0}")]
    ReplayRejected(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerRole {
    Host,
    Client,
}

/// 512-packet sliding anti-replay window that tolerates Wi-Fi UDP burst reordering.
#[derive(Debug, Clone)]
pub struct ReplayWindow {
    highest_seq: u64,
    bitmap: [u64; 8],
    initialized: bool,
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self {
            highest_seq: 0,
            bitmap: [0; 8],
            initialized: false,
        }
    }

    fn shift_left(&mut self, shift: u64) {
        if shift >= 512 {
            self.bitmap = [0; 8];
            return;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = (shift % 64) as u32;
        let mut next = [0u64; 8];
        for i in word_shift..8 {
            let src = i - word_shift;
            next[i] |= self.bitmap[src] << bit_shift;
            if bit_shift > 0 && src > 0 {
                next[i] |= self.bitmap[src - 1] >> (64 - bit_shift);
            }
        }
        self.bitmap = next;
    }

    pub fn check_and_mark(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest_seq = seq;
            self.bitmap = [0; 8];
            self.bitmap[0] = 1;
            return true;
        }
        if seq > self.highest_seq {
            let shift = seq - self.highest_seq;
            self.shift_left(shift);
            self.bitmap[0] |= 1;
            self.highest_seq = seq;
            true
        } else {
            let diff = self.highest_seq - seq;
            if diff >= 512 {
                return false;
            }
            let word = (diff / 64) as usize;
            let bit = (diff % 64) as u32;
            let mask = 1u64 << bit;
            if (self.bitmap[word] & mask) != 0 {
                return false;
            }
            self.bitmap[word] |= mask;
            true
        }
    }
}

/// Derives a deterministic account pairing secret from `(username, password)` using BLAKE3
/// so signing into the same account on PC, laptop, and Android automatically pairs devices!
pub fn derive_account_secret(username: &str, password: &str) -> String {
    let normalized = format!(
        "rustsec-account-v1:{}:{}",
        username.trim().to_lowercase(),
        password
    );
    blake3::hash(normalized.as_bytes()).to_hex().to_string()
}

/// Zero-VPN End-to-End ChaCha20-Poly1305 session cipher.
/// Directional keys prevent reflection attacks while running at line rate on x86_64 and ARM64 Android.
pub struct SessionCipher {
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_dir_byte: u8,
    rx_dir_byte: u8,
    replay: ReplayWindow,
}

impl SessionCipher {
    pub fn from_shared_secret(shared_secret: &str, session_id: u32, role: PeerRole) -> Self {
        let mut material = Vec::with_capacity(shared_secret.len() + 16);
        material.extend_from_slice(shared_secret.as_bytes());
        material.extend_from_slice(&session_id.to_be_bytes());

        let h2c_key = blake3::derive_key("rustsec v1 host-to-client key", &material);
        let c2h_key = blake3::derive_key("rustsec v1 client-to-host key", &material);

        let (tx_key, rx_key, tx_dir, rx_dir) = match role {
            PeerRole::Host => (h2c_key, c2h_key, 0x01, 0x02),
            PeerRole::Client => (c2h_key, h2c_key, 0x02, 0x01),
        };

        Self {
            tx_cipher: ChaCha20Poly1305::new((&tx_key).into()),
            rx_cipher: ChaCha20Poly1305::new((&rx_key).into()),
            tx_dir_byte: tx_dir,
            rx_dir_byte: rx_dir,
            replay: ReplayWindow::new(),
        }
    }

    fn build_nonce(dir: u8, seq: u64) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[0] = dir;
        nonce[4..12].copy_from_slice(&seq.to_be_bytes());
        nonce
    }

    /// Seals header + plaintext payload into a single UDP datagram (header || ciphertext || tag).
    pub fn seal_packet(
        &self,
        mut header: PacketHeader,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        header.flags |= FLAG_ENCRYPTED;
        header.payload_len = (plaintext.len() + AEAD_TAG_SIZE) as u16;
        let hdr_bytes = header.encode();
        let nonce_bytes = Self::build_nonce(self.tx_dir_byte, header.seq);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = self
            .tx_cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: &hdr_bytes,
                },
            )
            .map_err(|_| CryptoError::EncryptFailed)?;

        let mut out = Vec::with_capacity(PACKET_HEADER_SIZE + ciphertext.len());
        out.extend_from_slice(&hdr_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Verifies AEAD tag, checks anti-replay window, and returns decoded header + plaintext.
    pub fn open_packet(&mut self, datagram: &[u8]) -> Result<(PacketHeader, Vec<u8>), CryptoError> {
        let header = PacketHeader::decode(datagram)?;
        let expected_len = PACKET_HEADER_SIZE + header.payload_len as usize;
        if datagram.len() < expected_len {
            return Err(CryptoError::Packet(PacketError::LengthMismatch {
                header: header.payload_len as usize,
                actual: datagram.len().saturating_sub(PACKET_HEADER_SIZE),
            }));
        }

        let hdr_bytes = &datagram[..PACKET_HEADER_SIZE];
        let body = &datagram[PACKET_HEADER_SIZE..expected_len];

        if (header.flags & FLAG_ENCRYPTED) == 0 {
            if !self.replay.check_and_mark(header.seq) {
                return Err(CryptoError::ReplayRejected(header.seq));
            }
            return Ok((header, body.to_vec()));
        }

        let nonce_bytes = Self::build_nonce(self.rx_dir_byte, header.seq);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext = self
            .rx_cipher
            .decrypt(
                nonce,
                Payload {
                    msg: body,
                    aad: hdr_bytes,
                },
            )
            .map_err(|_| CryptoError::DecryptFailed)?;

        if !self.replay.check_and_mark(header.seq) {
            return Err(CryptoError::ReplayRejected(header.seq));
        }
        Ok((header, plaintext))
    }

    /// Verifies full ChaCha20-Poly1305 AEAD tag without advancing the replay window.
    /// Used ONLY during multi-socket Birthday-Paradox NAT hole-punching where 256 sockets
    /// carry independent sequence ranges concurrently before a single winning socket is chosen.
    pub fn open_packet_stateless(
        &self,
        datagram: &[u8],
    ) -> Result<(PacketHeader, Vec<u8>), CryptoError> {
        let header = PacketHeader::decode(datagram)?;
        let expected_len = PACKET_HEADER_SIZE + header.payload_len as usize;
        if datagram.len() < expected_len {
            return Err(CryptoError::Packet(PacketError::LengthMismatch {
                header: header.payload_len as usize,
                actual: datagram.len().saturating_sub(PACKET_HEADER_SIZE),
            }));
        }
        let hdr_bytes = &datagram[..PACKET_HEADER_SIZE];
        let body = &datagram[PACKET_HEADER_SIZE..expected_len];
        if (header.flags & FLAG_ENCRYPTED) == 0 {
            return Ok((header, body.to_vec()));
        }
        let nonce_bytes = Self::build_nonce(self.rx_dir_byte, header.seq);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext = self
            .rx_cipher
            .decrypt(
                nonce,
                Payload {
                    msg: body,
                    aad: hdr_bytes,
                },
            )
            .map_err(|_| CryptoError::DecryptFailed)?;
        Ok((header, plaintext))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::PacketType;

    #[test]
    fn encrypt_decrypt_and_reject_replay() {
        let host = SessionCipher::from_shared_secret("super-secret-token", 77, PeerRole::Host);
        let mut client =
            SessionCipher::from_shared_secret("super-secret-token", 77, PeerRole::Client);

        let hdr = PacketHeader::new(PacketType::VideoData, 0, 77, 1, 5000, 0);
        let wire = host.seal_packet(hdr, b"hello-rtx3070-frame").unwrap();

        let (dec_hdr, dec_payload) = client.open_packet(&wire).unwrap();
        assert_eq!(dec_hdr.seq, 1);
        assert_eq!(dec_payload, b"hello-rtx3070-frame");

        // Replay must be rejected
        assert!(matches!(
            client.open_packet(&wire),
            Err(CryptoError::ReplayRejected(1))
        ));

        // Tampered header must fail AEAD authentication
        let mut tampered = wire.clone();
        tampered[18] ^= 0xFF;
        assert!(matches!(
            client.open_packet(&tampered),
            Err(CryptoError::DecryptFailed)
        ));
    }
}
