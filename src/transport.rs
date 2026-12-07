//! TLS 1.3 with a self-signed device certificate.
//!
//! The handshake still checks the certificate signature, so a peer must hold
//! the private key for the certificate it presents. Name checks are replaced
//! by the pinned SHA-256 fingerprint.

use crate::identity::{fingerprint, Identity};
use anyhow::{anyhow, Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use rustls::{ClientConfig, ServerConfig};
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

pub type ServerStream = tokio_rustls::server::TlsStream<TcpStream>;
pub type ClientStream = tokio_rustls::client::TlsStream<TcpStream>;

pub fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>> {
    install_crypto();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("tls protocol versions")?
        .with_client_cert_verifier(Arc::new(AllowAnyClientCert))
        .with_single_cert(vec![cert], key)
        .context("server certificate")?;
    Ok(Arc::new(config))
}

pub fn client_config(identity: &Identity, expected: Option<[u8; 32]>) -> Result<Arc<ClientConfig>> {
    install_crypto();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("tls protocol versions")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServerCert { expected }))
        .with_client_auth_cert(vec![cert], key)
        .context("client certificate")?;
    Ok(Arc::new(config))
}

pub async fn accept(tcp: TcpStream, identity: &Identity) -> Result<(ServerStream, [u8; 32])> {
    tcp.set_nodelay(true).ok();
    let acceptor = TlsAcceptor::from(server_config(identity)?);
    let stream = acceptor.accept(tcp).await.context("tls accept")?;
    let fp = peer_fingerprint(stream.get_ref().1.peer_certificates())?;
    Ok((stream, fp))
}

pub async fn connect(
    tcp: TcpStream,
    identity: &Identity,
    expected: Option<[u8; 32]>,
) -> Result<(ClientStream, [u8; 32])> {
    tcp.set_nodelay(true).ok();
    let connector = TlsConnector::from(client_config(identity, expected)?);
    let name = ServerName::try_from("reach.local").map_err(|err| anyhow!("{err}"))?;
    let stream = connector.connect(name, tcp).await.context("tls connect")?;
    let fp = peer_fingerprint(stream.get_ref().1.peer_certificates())?;
    if let Some(expected) = expected {
        if fp != expected {
            anyhow::bail!("certificate pin mismatch");
        }
    }
    Ok((stream, fp))
}

fn peer_fingerprint(certs: Option<&[CertificateDer<'_>]>) -> Result<[u8; 32]> {
    let cert = certs
        .and_then(|certs| certs.first())
        .context("peer did not present a certificate")?;
    Ok(fingerprint(cert.as_ref()))
}

#[derive(Debug)]
struct AllowAnyClientCert;

impl ClientCertVerifier for AllowAnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("tls 1.2 is disabled".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct PinnedServerCert {
    expected: Option<[u8; 32]>,
}

impl ServerCertVerifier for PinnedServerCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let presented = fingerprint(end_entity.as_ref());
        if let Some(expected) = self.expected {
            if presented != expected {
                return Err(Error::General("certificate pin mismatch".into()));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("tls 1.2 is disabled".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
