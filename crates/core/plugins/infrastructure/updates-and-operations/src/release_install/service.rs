//! The registered service is a single consumer of the stable launcher in a release root.

use super::{ReleaseInstall, ReleaseLock, invalid, sync_dir, write_atomic};
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub(super) const STOP_LOCK: &str = "stop.lock";
pub(super) const SERVICE_LOCK: &str = "service-registration.lock";
const SERVICE_BINDING: &str = "service-data-dir.json";

pub struct ServiceBinding<'a> {
    install: &'a ReleaseInstall,
    _registration: ReleaseLock,
}

pub struct ServiceStop<'a> {
    install: &'a ReleaseInstall,
    _stopping: ReleaseLock,
}

impl ReleaseInstall {
    pub(super) fn registered_data_directory(&self) -> io::Result<Option<PathBuf>> {
        let directory: Option<PathBuf> = self.read_json(&self.updates.join(SERVICE_BINDING))?;
        if directory.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(invalid("managed service data directory is invalid"));
        }
        Ok(directory)
    }

    pub fn lock_service_binding(&self) -> io::Result<ServiceBinding<'_>> {
        Ok(ServiceBinding {
            install: self,
            _registration: self.lock(SERVICE_LOCK)?,
        })
    }

    pub fn begin_service_stop(&self) -> io::Result<ServiceStop<'_>> {
        Ok(ServiceStop {
            install: self,
            _stopping: self.lock(STOP_LOCK)?,
        })
    }
}

impl ServiceBinding<'_> {
    pub fn data_directory(&self) -> io::Result<Option<PathBuf>> {
        self.install.registered_data_directory()
    }

    pub fn bind(&self, directory: &Path) -> io::Result<()> {
        if !self.verify(directory)? {
            write_atomic(&self.path(), &serde_json::to_vec(directory)?)?;
        }
        Ok(())
    }

    pub fn verify(&self, directory: &Path) -> io::Result<bool> {
        if !directory.is_absolute() {
            return Err(invalid("managed service data directory must be absolute"));
        }
        match self.data_directory()? {
            None => Ok(false),
            Some(existing) if existing == directory => Ok(true),
            Some(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "release launcher is bound to another service data directory",
            )),
        }
    }

    pub fn unbind(&self, directory: &Path) -> io::Result<()> {
        self.verify(directory)?;
        match fs::remove_file(self.path()) {
            Ok(()) => sync_dir(&self.install.updates),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn path(&self) -> PathBuf {
        self.install.updates.join(SERVICE_BINDING)
    }
}

impl ServiceStop<'_> {
    /// Keep the restart gate closed while waiting for the running launcher to release its lock.
    pub fn wait(&self, mut notify: impl FnMut() -> io::Result<()>) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            match self.install.lock("launcher.lock") {
                Ok(_idle) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "waiting for the managed release launcher to stop timed out",
                ));
            }
            notify()?;
            thread::sleep(Duration::from_millis(50));
        }
    }
}
