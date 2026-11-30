//! Ed25519 identities and the mutual challenge–response used on the worker
//! socket.
//!
//! Both sides prove possession of their private key by signing the *other*
//! side's fresh nonce together with a fixed domain-separation label and the
//! worker id, so a signature can never be replayed on another connection or
//! reused in the opposite direction.

use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

const WORKER_CONTEXT: &[u8] = b"shepherd/v1/worker-auth\0";
const SERVER_CONTEXT: &[u8] = b"shepherd/v1/server-auth\0";
const RELEASE_CONTEXT: &str = "shepherd/v1/worker-release";

/// An Ed25519 key pair, stored as its PKCS#8 document.
pub struct Identity {
    pair: Ed25519KeyPair,
    pkcs8: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Identity {
        let rng = ring::rand::SystemRandom::new();
        let doc = Ed25519KeyPair::generate_pkcs8(&rng).expect("system randomness unavailable");
        Self::from_pkcs8(doc.as_ref()).expect("freshly generated key is valid")
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Option<Identity> {
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8).ok()?;
        Some(Identity { pair, pkcs8: pkcs8.to_vec() })
    }

    /// Private key material; store with owner-only permissions.
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    fn sign(&self, context: &[u8], nonce: &[u8], worker_id: &str) -> Vec<u8> {
        self.pair.sign(&message(context, nonce, worker_id)).as_ref().to_vec()
    }

    /// Worker side: answer the server's challenge.
    pub fn sign_as_worker(&self, server_nonce: &[u8], worker_id: &str) -> Vec<u8> {
        self.sign(WORKER_CONTEXT, server_nonce, worker_id)
    }

    /// Server side: answer the worker's challenge.
    pub fn sign_as_server(&self, worker_nonce: &[u8], worker_id: &str) -> Vec<u8> {
        self.sign(SERVER_CONTEXT, worker_nonce, worker_id)
    }

    /// Server side: vouch for a worker build it hands out for self-update.
    /// `published` (Unix seconds) orders builds of the same version.
    pub fn sign_release(&self, target: &str, version: &str, published: i64, sha256_hex: &str) -> Vec<u8> {
        self.pair.sign(release_message(target, version, published, sha256_hex).as_bytes()).as_ref().to_vec()
    }
}

/// The fields are line separated; none of them can contain a line break.
fn release_message(target: &str, version: &str, published: i64, sha256_hex: &str) -> String {
    format!("{RELEASE_CONTEXT}\n{target}\n{version}\n{published}\n{sha256_hex}")
}

/// Worker side: check that its server vouches for this exact build.
pub fn verify_release(public_key: &[u8], target: &str, version: &str, published: i64, sha256_hex: &str, signature: &[u8]) -> bool {
    let clean = [target, version, sha256_hex].iter().all(|field| !field.is_empty() && !field.contains(['\n', '\r']));
    clean && UnparsedPublicKey::new(&ED25519, public_key).verify(release_message(target, version, published, sha256_hex).as_bytes(), signature).is_ok()
}

fn message(context: &[u8], nonce: &[u8], worker_id: &str) -> Vec<u8> {
    let mut msg = Vec::with_capacity(context.len() + nonce.len() + worker_id.len() + 8);
    msg.extend_from_slice(context);
    msg.extend_from_slice(&(nonce.len() as u32).to_be_bytes());
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(worker_id.as_bytes());
    msg
}

fn verify(context: &[u8], public_key: &[u8], nonce: &[u8], worker_id: &str, signature: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public_key).verify(&message(context, nonce, worker_id), signature).is_ok()
}

/// Server side: check a worker's answer to the server challenge.
pub fn verify_worker(public_key: &[u8], server_nonce: &[u8], worker_id: &str, signature: &[u8]) -> bool {
    verify(WORKER_CONTEXT, public_key, server_nonce, worker_id, signature)
}

/// Worker side: check the server's answer to the worker challenge.
pub fn verify_server(public_key: &[u8], worker_nonce: &[u8], worker_id: &str, signature: &[u8]) -> bool {
    verify(SERVER_CONTEXT, public_key, worker_nonce, worker_id, signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_response() {
        let worker = Identity::generate();
        let restored = Identity::from_pkcs8(worker.pkcs8()).unwrap();
        assert_eq!(worker.public_key(), restored.public_key());

        let nonce = [7u8; 32];
        let sig = worker.sign_as_worker(&nonce, "wrk_1");
        assert!(verify_worker(&worker.public_key(), &nonce, "wrk_1", &sig));
        // Wrong id, wrong nonce, wrong direction, wrong key all fail.
        assert!(!verify_worker(&worker.public_key(), &nonce, "wrk_2", &sig));
        assert!(!verify_worker(&worker.public_key(), &[8u8; 32], "wrk_1", &sig));
        assert!(!verify_server(&worker.public_key(), &nonce, "wrk_1", &sig));
        assert!(!verify_worker(&Identity::generate().public_key(), &nonce, "wrk_1", &sig));
    }

    #[test]
    fn release_signatures_bind_every_field() {
        let server = Identity::generate();
        let sig = server.sign_release("linux-x86_64", "0.3.0", 1700, "abc123");
        assert!(verify_release(&server.public_key(), "linux-x86_64", "0.3.0", 1700, "abc123", &sig));
        assert!(!verify_release(&server.public_key(), "linux-aarch64", "0.3.0", 1700, "abc123", &sig));
        assert!(!verify_release(&server.public_key(), "linux-x86_64", "0.3.1", 1700, "abc123", &sig));
        assert!(!verify_release(&server.public_key(), "linux-x86_64", "0.3.0", 1701, "abc123", &sig));
        assert!(!verify_release(&server.public_key(), "linux-x86_64", "0.3.0", 1700, "abc124", &sig));
        assert!(!verify_release(&Identity::generate().public_key(), "linux-x86_64", "0.3.0", 1700, "abc123", &sig));
        // Fields cannot be shifted into each other.
        let sig = server.sign_release("a", "b\nc", 1, "d");
        assert!(!verify_release(&server.public_key(), "a", "b\nc", 1, "d", &sig));
    }
}
