use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_http_server::{HttpRegistrar, Json, Method, Path as HttpPath, header};
use codeagent_sdk::{
    ClientCredentials, EventData, SdkError, ServerOptions, SseOptions, create_code_agent,
    types::events::{event::Event as SdkEvent, global::GlobalEvent as SdkGlobalEvent},
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use std::{convert::Infallible, io, time::Duration};
use tokio::time::timeout;

const TOKEN: &str = "sdk-e2e-launcher-token";
const FIXTURE_DATA: &str = "CODEAGENT_SDK_E2E_DATA";

struct FixturePlugin;

#[derive(serde::Serialize, Deserialize, schemars::JsonSchema, Debug, PartialEq)]
struct Ticket {
    id: String,
}

const GET_TICKET: codeagent_plugin_http_server::Contract = {
    use codeagent_plugin_http_server::{Auth, Capability, Contract, RequestType, Response};
    Contract {
        id: "tickets.get",
        method: "GET",
        path: "/tickets/{id}",
        visibility: "public",
        tags: &["tickets"],
        summary: "Get fixture ticket",
        description: None,
        clientMethod: None,
        requestType: RequestType::Void,
        responseType: "Ticket",
        auth: Auth {
            kind: "root",
            scope: None,
        },
        paramsSchema: Some(codeagent_plugin_http_server::Schema::of::<Ticket>()),
        querySchema: None,
        response: Response {
            kind: "json",
            status: 200,
            description: "Ticket",
            schema: Some(codeagent_plugin_http_server::Schema::of::<Ticket>()),
        },
        capability: Capability {
            resource: "ticket",
            action: "read",
        },
    }
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    app_id: String,
    api_key: String,
}

impl Plugin for FixturePlugin {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.rust-sdk"
    }

    fn prepare(&self, registrar: HttpRegistrar) -> Result<HttpRegistrar, Infallible> {
        Ok(registrar)
    }

    fn inject(&self, _: &HttpRegistrar) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, http: &HttpRegistrar) -> io::Result<()> {
        http.register_contract(
            &ctx,
            codeagent_plugin_http_server::sdk_route!(V2, GET_TICKET),
            |HttpPath(ticket): HttpPath<Ticket>| async move { Json(ticket) },
        )?;
        for version in ["v1", "v2"] {
            http.register(&ctx, Method::POST, &format!("/api/{version}/auth/validate"),
                |Json(credentials): Json<Credentials>| async move {
                    let accepted = credentials.app_id == "test.codeagent.sdk" && credentials.api_key == "fixture-key";
                    if accepted {
                        Json(json!({"success": true, "message": "OK"}))
                    } else {
                        Json(json!({"success": false, "message": "Denied", "errorCode": "INVALID_CREDENTIALS"}))
                    }
                }
            )?;
            let event = json!({
                "id": version,
                "type": "sdk.message",
                "properties": { "message": { "text": "from-plugin" } }
            });
            for (path, payload) in [
                ("event", event.clone()),
                (
                    "global/event",
                    json!({ "workspace": "/sdk-e2e", "payload": event }),
                ),
            ] {
                let frame = format!("data: {payload}\n\n");
                http.register(
                    &ctx,
                    Method::GET,
                    &format!("/api/{version}/{path}"),
                    move || {
                        let frame = frame.clone();
                        async move { ([(header::CONTENT_TYPE, "text/event-stream")], frame) }
                    },
                )?;
            }
        }
        Ok(())
    }
}

/// The child runs the production host and Cordis runtime, with test-only API registrations.
#[tokio::test]
async fn sdk_child_host() {
    let Some(data) = std::env::var_os(FIXTURE_DATA) else {
        return;
    };
    // The fixture plugin owns the SSE routes exercised by both SDK versions.
    let mut profile = Profile::default();
    profile.transport.sse = false;
    let mut service = LocalService::open_with_profile(
        std::path::Path::new(&data),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
        &profile,
    )
    .await
    .unwrap();
    let plugin = service
        .mount_http_plugin(PluginId::from("test.rust-sdk"), FixturePlugin, |http| http)
        .await
        .unwrap();
    assert_eq!(plugin.ready().await.unwrap().state, FiberState::Active);
    println!(
        "{}",
        json!({
            "type": "codeagent.server.ready",
            "base_url": format!("http://{}", service.local_addr().unwrap()),
            "auth": {"scheme": "bearer", "token": TOKEN}
        })
    );
    service.serve_until(std::future::pending()).await.unwrap();
}

#[tokio::test]
async fn rust_sdk_launches_host_calls_plugins_and_receives_plugin_sse() {
    let data = tempfile::tempdir().unwrap();
    let data_path = data.path().canonicalize().unwrap();
    let mut options = ServerOptions::new(&data_path, &data_path);
    options.binary_path = Some(std::env::current_exe().unwrap());
    options.binary_args = ["--exact", "sdk_child_host", "--nocapture", "--"]
        .map(Into::into)
        .into();
    options
        .env
        .insert(FIXTURE_DATA.into(), data_path.as_os_str().into());
    options.timeout_ms = Some(10_000);
    options.credentials = Some(ClientCredentials {
        app_id: "test.codeagent.sdk".into(),
        api_key: "fixture-key".into(),
    });

    let agent = create_code_agent(options).await.unwrap();
    let v2 = agent.client.clone();
    let v1 = agent.server.client_v1(None).await.unwrap();
    let data_client = agent.server.data_client(None).await.unwrap();
    let expected = Ticket { id: "123".into() };
    let ticket: Ticket = data_client
        .call(
            "tickets.get",
            codeagent_sdk::CallArgs {
                path: Some(serde_json::to_value(&expected).unwrap()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ticket, expected);
    assert!(data_client.instance_dispose(None).await.unwrap());
    let ready = agent.server.ready();
    let mut raw_options =
        codeagent_sdk::ClientOptions::new(&ready.base_url, "test.codeagent.sdk", "fixture-key");
    raw_options.auth_token = Some(ready.token.clone());
    let raw = codeagent_sdk::create_code_agent_client_fetch(raw_options)
        .await
        .unwrap();
    let mut raw_stream = raw
        .sse("/global/event", None, SseOptions::default())
        .await
        .unwrap();
    assert!(v1.instance_dispose(None).await.unwrap().data.unwrap());
    assert!(v2.instance_dispose(None).await.unwrap().data.unwrap());

    let mut instance1 = v1
        .event_subscribe(
            Some(
                &codeagent_sdk::types::requests::event::EventSubscribeQuery {
                    workspace: Some("/sdk-e2e".into()),
                    directory: None,
                    cursor: None,
                },
            ),
            SseOptions::default(),
        )
        .await
        .unwrap();
    let mut instance2 = data_client
        .event_subscribe(
            // 兼容 directory 的客户端必须仍进入同一个 workspace 视图。
            Some(
                &codeagent_sdk::types::requests::event::EventSubscribeQuery {
                    workspace: None,
                    directory: Some("/sdk-e2e".into()),
                    cursor: None,
                },
            ),
            SseOptions::default(),
        )
        .await
        .unwrap();
    let mut global1 = v1.global_event(None, SseOptions::default()).await.unwrap();
    let mut global2 = v2.global_event(None, SseOptions::default()).await.unwrap();
    let (instance1, instance2, global1, global2, raw_event) =
        timeout(Duration::from_secs(5), async {
            tokio::join!(
                instance1.next(),
                instance2.next(),
                global1.next(),
                global2.next(),
                raw_stream.next()
            )
        })
        .await
        .unwrap();
    for event in [instance1, instance2] {
        let Some(Ok(EventData::Known(SdkEvent::EventSdkMessage(message)))) = event else {
            panic!("expected sdk.message on instance stream");
        };
        assert_eq!(message.properties.message["text"], "from-plugin");
    }
    for event in [global1, global2] {
        let Some(Ok(EventData::Known(SdkGlobalEvent {
            workspace,
            payload: SdkEvent::EventSdkMessage(message),
            ..
        }))) = event
        else {
            panic!("expected sdk.message on global stream");
        };
        assert_eq!(workspace.as_deref(), Some("/sdk-e2e"));
        assert_eq!(message.properties.message["text"], "from-plugin");
    }

    let Some(Ok(EventData::Known(raw_event))) = raw_event else {
        panic!("expected JSON from the raw SSE client");
    };
    assert_eq!(raw_event["payload"]["type"], "sdk.message");
    assert!(v2.global_config_get().await.unwrap().data.is_some());
    agent.server.close().await.unwrap();
}

#[tokio::test]
async fn shipped_binary_creates_sdk_clients_and_restarts_without_admission_route() {
    let data = tempfile::tempdir().unwrap();
    let data_path = data.path().canonicalize().unwrap();
    let mut options = ServerOptions::new(&data_path, &data_path);
    options.binary_path = Some(env!("CARGO_BIN_EXE_codeagent").into());
    options.timeout_ms = Some(10_000);
    let profile = data_path.join("sdk-profile.yaml");
    std::fs::write(&profile, "{}").unwrap();
    options.settings_path = Some(profile);
    options.skip_safe_check = true;
    options.process_monitoring_enabled = false;
    options.credentials = Some(ClientCredentials {
        app_id: "test.codeagent.sdk".into(),
        api_key: "fixture-key".into(),
    });
    let agent = create_code_agent(options).await.unwrap();
    let v1 = agent.server.client_v1(None).await.unwrap();
    assert!(v1.global_health().await.unwrap().data.unwrap().healthy);
    let by_id = agent
        .client
        .call::<serde_json::Value>("global.health", Default::default())
        .await
        .unwrap();
    assert_eq!(by_id.data.unwrap()["healthy"], true);
    assert!(
        agent
            .client
            .global_health()
            .await
            .unwrap()
            .data
            .unwrap()
            .healthy
    );
    let ready = agent.server.ready();
    let public = codeagent_sdk::create_code_agent_client_fetch(codeagent_sdk::ClientOptions::new(
        &ready.base_url,
        "test.codeagent.sdk",
        "fixture-key",
    ))
    .await
    .unwrap();
    assert_eq!(
        public
            .get("/global/health", Some(&json!({"directory": ".."})), None)
            .await
            .unwrap()
            .status(),
        200
    );
    let credentials = codeagent_sdk::types::requests::auth::ValidateRequest {
        app_id: "test.codeagent.sdk".into(),
        api_key: "fixture-key".into(),
        additional_properties: Default::default(),
    };
    assert!(
        matches!(agent.client.auth_validate(&credentials).await.unwrap().error,
            Some(SdkError::Api {status, envelope})
            if status == 404 && envelope.error.error_code.as_deref() == Some("server.route_not_found")
        )
    );
    let ready = agent.server.ready().clone();
    assert_eq!(ready.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    let authority = ready.base_url.strip_prefix("http://").unwrap();
    assert_ne!(authority.parse::<std::net::SocketAddr>().unwrap().port(), 0);

    assert_eq!(
        host_request(authority, "GET /api/v1/status", None).await,
        401
    );
    assert_eq!(
        host_request(authority, "GET /api/v1/status", Some(&ready.token)).await,
        200
    );
    assert_eq!(
        host_request(authority, "POST /api/v1/server/shutdown", None).await,
        401
    );
    assert_eq!(
        host_request(
            authority,
            "POST /api/v1/server/shutdown",
            Some(&ready.token)
        )
        .await,
        202
    );
    let replacement = agent.server.restart().await.unwrap().unwrap();
    let ready_after_restart = replacement.ready();
    assert_ne!(ready_after_restart.pid, ready.pid);
    assert_ne!(ready_after_restart.token, ready.token);
    let new_authority = ready_after_restart
        .base_url
        .strip_prefix("http://")
        .unwrap();
    assert_eq!(
        host_request(new_authority, "GET /api/v1/status", Some(&ready.token)).await,
        401
    );
    assert_eq!(
        host_request(
            new_authority,
            "GET /api/v1/status",
            Some(&ready_after_restart.token)
        )
        .await,
        200
    );
    replacement.data_client(None).await.unwrap();

    replacement.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while tokio::net::TcpStream::connect(new_authority).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn host_request(authority: &str, request_line: &str, token: Option<&str>) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    let bearer = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    stream
        .write_all(
            format!(
                "{request_line} HTTP/1.1\r\nHost: {authority}\r\n{bearer}Connection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response.split_whitespace().nth(1).unwrap().parse().unwrap()
}
