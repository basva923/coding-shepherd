//! TLS trust for the link to the orchestrator: the public web PKI (built in,
//! so it works on minimal systems) plus the machine's own CA bundle, so a
//! server with a certificate from a private or company CA is trusted once
//! that CA is installed on the machine. `SSL_CERT_FILE` overrides the bundle.

use rustls::pki_types::CertificateDer;
use shepherd_protocol::enc;
use std::sync::{Arc, OnceLock};

/// Where Linux distributions keep the system CA bundle (the same list Go uses).
const BUNDLES: [&str; 5] = [
    "/etc/ssl/certs/ca-certificates.crt",                // Debian, Ubuntu, Arch, Gentoo
    "/etc/pki/tls/certs/ca-bundle.crt",                  // Fedora, RHEL
    "/etc/ssl/ca-bundle.pem",                            // openSUSE
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem", // CentOS, RHEL 7
    "/etc/ssl/cert.pem",                                 // Alpine
];

/// The certificates in a PEM file, as DER. Anything else in the file is skipped.
pub fn pem_certificates(pem: &str) -> Vec<Vec<u8>> {
    let mut certs = Vec::new();
    let mut body: Option<String> = None;
    for line in pem.lines().map(str::trim) {
        match line {
            "-----BEGIN CERTIFICATE-----" => body = Some(String::new()),
            "-----END CERTIFICATE-----" => {
                if let Some(der) = body.take().and_then(|b| enc::unb64(&b)) {
                    certs.push(der);
                }
            }
            _ => {
                if let Some(body) = body.as_mut() {
                    body.push_str(line);
                }
            }
        }
    }
    certs
}

fn system_certificates() -> Vec<Vec<u8>> {
    let explicit = std::env::var("SSL_CERT_FILE").ok().filter(|p| !p.is_empty());
    let paths: Vec<String> = match explicit {
        Some(path) => vec![path],
        None => BUNDLES.iter().map(|p| p.to_string()).collect(),
    };
    paths.iter().find_map(|path| std::fs::read_to_string(path).ok()).map(|pem| pem_certificates(&pem)).unwrap_or_default()
}

/// The client configuration for every connection, built once.
/// Installs the process-wide rustls crypto provider (idempotent; an error only
/// means one is already installed). rustls 0.23.48 deprecates `ring` because it
/// lacks post-quantum key exchange; its replacement, aws-lc-rs, needs a C/CMake
/// toolchain that the static cross builds avoid, so `ring` stays for now.
#[allow(deprecated)]
pub fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let (added, _ignored) = roots.add_parsable_certificates(system_certificates().into_iter().map(CertificateDer::from));
            shepherd_protocol::debug!("trusting {added} certificates from the system CA bundle");
            Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_certificates_from_pem() {
        let pem = "junk\n-----BEGIN CERTIFICATE-----\naGVs\nbG8=\n-----END CERTIFICATE-----\n\
                   -----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n\
                   -----BEGIN CERTIFICATE-----\r\nd29y\r\nbGQ=\r\n-----END CERTIFICATE-----\r\n\
                   -----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_certificates(pem), vec![b"hello".to_vec(), b"world".to_vec()]);
    }

    #[test]
    fn trusts_the_web_pki_and_the_system_bundle() {
        install_crypto();
        // Building must work whether or not this machine has a bundle.
        let _ = client_config();
    }
}
