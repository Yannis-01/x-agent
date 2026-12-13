//! A registered service and an on-demand resident share the same authenticated discovery protocol.
#[path = "resident/record.rs"]
mod record;
use super::{launcher_credentials::LauncherCredentials, service_manager};
use crate::LocalService;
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
    protocol: u16,
    schema: String,
    restart_on_compatible_update: bool,
}

impl Release {
    fn installed() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: 1,
            schema: crate::persistence::SNAPSHOT_SCHEMA_VERSION.to_owned(),
            restart_on_compatible_update: option_env!("CODEAGENT_RESTART_ON_COMPATIBLE_UPDATE")
                == Some("true"),
        }
    }

    fn requires_switch(&self, running: &Self) -> bool {
        self.protocol != running.protocol
            || self.schema != running.schema
            || (self.version != running.version && self.restart_on_compatible_update)
    }
}

pub(super) fn running_identity(dir: &Path, managed: bool) -> (Option<String>, Option<String>) {
    let Some(record) = cipher(dir, managed, false)
        .ok()
        .and_then(|c| c.read(dir).ok().flatten())
    else {
        return (None, None);
    };
    (record.release.map(|r| r.version), record.boot_id)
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
    let Some(running) = record.release.as_ref() else {
        if explicit {
            return Err(io::Error::other(
                "legacy host requires explicit stop and start",
            ));
        }
        return Ok(None);
    };
    if !explicit && !Release::installed().requires_switch(running) {
        return Ok(None);
    }
    if !ready_with_budget(&record.grant, Duration::from_secs(3)) {
        return Err(io::Error::other(
            "could not authenticate the host for restart",
        ));
    }
    let request = tempfile::NamedTempFile::new_in(dir)?;
    request.as_file().lock_shared()?;
    let mut request = request;
    request.as_file_mut().sync_all()?;
    let path = handoff_path(dir, &record.stop);
    let file = request.persist(&path).map_err(|e| e.error)?;
    Ok(Some(Handoff {
        _lock: file,
        _request: tempfile::TempPath::try_from_path(path)?,
    }))
}

pub(super) struct Handoff {
    _lock: fs::File,
    _request: tempfile::TempPath,
}

pub(super) struct StopFile(PathBuf);
impl StopFile {
    pub async fn wait(&self) {
        while !self.0.is_file() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}
impl Drop for StopFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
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
            if tokio::task::spawn_blocking(move || authenticated_ready(&candidate.grant))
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

pub(super) fn prepare(
    mut service: LocalService,
    dir: &Path,
    managed: bool,
) -> io::Result<(LocalService, Option<StopFile>, Option<Publication>)> {
    let cipher = cipher(dir, managed, false)?;
    let id = service_manager::identity(&service_manager::normalized_path(dir)?);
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
    let signal = StopFile(stop_path(dir, &stop));
    if !managed {
        service.bind_handoff(handoff_path(dir, &stop));
    }
    let dir = dir.to_owned();
    let resident_device_id = issuer.device_id().to_owned();
    let lifetime = Arc::new(Mutex::new(None));
    let save = {
        let lifetime = lifetime.clone();
        Arc::new(move |record: &Record| {
            let mut file = lifetime
                .lock()
                .map_err(|_| io::Error::other("resident publication lock poisoned"))?;
            if !codeagent_plugin_updates_and_operations::shared_host::status(&dir)?
                .control
                .desired_running
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shared host explicitly stopped",
                ));
            }
            *file = Some(cipher.publish(&dir, record)?);
            Ok(())
        })
    };
    let browser = LauncherCredentials::browser_bootstrap(&service)?;
    let boot_id = service.boot_id.clone();
    let issue = move |publish: &mut dyn FnMut(Record) -> io::Result<()>| {
        issuer.issue(|address, token, expiry| {
            let mut publish_record = |browser_issuer: Option<String>| {
                publish(Record {
                    browser_issuer,
                    boot_id: Some(boot_id.clone()),
                    release: Some(Release::installed()),
                    grant: Grant {
                        address,
                        token: token.to_owned(),
                        expiry,
                    },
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
    let commit = save.clone();
    let publication = Publication {
        first: first.ok_or_else(|| io::Error::other("missing resident grant"))?,
        commit: Box::new(move |record| commit(record)),
    };
    let publish = move || {
        if lifetime
            .lock()
            .map_err(|_| io::Error::other("resident publication lock poisoned"))?
            .is_none()
        {
            return Ok(());
        }
        // Let the issuer revoke a renewal if persisting it fails.
        issue(&mut |record| save(&record))
    };
    service.bind_resident_sdk_device(resident_device_id);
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
    let address = record.grant.address;
    if !authenticated_ready(&record.grant) {
        return Err(io::Error::other("host is not ready"));
    }
    crate::runtime::run(async {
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
        if !ready_with_budget(&record.grant, budget) {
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
                grant: &record.grant,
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
