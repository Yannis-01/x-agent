//! 已撤销 Worker 只通过历史签名和宿主文件证明结算调用，不取得进程或派发句柄。

use super::{
    effect::{ConfirmedReference, EffectDescriptor, EffectEvidence, EffectKey},
    files::ArtifactFiles,
    recovery::settle_historical_effects,
    worker::{ACTION, artifact_descriptor, artifact_policy_version},
};
use crate::{InstalledPluginInventory, ServerState};
use codeagent_plugin_extension_management::{
    PermissionSet, PluginManifest, PluginPackagePin, RuntimeKind,
};
use codeagent_plugin_sandbox_isolation::executor::SAVE_NOTE_CAPABILITY;
use core_contracts::ExternalInvocationKind;
use std::io;

pub(super) fn settle(
    state: &ServerState,
    files: &ArtifactFiles,
    inventory: &InstalledPluginInventory,
) {
    let Some(ledger) = state.effect_ledger() else {
        return;
    };
    let Ok(packages) = ledger.reconcile_packages(
        ExternalInvocationKind::Executor,
        SAVE_NOTE_CAPABILITY,
        ACTION,
    ) else {
        tracing::warn!(
            reason = "historical_artifact_scan_failed",
            "effect reconciliation deferred"
        );
        return;
    };
    for package in packages {
        let pin = PluginPackagePin {
            version: package.version,
            package_sha256: package.digest,
        };
        let manifest = match inventory.verified_revoked_manifest(&package.plugin_id, &pin) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => continue,
            Err(_) => {
                tracing::warn!(
                    reason = "historical_artifact_package_unverified",
                    "effect reconciliation deferred"
                );
                continue;
            }
        };
        if accepts_artifact_manifest(&manifest) {
            settle_historical_effects(
                state,
                &HistoricalArtifact {
                    files,
                    plugin_id: &package.plugin_id,
                    pin: &pin,
                    policy_version: artifact_policy_version(&pin.package_sha256),
                },
            );
        }
    }
}

fn accepts_artifact_manifest(manifest: &PluginManifest) -> bool {
    manifest.runtime_kind == RuntimeKind::Worker
        && manifest.permissions == PermissionSet::default()
        && matches!(manifest.capabilities.as_slice(), [capability]
            if capability.capability_type == "executor" && capability.name == SAVE_NOTE_CAPABILITY
                && capability.service_version == 1)
}

struct HistoricalArtifact<'a> {
    files: &'a ArtifactFiles,
    plugin_id: &'a str,
    pin: &'a PluginPackagePin,
    policy_version: String,
}

impl EffectEvidence for HistoricalArtifact<'_> {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        artifact_descriptor(
            self.plugin_id,
            &self.pin.version,
            &self.pin.package_sha256,
            &self.policy_version,
        )
    }

    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        codeagent_plugin_agent_runtime_v2::v1::effects::artifact::artifact_evidence(
            self.files.clone(),
        )
        .verify_effect(key)
    }
}
