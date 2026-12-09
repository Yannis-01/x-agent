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
    sync::Mutex,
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

pub(super) fn publish(
    mut service: LocalService,
    dir: &Path,
    managed: bool,
) -> io::Result<(LocalService, Option<StopFile>)> {
    let cipher = cipher(dir, managed, false)?;
    let id = service_manager::identity(&service_manager::normalized_path(dir)?);
    let Some(issuer) = LauncherCredentials::resident(&service, &id)? else {
        if managed {
            return Ok((service, None));
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "resident device credential unavailable",
        ));
    };
    let stop = service_manager::launch::bearer()?;
    let signal = StopFile(stop_path(dir, &stop));
    let dir = dir.to_owned();
    let resident_device_id = issuer.device_id().to_owned();
    let lifetime = Mutex::new(None);
    let publish = move || {
        issuer.issue(|address, token, expiry| {
            let record = Record {
                grant: Grant {
                    address,
                    token: token.to_owned(),
                    expiry,
                },
                stop: stop.to_string(),
            };
            *lifetime
                .lock()
                .map_err(|_| io::Error::other("resident publication lock poisoned"))? =
                Some(cipher.publish(&dir, &record)?);
            Ok(())
        })
    };
    publish()?;
    service.bind_resident_sdk_device(resident_device_id);
    Ok((
        service.with_launcher_credential_renewal(publish),
        (!managed).then_some(signal),
    ))
}

pub(super) fn reply_to(
    dir: &Path,
    managed: bool,
    stop: bool,
    output: &mut dyn Write,
) -> io::Result<bool> {
    let Some(record) = cipher(dir, managed, false)?.read(dir)? else {
        return Ok(false);
    };
    if stop {
        match fs::File::create_new(stop_path(dir, &record.stop)) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    } else {
        if !authenticated_ready(&record.grant) {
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
    use std::io::Read;
    let timeout = Duration::from_millis(250);
    let Ok(mut socket) = std::net::TcpStream::connect_timeout(&grant.address, timeout) else {
        return false;
    };
    let mut ready = || -> io::Result<bool> {
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        let request = zeroize::Zeroizing::new(format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            super::shared_headless::PATH,
            grant.address,
            grant.token,
        ));
        socket.write_all(request.as_bytes())?;
        let deadline = std::time::Instant::now() + timeout;
        let mut status = [0; 128];
        let mut length = 0;
        while length < status.len() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            socket.set_read_timeout(Some(remaining))?;
            socket.read_exact(&mut status[length..length + 1])?;
            length += 1;
            if status[length - 1] == b'\n' {
                return Ok(status[..length].starts_with(b"HTTP/1.1 204 "));
            }
        }
        Ok(false)
    };
    ready().unwrap_or(false)
}

#[cfg(test)]
#[path = "../../tests/unit/cli/resident/tests.rs"]
mod tests;
