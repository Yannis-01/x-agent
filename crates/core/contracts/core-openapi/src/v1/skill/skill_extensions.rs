use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::extensions::SkillDetailQuery;
use extension_management_contracts::extensions::SlashCommandExecuteBody;
use extension_management_contracts::extensions::{
    SkillDetailResponse200, SlashCommandExecuteResponse200, SlashCommandListResponse200,
};

pub const SKILL_DETAIL: SdkContract = SdkContract::v1("skill.detail")
    .get("/skill/detail")
    .public()
    .auth(Auth::scope("discovery:read"))
    .query::<SkillDetailQuery>()
    .tags(&["skill"])
    .capability("skill", "get")
    .summary("Get skill detail")
    .description("Content is truncated past 80 lines / 5000 characters; `truncated` reports it.")
    .returns(Response::json::<SkillDetailResponse200>(
        200,
        "SkillDetail",
        "The skill with its content",
    ));

pub const SLASH_COMMAND_LIST: SdkContract = SdkContract::v1("slash_command.list")
    .get("/slash-command")
    .public()
    .auth(Auth::scope("discovery:read"))
    .tags(&["slash-command"])
    .summary("List registered slash commands")
    .description(
        "Every `/<name>` contributed by mounted plugins, including one per skill and command.",
    )
    .returns(Response::json::<SlashCommandListResponse200>(
        200,
        "SlashCommandListResponse",
        "Registered commands",
    ));

pub const SLASH_COMMAND_EXECUTE: SdkContract = SdkContract::v1("slash_command.execute")
    .post("/slash-command/execute")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SlashCommandExecuteBody>("SlashCommandExecuteRequest"))
    .tags(&["slash-command"])
    .summary("Execute a slash command")
    .description("A `text` result is shown to the user; a `submit` result is admitted as a turn. Both answer 200 with the same body, a `submit` result carries the turn id.")
    .returns(Response::json::<SlashCommandExecuteResponse200>(200, "SlashCommandExecuteResponse", "Execution result"));
