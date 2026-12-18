//! compact-prepare 的进程级配置项：经轮次开始事件与压缩主流程观察各配置项如何生效。
//!
//! 配置项在每次判定时重读，用例因此可以在同一个夹具上改写环境变量后再次发布轮次开始。

use super::*;

/// 持有环境变量锁期间写入的进程级配置项：离开作用域时移除，断言失败也不残留。
pub(super) struct ScopedEnv(Vec<&'static str>);

impl ScopedEnv {
    /// 写入一组环境变量并登记；调用方须持有 `support::env_lock`。
    pub(super) fn set(entries: &[(&'static str, &str)]) -> Self {
        let scope = Self(entries.iter().map(|(name, _)| *name).collect());
        for (name, value) in entries {
            scope.write(name, value);
        }
        scope
    }

    /// 改写一个已登记的环境变量。
    fn write(&self, name: &'static str, value: &str) {
        // SAFETY: 本类型只在持有环境变量锁期间构造，改动进程级配置是串行的。
        unsafe { std::env::set_var(name, value) };
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        // SAFETY: 守卫存活期间调用方仍持有环境变量锁，改动进程级配置是串行的。
        unsafe {
            for name in &self.0 {
                std::env::remove_var(name);
            }
        }
    }
}

/// SDV for 强制关闭开关：强制关闭的优先级高于显式开启，轮次开始不生成摘要。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION=1` 与 `DISABLE_PREPARED_COMPACTION=1`，token 数 140000，
/// 发布轮次开始阶段事件，断言 `generate_summary` 调用 0 次。
#[tokio::test]
async fn kill_switch_overrides_the_opt_in_switch() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _kill = ScopedEnv::set(&[("DISABLE_PREPARED_COMPACTION", "1")]);
    let harness = harness(140_000_u64).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(harness.engine.generations().is_empty());
}

/// SDV for 强制关闭开关：预备摘要就绪后设置强制关闭开关，压缩不再交付这份预备摘要。
///
/// # Brief
/// 预备开关开启，token 数 140000，轮次开始后预备摘要就绪；随后设置
/// `DISABLE_PREPARED_COMPACTION=1`，再以触发来源为自动调用压缩，断言压缩回退到压缩引擎
/// （引擎共被调用 2 次），提交的是引擎新生成的摘要。
#[tokio::test]
async fn kill_switch_stops_delivering_a_prepared_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1_usize);

    let _kill = ScopedEnv::set(&[("DISABLE_PREPARED_COMPACTION", "1")]);

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");
    assert_eq!(harness.engine.generations().len(), 2_usize);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 预备档位比例：有效比例改变预备档位，越界或无法解析的比例回退默认值。
///
/// # Brief
/// 窗口 200000，token 数 100000；依次把 `CODEAGENT3_PREPARED_COMPACTION_RATIO` 设为 1.5、0 与
/// abc，每次发布轮次开始阶段事件，断言 `generate_summary` 始终调用 0 次（默认比例 0.75，档位
/// 135000）；再设为 0.5 并发布轮次开始，断言调用 1 次（档位降为 90000）。
#[tokio::test]
async fn ratio_controls_the_prepare_level() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let ratio = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_RATIO", "1.5")]);
    let harness = harness(100_000_u64).await;

    for value in ["1.5", "0", "abc"] {
        ratio.write("CODEAGENT3_PREPARED_COMPACTION_RATIO", value);
        turn_start(&harness.root, "t1");
        settle().await;
        assert!(
            harness.engine.generations().is_empty(),
            "ratio = {value} must fall back to the default ratio"
        );
    }

    ratio.write("CODEAGENT3_PREPARED_COMPACTION_RATIO", "0.5");
    turn_start(&harness.root, "t2");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
}

/// SDV for 预备摘要存活时长：超过存活时长的预备摘要不交付。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION_TTL_MS=300`，token 数 140000；发布轮次开始使预备摘要
/// 就绪，等待 600 毫秒后以触发来源为自动调用压缩，断言压缩回退到压缩引擎（引擎共被调用
/// 2 次），提交的是引擎新生成的摘要。
#[tokio::test]
async fn expired_prepared_summary_is_not_delivered() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _ttl = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_TTL_MS", "300")]);
    let harness = harness(140_000_u64).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1_usize);

    tokio::time::sleep(Duration::from_millis(600)).await;

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");
    assert_eq!(harness.engine.generations().len(), 2_usize);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 失败冷却：冷却期内不预生成，冷却期结束后同一前缀可以重新预生成。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS=300`，让摘要生成失败并发布轮次开始，断言
/// 引擎被调用 1 次；冷却期内再次发布轮次开始，断言调用次数仍为 1；等待 600 毫秒并恢复引擎后
/// 第三次发布轮次开始，断言引擎再被调用 1 次；随后以触发来源为自动调用压缩，断言提交的是
/// 第 2 次生成的预备摘要，引擎调用次数仍为 2。
#[tokio::test]
async fn generation_resumes_after_the_cooldown() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _cooldown = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS", "300")]);
    let harness = harness(140_000_u64).await;
    harness.engine.fail_generations();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
    settle().await;

    turn_start(&harness.root, "t2");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "no generation is started during the cooldown"
    );

    tokio::time::sleep(Duration::from_millis(600)).await;
    harness.engine.succeed_generations();
    turn_start(&harness.root, "t3");
    assert!(wait_for_generations(&harness.engine, 2_usize).await);

    let committed = request_auto(&harness.root)
        .await
        .expect("the regenerated summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);
}

/// SDV for 作用域上限：同时跟踪的会话数超过上限时淘汰最早的作用域并取消其生成。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION_MAX_SCOPES=1`；让后台生成暂不返回，会话 `s` 发布轮次
/// 开始（生成在途）；会话 `other` 发布轮次开始，断言 `s` 被扣住的生成已随取消结束、引擎为
/// `other` 再生成 1 次；`other` 的自动压缩命中的是预备摘要；`s` 的自动压缩没有可交付的预备
/// 摘要，由引擎再生成 1 次，引擎共被调用 3 次。
#[tokio::test]
async fn oldest_scope_is_evicted_beyond_the_scope_limit() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _limit = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_MAX_SCOPES", "1")]);
    let harness = harness(140_000_u64).await;
    harness.session.register(&SessionId::from("other"));
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);

    emit_stage(&harness.root, "other", "t1", LoopStage::TurnStart);
    settle().await;
    assert!(
        release.send(()).is_err(),
        "the oldest scope must be evicted and its generation cancelled"
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);

    let other = request_as(
        &harness.root,
        "other",
        CompactTrigger::Auto,
        support::model_ref("model-a"),
    )
    .await
    .expect("the surviving scope must be delivered");
    assert_eq!(
        plain_summary(&other),
        format!("{SUMMARY_MARKER} generation=2")
    );

    let evicted = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");
    assert_eq!(
        plain_summary(&evicted),
        format!("{SUMMARY_MARKER} generation=3")
    );
    assert_eq!(harness.engine.generations().len(), 3_usize);
}

/// SDV for 并发生成上限：默认同一时刻只进行一个后台生成。
///
/// # Brief
/// 让后台生成暂不返回，会话 `s` 发布轮次开始；会话 `other` 发布轮次开始，断言引擎仍只被调用
/// 1 次（`other` 的生成在等待并发许可）；放行 `s` 的生成后，断言引擎被调用 2 次。
#[tokio::test]
async fn generations_run_one_at_a_time_by_default() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    harness.session.register(&SessionId::from("other"));
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);

    emit_stage(&harness.root, "other", "t1", LoopStage::TurnStart);
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "the second generation must wait for a permit"
    );

    release.send(()).unwrap();
    assert!(wait_for_generations(&harness.engine, 2_usize).await);
}

/// SDV for 并发生成上限：`CODEAGENT3_PREPARED_COMPACTION_MAX_CONCURRENT` 提高同时生成的数量。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION_MAX_CONCURRENT=2`；让后台生成暂不返回，会话 `s` 发布
/// 轮次开始；会话 `other` 发布轮次开始，断言在 `s` 的生成仍未返回时引擎已被调用 2 次。
#[tokio::test]
async fn max_concurrent_raises_the_number_of_parallel_generations() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _limit = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_MAX_CONCURRENT", "2")]);
    let harness = harness(140_000_u64).await;
    harness.session.register(&SessionId::from("other"));
    let _withheld = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);

    emit_stage(&harness.root, "other", "t1", LoopStage::TurnStart);

    assert!(
        wait_for_generations(&harness.engine, 2_usize).await,
        "the second generation must not wait for the first one"
    );
}

/// SDV for 自动压缩开关联动：进程级关闭自动压缩后不预生成摘要，恢复后重新预生成。
///
/// # Brief
/// token 数 140000；依次设置 `DISABLE_AUTO_COMPACT=1` 与 `DISABLE_COMPACT=1`，每次发布轮次开始
/// 阶段事件，断言 `generate_summary` 始终调用 0 次；移除两个开关后再次发布轮次开始，断言调用
/// 1 次。
#[tokio::test]
async fn process_level_auto_compact_switches_gate_the_prepare() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let switches = ScopedEnv::set(&[("DISABLE_AUTO_COMPACT", "1")]);
    let harness = harness(140_000_u64).await;

    turn_start(&harness.root, "t1");
    settle().await;
    assert!(
        harness.engine.generations().is_empty(),
        "DISABLE_AUTO_COMPACT must skip the prepare"
    );

    switches.write("DISABLE_AUTO_COMPACT", "0");
    switches.write("DISABLE_COMPACT", "1");
    turn_start(&harness.root, "t2");
    settle().await;
    assert!(
        harness.engine.generations().is_empty(),
        "DISABLE_COMPACT must skip the prepare"
    );

    switches.write("DISABLE_COMPACT", "0");
    turn_start(&harness.root, "t3");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
}
