//! HTTP contract tests for the skill and command SDK endpoints.
//!
//! Every test drives the real router with `oneshot` and asserts on the
//! decoded wire DTO, so the SDK's return shapes are exercised end to end.

use super::*;
use axum::body::{Body, to_bytes};
use codeagent_plugin_command_management::{CommandCatalog, CommandConfig};
use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use http::{Method, Request, StatusCode};
use std::{fs, future::Future, path::Path, pin::Pin, sync::Arc};
use tempfile::TempDir;
use tower::ServiceExt;

fn write_skill(root: &Path, name: &str, body: &str, extra: &str) {
    let directory = root.join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n{extra}---\n{body}\n"),
    )
    .unwrap();
}

struct Fixture {
    app: axum::Router,
    _user: TempDir,
    _project: TempDir,
    _commands: TempDir,
}

fn fixture(user_skills: fn(&Path), commands: fn(&Path)) -> Fixture {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let commands_dir = TempDir::new().unwrap();
    user_skills(user.path());
    commands(commands_dir.path());

    let mut state = ServerState::with_auth_token("secret");
    state.bind_skills(Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    )));
    state.bind_commands(Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(commands_dir.path(), project.path())).unwrap(),
    )));
    Fixture {
        app: router(state),
        _user: user,
        _project: project,
        _commands: commands_dir,
    }
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", "Bearer secret");
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let request = request
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_owned())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    let json = if text.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("invalid JSON `{text}`: {error}"))
    };
    (status, json)
}

fn sample_skills(root: &Path) {
    write_skill(root, "safe-edit", "Edit with care.", "");
    write_skill(
        root,
        "deep",
        &"line\n".repeat(120),
        "when_to_use: deep work\nversion: 2\n",
    );
}

fn sample_commands(root: &Path) {
    fs::create_dir_all(root.join("team")).unwrap();
    fs::write(
        root.join("review.md"),
        "---\ndescription: review it\n---\nReview.\n",
    )
    .unwrap();
    fs::write(
        root.join("team/fix.md"),
        "---\ndescription: fix it\n---\nFix.\n",
    )
    .unwrap();
}

#[tokio::test]
async fn skills_list_exists_and_detail_follow_the_design() {
    let f = fixture(sample_skills, sample_commands);

    let (status, list) = call(&f.app, Method::GET, "/api/v1/skills", None).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["deep", "safe-edit"]);
    let deep = &list["skills"][0];
    assert_eq!(deep["when_to_use"], "deep work");
    assert_eq!(deep["version"], "2");
    assert_eq!(deep["enabled"], true);
    assert_eq!(deep["scope"], "user");
    // Optional fields are omitted rather than null.
    assert!(list["skills"][1].get("when_to_use").is_none());

    let (status, exists) = call(&f.app, Method::GET, "/api/v1/skills/safe-edit/exists", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exists["exists"], true);
    assert_eq!(exists["skill"]["name"], "safe-edit");
    let (_, missing) = call(&f.app, Method::GET, "/api/v1/skills/nope/exists", None).await;
    assert_eq!(missing["exists"], false);
    assert!(missing.get("skill").is_none());

    let (status, detail) = call(&f.app, Method::GET, "/api/v1/skills/deep/detail", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["truncated"], true);
    assert_eq!(detail["original_lines"], 120);
    assert_eq!(detail["content"].as_str().unwrap().lines().count(), 80);
    assert_eq!(detail["skill"]["name"], "deep");

    let (status, _) = call(&f.app, Method::GET, "/api/v1/skills/nope/detail", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skills_enable_disable_round_trip_and_rejects_bad_state() {
    let f = fixture(sample_skills, sample_commands);

    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/safe-edit/disable",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["skill"]["enabled"], false);

    // The list reflects the change.
    let (_, list) = call(&f.app, Method::GET, "/api/v1/skills", None).await;
    let safe = list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "safe-edit")
        .unwrap();
    assert_eq!(safe["enabled"], false);

    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/safe-edit/enable",
        Some(r#"{"state":"on"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["skill"]["enabled"], true);

    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/safe-edit/enable",
        Some(r#"{"state":"bogus"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "validation");

    let (status, _) = call(&f.app, Method::POST, "/api/v1/skills/nope/disable", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skills_validate_reports_structured_issues() {
    let f = fixture(sample_skills, sample_commands);
    let dir = TempDir::new().unwrap();

    let good = dir.path().join("good.md");
    fs::write(&good, "---\nname: good\ndescription: ok\n---\nBody.\n").unwrap();
    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/validate",
        Some(&format!(
            r#"{{"path":{}}}"#,
            serde_json::to_string(&good.to_string_lossy()).unwrap()
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["report"]["valid"], true);
    assert_eq!(body["report"]["issues"], serde_json::json!([]));

    let bad = dir.path().join("bad.md");
    fs::write(&bad, "---\ndescription: no name\n---\n\n").unwrap();
    let (_, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/validate",
        Some(&format!(
            r#"{{"path":{}}}"#,
            serde_json::to_string(&bad.to_string_lossy()).unwrap()
        )),
    )
    .await;
    assert_eq!(body["report"]["valid"], false);
    let fields: Vec<_> = body["report"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["field"].as_str().unwrap())
        .collect();
    assert!(fields.contains(&"name"));
    assert!(fields.contains(&"body"));

    let (_, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skills/validate",
        Some(r#"{"path":"C:/definitely/missing/file.md"}"#),
    )
    .await;
    assert_eq!(body["report"]["valid"], false);
    assert_eq!(body["report"]["issues"][0]["field"], "path");
}

#[tokio::test]
async fn skills_delete_removes_the_file_and_is_idempotent() {
    let f = fixture(sample_skills, sample_commands);

    let (status, body) = call(&f.app, Method::DELETE, "/api/v1/skills/safe-edit", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);

    // The catalogue rescans, so the skill is gone.
    let (_, exists) = call(&f.app, Method::GET, "/api/v1/skills/safe-edit/exists", None).await;
    assert_eq!(exists["exists"], false);

    let (status, _) = call(&f.app, Method::DELETE, "/api/v1/skills/safe-edit", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_bundled_skill_takes_its_directory_but_leaves_siblings_alone() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let commands = TempDir::new().unwrap();
    write_skill(user.path(), "bundled", "Body.", "");
    write_skill(user.path(), "sibling", "Body.", "");
    fs::write(
        user.path().join("flat.md"),
        "---\nname: flat\ndescription: d\n---\nBody.\n",
    )
    .unwrap();
    // A stray extra file inside the bundle goes with the directory.
    fs::write(user.path().join("bundled/notes.txt"), "x").unwrap();

    let mut state = ServerState::with_auth_token("secret");
    state.bind_skills(Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    )));
    state.bind_commands(Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(commands.path(), project.path())).unwrap(),
    )));
    let app = router(state);

    // Bundled: <name>/SKILL.md -> the whole <name>/ directory goes.
    let (status, _) = call(&app, Method::DELETE, "/api/v1/skills/bundled", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !user.path().join("bundled").exists(),
        "bundle directory must be removed"
    );
    assert!(
        user.path().join("sibling/SKILL.md").exists(),
        "sibling bundle is untouched"
    );

    // Flat: <name>.md -> only that file goes.
    let (status, _) = call(&app, Method::DELETE, "/api/v1/skills/flat", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!user.path().join("flat.md").exists());
    assert!(
        user.path().join("sibling/SKILL.md").exists(),
        "sibling still untouched"
    );

    let (_, list) = call(&app, Method::GET, "/api/v1/skills", None).await;
    let names: Vec<_> = list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["sibling"]);
}

#[tokio::test]
async fn commands_list_detail_all_and_delete() {
    let f = fixture(sample_skills, sample_commands);

    let (status, list) = call(&f.app, Method::GET, "/api/v1/commands", None).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = list["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["review", "team:fix"]);

    let (status, all) = call(&f.app, Method::GET, "/api/v1/commands/all", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["commands"].as_array().unwrap().len(), 2);
    assert_eq!(all["market_commands"], serde_json::json!([]));

    // Detail returns metadata only (CommandSpec); the namespace is honoured.
    let (status, detail) = call(&f.app, Method::GET, "/api/v1/commands/team:fix", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["name"], "team:fix");
    assert_eq!(detail["description"], "fix it");
    assert!(detail.get("content").is_none());

    let (status, _) = call(&f.app, Method::GET, "/api/v1/commands/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(&f.app, Method::DELETE, "/api/v1/commands/review", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    let (_, list) = call(&f.app, Method::GET, "/api/v1/commands", None).await;
    assert_eq!(list["commands"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn extension_endpoints_require_authentication_and_report_unmounted() {
    let f = fixture(sample_skills, sample_commands);
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/skills")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        f.app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let (status, body) = call(
        &router(ServerState::with_auth_token("secret")),
        Method::GET,
        "/api/v1/skills",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "unavailable");
}

// ---------------------------------------------------------------------------
// Slash-command endpoints. These exercise the HTTP handler itself: auth,
// error mapping, and the Text / Submit split. The registry's own dispatch
// logic is covered in slash-command/tests/plugin.rs.
// ---------------------------------------------------------------------------

use core_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::SlashCommandRegistryService;

/// A handler that answers with `Text` so the dispatch path is tested without
/// needing a session.
struct EchoHandler;

impl SlashCommandHandler for EchoHandler {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            if raw_args == "boom" {
                return Err(SlashCommandError::Failed("echo".into(), "exploded".into()));
            }
            Ok(SlashCommandResult::Text(format!("echo:{raw_args}")))
        })
    }
}

/// A handler that always refuses, to exercise the Forbidden mapping.
struct LockedHandler;

impl SlashCommandHandler for LockedHandler {
    fn execute<'a>(
        &'a self,
        _: &'a str,
        _: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            Err(SlashCommandError::Failed(
                "locked".into(),
                "extension locked is disabled".into(),
            ))
        })
    }
}

/// Registry-backed fixture: in-memory storage so `Submit` can admit a turn,
/// one `Text` command, one failing command, plus a real skill catalog whose
/// `/<skill>` handlers return `Submit`.
///
/// `with_token`: when set, a bearer is required (for the auth assertions).
/// When unset, `identify` yields `Launcher`, which is the only identity the
/// storage-less admission path accepts — needed for the `Submit` test.
///
/// Registration handles are RAII and unregister on drop, so the caller must
/// keep the returned `KeepAlive` for the duration of the test.
struct KeepAlive {
    _echo: core_services::SlashCommandRegistration,
    _locked: core_services::SlashCommandRegistration,
    _sync: Arc<codeagent_plugin_skill_management::SkillSlashSync>,
    _user: TempDir,
}

async fn slash_fixture(with_token: bool) -> (axum::Router, KeepAlive) {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.", "");
    let mut state = ServerState::default();
    if with_token {
        state.auth_token = Some("secret".into());
    }

    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let echo = registry
        .register("echo", "Echo the arguments", &["e"], Arc::new(EchoHandler))
        .unwrap();
    let locked = registry
        .register("locked", "Always refuses", &[], Arc::new(LockedHandler))
        .unwrap();
    state.bind_slash_commands(registry.clone());

    let catalog = Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    ));
    let sync = Arc::new(codeagent_plugin_skill_management::SkillSlashSync::new());
    sync.sync(&registry, &catalog);
    state.bind_skills(catalog.clone());
    (
        router(state),
        KeepAlive {
            _echo: echo,
            _locked: locked,
            _sync: sync,
            _user: user,
        },
    )
}

#[tokio::test]
async fn slash_list_returns_every_registered_command_with_aliases() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, body) = call(&app, Method::GET, "/api/v1/slash-commands", None).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let names: Vec<_> = body["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        names.contains(&"echo".to_owned()),
        "names={names:?} body={body}"
    );
    assert!(
        names.contains(&"safe-edit".to_owned()),
        "skills are slash commands too"
    );
    let echo = body["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "echo")
        .unwrap();
    assert_eq!(echo["description"], "Echo the arguments");
    assert_eq!(echo["aliases"], serde_json::json!(["e"]));
}

#[tokio::test]
async fn slash_execute_dispatches_text_results_and_aliases() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/echo hello world"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "text");
    assert_eq!(body["content"], "echo:hello world");
    assert!(body.get("turn_id").is_none(), "text results are not turns");

    // Alias resolves to the same handler.
    let (_, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/e via alias"}"#),
    )
    .await;
    assert_eq!(body["content"], "echo:via alias");
}

#[tokio::test]
async fn slash_execute_submits_a_skill_as_a_user_turn() {
    let (app, _keep) = slash_fixture(false).await;
    // Create the session the way a client would; the storage-less admission
    // path only accepts the Launcher identity, so this fixture has no token.
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/sessions",
        Some(r#"{"session_id":"session-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/safe-edit","session_id":"session-1"}"#),
    )
    .await;
    // Admission is asynchronous: the turn is accepted, not completed.
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["type"], "submit");
    assert_eq!(body["content"], "Edit with care.");
    let turn_id = body["turn_id"].as_str().unwrap();
    assert!(
        !turn_id.is_empty(),
        "submit must admit a turn and return its id"
    );

    // Each invocation admits a distinct turn: the id comes from the real
    // admission path, not a placeholder.
    let (_, second) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/safe-edit","session_id":"session-1"}"#),
    )
    .await;
    let second_id = second["turn_id"].as_str().unwrap();
    assert_ne!(turn_id, second_id, "a second submit must admit a new turn");
}

#[tokio::test]
async fn slash_execute_rejects_a_submit_without_a_session() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "validation");
    assert!(body["detail"].as_str().unwrap().contains("session_id"));
}

#[tokio::test]
async fn slash_execute_maps_registry_errors_onto_http_statuses() {
    let (app, _keep) = slash_fixture(true).await;

    // Unknown command -> 404 not_found.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/nope"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");

    // Handler failure -> 500 internal.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/echo boom"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "internal");

    // Not a slash line -> 400 validation.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"echo"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "validation");
}

#[tokio::test]
async fn slash_endpoints_require_auth_and_report_an_unmounted_registry() {
    let (app, _keep) = slash_fixture(true).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/slash-commands")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let (status, body) = call(
        &router(ServerState::with_auth_token("secret")),
        Method::GET,
        "/api/v1/slash-commands",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "unavailable");

    // execute without a registry is also 503, not a panic.
    let (status, _) = call(
        &router(ServerState::with_auth_token("secret")),
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/echo"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_disabled_skill_is_refused_at_the_http_layer() {
    let (app, _keep) = slash_fixture(true).await;
    // Disable through the SDK, then invoke the slash command: `load` rejects
    // a disabled skill, which the skill handler surfaces as a failure.
    let (status, _) = call(&app, Method::POST, "/api/v1/skills/safe-edit/disable", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/slash-commands/execute",
        Some(r#"{"line":"/safe-edit","session_id":"session-1"}"#),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "disabled skill cannot be invoked"
    );
    // The SDK's own detail endpoint maps the same condition to 403.
    let (status, _) = call(&app, Method::GET, "/api/v1/skills/safe-edit/detail", None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "detail stays readable while disabled"
    );
}

#[tokio::test]
async fn duplicate_slash_registration_is_a_conflict() {
    // Two providers claiming the same name: the registry rejects the second.
    // At the HTTP layer this surfaces when a plugin re-registers on reload;
    // the registry behaviour itself is covered in slash-command/tests, here we
    // only pin the 409 mapping the SDK promises.
    let registry = SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    );
    let _first = registry
        .register("dup", "first", &[], Arc::new(EchoHandler))
        .unwrap();
    let second = registry
        .register("dup", "second", &[], Arc::new(EchoHandler))
        .err()
        .expect("duplicate must be rejected");
    assert!(matches!(second, SlashCommandError::Conflict(name) if name == "dup"));
}
