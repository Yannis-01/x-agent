use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use std::{convert::Infallible, io};

use codeagent_plugin_storage::Factory;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};

struct ForeignComponent;

impl Plugin for ForeignComponent {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "test.storage.foreign"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        panic!("foreign component must not be prepared")
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), Infallible> {
        panic!("foreign component must not be applied")
    }
}

#[tokio::test]
async fn storage_factory_rejects_foreign_component_before_preparation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), ForeignComponent, ())
        .await
        .err()
        .expect("foreign component should be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

/// 集成验收：真实挂载的类型化三介质服务及插件代次退役。
///
/// # 测试步骤
/// 通过 Cordis 调用三个后端，停用当前插件代次后，确认
/// 新的插件代次仍能重新打开原来的路径。
#[tokio::test]
async fn sdv_service_three_media() {
    use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
    use serde_json::json;
    use storage_contracts::services::StorageService;
    use storage_contracts::storage::{
        DbColumn, DbColumnType, DbFilter, DbRecord, DbSchema, DbTableSchema, DbValue, StorageError,
    };

    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("body");
    let log = directory.path().join("records.jsonl");
    let db = directory.path().join("records.sqlite");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<StorageService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    assert_eq!(
        service
            .save_file(file.clone(), b"body".to_vec())
            .await
            .unwrap(),
        4
    );
    service
        .append_jsonl(log.clone(), json!({"n": 1}))
        .await
        .unwrap();
    let handle = service.open_database(db.clone()).await.unwrap();
    assert!(matches!(
        handle.db_count("items".into(), DbFilter::default()).await,
        Err(StorageError::TableNotFound(_))
    ));
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![DbTableSchema {
                name: "items".into(),
                columns: vec![DbColumn {
                    name: "id".into(),
                    value_type: DbColumnType::Integer,
                    nullable: false,
                }],
                primary_key: vec!["id".into()],
                indexes: Vec::new(),
            }],
        })
        .await
        .unwrap();
    assert_eq!(
        handle
            .db_upsert(
                "items".into(),
                DbRecord::from([("id".into(), DbValue::Integer(1))]),
            )
            .await
            .unwrap(),
        1
    );
    // 该表示例只有主键，重复保存时无需修改已有记录，影响行数为零。
    assert_eq!(
        handle
            .db_upsert(
                "items".into(),
                DbRecord::from([("id".into(), DbValue::Integer(1))])
            )
            .await
            .unwrap(),
        0
    );
    activation.deactivate().await.unwrap();
    assert!(matches!(
        service.file_exists(file.clone()).await,
        Err(StorageError::Closed)
    ));
    assert!(matches!(
        service.append_jsonl(log.clone(), json!(2)).await,
        Err(StorageError::Closed)
    ));
    assert!(matches!(
        handle.db_count("items".into(), DbFilter::default()).await,
        Err(StorageError::Closed)
    ));

    let next = Factory
        .activate(&ctx, StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let storage = ctx.get::<StorageService>().unwrap();
    storage
        .call_async(|storage, _| async move {
            assert_eq!(storage.read_file(file, 0, 20).await.unwrap(), b"body");
            assert_eq!(
                storage.read_jsonl(log, 0, 20).await.unwrap(),
                [json!({"n": 1})]
            );
            assert_eq!(
                storage
                    .open_database(db)
                    .await
                    .unwrap()
                    .db_count("items".into(), DbFilter::default())
                    .await
                    .unwrap(),
                1
            );
        })
        .await
        .unwrap();
    next.deactivate().await.unwrap();
}

/// 集成验收：调用方放弃等待结果后，退役仍等待事务执行完毕。
///
/// # 测试步骤
/// 在已接纳的修改回调内暂停执行，取消调用方的等待，并保持回调阻塞，
/// 直到正在退役的插件代次已经停止接纳新操作。
#[tokio::test]
async fn sdv_cancelled_waiter_drains() {
    use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
    use std::time::Duration;
    use storage_contracts::services::StorageService;
    use storage_contracts::storage::{
        DbColumn, DbColumnType, DbFilter, DbRecord, DbSchema, DbTableSchema, DbValue,
    };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("counter.sqlite");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let service = ctx.get::<StorageService>().unwrap();
    let db = service
        .call_async(|service, _| {
            let path = path.clone();
            async move { service.open_database(path).await }
        })
        .await
        .unwrap()
        .unwrap();
    db.db_ensure_schema(DbSchema {
        tables: vec![DbTableSchema {
            name: "counts".into(),
            columns: ["id", "value"]
                .into_iter()
                .map(|name| DbColumn {
                    name: name.into(),
                    value_type: DbColumnType::Integer,
                    nullable: false,
                })
                .collect(),
            primary_key: vec!["id".into()],
            indexes: vec![],
        }],
    })
    .await
    .unwrap();
    db.db_insert(
        "counts".into(),
        DbRecord::from([
            ("id".into(), DbValue::Integer(1)),
            ("value".into(), DbValue::Integer(10)),
        ]),
    )
    .await
    .unwrap();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, paused) = std::sync::mpsc::channel();
    let caller = tokio::spawn(async move {
        db.db_update_atomic(
            "counts".into(),
            DbFilter {
                eq: vec![("id".into(), DbValue::Integer(1))],
                ..DbFilter::default()
            },
            Box::new(move |_| {
                entered.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(DbRecord::from([("value".into(), DbValue::Integer(11))]))
            }),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started)
        .await
        .unwrap()
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let mut dispose = Box::pin(activation.deactivate());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut dispose)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), dispose)
        .await
        .unwrap()
        .unwrap();

    let backend =
        codeagent_plugin_storage::LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    use storage_contracts::storage::DatabaseOpener;
    let db = backend.open_database(path).await.unwrap();
    let rows = db
        .db_query("counts".into(), DbFilter::default())
        .await
        .unwrap();
    assert_eq!(rows[0].get("value"), Some(&DbValue::Integer(11)));
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：同一个服务作用域中拒绝重复发布存储服务。
#[tokio::test]
async fn sdv_failed_publication_drains() {
    use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
    use serde_json::json;
    use storage_contracts::services::StorageService;

    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("body");
    let log = directory.path().join("records.jsonl");
    let db = directory.path().join("records.sqlite");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();

    let first = Factory
        .activate(&context, StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let service = context.get::<StorageService>().unwrap();
    let database = service
        .call_async(|service, _| {
            let (file, log, db) = (file.clone(), log.clone(), db.clone());
            async move {
                service.save_file(file, b"kept".to_vec()).await.unwrap();
                service.append_jsonl(log, json!(1)).await.unwrap();
                service.open_database(db).await.unwrap()
            }
        })
        .await
        .unwrap();

    let error = Factory
        .activate(&context, StoragePlugin, StorageConfig::default())
        .await
        .err()
        .expect("duplicate provider must fail");
    assert!(error.to_string().contains("codeagent.storage"), "{error}");
    let current = context.get::<StorageService>().unwrap();
    current
        .call_async(|current, _| {
            let (file, log, db) = (file.clone(), log.clone(), db.clone());
            async move {
                assert_eq!(
                    current.read_file(file.clone(), 0, 16).await.unwrap(),
                    b"kept"
                );
                current.append_jsonl(log.clone(), json!(2)).await.unwrap();
                current.open_database(db).await.unwrap();
            }
        })
        .await
        .unwrap();

    assert!(
        first
            .deactivate()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    drop((database, service, current));
    let replacement = Factory
        .activate(&context, StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let next = context.get::<StorageService>().unwrap();
    next.call_async(|next, _| async move {
        assert_eq!(
            next.read_jsonl(log.clone(), 0, 8).await.unwrap(),
            [json!(1), json!(2)]
        );
        next.append_jsonl(log, json!(3)).await.unwrap();
        next.open_database(db).await.unwrap();
    })
    .await
    .unwrap();
    assert!(
        replacement
            .deactivate()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
}
