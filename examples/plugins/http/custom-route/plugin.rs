use codeagent_plugin_http_server::{
    ApiError, HttpServerService, Json, Method, Path, Query, StatusCode,
};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, io};

const PATH: &str = "/api/v2/plugin-demo/missing";

pub struct HttpExample;

impl Plugin for HttpExample {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "tutorial.custom-http"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        registrar.register(&ctx, Method::GET, PATH, missing_record)?;
        registrar.register(
            &ctx,
            Method::POST,
            "/api/v2/plugin-demo/projects/{project}/estimate",
            estimate,
        )
    }
}

async fn missing_record() -> Result<StatusCode, ApiError> {
    Err(ApiError::not_found(
        "plugin_demo.record_not_found",
        "Demo record not found",
    ))
}

#[derive(Deserialize)]
struct EstimateQuery {
    #[serde(default)]
    include_details: bool,
}

#[derive(Deserialize, Serialize)]
struct EstimateRequest {
    hours: u32,
    hourly_rate_cents: u64,
}

#[derive(Serialize)]
struct EstimateResponse {
    project: String,
    total_cents: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<EstimateRequest>,
}

async fn estimate(
    Path(project): Path<String>,
    Query(query): Query<EstimateQuery>,
    Json(input): Json<EstimateRequest>,
) -> Result<Json<EstimateResponse>, ApiError> {
    let total_cents = input
        .hourly_rate_cents
        .checked_mul(u64::from(input.hours))
        .filter(|_| input.hours > 0)
        .ok_or_else(|| {
            ApiError::invalid_request(
                "plugin_demo.invalid_estimate",
                "Hours must be positive and the total must fit in 64 bits",
            )
        })?;
    Ok(Json(EstimateResponse {
        project,
        total_cents,
        details: query.include_details.then_some(input),
    }))
}
