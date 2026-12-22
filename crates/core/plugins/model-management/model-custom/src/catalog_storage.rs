use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
use storage_contracts::{
    services::StorageService,
    storage::{
        DatabaseHandle, DbColumn, DbColumnType, DbFilter, DbRecord, DbSchema, DbTableSchema,
        DbValue, StorageError,
    },
};
use tokio::sync::Mutex;

const TABLE: &str = "custom_provider_models_cache";
const CACHE_KEY: &str = "cache_key";
const SCOPE_KEY: &str = "scope_key";
const PAYLOAD: &str = "payload_json";
const FETCHED_AT: &str = "fetched_at";
pub struct CatalogDatabase {
    storage: Arc<StorageService>,
    path: PathBuf,
    state: Mutex<DatabaseState>,
}

#[derive(Default)]
struct DatabaseState {
    handle: Option<DatabaseHandle>,
    retired: bool,
    schema_conflict: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CatalogRow {
    pub payload: String,
    pub fetched_at: Option<String>,
}

#[derive(Clone)]
pub(super) struct CatalogKey {
    cache_key: String,
    scope_key: String,
}

impl CatalogKey {
    pub fn new(cache_key: &str, scope: Option<&core_contracts::ModelRouteScope>) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"codeagent.custom-model-catalog.scope.v1");
        if let Some(scope) = scope {
            digest.update([1]);
            digest.update((scope.owner_id.len() as u64).to_be_bytes());
            digest.update(scope.owner_id.as_bytes());
            if let Some(workspace) = &scope.workspace_id {
                digest.update([1]);
                digest.update(workspace.as_bytes());
            } else {
                digest.update([0]);
            }
        } else {
            // The data directory isolates the deployment's user-settings catalog.
            digest.update([0]);
        }
        Self {
            cache_key: cache_key.into(),
            scope_key: hex::encode(digest.finalize()),
        }
    }

    fn filter(&self) -> DbFilter {
        DbFilter {
            eq: vec![
                (CACHE_KEY.into(), DbValue::Text(self.cache_key.clone())),
                (SCOPE_KEY.into(), DbValue::Text(self.scope_key.clone())),
            ],
            limit: Some(1),
            ..DbFilter::default()
        }
    }
}

impl CatalogDatabase {
    pub fn new(storage: Arc<StorageService>, path: PathBuf) -> Self {
        Self {
            storage,
            path,
            state: Mutex::new(DatabaseState::default()),
        }
    }

    pub(super) async fn ensure_schema(&self) {
        let mut state = self.state.lock().await;
        if self.handle(&mut state).await.is_err() {
            agent_telemetry::event!(Warn, "could not open the custom model catalog");
            tracing::warn!("could not open the custom model catalog");
        }
    }

    async fn handle<'a>(
        &self,
        state: &'a mut DatabaseState,
    ) -> Result<&'a DatabaseHandle, StorageError> {
        if state.retired || state.schema_conflict {
            return Err(StorageError::Closed);
        }
        if state.handle.is_none() {
            let handle = self.storage.open_database(self.path.clone()).await?;
            if let Err(error) = handle.db_ensure_schema(schema()).await {
                state.schema_conflict = matches!(error, StorageError::Conflict(_));
                let _ = handle.close().await;
                return Err(error);
            }
            state.handle = Some(handle);
        }
        state.handle.as_ref().ok_or(StorageError::Closed)
    }

    pub(super) async fn read(&self, key: &CatalogKey) -> Result<Option<CatalogRow>, StorageError> {
        let mut state = self.state.lock().await;
        match query(self.handle(&mut state).await?, key).await {
            Err(error) if needs_recovery(&error) => {
                self.reopen(&mut state).await?;
                query(self.handle(&mut state).await?, key).await
            }
            result => result,
        }
    }

    pub(super) async fn write(
        &self,
        key: &CatalogKey,
        row: &CatalogRow,
        is_current: impl Fn() -> bool,
    ) -> Result<bool, StorageError> {
        let mut state = self.state.lock().await;
        let handle = self.handle(&mut state).await?;
        if !is_current() {
            return Ok(false);
        }
        let record = DbRecord::from([
            (CACHE_KEY.into(), DbValue::Text(key.cache_key.clone())),
            (SCOPE_KEY.into(), DbValue::Text(key.scope_key.clone())),
            (PAYLOAD.into(), DbValue::Text(row.payload.clone())),
            (
                FETCHED_AT.into(),
                row.fetched_at.clone().map_or(DbValue::Null, DbValue::Text),
            ),
        ]);
        match handle.db_upsert(TABLE.into(), record).await {
            Ok(_) => Ok(true),
            Err(error) if needs_recovery(&error) => {
                self.reopen(&mut state).await?;
                // The original transaction may have committed. Reconcile without replaying it.
                Ok(query(self.handle(&mut state).await?, key).await?.as_ref() == Some(row))
            }
            Err(error) => Err(error),
        }
    }

    async fn reopen(&self, state: &mut DatabaseState) -> Result<(), StorageError> {
        if let Some(handle) = state.handle.take() {
            handle.close().await?;
        }
        self.handle(state).await.map(|_| ())
    }

    pub(super) async fn close(&self) -> Result<(), StorageError> {
        let mut state = self.state.lock().await;
        state.retired = true;
        match state.handle.take() {
            Some(handle) => handle.close().await,
            None => Ok(()),
        }
    }
}

fn needs_recovery(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::UnknownState { .. } | StorageError::ResourceFaulted
    )
}

async fn query(
    handle: &DatabaseHandle,
    key: &CatalogKey,
) -> Result<Option<CatalogRow>, StorageError> {
    let Some(mut row) = handle.db_query(TABLE.into(), key.filter()).await?.pop() else {
        return Ok(None);
    };
    match (row.remove(PAYLOAD), row.remove(FETCHED_AT)) {
        (Some(DbValue::Text(payload)), Some(DbValue::Text(fetched_at))) => Ok(Some(CatalogRow {
            payload,
            fetched_at: Some(fetched_at),
        })),
        (Some(DbValue::Text(payload)), Some(DbValue::Null)) => Ok(Some(CatalogRow {
            payload,
            fetched_at: None,
        })),
        _ => Ok(None),
    }
}

fn schema() -> DbSchema {
    DbSchema {
        tables: vec![DbTableSchema {
            name: TABLE.into(),
            columns: [CACHE_KEY, SCOPE_KEY, PAYLOAD, FETCHED_AT]
                .into_iter()
                .map(|name| DbColumn {
                    name: name.into(),
                    value_type: DbColumnType::Text,
                    nullable: name == FETCHED_AT,
                })
                .collect(),
            primary_key: vec![CACHE_KEY.into(), SCOPE_KEY.into()],
            indexes: Vec::new(),
        }],
    }
}
