use crate::usage::{
    DEBOUNCE, RESIDENT_LIMIT, Recorded, UsageStat, UsageStore, install_store, legacy_usage,
    record_usage, remove_store, resident_names, usage_stats,
};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

const DAY: u64 = 86_400;

const NOW: u64 = 1_000 * DAY;

fn used(usage_count: u64, timestamp: u64) -> UsageStat {
    UsageStat {
        usage_count,
        timestamp: Some(timestamp),
    }
}

/// 把调用记下来的假存储。
struct FakeStore {
    records: Mutex<Vec<String>>,
    stats: Mutex<BTreeMap<String, UsageStat>>,
    /// 为真时保存失败。
    fails: bool,
}

impl FakeStore {
    fn new(fails: bool) -> Arc<Self> {
        Arc::new(Self {
            records: Mutex::new(Vec::new()),
            stats: Mutex::new(BTreeMap::new()),
            fails,
        })
    }

    fn recorded(&self) -> Vec<String> {
        self.records.lock().unwrap().clone()
    }
}

impl UsageStore for FakeStore {
    fn record(&self, name: &str) -> io::Result<Recorded> {
        if self.fails {
            return Err(io::Error::other("the disk is full"));
        }
        self.records.lock().unwrap().push(name.to_owned());
        Ok(Recorded::Counted)
    }

    fn stats(&self) -> Arc<BTreeMap<String, UsageStat>> {
        Arc::new(self.stats.lock().unwrap().clone())
    }
}

/// 进程里只有一个存储，所以装入存储的测试依次执行。
static SERIAL: Mutex<()> = Mutex::new(());

/// 装入的存储，测试结束时（包括断言失败时）把它撤下。
struct Installed(Arc<dyn UsageStore>);

impl Installed {
    fn new(fails: bool) -> (Self, Arc<FakeStore>) {
        let store = FakeStore::new(fails);
        let installed: Arc<dyn UsageStore> = store.clone();
        install_store(installed.clone());
        (Self(installed), store)
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        remove_store(self.0.clone());
    }
}

#[test]
fn the_resident_score_follows_use_and_recency() {
    // Never used: no points at all.
    assert_eq!(UsageStat::default().resident_score(NOW), 0.0_f64);

    // Used once just now: 0.6 x log2(2) + 0.4 x 1 = 1.0.
    assert!((used(1, NOW).resident_score(NOW) - 1.0).abs() < 1e-9_f64);

    // A week later the recency part has halved: 0.6 + 0.2.
    assert!((used(1, NOW).resident_score(NOW + 7 * DAY) - 0.8).abs() < 1e-9_f64);
    // Two weeks later it has halved again.
    assert!((used(1, NOW).resident_score(NOW + 14 * DAY) - 0.7).abs() < 1e-9_f64);

    // Used three times: 0.6 x log2(4) = 1.2 from frequency alone.
    assert!((used(3, NOW).resident_score(NOW) - 1.6).abs() < 1e-9_f64);

    // A skill used today outranks one used twice four weeks ago: recent use
    // counts for more than one extra use long ago.
    assert!(used(1, NOW).resident_score(NOW) > used(2, NOW - 28 * DAY).resident_score(NOW));
}

#[test]
fn a_record_reads_the_earlier_name_of_its_time_field_and_writes_the_current_one() {
    let earlier: UsageStat = serde_json::from_str(r#"{"usageCount":2,"timestamp":5}"#).unwrap();
    assert_eq!(earlier, used(2, 5));
    let current: UsageStat = serde_json::from_str(r#"{"usageCount":2,"lastUseAt":5}"#).unwrap();
    assert_eq!(current, used(2, 5));

    let saved = serde_json::to_value(used(2, 5)).unwrap();
    assert_eq!(saved["usageCount"], 2_i64);
    assert_eq!(saved["lastUseAt"], 5_i64);
    assert!(saved.get("timestamp").is_none());
}

#[test]
fn uses_are_passed_to_the_installed_store_and_its_records_can_be_read() {
    let _serial = SERIAL.lock().unwrap();
    let (_installed, store) = Installed::new(false);

    record_usage("deploy");
    assert_eq!(store.recorded(), ["deploy"]);
    // 存储里的记录可以被读取，例如用来选出常驻上下文的技能。
    store
        .stats
        .lock()
        .unwrap()
        .insert("deploy".to_owned(), used(3, NOW));
    assert_eq!(usage_stats()["deploy"], used(3, NOW));
}

#[test]
fn nothing_is_recorded_without_a_store_or_when_the_store_fails() {
    let _serial = SERIAL.lock().unwrap();
    // 没有存储时不记录，也不影响调用方。
    record_usage("deploy");
    assert!(usage_stats().is_empty());

    // 保存失败只体现为没有记录，调用方不受影响。
    let (_installed, store) = Installed::new(true);
    record_usage("deploy");
    assert!(store.recorded().is_empty());
    assert!(usage_stats().is_empty());
}

#[test]
fn removing_a_store_leaves_a_different_one_installed() {
    let _serial = SERIAL.lock().unwrap();
    let (first, first_store) = Installed::new(false);
    let (second, second_store) = Installed::new(false);
    // 后装入的存储生效。
    record_usage("deploy");
    assert!(first_store.recorded().is_empty());
    assert_eq!(second_store.recorded(), ["deploy"]);

    // 撤下旧一代的存储不影响新一代。
    remove_store(first.0.clone());
    record_usage("review");
    assert_eq!(second_store.recorded(), ["deploy", "review"]);
    drop(second);
    record_usage("after");
    assert_eq!(second_store.recorded(), ["deploy", "review"]);
}

#[test]
fn earlier_records_are_read_from_the_legacy_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("skill-usage.jsonl");
    std::fs::write(
        &file,
        concat!(
            "{\"skillName\":\"deploy\",\"timestamp\":100}\n",
            "{\"skillName\":\"deploy\",\"usageCount\":3,\"timestamp\":200}\n",
            "\n",
            "not json\n",
            "{\"skillName\":\"review\",\"usageCount\":2,\"timestamp\":300}\n",
        ),
    )
    .unwrap();

    let stats = legacy_usage(&file).unwrap();
    // 同名记录的次数相加，时间取最近的一次；没有次数的行按一次计。
    assert_eq!(stats["deploy"], used(4, 200));
    assert_eq!(stats["review"], used(2, 300));
    // 文件不存在时得到空的统计。
    assert!(
        legacy_usage(&directory.path().join("missing"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_debounce_window_is_a_minute() {
    assert_eq!(DEBOUNCE.as_secs(), 60);
}

#[test]
fn the_most_used_names_stay_and_the_rest_give_way() {
    let names = |range: std::ops::Range<u32>| -> Vec<String> {
        range.map(|index| format!("s{index:02}")).collect()
    };
    let candidates = names(0..35);
    let mut stats: BTreeMap<String, UsageStat> = BTreeMap::new();
    // `s34` was used yesterday; everything else was never used.
    stats.insert("s34".to_owned(), used(1, NOW - DAY));

    let resident = resident_names(&candidates, &stats, &[], NOW, RESIDENT_LIMIT);
    assert_eq!(resident.len(), RESIDENT_LIMIT);
    // The used one is in; among the never-used ones the order of the names decides.
    assert!(resident.contains("s34"));
    assert!(resident.contains("s00"));
    assert!(!resident.contains("s33"));
    assert!(!resident.contains("s29"));

    // Forced names stay whatever their use, and names that are not candidates
    // are ignored.
    let forced = ["s33".to_owned(), "gone".to_owned()];
    let resident = resident_names(&candidates, &stats, &forced, NOW, RESIDENT_LIMIT);
    assert!(resident.contains("s33"));
    assert!(!resident.contains("gone"));
    assert_eq!(resident.len(), RESIDENT_LIMIT + 1);

    // With fewer candidates than the limit everything stays.
    let few = names(0..3);
    let resident = resident_names(&few, &stats, &[], NOW, RESIDENT_LIMIT);
    assert_eq!(resident.len(), 3);
}
