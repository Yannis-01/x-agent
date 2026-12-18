//! 活跃会话计数的单元测试：用假的操作清单服务核对缺席与计数规则。期望值来自变更 design.md「Test Design」。

use crate::collector::ActiveSessions;
use crate::plugin::counter::{ActiveSessionCounter, is_session_operation};
use observability_service_contracts::{
    ObservationError, OperationIssuer, OperationKind, OperationPage, OperationQuery,
    OperationQueryService, OperationRecordingHealth, OperationReference, OperationRelation,
    OperationRootReason, OperationSnapshot, OperationStartRecord, QueryOperation,
    RecordedOperationState,
};
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 查询上限的记录。
type Limits = Arc<Mutex<Vec<usize>>>;

/// 假的操作清单服务：按配置返回健康信息或页面，并记录每次查询的上限。
struct FakeQuery {
    health: Result<usize, ObservationError>,
    page: Result<Vec<OperationSnapshot>, ObservationError>,
    limits: Limits,
}

impl OperationQuery for FakeQuery {
    fn recent(&self, limit: NonZeroUsize) -> Result<OperationPage, ObservationError> {
        self.limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(limit.get());
        self.page.clone().map(|operations| OperationPage {
            operations,
            truncated: false,
            health: OperationRecordingHealth::default(),
        })
    }

    fn lookup(
        &self,
        _reference: &OperationReference,
    ) -> Result<Option<OperationSnapshot>, ObservationError> {
        Ok(None)
    }

    fn health(&self) -> Result<OperationRecordingHealth, ObservationError> {
        self.health.map(|retained| OperationRecordingHealth {
            retained,
            ..OperationRecordingHealth::default()
        })
    }
}

fn snapshot(kind: OperationKind, state: RecordedOperationState) -> OperationSnapshot {
    OperationSnapshot {
        reference: OperationIssuer::new()
            .context(NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN))
            .reference(),
        start: OperationStartRecord {
            kind,
            relation: OperationRelation::Root {
                reason: OperationRootReason::MissingParentContext,
                link: None,
            },
            at: Duration::ZERO,
        },
        state,
        marks: Vec::new(),
        marks_omitted: 0,
        marks_dropped: 0,
        end: None,
    }
}

fn limits() -> Limits {
    Arc::new(Mutex::new(Vec::new()))
}

fn counter(query: FakeQuery) -> ActiveSessionCounter {
    ActiveSessionCounter::new(Some(Arc::new(OperationQueryService::new(query))))
}

fn recorded(limits: &Limits) -> Vec<usize> {
    limits
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// UT for a missing operation query service
/// # Brief
/// Count without a query service; the result is absent.
#[test]
fn ut_count_is_absent_without_query_service() {
    assert_eq!(None, ActiveSessionCounter::new(None).count());
}

/// UT for a failing operation query service
/// # Brief
/// Let the health query and the page query fail in turn; the result is absent.
#[test]
fn ut_query_error_is_absent() {
    let failing = || FakeQuery {
        health: Err(ObservationError::Unavailable),
        page: Err(ObservationError::Unavailable),
        limits: limits(),
    };
    assert_eq!(None, counter(failing()).count());
    let page_failure = FakeQuery {
        health: Ok(3),
        page: Err(ObservationError::Unavailable),
        limits: limits(),
    };
    assert_eq!(None, counter(page_failure).count());
}

/// UT for an empty operation table
/// # Brief
/// The table retains no operation; the count is zero and no page is queried.
#[test]
fn ut_empty_table_counts_zero() {
    let limits = limits();
    let query = FakeQuery {
        health: Ok(0),
        page: Ok(Vec::new()),
        limits: limits.clone(),
    };
    assert_eq!(Some(0), counter(query).count());
    assert!(recorded(&limits).is_empty());
}

/// UT for the session-operation rule
/// # Brief
/// Count three retained operations of the current tool-runtime kinds; none is a session operation.
#[test]
fn ut_count_equals_unfinished_session_operations() {
    let limits = limits();
    let query = FakeQuery {
        health: Ok(3),
        page: Ok(vec![
            snapshot(OperationKind::ToolCall, RecordedOperationState::Active),
            snapshot(OperationKind::Drain, RecordedOperationState::Finishing),
            snapshot(OperationKind::ToolCall, RecordedOperationState::Ended),
        ]),
        limits: limits.clone(),
    };
    // Core 目前没有会话操作，所以未结束的会话操作数为 0。
    assert_eq!(Some(0), counter(query).count());
    assert_eq!([3], recorded(&limits).as_slice());
}

/// UT for the session-operation predicate
/// # Brief
/// No current operation kind is a session operation.
#[test]
fn ut_no_current_kind_is_a_session_operation() {
    for kind in [
        OperationKind::ToolCall,
        OperationKind::Drain,
        OperationKind::Query(QueryOperation::Schemas),
    ] {
        assert!(!is_session_operation(kind));
    }
}
