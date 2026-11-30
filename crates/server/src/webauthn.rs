//! WebAuthn (passkey) verification, implemented directly on top of `ring`.
//!
//! Scope: exactly what a passkey-only login needs.
//! - Registration with attestation conveyance "none": we establish *which
//!   key* was created, not who manufactured the authenticator, so the
//!   attestation statement is not evaluated.
//! - Assertions with user verification required.
//! - Algorithms ES256 (P-256), EdDSA (Ed25519) and RS256, which covers every
//!   platform and roaming authenticator in practical use.
//!
//! The checks follow the W3C WebAuthn Level 2 verification procedures
//! (§7.1 and §7.2); each one is commented where it is made.

use crate::cbor::{self, Cbor};
use ring::signature::{self, UnparsedPublicKey};
use serde_json::Value;
use shepherd_protocol::enc;

pub const ALG_ES256: i64 = -7;
pub const ALG_EDDSA: i64 = -8;
pub const ALG_RS256: i64 = -257;

const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED_CREDENTIAL: u8 = 0x40;

/// Who we are, from the browser's point of view.
#[derive(Debug, Clone)]
pub struct RelyingParty {
    /// The host name, e.g. `shepherd.example.com` or `localhost`.
    pub id: String,
    /// Scheme, host and non-default port, e.g. `https://shepherd.example.com`.
    pub origin: String,
}

#[derive(Debug, PartialEq)]
pub struct NewCredential {
    pub credential_id: Vec<u8>,
    pub algorithm: i64,
    /// ES256: 65-byte uncompressed point. EdDSA: 32-byte key.
    /// RS256: `u16 length || modulus || exponent`.
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

/// §7.1 steps 5–9 / §7.2 steps 11–14: the browser's statement about the
/// ceremony must match what we asked for.
fn check_client_data(rp: &RelyingParty, client_data_json: &[u8], expected_type: &str, challenge: &[u8]) -> Result<(), String> {
    let data: Value = serde_json::from_slice(client_data_json).map_err(|_| "client data is not valid JSON".to_owned())?;
    if data.get("type").and_then(Value::as_str) != Some(expected_type) {
        return Err("wrong ceremony type".into());
    }
    let sent = data.get("challenge").and_then(Value::as_str).and_then(enc::unb64).ok_or("client data has no challenge")?;
    if !enc::ct_eq(&sent, challenge) {
        return Err("challenge mismatch".into());
    }
    let origin = data.get("origin").and_then(Value::as_str).unwrap_or_default();
    if origin != rp.origin {
        return Err(format!(
            "this page was opened as {origin}, but the server is configured for {}. Open that address, or restart the server with --public-url {origin}",
            rp.origin
        ));
    }
    if data.get("crossOrigin").and_then(Value::as_bool) == Some(true) {
        return Err("cross-origin use is not allowed".into());
    }
    Ok(())
}

struct AuthData<'a> {
    flags: u8,
    sign_count: u32,
    /// Everything after the 37-byte header.
    rest: &'a [u8],
}

/// Parse the fixed header and check it was produced for us, with the user
/// present and verified (biometric or PIN).
fn check_auth_data<'a>(rp: &RelyingParty, auth_data: &'a [u8]) -> Result<AuthData<'a>, String> {
    if auth_data.len() < 37 {
        return Err("authenticator data is too short".into());
    }
    if !enc::ct_eq(&auth_data[..32], &enc::sha256(rp.id.as_bytes())) {
        return Err("the passkey belongs to a different site (relying party id mismatch)".into());
    }
    let flags = auth_data[32];
    if flags & FLAG_USER_PRESENT == 0 {
        return Err("user presence was not confirmed".into());
    }
    if flags & FLAG_USER_VERIFIED == 0 {
        return Err("user verification (biometric or PIN) is required".into());
    }
    let sign_count = u32::from_be_bytes(auth_data[33..37].try_into().expect("4 bytes"));
    Ok(AuthData { flags, sign_count, rest: &auth_data[37..] })
}

/// Convert a COSE_Key into the algorithm id and our storage format.
fn parse_cose_key(key: &Cbor) -> Result<(i64, Vec<u8>), String> {
    let int = |label: i64| key.get_int(label).and_then(Cbor::as_int);
    let bytes = |label: i64| key.get_int(label).and_then(Cbor::as_bytes);
    let (kty, alg) = (int(1).ok_or("key has no type")?, int(3).ok_or("key has no algorithm")?);
    match (kty, alg) {
        // EC2 / P-256
        (2, ALG_ES256) => {
            let (x, y) = (bytes(-2).ok_or("missing x")?, bytes(-3).ok_or("missing y")?);
            if int(-1) != Some(1) || x.len() != 32 || y.len() != 32 {
                return Err("unsupported elliptic curve".into());
            }
            Ok((alg, [&[0x04][..], x, y].concat()))
        }
        // OKP / Ed25519
        (1, ALG_EDDSA) => {
            let x = bytes(-2).ok_or("missing x")?;
            if int(-1) != Some(6) || x.len() != 32 {
                return Err("unsupported curve".into());
            }
            Ok((alg, x.to_vec()))
        }
        // RSA
        (3, ALG_RS256) => {
            let (n, e) = (bytes(-1).ok_or("missing modulus")?, bytes(-2).ok_or("missing exponent")?);
            if !(256..=1024).contains(&n.len()) || e.is_empty() || e.len() > 8 {
                return Err("unsupported RSA key size".into());
            }
            Ok((alg, [&(n.len() as u16).to_be_bytes()[..], n, e].concat()))
        }
        _ => Err(format!("unsupported key type {kty} / algorithm {alg}")),
    }
}

fn verify_signature(algorithm: i64, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    match algorithm {
        ALG_ES256 => UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, public_key).verify(message, signature).is_ok(),
        ALG_EDDSA => UnparsedPublicKey::new(&signature::ED25519, public_key).verify(message, signature).is_ok(),
        ALG_RS256 => {
            let Some((len, rest)) = public_key.split_first_chunk::<2>() else { return false };
            let n_len = u16::from_be_bytes(*len) as usize;
            if rest.len() <= n_len {
                return false;
            }
            let (n, e) = rest.split_at(n_len);
            signature::RsaPublicKeyComponents { n, e }.verify(&signature::RSA_PKCS1_2048_8192_SHA256, message, signature).is_ok()
        }
        _ => false,
    }
}

/// Verify the result of `navigator.credentials.create()`.
pub fn verify_registration(rp: &RelyingParty, challenge: &[u8], client_data_json: &[u8], attestation_object: &[u8]) -> Result<NewCredential, String> {
    check_client_data(rp, client_data_json, "webauthn.create", challenge)?;
    let (attestation, _) = cbor::decode(attestation_object).ok_or("attestation object is not valid CBOR")?;
    let auth_data = attestation.get_text("authData").and_then(Cbor::as_bytes).ok_or("attestation object has no authenticator data")?;
    let parsed = check_auth_data(rp, auth_data)?;
    if parsed.flags & FLAG_ATTESTED_CREDENTIAL == 0 {
        return Err("no credential was created".into());
    }
    // attestedCredentialData = aaguid(16) || idLength(2) || id || COSE key
    let rest = parsed.rest;
    if rest.len() < 18 {
        return Err("credential data is too short".into());
    }
    let id_len = u16::from_be_bytes([rest[16], rest[17]]) as usize;
    if id_len == 0 || id_len > 1023 || rest.len() < 18 + id_len {
        return Err("invalid credential id".into());
    }
    let credential_id = rest[18..18 + id_len].to_vec();
    let (cose_key, _) = cbor::decode(&rest[18 + id_len..]).ok_or("credential public key is not valid CBOR")?;
    let (algorithm, public_key) = parse_cose_key(&cose_key)?;
    Ok(NewCredential { credential_id, algorithm, public_key, sign_count: parsed.sign_count })
}

/// The stored half of a credential, as needed to check an assertion.
pub struct StoredKey<'a> {
    pub algorithm: i64,
    pub public_key: &'a [u8],
    pub sign_count: u32,
}

/// The browser's answer to `navigator.credentials.get()`.
pub struct Assertion<'a> {
    pub client_data_json: &'a [u8],
    pub authenticator_data: &'a [u8],
    pub signature: &'a [u8],
}

/// Verify an assertion against a stored credential. Returns the new
/// signature counter to store.
pub fn verify_assertion(rp: &RelyingParty, challenge: &[u8], assertion: &Assertion<'_>, key: &StoredKey<'_>) -> Result<u32, String> {
    check_client_data(rp, assertion.client_data_json, "webauthn.get", challenge)?;
    let parsed = check_auth_data(rp, assertion.authenticator_data)?;
    // §7.2 step 19–20: signature over authData || SHA-256(clientDataJSON).
    let message = [assertion.authenticator_data, &enc::sha256(assertion.client_data_json)[..]].concat();
    if !verify_signature(key.algorithm, key.public_key, &message, assertion.signature) {
        return Err("signature verification failed".into());
    }
    // §7.2 step 21: a counter that does not advance means the credential was
    // cloned. Synced passkeys always report zero, which is fine.
    if (parsed.sign_count != 0 || key.sign_count != 0) && parsed.sign_count <= key.sign_count {
        return Err("signature counter did not advance; the passkey may have been cloned".into());
    }
    Ok(parsed.sign_count)
}

#[cfg(test)]
pub mod testing {
    //! A software authenticator for tests.
    use super::*;
    use crate::cbor::encode;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    pub struct SoftAuthenticator {
        key: EcdsaKeyPair,
        pub credential_id: Vec<u8>,
        pub counter: u32,
    }

    impl SoftAuthenticator {
        pub fn new() -> Self {
            let rng = ring::rand::SystemRandom::new();
            let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
            let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, doc.as_ref(), &rng).unwrap();
            Self { key, credential_id: enc::random::<16>().to_vec(), counter: 0 }
        }

        pub fn client_data(kind: &str, challenge: &[u8], origin: &str) -> Vec<u8> {
            serde_json::json!({"type": kind, "challenge": enc::b64(challenge), "origin": origin, "crossOrigin": false}).to_string().into_bytes()
        }

        fn auth_data(&self, rp_id: &str, flags: u8, attested: bool) -> Vec<u8> {
            let mut data = enc::sha256(rp_id.as_bytes()).to_vec();
            data.push(flags | if attested { FLAG_ATTESTED_CREDENTIAL } else { 0 });
            data.extend(self.counter.to_be_bytes());
            if attested {
                let point = self.key.public_key().as_ref();
                data.extend([0u8; 16]);
                data.extend((self.credential_id.len() as u16).to_be_bytes());
                data.extend(&self.credential_id);
                data.extend(encode::to_vec(&Cbor::Map(vec![
                    (Cbor::Int(1), Cbor::Int(2)),
                    (Cbor::Int(3), Cbor::Int(ALG_ES256)),
                    (Cbor::Int(-1), Cbor::Int(1)),
                    (Cbor::Int(-2), Cbor::Bytes(point[1..33].to_vec())),
                    (Cbor::Int(-3), Cbor::Bytes(point[33..65].to_vec())),
                ])));
            }
            data
        }

        /// Returns `(clientDataJSON, attestationObject)`.
        pub fn create(&self, rp_id: &str, origin: &str, challenge: &[u8], flags: u8) -> (Vec<u8>, Vec<u8>) {
            let attestation = Cbor::Map(vec![
                (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
                (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
                (Cbor::Text("authData".into()), Cbor::Bytes(self.auth_data(rp_id, flags, true))),
            ]);
            (Self::client_data("webauthn.create", challenge, origin), encode::to_vec(&attestation))
        }

        /// Returns `(clientDataJSON, authenticatorData, signature)`.
        pub fn get(&mut self, rp_id: &str, origin: &str, challenge: &[u8], flags: u8) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            self.counter += 1;
            let client_data = Self::client_data("webauthn.get", challenge, origin);
            let auth_data = self.auth_data(rp_id, flags, false);
            let message = [&auth_data[..], &enc::sha256(&client_data)[..]].concat();
            let signature = self.key.sign(&ring::rand::SystemRandom::new(), &message).unwrap().as_ref().to_vec();
            (client_data, auth_data, signature)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::SoftAuthenticator;
    use super::*;

    const UP_UV: u8 = FLAG_USER_PRESENT | FLAG_USER_VERIFIED;

    fn rp() -> RelyingParty {
        RelyingParty { id: "localhost".into(), origin: "http://localhost:7700".into() }
    }

    #[test]
    fn full_ceremony() {
        let (rp, mut device) = (rp(), SoftAuthenticator::new());
        let challenge = enc::random::<32>();
        let (client_data, attestation) = device.create(&rp.id, &rp.origin, &challenge, UP_UV);
        let credential = verify_registration(&rp, &challenge, &client_data, &attestation).unwrap();
        assert_eq!(credential.credential_id, device.credential_id);
        assert_eq!((credential.algorithm, credential.public_key.len()), (ALG_ES256, 65));

        let challenge = enc::random::<32>();
        let (client_data, auth_data, sig) = device.get(&rp.id, &rp.origin, &challenge, UP_UV);
        let verify = |challenge: &[u8], auth: &[u8], sig: &[u8], count| {
            let assertion = Assertion { client_data_json: &client_data, authenticator_data: auth, signature: sig };
            verify_assertion(&rp, challenge, &assertion, &StoredKey { algorithm: credential.algorithm, public_key: &credential.public_key, sign_count: count })
        };
        assert_eq!(verify(&challenge, &auth_data, &sig, 0), Ok(1));
        // Replay with the stored counter already advanced is rejected.
        assert!(verify(&challenge, &auth_data, &sig, 1).unwrap_err().contains("counter"));
        // Wrong challenge, tampered data, tampered signature.
        assert!(verify(&enc::random::<32>(), &auth_data, &sig, 0).unwrap_err().contains("challenge"));
        let mut tampered = auth_data.clone();
        tampered[36] ^= 1;
        assert!(verify(&challenge, &tampered, &sig, 0).unwrap_err().contains("signature"));
        let mut bad_sig = sig.clone();
        *bad_sig.last_mut().unwrap() ^= 1;
        assert!(verify(&challenge, &auth_data, &bad_sig, 0).is_err());
        // A different key cannot produce a valid assertion.
        let other = SoftAuthenticator::new();
        let (_, other_attestation) = other.create(&rp.id, &rp.origin, &challenge, UP_UV);
        let other_key =
            verify_registration(&rp, &challenge, &SoftAuthenticator::client_data("webauthn.create", &challenge, &rp.origin), &other_attestation).unwrap();
        let assertion = Assertion { client_data_json: &client_data, authenticator_data: &auth_data, signature: &sig };
        assert!(verify_assertion(&rp, &challenge, &assertion, &StoredKey { algorithm: ALG_ES256, public_key: &other_key.public_key, sign_count: 0 }).is_err());
    }

    #[test]
    fn rejects_wrong_origin_site_type_and_missing_verification() {
        let (rp, mut device) = (rp(), SoftAuthenticator::new());
        let challenge = enc::random::<32>();

        // Phishing page: right rp id hash is impossible, and the origin differs.
        let (client_data, attestation) = device.create(&rp.id, "https://evil.example", &challenge, UP_UV);
        assert!(verify_registration(&rp, &challenge, &client_data, &attestation).unwrap_err().contains("evil.example"));
        let (client_data, attestation) = device.create("evil.example", &rp.origin, &challenge, UP_UV);
        assert!(verify_registration(&rp, &challenge, &client_data, &attestation).unwrap_err().contains("different site"));

        // User verification is mandatory.
        let (client_data, attestation) = device.create(&rp.id, &rp.origin, &challenge, FLAG_USER_PRESENT);
        assert!(verify_registration(&rp, &challenge, &client_data, &attestation).unwrap_err().contains("verification"));

        // An assertion cannot be passed off as a registration and vice versa.
        let (client_data, attestation) = device.create(&rp.id, &rp.origin, &challenge, UP_UV);
        let credential = verify_registration(&rp, &challenge, &client_data, &attestation).unwrap();
        let (_, auth_data, sig) = device.get(&rp.id, &rp.origin, &challenge, UP_UV);
        let wrong_type = Assertion { client_data_json: &client_data, authenticator_data: &auth_data, signature: &sig };
        let key = StoredKey { algorithm: ALG_ES256, public_key: &credential.public_key, sign_count: 0 };
        assert!(verify_assertion(&rp, &challenge, &wrong_type, &key).unwrap_err().contains("type"));

        // Garbage in, error out (never a panic).
        assert!(verify_registration(&rp, &challenge, b"{}", b"\xff\xff").is_err());
        assert!(verify_registration(&rp, &challenge, &client_data, &[0xa0]).is_err());
        let garbage = Assertion { client_data_json: b"not json", authenticator_data: &[], signature: &[] };
        assert!(verify_assertion(&rp, &challenge, &garbage, &StoredKey { algorithm: ALG_ES256, public_key: &[], sign_count: 0 }).is_err());
    }

    #[test]
    fn parses_other_key_types() {
        let ed = Cbor::Map(vec![
            (Cbor::Int(1), Cbor::Int(1)),
            (Cbor::Int(3), Cbor::Int(ALG_EDDSA)),
            (Cbor::Int(-1), Cbor::Int(6)),
            (Cbor::Int(-2), Cbor::Bytes(vec![9; 32])),
        ]);
        assert_eq!(parse_cose_key(&ed).unwrap(), (ALG_EDDSA, vec![9; 32]));
        let rsa = Cbor::Map(vec![
            (Cbor::Int(1), Cbor::Int(3)),
            (Cbor::Int(3), Cbor::Int(ALG_RS256)),
            (Cbor::Int(-1), Cbor::Bytes(vec![0xab; 256])),
            (Cbor::Int(-2), Cbor::Bytes(vec![1, 0, 1])),
        ]);
        let (alg, stored) = parse_cose_key(&rsa).unwrap();
        assert_eq!((alg, stored.len(), &stored[..2]), (ALG_RS256, 2 + 256 + 3, &[1u8, 0][..]));
        // Mismatched type/algorithm and unknown algorithms are refused.
        let odd = Cbor::Map(vec![(Cbor::Int(1), Cbor::Int(2)), (Cbor::Int(3), Cbor::Int(ALG_EDDSA))]);
        assert!(parse_cose_key(&odd).is_err());
        assert!(!verify_signature(-999, &[], b"m", b"s"));
        assert!(!verify_signature(ALG_RS256, &[0], b"m", b"s"));

        // Ed25519 assertions verify end to end.
        let identity = shepherd_protocol::sign::Identity::generate();
        let message = b"authdata-and-hash";
        let signature = ring::signature::Ed25519KeyPair::from_pkcs8(identity.pkcs8()).unwrap().sign(message);
        assert!(verify_signature(ALG_EDDSA, &identity.public_key(), message, signature.as_ref()));
    }
}
