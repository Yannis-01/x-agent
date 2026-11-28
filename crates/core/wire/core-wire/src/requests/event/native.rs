use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub struct EventQuery {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}
