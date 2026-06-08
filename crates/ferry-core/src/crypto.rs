use crate::{Error, Result};
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};

const KDF_CONTEXT: &str = "ferry room key v1";
const NONCE_LEN: usize = 24;

/// Derive a 32-byte symmetric key from a room passphrase via BLAKE3's KDF.
pub fn derive_key(room: &str) -> [u8; 32] {
    blake3::derive_key(KDF_CONTEXT, room.as_bytes())
}

/// AEAD cipher bound to a room key (XChaCha20-Poly1305).
pub struct Cipher {
    inner: XChaCha20Poly1305,
}

impl Cipher {
    pub fn from_room(room: &str) -> Self {
        let key = derive_key(room);
        Self {
            inner: XChaCha20Poly1305::new(Key::from_slice(&key)),
        }
    }

    /// Encrypt `plaintext`; output layout is `nonce(24) || ciphertext`.
    pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = self
            .inner
            .encrypt(&nonce, plaintext)
            .map_err(|_| Error::Crypto)?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(nonce.as_slice());
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypt a `nonce(24) || ciphertext` blob produced by [`Cipher::seal`].
    pub fn open(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < NONCE_LEN {
            return Err(Error::Crypto);
        }
        let (nonce_bytes, ciphertext) = data.split_at(NONCE_LEN);
        let nonce = XNonce::from_slice(nonce_bytes);
        self.inner
            .decrypt(nonce, ciphertext)
            .map_err(|_| Error::Crypto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let cipher = Cipher::from_room("hunter2");
        let plaintext = b"ctrl-c ctrl-v over the LAN";
        let sealed = cipher.seal(plaintext).unwrap();
        assert_ne!(sealed.as_slice(), plaintext.as_slice());
        assert_eq!(cipher.open(&sealed).unwrap(), plaintext);
    }

    #[test]
    fn wrong_room_cannot_open() {
        let alice = Cipher::from_room("room-a");
        let eve = Cipher::from_room("room-b");
        let sealed = alice.seal(b"secret").unwrap();
        assert!(eve.open(&sealed).is_err());
    }

    #[test]
    fn nonces_make_ciphertexts_differ() {
        let cipher = Cipher::from_room("x");
        let a = cipher.seal(b"same plaintext").unwrap();
        let b = cipher.seal(b"same plaintext").unwrap();
        assert_ne!(a, b, "a fresh random nonce should change the ciphertext");
    }

    #[test]
    fn derive_key_is_deterministic_and_room_specific() {
        assert_eq!(derive_key("alpha"), derive_key("alpha"));
        assert_ne!(derive_key("alpha"), derive_key("beta"));
    }

    #[test]
    fn open_rejects_truncated_input() {
        let cipher = Cipher::from_room("x");
        assert!(cipher.open(b"too short").is_err());
    }
}
