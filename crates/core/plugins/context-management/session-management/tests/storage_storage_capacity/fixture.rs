//! 使用公开存储接口准备可重现的本地文件、会话和应用写入命令。

use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, SessionCreate, SqliteStore,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) struct Fixture {
    pub(super) store: SqliteStore,
    pub(super) now: String,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl Fixture {
    pub(super) fn open() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("capacity.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        let now = store.current_utc_timestamp().unwrap();
        let inspect = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mode: String = inspect
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(inspect);
        Self {
            store,
            now,
            path,
            _directory: directory,
        }
    }

    pub(super) fn session(&self, id: String) -> Session {
        let request_id = format!("create:{id}");
        self.store
            .create_local_session(SessionCreate {
                session_id: &id,
                request_id: &request_id,
                idempotency_key: &request_id,
                workspace_id: "workspace-local",
                title: "容量基准夹具",
                config_profile: "default",
            })
            .unwrap();
        Session {
            branch: format!("branch-{id}"),
            id,
        }
    }

    pub(super) fn file_sizes(&self) -> Value {
        let mut wal = self.path.as_os_str().to_owned();
        wal.push("-wal");
        // 最后一个连接关闭时可能清空 WAL，证据记录工作负载结束且连接仍打开时的大小。
        json!({"database_bytes": file_size(&self.path), "wal_bytes": file_size(Path::new(&wal))})
    }
}

fn file_size(path: &Path) -> u64 {
    match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("无法读取 SQLite 夹具文件大小: {error}"),
    }
}

pub(super) struct Session {
    pub(super) id: String,
    pub(super) branch: String,
}

pub(super) struct Payload {
    pub(super) json: String,
    pub(super) digest: String,
}

impl Payload {
    pub(super) fn with_size(bytes: usize) -> Self {
        let json = format!("\"{}\"", "x".repeat(bytes.checked_sub(2).unwrap()));
        let digest = format!("{:x}", Sha256::digest(json.as_bytes()));
        Self { json, digest }
    }
}

pub(super) struct Admission<'a> {
    session: &'a Session,
    turn: String,
    input: String,
    queue_entry: String,
    request: String,
}

impl<'a> Admission<'a> {
    pub(super) fn new(session: &'a Session, index: usize) -> Self {
        let turn = format!("{}:turn:{index}", session.id);
        Self {
            session,
            input: format!("{turn}:input"),
            queue_entry: format!("{turn}:queue"),
            request: format!("{turn}:request"),
            turn,
        }
    }

    pub(super) fn command<'b>(
        &'b self,
        payload: &'b Payload,
        now: &'b str,
    ) -> MessageTurnAdmission<'b> {
        MessageTurnAdmission {
            turn_id: &self.turn,
            session_id: &self.session.id,
            branch_id: &self.session.branch,
            input_message_id: &self.input,
            config_snapshot_id: "config-default",
            plugin_versions_json: "{}",
            secret_reference_versions_json: "{}",
            budget_snapshot_json: "{}",
            queue_entry_id: &self.queue_entry,
            request_id: &self.request,
            idempotency_key: &self.request,
            input_reference: &self.input,
            role: "user",
            content_json: Some(&payload.json),
            content_digest: &payload.digest,
            now,
        }
    }
}

pub(super) fn append(fixture: &Fixture, session: &Session, id: &str, payload: &Payload) {
    // 只用合成持久事实测量事件表事务，避免模拟真实通知或业务副作用。
    fixture
        .store
        .append_event(
            id,
            &session.id,
            None,
            "CapacityFixtureFact",
            1,
            Some(&payload.json),
            &payload.digest,
            None,
            &fixture.now,
        )
        .unwrap();
}
