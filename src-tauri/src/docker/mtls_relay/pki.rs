use crate::contracts::{KeelError, KeelResult};
use base64::Engine as _;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use secrecy::{ExposeSecret as _, SecretString};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

/// Timeout for dialing and completing the mTLS handshake against loopback WSL2 relays.
pub const MTLS_DIAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Ephemeral per-boot mTLS PKI material generated in pure Rust on Windows.
///
/// The private server key stays in [`SecretString`] and is delivered exclusively via
/// stdin pipes (never CLI arguments or logs).
pub struct MtlsMaterial {
    ca_cert_pem: String,
    server_cert_pem: String,
    server_key_pem: SecretString,
    client_config: Arc<ClientConfig>,
    #[cfg(test)]
    server_config: Arc<rustls::ServerConfig>,
    #[cfg(test)]
    ca_cert_der: CertificateDer<'static>,
}

impl std::fmt::Debug for MtlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MtlsMaterial")
            .field("ca_cert_pem_len", &self.ca_cert_pem.len())
            .field("server_cert_pem_len", &self.server_cert_pem.len())
            .finish_non_exhaustive()
    }
}

impl MtlsMaterial {
    /// Generates a fresh ephemeral ECDSA P-256 CA, server cert (`127.0.0.1` / `localhost`),
    /// and client cert (`keel-windows-client`) with strict `rustls` verification.
    pub fn generate() -> KeelResult<Self> {
        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating CA key",
                err.to_string(),
            )
        })?;
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CERT_FAILED",
                "Failed building CA params",
                err.to_string(),
            )
        })?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let mut ca_dn = DistinguishedName::new();
        ca_dn.push(DnType::CommonName, "Keel Ephemeral Relay CA");
        ca_params.distinguished_name = ca_dn;
        let ca_cert = ca_params.self_signed(&ca_key).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CERT_FAILED",
                "Failed self-signing CA",
                err.to_string(),
            )
        })?;

        let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating server key",
                err.to_string(),
            )
        })?;
        let mut server_params =
            CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CERT_FAILED",
                        "Failed building server cert params",
                        err.to_string(),
                    )
                })?;
        server_params.is_ca = IsCa::NoCa;
        server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let mut server_dn = DistinguishedName::new();
        server_dn.push(DnType::CommonName, "127.0.0.1");
        server_params.distinguished_name = server_dn;
        let server_cert = server_params
            .signed_by(&server_key, &ca_cert, &ca_key)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed signing server certificate",
                    err.to_string(),
                )
            })?;

        let client_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating client key",
                err.to_string(),
            )
        })?;
        let mut client_params = CertificateParams::new(vec!["keel-windows-client".to_string()])
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed building client cert params",
                    err.to_string(),
                )
            })?;
        client_params.is_ca = IsCa::NoCa;
        client_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let mut client_dn = DistinguishedName::new();
        client_dn.push(DnType::CommonName, "keel-windows-client");
        client_params.distinguished_name = client_dn;
        let client_cert = client_params
            .signed_by(&client_key, &ca_cert, &ca_key)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed signing client certificate",
                    err.to_string(),
                )
            })?;

        let ca_cert_der = CertificateDer::from(ca_cert.der().to_vec());
        let mut root_store = RootCertStore::empty();
        root_store.add(ca_cert_der.clone()).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CONFIG_FAILED",
                "Failed adding ephemeral CA to root store",
                err.to_string(),
            )
        })?;

        let client_cert_der = CertificateDer::from(client_cert.der().to_vec());
        let client_key_der =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(client_key.serialize_der()));
        let mut client_config = ClientConfig::builder()
            .with_root_certificates(root_store.clone())
            .with_client_auth_cert(vec![client_cert_der], client_key_der)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CONFIG_FAILED",
                    "Failed configuring mTLS client certificate",
                    err.to_string(),
                )
            })?;
        // socat 1.8.x + OpenSSL 3.3 (verify=1) does not initialize SSL_CTX session_id_context;
        // disabling client resumption prevents AlertReceived(InternalError) on subsequent dials.
        client_config.resumption = rustls::client::Resumption::disabled();

        #[cfg(test)]
        let server_config = {
            let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(root_store))
                .build()
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CONFIG_FAILED",
                        "Failed building mTLS client verifier",
                        err.to_string(),
                    )
                })?;
            let server_cert_der = CertificateDer::from(server_cert.der().to_vec());
            let server_key_der =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));
            rustls::ServerConfig::builder()
                .with_client_cert_verifier(verifier)
                .with_single_cert(vec![server_cert_der], server_key_der)
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CONFIG_FAILED",
                        "Failed configuring mTLS server cert",
                        err.to_string(),
                    )
                })?
        };

        Ok(Self {
            ca_cert_pem: ca_cert.pem(),
            server_cert_pem: server_cert.pem(),
            server_key_pem: SecretString::from(server_key.serialize_pem()),
            client_config: Arc::new(client_config),
            #[cfg(test)]
            server_config: Arc::new(server_config),
            #[cfg(test)]
            ca_cert_der,
        })
    }

    /// Returns the client [`ClientConfig`] configured with ephemeral CA trust and client auth.
    pub fn client_config(&self) -> Arc<ClientConfig> {
        Arc::clone(&self.client_config)
    }

    /// Encodes CA cert, server cert, and server private key as three single-line base64 values
    /// suitable for piping over `stdin` to the WSL2 relay bootstrapper.
    pub fn stdin_pem_payload(&self) -> SecretString {
        let b64 = base64::engine::general_purpose::STANDARD;
        let ca = b64.encode(self.ca_cert_pem.as_bytes());
        let cert = b64.encode(self.server_cert_pem.as_bytes());
        let key = b64.encode(self.server_key_pem.expose_secret().as_bytes());
        SecretString::from(format!("{ca}\n{cert}\n{key}\n"))
    }
}

#[cfg(test)]
impl MtlsMaterial {
    pub(crate) fn server_config(&self) -> Arc<rustls::ServerConfig> {
        Arc::clone(&self.server_config)
    }

    pub(crate) fn ca_cert_der(&self) -> CertificateDer<'static> {
        self.ca_cert_der.clone()
    }
}

/// Dialer handle for an active persistent mTLS relay on `127.0.0.1:<port>`.
#[derive(Clone)]
pub struct MtlsRelayEndpoint {
    generation: u64,
    port: u16,
    connector: TlsConnector,
}

impl std::fmt::Debug for MtlsRelayEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MtlsRelayEndpoint")
            .field("generation", &self.generation)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl MtlsRelayEndpoint {
    /// Creates an mTLS endpoint targeting `127.0.0.1:<port>` for the given relay generation.
    pub fn new(generation: u64, port: u16, client_config: Arc<ClientConfig>) -> Self {
        Self {
            generation,
            port,
            connector: TlsConnector::from(client_config),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Connects to `127.0.0.1:<port>` and performs the mutual TLS handshake within [`MTLS_DIAL_TIMEOUT`].
    pub async fn connect(&self) -> std::io::Result<TlsStream<TcpStream>> {
        let tcp = tokio::time::timeout(
            MTLS_DIAL_TIMEOUT,
            TcpStream::connect(("127.0.0.1", self.port)),
        )
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "mTLS relay TCP connect timed out",
            )
        })??;
        let _ = tcp.set_nodelay(true);
        let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
        tokio::time::timeout(MTLS_DIAL_TIMEOUT, self.connector.connect(server_name, tcp))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "mTLS relay TLS handshake timed out",
                )
            })?
    }
}
