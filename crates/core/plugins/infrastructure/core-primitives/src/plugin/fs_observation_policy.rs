use crate::file_system::ObservationMetrics;
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
};
use core_contracts::{
    SessionId,
    config::FsObservationProfile,
    fs::{
        FsEditIntent, FsError, FsErrorCode, FsMutationOwner, FsObservation, FsTargetKey,
        FsWriteIntent,
    },
};
use core_services::base::{
    FsEditIntentEvent, FsIntentArgs, FsObservedArgs, FsObservedEvent, FsSessionEndedEvent,
    FsWriteIntentEvent,
};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

pub struct FsObservationPolicyPlugin;

impl FsObservationPolicyPlugin {
    pub const NAME: &'static str = "fs-observation-policy";
}

#[derive(Clone, Debug)]
pub struct FsObservationPolicyConfig {
    pub max_observed_targets_per_session: usize,
    pub max_sessions: usize,
}

impl Default for FsObservationPolicyConfig {
    fn default() -> Self {
        let defaults = FsObservationProfile::default();
        Self {
            max_observed_targets_per_session: defaults.max_observed_targets_per_session,
            max_sessions: defaults.max_sessions,
        }
    }
}

impl Plugin for FsObservationPolicyPlugin {
    type Config = FsObservationPolicyConfig;
    type Input = FsObservationPolicyConfig;
    type PrepareError = io::Error;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        Self::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, io::Error> {
        if !(16..=65_536).contains(&config.max_observed_targets_per_session)
            || !(1..=4096).contains(&config.max_sessions)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fs observation capacity",
            ));
        }
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), ResourceError> {
        let metrics = Arc::new(ObservationMetrics::new());
        let state = Arc::new(Mutex::new(Observations {
            config: config.clone(),
            sessions: HashMap::new(),
            sequence: 0,
            entries: 0,
            metrics: metrics.clone(),
        }));
        let options = ListenerOptions::global().priority(100);

        let writes = state.clone();
        ctx.on::<FsWriteIntentEvent>(
            Listener::around(move |_, args, _| {
                let decision = lookup(&writes, &args).map(|observation| match observation {
                    Some(FsObservation::Present { version }) => {
                        FsWriteIntent::ReplaceIfVersion { version }
                    }
                    _ => FsWriteIntent::CreateIfAbsent,
                });
                Box::pin(std::future::ready(Ok(decision)))
            })
            .options(options),
        )?;

        let edits = state.clone();
        ctx.on::<FsEditIntentEvent>(
            Listener::around(move |_, args, _| {
                let decision = lookup(&edits, &args).and_then(|observation| match observation {
                    Some(FsObservation::Present { version }) => {
                        Ok(FsEditIntent::ReplaceIfVersion { version })
                    }
                    Some(FsObservation::Absent) => {
                        Err(FsError::new(FsErrorCode::NotFound, "file does not exist"))
                    }
                    None => {
                        metrics.edit_without_observation();
                        Err(FsError::new(
                            FsErrorCode::NotObserved,
                            "read the file before editing it",
                        ))
                    }
                });
                Box::pin(std::future::ready(Ok(decision)))
            })
            .options(options),
        )?;

        let observed = state.clone();
        ctx.on::<FsObservedEvent>(
            Listener::observer_sync(move |_, args| {
                observed
                    .lock()
                    .map_err(|_| CallbackError::new("filesystem observations are unavailable"))?
                    .observe(args);
                Ok(())
            })
            .options(options),
        )?;

        ctx.on::<FsSessionEndedEvent>(
            Listener::observer_sync(move |_, session| {
                state
                    .lock()
                    .map_err(|_| CallbackError::new("filesystem observations are unavailable"))?
                    .end_session(&session);
                Ok(())
            })
            .options(options),
        )?;
        Ok(())
    }
}

fn lookup(
    store: &Mutex<Observations>,
    args: &FsIntentArgs,
) -> Result<Option<FsObservation>, FsError> {
    let mut state = store.lock().map_err(|_| {
        FsError::new(
            FsErrorCode::Unavailable,
            "filesystem observations are unavailable",
        )
    })?;
    let Some(owner) = &args.owner else {
        return Ok(None);
    };
    let sequence = state.next_sequence();
    let entry = state.sessions.get_mut(owner).and_then(|session| {
        let entry = session.targets.get_mut(args.target.key())?;
        session.last_used = sequence;
        Some(entry)
    });
    Ok(entry.map(|entry| {
        entry.last_used = sequence;
        entry.observation.clone()
    }))
}

struct Observations {
    config: FsObservationPolicyConfig,
    sessions: HashMap<FsMutationOwner, SessionObservations>,
    sequence: u64,
    entries: usize,
    metrics: Arc<ObservationMetrics>,
}

#[derive(Default)]
struct SessionObservations {
    last_used: u64,
    targets: HashMap<FsTargetKey, ObservedTarget>,
}

struct ObservedTarget {
    last_used: u64,
    observation: FsObservation,
}

impl Observations {
    fn next_sequence(&mut self) -> u64 {
        self.sequence = self.sequence.saturating_add(1);
        self.sequence
    }

    fn observe(&mut self, args: FsObservedArgs) {
        let Some(owner) = args.owner else {
            return;
        };
        let Some(observation) = args.observation else {
            if let Some(session) = self.sessions.get_mut(&owner) {
                let removed = session.targets.remove(args.target.key()).is_some();
                if session.targets.is_empty() {
                    self.sessions.remove(&owner);
                }
                if removed {
                    self.update_entries(-1);
                }
            }
            return;
        };
        if self.sessions.len() == self.config.max_sessions
            && !self.sessions.contains_key(&owner)
            && let Some(evicted) = self
                .sessions
                .iter()
                .min_by_key(|(_, session)| session.last_used)
                .map(|(key, _)| key.clone())
            && let Some(session) = self.sessions.remove(&evicted)
        {
            let count = session.targets.len();
            self.metrics.evicted(count);
            self.update_entries(-(count as i64));
        }
        let sequence = self.next_sequence();
        let session = self.sessions.entry(owner).or_default();
        let mut delta = 0;
        if session.targets.len() == self.config.max_observed_targets_per_session
            && !session.targets.contains_key(args.target.key())
            && let Some(evicted) = session
                .targets
                .iter()
                .min_by_key(|(_, target)| target.last_used)
                .map(|(key, _)| key.clone())
        {
            session.targets.remove(&evicted);
            self.metrics.evicted(1);
            delta -= 1;
        }
        session.last_used = sequence;
        if session
            .targets
            .insert(
                args.target.key().clone(),
                ObservedTarget {
                    last_used: sequence,
                    observation,
                },
            )
            .is_none()
        {
            delta += 1;
        }
        self.update_entries(delta);
    }

    fn end_session(&mut self, session: &SessionId) {
        let mut removed = 0;
        self.sessions.retain(|owner, observations| {
            if &owner.session_id == session {
                removed += observations.targets.len();
                return false;
            }
            true
        });
        self.update_entries(-(removed as i64));
    }

    fn update_entries(&mut self, delta: i64) {
        self.entries = self.entries.saturating_add_signed(delta as isize);
        self.metrics.entries_changed(delta);
    }
}

impl Drop for Observations {
    fn drop(&mut self) {
        self.metrics.entries_changed(-(self.entries as i64));
    }
}
