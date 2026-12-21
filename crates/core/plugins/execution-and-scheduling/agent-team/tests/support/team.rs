//! 团队持久化的最小装配：真实临时目录加 [`fake_services`] 的三个替身。
//!
//! 团队档案与消息箱都需要真的目录、真的字节与真的文件名（"损坏的档案保持字节不变"、"分片按
//! 文件名枚举"、"`seq` 从文件尾续上"这类断言无法在纯内存里做），而真实的 fs / storage 插件
//! 只能经 Cordis 上下文装配——本 crate 的测试不依赖 `cordis-rs`。因此这里的装配是"契约形状、
//! 直连磁盘"：`FileSystemService`/`StorageService`/`SessionMetaService` 都是真实的服务句柄，
//! 只是实现换成了 [`DiskFileStore`]、[`DiskJsonl`] 与 [`FakeSessionMeta`]。
//!
//! 两个直连磁盘的替身共享同一个临时目录，因此"文件系统看到的分片"与"存储读写的分片"是同一个
//! 文件——这正是不用内存映射的理由。
//!
//! 团队目录由档案层在写入前建出（[`TeamPaths::ensure_team_dir`]，裁决 53），因此用例可以直接
//! 调 `save`；[`TeamHarness::create_team`] 只用于"先布置一份原始档案文本"这类前提。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_team_contracts::team::{Member, TeamManifest};
use chrono::Utc;
use core_contracts::{AgentId, CancellationToken, SessionId};
use fs_contracts::FileSystemService;
use tempfile::TempDir;

use codeagent_plugin_agent_team::team::{
    ArchiveLayer, IdentityLayer, Mailbox, MailboxLayer, TeamArchive, TeamPaths,
};

use super::fake_services::{
    DiskFileStore, DiskJsonl, FakeSessionMeta, session_meta_service, storage_service,
};

/// 一次团队持久化测试用的装配；替身句柄与服务句柄共享同一份状态。
pub struct TeamHarness {
    /// 临时目录：`Drop` 时清理，档案与邮箱都落在它下面。
    directory: TempDir,
    /// 磁盘文件系统替身：用例用它脚本化写失败与并发写。
    pub fs: DiskFileStore,
    /// 直连磁盘的 JSONL 替身：用例用它布置损坏分片。
    pub storage: DiskJsonl,
    /// 会话元数据替身：用例用它断言游标键与脚本化"会话已关闭"。
    pub meta: FakeSessionMeta,
    /// 文件系统服务句柄。
    fs_service: Arc<FileSystemService>,
    /// 存储服务句柄。
    storage_service: Arc<storage_contracts::services::StorageService>,
    /// 会话元数据服务句柄。
    meta_service: Arc<context_management_contracts::session::service::SessionMetaService>,
    /// 团队目录布局：根目录是临时目录下的 `teams`。
    paths: TeamPaths,
    /// 域内取消信号：本批用例不取消它。
    signal: CancellationToken,
}

impl Default for TeamHarness {
    /// 与 [`TeamHarness::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl TeamHarness {
    /// 装配一份空的临时工作区。
    pub fn new() -> Self {
        let directory = TempDir::new().expect("a temporary directory is available");
        let paths = TeamPaths::new(directory.path().join("teams"));
        let fs = DiskFileStore::new();
        let storage = DiskJsonl::new();
        let meta = FakeSessionMeta::new();
        Self {
            fs_service: Arc::new(FileSystemService::new(fs.clone())),
            storage_service: storage_service(storage.clone()),
            meta_service: session_meta_service(meta.clone()),
            directory,
            fs,
            storage,
            meta,
            paths,
            signal: CancellationToken::new(),
        }
    }

    /// 临时目录的根；档案与邮箱都在它下面。
    pub fn root(&self) -> &Path {
        self.directory.path()
    }

    /// 团队目录布局。
    pub fn paths(&self) -> &TeamPaths {
        &self.paths
    }

    /// 真实文件系统服务句柄；任务历史层与档案层共用同一份存储。
    pub fn fs_service(&self) -> Arc<FileSystemService> {
        Arc::clone(&self.fs_service)
    }

    /// 用本装配的上游服务构造档案层。
    pub fn archive(&self) -> ArchiveLayer {
        ArchiveLayer::new(
            self.fs_service.clone(),
            self.paths.clone(),
            self.signal.clone(),
        )
    }

    /// 共享的档案层句柄：身份层与生命周期层都按它读档案。
    ///
    /// 每次构造一个新的层没有状态差异（层本身不缓存），共享 `Arc` 只是为了让生命周期层的字段
    /// 类型（`Arc<dyn TeamArchive>`）与装配方在真实宿主里取到的形状一致。
    pub fn archive_service(&self) -> Arc<dyn TeamArchive> {
        Arc::new(self.archive())
    }

    /// 用本装配的上游服务构造消息箱层；每次调用都是一个新的层，模拟"重启后重新打开"。
    pub fn mailbox(&self) -> MailboxLayer {
        MailboxLayer::new(
            self.storage_service.clone(),
            self.fs_service.clone(),
            self.meta_service.clone(),
            self.paths.clone(),
            self.signal.clone(),
        )
    }

    /// 共享的消息箱层句柄（理由同 [`TeamHarness::archive_service`]）。
    pub fn mailbox_service(&self) -> Arc<dyn Mailbox> {
        Arc::new(self.mailbox())
    }

    /// 用本装配的会话元数据与档案层构造身份层。
    ///
    /// 身份层需要 `Arc<SessionMetaService>`，而本装配持有的是唯一一份服务句柄，因此它只能从这里
    /// 借出；生命周期层的用例同时需要真实的档案层与真实的指针读写。
    pub fn identity(&self) -> IdentityLayer {
        IdentityLayer::new(self.meta_service.clone(), self.archive_service())
    }

    /// 预建出一支团队的目录（连带 `mailbox` 目录），返回团队目录。
    ///
    /// 档案层在写入前会自己建团队目录，所以正常用例不需要先调它；这里保留给"用 `std::fs`
    /// 直接布置原始档案文本"这类前提（[`TeamHarness::write_manifest_raw`]）。
    pub fn create_team(&self, team_name: &str) -> PathBuf {
        self.paths
            .ensure_team_dir(team_name)
            .expect("the temporary directory accepts the team directory");
        self.paths.team_dir(team_name)
    }

    /// 往磁盘上直接写一段档案文本（可以是非法 JSON）。
    pub fn write_manifest_raw(&self, team_name: &str, text: &str) {
        self.create_team(team_name);
        std::fs::write(self.paths.manifest_path(team_name), text)
            .expect("the temporary directory accepts the manifest");
    }

    /// 读回磁盘上的档案原文，用来断言"损坏的档案字节不变"。
    pub fn manifest_text(&self, team_name: &str) -> String {
        std::fs::read_to_string(self.paths.manifest_path(team_name))
            .expect("the manifest exists on disk")
    }

    /// 往一个分片追加一段原始文本（可以是非法 JSON），并保证目录已存在。
    pub fn write_mailbox_line(&self, team_name: &str, recipient: &str, sender: &str, line: &str) {
        self.paths
            .ensure_mailbox_dir(team_name, recipient)
            .expect("the temporary directory accepts the mailbox directory");
        let path = self.shard_path(team_name, recipient, sender);
        self.storage
            .push_raw(&path, line)
            .expect("the temporary directory accepts the shard line");
    }

    /// 一个发送者到某个收件人的分片路径，用于直接读回原文。
    pub fn shard_path(&self, team_name: &str, recipient: &str, sender: &str) -> PathBuf {
        self.paths
            .mailbox_dir(team_name, recipient)
            .join(format!("{sender}.jsonl"))
    }

    /// 默认会话标识：邮箱游标按它存。
    pub fn recipient_session() -> SessionId {
        SessionId::from("member-session")
    }

    /// 一份可直接落盘的档案；`revision` 由调用方给定，成员表为空。
    pub fn manifest(&self, team_name: &str, revision: u64) -> TeamManifest {
        TeamManifest {
            team_id: format!("team-id-{team_name}"),
            name: team_name.to_owned(),
            description: Some("a test team".to_owned()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            leader_id: AgentId::from("leader"),
            leader_session: Some(SessionId::from("leader-session")),
            allowed_paths: vec!["/work".into()],
            hidden_terminal_pages: Vec::new(),
            teammate_default_model: None,
            teammate_backend: agent_team_contracts::team::TeamBackend::InProcess,
            revision,
            members: Vec::new(),
        }
    }

    /// 一份带单个成员的档案：并发合并的用例靠它区分"谁的成员被保留"。
    pub fn manifest_with_member(
        &self,
        team_name: &str,
        revision: u64,
        member: &str,
    ) -> TeamManifest {
        let mut manifest = self.manifest(team_name, revision);
        manifest.members.push(self.member(member));
        manifest
    }

    /// 一个档案里的成员：字段取固定值，只有名字与标识随入参变化。
    pub fn member(&self, name: &str) -> Member {
        Member {
            member_id: format!("member-id-{name}"),
            name: name.to_owned(),
            member_agent_id: AgentId::from(name),
            agent_type: Some("explorer".to_owned()),
            backend: agent_team_contracts::team::TeamBackend::InProcess,
            cwd: PathBuf::from("/work"),
            initial_task: None,
            model: None,
            color: None,
            force_plan: false,
            status: agent_team_contracts::team::MemberStatus::Idle,
            permission_mode: None,
            joined_at: Utc::now(),
            updated_at: Utc::now(),
            task_id: None,
            pre_plan_mode: None,
        }
    }
}
