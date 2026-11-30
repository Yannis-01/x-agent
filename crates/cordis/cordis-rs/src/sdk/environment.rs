//! Immutable environment snapshots. Never modifies the process environment.
//! Dotenv parsing/expansion follows the versions recorded in third-party notices.
mod dotenv;
mod expand;
use crate::Service;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug)]
pub struct EnvironmentLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_total_bytes: usize,
    pub max_work_bytes: usize,
    pub max_expansions: usize,
    pub max_entries: usize,
}
impl Default for EnvironmentLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 1024 * 1024,
            max_output_bytes: 1024 * 1024,
            max_total_bytes: 8 * 1024 * 1024,
            max_work_bytes: 16 * 1024 * 1024,
            max_expansions: 8192,
            max_entries: 8192,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EnvironmentError {
    #[error("environment key is empty or contains '=' or NUL")]
    InvalidKey,
    #[error("environment value contains NUL")]
    InvalidValue,
    #[error("process environment contains a non-Unicode key or value")]
    NonUnicode,
    #[error("environment input exceeds the configured byte limit")]
    InputLimit,
    #[error("environment contains too many variables")]
    EntryLimit,
    #[error("environment expansion exceeds the configured work or output limit")]
    ExpansionLimit,
    #[error("environment mode must contain only ASCII letters, digits, '_' or '-'")]
    InvalidMode,
    #[error("could not read environment file {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Debug deliberately omits values, which commonly contain credentials.
#[derive(Clone, Default)]
pub struct Environment(Arc<BTreeMap<String, String>>);
impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("variables", &self.len())
            .finish_non_exhaustive()
    }
}
impl Service for Environment {
    const NAME: &'static str = "env";
}
impl Environment {
    pub fn from_pairs<I, K, V>(pairs: I) -> Result<Self, EnvironmentError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut result = BTreeMap::new();
        for (key, value) in pairs {
            let (key, value) = (key.into(), value.into());
            validate(&key, &value)?;
            result.insert(key, value);
        }
        Ok(Self(Arc::new(result)))
    }
    /// Read once; later process changes do not alter this snapshot.
    pub fn capture() -> Result<Self, EnvironmentError> {
        let pairs = std::env::vars_os()
            .map(|(key, value)| {
                Ok((
                    key.into_string()
                        .map_err(|_| EnvironmentError::NonUnicode)?,
                    value
                        .into_string()
                        .map_err(|_| EnvironmentError::NonUnicode)?,
                ))
            })
            .collect::<Result<Vec<_>, EnvironmentError>>()?;
        Self::from_pairs(pairs)
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Sorted keys; suitable for Command::envs without global mutation.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }
    pub fn overlay(&self, other: &Environment) -> Self {
        let mut result = (*self.0).clone();
        result.extend((*other.0).clone());
        Self(Arc::new(result))
    }
    pub fn expand(&self, value: &str) -> Result<String, EnvironmentError> {
        expand::value(
            value,
            self,
            &BTreeMap::new(),
            EnvironmentLimits::default(),
            &mut expand::Budget::new(EnvironmentLimits::default()),
        )
        .map(|value| expand::unescape(&value))
    }
}

/// Later files replace earlier values; process values, including empty strings,
/// take final precedence. File variable expansion is progressive, in declaration
/// order, matching dotenv-expand 13 rather than a hidden read of std::env.
#[derive(Clone)]
pub struct EnvironmentBuilder {
    base: Environment,
    entries: Vec<(String, String)>,
    limits: EnvironmentLimits,
}
impl EnvironmentBuilder {
    pub fn new(base: Environment) -> Self {
        Self {
            base,
            entries: Vec::new(),
            limits: EnvironmentLimits::default(),
        }
    }
    pub fn limits(mut self, limits: EnvironmentLimits) -> Self {
        self.limits = limits;
        self
    }
    /// Like dotenv.parse, lines which are not assignments are ignored.
    /// A failed addition leaves this builder unchanged.
    pub fn add_dotenv(&mut self, source: &str) -> Result<&mut Self, EnvironmentError> {
        if source.len() > self.limits.max_input_bytes {
            return Err(EnvironmentError::InputLimit);
        }
        let mut candidate = self.entries.clone();
        if source.contains('\0') {
            return Err(EnvironmentError::InvalidValue);
        }
        let mut positions: BTreeMap<String, usize> = candidate
            .iter()
            .enumerate()
            .map(|(index, (key, _))| (key.clone(), index))
            .collect();
        for (key, value) in dotenv::parse(source, self.limits.max_entries)? {
            validate(&key, &value)?;
            if let Some(index) = positions.get(&key) {
                candidate[*index].1 = value;
            } else {
                positions.insert(key.clone(), candidate.len());
                candidate.push((key, value));
            }
            if candidate.len() > self.limits.max_entries {
                return Err(EnvironmentError::EntryLimit);
            }
        }
        self.entries = candidate;
        Ok(self)
    }
    /// Blocking filesystem adapter: use during startup or in spawn_blocking.
    /// Missing files are skipped; permission/encoding/read failures are errors.
    pub fn load_dotenv_files(
        &mut self,
        directory: &Path,
        mode: &str,
    ) -> Result<&mut Self, EnvironmentError> {
        if mode.is_empty()
            || !mode
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            return Err(EnvironmentError::InvalidMode);
        }
        let mut candidate = self.clone();
        for name in [
            ".env".to_owned(),
            ".env.local".into(),
            format!(".env.{mode}"),
            format!(".env.{mode}.local"),
        ] {
            let path = directory.join(name);
            let file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(EnvironmentError::Read { path, source }),
            };
            let mut content = String::new();
            file.take(self.limits.max_input_bytes.saturating_add(1) as u64)
                .read_to_string(&mut content)
                .map_err(|source| EnvironmentError::Read { path, source })?;
            candidate.add_dotenv(&content)?;
        }
        *self = candidate;
        Ok(self)
    }
    pub fn finish(self) -> Result<Environment, EnvironmentError> {
        if self.base.len() > self.limits.max_entries {
            return Err(EnvironmentError::EntryLimit);
        }
        let mut running = BTreeMap::new();
        let mut total = self.base.iter().fold(0_usize, |sum, (key, value)| {
            sum.saturating_add(key.len()).saturating_add(value.len())
        });
        if total > self.limits.max_total_bytes {
            return Err(EnvironmentError::ExpansionLimit);
        }
        let mut budget = expand::Budget::new(self.limits);
        // JavaScript object enumeration puts canonical u32 keys first.
        let mut entries = self.entries;
        entries.sort_by_key(|(key, _)| {
            key.parse::<u32>()
                .ok()
                .filter(|n| *n != u32::MAX && n.to_string() == *key)
                .map_or((1, 0), |n| (0, n))
        });
        for (key, raw) in entries {
            let value = match self
                .base
                .get(&key)
                .filter(|value| !value.is_empty() && *value != raw)
            {
                Some(value) => value.to_owned(),
                None => expand::value(&raw, &self.base, &running, self.limits, &mut budget)?,
            };
            total = total.saturating_add(key.len()).saturating_add(value.len());
            if total > self.limits.max_total_bytes {
                return Err(EnvironmentError::ExpansionLimit);
            }
            running.insert(key, expand::unescape(&value));
        }
        // @cordisjs/env restores the process snapshot after expansion, so empty
        // process values win even where dotenv-expand itself uses truthiness.
        running.extend((*self.base.0).clone());
        if running.len() > self.limits.max_entries {
            return Err(EnvironmentError::EntryLimit);
        }
        Ok(Environment(Arc::new(running)))
    }
}
fn validate(key: &str, value: &str) -> Result<(), EnvironmentError> {
    if key.is_empty() || key.contains(['=', '\0']) {
        return Err(EnvironmentError::InvalidKey);
    }
    if value.contains('\0') {
        return Err(EnvironmentError::InvalidValue);
    }
    Ok(())
}
