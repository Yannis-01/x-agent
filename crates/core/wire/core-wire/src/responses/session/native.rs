use serde::Serialize;

#[derive(Serialize)]
pub struct SessionResponse {
    pub session_id: String,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<crate::ModelReference>,
}
