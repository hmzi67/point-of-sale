//! Sealing for Wi-Fi sync. Every request and answer between a counter and
//! the Main Counter is encrypted and authenticated (ChaCha20-Poly1305) with a
//! key derived from the licence key, which every counter of the business
//! activated with and nobody else on the shop's network has. A guest on the
//! same Wi-Fi can neither read the sales nor pose as the Main Counter.
//!
//! A request's seal covers its path, the sender and a timestamp, so it
//! cannot be replayed against another endpoint or much later; an answer's
//! covers the request's nonce, so it cannot be swapped for another one.
//! Replaying a request within the window changes nothing: every write is
//! keyed and idempotent (pushes, stock keys, reservation keys).

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};

const SALT: &[u8] = b"diwan-lan-sync-v1";
/// How far apart two counters' clocks may be.
pub const MAX_SKEW_SECS: i64 = 15 * 60;

struct Bytes32;
impl KeyType for Bytes32 {
    fn len(&self) -> usize {
        32
    }
}

pub struct LanKey(LessSafeKey);

impl LanKey {
    pub fn from_license_key(license_key: &str) -> Self {
        let normalized = license_key.trim().to_ascii_uppercase();
        let prk = Salt::new(HKDF_SHA256, SALT).extract(normalized.as_bytes());
        let mut bytes = [0u8; 32];
        prk.expand(&[b"lan-sync"], Bytes32).and_then(|okm| okm.fill(&mut bytes)).expect("32 bytes is a valid HKDF length");
        Self(LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &bytes).expect("32-byte key")))
    }

    /// `nonce || ciphertext+tag`, and the nonce.
    pub fn seal(&self, aad: &str, plain: &[u8]) -> ([u8; NONCE_LEN], Vec<u8>) {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).expect("system randomness");
        let mut buffer = plain.to_vec();
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut buffer)
            .expect("sealing a buffer cannot fail");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&buffer);
        (nonce, out)
    }

    /// The plain bytes and the nonce, or `None` if it was not sealed with this
    /// key and `aad`.
    pub fn open(&self, aad: &str, sealed: &[u8]) -> Option<([u8; NONCE_LEN], Vec<u8>)> {
        if sealed.len() < NONCE_LEN + 16 {
            return None;
        }
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&sealed[..NONCE_LEN]);
        let mut buffer = sealed[NONCE_LEN..].to_vec();
        let plain = self.0.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut buffer).ok()?;
        Some((nonce, plain.to_vec()))
    }
}

pub fn request_aad(path: &str, from: &str, timestamp: i64) -> String {
    format!("diwan-req {path} {from} {timestamp}")
}

pub fn response_aad(request_nonce: &[u8]) -> String {
    let hex: String = request_nonce.iter().map(|b| format!("{b:02x}")).collect();
    format!("diwan-resp {hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_licence_and_the_same_request_open_a_seal() {
        let key = LanKey::from_license_key("dwn-abcd-1234");
        let aad = request_aad("/push", "aaaa", 1000);
        let (nonce, sealed) = key.seal(&aad, b"{\"x\":1}");
        let (opened_nonce, plain) = LanKey::from_license_key(" DWN-ABCD-1234 ").open(&aad, &sealed).expect("same licence");
        assert_eq!((opened_nonce, plain.as_slice()), (nonce, b"{\"x\":1}".as_slice()));
        assert!(LanKey::from_license_key("DWN-OTHER").open(&aad, &sealed).is_none(), "another business");
        assert!(key.open(&request_aad("/reserve", "aaaa", 1000), &sealed).is_none(), "another endpoint");
        assert!(key.open(&request_aad("/push", "aaaa", 1001), &sealed).is_none(), "another time");
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(key.open(&aad, &tampered).is_none());
        assert!(key.open(&aad, b"short").is_none());
    }
}
