use serde::Serialize;

#[derive(Serialize)]
pub struct TurnResponse {
    pub turn_id: String,
    pub state: String,
    pub state_version: i64,
}
