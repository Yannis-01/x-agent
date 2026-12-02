//! In-memory snapshots and the shared, atomically replaced JSON cache.

use crate::{
    attribute_store::Values,
    evaluator::{self, EvalResult, Experiment, Feature, SavedGroup},
    model::{
        ConfigPayload, ExperimentPayload, FeatureDefinition, FeatureFlagCacheData, SavedGroupCache,
    },
};
use std::sync::PoisonError;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::RwLock,
};
use time::{OffsetDateTime, format_description::BorrowedFormatItem};

/// In-memory configuration snapshot with an optional shared disk file (detailed design §7).
pub struct FeatureCache {
    path: Option<PathBuf>,
    snapshot: RwLock<Snapshot>,
}

#[derive(Default)]
struct Snapshot {
    data: Option<ConfigPayload>,
    features: HashMap<String, Feature>,
    groups: HashMap<i64, SavedGroup>,
    experiments: HashMap<i64, Experiment>,
}

impl FeatureCache {
    /// Open the cache at the default path `~/.cac/feature-flag-cache.json` (§7.1).
    pub fn new() -> Self {
        Self::with_path(default_cache_path())
    }

    /// Use an explicit shared cache file. None gives an in-memory cache.
    pub fn with_path(path: Option<PathBuf>) -> Self {
        let snapshot = path
            .as_deref()
            .and_then(read)
            .map(Snapshot::from)
            .unwrap_or_default();
        Self {
            path,
            snapshot: RwLock::new(snapshot),
        }
    }

    /// Typed feature definition by key (§7.9).
    pub fn get_feature(&self, key: &str) -> Option<FeatureDefinition> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .data
            .as_ref()?
            .features
            .get(key)
            .map(FeatureDefinition::from)
    }

    /// Saved group by its map key (§7.9).
    pub fn get_saved_group(&self, name: &str) -> Option<SavedGroupCache> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot.data.as_ref()?.saved_groups.get(name).cloned()
    }

    /// Saved group by its numeric identifier (§7.9).
    pub fn get_saved_group_by_id(&self, id: i64) -> Option<SavedGroupCache> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .data
            .as_ref()?
            .saved_groups
            .values()
            .rev()
            .find(|group| group.id == Some(id))
            .cloned()
    }

    /// Every saved group keyed by identifier (§7.9).
    pub fn get_saved_groups_by_id(&self) -> HashMap<i64, SavedGroupCache> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .data
            .iter()
            .flat_map(|data| data.saved_groups.values())
            .filter_map(|group| Some((group.id?, group.clone())))
            .collect()
    }

    /// Experiment by identifier (§7.9).
    pub fn get_experiment(&self, id: i64) -> Option<ExperimentPayload> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .data
            .as_ref()?
            .experiments
            .as_ref()?
            .iter()
            .rev()
            .find_map(|(key, experiment)| {
                (key.parse::<i64>().ok() == Some(id)).then(|| experiment.clone())
            })
    }

    /// Every experiment keyed by identifier (§7.9).
    pub fn get_experiments(&self) -> HashMap<i64, ExperimentPayload> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .data
            .iter()
            .filter_map(|data| data.experiments.as_ref())
            .flatten()
            .filter_map(|(id, experiment)| Some((id.parse().ok()?, experiment.clone())))
            .collect()
    }

    /// Configuration version; 0 before any configuration is loaded (§7.9).
    pub fn get_version(&self) -> i64 {
        self.version().unwrap_or_default()
    }

    /// RFC 3339 timestamp of the last refresh; empty before the first one (§7.9).
    pub fn get_last_refresh_at(&self) -> String {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .data
            .as_ref()
            .and_then(|data| data.last_refresh_at.clone())
            .unwrap_or_default()
    }

    /// Number of features in the snapshot (§7.9).
    pub fn get_feature_count(&self) -> usize {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .features
            .len()
    }

    /// Replace the snapshot, including when the supplied feature table is empty.
    pub fn set_config(&self, mut data: FeatureFlagCacheData) {
        if data.last_refresh_at.is_none() {
            data.last_refresh_at = time_stamp().ok();
        }
        let snapshot = Snapshot::from(data);
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = snapshot;
    }

    /// Reload the shared file; a missing or damaged file keeps the current snapshot (§7.8).
    pub async fn load_disk(&self) -> io::Result<()> {
        self.reload();
        Ok(())
    }

    /// Write the snapshot to the shared file through a PID-suffixed temporary file (§7.7).
    pub async fn save_disk(&self) -> io::Result<()> {
        self.save();
        Ok(())
    }

    /// Drop the snapshot in memory; the disk file is left untouched (§7.9).
    pub fn clear(&self) {
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Snapshot::default();
    }

    pub(crate) fn version(&self) -> Option<i64> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot.data.as_ref().map(|data| data.version)
    }

    pub(crate) fn has_feature(&self, key: &str) -> bool {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .features
            .contains_key(key)
    }

    pub(crate) fn evaluate(&self, key: &str, attributes: &Values) -> Option<EvalResult> {
        let cache = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        let feature = cache.features.get(key)?;
        Some(evaluator::evaluate(
            key,
            feature,
            attributes,
            &cache.experiments,
            &cache.groups,
        ))
    }

    pub(crate) fn reload(&self) -> bool {
        let Some(data) = self.path.as_deref().and_then(read) else {
            return false;
        };
        let replacement = Snapshot::from(data);
        let mut snapshot = self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let changed = match (&snapshot.data, &replacement.data) {
            (Some(old), Some(new)) => {
                old.version != new.version
                    || old.features != new.features
                    || old.saved_groups != new.saved_groups
                    || old.experiments != new.experiments
            }
            _ => true,
        };
        *snapshot = replacement;
        changed
    }

    pub(crate) fn publish(&self, mut data: ConfigPayload) {
        data.last_refresh_at = time_stamp().ok();
        self.set_config(data);
        self.save();
    }

    fn save(&self) {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        if let (Some(path), Some(data)) = (&self.path, &snapshot.data) {
            // Detailed design §7.8: a failed write is silent and retried on the next refresh.
            let _ = persist(path, data);
        }
    }
}

impl Default for FeatureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl From<ConfigPayload> for Snapshot {
    fn from(mut data: ConfigPayload) -> Self {
        for (key, feature) in &mut data.features {
            feature.key_name.get_or_insert_with(|| key.clone());
        }
        let features = data
            .features
            .iter()
            .map(|(key, payload)| (key.clone(), Feature::from(FeatureDefinition::from(payload))))
            .collect();
        let groups = data
            .saved_groups
            .values()
            .filter_map(|group| Some((group.id?, SavedGroup::new(group)?)))
            .collect();
        let experiments = data
            .experiments
            .iter()
            .flatten()
            .filter_map(|(id, experiment)| {
                Some((id.parse().ok()?, Experiment::from(experiment.clone())))
            })
            .collect();
        Self {
            data: Some(data),
            features,
            groups,
            experiments,
        }
    }
}

/// `~/.cac/feature-flag-cache.json`, or `None` when the home directory is unknown (§7.5).
pub fn default_cache_path() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".cac").join("feature-flag-cache.json"))
}

fn read(path: &Path) -> Option<ConfigPayload> {
    let file = fs::File::open(path).ok()?;
    serde_json::from_reader(io::BufReader::new(file)).ok()
}

fn persist(path: &Path, data: &ConfigPayload) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let prefix = format!("feature-flag-cache.json.{}.", std::process::id());
    let mut file = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".tmp")
        .tempfile_in(parent)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn time_stamp() -> io::Result<String> {
    static FORMAT: std::sync::LazyLock<Vec<BorrowedFormatItem<'static>>> =
        std::sync::LazyLock::new(|| {
            // PANIC-SAFETY: the format is a compile-time constant accepted by the `time` parser.
            time::format_description::parse_borrowed::<2>(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z",
            )
            .expect("valid cache timestamp format")
        });
    OffsetDateTime::now_utc()
        .format(&*FORMAT)
        .map_err(io::Error::other)
}
