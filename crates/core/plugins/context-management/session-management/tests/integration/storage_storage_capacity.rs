//! 文件 SQLite 的容量基准。阈值校验决定夹具是否有效，耗时只记录证据。

use serde_json::{Value, json};
use std::time::Duration;

#[path = "storage_storage_capacity/fixture.rs"]
mod fixture;
#[path = "storage_storage_capacity/snapshots.rs"]
mod snapshots;
#[path = "storage_storage_capacity/writes.rs"]
mod writes;

#[test]
#[ignore = "容量基准单独运行并记录平台与构建环境"]
fn measures_sqlite_event_append_and_snapshots() {
    let report = json!({
        "schema_version": 1,
        "fixture": "file_sqlite_wal_storage",
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "timing_scope": "storage calls including writer lock wait and transaction commit; excludes service setup, request transport and fixture preparation",
        "throughput_scope": "from first producer start to final producer completion; includes scheduling and sample bookkeeping",
        "sqlite_event_append": {
            "single_session": writes::event_append(1),
            "four_sessions": writes::event_append(4),
        },
        "sqlite_turn_admission_write": writes::turn_admission(),
        "sqlite_snapshot_capture": snapshots::measure(),
    });
    println!("{report}");
    if let Some(destination) = std::env::var_os("CODEAGENT_STORAGE_CAPACITY_EVIDENCE") {
        std::fs::write(destination, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
}

fn summarize(mut samples: Vec<Duration>) -> Value {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let rank = |percent: usize| (samples.len() * percent).div_ceil(100) - 1;
    json!({
        "count": samples.len(),
        "p50": milliseconds(samples[rank(50)]),
        "p95": milliseconds(samples[rank(95)]),
        "max": milliseconds(samples[samples.len() - 1]),
    })
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
