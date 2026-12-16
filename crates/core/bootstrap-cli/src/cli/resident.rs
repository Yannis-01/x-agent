//! A registered service and an on-demand resident share the same authenticated discovery protocol.
#[path = "resident/record.rs"]
mod record;
use super::{launcher_credentials::LauncherCredentials, service_manager};
use core_bootstrap_runtime::LocalService;
use record::{Cipher, Grant, Record};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(unix)]
pub(super) fn validate_private_directory(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir)?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "resident data directory must be owned by the current user with mode 0700",
        ));
    }
    Ok(())
}
pub(super) fn provision(dir: &Path) -> io::Result<()> {
    cipher(dir, false, true).map(drop)
}
fn cipher(dir: &Path, managed: bool, create: bool) -> io::Result<Cipher> {
    let id = service_manager::identity(&service_manager::normalized_path(dir)?);
    #[cfg(unix)]
    if !managed {
        validate_private_directory(dir)?;
        use std::io::{Read, Write};
        use std::os::unix::fs::MetadataExt;
        let path = dir.join("resident.key");
        if create && !path.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            let mut key = zeroize::Zeroizing::new([0; 32]);
            getrandom::fill(&mut *key).map_err(io::Error::other)?;
            tmp.write_all(&key[..])?;
            tmp.persist_noclobber(&path)?;
        }
        let mut file = record::open_regular(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
            || meta.len() != 32
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "invalid resident key file",
            ));
        }
        let mut key = zeroize::Zeroizing::new([0; 32]);
        file.read_exact(&mut *key)?;
        return Ok(Cipher::new(&key, id));
    }
    if !managed && create {
        service_manager::launch::provision(&id)?;
    }
    let key = service_manager::launch::load(&id)?.resident_key();
    Ok(Cipher::new(&key, id))
}

// A release policy is part of the installed executable. A project cannot
// redirect a handoff to a different executable or opt into incompatible reuse.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Release {
    version: String,
    #[serde(default)]
    build: Option<String>,
    protocol: u16,
    schema: String,
    // Enforced by the launcher even when the session snapshot is unchanged.
    #[serde(default)]
    execution_epoch: u16,
    restart_on_compatible_update: bool,
}

impl Release {
    fn installed() -> Self {
        Self {
            version: core_bootstrap_runtime::host::installed_version().to_owned(),
            build: core_bootstrap_runtime::host::build_commit().map(str::to_owned),
            protocol: 1,
            // Durable handoff decisions, work item grants and device-bound retries.
            execution_epoch: 1,
            schema: core_bootstrap_runtime::host::SNAPSHOT_SCHEMA_VERSION.to_owned(),
            restart_on_compatible_update: option_env!("CODEAGENT_RESTART_ON_COMPATIBLE_UPDATE")
                == Some("true"),
        }
    }

    fn requires_switch(&self, running: &Self) -> bool {
        self.protocol != running.protocol
            || self.schema != running.schema
            || self.execution_epoch != running.execution_epoch
            || (self.restart_on_compatible_update
                && (self.version != running.version
                    || matches!((&self.build,&running.build), (Some(new),Some(old)) if new!=old)))
    }
}

pub(super) fn running_identity(
    dir: &Path,
    managed: bool,
) -> (Option<String>, Option<String>, bool) {
    let Some(record) = cipher(dir, managed, false)
        .ok()
        .and_then(|c| c.read(dir).ok().flatten())
    else {
        return (None, None, false);
    };
    (
        record.release.map(|r| r.version),
        record.boot_id,
        record.grant.is_none(),
    )
}

/// Validate the live, authenticated discovery record under the lifecycle lock.
/// Keep its exact stop target so a later publication cannot redirect the signal.
pub(super) fn confirmed_stop_target(
    dir: &Path,
    managed: bool,
    expected: &str,
) -> io::Result<PathBuf> {
    let record = cipher(dir, managed, false)?
        .read(dir)?
        .filter(|r| r.boot_id.as_deref() == Some(expected))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "shared host instance changed; preview again",
            )
        })?;
    Ok(stop_path(dir, &record.stop))
}

pub(super) fn signal_stop(path: &Path) -> io::Result<()> {
    match fs::File::create_new(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

fn handoff_path(dir: &Path, nonce: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let id = Sha256::digest(format!("handoff-v1/{nonce}").as_bytes());
    dir.join(format!("resident-handoff-{}", hex::encode(id)))
}

/// Only the process holding the lifecycle lock may request a handoff. A
/// crashed helper releases its shared lock, so an old file cannot stop a host.
pub(super) fn request_handoff(dir: &Path, explicit: bool) -> io::Result<Option<Handoff>> {
    let Some(record) = cipher(dir, false, false)?.read(dir)? else {
        if explicit {
            return Err(io::Error::other("host is not ready for restart"));
        }
        return Ok(None);
    };
    let grant = record.grant.as_ref().ok_or_else(maintenance_required)?;
    let Some(running) = record.release.as_ref() else {
        if explicit {
            return Err(io::Error::other(
                "legacy host requires explicit stop and start",
            ));
        }
        return Ok(None);
    };
    let installed = Release::installed();
    if running.execution_epoch > installed.execution_epoch {
        return Err(io::Error::other(
            "newer execution state requires an updated launcher",
        ));
    }
    if !explicit && !installed.requires_switch(running) {
        return Ok(None);
    }
    if !ready_with_budget(grant, Duration::from_secs(3)) {
        return Err(io::Error::other(
            "could not authenticate the host for restart",
        ));
    }
    let owner = core_bootstrap_runtime::host::handoff_owner(dir)?;
    let mut ticket = [0u8; 32];
    getrandom::fill(&mut ticket).map_err(io::Error::other)?;
    let mut request = tempfile::NamedTempFile::new_in(dir)?;
    request.write_all(&ticket)?;
    request.as_file_mut().sync_all()?;
    request.as_file().lock_shared()?;
    let path = handoff_path(dir, &record.stop);
    let file = request.persist(&path).map_err(|e| e.error)?;
    Ok(Some(Handoff {
        owner,
        ticket,
        _lock: file,
        _request: tempfile::TempPath::try_from_path(path)?,
    }))
}

pub(super) struct Handoff {
    owner: Option<String>,
    ticket: [u8; 32],
    _lock: fs::File,
    _request: tempfile::TempPath,
}

impl Handoff {
    pub(super) fn committed_or_withdraw(&self, dir: &Path) -> io::Result<bool> {
        match self.owner.as_deref() {
            Some(owner) => {
                core_bootstrap_runtime::host::committed_or_withdraw(dir, owner, &self.ticket)
            }
            None => Ok(false),
        }
    }
}

pub(super) struct StopFile {
    path: PathBuf,
    _maintenance_lease: Option<fs::File>,
}

fn maintenance_required() -> io::Error {
    io::Error::other("shared host in maintenance; run codeagent status for recovery details")
}
impl StopFile {
    pub async fn wait(&self) {
        while !self.path.is_file() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}
impl Drop for StopFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
fn stop_path(dir: &Path, nonce: &str) -> PathBuf {
    dir.join(format!("resident-stop-{nonce}"))
}

/// A bound socket alone is insufficient. Keep the first credential private
/// until the authenticated runtime probe succeeds on the serving listener.
pub(super) struct Publication {
    first: Arc<Record>,
    commit: Box<dyn FnOnce(&Record) -> io::Result<()> + Send>,
}

impl Publication {
    pub(super) async fn after_ready(self) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let candidate = self.first.clone();
            if tokio::task::spawn_blocking(move || {
                candidate.grant.as_ref().is_some_and(authenticated_ready)
            })
            .await
            .map_err(io::Error::other)?
            {
                // The probing worker cannot publish if serving stopped while it ran.
                return (self.commit)(&self.first);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "authenticated host readiness timed out",
                ));
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
}

/// The lock covers both periodic publication and a compare-and-replace after
/// logout. Only the process-owned renewal task keeps this capability alive.
struct Discovery {
    dir: PathBuf,
    cipher: Cipher,
    current: Mutex<Option<(fs::File, String)>>,
}

impl Discovery {
    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, Option<(fs::File, String)>>> {
        self.current
            .lock()
            .map_err(|_| io::Error::other("resident publication lock poisoned"))
    }

    fn persist(&self, record: &Record) -> io::Result<(fs::File, String)> {
        if !codeagent_plugin_updates_and_operations::shared_host::status(&self.dir)?
            .control
            .desired_running
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared host explicitly stopped",
            ));
        }
        let grant = record.grant.as_ref().ok_or_else(maintenance_required)?;
        let digest = core_bootstrap_runtime::host::token_digest(&grant.token);
        Ok((self.cipher.publish(&self.dir, record)?, digest))
    }

    fn publish(&self, record: &Record) -> io::Result<()> {
        let mut current = self.lock()?;
        *current = Some(self.persist(record)?);
        Ok(())
    }

    fn rotate_revoked(&self, digest: &str, issuer: &LauncherCredentials) -> io::Result<()> {
        let mut current = self.lock()?;
        if current.as_ref().is_none_or(|(_, active)| active != digest) {
            return Ok(());
        }
        let Some(mut record) = self.cipher.read(&self.dir)? else {
            return Ok(());
        };
        let Some(grant) = record.grant.as_ref() else {
            return Ok(());
        };
        if core_bootstrap_runtime::host::token_digest(&grant.token) != digest {
            return Ok(());
        }
        // Reuse only the original issuer. Its SQLite insert requires a live
        // device. Never register a replacement device or refresh browser access.
        issuer.issue(|address, token, expiry| {
            record.grant = Some(Grant {
                address,
                token: token.to_owned(),
                expiry,
            });
            *current = Some(self.persist(&record)?);
            Ok(())
        })
    }
}

pub(super) fn prepare(
    mut service: LocalService,
    dir: &Path,
    managed: bool,
) -> io::Result<(LocalService, Option<StopFile>, Option<Publication>)> {
    let cipher = cipher(dir, managed, false)?;
    let id = service_manager::identity(&service_manager::normalized_path(dir)?);
    if service.in_maintenance() && !managed {
        let stop = service_manager::launch::bearer()?;
        let path = stop_path(dir, &stop);
        let control = Record {
            boot_id: Some(service.boot_id().to_owned()),
            release: Some(Release::installed()),
            browser_issuer: None,
            grant: None,
            stop: stop.to_string(),
        };
        let lease = cipher.publish(dir, &control)?;
        return Ok((
            service,
            Some(StopFile {
                path,
                _maintenance_lease: Some(lease),
            }),
            None,
        ));
    }
    let Some(issuer) = LauncherCredentials::resident(&service, &id)? else {
        if managed {
            return Ok((service, None, None));
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "resident device credential unavailable",
        ));
    };
    let stop = service_manager::launch::bearer()?;
    let signal = StopFile {
        path: stop_path(dir, &stop),
        _maintenance_lease: None,
    };
    if !managed {
        service.bind_handoff(handoff_path(dir, &stop));
    }
    let discovery = Arc::new(Discovery {
        dir: dir.to_owned(),
        cipher,
        current: Mutex::new(None),
    });
    let issuer = Arc::new(issuer);
    let rotation = (Arc::downgrade(&discovery), Arc::downgrade(&issuer));
    service.bind_resident_sdk_device(issuer.device_id().to_owned(), move |digest| {
        match (rotation.0.upgrade(), rotation.1.upgrade()) {
            (Some(discovery), Some(issuer)) => discovery.rotate_revoked(digest, &issuer),
            _ => Ok(()),
        }
    });
    let browser = LauncherCredentials::browser_bootstrap(&service)?;
    let boot_id = service.boot_id().to_owned();
    let issue = move |publish: &mut dyn FnMut(Record) -> io::Result<()>| {
        issuer.issue(|address, token, expiry| {
            let mut publish_record = |browser_issuer: Option<String>| {
                publish(Record {
                    browser_issuer,
                    boot_id: Some(boot_id.clone()),
                    release: Some(Release::installed()),
                    grant: Some(Grant {
                        address,
                        token: token.to_owned(),
                        expiry,
                    }),
                    stop: stop.to_string(),
                })
            };

            match &browser {
                Some(browser) => {
                    browser.issue(|_, token, _| publish_record(Some(token.to_owned())))
                }
                None => publish_record(None),
            }
        })
    };
    let mut first = None;
    issue(&mut |record| {
        first = Some(Arc::new(record));
        Ok(())
    })?;
    let commit = discovery.clone();
    let publication = Publication {
        first: first.ok_or_else(|| io::Error::other("missing resident grant"))?,
        commit: Box::new(move |record| commit.publish(record)),
    };
    let publish = move || {
        if discovery.lock()?.is_none() {
            return Ok(());
        }
        // Let the issuer revoke a renewal if persisting it fails.
        issue(&mut |record| discovery.publish(&record))
    };
    Ok((
        service.with_launcher_credential_renewal(publish),
        (!managed).then_some(signal),
        Some(publication),
    ))
}

/// The browser never sees the issuer. Only the single-use code crosses the
/// terminal boundary, and only after a native, explicit pairing request.
pub(super) fn web_code(dir: &Path) -> io::Result<()> {
    use std::io::IsTerminal;
    if !io::stdout().is_terminal() && !service_manager::resident::stdout_pipe()? {
        return Err(io::Error::other("pairing requires a terminal or pipe"));
    }
    let dir = dir.canonicalize()?;
    let managed = service_manager::resident::is_managed(&dir)?;
    let mut record = cipher(&dir, managed, false)?
        .read(&dir)?
        .ok_or_else(|| io::Error::other("no running host"))?;
    let issuer = record
        .browser_issuer
        .take()
        .map(zeroize::Zeroizing::new)
        .ok_or_else(|| io::Error::other("browser pairing unavailable"))?;
    let grant = record.grant.as_ref().ok_or_else(maintenance_required)?;
    let address = grant.address;
    if !authenticated_ready(grant) {
        return Err(io::Error::other("host is not ready"));
    }
    core_bootstrap_runtime::host::run(async {
        use http_body_util::{BodyExt, Full, Limited};
        use hyper::{
            Request,
            body::Bytes,
            header::{AUTHORIZATION, HeaderValue},
        };
        use hyper_util::{client::legacy::Client, rt::TokioExecutor};
        let mut bearer = HeaderValue::from_str(&zeroize::Zeroizing::new(format!(
            "Bearer {}",
            issuer.as_str()
        )))
        .map_err(|_| io::Error::other("invalid browser issuer"))?;
        bearer.set_sensitive(true);
        let request = Request::post(format!("http://{address}/api/v1/auth/browser/issue"))
            .header(AUTHORIZATION, bearer)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_static(b"{}")))
            .map_err(io::Error::other)?;
        let denied = || io::Error::other("this host cannot authorize a browser");
        let code = tokio::time::timeout(Duration::from_secs(5), async {
            let client = Client::builder(TokioExecutor::new()).build_http();
            let reply = client.request(request).await.map_err(|_| denied())?;
            if reply.status() != hyper::StatusCode::CREATED {
                return Err(denied());
            }
            Limited::new(reply.into_body(), 4096)
                .collect()
                .await
                .map(|r| r.to_bytes())
                .map_err(|_| denied())
        })
        .await
        .map_err(|_| io::Error::other("browser pairing timed out"))??;
        #[derive(serde::Deserialize)]
        struct Pair<'a> {
            origin: &'a str,
            device_id: &'a str,
            nonce: &'a str,
        }
        let pair: Pair = serde_json::from_slice(&code).map_err(|_| denied())?;
        if pair.origin != format!("http://{address}")
            || pair.device_id.contains('|')
            || pair.device_id.chars().any(char::is_control)
            || !pair.nonce.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(denied());
        }
        writeln!(io::stdout().lock(), "{}|{}", pair.device_id, pair.nonce)
    })
}

pub(super) fn reply_to(
    dir: &Path,
    managed: bool,
    stop: bool,
    budget: Duration,
    output: &mut dyn Write,
) -> io::Result<bool> {
    let Some(record) = cipher(dir, managed, false)?.read(dir)? else {
        return Ok(false);
    };
    if stop {
        signal_stop(&stop_path(dir, &record.stop))?;
    } else {
        let grant = record.grant.as_ref().ok_or_else(maintenance_required)?;
        if !ready_with_budget(grant, budget) {
            return Ok(false);
        }
        use sha2::{Digest, Sha256};
        #[derive(serde::Serialize)]
        struct Reply<'a> {
            protocol: u8,
            instance_id: String,
            #[serde(flatten)]
            grant: &'a Grant,
        }
        serde_json::to_writer(
            output,
            &Reply {
                protocol: 1,
                // The stop nonce is unique to this run and stable across grant renewals.
                // Expose only its one-way digest, never the stop capability.
                instance_id: hex::encode(Sha256::digest(record.stop.as_bytes())),
                grant,
            },
        )?;
    }
    Ok(true)
}

fn authenticated_ready(grant: &Grant) -> bool {
    ready_with_budget(grant, Duration::from_millis(250))
}

fn ready_with_budget(grant: &Grant, budget: Duration) -> bool {
    let started = std::time::Instant::now();
    loop {
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return false;
        }
        match probe(grant, remaining.min(Duration::from_secs(1))) {
            Ok(ready) => return ready,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(
                    Duration::from_millis(40).min(budget.saturating_sub(started.elapsed())),
                );
            }
            Err(_) => return false,
        }
    }
}

fn probe(grant: &Grant, timeout: Duration) -> io::Result<bool> {
    use std::io::Read;
    let deadline = std::time::Instant::now() + timeout;
    let mut socket = std::net::TcpStream::connect_timeout(&grant.address, timeout)?;

    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    let request = zeroize::Zeroizing::new(format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        super::shared_headless::PATH,
        grant.address,
        grant.token,
    ));
    socket.write_all(request.as_bytes())?;
    let mut status = [0; 128];
    let mut length = 0;
    while length < status.len() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        socket.set_read_timeout(Some(remaining))?;
        socket.read_exact(&mut status[length..length + 1])?;
        length += 1;
        if status[length - 1] == b'\n' {
            return Ok(status[..length].starts_with(b"HTTP/1.1 204 "));
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "../../tests/unit/cli/resident/tests.rs"]
mod tests;
