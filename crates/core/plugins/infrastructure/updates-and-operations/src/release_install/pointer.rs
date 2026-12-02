//! Version pointer metadata. Only the validated version and revision select an executable.

use super::{
    Build, ReleaseInstall, Status, invalid, records::read_record, sync_dir, version_dir_at,
    write_atomic,
};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{fs, io, path::Path};

const CANDIDATE_TIME: &str = "staged-build-time.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VersionPointer {
    pub(super) build: Build,
    pub(super) build_time: Option<String>,
    previous: Option<Build>,
    previous_build_time: Option<String>,
    generation: Option<u64>,
    committed_at: Option<String>,
}

impl VersionPointer {
    pub(super) fn existing(build: Build) -> Self {
        Self {
            build,
            build_time: None,
            previous: None,
            previous_build_time: None,
            generation: None,
            committed_at: None,
        }
    }

    pub(super) fn switching(
        build: Build,
        build_time: Option<String>,
        previous: Option<&Self>,
        generation: u64,
    ) -> Self {
        Self {
            build,
            build_time,
            previous: previous.map(|pointer| pointer.build.clone()),
            previous_build_time: previous.and_then(|pointer| pointer.build_time.clone()),
            generation: Some(generation),
            committed_at: None,
        }
    }

    pub(super) fn confirm(&mut self, committed_at: u64) -> io::Result<()> {
        let instant = i64::try_from(committed_at)
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .ok_or_else(|| invalid("invalid release commit time"))?;
        self.committed_at = Some(instant.to_rfc3339_opts(SecondsFormat::Secs, true));
        Ok(())
    }

    pub(super) fn matches_committed_state(&self, state: &Status) -> bool {
        self.committed_at.is_some()
            && self.generation == Some(state.generation)
            && state.confirmed.as_ref() == Some(&self.build)
            && self.previous == state.previous
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPointer {
    version: String,
    commit_id: String,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

impl StoredPointer {
    fn into_pointer(self) -> io::Result<VersionPointer> {
        let value = |key| self.metadata.get(key).and_then(Value::as_str);
        let time = |key| {
            value(key)
                .filter(|time| valid_build_time(time))
                .map(str::to_owned)
        };
        let previous = value("previousVersion")
            .zip(value("previousCommitId"))
            .and_then(|(version, commit)| Build::installed(version, commit).ok());
        Ok(VersionPointer {
            build: Build::installed(&self.version, &self.commit_id)?,
            build_time: time("buildTime"),
            previous,
            previous_build_time: time("previousBuildTime"),
            generation: self.metadata.get("generation").and_then(Value::as_u64),
            committed_at: time("committedAt"),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StagedBuildTime {
    generation: u64,
    build: Build,
    build_time: String,
}

impl ReleaseInstall {
    pub(super) fn version_pointer(&self, name: &str) -> io::Result<Option<VersionPointer>> {
        Ok(read_record::<StoredPointer>(&self.root.join(name))?
            .into_valid()
            .and_then(|pointer| pointer.into_pointer().ok()))
    }

    pub(super) fn bootable_version_pointer(
        &self,
        name: &str,
    ) -> io::Result<Option<VersionPointer>> {
        if let Some(pointer) = self.version_pointer(name)?
            && self.version_executable(&pointer.build)?.is_some()
        {
            return Ok(Some(pointer));
        }
        Ok(None)
    }

    pub(super) fn bootable_pointer(&self, name: &str) -> io::Result<Option<Build>> {
        Ok(self
            .bootable_version_pointer(name)?
            .map(|pointer| pointer.build))
    }

    pub(super) fn pointer_for_build(&self, build: &Build) -> VersionPointer {
        for name in ["current.json", "previous.json"] {
            if let Ok(Some(pointer)) = self.version_pointer(name)
                && pointer.build == *build
            {
                return pointer;
            }
        }
        VersionPointer::existing(build.clone())
    }

    pub(super) fn write_pointer(
        &self,
        name: &str,
        pointer: Option<&VersionPointer>,
    ) -> io::Result<()> {
        if let Some(pointer) = pointer {
            self.write_pointer_for_root(name, pointer, &self.root)
        } else {
            match fs::remove_file(self.root.join(name)) {
                Ok(()) => sync_dir(&self.root),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    pub(super) fn write_pointer_for_root(
        &self,
        name: &str,
        pointer: &VersionPointer,
        published_root: &Path,
    ) -> io::Result<()> {
        let directory = version_dir_at(published_root, &pointer.build);
        write_atomic(
            &self.root.join(name),
            &serde_json::to_vec(&json!({
                "version": pointer.build.version,
                "commitId": pointer.build.commit_id,
                "buildTime": pointer.build_time,
                "path": directory.to_str(),
                "previousVersion": pointer.previous.as_ref().map(|build| &build.version),
                "previousCommitId": pointer.previous.as_ref().map(|build| &build.commit_id),
                "previousBuildTime": pointer.previous_build_time,
                "generation": pointer.generation,
                "committedAt": pointer.committed_at,
            }))?,
        )
    }

    pub(super) fn record_staged_build_time(
        &self,
        generation: u64,
        build: &Build,
        build_time: &str,
    ) -> io::Result<()> {
        let time = StagedBuildTime {
            generation,
            build: build.clone(),
            build_time: build_time.to_owned(),
        };
        write_atomic(
            &self.updates.join(CANDIDATE_TIME),
            &serde_json::to_vec(&time)?,
        )
    }

    pub(super) fn staged_build_time(&self, status: &Status) -> Option<String> {
        let build = status.candidate.as_ref()?;
        read_record::<StagedBuildTime>(&self.updates.join(CANDIDATE_TIME))
            .ok()?
            .into_valid()
            .filter(|record| {
                record.generation == status.generation
                    && record.build == *build
                    && valid_build_time(&record.build_time)
            })
            .map(|record| record.build_time)
    }
}

pub(super) fn valid_build_time(value: &str) -> bool {
    (20..=40).contains(&value.len()) && DateTime::parse_from_rfc3339(value).is_ok()
}
