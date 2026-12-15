//! Cordis adapter for the recovery report component.

use crate::recovery::{RecoveryReportBackend, register};
use agent_runtime_contracts::services::{RecoveryEvidenceService, RecoveryStoreService};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, io, sync::Arc};
use updates_and_operations_contracts::recovery::RecoveryReportSource;

/// Publishes the recovery evidence read port and registers the report routes.
pub struct RecoveryEvidencePlugin;

impl Plugin for RecoveryEvidencePlugin {
    type Config = String;
    type Input = String;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        RecoveryEvidenceService::NAME
    }

    fn prepare(&self, schema: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(schema)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<RecoveryStoreService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = ctx
            .service_snapshot::<RecoveryStoreService>()
            .map_err(io::Error::other)?;
        let backend = RecoveryReportBackend::new(schema.clone(), storage);
        let source = Arc::new(RecoveryReportSource::new(backend.clone()));
        ctx.provide(source.clone()).map_err(io::Error::other)?;
        ctx.provide(Arc::new(RecoveryEvidenceService::new(backend)))
            .map_err(io::Error::other)?;
        if let Ok(server) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = server.registrar_for(&ctx).map_err(io::Error::other)?;
            register(&ctx, &registrar, source, ctx.context().clone())?;
        }
        Ok(())
    }
}
