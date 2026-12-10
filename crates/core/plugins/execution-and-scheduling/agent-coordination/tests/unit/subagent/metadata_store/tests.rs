//! `metadata_store` 的契约：目录与文件名、`camelCase` 正文、读取语义与越界标识的拒绝。
//!
//! 用例直接驱动存储层，因此经 `src/subagent/metadata_store.rs` 的 `#[cfg(test)]` + `#[path]`
//! 入口挂进 lib 测试目标。落盘用的是 [`DiskFileStore`]（直连真实临时目录）：`subagents/` 目录
//! 有没有被建出来、文件里到底写了什么，都只能靠磁盘上的结果回答。

// 与其他单元测试共用同一份替身文件：多个 `#[path]` 入口会让 clippy 把同一个文件算作被加载
// 多次。这是本仓测试基座的既有形态（辅助文件只能放在 `tests/support/`），因此只在本入口放行。
#[allow(clippy::duplicate_mod)]
#[path = "../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use std::path::PathBuf;
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, SubagentForm, SubagentMetadata, SubagentMetadataLocation,
    SubagentMetadataStore,
};
use core_contracts::{AgentId, CancellationToken, SessionId};
use fs_contracts::FileSystemService;
use tempfile::TempDir;

use super::metadata_for;
use crate::subagent::types::DispatchPlan;
use crate::subagent::{MetadataStoreLayer, MockSessionDataDirectory};

use fake_services::DiskFileStore;

/// 用例里的父会话标识。
const PARENT_SESSION: &str = "parent-session";
/// 用例里的子代理标识。
const AGENT: &str = "agent-1";

/// 一次存储层用例的装配：临时项目根目录 + 共享同一个根目录的存储层。
struct Rig {
    /// 项目根目录；会话目录是它下面的 `{session_id}`。
    directory: TempDir,
    /// 被测存储层。
    store: MetadataStoreLayer,
}

impl Rig {
    /// 装配一份空的项目根目录。
    fn new() -> Self {
        let directory = TempDir::new().expect("a temporary directory is available");
        // 元数据必须真的落盘才谈得上验证"目录被建出来""正文按 camelCase 序列化"，而真实的 fs
        // 插件只能经 Cordis 上下文装配，因此这里用直连磁盘的替身。
        let store = MetadataStoreLayer::new(
            Arc::new(FileSystemService::new(DiskFileStore::new())),
            Arc::new(MockSessionDataDirectory::new(
                directory.path().to_path_buf(),
            )),
            CancellationToken::new(),
        );
        Self { directory, store }
    }

    /// 元数据文件路径：`{root}/{parent_session}/subagents/agent-{agent}.meta.json`。
    fn metadata_path(&self) -> PathBuf {
        self.directory
            .path()
            .join(PARENT_SESSION)
            .join("subagents")
            .join(format!("agent-{AGENT}.meta.json"))
    }

    /// 一份定位：父会话与子代理标识取用例常量。
    fn location(&self) -> SubagentMetadataLocation {
        SubagentMetadataLocation {
            parent_session_id: SessionId::from(PARENT_SESSION),
            agent_id: AgentId::from(AGENT),
        }
    }

    /// 一份四个字段都有的元数据。
    fn metadata() -> SubagentMetadata {
        SubagentMetadata {
            agent_type: Some("reviewer".to_owned()),
            worktree_path: Some(PathBuf::from("/worktrees/agent-1")),
            nested_agent_depth: Some(1),
            description: Some("review the change".to_owned()),
        }
    }
}

#[tokio::test]
async fn writing_creates_the_subagents_directory_and_the_metadata_file() {
    let rig = Rig::new();
    assert!(
        !rig.metadata_path().exists(),
        "the fixture starts without a metadata file"
    );

    rig.store
        .write_metadata(&rig.location(), Rig::metadata())
        .await
        .expect("the temporary directory accepts the metadata");

    let path = rig.metadata_path();
    assert!(path.is_file(), "the metadata file is created at {path:?}");
    assert!(
        path.parent().is_some_and(|parent| parent.is_dir()),
        "the subagents directory is created before the file"
    );
}

#[tokio::test]
async fn the_metadata_document_uses_camel_case_keys_and_skips_absent_ones() {
    let rig = Rig::new();
    rig.store
        .write_metadata(&rig.location(), Rig::metadata())
        .await
        .expect("the temporary directory accepts the metadata");

    let text = std::fs::read_to_string(rig.metadata_path()).expect("the metadata file is readable");
    let value: serde_json::Value =
        serde_json::from_str(&text).expect("the metadata file is a JSON document");
    let object = value.as_object().expect("the metadata is a JSON object");

    // 字段名属于文件格式契约：改成 snake_case 会让既有文件读不出来。
    assert_eq!(object["agentType"], "reviewer");
    assert_eq!(object["worktreePath"], "/worktrees/agent-1");
    assert_eq!(object["nestedAgentDepth"], 1);
    assert_eq!(object["description"], "review the change");
    assert_eq!(object.len(), 4, "no key is invented: {object:?}");

    // 没有的事实整个键都不出现（不是 `null`）：读方据此区分"未知"与"已知为空"。
    rig.store
        .write_metadata(&rig.location(), SubagentMetadata::default())
        .await
        .expect("the temporary directory accepts an empty metadata");
    let text = std::fs::read_to_string(rig.metadata_path()).expect("the metadata file is readable");
    assert_eq!(
        text.trim(),
        "{}",
        "an empty record serialises to an empty object"
    );
}

#[tokio::test]
async fn reading_an_unwritten_agent_returns_none() {
    let rig = Rig::new();
    let read = rig
        .store
        .read_metadata(&rig.location())
        .await
        .expect("a missing metadata file is not an error");
    assert_eq!(read, None);
    assert!(
        !rig.metadata_path().exists(),
        "reading never creates the file or its directory"
    );
}

#[tokio::test]
async fn reading_round_trips_the_written_record() {
    let rig = Rig::new();
    rig.store
        .write_metadata(&rig.location(), Rig::metadata())
        .await
        .expect("the temporary directory accepts the metadata");

    let read = rig
        .store
        .read_metadata(&rig.location())
        .await
        .expect("the written metadata is readable")
        .expect("the metadata file exists");
    assert_eq!(read, Rig::metadata());
}

#[tokio::test]
async fn writing_replaces_the_previous_record() {
    let rig = Rig::new();
    rig.store
        .write_metadata(&rig.location(), Rig::metadata())
        .await
        .expect("the temporary directory accepts the metadata");

    // 一份元数据对应一个子代理：重放这次派发时后者才是当前取值，因此写入是整体替换。
    let replacement = SubagentMetadata {
        agent_type: Some("explorer".to_owned()),
        ..SubagentMetadata::default()
    };
    rig.store
        .write_metadata(&rig.location(), replacement.clone())
        .await
        .expect("the temporary directory accepts the replacement");

    let read = rig
        .store
        .read_metadata(&rig.location())
        .await
        .expect("the replaced metadata is readable")
        .expect("the metadata file exists");
    assert_eq!(read, replacement);
}

#[tokio::test]
async fn reading_a_corrupt_document_reports_a_metadata_error() {
    let rig = Rig::new();
    let path = rig.metadata_path();
    std::fs::create_dir_all(path.parent().expect("the metadata file has a parent"))
        .expect("the temporary directory accepts the subagents directory");
    std::fs::write(&path, b"{\"agentType\": ").expect("the temporary directory accepts the write");

    let error = rig
        .store
        .read_metadata(&rig.location())
        .await
        .expect_err("a corrupt metadata document is an error, not an empty record");
    assert_eq!(error.code(), "meta");
    // 损坏的元数据不静默当成"没有"：调用方据此区分"没有记录"与"记录坏了"。
    assert!(matches!(error, AgentCoordinationError::Meta { .. }));
    assert_eq!(
        std::fs::read_to_string(&path).expect("the corrupt file is still readable"),
        "{\"agentType\": ",
        "a corrupt metadata document is left untouched"
    );
}

#[tokio::test]
async fn identifiers_that_could_escape_the_session_directory_are_refused() {
    let rig = Rig::new();
    for agent_id in ["..", "../escape", "a/b", "a\\b", "a:b", ""] {
        let location = SubagentMetadataLocation {
            parent_session_id: SessionId::from(PARENT_SESSION),
            agent_id: AgentId::from(agent_id),
        };
        let error = rig
            .store
            .write_metadata(&location, SubagentMetadata::default())
            .await
            .expect_err("an identifier that is not one path segment is refused");
        assert_eq!(error.code(), "meta", "{agent_id:?} is refused");

        let error = rig
            .store
            .read_metadata(&location)
            .await
            .expect_err("an identifier that is not one path segment is refused");
        assert_eq!(error.code(), "meta", "{agent_id:?} is refused");
    }

    let error = rig
        .store
        .write_metadata(
            &SubagentMetadataLocation {
                parent_session_id: SessionId::from("../escape"),
                agent_id: AgentId::from(AGENT),
            },
            SubagentMetadata::default(),
        )
        .await
        .expect_err("a session id that is not one path segment is refused");
    assert_eq!(error.code(), "meta");
}

#[test]
fn the_metadata_record_is_projected_from_the_dispatch_plan() {
    let mut plan = DispatchPlan {
        agent_id: AgentId::from(AGENT),
        caller: CallerContext {
            session_id: SessionId::from(PARENT_SESSION),
            agent_id: AgentId::from("lead"),
            agent_type: None,
        },
        parent_session_id: SessionId::from(PARENT_SESSION),
        parent_agent_id: Some(AgentId::from("lead")),
        depth: 2,
        form: SubagentForm::Sync,
        definition_name: "reviewer".to_owned(),
        system_prompt: "You review changes.".to_owned(),
        tool_policy: None,
        model: None,
        permission_mode: None,
        isolation: None,
        max_turns: None,
        input: DispatchInput {
            description: "review".to_owned(),
            task_prompt: "review the change".to_owned(),
            agent_type: Some("reviewer".to_owned()),
            ..DispatchInput::default()
        },
    };

    let metadata = metadata_for(&plan);
    assert_eq!(metadata.agent_type.as_deref(), Some("reviewer"));
    assert_eq!(metadata.nested_agent_depth, Some(2));
    assert_eq!(metadata.description.as_deref(), Some("review"));
    // 隔离工作区还没落地：计划里没有工作区，元数据也不编造一个。
    assert_eq!(metadata.worktree_path, None);

    // 空描述按"没有"处理，不写成空串。
    plan.input.description.clear();
    assert_eq!(metadata_for(&plan).description, None);
}
