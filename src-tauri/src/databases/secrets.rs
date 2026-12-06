use crate::contracts::{DbEngine, KeelError, KeelResult, SslMode};
use crate::docker::{KeyringSecretStore, RegistrySecretStore};
use secrecy::{ExposeSecret, SecretString};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

pub const DB_KEYRING_SERVICE_NAME: &str = "keel.database";
const KEYRING_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Formats the per-profile key stored in Windows Credential Manager (`keel/db/<profile-id>`).
pub fn db_keyring_account_key(profile_id: &str) -> String {
    format!("keel/db/{}", profile_id.trim())
}

/// Async secret-store adapter for database connection passwords.
///
/// Wraps `RegistrySecretStore` (Windows Credential Manager via `keyring` in production,
/// `InMemorySecretStore` in deterministic tests) so all blocking OS keychain I/O runs
/// on Tokio's blocking pool with a bounded timeout.
#[derive(Clone)]
pub struct DbSecretStore {
    backend: Arc<dyn RegistrySecretStore>,
}

impl fmt::Debug for DbSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbSecretStore")
            .field("backend", &"<redacted>")
            .finish()
    }
}

impl DbSecretStore {
    pub fn new_wincred() -> Self {
        Self {
            backend: Arc::new(KeyringSecretStore::new(DB_KEYRING_SERVICE_NAME)),
        }
    }

    pub fn with_backend(backend: Arc<dyn RegistrySecretStore>) -> Self {
        Self { backend }
    }

    /// Stores or overwrites a database password for `profile_id` in the OS credential store.
    pub async fn set_secret(&self, profile_id: &str, secret: SecretString) -> KeelResult<()> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(KeelError::new(
                "DB_INVALID_CONFIG",
                "Cannot store credential for an empty profile ID.",
            ));
        }

        let account = db_keyring_account_key(trimmed);
        let backend = Arc::clone(&self.backend);
        let handle = tokio::task::spawn_blocking(move || {
            backend.set_secret(&account, secret.expose_secret())
        });

        match tokio::time::timeout(KEYRING_IO_TIMEOUT, handle).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => Err(KeelError::with_detail(
                "KEYRING_TASK_FAILED",
                "Credential Manager write task failed.",
                err.to_string(),
            )),
            Err(_) => Err(KeelError::new(
                "KEYRING_TIMEOUT",
                "Timed out writing database password to Windows Credential Manager.",
            )),
        }
    }

    /// Reads the stored database password for `profile_id` from the OS credential store.
    pub async fn get_secret(&self, profile_id: &str) -> KeelResult<Option<SecretString>> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        let account = db_keyring_account_key(trimmed);
        let backend = Arc::clone(&self.backend);
        let handle = tokio::task::spawn_blocking(move || backend.get_secret(&account));

        match tokio::time::timeout(KEYRING_IO_TIMEOUT, handle).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => Err(KeelError::with_detail(
                "KEYRING_TASK_FAILED",
                "Credential Manager read task failed.",
                err.to_string(),
            )),
            Err(_) => Err(KeelError::new(
                "KEYRING_TIMEOUT",
                "Timed out reading database password from Windows Credential Manager.",
            )),
        }
    }

    /// Removes any stored database password for `profile_id` from the OS credential store.
    pub async fn delete_secret(&self, profile_id: &str) -> KeelResult<()> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        let account = db_keyring_account_key(trimmed);
        let backend = Arc::clone(&self.backend);
        let handle = tokio::task::spawn_blocking(move || backend.delete_secret(&account));

        match tokio::time::timeout(KEYRING_IO_TIMEOUT, handle).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => Err(KeelError::with_detail(
                "KEYRING_TASK_FAILED",
                "Credential Manager delete task failed.",
                err.to_string(),
            )),
            Err(_) => Err(KeelError::new(
                "KEYRING_TIMEOUT",
                "Timed out removing database password from Windows Credential Manager.",
            )),
        }
    }
}

/// Masks passwords inside database connection URIs (`scheme://user:secret@host` -> `scheme://user:***@host`).
pub fn redact_connection_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(scheme_rel) = input[cursor..].find("://") {
        let after_scheme = cursor + scheme_rel + 3;
        out.push_str(&input[cursor..after_scheme]);

        let rest = &input[after_scheme..];
        let authority_end = rest
            .find(['/', '?', '#', ' ', '\t', '\r', '\n', '"', '\''])
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];

        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            let hostinfo = &authority[at_pos..];
            if let Some(colon_pos) = userinfo.find(':') {
                out.push_str(&userinfo[..=colon_pos]);
                out.push_str("***");
                out.push_str(hostinfo);
            } else {
                out.push_str(authority);
            }
        } else {
            out.push_str(authority);
        }

        cursor = after_scheme + authority_end;
    }

    out.push_str(&input[cursor..]);
    out
}

/// Scrubs both URI passwords and any explicit secret value from text before logging or returning errors.
pub fn redact_secret_text(text: &str, secret: Option<&str>) -> String {
    let masked_uris = redact_connection_uri(text);
    match secret {
        Some(raw) if !raw.is_empty() => masked_uris.replace(raw, "<redacted>"),
        _ => masked_uris,
    }
}

/// Parsed fields from a database connection URI. Custom `Debug` redacts the password.
#[derive(Clone)]
pub struct ParsedDbUri {
    pub engine: DbEngine,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password: Option<SecretString>,
    pub ssl_mode: SslMode,
    pub ca_cert_path: Option<String>,
}

impl fmt::Debug for ParsedDbUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedDbUri")
            .field("engine", &self.engine)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_cert_path", &self.ca_cert_path)
            .finish()
    }
}

/// Parses a connection URI (`postgres://`, `mysql://`, `mariadb://`, `redis://`, `rediss://`, `sqlite://`)
/// into structured fields while keeping the password wrapped in `SecretString`.
pub fn parse_connection_uri(raw_uri: &str) -> KeelResult<ParsedDbUri> {
    let trimmed = raw_uri.trim();
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(KeelError::new(
            "DB_INVALID_URI",
            "Connection URI must include a scheme (e.g. postgres://, mysql://, redis://).",
        ));
    };

    let scheme = scheme_raw.to_ascii_lowercase();
    let (engine, default_port, default_ssl) = match scheme.as_str() {
        "postgres" | "postgresql" => (DbEngine::Postgres, 5432, SslMode::Prefer),
        "mysql" => (DbEngine::Mysql, 3306, SslMode::Prefer),
        "mariadb" => (DbEngine::Mariadb, 3306, SslMode::Prefer),
        "redis" => (DbEngine::Redis, 6379, SslMode::Disable),
        "rediss" => (DbEngine::Redis, 6379, SslMode::Require),
        "libsql" => (DbEngine::Libsql, 443, SslMode::Require),
        "mongodb" => (DbEngine::Mongodb, 27017, SslMode::Prefer),
        "mongodb+srv" => (DbEngine::Mongodb, 27017, SslMode::Require),
        "sqlite" => {
            return Ok(ParsedDbUri {
                engine: DbEngine::Sqlite,
                host: "localhost".to_string(),
                port: 0,
                database: percent_decode(rest)?,
                username: String::new(),
                password: None,
                ssl_mode: SslMode::Disable,
                ca_cert_path: None,
            });
        }
        other => {
            return Err(KeelError::new(
                "DB_INVALID_URI",
                format!("Unsupported database URI scheme '{other}'."),
            ));
        }
    };

    let (before_query, query) = match rest.split_once('?') {
        Some((before, q)) => (before, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = match before_query.split_once('/') {
        Some((auth, p)) => (auth, p),
        None => (before_query, ""),
    };

    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((ui, hp)) => (Some(ui), hp),
        None => (None, authority),
    };

    let (username, password) = match userinfo {
        Some(ui) => match ui.split_once(':') {
            Some((u, p)) => {
                let decoded_pw = percent_decode(p)?;
                let secret = if decoded_pw.is_empty() {
                    None
                } else {
                    Some(SecretString::from(decoded_pw))
                };
                (percent_decode(u)?, secret)
            }
            None => (percent_decode(ui)?, None),
        },
        None => (String::new(), None),
    };

    let (host, port) = parse_host_port(hostport, default_port)?;
    let database = percent_decode(path)?;

    let mut ssl_mode = default_ssl;
    let mut ca_cert_path = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let key_lower = k.trim().to_ascii_lowercase();
            let val = percent_decode(v)?;
            if key_lower == "sslmode" || key_lower == "ssl-mode" || key_lower == "ssl_mode" {
                ssl_mode = val.parse::<SslMode>().map_err(|msg| {
                    KeelError::new("DB_INVALID_URI", format!("Invalid SSL mode in URI: {msg}"))
                })?;
            } else if key_lower == "sslrootcert" || key_lower == "sslca" || key_lower == "ssl_ca" {
                let trimmed_path = val.trim().to_string();
                if !trimmed_path.is_empty() {
                    ca_cert_path = Some(trimmed_path);
                }
            }
        }
    }

    Ok(ParsedDbUri {
        engine,
        host,
        port,
        database,
        username,
        password,
        ssl_mode,
        ca_cert_path,
    })
}

fn parse_host_port(hostport: &str, default_port: u16) -> KeelResult<(String, u16)> {
    let trimmed = hostport.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "DB_INVALID_URI",
            "Database URI is missing a host.",
        ));
    }

    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((ipv6, rest)) = after_open.split_once(']') else {
            return Err(KeelError::new(
                "DB_INVALID_URI",
                "Malformed IPv6 host in database URI.",
            ));
        };
        let port = if let Some(port_str) = rest.strip_prefix(':') {
            parse_port_number(port_str)?
        } else if rest.is_empty() {
            default_port
        } else {
            return Err(KeelError::new(
                "DB_INVALID_URI",
                "Unexpected characters after IPv6 host in database URI.",
            ));
        };
        return Ok((ipv6.to_string(), port));
    }

    match trimmed.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port = parse_port_number(p)?;
            Ok((h.to_string(), port))
        }
        _ => Ok((trimmed.to_string(), default_port)),
    }
}

fn parse_port_number(raw: &str) -> KeelResult<u16> {
    raw.trim().parse::<u16>().map_err(|_| {
        KeelError::new(
            "DB_INVALID_URI",
            format!("Invalid port number '{}' in database URI.", raw.trim()),
        )
    })
}

fn percent_decode(raw: &str) -> KeelResult<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(KeelError::new(
                    "DB_INVALID_URI",
                    "Truncated percent-encoding in database URI.",
                ));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                KeelError::new("DB_INVALID_URI", "Invalid UTF-8 in database URI escape.")
            })?;
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| {
                KeelError::new(
                    "DB_INVALID_URI",
                    format!("Invalid hex escape '%{hex}' in database URI."),
                )
            })?;
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        KeelError::new(
            "DB_INVALID_URI",
            "Database URI contains invalid UTF-8 bytes after decoding.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::InMemorySecretStore;

    struct FailingSecretStore;

    impl RegistrySecretStore for FailingSecretStore {
        fn set_secret(&self, _account: &str, _secret: &str) -> KeelResult<()> {
            Err(KeelError::new(
                "KEYRING_WRITE_FAILED",
                "Windows Credential Manager is unavailable or blocked by policy",
            ))
        }

        fn get_secret(&self, _account: &str) -> KeelResult<Option<SecretString>> {
            Err(KeelError::new(
                "KEYRING_READ_FAILED",
                "Windows Credential Manager is unavailable or blocked by policy",
            ))
        }

        fn delete_secret(&self, _account: &str) -> KeelResult<()> {
            Err(KeelError::new(
                "KEYRING_DELETE_FAILED",
                "Windows Credential Manager is unavailable or blocked by policy",
            ))
        }
    }

    #[tokio::test]
    async fn secret_store_round_trip_supports_unicode_and_delete() -> KeelResult<()> {
        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let secret_val = "p@ss:w0rd/🔥#%&?中文";

        store
            .set_secret("manual:prof-1", SecretString::from(secret_val.to_string()))
            .await?;

        let loaded = store.get_secret("manual:prof-1").await?;
        assert_eq!(
            loaded.as_ref().map(ExposeSecret::expose_secret),
            Some(secret_val)
        );

        let store_debug = format!("{store:?}");
        assert!(!store_debug.contains(secret_val));

        store.delete_secret("manual:prof-1").await?;
        assert!(store.get_secret("manual:prof-1").await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_credential_manager_returns_structured_error_without_panic() {
        let store = DbSecretStore::with_backend(Arc::new(FailingSecretStore));

        let set_err = store
            .set_secret("manual:prof-2", SecretString::from("pw".to_string()))
            .await;
        assert!(matches!(set_err, Err(ref e) if e.code == "KEYRING_WRITE_FAILED"));

        let get_err = store.get_secret("manual:prof-2").await;
        assert!(matches!(get_err, Err(ref e) if e.code == "KEYRING_READ_FAILED"));

        let del_err = store.delete_secret("manual:prof-2").await;
        assert!(matches!(del_err, Err(ref e) if e.code == "KEYRING_DELETE_FAILED"));
    }

    #[test]
    fn redact_connection_uri_masks_credentials_and_preserves_non_uri_text() {
        let msg =
            "failed connecting to postgres://admin:s3cr3t!@db.internal:5432/prod?sslmode=require";
        let masked = redact_connection_uri(msg);
        assert_eq!(
            masked,
            "failed connecting to postgres://admin:***@db.internal:5432/prod?sslmode=require"
        );
        assert!(!masked.contains("s3cr3t!"));

        let multi = "primary=mysql://u1:pw1@h1:3306/d1 fallback=rediss://u2:pw2@h2:6379/0";
        let masked_multi = redact_connection_uri(multi);
        assert!(!masked_multi.contains("pw1"));
        assert!(!masked_multi.contains("pw2"));
        assert!(masked_multi.contains("mysql://u1:***@h1:3306/d1"));
        assert!(masked_multi.contains("rediss://u2:***@h2:6379/0"));

        let explicit = redact_secret_text("auth failed for secret_tok on host", Some("secret_tok"));
        assert!(!explicit.contains("secret_tok"));
        assert!(explicit.contains("<redacted>"));
    }

    #[test]
    fn parse_connection_uri_extracts_ssl_ca_and_redacts_debug() -> KeelResult<()> {
        let parsed = parse_connection_uri(
            "postgres://alice:p%40ss%2Fword@db.example.com:5433/app_db?sslmode=verify-full&sslrootcert=C%3A%2Fcerts%2Fca.pem",
        )?;
        assert_eq!(parsed.engine, DbEngine::Postgres);
        assert_eq!(parsed.host, "db.example.com");
        assert_eq!(parsed.port, 5433);
        assert_eq!(parsed.database, "app_db");
        assert_eq!(parsed.username, "alice");
        assert_eq!(
            parsed.password.as_ref().map(ExposeSecret::expose_secret),
            Some("p@ss/word")
        );
        assert_eq!(parsed.ssl_mode, SslMode::VerifyFull);
        assert_eq!(parsed.ca_cert_path.as_deref(), Some("C:/certs/ca.pem"));

        let debug_str = format!("{parsed:?}");
        assert!(!debug_str.contains("p@ss/word"));
        assert!(debug_str.contains("<redacted>"));
        Ok(())
    }

    #[test]
    fn key_format_matches_per_profile_convention() {
        assert_eq!(
            db_keyring_account_key("manual:abc-123"),
            "keel/db/manual:abc-123"
        );
    }
}
