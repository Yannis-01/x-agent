use super::{
    Phase, ReleaseInstall,
    records::{Record, read_record},
    sync_dir, write_atomic,
};
use serde::{Deserialize, Serialize};
use std::{fs, io};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartRequest {
    generation: u64,
}

impl ReleaseInstall {
    pub(crate) fn request_restart(&self) -> io::Result<bool> {
        if self.stop_requested()? {
            return Ok(false);
        }
        match self.lock("launcher.lock") {
            Ok(_idle) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        let _transaction = self.update_lock()?;
        let state = self.status()?;
        if state.state != Phase::Staged {
            return Ok(false);
        }
        write_atomic(
            &self.updates.join("restart.json"),
            &serde_json::to_vec(&RestartRequest {
                generation: state.generation,
            })?,
        )?;
        Ok(true)
    }

    pub(super) fn take_restart(&self) -> io::Result<bool> {
        let path = self.updates.join("restart.json");
        let restart = match read_record::<RestartRequest>(&path)? {
            Record::Missing => return Ok(false),
            Record::Damaged => None,
            Record::Valid(restart) => Some(restart),
        };
        fs::remove_file(&path)?;
        sync_dir(&self.updates)?;
        let Some(restart) = restart else {
            self.log_launcher("invalid_restart_request", serde_json::Value::Null);
            return Ok(false);
        };
        let state = self.status()?;
        Ok(state.state == Phase::Staged && state.generation == restart.generation)
    }
}
