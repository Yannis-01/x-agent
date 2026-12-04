use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::extensions::SkillDetailQuery;
use extension_management_contracts::extensions::SlashCommandExecuteBody;
use extension_management_contracts::extensions::{
    SkillDetailResponse200, SlashCommandExecuteResponse200, SlashCommandListResponse200,
};

pub const SKILL_DETAIL: Contract = Contract {
    id: "skill.detail",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SkillDetail",
    method: "GET",
    path: "/skill/detail",
    tags: &["skill"],
    summary: "Get skill detail",
    description: Some(
        "Content is truncated past 80 lines / 5000 characters; `truncated` reports it.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<SkillDetailQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "The skill with its content",
        schema: Some(Schema::of::<SkillDetailResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "get",
    },
};

pub const SLASH_COMMAND_LIST: Contract = Contract {
    id: "slash_command.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SlashCommandListResponse",
    method: "GET",
    path: "/slash-command",
    tags: &["slash-command"],
    summary: "List registered slash commands",
    description: Some(
        "Every `/<name>` contributed by mounted plugins, including one per skill and command.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Registered commands",
        schema: Some(Schema::of::<SlashCommandListResponse200>()),
    },
    capability: Capability {
        resource: "slash_command",
        action: "list",
    },
};

pub const SLASH_COMMAND_EXECUTE: Contract = Contract {
    id: "slash_command.execute",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SlashCommandExecuteBody>("SlashCommandExecuteRequest", true),
    responseType: "SlashCommandExecuteResponse",
    method: "POST",
    path: "/slash-command/execute",
    tags: &["slash-command"],
    summary: "Execute a slash command",
    description: Some(
        "A `text` result is shown to the user; a `submit` result is admitted as a turn. Both answer 200 with the same body, a `submit` result carries the turn id.",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Execution result",
        schema: Some(Schema::of::<SlashCommandExecuteResponse200>()),
    },
    capability: Capability {
        resource: "slash_command",
        action: "execute",
    },
};
