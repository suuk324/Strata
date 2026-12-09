//! Cryptographic primitives for LumaDesk V5:
//! - X25519 ephemeral 1-RTT key exchange + HKDF-SHA256 (fresh session_key on EVERY reconnect -> 0 nonce reuse)
//! - Ed25519 long-term host identity TOFU signing & verification
//! - AES-256-GCM AEAD with 12B deterministic nonce `[direction, channel, 0, 0, seq_le64]`
//! - RFC 6479 256-bit sliding anti-replay window per UDP channel
//! - PBKDF2-HMAC-SHA256 password hashing for fixed PIN / client lock

use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use anyhow::{anyhow, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

pub const DIRECTION_C2S: u8 = 0x01;
pub const DIRECTION_S2C: u8 = 0x02;

const HKDF_INFO: &[u8] = b"lumadesk-v2-session";
const SIG_DOMAIN: &[u8] = b"LD1";

pub struct EphemeralKeyPair {
    secret: StaticSecret,
    pub public: [u8; 32],
}

impl EphemeralKeyPair {
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn from_secret_bytes(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    /// Derives independent controller-to-host and host-to-controller v5 keys.
    pub fn derive_v5_keys(
        &self,
        peer_public: &[u8; 32],
        session_id: &[u8; 16],
    ) -> Result<([u8; 32], [u8; 32])> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*peer_public));
        anyhow::ensure!(shared.was_contributory(), "invalid v5 X25519 public key");
        let hk = Hkdf::<Sha256>::new(Some(session_id), shared.as_bytes());
        let mut keys = [0u8; 64];
        hk.expand(b"strata-v5-aead", &mut keys)
            .map_err(|_| anyhow!("invalid v5 HKDF output length"))?;
        let (c2s, s2c) = keys.split_at(32);
        Ok((c2s.try_into()?, s2c.try_into()?))
    }

    pub fn derive_session_key(&self, peer_public: &[u8; 32], salt: &[u8]) -> Result<[u8; 32]> {
        let peer_pk = PublicKey::from(*peer_public);
        let shared = self.secret.diffie_hellman(&peer_pk);
        let hk = Hkdf::<Sha256>::new(Some(salt), shared.as_bytes());
        let mut okm = [0u8; 32];
        hk.expand(HKDF_INFO, &mut okm)
            .map_err(|e| anyhow!("HKDF expand failed: {e}"))?;
        Ok(okm)
    }
}

#[derive(Clone)]
pub struct HostIdentity {
    signing: SigningKey,
}

impl HostIdentity {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    pub fn seed_bytes(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    /// Short human-readable SHA-256 fingerprint (first 16 hex chars, grouped)
    pub fn fingerprint(&self) -> String {
        pubkey_fingerprint(&self.public_bytes())
    }

    /// Signs `"LD1" || client_eph(32) || server_eph(32) || salt(16)` for MITM-proof ServerHello.
    pub fn sign_handshake(
        &self,
        client_eph: &[u8; 32],
        server_eph: &[u8; 32],
        salt: &[u8],
    ) -> [u8; 64] {
        let msg = handshake_transcript(client_eph, server_eph, salt);
        self.signing.sign(&msg).to_bytes()
    }

    pub fn sign_bytes(&self, payload: &[u8]) -> [u8; 64] {
        self.signing.sign(payload).to_bytes()
    }
}

pub fn handshake_transcript(client_eph: &[u8; 32], server_eph: &[u8; 32], salt: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(SIG_DOMAIN.len() + 64 + salt.len());
    msg.extend_from_slice(SIG_DOMAIN);
    msg.extend_from_slice(client_eph);
    msg.extend_from_slice(server_eph);
    msg.extend_from_slice(salt);
    msg
}

pub fn verify_handshake_signature(
    host_pub: &[u8; 32],
    client_eph: &[u8; 32],
    server_eph: &[u8; 32],
    salt: &[u8],
    sig_bytes: &[u8; 64],
) -> Result<()> {
    let vk = VerifyingKey::from_bytes(host_pub)
        .map_err(|e| anyhow!("invalid Ed25519 host public key: {e}"))?;
    let sig = Signature::from_bytes(sig_bytes);
    let msg = handshake_transcript(client_eph, server_eph, salt);
    vk.verify(&msg, &sig)
        .map_err(|_| anyhow!("Ed25519 handshake signature verification failed (possible MITM!)"))
}

pub fn verify_ed25519_bytes(host_pub: &[u8; 32], payload: &[u8], sig_bytes: &[u8; 64]) -> Result<()> {
    let vk = VerifyingKey::from_bytes(host_pub)
        .map_err(|e| anyhow!("invalid Ed25519 public key: {e}"))?;
    let sig = Signature::from_bytes(sig_bytes);
    vk.verify(payload, &sig)
        .map_err(|_| anyhow!("Ed25519 signature verification failed"))
}

pub fn pubkey_fingerprint(pub_bytes: &[u8; 32]) -> String {
    let digest = Sha256::digest(pub_bytes);
    hex::encode(&digest[..8]).to_uppercase()
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC key");
    mac.update(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

/// Derives the v5 assistance proof key. Use inside an authenticated ephemeral
/// channel so a passive observer cannot test guessed PINs against a transcript.
pub fn derive_v5_pin_key(pin: &str, salt: &[u8; 16]) -> Result<[u8; 32]> {
    let trimmed = pin.trim();
    anyhow::ensure!(
        (4..=64).contains(&trimmed.len()) && trimmed.bytes().all(|byte| !byte.is_ascii_control()),
        "invalid assistance PIN format"
    );
    let mut key = [0; 32];
    pbkdf2_hmac::<Sha256>(trimmed.as_bytes(), salt, 100_000, &mut key);
    Ok(key)
}

pub fn hash_password(password: &str) -> String {
    let salt = random_bytes::<16>();
    let mut dk = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, 100_000, &mut dk);
    format!("pbkdf2$100000${}${}", hex::encode(salt), hex::encode(dk))
}

pub fn verify_password(password: &str, encoded: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2" {
        return false;
    }
    let Ok(iters) = parts[1].parse::<u32>() else {
        return false;
    };
    let (Ok(salt), Ok(expected)) = (hex::decode(parts[2]), hex::decode(parts[3])) else {
        return false;
    };
    if expected.len() != 32 {
        return false;
    }
    let mut dk = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, iters, &mut dk);
    constant_time_eq(&dk, &expected)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    OsRng.fill_bytes(&mut buf);
    buf
}

#[derive(Clone)]
pub struct SessionCipher {
    cipher: Aes256Gcm,
}

impl SessionCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        let cipher = Aes256Gcm::new_from_slice(key).expect("valid 32-byte AES-256 key");
        Self { cipher }
    }

    #[inline]
    pub fn build_nonce(direction: u8, channel: u8, seq: u64) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[0] = direction;
        nonce[1] = channel;
        nonce[2] = 0;
        nonce[3] = 0;
        nonce[4..12].copy_from_slice(&seq.to_le_bytes());
        nonce
    }

    pub fn encrypt(
        &self,
        direction: u8,
        channel: u8,
        seq: u64,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let nonce_bytes = Self::build_nonce(direction, channel, seq);
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| anyhow!("AES-256-GCM encrypt failed"))
    }

    pub fn decrypt(
        &self,
        direction: u8,
        channel: u8,
        seq: u64,
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        let nonce_bytes = Self::build_nonce(direction, channel, seq);
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| anyhow!("AES-256-GCM decrypt/auth failed"))
    }
}

/// RFC 6479 256-bit sliding anti-replay window.
/// Rejects seq == 0, duplicate packets, and packets older than `max_seq - 255`.
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    max_seq: u64,
    bitmap: [u64; 4], // 256 bits; bit 0 = max_seq, bit d = max_seq - d
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_and_accept(&mut self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        if self.max_seq == 0 {
            self.max_seq = seq;
            self.bitmap = [1, 0, 0, 0];
            return true;
        }
        if seq > self.max_seq {
            let shift = (seq - self.max_seq).min(256) as usize;
            self.shift_left(shift);
            self.bitmap[0] |= 1;
            self.max_seq = seq;
            return true;
        }
        let diff = self.max_seq - seq;
        if diff >= 256 {
            return false;
        }
        let diff = diff as usize;
        let word = diff / 64;
        let bit = diff % 64;
        let mask = 1u64 << bit;
        if (self.bitmap[word] & mask) != 0 {
            return false;
        }
        self.bitmap[word] |= mask;
        true
    }

    fn shift_left(&mut self, shift: usize) {
        if shift >= 256 {
            self.bitmap = [0; 4];
            return;
        }
        let word_shift = shift / 64;
        let bit_shift = shift % 64;
        let mut next = [0u64; 4];
        for i in 0..4 {
            if i + word_shift < 4 {
                next[i + word_shift] |= self.bitmap[i] << bit_shift;
            }
            if bit_shift > 0 && i + word_shift + 1 < 4 {
                next[i + word_shift + 1] |= self.bitmap[i] >> (64 - bit_shift);
            }
        }
        self.bitmap = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_exchange_ed25519_and_aead_roundtrip() {
        let host_id = HostIdentity::generate();
        let client = EphemeralKeyPair::generate();
        let server = EphemeralKeyPair::generate();
        let salt = random_bytes::<16>();

        let sig = host_id.sign_handshake(&client.public, &server.public, &salt);
        verify_handshake_signature(&host_id.public_bytes(), &client.public, &server.public, &salt, &sig).unwrap();

        let mut bad_salt = salt;
        bad_salt[0] ^= 0xFF;
        assert!(verify_handshake_signature(
            &host_id.public_bytes(),
            &client.public,
            &server.public,
            &bad_salt,
            &sig
        )
        .is_err());

        let c_key = client.derive_session_key(&server.public, &salt).unwrap();
        let s_key = server.derive_session_key(&client.public, &salt).unwrap();
        assert_eq!(c_key, s_key);

        let cipher = SessionCipher::new(&c_key);
        let aad = b"header-16-bytes!";
        let msg = b"LumaDesk V5 single-UDP zero-nonce-reuse";
        let ct = cipher.encrypt(DIRECTION_S2C, 0x10, 42, aad, msg).unwrap();
        let pt = cipher.decrypt(DIRECTION_S2C, 0x10, 42, aad, &ct).unwrap();
        assert_eq!(pt, msg);
    }

    #[test]
    fn replay_window_256_enforces_rfc6479() {
        let mut w = ReplayWindow::new();
        assert!(!w.check_and_accept(0));
        assert!(w.check_and_accept(1));
        assert!(!w.check_and_accept(1));
        assert!(w.check_and_accept(300));
        assert!(!w.check_and_accept(44)); // 300 - 44 = 256 (too old)
        assert!(w.check_and_accept(45));  // 300 - 45 = 255 (just inside window)
        assert!(!w.check_and_accept(45)); // duplicate rejected
        assert!(w.check_and_accept(200));
        assert!(!w.check_and_accept(200));
    }

    #[test]
    fn password_hash_verify() {
        let h = hash_password("MyFixedPin#2026");
        assert!(verify_password("MyFixedPin#2026", &h));
        assert!(!verify_password("wrong", &h));
    }
}
