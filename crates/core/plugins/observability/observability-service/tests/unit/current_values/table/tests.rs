//! 登记表的单元测试。由 `src/current_values/table.rs` 经 `#[cfg(test)]` 与 `#[path]` 挂接。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use super::{RegistrationInner, Table};
use crate::current_values::CurrentValuesLimits;
use cordis_plugin_sdk::{
    GenerationCancellation, Plugin, PluginIdentity, PluginRunContext, ResourceError, Runtime,
};
use observability_service_contracts::registry::{InstrumentKind, MetricDefinition, NumberType};
use observability_service_contracts::{CurrentValueCallback, Revocable};
use std::{
    convert::Infallible,
    sync::{Arc, RwLock, mpsc},
};

static METRIC: MetricDefinition = MetricDefinition {
    name: "test.table",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::U64,
    unit: "{item}",
    description: "Fixture entry for the table.",
    dimensions: &[],
};

struct Signal(mpsc::Sender<GenerationCancellation>);

impl Plugin for Signal {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.current_values.table.signal"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        let _ = self.0.send(context.cancellation());
        Ok(())
    }
}

struct Owner;

/// UT for revoking the same registration twice
/// # Brief
/// Admit two registrations, revoke one of them twice and read the live count.
#[tokio::test]
async fn ut_double_revoke_decrements_live_count_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let (tx, rx) = mpsc::channel::<GenerationCancellation>();
    context.plugin(Signal(tx), ()).await.unwrap();
    let cancellation = rx.recv().unwrap();

    let table = Arc::new(RwLock::new(Table::default()));
    let limits = CurrentValuesLimits::default();
    let owner = PluginIdentity::of::<Owner>();
    let noop: CurrentValueCallback = Arc::new(|_| Ok(()));
    let first = Arc::new(RegistrationInner::new(
        &METRIC,
        Vec::new(),
        noop.clone(),
        owner,
        cancellation.clone(),
        Arc::downgrade(&table),
    ));
    let second = Arc::new(RegistrationInner::new(
        &METRIC,
        Vec::new(),
        noop,
        owner,
        cancellation,
        Arc::downgrade(&table),
    ));
    let first_slot = table.write().unwrap().admit(owner, limits).unwrap();
    table.write().unwrap().insert(first_slot, first.clone());
    let second_slot = table.write().unwrap().admit(owner, limits).unwrap();
    table.write().unwrap().insert(second_slot, second);
    assert_eq!(2, table.read().unwrap().live());

    first.revoke();
    first.revoke();
    assert_eq!(1, table.read().unwrap().live());
}
