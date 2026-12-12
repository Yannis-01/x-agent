use crate::{Auth, Response, SdkContract};
use core_wire::responses::command::CommandInfo;
use extension_management_contracts::extensions::CommandNameParams;
use extension_management_contracts::extensions::{CommandAllResponse200, CommandRemoveResponse200};

pub const COMMAND_DETAIL: SdkContract = SdkContract::v1("command.detail")
    .get("/command/{name}")
    .public()
    .auth(Auth::scope("discovery:read"))
    .path_params::<CommandNameParams>()
    .tags(&["command"])
    .capability("command", "get")
    .summary("Get one prompt command")
    .description("Returns the command's metadata only; the body is loaded when the command runs.")
    .returns(Response::json::<CommandInfo>(
        200,
        "CommandInfo",
        "The command",
    ));

pub const COMMAND_ALL: SdkContract = SdkContract::v1("command.list-all")
    // 复数路径：`/command/{name}` 是合法命令名的详情入口，静态的
    // `/command/all` 会抢先匹配，让名为 `all` 的命令无法查看和删除。
    .get("/commands")
    .public()
    .auth(Auth::scope("discovery:read"))
    .tags(&["command"])
    .capability("command", "list")
    .summary("List installed and marketplace commands")
    .description("`market_commands` is empty until the marketplace is delivered.")
    .returns(Response::json::<CommandAllResponse200>(
        200,
        "CommandAllResponse",
        "Installed and marketplace commands",
    ));

pub const COMMAND_REMOVE: SdkContract = SdkContract::v1("command.remove")
    .delete("/command/{name}")
    .public()
    .auth(Auth::root())
    .path_params::<CommandNameParams>()
    .tags(&["command"])
    .summary("Delete a prompt command")
    .description("Removes the backing file. Marketplace and plugin sources are not deletable.")
    .returns(Response::json::<CommandRemoveResponse200>(
        200,
        "CommandRemoveResponse",
        "Removal receipt",
    ));
