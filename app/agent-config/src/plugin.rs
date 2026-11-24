//! 发布与配置写入方共享的 Profile 快照源。

use crate::{ConfigSnapshot, PublishedProfile, PublishedRateLimits};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub struct ProfileService {
    publication: PublishedProfile,
    cancellation: GenerationCancellation,
}

impl Service for ProfileService {
    const NAME: &'static str = "codeagent.profile";
}

impl ProfileService {
    /// 热变更的读写边界必须共享同一个已经装配的发布源。
    pub fn owns_publication(&self, publication: &PublishedProfile) -> bool {
        self.publication.same_source(publication)
    }

    pub fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    /// 读取当前共享快照。已经取得的快照继续供在途 Turn 使用。
    pub fn current(&self) -> Option<Arc<ConfigSnapshot>> {
        if !self.is_active() {
            return None;
        }
        let snapshot = self.publication.current();
        self.is_active().then_some(snapshot)
    }

    /// 限流器读取原发布通道中的变更历史，写入权仍归持久化提交方。
    pub fn rate_limits_since(&self, revision: u64) -> Option<PublishedRateLimits> {
        if !self.is_active() {
            return None;
        }
        let rates = self.publication.rate_limits_since(revision);
        self.is_active().then_some(rates)
    }
}

#[derive(Default)]
pub struct ProfilePlugin;

impl ProfilePlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for ProfilePlugin {
    type Config = PublishedProfile;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ProfileService::NAME
    }

    fn prepare(&self, publication: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(publication)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: ApplyContext,
        publication: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(ProfileService {
            publication: publication.clone(),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
