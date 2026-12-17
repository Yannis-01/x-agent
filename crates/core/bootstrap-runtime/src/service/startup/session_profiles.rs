//! Trusted, per-host bindings. A malformed mapping never falls back to a global model.
use super::super::workspace_requirements::WorkspaceRequirements;
use codeagent_plugin_model_providers::{LoopbackModelProvider, LoopbackModelService};
use cordis_plugin_sdk::GenerationCancellation;
use core_runtime_services::llm::profiles::{SessionProfile, SessionProfiles};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, net::SocketAddr, path::Path, sync::Arc};
use zeroize::Zeroizing;

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Config {
    profiles: BTreeMap<String, Definition>,
    sessions: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum CredentialRef {
    Vault(String),
    // The isolated executable harness has no access to a user's credential store.
    #[cfg(debug_assertions)]
    FixtureEnv(String),
}

impl CredentialRef {
    fn resolve(&self) -> Option<Zeroizing<String>> {
        match self {
            Self::Vault(version) => agent_local_credentials::load_model_credential(version)
                .ok()
                .flatten()
                .map(|key| Zeroizing::new(key.as_str().to_owned())),
            #[cfg(debug_assertions)]
            Self::FixtureEnv(name) => {
                if !name.starts_with("CODEAGENT_SESSION_PROFILE_")
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    return None;
                }
                std::env::var(name).ok().map(Zeroizing::new)
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Definition {
    revision: u64,
    owner: Option<String>,
    address: SocketAddr,
    model: String,
    credential_ref: CredentialRef,
    #[serde(default)]
    extensions: Vec<String>,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid session profile bindings",
    )
}

pub(super) async fn mount(
    runtime: &mut super::BuiltinRuntime,
    data_dir: &Path,
    requirements: WorkspaceRequirements,
) -> io::Result<()> {
    let path = data_dir.join("session-profiles.json");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 1 << 20 => {}
        Ok(_) => return Err(invalid()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    let config: Config = serde_json::from_slice(&std::fs::read(&path)?).map_err(|_| invalid())?;
    let plugin = codeagent_plugin_cac_llm::LlmRuntimePlugin::session_profiles(move |generation| {
        catalog(&path, &requirements, &config, generation)
    });
    runtime
        .mount_service::<_, SessionProfiles>(plugin, ())
        .await?;
    Ok(())
}

fn catalog(
    source: &Path,
    requirements: &WorkspaceRequirements,
    c: &Config,
    generation: GenerationCancellation,
) -> io::Result<SessionProfiles> {
    let mut profiles = BTreeMap::new();
    for (name, def) in &c.profiles {
        if name.is_empty()
            || name.len() > 80
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || def.revision == 0
            || def.owner.as_deref().is_some_and(|o| o.trim().is_empty())
            || !def.address.ip().is_loopback()
            || def.address.port() == 0
            || def.model.trim().is_empty()
        {
            return Err(invalid());
        }
        // Missing credentials disable only this profile.
        let catalog = def
            .credential_ref
            .resolve()
            .filter(|key| !key.trim().is_empty())
            .and_then(|key| {
                LoopbackModelProvider::new(def.address, def.model.clone(), Some(key.as_str())).ok()
            })
            .and_then(|provider| {
                let local = LoopbackModelService::for_generation(provider, generation.clone());
                codeagent_plugin_cac_llm::fixed_provider_catalog(local.model_ref(), Arc::new(local))
                    .ok()
            })
            .map(Arc::new);
        let model = agent_runtime_contracts::execution_and_scheduling::ModelRef::new(
            "codeagent.provider.loopback-text",
            def.model.clone(),
        );
        // A stale recovery cannot silently adopt a different owner or secret reference,
        // even when a configuration author forgot to increment the revision.
        let digest = Sha256::digest(serde_json::to_vec(def).map_err(|_| invalid())?);
        let identity = format!("{name}@{}:{digest:x}", def.revision);
        profiles.insert(
            identity.clone(),
            Arc::new(SessionProfile {
                identity,
                owner: def.owner.clone(),
                model,
                catalog,
            }),
        );
    }
    if c.sessions.iter().any(|(session, name)| {
        session.trim().is_empty() || session == "*" || !c.profiles.contains_key(name)
    }) {
        return Err(invalid());
    }
    // The trusted provider set is fixed for a host generation. An atomic replacement can
    // reassign an enrolled session; deleted or changed definitions never inherit a key.
    if !c.sessions.is_empty() {
        let grants = c
            .sessions
            .iter()
            .map(|(session, name)| {
                let extensions = c.profiles[name].extensions.iter().cloned().collect();
                (session.clone(), extensions)
            })
            .collect();
        requirements.restrict_sessions(grants)?;
    }
    let declarations = c.profiles.clone();
    let path = source.to_owned();
    let requirements = requirements.clone();
    let service = SessionProfiles::new(
        c.sessions.keys().cloned().collect(),
        profiles,
        move |session| {
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.len() > 1 << 20 {
                return None;
            }
            let next: Config = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let name = next.sessions.get(session)?;
            let profile = next.profiles.get(name)?;
            if declarations.get(name) != Some(profile)
                || !requirements.select_extensions(session, &profile.extensions)
            {
                return None;
            }
            let digest = Sha256::digest(serde_json::to_vec(profile).ok()?);
            Some(format!("{name}@{}:{digest:x}", profile.revision))
        },
    );
    Ok(service)
}
