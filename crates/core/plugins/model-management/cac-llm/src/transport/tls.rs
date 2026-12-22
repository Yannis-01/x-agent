use environment_management_contracts::Field;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use rustls_native_certs::CertificateResult;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::Arc,
};

const MAX_CA_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;
const EXTRA_CA_FILE: &str = "NODE_EXTRA_CA_CERTS";
const SSL_CERT_FILE: &str = "SSL_CERT_FILE";
const SSL_CERT_DIR: &str = "SSL_CERT_DIR";

environment_management_contracts::declare!(
    "model_gateway_tls",
    Field::new(EXTRA_CA_FILE),
    Field::new(SSL_CERT_FILE),
    Field::new(SSL_CERT_DIR),
);

pub(super) fn client_config() -> io::Result<ClientConfig> {
    let extra_ca = ENVIRONMENT
        .var_os(EXTRA_CA_FILE)
        .filter(|path| !path.is_empty());
    // The loader honors these sources in place of platform roots. If the
    // host policy cannot be read, keep the existing trust restriction.
    let allow_public_fallback = matches!(ENVIRONMENT.read(SSL_CERT_FILE), Ok(None))
        && ENVIRONMENT.read(SSL_CERT_DIR).is_ok_and(|source| {
            source.is_none_or(|dirs| {
                std::env::split_paths(&dirs).all(|dir| dir.as_os_str().is_empty())
            })
        });
    // Explicit SSL_CERT_* paths replace platform trust. Never augment them
    // with system or bundled roots, including when the paths are unreadable.
    #[cfg(windows)]
    let native = if allow_public_fallback {
        windows_roots()
    } else {
        rustls_native_certs::load_native_certs()
    };
    #[cfg(not(windows))]
    let native = rustls_native_certs::load_native_certs();
    let roots = root_store(
        native,
        extra_ca.as_deref().map(Path::new),
        allow_public_fallback,
    )?;
    Ok(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

#[cfg(windows)]
fn windows_roots() -> CertificateResult {
    use schannel::{cert_context::ValidUses, cert_store::CertStoreBuilder};

    const SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
    let mut native = CertificateResult::default();
    // CurrentUser ROOT includes machine roots. Do not promote intermediates
    // from the CA store to trust anchors or request write access.
    let store = match CertStoreBuilder::new()
        .read_only()
        .open_current_user("ROOT")
    {
        Ok(store) => store,
        Err(error) => {
            agent_telemetry::event!(Warn, "Could not read the Windows model gateway root store");
            tracing::warn!(
                target: super::HTTPS_MODEL_REQUEST_TARGET,
                { "error.type" = ?error.kind() },
                "Could not read the Windows model gateway root store"
            );
            return native;
        }
    };
    for cert in store.certs() {
        let server_auth = match cert.valid_uses() {
            Ok(ValidUses::All) => true,
            Ok(ValidUses::Oids(oids)) => oids.iter().any(|oid| oid == SERVER_AUTH),
            Err(_) => false,
        };
        if server_auth && cert.is_time_valid().unwrap_or(false) {
            native
                .certs
                .push(CertificateDer::from(cert.to_der().to_vec()));
        }
    }
    native
}

fn root_store(
    native: CertificateResult,
    extra_ca: Option<&Path>,
    allow_public_fallback: bool,
) -> io::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    let (_, rejected) = roots.add_parsable_certificates(native.certs);
    if rejected != 0 || !native.errors.is_empty() {
        agent_telemetry::event!(
            Warn,
            "Some model gateway CA certificates could not be loaded"
        );
        tracing::warn!(
            target: super::HTTPS_MODEL_REQUEST_TARGET,
            rejected,
            load_errors = native.errors.len(),
            "Some model gateway CA certificates could not be loaded"
        );
    }
    if let Some(path) = extra_ca {
        match read_bundle(path) {
            Ok(extra) => roots.extend(extra.roots),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "The additional model gateway CA bundle could not be loaded",
                );
                tracing::warn!(
                    target: super::HTTPS_MODEL_REQUEST_TARGET,
                    { "error.type" = ?error.kind() },
                    "The additional model gateway CA bundle could not be loaded"
                )
            }
        }
    }
    if roots.is_empty() && allow_public_fallback {
        agent_telemetry::event!(
            Warn,
            "No usable platform roots found for the model gateway, using bundled public roots",
        );
        tracing::warn!(
            target: super::HTTPS_MODEL_REQUEST_TARGET,
            "No usable platform roots found for the model gateway, using bundled public roots"
        );
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no usable model gateway TLS root certificates found",
        ));
    }
    Ok(roots)
}

fn read_bundle(path: &Path) -> io::Result<RootCertStore> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CA bundle must be a regular file",
        ));
    }
    let mut pem = Vec::new();
    File::open(path)?
        .take(MAX_CA_BUNDLE_BYTES + 1)
        .read_to_end(&mut pem)?;
    if pem.len() as u64 > MAX_CA_BUNDLE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CA bundle is too large",
        ));
    }
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&pem) {
        roots
            .add(cert.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CA bundle contains no certificates",
        ));
    }
    Ok(roots)
}

#[cfg(test)]
#[path = "../../tests/unit/transport/tls.rs"]
mod tests;
