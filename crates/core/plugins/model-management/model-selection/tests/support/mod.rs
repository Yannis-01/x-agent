use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionError, ModelSelectionStore, SessionSelectionSource, StoredModelSelection,
};

// No session data is available through the preference store.
#[derive(Default)]
pub struct Preferences(std::sync::Mutex<Option<ModelRef>>);

impl ModelSelectionStore for Preferences {
    fn read_session(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<Option<StoredModelSelection>, ModelSelectionError> {
        panic!("unexpected legacy session read")
    }
    fn session_scope(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<ModelRouteScope, ModelSelectionError> {
        panic!("unexpected legacy scope lookup")
    }
    fn write_session(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
        _: &ModelRef,
        _: Option<&ModelRef>,
        _: SessionSelectionSource<'_>,
    ) -> Result<(), ModelSelectionError> {
        panic!("unexpected legacy session write")
    }
    fn read_default(
        &self,
        _: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write_default(
        &self,
        _: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        *self.0.lock().unwrap() = model.cloned();
        Ok(())
    }
}
