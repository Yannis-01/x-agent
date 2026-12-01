//! 会话读写端口的装配和访问。托管端口保留 Cordis 代次检查。

use super::ServerState;
use core_contracts::{SessionBranchWriter, SessionCreator, SessionMessageReader};
use std::sync::Arc;

impl ServerState {
    /// Forgets the session's read-before-write records after its archive or
    /// deletion committed. Reads still in flight can no longer record.
    pub(crate) fn end_file_session(&self, session: core_contracts::SessionId) {
        if let Some(files) = &self.file_system {
            files.end_session(session);
        }
    }

    pub(crate) fn bind_session_creator(
        &mut self,
        service: Arc<crate::sessions::SessionCreateService>,
    ) {
        self.session_creator = Some(service);
    }

    pub(crate) fn bind_session_deletion(
        &mut self,
        service: Arc<crate::session_deletion::SessionDeletionService>,
    ) {
        self.session_deletion = Some(service);
    }

    pub(crate) fn session_deletion(
        &self,
    ) -> Option<Arc<crate::session_deletion::SessionDeletionService>> {
        self.session_deletion.clone()
    }

    pub(crate) fn bind_session_lifecycle(
        &mut self,
        service: Arc<crate::session_lifecycle::SessionLifecycleService>,
    ) {
        self.session_lifecycle = Some(service);
    }

    /// 使用托管端口时保留代次检查。独立嵌入入口可以直接使用自己的 SQLite 后端。
    pub(crate) fn session_lifecycle_backend(&self) -> Option<crate::session_lifecycle::Backend> {
        use crate::session_lifecycle::Backend;
        match &self.session_lifecycle {
            Some(service) => Some(Backend::Managed(service.clone())),
            None if self.verified_events.is_none() => self.storage.clone().map(Backend::Standalone),
            None => None,
        }
    }

    pub(crate) fn bind_session_branch(
        &mut self,
        service: Arc<crate::session_branches::SessionBranchService>,
    ) {
        self.session_branch = Some(service);
    }

    pub(crate) fn session_branch_writer(&self) -> Option<Arc<dyn SessionBranchWriter>> {
        match &self.session_branch {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let writer: Arc<dyn SessionBranchWriter> = Arc::new(store.clone());
                writer
            }),
            None => None,
        }
    }

    pub(crate) fn bind_session_messages(
        &mut self,
        service: Arc<crate::session_messages::SessionMessageService>,
    ) {
        self.session_messages = Some(service);
    }

    pub(crate) fn session_message_reader(&self) -> Option<Arc<dyn SessionMessageReader>> {
        match &self.session_messages {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let reader: Arc<dyn SessionMessageReader> = Arc::new(store.clone());
                reader
            }),
            None => None,
        }
    }

    pub(crate) fn bind_session_catalog(
        &mut self,
        service: Arc<crate::session_catalog::SessionCatalogService>,
    ) {
        self.session_catalog = Some(service);
    }

    pub(crate) fn session_catalog_reader(
        &self,
    ) -> Option<Arc<dyn core_contracts::SessionCatalogReader>> {
        match &self.session_catalog {
            Some(service) => Some(service.clone()),
            // 嵌入式状态与夹具没有插件装配。生产状态安装读端口后不会走此分支。
            None => self.storage.as_ref().map(|store| {
                let backend: Arc<dyn core_contracts::SessionCatalogReader> =
                    Arc::new(store.clone());
                backend
            }),
        }
    }

    pub(crate) fn session_creator(&self) -> Option<&dyn SessionCreator> {
        match &self.session_creator {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn SessionCreator),
        }
    }

    pub(crate) fn bind_session_artifacts(
        &mut self,
        service: Arc<crate::session_artifacts::SessionArtifactService>,
    ) {
        self.session_artifacts = Some(service);
    }

    /// 产物端口只在发布代次仍活跃时交给读取方，文件访问仍须复核会话归属。
    pub(crate) fn session_artifact_reader(
        &self,
    ) -> Option<Arc<crate::session_artifacts::SessionArtifactService>> {
        self.session_artifacts
            .as_ref()
            .filter(|service| service.is_active())
            .cloned()
    }

    pub(crate) fn bind_session_projection(
        &mut self,
        service: Arc<crate::session_projection::SessionProjectionService>,
    ) {
        self.session_projection = Some(service);
    }

    pub(crate) fn session_projection_reader(
        &self,
    ) -> Option<Arc<dyn core_contracts::SessionProjectionReader>> {
        match &self.session_projection {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let reader: Arc<dyn core_contracts::SessionProjectionReader> =
                    Arc::new(store.clone());
                reader
            }),
            None => None,
        }
    }

    pub(crate) fn allows_ephemeral_session_access(&self) -> bool {
        self.session_projection.is_none()
            && self.verified_events.is_none()
            && self.storage.is_none()
    }

    pub(crate) fn bind_session_export(
        &mut self,
        service: Arc<crate::session_export::SessionExportService>,
    ) {
        self.session_export = Some(service);
    }

    pub(crate) fn session_export_store(
        &self,
    ) -> Option<Arc<crate::session_export::SessionExportService>> {
        self.session_export.clone()
    }
}
