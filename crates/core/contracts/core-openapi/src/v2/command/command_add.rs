use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::command::CommandAddBody;
use core_wire::responses::command::CommandAddResponse200;

/// `POST /command/add` — Install command from AI Market.
pub const COMMAND_ADD: Contract = Contract {
    id: "command.add",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<CommandAddBody>("CommandAddV2Request", true),
    responseType: "CommandAddV2Response",
    method: "POST",
    path: "/command/add",
    tags: &["command"],
    summary: "Install command from AI Market",
    description: Some(
        "从 AI Market 下载指定的 slash command 文件并保存到本地配置目录。服务端根据 scope 和 directory 自动计算目标安装目录。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "安装成功，返回文件路径和版本号",
        schema: Some(Schema::derived::<CommandAddResponse200>()),
    },
    capability: Capability {
        resource: "command",
        action: "add",
    },
};
