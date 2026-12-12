//! 经配置插件保存使用记录。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

const LEGACY_LINES: &str = concat!(
    "{\"skillName\":\"deploy\",\"timestamp\":100}\n",
    "{\"skillName\":\"deploy\",\"usageCount\":3,\"timestamp\":200}\n",
    "{\"skillName\":\"review\",\"usageCount\":2,\"timestamp\":300}\n",
);

/// 一个挂载了配置插件的存储，以及让插件继续运行所需的句柄。
struct Mounted {
    /// 临时目录，丢弃时删除其中的全部内容。
    _directory: tempfile::TempDir,
    _runtime: Runtime,
    task: tokio::task::JoinHandle<()>,
    /// 全局状态文件 `<主目录>/.cac.json`。
    global_store: PathBuf,
    /// 旧记录文件的位置；没有写入旧记录时它不存在。
    legacy_file: PathBuf,
    store: Arc<ConfigUsageStore>,
}

/// 挂载真实的配置插件，它的主目录在临时目录里；登记技能的字段，启动存储并等它
/// 读完已有的记录。`global_store` 是启动前写好的全局状态文件，`legacy` 是旧记录
/// 文件的内容。
async fn mount_store(global_store: Option<&str>, legacy: Option<&str>) -> Mounted {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("user");
    std::fs::create_dir_all(home.join(".cac")).unwrap();
    let global_store_path = home.join(".cac.json");
    if let Some(text) = global_store {
        std::fs::write(&global_store_path, text).unwrap();
    }
    let legacy_file = directory.path().join("skill-usage.jsonl");
    if let Some(text) = legacy {
        std::fs::write(&legacy_file, text).unwrap();
    }

    let runtime = Runtime::new(Handle::current());
    let paths = SettingsPaths {
        user_dir: home.join(".cac"),
        additional_dir: None,
        home_dir: home,
    };
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(SettingsPlugin, Some(paths))
                .expect("the settings plugin must prepare"),
        )
        .await
        .unwrap();
    let context = runtime.context();
    let registry = context
        .reflect()
        .get::<ConfigSchemaRegistry>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings registry is published");
    let provider = context
        .reflect()
        .get::<SettingsProvider>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings provider is published");
    let writer = context
        .reflect()
        .get::<SettingsWriter>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings writer is published");
    crate::settings::register_fields(&registry);
    let store = ConfigUsageStore::new(
        (*provider).clone().for_owner(crate::settings::REGISTRANT),
        (*writer).clone().for_owner(crate::settings::REGISTRANT),
        legacy_file.clone(),
    );
    store.initialize().await;
    let task = tokio::spawn(store.clone().run());
    Mounted {
        _directory: directory,
        _runtime: runtime,
        task,
        global_store: global_store_path,
        legacy_file,
        store,
    }
}

fn read(path: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{} must be valid JSON: {error}", path.display()))
}

/// 等到 `name` 的使用次数变成 `count`，也就是这次使用已经保存。
async fn saved(mounted: &Mounted, name: &str, count: u64) -> UsageStat {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(stat) = mounted
            .store
            .stats()
            .get(name)
            .filter(|stat| stat.usage_count == count)
        {
            return *stat;
        }
        assert!(
            Instant::now() < deadline,
            "{name} was not recorded: {:?}",
            mounted.store.stats()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_use_is_saved_in_the_global_store_and_repeated_uses_are_debounced() {
    let mounted = mount_store(None, None).await;

    assert_eq!(mounted.store.record("deploy").unwrap(), Recorded::Counted);
    let stat = saved(&mounted, "deploy", 1).await;
    assert_eq!(stat.usage_count, 1);
    let value = read(&mounted.global_store);
    assert_eq!(value["skillUsage"]["deploy"]["usageCount"], 1_i64);
    assert!(
        value["skillUsage"]["deploy"]["lastUseAt"]
            .as_u64()
            .is_some(),
        "{value}"
    );

    // 一分钟内的再次使用不记录。
    assert_eq!(mounted.store.record("deploy").unwrap(), Recorded::Ignored);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        read(&mounted.global_store)["skillUsage"]["deploy"]["usageCount"],
        1_i64
    );
    mounted.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn existing_records_are_kept_and_their_counts_grow() {
    // 文件里还有其他功能的字段；旧记录的时间字段写成 `timestamp`。
    let mounted = mount_store(
        Some(r#"{"numStartups": 5, "skillUsage": {"deploy": {"usageCount": 2, "timestamp": 10}}}"#),
        None,
    )
    .await;
    assert_eq!(
        mounted.store.stats().get("deploy"),
        Some(&UsageStat {
            usage_count: 2,
            timestamp: Some(10),
        })
    );

    assert_eq!(mounted.store.record("deploy").unwrap(), Recorded::Counted);
    saved(&mounted, "deploy", 3).await;
    assert_eq!(mounted.store.record("review").unwrap(), Recorded::Counted);
    saved(&mounted, "review", 1).await;

    let value = read(&mounted.global_store);
    // 其他功能的字段和其他技能的记录保持不变。
    assert_eq!(value["numStartups"], 5_i64);
    assert_eq!(value["skillUsage"]["deploy"]["usageCount"], 3_i64);
    // 写入时时间字段用现在的名字。
    assert!(value["skillUsage"]["deploy"].get("timestamp").is_none());
    assert_eq!(value["skillUsage"]["review"]["usageCount"], 1_i64);
    mounted.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn earlier_records_in_the_legacy_file_are_moved_into_the_global_store() {
    let mounted = mount_store(None, Some(LEGACY_LINES)).await;

    let value = read(&mounted.global_store);
    assert_eq!(
        value["skillUsage"]["deploy"],
        json!({ "usageCount": 4_i64, "lastUseAt": 200_i64 })
    );
    assert_eq!(
        value["skillUsage"]["review"],
        json!({ "usageCount": 2_i64, "lastUseAt": 300_i64 })
    );
    assert_eq!(mounted.store.stats().len(), 2);
    // 旧文件在记录迁入后删除。
    assert!(!mounted.legacy_file.exists());
    mounted.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_legacy_file_is_left_alone_when_records_already_exist() {
    let mounted = mount_store(
        Some(r#"{"skillUsage": {"keep": {"usageCount": 1, "lastUseAt": 5}}}"#),
        Some(LEGACY_LINES),
    )
    .await;

    let value = read(&mounted.global_store);
    assert_eq!(value["skillUsage"].as_object().unwrap().len(), 1);
    assert!(mounted.legacy_file.exists());
    mounted.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_global_store_is_not_overwritten() {
    let mounted = mount_store(Some("{ not json"), None).await;

    assert_eq!(mounted.store.record("deploy").unwrap(), Recorded::Counted);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        std::fs::read_to_string(&mounted.global_store).unwrap(),
        "{ not json"
    );
    assert!(mounted.store.stats().is_empty());
    mounted.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_made_by_other_programs_are_read_back() {
    let mounted = mount_store(None, None).await;
    assert_eq!(mounted.store.record("deploy").unwrap(), Recorded::Counted);
    saved(&mounted, "deploy", 1).await;

    // 另一个程序改写了全局状态文件。配置插件发现外部修改需要一点时间，期间
    // 反复让它重新读取。
    std::fs::write(
        &mounted.global_store,
        r#"{"skillUsage": {"deploy": {"usageCount": 9, "lastUseAt": 4}}}"#,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        mounted.store.refresh();
        tokio::time::sleep(Duration::from_millis(200)).await;
        if mounted
            .store
            .stats()
            .get("deploy")
            .is_some_and(|stat| stat.usage_count == 9)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the external change was not picked up: {:?}",
            mounted.store.stats()
        );
    }

    // 在新的记录基础上继续累加。
    assert_eq!(mounted.store.record("review").unwrap(), Recorded::Counted);
    saved(&mounted, "review", 1).await;
    assert_eq!(
        read(&mounted.global_store)["skillUsage"]["deploy"]["usageCount"],
        9_i64
    );
    mounted.task.abort();
}
