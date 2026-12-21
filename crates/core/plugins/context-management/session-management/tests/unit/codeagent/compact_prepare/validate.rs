//! `validate` 的单元测试：交付预备摘要前的校验链。

use super::*;
use context_management_contracts::session::MessageId;
use core_contracts::CancellationToken;
use std::time::{Duration, Instant};

const SUMMARY_CHARS: usize = 400;

fn summary() -> String {
    "s".repeat(SUMMARY_CHARS)
}

fn ready_scope() -> PrepareScope {
    let messages = messages();
    PrepareScope {
        state: ScopeState::Ready {
            summary_text: summary(),
            summary_output_tokens: 0,
            completed_at: Instant::now(),
        },
        // 预备时锚点 `b` 是最后一条消息：指纹只覆盖锚点之前的 `a`。
        prefix_fingerprint: scope_prefix_fingerprint(&messages, 1_usize),
        policy_fingerprint: PrefixFingerprint("p1".to_owned()),
        model: crate::support::model_ref("m1"),
        anchor: MessageId("b".to_owned()),
        anchor_index: 1,
        // 预备时消息里没有压缩边界。
        boundary_id: None,
        created_at: Instant::now(),
        generation: 1,
        cancellation: CancellationToken::new(),
    }
}

/// 与作用域记录一致的消息：`b` 是预备时的最后一条消息（锚点）。
fn messages() -> Vec<Message> {
    vec![
        crate::support::user_message("a", "first"),
        crate::support::user_message("b", "second"),
    ]
}

/// 与就绪作用域完全匹配的入参：当前上下文 5000 token，压缩后 100 token。
fn matching_input(messages: &[Message]) -> ValidateInput<'_> {
    ValidateInput {
        trigger: CompactTrigger::Auto,
        custom_instructions: None,
        policy_fingerprint: PrefixFingerprint("p1".to_owned()),
        model: crate::support::model_ref("m1"),
        messages,
        tokens: Some(TokenCounts {
            current: 5_000,
            after_compaction: 100,
        }),
    }
}

/// 计量结果：当前上下文 `current` token，压缩后 `after_compaction` token。
fn tokens(current: u64, after_compaction: u64) -> Option<TokenCounts> {
    Some(TokenCounts {
        current,
        after_compaction,
    })
}

/// 预备摘要的存活时长，远大于用例耗时。
const TTL: Duration = Duration::from_secs(3_600);

fn miss(input: ValidateInput<'_>) -> Result<PreparedHit, MissReason> {
    validate(&ready_scope(), &input, Instant::now(), TTL)
}

/// 只取未命中的原因：命中时测试已失败。
fn miss_reason(input: ValidateInput<'_>) -> Option<MissReason> {
    miss(input).err()
}

/// UT for 校验链：提示词指纹变化时不交付。
///
/// # Brief
/// 作用域记录提示词指纹 `p1`，入参指纹为 `p2`，断言未命中且原因为提示词变化。
#[test]
fn validate_rejects_changed_prompt_fingerprint() {
    let messages = messages();
    let input = ValidateInput {
        policy_fingerprint: PrefixFingerprint("p2".to_owned()),
        ..matching_input(&messages)
    };

    assert_eq!(miss_reason(input), Some(MissReason::PromptChanged));
}

/// UT for 校验链：模型变化时不交付。
///
/// # Brief
/// 作用域记录模型 `m1`，入参模型为 `m2`，断言未命中且原因为模型变化。
#[test]
fn validate_rejects_changed_model() {
    let messages = messages();
    let input = ValidateInput {
        model: crate::support::model_ref("m2"),
        ..matching_input(&messages)
    };

    assert_eq!(miss_reason(input), Some(MissReason::ModelChanged));
}

/// UT for 校验链：入参消息里没有锚点时不交付。
///
/// # Brief
/// 作用域记录锚点 `b`，入参消息只有 `a`，断言未命中且原因为锚点缺失。
#[test]
fn validate_rejects_missing_anchor() {
    let messages = vec![crate::support::user_message("a", "first")];

    assert_eq!(
        miss_reason(matching_input(&messages)),
        Some(MissReason::AnchorMissing)
    );
}

/// UT for 校验链：锚点还在但位置前移时不交付。
///
/// # Brief
/// 作用域记录锚点 `b` 在下标 1，入参消息删掉了 `a`（锚点位置变为 0），断言未命中且原因为
/// 锚点位置变化。
#[test]
fn validate_rejects_moved_anchor() {
    let messages = vec![crate::support::user_message("b", "second")];

    assert_eq!(
        miss_reason(matching_input(&messages)),
        Some(MissReason::AnchorMoved)
    );
}

/// UT for 校验链：压缩边界与预备时不同时不交付。
///
/// # Brief
/// 入参消息在锚点之前插入一条压缩边界并同步锚点位置，使锚点、前缀（边界之后只剩 `a`）、
/// 模型与提示词都一致，断言未命中且原因为边界变化。
#[test]
fn validate_rejects_changed_boundary() {
    let boundary = crate::support::compact_boundary("compact-boundary-1");
    let mut with_boundary = vec![boundary];
    with_boundary.extend(messages());
    // 入参消息：边界、`a`、锚点 `b`；锚点位置变为 2。
    let mut scope = ready_scope();
    scope.anchor_index = 2;

    let messages = with_boundary;
    let input = matching_input(&messages);

    assert_eq!(
        validate(&scope, &input, Instant::now(), TTL).err(),
        Some(MissReason::BoundaryChanged)
    );
}

/// UT for 校验链：锚点之前的消息标识序列变化时不交付。
///
/// # Brief
/// 作用域按消息 `a`、`b` 记录前缀指纹，入参消息在锚点之前把 `a` 换成了 `c`，断言未命中且
/// 原因为前缀变化。
#[test]
fn validate_rejects_changed_prefix() {
    let messages = vec![
        crate::support::user_message("c", "replaced"),
        crate::support::user_message("b", "second"),
    ];

    assert_eq!(
        miss_reason(matching_input(&messages)),
        Some(MissReason::PrefixChanged)
    );
}

/// UT for 校验链：锚点之后追加的消息不使预备摘要失效。
///
/// # Brief
/// 入参消息在锚点 `b` 之后追加 `c`，断言命中，摘要正文为预备摘要。
#[test]
fn validate_accepts_messages_appended_after_the_anchor() {
    let mut appended = messages();
    appended.push(crate::support::user_message("c", "appended"));

    let hit = miss(matching_input(&appended)).expect("appended messages must not invalidate");

    assert_eq!(hit.summary_text, summary());
}

/// UT for 校验链：压缩后的 token 数不小于当前 token 数时不交付。
///
/// # Brief
/// 作用域已就绪，当前上下文 5000 token；压缩后的 token 数分别为 5000（相等）与 6000（更大），
/// 断言两种情况都未命中且原因为收益不足。
#[test]
fn validate_rejects_insufficient_savings() {
    let messages = messages();

    for after_compaction in [5_000, 6_000] {
        let input = ValidateInput {
            tokens: tokens(5_000, after_compaction),
            ..matching_input(&messages)
        };

        assert_eq!(
            miss_reason(input),
            Some(MissReason::InsufficientSavings),
            "after_compaction = {after_compaction}"
        );
    }
}

/// UT for 校验链：取不到 token 数时不交付预备摘要。
///
/// # Brief
/// 作用域已就绪，计量结果为空，断言未命中且原因为 token 数不可得。
#[test]
fn validate_rejects_when_tokens_are_unavailable() {
    let messages = messages();
    let input = ValidateInput {
        tokens: None,
        ..matching_input(&messages)
    };

    assert_eq!(miss_reason(input), Some(MissReason::TokensUnavailable));
}

/// UT for 收益性校验的压缩后列表：`summary + tail`，不含压缩边界。
///
/// # Brief
/// 入参消息为 `a`、锚点 `b`、`c`、`d`，按锚点下标 1 切分：列表为「占位摘要消息、`c`、`d`」三条，
/// 与设计口径 `summary + tail` 一致（AR-PREP-B02，压缩边界只是位置标记、对模型不可见）；
/// 锚点下标越界时返回 `None`。
#[test]
fn messages_after_compaction_is_summary_plus_tail_without_boundary() {
    let mut messages = messages();
    messages.push(crate::support::user_message("c", "third"));
    messages.push(crate::support::user_message("d", "fourth"));

    let after =
        messages_after_compaction(&messages, 1, "summary").expect("the anchor is in the messages");

    assert_eq!(after.len(), 3);
    assert_eq!(after[0].head().id.0, "compact-summary-prepared-placeholder");
    assert_eq!(after[1].head().id, MessageId("c".to_owned()));
    assert_eq!(after[2].head().id, MessageId("d".to_owned()));
    assert!(
        !after
            .iter()
            .any(|message| matches!(message, Message::CompactBoundary(_))),
        "the boundary must not be measured: {after:?}"
    );
    assert!(messages_after_compaction(&messages, 4, "summary").is_none());
}

/// UT for 十六进制编码：每个字节编码为两个小写字符。
///
/// # Brief
/// 对字节 `0x00`、`0x0f`、`0xa5`、`0xff` 调用 `hex`，断言结果为 `000fa5ff`。
#[test]
fn hex_encodes_each_byte_as_two_lowercase_digits() {
    assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
}

/// UT for 校验链：预备摘要过期时不交付，且提示该作用域已失效。
///
/// # Brief
/// 作用域的生成完成时间早于当前时间 2 小时（存活时长 1 小时），断言未命中且原因为已过期。
#[test]
fn validate_rejects_expired_summary() {
    let mut scope = ready_scope();
    scope.state = ScopeState::Ready {
        summary_text: summary(),
        summary_output_tokens: 0,
        completed_at: Instant::now() - Duration::from_secs(7_200),
    };

    let messages = messages();
    let outcome = validate(&scope, &matching_input(&messages), Instant::now(), TTL);

    assert_eq!(outcome.err(), Some(MissReason::Expired));
}

/// UT for 校验链：全部条件一致时交付预备摘要。
///
/// # Brief
/// 作用域已就绪，提示词指纹、模型、锚点、边界、前缀均一致，当前上下文 5000 token、压缩后
/// 100 token，断言命中且摘要正文为预备摘要。
#[test]
fn validate_accepts_matching_scope() {
    let messages = messages();

    let hit = miss(matching_input(&messages)).expect("a matching scope must be delivered");

    assert_eq!(hit.summary_text, summary());
    // 边界与摘要消息以同一个新生成的操作标识构造，两者可以互相对上。
    let operation_id = hit
        .boundary_marker
        .head()
        .id
        .0
        .strip_prefix("compact-boundary-")
        .expect("the boundary id carries the operation id");
    assert_eq!(
        hit.summary_messages[0].head().id.0,
        format!("compact-summary-{operation_id}")
    );
    // 提交区间只替换到锚点为止：锚点之后的消息由压缩主流程原样保留。
    assert_eq!(hit.replace_until, MessageId("b".to_owned()));
}

/// UT for 校验链：触发来源不是自动，或带自定义指令时不拦截，原样向下传递。
///
/// # Brief
/// 作用域已就绪，触发来源分别为 `Manual`、`Reactive`，以及触发来源为 `Auto` 但自定义指令
/// 非空，断言三种情况都不拦截，原因为不可拦截。
#[test]
fn validate_passes_through_when_not_interceptable() {
    for trigger in [CompactTrigger::Manual, CompactTrigger::Reactive] {
        let messages = messages();
        let input = ValidateInput {
            trigger,
            ..matching_input(&messages)
        };

        assert_eq!(
            miss_reason(input),
            Some(MissReason::NotInterceptable),
            "{trigger:?}"
        );
    }
    let messages = messages();
    let input = ValidateInput {
        custom_instructions: Some("聚焦接口".to_owned()),
        ..matching_input(&messages)
    };

    assert_eq!(miss_reason(input), Some(MissReason::NotInterceptable));
}

/// UT for 校验链：作用域仍在生成中时不交付。
///
/// # Brief
/// 作用域状态为「生成中」，断言未命中且原因为未就绪。
#[test]
fn validate_rejects_generating_scope() {
    let mut scope = ready_scope();
    scope.state = ScopeState::Generating;
    let messages = messages();

    let outcome = validate(&scope, &matching_input(&messages), Instant::now(), TTL);

    assert_eq!(outcome.err(), Some(MissReason::NotReady));
}

/// UT for 前缀指纹：按消息标识序列以换行分隔后计算 SHA-256。
///
/// # Brief
/// 对消息 `a`、`b` 调用 `prefix_fingerprint`，断言等于两个标识以换行分隔后的 SHA-256 字面量。
#[test]
fn prefix_fingerprint_hashes_the_message_id_sequence() {
    let messages = messages();

    assert_eq!(
        prefix_fingerprint(&messages).0,
        "7e18f737311b2dc3b2f269dd78396b0351f14fb66efa879f768cb23181883c78"
    );
}

/// UT for 前缀指纹：只取最后一个压缩边界之后、锚点之前的消息。
///
/// # Brief
/// 在消息前加一条压缩边界与一条更早的消息，断言 `scope_prefix_fingerprint` 与不含它们时相同。
#[test]
fn prefix_fingerprint_starts_after_the_last_boundary() {
    let boundary = crate::support::compact_boundary("compact-boundary-1");
    let tail = messages();
    let mut with_boundary = vec![
        crate::support::user_message("old", "before the boundary"),
        boundary,
    ];
    with_boundary.extend(tail.iter().cloned());

    let anchor_index = with_boundary.len() - 1_usize;
    assert_eq!(
        scope_prefix_fingerprint(&with_boundary, anchor_index),
        scope_prefix_fingerprint(&tail, anchor_index - 2_usize)
    );
}

/// UT for 作用域匹配：锚点之后追加的消息不算不匹配，锚点之前插入的消息才算。
///
/// # Brief
/// 已就绪的作用域（锚点为 `b`）在消息列表末尾追加 2 条消息后调用 `scope_mismatch`，断言返回
/// `None`；在锚点之前插入 1 条消息后，断言返回锚点位置变化。
#[test]
fn appended_messages_do_not_mismatch_the_scope() {
    let scope = ready_scope();
    let policy = PrefixFingerprint("p1".to_owned());
    let model = crate::support::model_ref("m1");

    let mut appended = messages();
    appended.push(crate::support::user_message("c", "appended"));
    appended.push(crate::support::user_message("d", "appended"));
    assert_eq!(scope_mismatch(&scope, &model, &appended, &policy), None);

    let mut inserted = messages();
    inserted.insert(0, crate::support::user_message("first", "inserted"));
    assert_eq!(
        scope_mismatch(&scope, &model, &inserted, &policy),
        Some(MissReason::AnchorMoved)
    );
}
