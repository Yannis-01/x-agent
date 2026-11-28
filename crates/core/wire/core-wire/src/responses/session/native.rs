use serde::Serialize;

#[derive(Serialize)]
pub struct SessionResponse {
    pub session_id: String,
    pub state: &'static str,
}
