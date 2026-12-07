use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rand::{rngs::OsRng, RngCore};
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

const PREFIX: &str = "STRATA-GRP-";

pub struct GroupSecret(Zeroizing<[u8; 32]>);

impl GroupSecret {
    pub fn generate() -> Self {
        let mut secret = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(secret.as_mut());
        Self(secret)
    }

    pub fn from_code(code: &str) -> Result<Self> {
        let encoded = code
            .trim()
            .strip_prefix(PREFIX)
            .ok_or_else(|| anyhow!("invalid group code prefix"))?;
        ensure!(encoded.len() == 43, "invalid group code length");
        let mut bytes = Zeroizing::new([0; 32]);
        let size = URL_SAFE_NO_PAD.decode_slice(encoded, bytes.as_mut())?;
        ensure!(size == bytes.len(), "invalid group secret length");
        Ok(Self(bytes))
    }

    pub fn code(&self) -> Zeroizing<String> {
        let mut code = Zeroizing::new(PREFIX.to_owned());
        URL_SAFE_NO_PAD.encode_string(self.0.as_ref(), &mut code);
        code
    }

    pub fn room_id(&self) -> String {
        hex::encode(&self.derive_hmac(b"strata-group-room-v1")[..16])
    }

    pub fn seal(&self, context: &EnvelopeContext<'_>, value: &impl Serialize) -> Result<String> {
        let mut nonce = [0; 12];
        OsRng.fill_bytes(&mut nonce);
        let plaintext = Zeroizing::new(serde_json::to_vec(value)?);
        let ciphertext = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &context.aad()?,
                },
            )
            .map_err(|_| anyhow!("could not encrypt group envelope"))?;
        let envelope = URL_SAFE_NO_PAD.encode([nonce.as_slice(), &ciphertext].concat());
        ensure!(envelope.len() <= 65536, "group envelope too large");
        Ok(envelope)
    }

    pub fn open<T: DeserializeOwned>(
        &self,
        context: &EnvelopeContext<'_>,
        envelope: &str,
    ) -> Result<T> {
        ensure!(envelope.len() <= 65536, "group envelope too large");
        let raw = URL_SAFE_NO_PAD.decode(envelope)?;
        ensure!(raw.len() >= 28, "truncated group envelope");
        let (nonce, ciphertext) = raw.split_at(12);
        let plaintext = Zeroizing::new(
            self.cipher()
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad: &context.aad()?,
                    },
                )
                .map_err(|_| anyhow!("invalid group envelope authentication"))?,
        );
        Ok(serde_json::from_slice(&plaintext)?)
    }

    pub fn proof(&self, device: &str, peer: &str, session: &str, challenge: &[u8; 32]) -> [u8; 32] {
        self.proof_mac(device, peer, session, challenge)
            .finalize()
            .into_bytes()
            .into()
    }

    pub fn verify_proof(
        &self,
        device: &str,
        peer: &str,
        session: &str,
        challenge: &[u8; 32],
        proof: &[u8],
    ) -> bool {
        self.proof_mac(device, peer, session, challenge)
            .verify_slice(proof)
            .is_ok()
    }

    fn derive_hmac(&self, label: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(self.0.as_ref()).expect("valid HMAC key");
        mac.update(label);
        Zeroizing::new(mac.finalize().into_bytes().into())
    }

    fn cipher(&self) -> Aes256Gcm {
        let mut hash = Sha256::new();
        hash.update(b"strata-group-aead-v1");
        hash.update(self.0.as_ref());
        let key = Zeroizing::new(<[u8; 32]>::from(hash.finalize()));
        Aes256Gcm::new_from_slice(key.as_ref()).expect("valid AES key")
    }

    fn proof_mac(
        &self,
        device: &str,
        peer: &str,
        session: &str,
        challenge: &[u8; 32],
    ) -> HmacSha256 {
        let key = self.derive_hmac(b"strata-group-auth-v1");
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key.as_ref()).expect("valid HMAC key");
        mac.update(challenge);
        for field in [device, peer, session] {
            mac.update(&(field.len() as u64).to_be_bytes());
            mac.update(field.as_bytes());
        }
        mac
    }
}

pub enum EnvelopeContext<'a> {
    Card {
        device: &'a str,
    },
    Signal {
        sender: &'a str,
        recipient: &'a str,
        session: &'a str,
    },
}

impl EnvelopeContext<'_> {
    fn aad(&self) -> Result<Vec<u8>> {
        Ok(match self {
            Self::Card { device } => serde_json::to_vec(&("card-v1", device))?,
            Self::Signal {
                sender,
                recipient,
                session,
            } => serde_json::to_vec(&("signal-v1", sender, recipient, session))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_derive_stable_room_id() {
        let secret = GroupSecret::generate();
        let decoded = GroupSecret::from_code(&secret.code()).unwrap();
        assert_eq!(decoded.room_id(), secret.room_id());
        assert_eq!(decoded.room_id().len(), 32);
        assert!(GroupSecret::from_code("STRATA-GRP-invalid").is_err());
        let zero = GroupSecret(Zeroizing::new([0; 32]));
        assert_eq!(zero.room_id(), "2469f3baf551c2fdc4faa837ed3f60fc");
    }

    #[test]
    fn envelopes_bind_context_and_require_the_same_secret() {
        let secret = GroupSecret::generate();
        let other = GroupSecret::generate();
        let card = EnvelopeContext::Card { device: "host" };
        let signal = EnvelopeContext::Signal {
            sender: "host",
            recipient: "client",
            session: "s1",
        };
        for context in [&card, &signal] {
            let first = secret.seal(context, &"private").unwrap();
            assert_ne!(first, secret.seal(context, &"private").unwrap());
            assert_eq!(secret.open::<String>(context, &first).unwrap(), "private");
            assert!(other.open::<String>(context, &first).is_err());
            let mut tampered = URL_SAFE_NO_PAD.decode(first).unwrap();
            tampered[12] ^= 1;
            assert!(secret
                .open::<String>(context, &URL_SAFE_NO_PAD.encode(tampered))
                .is_err());
        }
        let sealed = secret.seal(&card, &"card").unwrap();
        assert!(secret.open::<String>(&signal, &sealed).is_err());
        assert!(secret
            .open::<String>(&EnvelopeContext::Card { device: "client" }, &sealed)
            .is_err());
    }

    #[test]
    fn proof_binds_challenge_and_direction() {
        let secret = GroupSecret::generate();
        let same_group = GroupSecret::from_code(&secret.code()).unwrap();
        let challenge = [7; 32];
        let proof = secret.proof("host", "client", "s1", &challenge);
        assert!(same_group.verify_proof("host", "client", "s1", &challenge, &proof));
        assert!(!same_group.verify_proof("client", "host", "s1", &challenge, &proof));
        assert!(!same_group.verify_proof("host", "client", "s2", &challenge, &proof));
        assert!(!same_group.verify_proof("host", "client", "s1", &[8; 32], &proof));
    }
}
