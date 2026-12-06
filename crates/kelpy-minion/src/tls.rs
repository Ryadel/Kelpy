//! The minion's certificate. MCP clients trust a CA from a file and none pins a fingerprint, so by default the minion
//! has a CA of its own, made once and kept in `data/` (its key readable only by the owner), which signs a certificate
//! for the name each client connects by, when it connects: a client trusts the CA once, and reaches the minion by any
//! name. A client that connects by address names none: its certificate holds the address the connection came to and
//! those known (`--minion-name` adds one the minion cannot see, such as a public address behind NAT). The owner may
//! give a certificate instead (`--minion-cert`, `--minion-key`), for clients that trust only public CAs.

use std::collections::HashMap;
use std::net::{IpAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kelpy_common::lock;
use kelpy_core::private_file;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use ring::digest::{SHA256, digest};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::MinionError;

/// The CA's files in the data folder.
const CA_KEY: &str = "minion-ca.key";
const CA_CERT: &str = "minion-ca.pem";

/// How long the CA and each certificate it signs are valid.
const CA_YEARS: u64 = 10;
const LEAF_DAYS: u64 = 397;

/// The most certificates kept, one per name clients connected by: past it they are made again. Anyone who reaches
/// the port can ask for a name, before the token is checked.
const MAX_SIGNED: usize = 64;

/// The minion's TLS setup, and what the interfaces show of it.
pub struct Certificate {
    pub tls: Arc<Tls>,
    /// The minion's own CA, as PEM, for clients to trust; none with the owner's certificate.
    pub ca_pem: Option<String>,
    /// The SHA-256 fingerprint of the CA (or of the owner's certificate), in colon-separated hex, as
    /// `openssl x509 -noout -fingerprint -sha256` shows it.
    pub fingerprint: String,
    /// The names and addresses the certificate is valid for.
    pub names: Vec<String>,
}

/// How the minion answers a TLS handshake.
pub enum Tls {
    /// The owner's certificate, whatever the client asks.
    Fixed(Arc<rustls::ServerConfig>),
    /// A certificate signed by the minion's CA for the name the client asks.
    Signed(Box<Signer>),
}

pub struct Signer {
    issuer: Issuer<'static, KeyPair>,
    ca_der: CertificateDer<'static>,
    /// The key of every certificate signed in this start.
    key: KeyPair,
    /// The names and addresses known, for clients that connect by address.
    names: Vec<String>,
    signed: Mutex<HashMap<String, Arc<rustls::ServerConfig>>>,
}

impl Tls {
    /// The setup for a client that asks for `server_name` (its SNI: none when it connects by address), on a
    /// connection that came to `local`.
    pub fn config_for(
        &self,
        server_name: Option<&str>,
        local: Option<IpAddr>,
    ) -> Result<Arc<rustls::ServerConfig>, MinionError> {
        let signer = match self {
            Self::Fixed(config) => return Ok(Arc::clone(config)),
            Self::Signed(signer) => signer,
        };
        let names = match server_name {
            Some(name) => vec![name.to_ascii_lowercase()],
            None => {
                let mut names = signer.names.clone();
                if let Some(local) = local.map(|local| local.to_canonical().to_string())
                    && !names.contains(&local)
                {
                    names.insert(0, local);
                }
                names
            }
        };
        let key = names.join(" ");
        if let Some(config) = lock(&signer.signed).get(&key) {
            return Ok(Arc::clone(config));
        }
        let config = signer.sign(names)?;
        let mut signed = lock(&signer.signed);
        if signed.len() >= MAX_SIGNED {
            signed.clear();
        }
        signed.insert(key, Arc::clone(&config));
        Ok(config)
    }
}

impl Signer {
    /// A certificate valid for `names`, signed by the minion's CA.
    fn sign(&self, names: Vec<String>) -> Result<Arc<rustls::ServerConfig>, MinionError> {
        let mut params = CertificateParams::new(names)?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, kelpy_common::host_name());
        params.distinguished_name = name;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let now = std::time::SystemTime::now();
        params.not_before = (now - Duration::from_secs(60 * 60)).into();
        params.not_after = (now + Duration::from_secs(LEAF_DAYS * 24 * 60 * 60)).into();
        let leaf = params.signed_by(&self.key, &self.issuer)?;
        let key = PrivateKeyDer::try_from(self.key.serialize_der())
            .map_err(|error| MinionError::Certificate(error.to_owned()))?;
        server_config(vec![leaf.der().clone(), self.ca_der.clone()], key)
    }
}

/// The minion's own CA, made in `data_dir` if missing, which signs a certificate for each name clients connect by;
/// `names` are those known, shown and given to clients that connect by address.
pub fn ours(data_dir: &Path, names: Vec<String>) -> Result<Certificate, MinionError> {
    let (ca_key, ca_pem) = ca(data_dir)?;
    let ca_der = CertificateDer::from_pem_slice(ca_pem.as_bytes())
        .map_err(|error| MinionError::Certificate(format!("the minion's CA: {error}")))?;
    let fingerprint = fingerprint(&ca_der);
    let signer = Signer {
        issuer: Issuer::new(ca_params(&ca_key)?, ca_key),
        ca_der,
        key: KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?,
        names: names.clone(),
        signed: Mutex::default(),
    };
    // Signed once now, so that a CA or a name that cannot be signed fails the start rather than each connection.
    signer.sign(names.clone())?;
    Ok(Certificate {
        tls: Arc::new(Tls::Signed(Box::new(signer))),
        ca_pem: Some(ca_pem),
        fingerprint,
        names,
    })
}

/// The owner's certificate chain and key, from PEM files.
pub fn theirs(cert: &Path, key: &Path) -> Result<Certificate, MinionError> {
    let read = |path: &Path| {
        std::fs::read(path).map_err(|error| {
            MinionError::Certificate(format!("cannot read {}: {error}", path.display()))
        })
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&read(cert)?)
        .collect::<Result<_, _>>()
        .map_err(|error| MinionError::Certificate(format!("{}: {error}", cert.display())))?;
    let first = chain
        .first()
        .ok_or_else(|| MinionError::Certificate(format!("no certificate in {}", cert.display())))?;
    let fingerprint = fingerprint(first);
    let key = PrivateKeyDer::from_pem_slice(&read(key)?)
        .map_err(|error| MinionError::Certificate(format!("{}: {error}", key.display())))?;
    Ok(Certificate {
        tls: Arc::new(Tls::Fixed(server_config(chain, key)?)),
        ca_pem: None,
        fingerprint,
        names: Vec::new(),
    })
}

/// The names and addresses a client may use to reach this computer: its host name, the loopback ones, the address
/// it goes out from, and the `extra` ones given.
pub fn names(extra: &[String]) -> Vec<String> {
    let mut names = vec![
        kelpy_common::host_name(),
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    // Connecting a UDP socket sends nothing: it only picks the address the system would go out from.
    let outgoing = |bind: &str, to: &str| -> Option<IpAddr> {
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(to).ok()?;
        Some(socket.local_addr().ok()?.ip())
    };
    names.extend(
        [
            outgoing("0.0.0.0:0", "192.0.2.1:9"),
            outgoing("[::]:0", "[2001:db8::1]:9"),
        ]
        .into_iter()
        .flatten()
        .filter(|address| !address.is_unspecified() && !address.is_loopback())
        .map(|address| address.to_string()),
    );
    names.extend(extra.iter().map(|name| name.trim().to_owned()));
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| !name.is_empty() && seen.insert(name.to_ascii_lowercase()));
    names
}

/// The CA's key and certificate, made and written if missing.
fn ca(data_dir: &Path) -> Result<(KeyPair, String), MinionError> {
    let (key_path, cert_path) = (data_dir.join(CA_KEY), data_dir.join(CA_CERT));
    if let (Ok(key), Ok(cert)) = (
        std::fs::read_to_string(&key_path),
        std::fs::read_to_string(&cert_path),
    ) {
        let key = KeyPair::from_pem(&key)?;
        return Ok((key, cert));
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let cert = ca_params(&key)?.self_signed(&key)?.pem();
    private_file::write(&key_path, key.serialize_pem().as_bytes())?;
    std::fs::write(&cert_path, cert.as_bytes())?;
    Ok((key, cert))
}

/// The CA's parameters: its name comes from its key, so that it is the same each time the key is read again, and
/// differs between minions.
fn ca_params(key: &KeyPair) -> Result<CertificateParams, MinionError> {
    let id: String = digest(&SHA256, key.public_key_raw())
        .as_ref()
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, format!("Kelpy minion CA {id}"));
    name.push(DnType::OrganizationName, "Kelpy");
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // Fixed dates: the CA read again must be the CA written.
    params.not_before = rcgen::date_time_ymd(2026, 1, 1);
    params.not_after = rcgen::date_time_ymd(2026 + CA_YEARS as i32, 1, 1);
    Ok(params)
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<rustls::ServerConfig>, MinionError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| MinionError::Certificate(error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|error| MinionError::Certificate(error.to_string()))?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// A certificate's SHA-256 fingerprint, in colon-separated hex.
fn fingerprint(certificate: &CertificateDer<'_>) -> String {
    use std::fmt::Write;
    let hash = digest(&SHA256, certificate.as_ref());
    let mut hex = String::new();
    for (index, byte) in hash.as_ref().iter().enumerate() {
        if index > 0 {
            hex.push(':');
        }
        let _ = write!(hex, "{byte:02X}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ca_is_made_once_and_signs_a_certificate_for_the_names() {
        let folder = tempfile::tempdir().unwrap();
        let names = vec!["minion.example".to_owned(), "192.0.2.10".to_owned()];
        let first = ours(folder.path(), names.clone()).unwrap();
        let again = ours(folder.path(), names).unwrap();
        assert_eq!(first.ca_pem, again.ca_pem);
        assert_eq!(first.fingerprint, again.fingerprint);
        assert_eq!(first.fingerprint.len(), 32 * 3 - 1);
        assert!(
            first
                .ca_pem
                .unwrap()
                .starts_with("-----BEGIN CERTIFICATE-----")
        );
        // A certificate for the name asked, and for the address the connection came to with the known ones.
        let tls = &first.tls;
        let asked = tls.config_for(Some("Server.Example"), None).unwrap();
        assert!(Arc::ptr_eq(
            &asked,
            &tls.config_for(Some("server.example"), None).unwrap()
        ));
        let by_address = tls
            .config_for(None, Some("::ffff:192.0.2.20".parse().unwrap()))
            .unwrap();
        assert!(!Arc::ptr_eq(&asked, &by_address));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(folder.path().join(CA_KEY))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
    }

    #[test]
    fn the_names_hold_the_host_and_loopback_once() {
        let names = names(&["Extra.example".into(), "extra.example".into(), " ".into()]);
        assert!(names.contains(&"localhost".to_owned()));
        assert!(names.contains(&"127.0.0.1".to_owned()));
        assert_eq!(
            names
                .iter()
                .filter(|name| name.eq_ignore_ascii_case("extra.example"))
                .count(),
            1
        );
        assert!(!names.iter().any(|name| name.trim().is_empty()));
    }
}
