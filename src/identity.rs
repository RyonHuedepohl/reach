//! Device identity and the pinned-peer store.
//!
//! The private key stays in the app data directory. Peers are remembered by
//! the SHA-256 fingerprint of the certificate they present during TLS.

use crate::proto::{sanitize_name, MAX_NAME_LEN};
use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustDecision {
    Trusted,
    Unknown,
    PinMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedPeer {
    pub device_id: [u8; 16],
    pub name: String,
    pub fingerprint: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct Identity {
    pub device_id: [u8; 16],
    pub name: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub trusted: Vec<TrustedPeer>,
    path: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct IdentityFile {
    device_id: String,
    name: String,
    cert_der_b64: String,
    key_der_b64: String,
    trusted: Vec<TrustedPeerFile>,
}

#[derive(Serialize, Deserialize)]
struct TrustedPeerFile {
    device_id: String,
    name: String,
    fingerprint: String,
}

impl Identity {
    pub fn load_or_create(dir: &Path, name_override: Option<String>) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("identity.json");
        let mut identity = if path.exists() {
            Self::load(&path)?
        } else {
            Self::generate(path)?
        };
        if let Some(name) = name_override {
            identity.set_name(name)?;
        }
        Ok(identity)
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint(&self.cert_der)
    }

    pub fn authorize(&self, device_id: [u8; 16], presented: [u8; 32]) -> TrustDecision {
        match self.trusted.iter().find(|peer| peer.device_id == device_id) {
            Some(peer) if peer.fingerprint == presented => TrustDecision::Trusted,
            Some(_) => TrustDecision::PinMismatch,
            None => TrustDecision::Unknown,
        }
    }

    pub fn pinned_fingerprint(&self, device_id: [u8; 16]) -> Option<[u8; 32]> {
        self.trusted
            .iter()
            .find(|peer| peer.device_id == device_id)
            .map(|peer| peer.fingerprint)
    }

    pub fn trust(&mut self, device_id: [u8; 16], name: &str, presented: [u8; 32]) -> Result<()> {
        let name = sanitize_name(name);
        if let Some(existing) = self.trusted.iter_mut().find(|peer| peer.device_id == device_id) {
            if existing.fingerprint != presented {
                bail!("refusing to replace a pinned certificate");
            }
            existing.name = name;
        } else {
            self.trusted.push(TrustedPeer {
                device_id,
                name,
                fingerprint: presented,
            });
        }
        self.save()
    }

    pub fn set_name(&mut self, name: String) -> Result<()> {
        self.name = sanitize_name(&name);
        self.save()
    }

    fn generate(path: PathBuf) -> Result<Self> {
        let device_id = uuid::Uuid::new_v4().into_bytes();
        let (cert_der, key_der) = generate_cert(&device_id)?;
        let identity = Self {
            device_id,
            name: machine_name(),
            cert_der,
            key_der,
            trusted: Vec::new(),
            path,
        };
        identity.save()?;
        Ok(identity)
    }

    fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let file: IdentityFile = serde_json::from_str(&text).context("parsing identity.json")?;
        let cert_der = BASE64.decode(file.cert_der_b64.trim()).context("identity certificate")?;
        let key_der = BASE64.decode(file.key_der_b64.trim()).context("identity key")?;
        if cert_der.is_empty() || key_der.is_empty() {
            bail!("identity file is missing a certificate or key");
        }
        let mut trusted = Vec::new();
        for peer in file.trusted {
            trusted.push(TrustedPeer {
                device_id: parse_id(&peer.device_id)?,
                name: sanitize_name(&peer.name),
                fingerprint: parse_fingerprint(&peer.fingerprint)?,
            });
        }
        Ok(Self {
            device_id: parse_id(&file.device_id)?,
            name: sanitize_name(&file.name),
            cert_der,
            key_der,
            trusted,
            path: path.to_path_buf(),
        })
    }

    fn save(&self) -> Result<()> {
        let file = IdentityFile {
            device_id: hex::encode(self.device_id),
            name: self.name.chars().take(MAX_NAME_LEN).collect(),
            cert_der_b64: BASE64.encode(&self.cert_der),
            key_der_b64: BASE64.encode(&self.key_der),
            trusted: self
                .trusted
                .iter()
                .map(|peer| TrustedPeerFile {
                    device_id: hex::encode(peer.device_id),
                    name: peer.name.clone(),
                    fingerprint: hex::encode(peer.fingerprint),
                })
                .collect(),
        };
        let text = serde_json::to_string_pretty(&file)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("replacing {}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

pub fn fingerprint(der: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(der);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn fingerprint_full(bytes: &[u8]) -> String {
    hex::encode(bytes)
        .as_bytes()
        .chunks(4)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn fingerprint_short(bytes: &[u8]) -> String {
    let shown = if bytes.len() >= 8 { &bytes[..8] } else { bytes };
    hex::encode(shown)
        .as_bytes()
        .chunks(2)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

fn generate_cert(device_id: &[u8; 16]) -> Result<(Vec<u8>, Vec<u8>)> {
    let key_pair = rcgen::KeyPair::generate().context("generating device key")?;
    let label = format!("reach-{}", hex::encode(&device_id[..4]));
    let mut params = rcgen::CertificateParams::new(vec![format!("{label}.local")])
        .context("certificate parameters")?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, &label);
    params.not_before = rcgen::date_time_ymd(2024, 1, 1);
    params.not_after = rcgen::date_time_ymd(2035, 12, 31);
    params.extended_key_usages = vec![
        rcgen::ExtendedKeyUsagePurpose::ServerAuth,
        rcgen::ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let cert = params.self_signed(&key_pair).context("self-signing certificate")?;
    Ok((cert.der().to_vec(), key_pair.serialize_der()))
}

fn machine_name() -> String {
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Reach".to_string());
    sanitize_name(&name)
}

fn parse_id(text: &str) -> Result<[u8; 16]> {
    let bytes = hex::decode(text.trim()).context("device id")?;
    if bytes.len() != 16 {
        bail!("device id must be 16 bytes");
    }
    let mut id = [0u8; 16];
    id.copy_from_slice(&bytes);
    Ok(id)
}

fn parse_fingerprint(text: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(text.trim()).context("fingerprint")?;
    if bytes.len() != 32 {
        bail!("fingerprint must be 32 bytes");
    }
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(&bytes);
    Ok(fingerprint)
}

pub fn data_dir_from(override_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir;
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("reach");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("reach");
    }
    PathBuf::from("reach-data")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_peer_is_not_trusted_until_pinned() {
        let dir = std::env::temp_dir().join(format!("reach-id-{}", uuid::Uuid::new_v4()));
        let mut identity = Identity::load_or_create(&dir, Some("Host".into())).unwrap();
        let peer = [9u8; 16];
        let fp = [4u8; 32];
        assert_eq!(identity.authorize(peer, fp), TrustDecision::Unknown);
        identity.trust(peer, "Mac", fp).unwrap();
        assert_eq!(identity.authorize(peer, fp), TrustDecision::Trusted);
        assert_eq!(identity.authorize(peer, [5u8; 32]), TrustDecision::PinMismatch);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn trust_survives_reload() {
        let dir = std::env::temp_dir().join(format!("reach-id-{}", uuid::Uuid::new_v4()));
        let mut identity = Identity::load_or_create(&dir, None).unwrap();
        let fp = identity.fingerprint();
        identity.trust([1u8; 16], "Other", [2u8; 32]).unwrap();
        let mut loaded = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(loaded.fingerprint(), fp);
        assert_eq!(loaded.authorize([1u8; 16], [2u8; 32]), TrustDecision::Trusted);
        assert!(loaded.trust([1u8; 16], "Other", [3u8; 32]).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
