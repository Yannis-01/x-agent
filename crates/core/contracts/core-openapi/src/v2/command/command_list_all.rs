use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::command::CommandListAllQuery;
use core_wire::responses::command::CommandListAllResponse200;

/// `GET /command/all` — List all commands (local + plugin + extension).
pub const COMMAND_LIST_ALL: SdkContract = SdkContract::v2("command.listAll")
    .get("/command/all")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .query::<CommandListAllQuery>()
    .tags(&["command"])
    .capability("command", "list")
    .summary("List all commands (local + plugin + extension)")
    .description("合并返回本地 slash command、插件命令和 command.definitions 钩子扩展命令，按命令名去重后返回完整列表（本地优先）。与 command.list 的区别：list 默认仅返回本地命令（includeAll=true 时才返回全部），listAll 始终返回本地 + 插件 + 扩展的完整列表。")
    .returns(Response::json_schema(200, "CommandInfoArray", "Commands (local + plugin + extension)", Schema::for_alias::<CommandListAllResponse200, _>(
            core_wire::responses::command::CommandInfoArraySchema,
        )));
