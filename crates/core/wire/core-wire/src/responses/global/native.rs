use serde::Serialize;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
}

#[derive(Serialize)]
pub struct CapabilitiesResponse {
    pub protocol_version: &'static str,
    pub transports: Vec<&'static str>,
    pub features: Vec<&'static str>,
}
