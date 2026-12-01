//! WASI 资源观测属于确切选版，只保留宿主已记录的超限原因。

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct WasiHealth {
    pub managed: bool,
    pub state: WasiHealthState,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub exhausted_resource: Option<WasiResource>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WasiHealthState {
    Ready,
    Unhealthy,
    NotSelected,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WasiResource {
    Fuel,
    Memory,
    Table,
    MessageBytes,
    Deadline,
}

impl WasiHealth {
    pub(super) fn validates(self, selected: bool, previous: bool, revision: u64) -> bool {
        let binding_matches = self.managed || (selected && !previous && revision == 0);
        binding_matches
            && (self.state != WasiHealthState::NotSelected) == selected
            && (self.state == WasiHealthState::Unhealthy) == self.exhausted_resource.is_some()
    }
}
