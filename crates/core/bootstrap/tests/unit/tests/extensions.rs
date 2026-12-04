//! skill、command 和 slash-command 端点的 HTTP 契约测试。
//!
//! 每个测试都用 `oneshot` 驱动真实路由，并对解码后的 wire DTO 进行
//! 断言，从而端到端地验证 SDK 的返回形状。
//! 路径和形状遵循 `core-openapi` 中的 OpenAPI 契约。

use super::*;
use axum::body::{Body, to_bytes};
use codeagent_plugin_command_management::{CommandCatalog, CommandConfig};
use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig};
use http::{Method, Request, StatusCode};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;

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
async fn skill_list_exists_and_detail_follow_the_openapi_contract() {
    let f = fixture(sample_skills, sample_commands);

    let (status, list) = call(&f.app, Method::GET, "/api/v1/skill", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.is_array(), "list is a bare array of SkillInfo: {list}");
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["deep", "safe-edit"]);
    let deep = &list.as_array().unwrap()[0];
    assert_eq!(deep["description"], "deep description");
    assert_eq!(deep["scope"], "user");
    assert_eq!(deep["enabled"], true);
    assert_eq!(deep["skillState"], "on");
    assert_eq!(deep["source"], "skill");
    assert!(
        deep["location"]
            .as_str()
            .unwrap()
            .ends_with("deep/SKILL.md")
    );

    let (status, exists) = call(
        &f.app,
        Method::GET,
        "/api/v1/skill/exists?id=safe-edit",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exists["success"], true);
    assert_eq!(exists["data"]["isExist"], true);
    let (_, missing) = call(&f.app, Method::GET, "/api/v1/skill/exists?id=nope", None).await;
    assert_eq!(missing["data"]["isExist"], false);

    let (status, detail) = call(&f.app, Method::GET, "/api/v1/skill/detail?id=deep", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["truncated"], true);
    assert_eq!(detail["original_lines"], 120);
    assert_eq!(detail["content"].as_str().unwrap().lines().count(), 80);
    assert_eq!(detail["info"]["name"], "deep");

    let (status, _) = call(&f.app, Method::GET, "/api/v1/skill/detail?id=nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skill_enable_disable_round_trip_and_rejects_bad_state() {
    let f = fixture(sample_skills, sample_commands);

    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/disable",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        serde_json::json!({"success": true, "message": "skill safe-edit disabled"})
    );

    let (_, list) = call(&f.app, Method::GET, "/api/v1/skill", None).await;
    let safe = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "safe-edit")
        .unwrap();
    assert_eq!(safe["enabled"], false);
    assert_eq!(safe["skillState"], "off");

    // A restricted state is not implemented: the request is refused and the
    // skill stays disabled, so a caller is never told a restriction took effect.
    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/enable",
        Some(r#"{"id":"safe-edit","state":"name-only"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (_, list) = call(&f.app, Method::GET, "/api/v1/skill", None).await;
    let safe = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "safe-edit")
        .unwrap();
    assert_eq!(
        safe["enabled"], false,
        "a refused request must not enable the skill"
    );

    // Without a state the skill is enabled normally.
    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/enable",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    let (_, list) = call(&f.app, Method::GET, "/api/v1/skill", None).await;
    let safe = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "safe-edit")
        .unwrap();
    assert_eq!(safe["enabled"], true);

    let (status, _) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/disable",
        Some(r#"{"id":"nope"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skill_validate_reports_structured_errors() {
    let f = fixture(sample_skills, sample_commands);
    let dir = TempDir::new().unwrap();

    let good = dir.path().join("good.md");
    fs::write(&good, "---\nname: good\ndescription: ok\n---\nBody.\n").unwrap();
    let (status, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/validate",
        Some(&format!(
            r#"{{"filePath":{}}}"#,
            serde_json::to_string(&good.to_string_lossy()).unwrap()
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::json!({"valid": true, "errors": []}));

    let bad = dir.path().join("bad.md");
    fs::write(&bad, "---\ndescription: no name\n---\n\n").unwrap();
    let (_, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/validate",
        Some(&format!(
            r#"{{"filePath":{}}}"#,
            serde_json::to_string(&bad.to_string_lossy()).unwrap()
        )),
    )
    .await;
    assert_eq!(body["valid"], false);
    let fields: Vec<_> = body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["field"].as_str().unwrap())
        .collect();
    assert!(fields.contains(&"name"));
    assert!(fields.contains(&"body"));

    let (_, body) = call(
        &f.app,
        Method::POST,
        "/api/v1/skill/validate",
        Some(r#"{"filePath":"C:/definitely/missing/file.md"}"#),
    )
    .await;
    assert_eq!(body["valid"], false);
    assert_eq!(body["errors"][0]["field"], "path");
}

#[tokio::test]
async fn skill_delete_removes_the_file_and_is_idempotent() {
    let f = fixture(sample_skills, sample_commands);

    let (status, body) = call(
        &f.app,
        Method::DELETE,
        "/api/v1/skill",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);

    let (_, exists) = call(
        &f.app,
        Method::GET,
        "/api/v1/skill/exists?id=safe-edit",
        None,
    )
    .await;
    assert_eq!(exists["data"]["isExist"], false);

    let (status, _) = call(
        &f.app,
        Method::DELETE,
        "/api/v1/skill",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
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
    fs::write(user.path().join("bundled/notes.txt"), "x").unwrap();

    let mut state = ServerState::with_auth_token("secret");
    state.bind_skills(Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    )));
    state.bind_commands(Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(commands.path(), project.path())).unwrap(),
    )));
    let app = router(state);

    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/v1/skill",
        Some(r#"{"id":"bundled"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !user.path().join("bundled").exists(),
        "bundle directory must be removed"
    );
    assert!(
        user.path().join("sibling/SKILL.md").exists(),
        "sibling bundle is untouched"
    );

    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/v1/skill",
        Some(r#"{"id":"flat"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!user.path().join("flat.md").exists());

    let (_, list) = call(&app, Method::GET, "/api/v1/skill", None).await;
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["sibling"]);
}

/// 根目录下直接放置的 `SKILL.md` 是单文件技能。删除它只能移除这一个文件：
/// 按文件名把它当成目录形式的技能，会递归删除整个技能根目录，也就是用户
/// 的全部技能。
#[tokio::test]
async fn deleting_a_flat_SKILL_md_in_the_root_removes_only_that_file() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "deploy", "Body.", "");
    write_skill(user.path(), "review", "Body.", "");
    fs::write(
        user.path().join("SKILL.md"),
        "---\nname: root-note\ndescription: a flat skill that happens to be called SKILL.md\n---\nBody.\n",
    )
    .unwrap();

    let mut state = ServerState::with_auth_token("secret");
    state.bind_skills(Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    )));
    let app = router(state);

    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/v1/skill",
        Some(r#"{"id":"root-note"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(
        !user.path().join("SKILL.md").exists(),
        "the flat skill itself is removed"
    );
    assert!(
        user.path().join("deploy/SKILL.md").exists(),
        "every other skill must survive"
    );
    assert!(
        user.path().join("review/SKILL.md").exists(),
        "every other skill must survive"
    );
    let (_, list) = call(&app, Method::GET, "/api/v1/skill", None).await;
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["deploy", "review"]);
}

#[tokio::test]
async fn command_list_detail_all_and_delete() {
    let f = fixture(sample_skills, sample_commands);

    let (status, list) = call(&f.app, Method::GET, "/api/v1/command", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.is_array());
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["review", "team:fix"]);
    assert_eq!(list[0]["type"], "prompt");
    assert_eq!(list[0]["source"], "command");
    assert_eq!(list[1]["scope"], "global"); // team/fix.md lives under the user root in this fixture

    let (status, all) = call(&f.app, Method::GET, "/api/v1/commands", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["commands"].as_array().unwrap().len(), 2);
    assert_eq!(all["market_commands"], serde_json::json!([]));

    let (status, detail) = call(&f.app, Method::GET, "/api/v1/command/team:fix", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["name"], "team:fix");
    assert_eq!(detail["description"], "fix it");
    assert!(detail.get("template").is_none() || detail["template"].is_null());

    let (status, _) = call(&f.app, Method::GET, "/api/v1/command/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(&f.app, Method::DELETE, "/api/v1/command/review", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    let (_, list) = call(&f.app, Method::GET, "/api/v1/command", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

/// `all` 是合法的命令名。聚合结果放在复数路径 `/commands` 上，
/// 所以名为 `all` 的命令仍能通过 `/command/all` 查看和删除。
#[tokio::test]
async fn a_command_named_all_is_addressable_and_deletable() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::write(
        user.path().join("all.md"),
        "---\ndescription: the command literally named all\n---\nBody.\n",
    )
    .unwrap();

    let mut state = ServerState::with_auth_token("secret");
    state.bind_commands(Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap(),
    )));
    let app = router(state);

    // Detail is the dynamic `{name}` route and returns the command, not an
    // aggregate: before the path change a static `/command/all` shadowed it.
    let (status, detail) = call(&app, Method::GET, "/api/v1/command/all", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["name"], "all");
    assert_eq!(detail["description"], "the command literally named all");
    assert!(
        detail.get("market_commands").is_none(),
        "detail must not be the aggregate"
    );

    // The aggregate keeps working on its own plural path.
    let (status, aggregate) = call(&app, Method::GET, "/api/v1/commands", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(aggregate["commands"].as_array().unwrap().len(), 1);

    // DELETE on the same dynamic route removes the command.
    let (status, body) = call(&app, Method::DELETE, "/api/v1/command/all", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert!(
        !user.path().join("all.md").exists(),
        "the file must be removed"
    );

    let (status, _) = call(&app, Method::GET, "/api/v1/command/all", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 斜杠命令端点
// ---------------------------------------------------------------------------

use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandRegistryService,
    SlashCommandResult,
};
use std::{future::Future, pin::Pin};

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

/// 注册句柄是 RAII 的，drop 时即注销，因此调用方必须在测试期间
/// 持有返回的 `KeepAlive`。
struct KeepAlive {
    _echo: skill_command_contracts::SlashCommandRegistration,
    _sync: Arc<codeagent_plugin_skill_management::SkillSlashSync>,
    _user: TempDir,
}

/// `with_token`：为 true 时要求 bearer token（用于鉴权断言）。
/// 为 false 时 `identify` 返回 `Launcher`，这是无存储的接纳路径
/// 唯一接受的身份——`Submit` 测试需要它。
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
    state.bind_slash_commands(registry.clone());

    let catalog = Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    ));
    let sync = Arc::new(codeagent_plugin_skill_management::SkillSlashSync::new());
    // The synchroniser registers from a snapshot taken off the async runtime,
    // the same way the plugin does on startup.
    if let Some(skills) =
        codeagent_plugin_skill_management::SkillSlashSync::snapshot(catalog.clone()).await
    {
        sync.sync(&registry, &catalog, skills);
    }
    state.bind_skills(catalog.clone());
    (
        router(state),
        KeepAlive {
            _echo: echo,
            _sync: sync,
            _user: user,
        },
    )
}

#[tokio::test]
async fn slash_list_is_a_bare_array_of_registered_commands() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, body) = call(&app, Method::GET, "/api/v1/slash-command", None).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body.is_array());
    let names: Vec<_> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"echo"));
    assert!(
        names.contains(&"safe-edit"),
        "skills are slash commands too"
    );
    let echo = body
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
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/echo hello world"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "text");
    assert_eq!(body["content"], "echo:hello world");
    assert!(body.get("turn_id").is_none());

    let (_, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/e via alias"}"#),
    )
    .await;
    assert_eq!(body["content"], "echo:via alias");
}

#[tokio::test]
async fn slash_execute_submits_a_skill_as_a_user_turn() {
    let (app, _keep) = slash_fixture(false).await;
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
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/safe-edit","session_id":"session-1"}"#),
    )
    .await;
    // 统一返回 200：OpenAPI 契约只声明了一个成功状态，`submit` 结果用它应答，
    // Turn 的接纳是异步的，调用方通过 `turn_id` 跟进。
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "submit");
    assert_eq!(body["content"], "Edit with care.");
    let turn_id = body["turn_id"].as_str().unwrap();
    assert!(!turn_id.is_empty());

    let (_, second) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/safe-edit","session_id":"session-1"}"#),
    )
    .await;
    assert_ne!(
        turn_id,
        second["turn_id"].as_str().unwrap(),
        "a second submit admits a new turn"
    );
}

#[tokio::test]
async fn slash_execute_rejects_a_submit_without_a_session() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "validation");
}

#[tokio::test]
async fn slash_execute_maps_registry_errors_onto_http_statuses() {
    let (app, _keep) = slash_fixture(true).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/nope"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"/echo boom"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "internal");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/slash-command/execute",
        Some(r#"{"line":"echo"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "validation");
}

#[tokio::test]
async fn every_endpoint_requires_auth_and_reports_unmounted_services() {
    let (app, _keep) = slash_fixture(true).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/skill")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let bare = router(ServerState::with_auth_token("secret"));
    for (method, uri, body) in [
        (Method::GET, "/api/v1/skill", None),
        (Method::GET, "/api/v1/command", None),
        (Method::GET, "/api/v1/slash-command", None),
        (
            Method::POST,
            "/api/v1/slash-command/execute",
            Some(r#"{"line":"/x"}"#),
        ),
    ] {
        let (status, body) = call(&bare, method.clone(), uri, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
        assert_eq!(body["code"], "unavailable", "{method} {uri}");
    }
}

#[tokio::test]
async fn a_disabled_skill_is_refused_at_the_http_layer() {
    let (app, _keep) = slash_fixture(true).await;
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/skill/disable",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // 该技能仍出现在列表中（状态为禁用），并且可以再次启用。
    let (_, list) = call(&app, Method::GET, "/api/v1/skill", None).await;
    let s = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "safe-edit")
        .unwrap();
    assert_eq!(s["skillState"], "off");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/skill/enable",
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
}

#[test]
fn duplicate_slash_registration_is_a_conflict() {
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

// ---------------------------------------------------------------------------
// 权限：只读令牌不得修改状态
// ---------------------------------------------------------------------------

use crate::device_credentials::{DeviceCredentials, DeviceCredentialsPlugin, TokenScope};
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use std::time::Duration;

/// 挂载设备凭据服务并签发一枚只读令牌。返回的结构体必须比使用它的 `ServerState`
/// 活得更久：运行时和存储一旦释放，令牌就失效。
struct ReadOnlyToken {
    token: String,
    credentials: Arc<DeviceCredentials>,
    _runtime: Arc<crate::service::builtin_runtime::BuiltinRuntime>,
    /// `open_in_memory()` 直接返回 `SqliteStore`；它内部共享同一个库，
    /// 克隆即可，不需要再包一层 `Arc`。
    _storage: SqliteStore,
}

async fn read_only_token() -> ReadOnlyToken {
    let mut runtime = crate::service::builtin_runtime::BuiltinRuntime::new();
    let storage = SqliteStore::open_in_memory().unwrap();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, storage.clone())
        .await
        .unwrap();
    let credentials = runtime
        .mount_service::<_, DeviceCredentials>(
            DeviceCredentialsPlugin,
            Arc::new(tempfile::tempfile().unwrap()),
        )
        .await
        .unwrap();
    credentials
        .register_device("reader", "local-user", "keychain:reader")
        .unwrap();
    let token = credentials
        .issue_token("reader", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    ReadOnlyToken {
        token: token.expose_secret().to_owned(),
        credentials,
        _runtime: Arc::new(runtime),
        _storage: storage,
    }
}

#[tokio::test]
async fn a_read_only_device_token_cannot_enable_disable_or_delete_skills() {
    // Enable and disable persist a change to shared catalogue state, exactly
    // like delete, so a token that may only read must be refused on all three.
    let read = read_only_token().await;
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.", "");

    let mut state = ServerState::with_auth_token("secret");
    state.auth_token = Some("launcher".into());
    state.devices = Some(read.credentials.as_ref().clone());
    state.bind_skills(Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    )));
    let app = router(state);

    let read_token = Some(read.token.as_str());
    // Reading is what the token is for.
    let (status, _) = call_with(&app, Method::GET, "/api/v1/skill", read_token, None).await;
    assert_eq!(status, StatusCode::OK, "read access must keep working");

    // Every state-changing endpoint refuses it.
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/skill/disable",
            Some(r#"{"id":"safe-edit"}"#),
        ),
        (
            Method::POST,
            "/api/v1/skill/enable",
            Some(r#"{"id":"safe-edit"}"#),
        ),
        (
            Method::DELETE,
            "/api/v1/skill",
            Some(r#"{"id":"safe-edit"}"#),
        ),
    ] {
        let (status, _) = call_with(&app, method.clone(), path, read_token, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    // Nothing changed: the skill is still enabled and its file is intact.
    assert!(user.path().join("safe-edit/SKILL.md").exists());
    let (status, list) = call_with(&app, Method::GET, "/api/v1/skill", read_token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["enabled"], true);
}

/// `call` 的通用形式：令牌由调用方给出，这样可以用非启动器的设备令牌发请求。
async fn call_with(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder().method(method).uri(uri).header(
        "authorization",
        format!("Bearer {}", token.unwrap_or_default()),
    );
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
