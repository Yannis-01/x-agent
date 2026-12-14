//! 真实签名 Worker 的本机容量证据。模型响应由回环夹具固定。

use super::*;

const SAMPLES: usize = 3;

#[derive(serde::Serialize)]
pub(super) struct Measurements {
    pub(super) startup_ms: f64,
    pub(super) upgrade_ms: f64,
    pub(super) inflight_turn_drain_ms: f64,
    pub(super) old_worker_reap_after_upgrade_ms: f64,
    pub(super) restart_ms: f64,
    pub(super) shutdown_ms: f64,
    pub(super) staged_workers: [usize; 3],
    pub(super) staged_image_bytes: u64,
    pub(super) process_resources: Vec<process_resources::ResourcePhase>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "容量基准等待真实回滚保留窗口，由独立工作流执行"]
async fn measures_signed_worker_blue_green_and_drain() {
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        samples.push(exercise_online_upgrade(true).await.unwrap());
    }
    let scopes = json!({
        "startup_ms": "附加已安装签名包开始至健康 Worker 路由可用，含验签、隔离进程启动和 IPC；排除 ZIP 构建、安装及数据库打开。",
        "upgrade_ms": "发送确认后的 HTTP 升级请求至返回持久化回执，含版本候选启动、健康探测和选版提交；排除人工确认及预览。",
        "inflight_turn_drain_ms": "旧 Turn 解除模型夹具门控至通过 HTTP 观测到该 Turn 完成，含旧路由调用、事件提交和轮询。",
        "old_worker_reap_after_upgrade_ms": "确认请求发出至旧 Worker 暂存目录被清除，含候选启动及 60 秒回滚窗口。仅采样结束时确认剩余一个 Worker。",
        "restart_ms": "服务重启时附加持久活动版本的 Worker，从附加开始至健康路由可用。",
        "shutdown_ms": "触发服务正常停机至服务返回，含 Worker 回收和 SQLite 收尾。",
        "staged_workers": "只统计夹具专用暂存目录内的已就绪进程实例，采样于初始启动、确认升级返回和旧版本回收后。",
        "staged_image_bytes": "确认升级返回时两份暂存 worker.exe 的文件字节数，排除安装 ZIP、数据库和网络资源。",
        "process_resources": {
            "identity": "Windows 进程快照中的测试进程直接子进程，完整映像路径须与本轮签名 Worker 暂存映像一致。对同一只读进程句柄进行后续采样。",
            "active": "每个采样点用进程对象信号状态统计旧、新或重启 Worker 是否存活。任何角色无法校验时总数标记不可用。",
            "cpu": "GetProcessTimes 给出单进程自创建以来的用户态和内核态累计 CPU 时间，单位 100 ns，保留退出后的读数，不表示 CPU 使用率。",
            "rss": "K32GetProcessMemoryInfo 给出活进程当前 Windows 工作集和运行至该点的峰值工作集，单位字节，含共享页。退出后标记不可用。",
            "excluded": "只观测三轮签名 Worker 夹具的指定进程，排除宿主服务、模型夹具、其他进程、进程外子任务和网络。",
        },
    });
    let timings = json!({
        "startup_ms": summarize(&samples, |sample| sample.startup_ms),
        "upgrade_ms": summarize(&samples, |sample| sample.upgrade_ms),
        "inflight_turn_drain_ms": summarize(&samples, |sample| sample.inflight_turn_drain_ms),
        "old_worker_reap_after_upgrade_ms": summarize(&samples, |sample| sample.old_worker_reap_after_upgrade_ms),
        "restart_ms": summarize(&samples, |sample| sample.restart_ms),
        "shutdown_ms": summarize(&samples, |sample| sample.shutdown_ms),
    });
    let report = json!({
        "schema_version": 1,
        "fixture": "windows_local_signed_worker_blue_green",
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "workload": {"runs": SAMPLES, "turns_per_run": 2, "concurrent_turns_during_cutover": 1, "signed_worker_versions": 2},
        "staged_worker_observations": ["startup", "upgrade", "old_worker_reaped"],
        "targets_ms": {"startup": 5_000, "inflight_turn_drain": 60_000},
        "aggregation": "nearest_rank",
        "scopes": scopes,
        "timings": timings,
        "samples": samples,
    });
    println!("{report}");
    if let Some(destination) = std::env::var_os("CODEAGENT_WORKER_CAPACITY_EVIDENCE") {
        std::fs::write(destination, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
}

fn summarize(samples: &[Measurements], duration_ms: impl Fn(&Measurements) -> f64) -> Value {
    let mut durations: Vec<_> = samples.iter().map(duration_ms).collect();
    durations.sort_by(f64::total_cmp);
    let rank = |percent: usize| (durations.len() * percent).div_ceil(100) - 1;
    json!({"count": durations.len(), "p50": durations[rank(50)], "p95": durations[rank(95)]})
}
