//! WorkspaceRecord 的 SQLite 登记：三张表，经基础存储服务访问，不设外键。
//!
//! - `workspace`：标识、规范路径、随附属性和时间。
//! - `workspace_session`：WorkspaceRecord 与会话的关联，`session_id` 唯一，保证一个会话最多关联一个
//!   WorkspaceRecord。
//! - `workspace_sequence`：WorkspaceRecord 标识的序号，只增不减。

use crate::{
    clock,
    workspace::{WorkspaceError, WorkspaceId, WorkspaceRecord},
};
use cordis_plugin_sdk::ServiceRef;
use std::{
    future::Future,
    path::{Path, PathBuf},
};
use storage_contracts::services::StorageService;
use storage_contracts::storage::{
    DatabaseHandle, DbColumn, DbColumnType, DbFilter, DbIndex, DbRecord, DbSchema, DbTableSchema,
    DbValue, DbWriteOperation, OrderDirection, StorageError,
};
use tokio::sync::Mutex;

const WORKSPACE: &str = "workspace";
const WORKSPACE_SESSION: &str = "workspace_session";
const SEQUENCE: &str = "workspace_sequence";
const PAGE_ROWS: usize = 500;

/// 一个插件代次使用的登记库。数据库句柄按需打开并缓存；存储服务更换代次后重新打开。
pub(crate) struct Repository {
    storage: ServiceRef<StorageService>,
    path: PathBuf,
    handle: Mutex<Option<DatabaseHandle>>,
}

impl Repository {
    pub(crate) fn new(storage: ServiceRef<StorageService>, path: PathBuf) -> Self {
        Self {
            storage,
            path,
            handle: Mutex::new(None),
        }
    }

    /// 打开数据库并确认表结构；已打开时不重复执行。
    pub(crate) async fn open(&self) -> Result<(), WorkspaceError> {
        self.acquire().await.map(|_| ())
    }

    /// 关闭数据库句柄。
    pub(crate) async fn close(&self) -> Result<(), WorkspaceError> {
        match self.handle.lock().await.take() {
            Some(handle) => handle.close().await.map_err(map_error),
            None => Ok(()),
        }
    }

    pub(crate) async fn find_by_path(
        &self,
        root_path: &Path,
    ) -> Result<Option<WorkspaceRecord>, WorkspaceError> {
        let root_text = root_path.to_string_lossy().into_owned();
        self.attempt(|handle| {
            let root_text = root_text.clone();
            async move {
                let rows = handle
                    .db_query(
                        WORKSPACE.into(),
                        DbFilter {
                            eq: vec![("root_path".into(), DbValue::Text(root_text))],
                            limit: Some(1),
                            ..DbFilter::default()
                        },
                    )
                    .await
                    .map_err(map_error)?;
                rows.first().map(parse_workspace).transpose()
            }
        })
        .await
    }

    pub(crate) async fn find_by_id(
        &self,
        id: &str,
    ) -> Result<Option<WorkspaceRecord>, WorkspaceError> {
        let id = id.to_owned();
        self.attempt(|handle| {
            let id = id.clone();
            async move {
                let rows = handle
                    .db_query(
                        WORKSPACE.into(),
                        DbFilter {
                            eq: vec![("id".into(), DbValue::Text(id))],
                            limit: Some(1),
                            ..DbFilter::default()
                        },
                    )
                    .await
                    .map_err(map_error)?;
                rows.first().map(parse_workspace).transpose()
            }
        })
        .await
    }

    /// 当前的标识序号；尚未分配时为 0。
    pub(crate) async fn sequence(&self) -> Result<u64, WorkspaceError> {
        self.attempt(|handle| async move {
            let rows = handle
                .db_query(
                    SEQUENCE.into(),
                    DbFilter {
                        eq: vec![("name".into(), DbValue::Text(SEQUENCE_NAME.into()))],
                        limit: Some(1),
                        ..DbFilter::default()
                    },
                )
                .await
                .map_err(map_error)?;
            Ok(rows
                .first()
                .and_then(|row| row.get("value"))
                .and_then(|value| match value {
                    DbValue::Integer(value) => u64::try_from(*value).ok(),
                    _ => None,
                })
                .unwrap_or(0))
        })
        .await
    }

    /// 在同一个事务里推进序号并写入 WorkspaceRecord。序号或目录已被占用时存储拒绝，返回
    /// [`WorkspaceError::Rejected`]。
    pub(crate) async fn insert_workspace(
        &self,
        workspace: &WorkspaceRecord,
    ) -> Result<(), WorkspaceError> {
        let record = workspace_record(workspace);
        let sequence = workspace.id.sequence();
        self.attempt(|handle| {
            let record = record.clone();
            async move {
                handle
                    .db_transaction(vec![
                        DbWriteOperation::Upsert {
                            table: SEQUENCE.into(),
                            record: DbRecord::from([
                                ("name".into(), DbValue::Text(SEQUENCE_NAME.into())),
                                (
                                    "value".into(),
                                    DbValue::Integer(
                                        i64::try_from(sequence)
                                            .map_err(|_| WorkspaceError::Rejected)?,
                                    ),
                                ),
                            ]),
                        },
                        DbWriteOperation::Insert {
                            table: WORKSPACE.into(),
                            record,
                        },
                    ])
                    .await
                    .map(|_| ())
                    .map_err(map_error)
            }
        })
        .await
    }

    /// 删除 WorkspaceRecord 及其全部关联；返回 WorkspaceRecord 是否存在。
    pub(crate) async fn delete_workspace(&self, id: &str) -> Result<bool, WorkspaceError> {
        let id = id.to_owned();
        self.attempt(|handle| {
            let id = id.clone();
            async move {
                let results = handle
                    .db_transaction(vec![
                        DbWriteOperation::Delete {
                            table: WORKSPACE_SESSION.into(),
                            filter: id_filter("workspace_id", &id),
                        },
                        DbWriteOperation::Delete {
                            table: WORKSPACE.into(),
                            filter: id_filter("id", &id),
                        },
                    ])
                    .await
                    .map_err(map_error)?;
                Ok(results.last().copied().unwrap_or(0) > 0)
            }
        })
        .await
    }

    /// 分页读出全部 WorkspaceRecord。
    pub(crate) async fn list_workspaces(&self) -> Result<Vec<WorkspaceRecord>, WorkspaceError> {
        let mut workspaces = Vec::new();
        self.page(WORKSPACE, "id", parse_workspace, &mut workspaces)
            .await?;
        Ok(workspaces)
    }

    /// 分页读出全部关联，元素为 `(workspace_id, session_id)`。
    pub(crate) async fn list_associations(&self) -> Result<Vec<(String, String)>, WorkspaceError> {
        let mut associations = Vec::new();
        self.page(
            WORKSPACE_SESSION,
            "session_id",
            parse_association,
            &mut associations,
        )
        .await?;
        Ok(associations)
    }

    /// 会话当前关联的 WorkspaceRecord 标识。
    pub(crate) async fn association(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, WorkspaceError> {
        let session_id = session_id.to_owned();
        self.attempt(|handle| {
            let session_id = session_id.clone();
            async move {
                let rows = handle
                    .db_query(
                        WORKSPACE_SESSION.into(),
                        DbFilter {
                            eq: vec![("session_id".into(), DbValue::Text(session_id))],
                            limit: Some(1),
                            ..DbFilter::default()
                        },
                    )
                    .await
                    .map_err(map_error)?;
                Ok(rows
                    .first()
                    .and_then(|row| row.get("workspace_id"))
                    .and_then(|value| match value {
                        DbValue::Text(value) => Some(value.clone()),
                        _ => None,
                    }))
            }
        })
        .await
    }

    /// 关联到指定 WorkspaceRecord 的会话标识。
    pub(crate) async fn list_session_associations(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<String>, WorkspaceError> {
        let workspace_id = workspace_id.to_owned();
        let rows = self
            .attempt(|handle| {
                let workspace_id = workspace_id.clone();
                async move {
                    let mut rows = Vec::new();
                    let mut offset = 0;
                    loop {
                        let page = handle
                            .db_query(
                                WORKSPACE_SESSION.into(),
                                DbFilter {
                                    eq: vec![(
                                        "workspace_id".into(),
                                        DbValue::Text(workspace_id.clone()),
                                    )],
                                    order_by: Some(("session_id".into(), OrderDirection::Asc)),
                                    offset: Some(offset),
                                    limit: Some(PAGE_ROWS),
                                },
                            )
                            .await
                            .map_err(map_error)?;
                        let count = page.len();
                        rows.extend(page);
                        if count < PAGE_ROWS {
                            return Ok(rows);
                        }
                        offset += PAGE_ROWS as u64;
                    }
                }
            })
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| match row.get("session_id") {
                Some(DbValue::Text(session_id)) => Some(session_id.clone()),
                _ => None,
            })
            .collect())
    }

    /// 在同一个事务里把会话关联到 WorkspaceRecord 并更新 WorkspaceRecord 的更新时间。会话已有的关联
    /// （无论指向哪个 WorkspaceRecord）一并移除。
    pub(crate) async fn attach(
        &self,
        workspace_id: &str,
        session_id: &str,
        attached_at: &str,
    ) -> Result<(), WorkspaceError> {
        let workspace_id = workspace_id.to_owned();
        let session_id = session_id.to_owned();
        let attached_at = attached_at.to_owned();
        self.attempt(|handle| {
            let (workspace_id, session_id, attached_at) = (
                workspace_id.clone(),
                session_id.clone(),
                attached_at.clone(),
            );
            async move {
                handle
                    .db_transaction(vec![
                        DbWriteOperation::Delete {
                            table: WORKSPACE_SESSION.into(),
                            filter: id_filter("session_id", &session_id),
                        },
                        DbWriteOperation::Insert {
                            table: WORKSPACE_SESSION.into(),
                            record: DbRecord::from([
                                ("workspace_id".into(), DbValue::Text(workspace_id.clone())),
                                ("session_id".into(), DbValue::Text(session_id)),
                                ("attached_at".into(), DbValue::Text(attached_at)),
                            ]),
                        },
                        DbWriteOperation::Update {
                            table: WORKSPACE.into(),
                            filter: id_filter("id", &workspace_id),
                            changes: DbRecord::from([(
                                "updated_at".into(),
                                DbValue::Text(clock::now()),
                            )]),
                        },
                    ])
                    .await
                    .map(|_| ())
                    .map_err(map_error)
            }
        })
        .await
    }

    /// 在同一个事务里移除会话的关联并更新 WorkspaceRecord 的更新时间。
    pub(crate) async fn detach(
        &self,
        workspace_id: &str,
        session_id: &str,
        updated_at: &str,
    ) -> Result<(), WorkspaceError> {
        let workspace_id = workspace_id.to_owned();
        let session_id = session_id.to_owned();
        let updated_at = updated_at.to_owned();
        self.attempt(|handle| {
            let (workspace_id, session_id, updated_at) =
                (workspace_id.clone(), session_id.clone(), updated_at.clone());
            async move {
                handle
                    .db_transaction(vec![
                        DbWriteOperation::Delete {
                            table: WORKSPACE_SESSION.into(),
                            filter: DbFilter {
                                eq: vec![
                                    ("workspace_id".into(), DbValue::Text(workspace_id.clone())),
                                    ("session_id".into(), DbValue::Text(session_id)),
                                ],
                                ..DbFilter::default()
                            },
                        },
                        DbWriteOperation::Update {
                            table: WORKSPACE.into(),
                            filter: id_filter("id", &workspace_id),
                            changes: DbRecord::from([(
                                "updated_at".into(),
                                DbValue::Text(updated_at),
                            )]),
                        },
                    ])
                    .await
                    .map(|_| ())
                    .map_err(map_error)
            }
        })
        .await
    }

    /// 按主键升序分页读出整张表。
    async fn page<T>(
        &self,
        table: &'static str,
        order_column: &'static str,
        parse: fn(&DbRecord) -> Result<T, WorkspaceError>,
        output: &mut Vec<T>,
    ) -> Result<(), WorkspaceError> {
        let mut offset = 0;
        loop {
            let rows = self
                .attempt(|handle| async move {
                    handle
                        .db_query(
                            table.into(),
                            DbFilter {
                                eq: Vec::new(),
                                order_by: Some((order_column.into(), OrderDirection::Asc)),
                                offset: Some(offset),
                                limit: Some(PAGE_ROWS),
                            },
                        )
                        .await
                        .map_err(map_error)
                })
                .await?;
            let count = rows.len();
            output.reserve(count);
            for row in &rows {
                output.push(parse(row)?);
            }
            if count < PAGE_ROWS {
                return Ok(());
            }
            offset += PAGE_ROWS as u64;
        }
    }

    /// 取得缓存的数据库句柄；没有时打开。存储句柄失效时重新打开并重试一次。
    async fn attempt<T, F, Fut>(&self, operation: F) -> Result<T, WorkspaceError>
    where
        F: Fn(DatabaseHandle) -> Fut,
        Fut: Future<Output = Result<T, WorkspaceError>>,
    {
        let first = self.acquire().await?;
        match operation(first).await {
            Err(WorkspaceError::Unavailable) => {
                self.release().await;
                let second = self.acquire().await?;
                operation(second).await
            }
            other => other,
        }
    }

    async fn acquire(&self) -> Result<DatabaseHandle, WorkspaceError> {
        let mut slot = self.handle.lock().await;
        if let Some(handle) = slot.as_ref() {
            return Ok(handle.clone());
        }
        let handle = self.connect().await?;
        *slot = Some(handle.clone());
        Ok(handle)
    }

    async fn release(&self) {
        if let Some(handle) = self.handle.lock().await.take() {
            let _ = handle.close().await;
        }
    }

    async fn connect(&self) -> Result<DatabaseHandle, WorkspaceError> {
        let path = self.path.clone();
        let handle = self
            .storage
            .call_async(move |storage, _| async move { storage.open_database(path).await })
            .await
            .map_err(|_| WorkspaceError::Unavailable)?
            .map_err(map_error)?;
        handle.db_ensure_schema(schema()).await.map_err(map_error)?;
        Ok(handle)
    }
}

const SEQUENCE_NAME: &str = "workspace_id";

fn schema() -> DbSchema {
    DbSchema {
        tables: vec![
            DbTableSchema {
                name: SEQUENCE.into(),
                columns: vec![
                    DbColumn {
                        name: "name".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "value".into(),
                        value_type: DbColumnType::Integer,
                        nullable: false,
                    },
                ],
                primary_key: vec!["name".into()],
                indexes: Vec::new(),
            },
            DbTableSchema {
                name: WORKSPACE.into(),
                columns: vec![
                    DbColumn {
                        name: "id".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "root_path".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "additional_roots".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "env".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "permission_mode".into(),
                        value_type: DbColumnType::Text,
                        nullable: true,
                    },
                    DbColumn {
                        name: "created_at".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "updated_at".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                ],
                primary_key: vec!["id".into()],
                indexes: vec![DbIndex {
                    name: "workspace_root_path".into(),
                    columns: vec!["root_path".into()],
                    unique: true,
                }],
            },
            DbTableSchema {
                name: WORKSPACE_SESSION.into(),
                columns: vec![
                    DbColumn {
                        name: "workspace_id".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "session_id".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                    DbColumn {
                        name: "attached_at".into(),
                        value_type: DbColumnType::Text,
                        nullable: false,
                    },
                ],
                primary_key: vec!["workspace_id".into(), "session_id".into()],
                indexes: vec![DbIndex {
                    name: "workspace_session_session_id".into(),
                    columns: vec!["session_id".into()],
                    unique: true,
                }],
            },
        ],
    }
}

fn id_filter(column: &str, value: &str) -> DbFilter {
    DbFilter {
        eq: vec![(column.into(), DbValue::Text(value.into()))],
        ..DbFilter::default()
    }
}

fn workspace_record(workspace: &WorkspaceRecord) -> DbRecord {
    DbRecord::from([
        ("id".into(), DbValue::Text(workspace.id.as_str().to_owned())),
        (
            "root_path".into(),
            DbValue::Text(workspace.root_path.to_string_lossy().into_owned()),
        ),
        (
            "additional_roots".into(),
            DbValue::Text(json(&workspace.additional_roots)),
        ),
        ("env".into(), DbValue::Text(json(&workspace.env))),
        (
            "permission_mode".into(),
            workspace
                .permission_mode
                .clone()
                .map_or(DbValue::Null, DbValue::Text),
        ),
        (
            "created_at".into(),
            DbValue::Text(workspace.created_at.clone()),
        ),
        (
            "updated_at".into(),
            DbValue::Text(workspace.updated_at.clone()),
        ),
    ])
}

fn json<T: serde::Serialize>(value: &[T]) -> String {
    serde_json::to_string(value).expect("workspace details serialize to JSON")
}

fn parse_workspace(row: &DbRecord) -> Result<WorkspaceRecord, WorkspaceError> {
    let text = |key: &str| match row.get(key) {
        Some(DbValue::Text(value)) => Ok(value.clone()),
        _ => Err(WorkspaceError::Rejected),
    };
    let decode =
        |key: &str| text(key).map_or_else(|_| Default::default(), decode_json::<Vec<String>>);
    let pairs = |key: &str| {
        text(key).map_or_else(|_| Default::default(), decode_json::<Vec<(String, String)>>)
    };
    Ok(WorkspaceRecord {
        id: WorkspaceId::parse(&text("id")?).ok_or(WorkspaceError::Rejected)?,
        root_path: PathBuf::from(text("root_path")?),
        additional_roots: decode("additional_roots"),
        env: pairs("env"),
        permission_mode: match row.get("permission_mode") {
            Some(DbValue::Text(value)) => Some(value.clone()),
            _ => None,
        },
        created_at: text("created_at")?,
        updated_at: text("updated_at")?,
    })
}

fn decode_json<T: serde::de::DeserializeOwned + Default>(value: String) -> T {
    serde_json::from_str(&value).unwrap_or_default()
}

fn parse_association(row: &DbRecord) -> Result<(String, String), WorkspaceError> {
    let text = |key: &str| match row.get(key) {
        Some(DbValue::Text(value)) => Ok(value.clone()),
        _ => Err(WorkspaceError::Rejected),
    };
    Ok((text("workspace_id")?, text("session_id")?))
}

fn map_error(error: StorageError) -> WorkspaceError {
    match error {
        StorageError::InvalidPath(_)
        | StorageError::InvalidQuery(_)
        | StorageError::InvalidUpdate(_)
        | StorageError::Conflict(_)
        | StorageError::ResourceLimit(_) => WorkspaceError::Rejected,
        _ => WorkspaceError::Unavailable,
    }
}
