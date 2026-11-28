//! 联合校验已验签的本机插件装配。安装库中未启用的包不占用活动位置。

use super::{ActivationError, InstalledPluginInventory, PluginActivation, PluginPackagePin};
use codeagent_plugin_extension_management::VerifiedPluginPackage;
use std::{collections::BTreeMap, io};

#[derive(Clone)]
struct Release {
    pin: PluginPackagePin,
    conflicts: Vec<String>,
}

impl From<&VerifiedPluginPackage> for Release {
    fn from(package: &VerifiedPluginPackage) -> Self {
        Self {
            pin: package.into(),
            conflicts: package.plugin().manifest.conflicts.clone(),
        }
    }
}

#[derive(Clone, Default)]
struct Selection {
    active: Option<Release>,
    candidate: Option<Release>,
}

#[derive(Clone, Default)]
pub(super) struct RuntimeComposition(BTreeMap<String, Selection>);

impl RuntimeComposition {
    fn check(&self, id: &str, conflicts: &[String]) -> Result<(), ActivationError> {
        for (other_id, selection) in &self.0 {
            if id == other_id {
                continue;
            }
            for other in selection.active.iter().chain(&selection.candidate) {
                if conflicts.contains(other_id) || other.conflicts.iter().any(|entry| entry == id) {
                    return Err(ActivationError::Conflict);
                }
            }
        }
        Ok(())
    }
}

impl InstalledPluginInventory {
    fn lock_runtime_composition(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, RuntimeComposition>, ActivationError> {
        self.composition.lock().map_err(|_| {
            ActivationError::Installation(
                codeagent_plugin_extension_management::InstallationError::Io(io::Error::other(
                    "plugin runtime composition is unavailable",
                )),
            )
        })
    }

    /// 校验实际要发布的签名清单，无论由冲突哪一侧声明都拒绝。
    pub(crate) fn check_runtime_package(
        &self,
        package: &VerifiedPluginPackage,
    ) -> Result<(), ActivationError> {
        let manifest = &package.plugin().manifest;
        self.lock_runtime_composition()?
            .check(&manifest.plugin_id, &manifest.conflicts)
    }

    pub(crate) fn register_runtime_startup(
        &self,
        packages: &[(String, PluginPackagePin)],
    ) -> io::Result<()> {
        let packages = packages
            .iter()
            .map(|(id, pin)| {
                self.load_pinned(id, pin)
                    .map(|package| (id.as_str(), Release::from(&package)))
                    .map_err(io::Error::other)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut composition = self.lock_runtime_composition().map_err(io::Error::other)?;
        let mut batch = composition.clone();
        for (id, release) in packages {
            // 取消的启动任务可能仍在阻塞线程完成装配。禁止覆盖它的临时位置，直到守卫释放。
            if batch.0.contains_key(id) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("runtime plugin {id} is already reserved"),
                ));
            }
            batch.check(id, &release.conflicts).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("signed plugin composition conflicts at {id}"),
                )
            })?;
            batch.0.entry(id.into()).or_default().active = Some(release);
        }
        *composition = batch;
        Ok(())
    }

    /// 持久选版与运行路由发布之间，旧包和候选包都参与冲突判断。
    pub(super) fn publish_runtime_selection(
        &self,
        id: &str,
        next: Option<&PluginPackagePin>,
        publish: impl FnOnce() -> Result<PluginActivation, ActivationError>,
    ) -> Result<PluginActivation, ActivationError> {
        let candidate = next
            .map(|pin| {
                self.load_pinned(id, pin)
                    .map(|package| Release::from(&package))
            })
            .transpose()?;
        if let Some(candidate) = candidate {
            let mut composition = self.lock_runtime_composition()?;
            composition.check(id, &candidate.conflicts)?;
            composition.0.entry(id.into()).or_default().candidate = Some(candidate);
        }
        let result = publish();
        if let Err(error) = &result
            && !matches!(error, ActivationError::PublicationUncertain(_))
            && let Some(selection) = self.lock_runtime_composition()?.0.get_mut(id)
        {
            // 选版未写入时释放本次候选。落盘期间其他插件仍能读取保留证据。
            selection.candidate = None;
        }
        result
    }

    pub(crate) fn publish_activation_with_command_if<Permit>(
        &self,
        id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: &PluginPackagePin,
        next: Option<&PluginPackagePin>,
        command_digest: &str,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_runtime_selection(id, next, || {
            self.store.publish_activation_with_command_if(
                id,
                expected,
                Some(bootstrap),
                next,
                &self.trust,
                command_digest,
                allow,
            )
        })
    }

    pub(crate) fn finish_runtime_selection(&self, id: &str, active: Option<&PluginPackagePin>) {
        let Ok(mut composition) = self.lock_runtime_composition() else {
            return;
        };
        if let Some(active) = active {
            if let Some(selection) = composition.0.get_mut(id)
                && selection
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| &candidate.pin == active)
            {
                selection.active = selection.candidate.take();
            }
        } else {
            composition.0.remove(id);
        }
    }

    /// 释放被紧急撤销包的占位，不清除并发准备的其它版本。
    pub(super) fn retire_runtime_selection(&self, id: &str, pin: &PluginPackagePin) {
        let Ok(mut composition) = self.lock_runtime_composition() else {
            return;
        };
        if let Some(selection) = composition.0.get_mut(id) {
            if selection
                .active
                .as_ref()
                .is_some_and(|release| &release.pin == pin)
            {
                selection.active = None;
            }
            if selection
                .candidate
                .as_ref()
                .is_some_and(|release| &release.pin == pin)
            {
                selection.candidate = None;
            }
            if selection.active.is_none() && selection.candidate.is_none() {
                composition.0.remove(id);
            }
        }
    }
}
