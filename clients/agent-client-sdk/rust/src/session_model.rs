//! Optional outcome of remembering a V2 session model.
use crate::types::responses::session::Session;

/// A false field means the target was skipped or did not finish syncing.
/// The session itself was saved if the request succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ModelSync {
    pub preference: bool,
    pub user: bool,
    pub project: bool,
}

impl Session {
    /// Only a model-switch PATCH can return this result. Creation and reset omit it.
    pub fn model_sync(&self) -> Option<ModelSync> {
        let value = self.metadata.as_ref()?.get("model_sync")?;
        serde::Deserialize::deserialize(value).ok()
    }
}
