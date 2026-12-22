use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::Arc,
};

const MAX_CA_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn client_config() -> io::Result<ClientConfig> {
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        agent_telemetry::event!(Warn, "could not load some native release CA certificates");
        tracing::warn!(
            count = native.errors.len(),
            "could not load some native release CA certificates"
        );
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(native.certs);

    if let Ok(executable) = env::current_exe()
        && let Some(directory) = executable.parent()
    {
        append_bundle(
            &mut roots,
            &directory.join("custom/cert.pem"),
            "custom/cert.pem",
            true,
        );
    }
    if let Some(path) = env::var_os("NODE_EXTRA_CA_CERTS").filter(|path| !path.is_empty()) {
        append_bundle(&mut roots, Path::new(&path), "NODE_EXTRA_CA_CERTS", false);
    }
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no usable release CA certificates found",
        ));
    }

    Ok(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn append_bundle(roots: &mut RootCertStore, path: &Path, source: &str, optional: bool) {
    match read_bundle(path) {
        Ok(bundle) => roots.extend(bundle.roots),
        Err(error) if optional && error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            agent_telemetry::event!(Warn, "ignoring unreadable or invalid release CA bundle");
            tracing::warn!(source, kind = ?error.kind(), "ignoring unreadable or invalid release CA bundle")
        }
    }
}

fn read_bundle(path: &Path) -> io::Result<RootCertStore> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "release CA bundle must be a regular file",
        ));
    }
    let mut pem = Vec::new();
    File::open(path)?
        .take(MAX_CA_BUNDLE_BYTES + 1)
        .read_to_end(&mut pem)?;
    if pem.len() as u64 > MAX_CA_BUNDLE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "release CA bundle is too large",
        ));
    }

    let mut bundle = RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(&pem) {
        bundle
            .add(certificate.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    if bundle.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "release CA bundle contains no certificates",
        ));
    }
    Ok(bundle)
}
