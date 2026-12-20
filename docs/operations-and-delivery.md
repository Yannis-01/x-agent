# CodeAgent 运维与交付

桌面通知启用时，Cordis 管理单一投递循环的停止和收束。投递复用通知收件箱和只读维护告警，系统投递及本机记录由原适配器负责。插件卸载会等待已进入的投递操作，并在结束前保留实例锁。

## 本机部署

本仓发行以单用户本机服务运行。Web、TUI 和 CLI 可连接同一服务端。服务端进程装配 Cordis 和 WASI 宿主，原生 Worker 独立运行。SQLite 数据库、快照和调用账本保存在本机用户数据目录。

部署配置来自 YAML Profile。Turn 接纳后使用已绑定配置，安全相关选项受可信部署策略约束。部署拓扑和进程边界见 [CodeAgentDesign 运行视图](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/4%2B1%E8%A7%86%E5%9B%BE/CodeAgent-process-view.md)

## 本地服务生命周期

### 本机共享内核

`codeagent status` 只查询本地状态，`codeagent start` 显式恢复共享服务，`codeagent stop` 先保存用户停机意图再请求排空。原有 `codeagent host status/start/stop` 写法仍可使用。管理命令接受绝对路径 `--data-dir`，启停还接受 `--expected-revision`。旧版本的 `host-control.json` 只在没有 `lifecycle.json` 时读取。新文件损坏时拒绝启动，不回退到过期记录。

本机客户端用已有凭据请求 `POST /api/v1/host/handshake` 和 `GET /api/v1/host/status`。握手返回协商版本和已授权能力，缺少必需能力返回 426。只有可信启动器可提交 `POST /api/v1/host/stop`，需携带状态查询得到的 `boot_id`、`lifecycle_revision` 和 `confirm=true`。409 时先刷新状态并重新确认。202 表示停止已受理，退出以长锁释放为准。旧 SDK 的子进程关闭接口只停止该子进程。

默认 `-p` 在 `runs/headless-*` 中使用私有状态。目录内的 `private-run-v1.json` 记录会话、提交和完成标识。仅在执行安全结束、服务排空且 CLI 成功交付后写入 `reclaim_candidate=true`。该标记仅供后续审查，当前没有自动删除策略。缺少记录、运行失败、输出中断或状态不明时保留全部数据。

支持握手的客户端确认返回 `sse.cursor.v1` 后，在 `GET /api/v2/event` 使用 URL 编码的工作区绝对路径作为 `workspace` 并发送 `X-CodeAgent-Event-Cursor: v1`。先订阅再查询当前状态。事件应用成功后保存 SSE `id`，重连时通过 `Last-Event-ID` 续传。视图或工作区不匹配会返回 409。未请求此能力的客户端保留原事件格式。

### 共享 Headless 等待

`-p` 默认在独立内核运行；`-p --execution-mode shared` 使用共享宿主。共享提交的接纳等待上限为 30 秒，接纳成功后的结果等待上限为 1800 秒；当前没有独立的等待时限配置。结果等待超时只结束客户端等待，任务继续归宿主，错误提示包含 session/submission 标识。通过已授权客户端查询该任务后再决定是否重新提交，不能把等待超时当作任务失败而自动重交。

共享接入的认证就绪探测为 `GET /api/v2/host/headless`：执行端口就绪返回 204，未授权返回 401，不可用返回 503。任务结果查询仍使用带 session/submission 标识的路径；不存在返回 404，运行时暂不可用返回 503。停止时挂起的结果等待返回 503，不阻止宿主排空。

### 启动

```text
校验 Profile 与启动凭据 → 创建 cordis-rs 并显式挂载可信插件
→ 存储与授权 Service 就绪 → 应用编排恢复 Session 和 Turn
→ 管理插件与可用宿主发布已通过校验的能力路由
→ 服务端组装 Web UI/API 路由并应用 Edge 保护 → HTTP Server 插件按就绪或维护状态对外提供回环 HTTP 服务
```

服务端通过自研 `cordis-rs` 启动插件。公开协议、部署命令和服务就绪语义沿用当前契约。

### 停止

页面关闭或消费端断开后，服务端继续运行。系统退出信号与状态面板的确认停机命令共用排空流程。服务端停止接纳新请求，并结束仍在等待请求正文的写入。排空到期会请求取消活动调用。已提交意图的副作用保留结果或进入对账。服务等待调度器和实际写入退出，再保存 SQLite 快照并封存 WAL，关闭 Cordis Runtime 后写入本机 `Stopped`。阻塞写入无法在停机预算内收束时，记录 `shutdown_failed`，由后续启动根据已持久化的意图对账。

使用可信启动器令牌连接 Web 状态面板后，正常运行和诊断维护状态均可通过确认对话框请求停止。面板收到 `202` 后显示「已请求停止」，从服务状态文件可确认排空完成。设备和浏览器兑换凭据没有停机权限。托管服务停机使用 CLI 的平台控制命令。

Windows 的 Ctrl-C 和向服务进程组定向发送的 Ctrl-Break 均进入服务排空。应用收到控制台关闭、注销或关机通知时也会请求排空，完成情况取决于 Windows 强制退出时限。Unix 服务通过 SIGINT 或 SIGTERM 进入同一流程。

### 异常退出

重启后读取最近快照和 WAL，检查未完成调用和 Worker 状态。无法确认副作用结果的调用进入对账或暂停。

### 系统服务

按平台使用系统服务机制。Windows 使用用户级任务，macOS 使用 LaunchAgent，Linux 使用用户级 systemd。系统服务只负责进程生命周期，CodeAgent 自身负责配置、插件、Session 和恢复。

### 本地服务单实例

首版使用单用户单服务端实例。启动锁或端口检查防止同一用户意外启动多个服务端实例。

### 本机运行

在可信启动器已将访问令牌注入 `CODEAGENT_BEARER_TOKEN` 的环境中，使用以下命令启动本机服务。

```powershell
cargo run --locked -p codeagent-core --bin codeagent -- --data-dir <用户专用目录> --bind 127.0.0.1:8765
```

客户端通过本机回环 HTTP API 连接服务端。服务端在用户目录维护 SQLite 文件、实例锁、状态文件和每日备份。

要启用模型执行，追加 `--model-address <回环地址:端口> --model <模型标识>`，配置已启动的本机 OpenAI-compatible 文本模型。如果模型端也要求 Bearer，使用模型密钥轮换命令配置系统凭据。旧手动启动器仍可注入静态 `CODEAGENT_MODEL_TOKEN`。若本机端点支持带用量回执的 SSE，追加 `--model-streaming true`。主机只推送正文增量，并在核对终态、用量和流结束后提交完整回复。默认沿用非流式协议。

#### Volcano 网关

在独立的手动启动实例中使用 `--model-config <JSON 文件>` 装配 `volcano`。`default.model_id` 和接入下可选的 `models` 列表是手工配置的模型 ID。Core 将手工模型与远端 `/models` 清单合并，并按模型 ID 去重。没有有效缓存且网关目录拉取失败时，Core 仍会启动，`GET /api/v2/config/providers` 会返回手工模型。在途刷新期间，并发查询直接返回已注册的目录。拉取失败后，30 秒内的查询继续使用当前目录。

模型调用使用同一 HTTPS Base URL 下的 `/chat/completions`，Core 逐块推送 SSE 正文增量，核对终态和用量后提交完整回复。

```json
{
  "default": { "provider_id": "volcano", "model_id": "deepseek-v4-flash" },
  "providers": [
    {
      "kind": "volcano",
      "base_url": "https://your-gateway.example/v1",
      "models": ["glm-5.3-flash"]
    }
  ]
}
```

启动环境提供 `CODEAGENT_BEARER_TOKEN` 和 `VOLCANO_API_KEY`。网关 API Key 由 Core 用于目录和推理请求。

```powershell
cargo run --locked -p codeagent-core --bin codeagent -- `
  --data-dir "$env:TEMP/codeagent-model-l0" --bind 127.0.0.1:18765 --model-config model-config.json
```

使用启动器令牌或有 `providers:read` 权限的令牌访问 `GET /api/v2/config/providers`。Rust SDK 可用 `ModelCatalogClient::from_token` 直接读取目录，连接时无需访问通用能力接口。从列表取得模型 ID 后，启动器或受信任的本机常驻客户端可通过 `PATCH /api/v2/session/{sessionID}` 切换已有会话的模型。单独提交 `model` 字段，例如将当前会话切至网关目录里的 `glm-5.3-flash`。

```json
{
  "model": { "providerID": "volcano", "id": "glm-5.3-flash" }
}
```

用 `GET /api/v2/session/{sessionID}` 读取已保存的 `model.providerID` 和 `model.id`。PATCH 传 `{"model":null}` 恢复当前默认模型，省略字段则保留会话选择。单次请求通过 `prompt_async` 传入的模型仅用于本次执行。迁移旧直连实例前先排空已接纳的 Turn；重用数据目录时，可在旧会话里手动选一个网关模型，再提交新 Turn。验收时用 `turn_id` 对照本机 `codeagent_https_model` 日志，核对实际出站主机、模型和上游 HTTP 状态。

可信启动器可从系统凭据库读取每个数据目录独立持有的检查点签名密钥，通过 `CODEAGENT_CHECKPOINT_SEAL_KEY` 注入服务进程。密钥为随机 32 字节的 64 位十六进制值，重启同一实例时使用相同值。格式错误会中止启动并记录脱敏的 `invalid_credential`。配置密钥后，后台调度器可封存等待审批的纯文本步骤，保存的记录仍须通过主体、版本、签名和当前权限校验才能续跑。

Windows 上可在上述启动命令追加 `--windows-client-credentials`。服务内启动器使用实际绑定的回环地址注册当前本机用户的客户端设备，向当前 Windows 登录会话的系统凭据库写入可读写该设备授权资源的短期令牌，并在到期前续签。同一登录会话中的 CLI 和 TUI 使用相同地址连接时可直接读取。管理员启动凭据仍通过 `CODEAGENT_BEARER_TOKEN` 注入，服务处于只读维护时沿用该凭据。

启用签名审批检查点时，由受信任启动器从系统凭据库读取本数据目录的稳定密钥，并通过 `CODEAGENT_CHECKPOINT_SEAL_KEY` 注入服务进程。配置接受 32 字节密钥的十六进制编码，全零或格式错误会阻止启动。重启后使用同一密钥验证先前的检查点。

可通过 `--profile <YAML 路径>` 改变已接入的监听协议、写入限流、队列容量、快照、备份及执行期限。浏览器关闭后服务继续运行。控制台 Ctrl-C 和 Unix SIGTERM 走应用关闭流程。

服务端在就绪前打开 `<用户专用目录>/plugins`，并按当前宿主兼容性和签名信任根重验其中已发布的插件版本。通过认证的 `GET /api/v1/plugins` 返回验证通过的清单和脱敏的失败诊断。安装目录不可用或内置公钥配置无效时，启动失败并记录 `invalid_configuration`。

发行构建通过构建环境变量 `CODEAGENT_PLUGIN_TRUSTED_KEYS` 嵌入 Ed25519 公钥。其值为 JSON 数组，每项含唯一的 `key_id` 和 `public_key_hex`。`public_key_hex` 为 32 字节公钥的 64 位十六进制表示。运行时通过升级服务端轮换信任根。省略构建变量时，清单可用，所有外部签名均不受信任。

服务停止后，使用同一发行构建安装本地签名 ZIP。命令占用数据目录的服务实例锁，并用内置公钥校验签名、文件摘要和宿主兼容性。

```powershell
codeagent install-plugin --data-dir <用户专用目录> --package <本地签名ZIP路径>
```

成功时输出 JSON 签名收据及 `installed` 或 `already_installed`，同一包可以安全重试。同版本内容冲突时保留原安装。离线命令原子发布包、文件及签名收据，安装时无需启服或打开主库。

健康主库首次启动核验已发布的安装证明后，保存 `plugin.install` 和精确包去重收据。审计时间表示首次确认安装证明的时间。审计提交失败时保留已发布的包并中止本次启动，修复后可重新同步。审计按期清理后，去重收据继续防止重复写入。已有永久撤销证明包含经核验的历史安装收据，可补齐在第一次启动前已经撤销的安装。


## 持久化与恢复

SQLite 保存会话、Turn、调用账本和领域事件，以快照和 WAL 归档恢复。接纳 Turn 时在同一事务写入队列项、Turn 和接纳事实。外部副作用执行前先记录调用意图，结果提交同时更新调用账本、Turn 状态及领域事实。事件与其已提交位置共同写入，快照和广播在提交后处理。

可定位到单个 Session 的事件损坏按会话隔离，数据库结构或全局快照问题进入维护。停止时先排空接纳和活动调用，再封存恢复材料并关闭 Cordis。诊断只采集允许的聚合字段，确认后按设备提供归档，归档记录成员和摘要。审批决定关联执行上下文和版本，并写入审计。

[数据迁移](../migrations/) · [发布恢复检查](#恢复)

## 系统服务集成

### 目标

CodeAgent 在用户登录后自动作为本机后台服务运行，支持页面关闭后继续处理 Turn、备份和恢复。

### 生命周期接口

```text
install → start → status → stop → uninstall
```

系统服务只负责进程启动、停止、重启和日志入口。配置、插件、Session 和数据恢复仍由服务端应用管理。

### 系统服务单实例

托管服务通过独立的系统凭据槽提供本机 Profile 管理。使用 `GET /api/v1/admin/profile` 查询当前修订，通过 `POST /api/v1/admin/profile/update` 或 `POST /api/v1/admin/profile/rollback` 预览并确认变更。只能现场更新标记为热更新的速率限制及 Worker 健康策略，其余配置由启动 Profile 决定。

持有可信启动器令牌的本机操作者可通过维护 API 预览并确认进入或退出维护阶段。重试使用原请求、幂等键及确认令牌。服务重启后维持已记录的人工维护阶段。

关键内建 SQLite 插件在完成稳定人工维护后离线停用。先停止服务并等待实例锁释放，再使用同一数据目录执行以下命令。每个变更使用独立请求标识，预览后输入 `yes` 确认。

```text
codeagent builtin-persistence status --data-dir <path>
codeagent builtin-persistence disable --data-dir <path> --request-id <id>
codeagent builtin-persistence reattach --data-dir <path> --request-id <id>
```

Policy 和 Kernel 使用同一离线流程。

```text
codeagent builtin-plugin <policy|kernel> status --data-dir <path>
codeagent builtin-plugin <policy|kernel> disable --data-dir <path> --request-id <id>
codeagent builtin-plugin <policy|kernel> reattach --data-dir <path> --request-id <id>
```

同一实例一次只能有一个停用或待重新装配的关键插件。修订号和请求标识在该实例内共享，回执绑定指定插件及动作。新命令的 JSON 结果包含 `target`、`phase` 和 `revision`，SQLite 命令沿用原格式。只要有一个关键插件停用，启动就会在打开主库和绑定监听地址前终止。

离线状态为 `enabled`、`disabled` 或 `reattach_pending`。停用状态会阻止服务打开主库。确认重新装配后重新启动，主库缺失、维护证明不匹配或运行时验证失败时保留 `reattach_pending`。验证通过后服务仍以人工维护启动，通过 `maintenance exit` 显式恢复接纳。`builtin-persistence.json`、初始化见证 `builtin-persistence.initialized` 和重新装配完成见证 `builtin-persistence-reattached.sha256` 位于数据目录根部，独立于 SQLite 备份与恢复。服务状态文件只显示投影，实际启动判定读取独立账本及见证。

如果离线命令在确认后未能返回结果，使用原插件目标、动作、数据目录和请求标识再次执行。命令在实例锁内读取已提交回执，无需再次确认。回执反映该请求完成时的修订和状态，可用 `status` 查询当前状态。在验证阶段收到停机请求会保留待重新装配状态。验证完成并进入持久提交后，本次提交会收束，服务仍按停机请求退出。

首次确认停用 Policy 或 Kernel 时，原路径上的账本原子升级至 v2，并保留旧 SQLite 记录和回执。只支持 v1 的服务端读取 v2 时会拒绝启动。更早只支持 `reattached` 完成记录的服务端，读取含 `reattached_verified` 的 SQLite v1 账本时也会拒绝启动。服务端完成重新装配后仍继续使用当前账本格式。

安装部署工具可使用 `codeagent service-definition --data-dir <绝对路径> [--bind <回环地址:固定端口>]` 导出当前平台的用户级原生服务定义。监听地址使用默认 Profile 的回环白名单。命令输出 Windows 登录任务 XML、macOS LaunchAgent plist 或 Linux systemd 用户单元。定义使用当前服务端可执行文件。Windows 任务绑定当前进程令牌的用户 SID，以普通权限运行并忽略重复启动。macOS 和 Linux 定义用于当前用户的服务管理器。

部署入口使用同一绝对数据目录定位本机用户服务。

```text
codeagent service-install --data-dir <绝对路径> [--release-root <发行安装目录>] [--bind <回环地址:固定端口>] [--profile <YAML>]
    [--model-address <回环模型端点> --model <标识> [--model-streaming true]]
    [--worker <插件ID@版本#包摘要> | --worker-provider <插件ID@版本#包摘要>]
    [--worker-text-tool <操作=插件ID@版本#包摘要> | --worker-stream-text-tool <操作=插件ID@版本#包摘要>]
    [--worker-stateful <插件ID@版本#包摘要> | --worker-stateful-text-tool <操作=插件ID@版本#包摘要>]
    [--worker-executor <插件ID@版本#包摘要>]
    [--worker-memory <插件ID@版本#包摘要>]
    [--wasm-text-tool <操作=插件ID@版本>]... [--wasm-memory <插件ID@版本>]
codeagent service-start --data-dir <绝对路径>
codeagent service-status --data-dir <绝对路径>
codeagent service-stop --data-dir <绝对路径>
codeagent service-uninstall --data-dir <绝对路径>
```

原生 Worker 选项互斥。Worker Provider 自身提供模型，Worker Executor 需要回环模型和启用产物工具的 Profile。WASI Memory 和 Worker Memory 均要求回环模型及启用记忆检索的 Profile。同一部署选择一个记忆排序插件，可同时使用插件 ID 不同的 WASI 文本工具。Worker Memory 使用已安装的受管白名单签名包，由精确版本和 ZIP SHA-256 确定首启选版。

安装将当前服务端程序注册到 Windows 任务计划程序、macOS LaunchAgent 或 Linux 用户级 systemd。卸载先停止服务，再移除平台注册，保留数据目录以及用于历史审批的检查点根密钥。状态查询返回当前注册、实例锁占用以及最近一次持久状态。Windows 通过当前用户的受保护命名事件发出排空请求，macOS 由 LaunchAgent 发出终止信号。Linux 使用 `KillMode=mixed`，先将 SIGTERM 发送给主进程，由服务先排空 Turn 再停 Worker。systemd 的 90 秒停止上限覆盖服务最多 60 秒的 Turn 排空窗口，并给状态收束留出时间。持续阻塞时，超时后由 systemd 强制收束控制组。

用 `codeagent-updater install` 创建发行目录后，注册时传入 `--release-root` 可让平台注册指向固定的 `codeagent-launcher`。发行目录绑定一个独立的数据目录，版本切换沿用同一系统服务定义。Unix 启动器转发停止信号并等待 Core 排空，Windows 停止命令通过命名事件及启动器锁等待退出。用户主动停止时，已暂存版本留到下次启动。`service-definition --release-root` 可以预览固定启动器的命令行。

生命周期命令先校验注册所有权。Windows 从任务计划程序读取任务定义，核对安装标记、任务 URI 和用户 SID。macOS 和 Linux 校验磁盘定义的安装标记，并核对已加载定义的位置。遇到同名外部注册时，命令保留原定义。

卸载在平台确认注册已移除后才清理本机收据。Windows 若删除后查询失败，会保留收据。重试时用同名查询和任务清单确认原任务已不存在，并核对实例锁已释放，再收束收据。Linux 卸载复查失败时恢复已停用的原定义，供下次核验和重试。

安装在数据目录写入含 SHA-256 的注册收据。固定启动器的收据还记录发行目录。后续命令核对 Unix 的完整定义文件，或 Windows 导出任务的执行程序、参数和工作目录，并要求 Windows 仍使用当前用户的交互令牌和普通权限。Linux 拒绝带覆盖文件的单元。卸载后重新加载失败时保留已停用的原定义，供下次核验并重试。旧注册缺少收据时，使用同一配置重新安装，只有与现有定义一致时才补发收据。

在专用测试账号的登录会话中，用待验收的 `codeagent` 和仓内测试探针运行真实注册验收。探针读取系统凭据并直接请求当前 API。

```text
cargo build --locked -p codeagent-core --example native-service-probe
python -B scripts/service_acceptance.py --execute --server <codeagent 可执行文件> --probe <native-service-probe 可执行文件> [--release-root <专用测试发行目录>]
```

脚本使用独立临时数据目录和空闲回环端口，通过平台服务管理器安装、启动、停止和卸载。验收会验证系统凭据库提供的普通设备身份，并重启服务读取此前创建的测试会话。清理失败时保留测试目录并打印路径，供操作者用相同可执行文件和数据目录检查注册并重试卸载。验收通过时测试设备令牌已注销。原生卸载保留系统凭据库中的启动根密钥，独立测试账号可一并清理测试凭据。常规发布检查对系统服务覆盖原生定义及脚本的模拟回归。

托管服务从操作系统凭据库读取稳定的检查点根密钥，每次启动生成仅保留在进程内的管理员令牌。普通消费端从系统凭据库读取单独签发的短期设备令牌。Linux 需要可用的登录会话 Secret Service 与 `/usr/bin/secret-tool`，macOS 需要可访问的用户 Keychain。安装定义仅包含可执行文件路径、数据目录和回环地址等公开参数。手动启动仍允许受信任启动器通过环境传入凭据。

省略启动选项时，系统服务使用默认 Profile。受信任的安装者可以显式提供已有的本机 YAML Profile、回环模型端点与标识、固定版本和包摘要的 Worker，以及选定的 WASI 工具。安装时复用服务端参数校验，保留 Profile 文件的绝对路径；启动时读取当前文件并重验已选插件。托管定义只记录公开参数，服务账户使用系统凭据库中的已选版本完成模型认证。

使用 `GET /api/v1/admin/model-credential` 查询活动版本，通过 `POST /api/v1/admin/model-credential/rotate` 预览并确认轮换。候选密钥由可信本机客户端从凭据来源读取。系统凭据库不可用时切换失败，当前生效版本保留。

从静态环境注入迁移前须排空仍需原密钥的 Turn，再移除注入并执行首次轮换。历史 Turn 若没有持久密钥版本，版本化运行模式仅允许其匿名调用。

托管服务启用产物审批时，会把另一个短期令牌写入当前用户系统凭据库的审批专用槽。普通 CLI、Web 和 TUI 仍使用各自的读写凭据。审批令牌只允许无浏览器 Origin 的本机请求响应或重新申请运行时审批，不能访问其他 API 或启动器命令。

审批客户端使用 `POST /api/v1/approvals/{approval_id}/respond` 或 `POST /api/v1/approvals/{approval_id}/renew`，并在系统凭据库读取审批专用槽。

服务端使用数据目录启动锁保护 SQLite，并独占监听地址。同一数据目录的重复启动会失败。连接已有实例使用已签发的客户端连接信息。

托管启动器在提交队列恢复前发布短期设备凭据。若凭据发布后恢复提交失败，监听服务不会开放，后续实例会拒绝旧实例签发的令牌。系统凭据记录会在下次成功发布时更新。

服务进入运行阶段后，Cordis 凭据任务统一托管设备、浏览器引导、审批、插件管理和 Profile 管理令牌的续签。系统凭据库操作在阻塞任务池执行。停机停止新的续签，并等待已开始的发布结束。发布任务持有监听地址，防止另一实例在同一地址接管后被旧令牌覆盖。


## 自动启动安全设计

### 启动条件

用户登录后启动本机服务。启动任务只使用已安装、已校验的服务端二进制和默认配置，不执行任意插件代码作为启动脚本。

### 启动失败

启动失败时记录结构化错误，阻止消费端连接。系统服务启动器同时写入本机状态文件，CLI 或独立启动器页面读取该文件并显示告警及维护状态。服务端不持续后台重试，等待用户通过独立启动器页面或 CLI 处理配置、迁移、插件或端口问题。

状态文件至少包含 `state`、`reason_code`、`occurred_at`、`server_version`、`last_successful_start` 和 `remediation`。状态文件只允许当前用户读取，启动成功后原子替换为 `Ready` 状态，避免状态面板读取到半写入内容。

### 权限

服务端以当前本机用户权限运行。需要更高权限的工具必须通过显式 Executor 和 Policy，不通过系统服务提升权限。


## 可观测性设计

### Trace

每次请求生成 trace_id，并关联 client_request、session、turn、model_request、tool_call、approval、executor 和 plugin_call。

首版使用 Rust `tracing` 生成结构化日志，并通过 OpenTelemetry OTLP 统一导出 Trace、指标和日志。插件、Worker 和消费端请求共享 trace_id 与 request_id。未配置 OTLP endpoint 时只写本机结构化日志，不向外部网络发送遥测数据。启用导出时由部署层配置 endpoint、认证信息和采样策略。

服务端通过部署环境中的 `CODEAGENT_OTLP_ENDPOINT` 显式启用 OTLP gRPC。该地址必须是 HTTPS，或使用 IP 字面量的 HTTP 回环地址。HTTPS 使用系统信任根。部署者可在 HTTPS 下通过 `CODEAGENT_OTLP_BEARER_TOKEN` 提供认证，通过 `CODEAGENT_OTLP_SAMPLE_PERCENT` 设置 0 至 100 的 Trace 采样比例，默认 100。无效配置只写本机告警，服务仍可启动。通用 `OTEL_EXPORTER_OTLP_ENDPOINT` 不会启用导出。

当前服务入口和 HTTP 中间件记录服务生命周期、请求响应状态和耗时。后台调度器为每次 Turn 派发创建 Trace，其中模型、Worker/WASI 工具和 WASI 记忆适配的调用按子 span 关联。选定的 Worker/WASI 文本调用收到该 Trace 的 trace_id，独立的请求标识保持原有规则。提交 Turn 的 HTTP Trace、审批续跑的新派发以及服务重启后的派发目前各自生成 Trace。

遥测只记录受控类型、结果、重试标记和耗时，不采集 URL、业务标识、请求头、正文、工作区路径或凭据。导出采用有界批处理。Collector 暂时不可用时，本机服务继续运行，失败批次可能丢失。

### 指标

| 指标组 | 指标 |
|---|---|
| 请求 | 请求量、延迟、错误率、重试和取消 |
| Turn | 活跃数、完成率、平均步数、恢复数和暂停数 |
| Provider | 首 token 延迟、流速、用量、限流和错误 |
| 工具 | 调用量、延迟、拒绝、超时和未知副作用 |
| 插件 | 启动耗时、健康状态、Worker 重启、版本流量 |
| 存储 | 写入延迟、事务失败、事件积压和游标滞后 |
| 资源 | CPU、内存、文件、进程和网络配额 |

`codeagent.turn.terminal` 在 Turn 以新版本提交终态后按 `completed`、`failed`、`cancelled` 分类计数。恢复运行后提交的新终态另计一次，回执重放不重复计数。`codeagent.turn.model_steps` 对已提交终态且有内核样本的 Turn 记录累计扣减的模型预算步数。该数包含恢复前保留的预算位置，以及已扣减但实际 Provider 调用可能尚未发生的步数。

可信启动器查询状态时，服务在最多 128 个有活跃连接的 Session 上采样持久事件提交头。每种传输的待投递数取提交头与该连接已交付持久序号的差值，返回采样连接数、合计和单连接最大值。SSE 交付以事件进入 HTTP 响应体为准，WebSocket 交付以发送成功为准。WebSocket 成功重订后以新回放起点重新计算。实时信号不计入，结果不含会话标识或客户端确认位置。

流式 Provider 发出首个非空、已解码的可见正文片段时记录 `codeagent.provider.stream.time_to_first_token`，单位为秒，从进入本次 Provider 调用开始以单调时钟计时。收到首片后即使流中断，也保留该延迟样本。流成功结束且已核算的输出 Token 数大于零时，以该数量除以完整调用耗时，记录 `codeagent.provider.stream.output_tokens_per_second`。完整调用耗时包含首片等待。只输出直方图样本，不附加正文、模型名称、端点、业务标识或地址标签。空流、非流式调用不生成这两项指标。

主库的业务写事务记录 `codeagent.sqlite.write_transaction.duration`，单位为秒。从申请进程内写连接前计到事务入口返回，包含 SQLite 写锁等待、提交或回滚以及 `FULL` 持久化操作。唯一标签 `outcome` 的值为 `ok`、`contention` 或 `error`。`contention` 表示观测到 SQLite `BUSY` 或 `LOCKED`，请求是否可重试仍以原业务响应为准。释放写连接后记录样本。纯读、迁移、备份文件操作和维护副本不计入。

可写服务的可信启动代码可分别选择主库写事务和托管产物工具调用的 Cordis 遥测出口。默认出口复用现有 OTLP 仪表。工具出口只接收耗时与固定结果类别。出口退役后停止接收样本，应用继续交付实际工具结果。

后台阈值检查成功提交新 Session 快照时，向 `codeagent.sqlite.snapshot.duration` 记录无标签的秒直方图样本。计时从后台任务检查该会话开始，到主库事务成功返回，包含写连接等待、投影和提交。低于阈值、重复检查、失败以及备份和停机快照不计入。单次成功生成耗时超过 2 秒仍记录慢快照告警。

### 日志

日志使用结构化字段。核心字段包括 timestamp、level、trace_id、request_id、session_id、turn_id、plugin_id、version、operation、outcome 和 error_category。

### 健康检查

服务端健康分为进程健康、Cordis Runtime 健康、插件健康、存储健康和外部依赖健康。任一插件异常必须保留插件维度的故障信息。

状态面板的被动查询读取已发布的观测。手动检查通过当前已认证的原生 Worker 出站连接发送 `Health`。探测复核当前插件管理器代次与精确签名包的撤销许可，代次退役或撤销阻止新的探测。检查不重连、不启动新进程，也不修改业务错误率窗口或熔断状态。入站控制 Worker 和 WASI 读取现有就绪观察。SQLite 读取状态摘要。已配置的本机模型使用当前凭据和固定合成输入做限时探测。可选字段 `model_dependency` 返回探测结果，旧版 `external_dependencies` 继续返回 `not_checked`。报告不返回模型端点、凭据或响应正文。


## 性能与容量设计

### 基线指标

首版先采用以下初始目标，并通过容量基准验证和调整。

| 维度 | 关注指标 |
|---|---|
| 请求 | API P50/P95 延迟和并发连接数 |
| Turn | 首 token 延迟、单 Turn 总耗时和平均步数 |
| 事件 | 事件吞吐、SSE/WebSocket 推送延迟和游标积压 |
| 存储 | SQLite 事务延迟、事件追加吞吐和快照耗时 |
| 插件 | 启动时间、调用延迟、Worker 重启时间 |
| 资源 | 单 Turn 内存、文件、进程和网络使用 |

### 初始目标

| 指标 | 首版目标 |
|---|---|
| 本机 API P95 延迟 | 不含 Provider 等待时不超过 200 ms |
| 事件推送 P95 延迟 | 在 32 个并发事件连接的基准下不超过 500 ms |
| 服务端冷启动 | 无恢复任务时不超过 10 s |
| 单 Worker 启动 | 不超过 5 s，排空上限 60 s |
| 服务端恢复 | 最近快照可用时不超过 30 s，具体受数据库大小影响 |
| 快照生成 | 不阻塞领域事实提交，单次超过 2 s 记录告警 |
| 读连接池 | 最大 8 个连接 |
| Turn 默认总 deadline | 30 min |
| Provider 单次调用 deadline | 120 s |
| Tool/Executor 单次调用 deadline | 60 s |
| 插件健康探测 deadline | 10 s |

Provider 首 token 延迟和模型总耗时由外部 Provider 决定，单独记录，不纳入本机 API P95 门槛。

OTLP 指标 `codeagent.events.active_connections` 定期报告进程内活动连接数。`transport` 取值为 `sse`、`native_websocket` 或 `browser_websocket`。建立 SSE 响应或完成 WebSocket 升级后计入，断开或任务结束时移除。32 个连接是容量基准的取样条件，服务继续按现有身份和接入规则处理连接。

`codeagent.events.connections_opened` 使用同一组 `transport` 标签报告进程启动后的累计建立次数。新连接及断线重连各累加一次，WebSocket 在同一连接内重订时计数保持不变。对同一进程和传输类型的相邻样本，计数差除以采样间隔秒数得到每秒建立速率。进程重启后从新的累积周期开始。

### 资源预算

预算按 Session、Turn、Plugin 调用和 Executor 调用分层。预算扣减、取消释放和恢复重算必须记录在调用账本中。

### 扩容信号

当 SQLite 写入、事件积压、Worker 并发或内存达到阈值时，优先限制新 Turn、降低并发或暂停非关键插件。多实例扩展需要单独的租约和共享存储设计。


## 容量基准设计

### 基准场景

- 单 Session 串行 Turn
- 多 Session 并发 Turn
- Provider 流式响应
- 工具调用和本机执行
- WebSocket/SSE 多连接
- SQLite 事件追加和快照生成
- Worker 蓝绿启动和排空

### 采集指标

首 token 延迟、Turn 总耗时、事件延迟、SQLite 写延迟、快照耗时、内存、CPU、文件占用、队列长度和恢复耗时。

Windows Worker 基准每次执行三轮签名插件切换，记录启动、请求确认至切换完成、旧 Turn 排空、回滚保留期结束后进程回收和重启耗时。进程资源采样使用只读 Windows 句柄，核对夹具进程的直接子 PID 以及本轮专用暂存映像路径。分别记录旧版、新版和重启实例的存活状态、累计用户态与内核态 CPU 时间、活进程工作集及其峰值。无法核对身份或读取指标时，证据保留不可用原因。退出节点仅记录存活状态和终止时累计 CPU。

SQLite 基准使用真实临时文件库和业务写入入口。分别记录单 Session 串行追加与四个 Session 并发追加的吞吐和提交延迟，以及 32 个 Session 各接纳四次 Turn 的事务延迟。夹具准备完成后开始计时，单次样本包含写锁等待和事务提交。HTTP 请求另由回环服务基准测量。文件大小记录数据库连接仍打开时主文件和 WAL 的长度。

快照基准分别用默认领域事实数阈值与 UTF-8 载荷字节数阈值触发，并校验覆盖游标、投影内容和已持久化摘要。快照耗时在预置载荷提交后单独计量。运行环境、样本数、P50/P95 和最大值写入 `CODEAGENT_STORAGE_CAPACITY_EVIDENCE` 指定的 JSON 文件。生产环境仍按部署 Profile 及快照告警目标评估，容量基准记录有版本的观测结果。

### 结果用途

基准结果用于设置 Token Bucket、Session 队列上限、读连接池、快照阈值、Worker 并发和本机资源告警阈值。容量基准每月执行一次，并在重大运行时、数据库、Provider 或插件 Host 变化后追加执行。

仓库的[容量基准工作流](../.github/workflows/capacity.yml)归档实际场景、平台、构建模式和采样数。回环夹具从初始化到成功读取状态测冷启动，在同一 Session 同时保持 16 个 SSE 和 16 个 WebSocket 连接，再测 128 次状态读取和一个流式 Turn。HTTP 状态读取发生在模型派发前，Token 推送以夹具提交片段为起点，首 Token 与 Turn 完成以提交 Turn 为起点。夹具收到所有连接的首 Token 后再送出终止帧。结果用于追踪趋势，生产目标需用目标机器、已选 Provider、实际负载与数据量复测。

单会话与跨会话基准各提交四个 Turn，前者使用一个 Session，后者每个 Session 提交一个。合成模型保持首轮请求在途，确认同时到达的请求数后释放响应。计数覆盖模型收到 HTTP 请求到发布最终块的真实在途区间，校验两种场景的最大值分别为 1 和 4。报告记录每个 Turn 从发起 HTTP 提交到客户端收到首 Token、持久完成事实的时间，以及首个提交到全批完成的耗时。模型延迟和首轮同步计入测量，不设跨机器耗时阈值。


## 限流与配额设计

### 限流维度

单用户本机服务按 Session、Turn、Provider、Tool、Plugin、Worker 和事件连接分别统计速率和并发。

首版使用 Token Bucket，默认容量 20、补充速率每秒 5 个。每个维度可以通过非安全 YAML Profile 覆盖参数，允许有限突发流量，同时限制长期平均速率。计数器在内存中维护，关键限流事实写入结构化日志和审计记录。

### 处理规则

- 请求速率超限返回 `rate_limited` 和 retry_after。
- Turn 并发超限进入队列或拒绝，遵守 Session 队列上限。
- Provider 限流不直接消耗工具预算。
- Worker 资源超限触发熔断或暂停新调用。
- 预算超限立即停止当前 Turn。

### 记录

限流和配额事件记录主体、Session、Turn、插件、当前计数、阈值、决策和恢复时间。

本机 HTTP 与 WebSocket 写令牌桶在每个耗尽时段首次拒绝时记录结构化安全日志，字段使用通道、决定、剩余额度、容量、补充速率与重试秒数。已认证请求的审计保存可信主体、已核对的资源和数值证据摘要。每实例最多一条限流审计等待持久写入，`429` 响应独立返回。写入不可用时保留本机日志，未认证的浏览器引导兑换使用独立令牌桶和本机日志。


## 发布与分发

### 发布内容

服务端发布包包含服务端二进制、可信内建插件、默认 YAML 配置、SQLite Schema、协议描述和迁移脚本。动态插件单独发布 Manifest、代码包、签名和兼容范围。

首版采用服务端安装包加 ZIP 格式签名插件包。ZIP 包包含 Manifest、插件内容、签名和校验摘要。安装包负责服务端二进制、内建插件和默认资源，插件包通过签名、来源、Host API、协议和权限校验后才允许安装或进入路由。

发行按 Windows、Linux 和 macOS 的本机 Rust 目标分别构建。默认服务包使用 v2 清单，包含 `bin/codeagent`，以及默认 Profile、嵌入构建的插件公钥清单、SQLite 迁移、协议源文件和描述符、JSON Schema。`release.json` 记录发行版本、Git 提交、工具链、目标平台及每个文件的 SHA-256。构建脚本把同一 UTC 构建时间写到服务端和归档元数据，ZIP 使用注释，`tar.zst` 使用 `release.json` 成员的 USTAR 时间戳。两个格式都固定成员顺序和权限，发行签名覆盖完整归档。重现构建时可用 `SOURCE_DATE_EPOCH` 固定构建时间。

服务包还包含目标平台对应的 ripgrep，位于 `bin/rg`，Windows 为 `bin/rg.exe`，供内建的 Glob 和 Grep 工具通过子进程调用。可执行文件取自仓库的 `vendor/ripgrep/`，版本、来源和校验值记录在该目录的 `README.md` 中，升级 ripgrep 时替换全部平台的文件并同步更新校验值。打包时校验该条目与仓库中的文件一致，运行时优先使用主程序旁的 ripgrep，开发检出不带该文件时退回 `PATH`。ripgrep 早于随包分发之前的归档不包含该条目，仍然可以通过验签和安装。

`build --product-version` 指定发行版本，支持 SemVer 和 `1.2605.04.01` 这类历史格式。省略选项时使用构建环境的 `CODEAGENT3_VERSION`，再回退到 Core 的 Cargo 包版本。构建器将同一个版本串嵌入 Core 并写入 `release.json`。Core 使用编译期版本进行查新、版本准入与强制更新查询，并将其写入服务状态和诊断包。`verify --smoke` 和相邻版本门禁会核对实际运行的 Core 是否与签名清单一致。

### 发布校验

发布前校验 Rust 工具链、依赖锁定、Host API、内建插件清单、数据库迁移、客户端 API 和事件版本。

在干净的 Git 工作区使用 Python 3.11 或更高版本、Rust stable 与 OpenSSL 3 构建和签名。可通过 `CODEAGENT_OPENSSL` 指定 OpenSSL 3 的可执行文件。`plugin-public-keys.json` 是数组，每项包含 `key_id` 和 `public_key_hex`。发行签名的私钥由发布者保管，验证者通过受信任渠道单独获取对应公钥。命令中的输出目录为示例，现有同名制品需要先移走。

```text
python -B scripts/release.py build --plugin-public-keys ../release-keys/plugin-public-keys.json --expires-at 2027-06-30T00:00:00Z --output ../release-dist/codeagent.zip
python -B scripts/release.py signature-request --archive ../release-dist/codeagent.zip --output ../release-dist/codeagent.signing-message
python -B scripts/release.py sign --archive ../release-dist/codeagent.zip --private-key ../release-keys/release-private.pem --public-key ../release-keys/release-public.pem --signature ../release-dist/codeagent.zip.sig
python -B scripts/release.py verify --archive ../release-dist/codeagent.zip --public-key ../release-keys/release-public.pem --signature ../release-dist/codeagent.zip.sig --smoke
```

Linux 和 macOS 也可以把 `build --output` 的文件名设为 `codeagent.tar.zst`。发行脚本通过 `zstd` 命令读写该格式。签名和验证命令使用对应归档及其 `.sig` 路径。

生产环境可把 `signature-request` 生成的签名请求交给外部签名器。签名载荷由 ASCII 域、一字节 `0x00` 和完整归档的 32 字节 SHA-256 原始摘要组成。ZIP 使用 `codeagent.release-zip.v1`，`tar.zst` 使用 `codeagent.release-tar-zst.v1`。输出为独立的 64 字节 Ed25519 签名。用户验签后可用包内更新器安装，再用 `codeagent service-install` 注册本机用户服务。`--smoke` 在目标平台检查发行二进制和原生服务定义，并用临时启动的回环服务、包内 CLI 和一次性凭据生成诊断 ZIP，核对回执及 ZIP 内部成员摘要后执行排空停机。发行工作流还使用公开测试签名验证插件的离线安装和产品首次安装。真实系统服务注册由目标机器的用户执行。

待发布候选包在构建时用 `--expires-at` 指定截止时间，如 `2027-06-30T00:00:00Z`。截止时间必须晚于构建时间，以整秒 UTC 时间写入被签名的 `release.json`。兼容性门禁要求候选仍在有效期内。新工具可读取历史无截止时间的制品。候选在暂存期间过期时，启动器记录 `release_archive_expired` 并继续启动当前版本，已生效的版本和回滚指针仍可使用。已经安装旧版启动器的机器先停掉旧启动器，再用新版更新器执行下文的 `prepare --refresh-tools`，更新两项稳定工具并暂存候选。

默认 `build` 生成 v2 服务包。使用 `--with-update-tools` 同时交付识别两种清单的启动器和更新器。从旧版安装升级时，须先经可被旧更新器接受的已签名过渡包执行 `prepare --refresh-tools`，或刷新已安装的稳定工具到支持 v2 的版本，再切换频道。安装器继续识别历史 v1 包并支持回滚。

相邻版本门禁使用候选包自带的 `codeagent` 验证当前会话 API、SSE 和重启持久化。正式前版的已签名包用于演练 SQLite 升级与回滚。

#### 本机更新执行器

`codeagent-updater` 和 `codeagent-launcher` 随 CI 二进制工件构建。本机可用 `cargo build --release --locked -p codeagent-plugin-updates-and-operations --bins` 构建。用 `scripts/release.py build --with-update-tools` 可将两者一起打进签名的首次安装包。更新包继续兼容服务端、CLI 和调试客户端的布局。使用独立于安装包的可信 Ed25519 公钥准备与本机目标匹配的签名包。

```text
codeagent-updater install --root <新的绝对安装目录> --archive <release.zip> --signature <release.zip.sig> --public-key <32字节公钥的十六进制>
codeagent-updater uninstall --root <安装目录>
codeagent-updater prepare --root <安装目录> --archive <release.zip> --signature <release.zip.sig> --public-key <32字节公钥的十六进制> --sha256 <ZIP的SHA-256>
codeagent-updater prepare --refresh-tools --root <现有安装目录> --archive <release.zip> --signature <release.zip.sig> --public-key <已固定的32字节公钥的十六进制>
codeagent-updater prepare --root <安装目录>
codeagent-updater status --root <安装目录>
codeagent-updater diagnose --root <安装目录>
codeagent-launcher --root <安装目录> -- --data-dir <服务数据目录>
```

首次安装使用已验签分发的更新器。更新器在目标目录同级的临时目录核对签名、文件摘要和服务健康，再一次性发布新目录。目标目录的父目录必须存在。目标已有文件或目录时退出。安装完成后 `bin/` 包含稳定的启动器和更新器，启动器把安装时记录的发行公钥传给服务端，用于后续在线更新。

旧原生安装需要读取新版本格式时，先通过平时的服务入口停止原启动器。使用原发行公钥验证带 `--with-update-tools` 构建的发行包，将其中的新版 `codeagent-updater` 解包到安装根之外，并用它运行 `prepare --refresh-tools`。更新器核对安装根已固定的公钥，并验证包内两个工具可以读取候选、当前和回滚版本号。更新器先原子替换启动器，再原子替换更新器，两个文件到位后发布暂存状态。安装根、服务注册和现有版本指针可继续使用。途中中断时可重试同一签名包。通过平时的入口启动后，健康检查决定提交新版本或恢复原版本指针。回滚后新版工具仍可管理该安装。

安装后的启动器与更新器可从自身所在的 `bin/` 定位安装根。显式 `--root` 优先，其次是 `CODEAGENT_RELEASE_ROOT` 和安装器设置的 `CLI_INSTALL_DIR`。卸载也读取旧变量 `CODEAGENTCLI_INSTALL_DIR`，优先于 `CLI_INSTALL_DIR`。首次安装发布的 `current.json` 指向最终版本目录。

产品卸载先停止并注销该发行目录绑定的系统服务，然后移除版本目录和更新记录。数据目录和检查点根密钥保留。手动启动的进程退出后可重试；发现发行目录内有产品布局之外的文件时保留现场。Windows 由发行目录外的更新器执行卸载。安装和卸载在目标父目录使用同一个隐藏锁文件。

准备成功后版本进入 `STAGED`，当前指针保持原值。启动器下次启动时切换指针，根据签名清单选择候选包的 Core 入口，以 `--health-check` 在临时数据目录探测健康。探测通过后提交。探测失败或切换过程被中断时恢复上一份指针。版本文件保存在安装目录的 `versions/`，更新状态与跨进程锁保存在 `updates/`。已激活的同一版本及提交再次准备时返回退出码 3。

查新、准入和本机执行器使用同一版本格式，支持 SemVer 和 `1.2605.04.01` 这类历史发布版本。历史版本依次比较发布层级、主版本、年份、次版本、补丁、构建序号、第二构建序号和生产序号。签名清单、任务、版本指针和安装目录保留发布时的原始版本串，验签后仍要求签名清单中的版本与目录提供的目标完全一致。

`current.json` 记录当前与上一版的版本、提交、构建时间和切换代次，健康检查通过才写入 `committedAt`。`previous.json` 保存切换前的指针。回滚同时恢复切换前的两份指针与原提交时间。构建时间取自已验签的归档，历史包也可从旧任务的 `candidateBuildTime` 补充显示信息。没有构建时间的历史记录显示空值。

提交记录与两份指针一致后，启动器保留当前构建和上一构建。其余具有完整安装标记的版本，以及更新器登记过的中断暂存区，在更新锁下移出版本路径，再交给后台删除。后续启动可继续中断的清理。健康检查失败时，两份恢复后的指针所引用的构建都保留，包括本次候选正好是原上一版的情况。

新安装的 `updates/update-state.json` 使用扁平的 `snake_case` 字段，例如 `candidate_version`、`confirmed_version` 和 `generation`。`status` 与 `diagnose` 按安装的状态文件格式输出状态。`updates/update-state-witness.json` 保存执行器写入记录的摘要和回滚信息。执行器保留已经发布的状态摘要，写入下一条状态时被中断也能接着读取原状态。外部协调器可以把 `FAILED` 或 `ROLLED_BACK` 重置为 `IDLE` 并保留 `generation` 与 `failure_count`。已有 Rust 安装继续使用其已写入的嵌套格式，兼容安装目录里的旧版启动器与更新器。

新归档暂存记录同时保存已验证的 SHA-256 和清单要求，强制规则提供摘要时必须与暂存摘要一致。激活前要求对应清单存在且未过期；缺少这类持久化证据的历史状态仍按旧版兼容流程处理。

`updates/update-checkpoint.json` 在切换前记录代次与回滚指针。损坏的状态文件可在诊断中以 `IDLE` 查看。下一次启动依据检查点完成回滚，保留代次并恢复可启动版本。没有检查点的历史安装遇到状态损坏时会先探测当前版本，探测失败时回退到已完成的上一版。

可读取旧版指针的短 Git 提交和旧状态文件的代次、失败次数。版本目录始终从本机安装根推导。缺少执行器记录的旧版暂存文件保留，候选需要从签名包重新准备。

启动器可直接从有完整版本指针的旧安装 `bin/` 启动。无原生发行清单的历史版本可使用 `codeagent-core`，Windows 使用对应的 `.exe`。普通启动先查当前、上一版本，再查安装根的 `bin/` 和进程的 PATH。普通启动从安装根 `bin/` 或 PATH 也可找到改名后的 `codeagent`。任一版本目录都须通过 `install.complete` 检查。签名候选与托管服务按清单使用版本目录中的入口。v2 使用 `codeagent`，历史 v1 使用 `codeagent-server`。原生发布门禁会用真实二进制验收旧版启动和未完成版本的回退。

新安装的更新事务原子创建 `updates/update.lock`，其中记录 PID、进程名、时间戳和执行器版本。准备进程取得锁后才消费一次性任务，事务结束时释放记录。持有操作系统锁的事务继续独占执行。没有操作系统锁的历史 JSON 租约在达到 600 秒、持有进程退出或 PID 已对应其他程序时可接管。内容损坏或来源不明的空文件保留供排查。已识别的旧 Rust 安装沿用原有的空锁文件，让新旧二进制继续在同一个文件上互斥。新版保留自身写入的检查点代次，以识别回退后旧执行器留下的空锁。

部署端通过 `ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE`、`ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST` 和 `ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS` 提供更新查询的 HTTPS 地址。本机测试可使用回环 HTTP 地址。Core 在这三类查询中用 `x-agent-client-version` 传递编译期产品版本。`--disable-update` 关闭普通查新，强制规则和版本准入仍会查询。

企业登录集成通过 `AuthenticatedUserProfileService` 发布已验证的账号和部门编码，并在退出或更换会话时清空资料。嵌入 Core 的宿主用 `LocalService::with_authenticated_user_profile` 提供同一份进程内缓存。两项资料齐备且可写入 HTTP 头时，三类查询一并发送 `x-agent-user-account` 和 `x-agent-user-department`。未接入登录集成的部署和独立更新器按匿名发起查询。归档及分离签名下载使用各自的发布地址。资料变更使上个会话的查询结果、更新确认和下载凭据失效，已暂存的包继续按强制规则和启动器的事务状态处理。

发布目录和下载端点使用系统 CA 校验 HTTPS 证书与主机名。使用企业私有 CA 时，可将 PEM 证书链放到调用进程可执行文件旁的 `custom/cert.pem`，或将 `NODE_EXTRA_CA_CERTS` 指向 PEM 文件。额外证书追加到系统信任链，文件路径可以包含非 ASCII 字符。无法读取或无效的额外证书文件会被忽略。企业 CA 部署到自动重启的托管服务时，需在服务的启动环境中配置该文件，供各版本进程和更新器使用。下载的归档执行 Ed25519 签名校验。

在线更新使用 `CODEAGENT_RELEASE_ROOT` 或 `CLI_INSTALL_DIR` 定位安装根，并使用受信任的 `CODEAGENT_RELEASE_PUBLIC_KEY` 验签。发布目录可返回 `signatureUrl` 指向独立 Ed25519 签名。归档地址没有查询参数时可直接追加 `.sig`，带查询参数时需要显式签名地址。下载匹配已选发布，最多 500 MiB，验签后返回下载凭据。`destPath` 可省略，也可指定私有下载目录内和归档格式匹配的文件名。安装通过一次性任务文件交给独立进程处理。升级仍在用早期更新器的机器时，先以 ZIP 交付支持两种格式的服务。此后服务可用自身的独立子进程准备 `tar.zst`，由已安装的启动器激活。由启动器管理的服务安装后会排空并重启，其他运行方式会报告已暂存。

不带包参数的 `codeagent-updater prepare` 可消费历史 camelCase `update-task.json`。配置了 `CODEAGENT3_CONFIG_DIR` 时从该目录的 `updates/` 读取，否则优先读取安装根，其次是已关联的配置目录或 `~/.cac/updates/`。执行器取得更新锁后消费任务。同版本同提交返回 3，已暂存返回 0，执行失败返回 1。预下载包使用相邻 `.sig`，缺少本地签名时从发行源获取。预签名下载地址可使用文件的可选 `signatureUrl`，或从受信任目录中匹配同一发行记录。已安装的发行公钥用于这两种路径的验签。历史未登记公钥的安装可用部署方配置的公钥。

配置目录和安装根分开时，配置目录的 `updates/update-state.json` 接收扁平状态，供旧编排器轮询。安装根的状态和检查点控制下载、切换与回滚。启动器根据已登记的关联补发状态，因此配置目录临时不可用时，启动器仍可完成激活。旧编排器可以提交同代次、同失败计数的 `IDLE` 确认，清除已处理的 `FAILED` 或 `ROLLED_BACK` 状态。一个状态路径同时只归属一个安装根。配置目录可用时，卸载会清理它写入的状态，保留配置目录中的用户数据。

Windows 旧版 `Windows` 安装器和 `NSIS` 类型可经历史任务或在线更新暂存。发布目录必须提供分离的 Ed25519 签名，签名域为 `codeagent.release-windows-installer.v1`，签名载荷绑定整个安装器的 SHA-256。准备和执行阶段都验证产品签名、PE 文件头及 Authenticode 证书链，旧任务缺少摘要或产品签名时拒绝暂存。完整包准备失败时，手动更新和静默调度都可从发布目录匹配同版本、同渠道且提交一致的旧安装器。完整包返回无需更新时直接结束。静默调度首先选择完整包，暂存的旧安装器在启动器重启时执行。

Windows 启动器复验已暂存文件，保存当前与回滚指针，再以 `/S` 和本地安装根启动 NSIS。若 Windows 要求提权，交互会话会显示系统 UAC 提示。用户取消时记录 `windows_installer_elevation_cancelled`，会话 0 中需要额外提权时记录 `windows_installer_elevation_requires_interactive_session`。两种情况都会恢复原有两份指针。 [Microsoft Authenticode 文件验证](https://learn.microsoft.com/en-us/windows/win32/seccrypto/example-c-program--verifying-the-signature-of-a-pe-file) [Windows Shell 启动方式](https://learn.microsoft.com/en-us/windows/win32/shell/launch) [NSIS 命令行参数](https://nsis.sourceforge.io/Docs/Chapter3.html)

启动器在请求提权前记录交接状态。安装进程退出后留出一秒交接时间，再核对选中版本的指针、可执行文件和 `install.complete`，并执行五秒健康检查。检查失败时恢复原有两份指针。启动器中断或等待超时时，恢复流程会在确认安装进程已退出后处理事务。进程身份尚未记录或无法读取时，完整重启 Windows 后尽早再次启动，以便通过系统运行时间确认已完成重启。等待交接期间，当前安装根的启动、更新与卸载会返回阻塞原因。 [Windows Shell 进程句柄](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow) [Windows 系统运行时间](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-gettickcount64)

在启用 UAC 的 Windows 测试机上，从非提权 PowerShell 分别以 `-Elevation Accept` 和 `-Elevation Cancel` 运行签名夹具验证脚本，并按提示选择允许或取消。脚本使用临时安装根和测试证书。 [Windows 安装器验证脚本](../crates/core/plugins/infrastructure/updates-and-operations/tests/support/verify_windows_installer.ps1)

Linux 的 `Linux_x64` 和 `Linux_arm64` 旧安装器可经历史任务或在线更新暂存。发布方用当前产品发行密钥签署对应架构的安装器，发布原文件及 64 字节分离签名。发布目录的预签名下载地址需提供 `signatureUrl`，本地预下载文件可带同名 `.sig`。完整包准备失败时，在线更新按已选版本、灰度渠道和提交匹配旧安装器。

```text
python -B scripts/release.py installer-signature-request --installer setup.run --target aarch64-unknown-linux-gnu --output setup.signing-message
python -B scripts/release.py installer-signature-request --installer setup.exe --target x86_64-pc-windows-msvc --output setup-windows.signing-message
openssl pkeyutl -sign -rawin -inkey release-private.pem -in setup.signing-message -out setup.run.sig
openssl pkeyutl -sign -rawin -inkey release-private.pem -in setup-windows.signing-message -out setup.exe.sig
```

兼容入口使用 `--upgrade`，将 `CLI_INSTALL_DIR` 和子进程工作目录设为当前安装根。启动器复验签名和完整文件摘要，再运行私有目录内的副本。安装器需写出匹配的版本指针、可执行文件和完成标记，之后经过同一健康检查和指针回滚流程。正式旧包发布前应核对升级实参，并在隔离安装目录验收该制品。

五个 `/api/v2/update/*` 路由由 SDK 接入插件消费 Cordis 更新服务。查新在有候选时返回目标版本、下载地址、摘要和强制标记，发布目录提供的灰度分组和发布说明会随候选返回。发布目录不可达时查新返回无更新，超时返回 `504`。准入查询故障时放行。有效准入裁决在 `data.currentVersion` 返回被检查的 Core 版本。明确拒绝且发布目录有匹配的回退包时，`data.rollbackPackage` 返回当前平台的回退版本和下载地址，同时保留 `latestPackages`。托管 Core 先启动服务并提供准入接口，CLI 和 TUI 在接入时查询裁决。手动启动 Core、CLI 或 TUI 遇到明确拒绝时提示回退并以退出码 `0` 结束。TUI 在登录、重连及准备或安装更新前检查准入。

安装回执的 `installed_version` 和 `previous_version` 来自更新器记录。`activated=false` 表示已暂存，后续由启动器切换并探测。下载失败的末帧携带空的 `local_path`，准备失败的末帧携带 `should_exit=false`。两种末帧都携带 `success=false` 和错误码。

TUI 登录后检查更新，随后每 5 分钟查新。使用 `/update` 打开普通更新确认，`/update check` 查新，`/update --force` 或 `/update apply` 安装可选更新，`/update prepare` 下载并暂存。

客户端可用 `GET /api/v2/update/check?forceOnly=true` 仅检查强制更新。

更新器的 `prepare` 和启动器的健康检查流程可用于自助恢复。

服务通过能力 `product_update_apply` 支持对已确认目标的直装。`GET /api/v2/update/check` 随候选返回 `offerId`。客户端把它作为 JSON 请求体提交给 `POST /api/v2/update/prepare`，服务在下载前核对目标，发布构建变化时返回 `update_offer_changed`。主包下载、验签或准备失败时，服务在同一操作内查找与确认目标匹配的已签名旧包。目标已经激活时直接返回回执。托管服务在完成帧返回安装回执并请求重启，非托管服务返回暂存状态。空请求体仍走普通暂存流程，客户端连接旧版服务时沿用下载凭据和安装回执接口。

查新同时返回已暂存构建的提交和 SHA-256。TUI 只有在强更被明确撤回，或暂存提交、摘要与已确认目标一致时才结束强更对话；仅版本号相同或构建身份不明时保留对话。普通更新确认另一个目标时仍会执行对应安装请求。

配置强制规则接口时，Core 在启动后立即发起后台查询，并检查遗留的暂存包。首次查新和直接准备可复用有效期内的启动结果，后续查新重新读取规则。查询和静默下载分别调度，启动不会等待查询返回。手动查新和静默调度也会对比已有暂存目标。同一构建继续待重启激活。当前与目标的构建时间均可解析时，强制目标的构建时间必须晚于当前时间。收到过时目标时，已有暂存包继续待激活，未暂存时进入普通查新。有效规则仍可指向较低的版本号。规则指定其他有效构建时，Core 先持久化新代次，再撤销旧暂存和缓存的更新目标。旧代次的暂存状态和重启请求随之失效，启动器可从现用版本恢复。新目标下载失败时继续运行当前版本。规则指定当前运行构建时，Core 缓存本次无需下载的决定，并撤销不符合规则的暂存包。强制查询故障时仍可读取已暂存版本。

下载或准备中查到与当前任务冲突的有效强制规则时，Core 中止旧传输或准备子进程，持有操作锁直至持久化新代次并撤销旧候选。旧确认请求以 `update_offer_changed` 收束。静默调度复用新规则，直接准备符合条件的完整包。被撤销的任务从静默失败计数中豁免。

强制规则明确返回无需更新、仅下发停用日期、指向当前构建或提供可识别的过时构建时，查新结果带有 `forceUpdateCleared=true`，即使普通发布目录查询失败也保留该决定。强制接口故障或响应缺少决定时省略该字段。TUI 可在强制确认框内通过 `/update check` 重查，收到 `update_offer_changed` 后也会自动重查。强制要求解除后恢复会话，手动更新目标的 `offerId` 变化时需重新确认。

启用静默更新时，Core 复用启动查到的强制目标，立即准备符合条件的完整包。查新结果用 `backgroundPreparation=true` 告知 TUI 继续进入会话，暂存成功后再提示重启。普通静默查新默认启动后 5 分钟开始，此后每 30 分钟检查。`CODEAGENT3_SILENT_UPDATE_INITIAL_DELAY_MS` 可调整普通首查延迟，`CODEAGENT3_SILENT_UPDATE_INTERVAL_MS=0` 关闭静默更新。没有强制目标时，调度器选择新版完整包，或暂存同版本、提交不同且构建时间更新的完整包。后台只下发停用日期时保留手动查新入口，停止本轮自动下载。

24 小时内连续失败 3 次时，服务停止静默重试并在查新结果中发出信号。TUI 对此信号和需要手动处理的强制规则显示只能更新或退出的确认界面。下载或安装失败时回到确认界面，用户可重试。确认时重新检查目标，版本或构建变化需重新确认。可用 `/status` 查看已暂存版本。`codeagent-updater diagnose` 可查看版本指针、状态和最近的安装、启动记录。

### 独立 TUI 安装包

桌面包包含 Core 原生程序 `bin/codeagent` 和独立 TUI `bin/tui/codeagent-tui`，Windows 使用对应的 `.exe`。ZIP 与 TAR 的两个条目都是可执行普通文件。两个二进制的源码提交分别记录在签名清单的 `revision` 和 `tui_revision` 中。

Jenkins 将 `codeagent`、`codeagent-plugin-pack`、`codeagent-updater` 和 `codeagent-launcher` 平铺在各平台的工件目录。专用服务发行包的 Core 入口为 `bin/codeagent`。桌面包使用下面的 `--tui-workspace` 命令单独构建。

在 Windows、Linux 或 macOS 的原生构建机上检出两个仓库，在 Core 根目录构建归档。Core 使用 Rust stable，TUI 应用使用其检出目录声明的工具链。签名和验证使用前文的发行签名流程。`verify --smoke` 在临时目录解包，核对两个二进制的版本，并通过实际入口检查会话参数转交、`--session-id` 的 UUID 校验和 `--output-format` 的格式校验。正式验收需要选择具备这些参数的 TUI 提交。

```sh
python -B scripts/release.py build --tui-workspace ../CodeAgentTUI --plugin-public-keys ../release-keys/plugin-public-keys.json --output ../release-dist/codeagent-tui.zip
```

解压时保留两个二进制的执行权限，将安装目录的 `bin` 加入 PATH 后，在任意工作区运行 `codeagent`。默认入口发现或启动独立的常驻 Core，并在认证连接就绪后拉起 TUI。后续窗口复用相同用户和数据目录的宿主，TUI 退出不停止 Core。`codeagent --standalone` 使用随 TUI 退出的私有服务。指定 `--server-url` 或 `CODEAGENT_SERVER_URL` 可直接连接已有服务。`codeagent serve` 独立提供服务，`codeagent -p "1+1"` 运行一次并输出回答。数据目录、客户端边界与责任见[共享宿主说明](local-development.md#共享宿主与-standalone)。

桌面包需使用支持 resident 交接与自动续签的 TUI 版本。发布验收同时验证两个窗口复用同一实例、窗口全部退出后 SDK 或 Web 仍能连接、凭据轮换后业务调用继续成功，以及 standalone 停机。显式停止共享宿主前应通知所有客户端并走排空流程。

#### 相邻版本发布门禁

发布负责人按目标平台提供当期候选和正式前一版的签名安装包、分离签名及独立可信公钥，并在同一平台执行兼容门禁。签名沿革文件 `lineage.json` 包含 `format_version` 值 `1`、`candidate_sha256` 和 `previous_sha256`，以当期发行根签名并绑定两个完整归档。前一版安装包使用原发行根验签。相邻版本还需从独立发布记录取出该目标已正式发布的前版归档 SHA-256。摘要与正式发布记录不一致时，门禁在执行二进制前失败。

```text
python -m pip install protobuf==6.33.6
python -B scripts/release_compatibility.py lineage-request --lineage lineage.json --out lineage.signing-message
openssl pkeyutl -sign -rawin -inkey current-release-private.pem -in lineage.signing-message -out lineage.sig
python -B scripts/release_compatibility.py verify --candidate-archive candidate.zip --candidate-signature candidate.zip.sig --candidate-public-key current-release-public.pem --previous-archive previous.zip --previous-signature previous.zip.sig --previous-public-key previous-release-public.pem --expected-previous-sha256 <正式前版ZIP的SHA-256> --lineage lineage.json --lineage-signature lineage.sig --out release-compatibility.json
```

相邻版本使用同一发行根时，原有沿革即完成旧根对候选的授权。门禁通过规范 Ed25519 SPKI DER 的 SHA-256 判断公钥是否相同，PEM 和 DER 表示可互用。两版发行根不同时，必须提供前一版发行根签署的 `trust-transition.json` 和 `trust-transition.sig`。转换凭据包含以下字段。

| 字段 | 内容 |
|---|---|
| `format_version` | 整数 `1` |
| `target` | 两份已验签制品共有的 Rust 目标三元组 |
| `previous` | 前一版的 `version`、完整 ZIP 的 `archive_sha256` 和旧根的 `signing_key_sha256` |
| `candidate` | 候选的 `version`、完整 ZIP 的 `archive_sha256` 和新根的 `signing_key_sha256` |

离线签署时，先核对旧版发行记录、两份已验签包以及新根身份。签名消息由域 `codeagent.release-key-transition.v1`、一字节 `0x00` 及转换 JSON 原始字节的 SHA-256 组成。

```text
python -B scripts/release_compatibility.py key-fingerprint --public-key current-release-public.pem
python -B scripts/release_compatibility.py key-fingerprint --public-key previous-release-public.pem
python -B scripts/release_compatibility.py transition-request --transition trust-transition.json --out transition.signing-message
openssl pkeyutl -sign -rawin -inkey previous-release-private.pem -in transition.signing-message -out trust-transition.sig
```

换根后执行相邻版 `verify` 时追加 `--trust-transition trust-transition.json --trust-transition-signature trust-transition.sig`。旧根签名、两份 ZIP 各自的签名和候选沿革都通过后，门禁才运行兼容性测试。报告记录 `signing_root` 为 `unchanged` 或 `rotated`。换根报告包含转换凭据摘要和两把公钥的指纹。

首次发行的沿革声明由作为起点的发行根签署，`previous_sha256` 必须为 `null`。省略三个 `--previous-*` 参数，从独立可信的发布配置提供 `--first-release-sha256 <已批准候选ZIP的SHA-256>`。候选自签的首次发行声明缺少外部固定摘要时会被拒绝。通过后报告标记 `first-release` 和 `signing_root: bootstrap`，并执行当期真实二进制、会话、SQLite 迁移及签名包 Protobuf 检查。相邻版本报告标记 `adjacent`。门禁拒绝重复使用当期 Core 二进制的包、相同源码提交、脏工作区构建、平台不匹配和未经签名绑定的前一版。

- 当期 Core 实际运行 v2 会话 API，验证创建、读取、实时 SSE 事件及停机重启后的持久化。
- 当期 Core 迁移旧版正常停机后的数据目录副本。门禁核对签名迁移脚本的 SQLx 校验摘要和 SQLite 完整性，使用原版重开迁移前副本演练回滚。前版提供当前会话读取接口时，还会验证前版创建的会话在升级及回滚后仍可读取。
- Protobuf 门禁检查已发布字段编号、类型、枚举项及 RPC 请求、响应和流式形状。Worker 跨版本行为、真实平台系统服务和用户凭据库由对应专项验证覆盖。

GitHub 的独立兼容性工作流接受本仓库 Actions 暂存制品的 run ID、制品名称和原生平台。制品内使用 `candidate.zip`、`candidate.zip.sig`、`lineage.json`、`lineage.sig`，相邻版本同时提供 `previous.zip` 和 `previous.zip.sig`，换根时再提供两个 `trust-transition` 文件。独立的仓库变量 `CODEAGENT_RELEASE_CURRENT_PUBLIC_KEY` 和 `CODEAGENT_RELEASE_PREVIOUS_PUBLIC_KEY` 提供 PEM 公钥。

由发布负责人从正式发行记录维护 `CODEAGENT_RELEASE_PREVIOUS_SHA256_BY_TARGET`，值为 Rust 目标三元组到正式前版 ZIP SHA-256 的 JSON 映射。首次发行的目标通过 `CODEAGENT_RELEASE_FIRST_SHA256_BY_TARGET` 保存已批准的候选 ZIP 摘要。同一目标只能配置其中一种。正式发布后推进该目标的前版记录。Actions 暂存保留期到期时，重新暂存原始 ZIP 和对应签名。发布者应为每个目标平台归档其 `release-compatibility.json`，相邻版本的报告包含 `previous_anchor_sha256`。

### 动态插件发布

目标由 `PluginManagerPlugin` 校验来源、签名、插件 ID、版本、Host API 范围、协议版本、权限和状态迁移声明，宿主负责候选实例的启动与健康复核。未经校验的插件不能进入可用路由。

使用仓库的 `codeagent-plugin-pack` 生成待签字节、组装 ZIP 并调用宿主校验器。输入目录包含 `manifest.yaml`、按运行方式选定的代码资产和声明的配置、状态 Schema。以下命令中的 `plugin.sig` 为发布者使用 Ed25519 私钥对 `plugin.signing-message` 的原始 64 字节签名。

```text
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- prepare plugin-draft plugin.signing-message
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- assemble plugin-draft plugin.sig <插件公钥十六进制> plugin.zip
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- verify plugin.zip <key-id> <插件公钥十六进制>
```

### 插件版本认证与复认证

在插件实际目标平台使用 `codeagent-plugin-pack` 准备发行认证。每个命令的 `<inputs>` 展开为 `plugin.zip <publisher-key-id> <publisher-public-key-hex> <dependency-lock> <runtime-lock> <risk>`。依赖锁定文件来自插件构建。运行环境锁定文件固定 Wasmtime 运行时版本及能力配置，或 Worker 宿主隔离环境及适用的基础镜像摘要。核验使用实际待发布版本的锁定文件。`risk` 取 `low`、`medium`、`high` 或 `critical`，由发行评审根据能力和权限确定。

```text
codeagent-plugin-pack certification-subject <inputs>
codeagent-plugin-pack certification-draft <inputs> report.json <authority-key-id> <expiry-unix-seconds> receipt.json
codeagent-plugin-pack certification-message receipt.json receipt.signing-message
codeagent-plugin-pack certification-verify <inputs> report.json receipt.json receipt.sig <authority-key-id> <authority-public-key-hex>
```

可信 CI 将 `certification-subject` 输出和该工件对应的真实检查结果写入 `report.json`。文件应满足 `plugin/CertificationReport` Schema。评审者先核对 CI 工件、针对该版本的测试结果和风险，再使用独立评审私钥签名 `receipt.signing-message` 的原始字节。该文件由 ASCII 域 `codeagent.plugin.certification.v1`、一字节 `0x00` 及规范回执 JSON 拼接而成。签名保存为独立的 64 字节 `receipt.sig`。打包命令只读取公钥和签名，签名服务保存私钥。

保存原始 `report.json`、`receipt.json`、`receipt.sig` 及评审所用锁定文件。发布门禁执行 `certification-verify`，只有 `certified` 状态返回成功。`recertification_required` 提供变化或过期的原因，重新运行对应测试并取得新的审批签名。旧报告仍用于核验旧签名时的证据，同版替换后的不同 ZIP 须作为独立工件重新评审。

发布核验从受信任发行配置读取评审公钥，从当前构建记录读取依赖和运行环境锁定文件。从 ZIP 或报告取得的公钥不得用作评审信任根。

### 动态插件在线治理

先离线安装本地签名 ZIP。对可在线管理的 Worker，通过 `GET /api/v1/plugins/{plugin_id}/runtime` 查询当前版本和修订，调用同一插件下的 `upgrade`、`rollback` 或 `disable` 预览和确认变更。升级指向已安装包的完整 SHA-256，回滚选上一版本，停用选当前版本。

托管部署配置 Worker 后，会在当前用户的系统凭据库签发单独的短期插件管理令牌。该令牌只能调用本机状态和三种治理命令。手动启动时可以使用受信任启动器提供的本机令牌。普通 Web 设备使用本机读写凭据及 CSRF 校验。停用关键插件需要单独的维护流程。

永久撤销使用离线本机命令。先排空并停止同一数据目录下的服务。命令验证已安装 ZIP 和完整摘要，对应相同原因的重试返回首次记录。显式配置了被撤销版本时，服务启动拒绝装载该版本。若主库不可用，命令仍可发布插件库内的撤销证明。启动恢复后，健康可写主库会同步撤销、审计和安全通知。恢复 SQLite 备份时保留插件库中的撤销证明。

```text
codeagent revoke-plugin --data-dir <目录> --plugin-id <插件ID> --plugin-version <版本> --package-sha256 <签名包SHA-256> --reason "<撤销原因>"
```

可信启动器手动启动服务时，可用同一启动器 Bearer 请求 `POST /api/v1/plugins/{plugin_id}/emergency-revoke`。托管场景使用对应监听地址的专用应急凭据。请求要求完整包摘要、原因和显式确认。成功回执固定到该插件、版本和签名包。收到 `503` 后，按原参数重发以复验独立撤销及处置状态。主库恢复后，服务从独立证据补投审计。在确认前保留原调用账本和证据。

托管服务通过系统凭据库为原生紧急撤销发布独立的短期令牌。插件管理和 Profile 管理使用各自的专用凭据。若无法取得托管应急凭据，操作者可运行 `codeagent service-stop --data-dir <绝对路径>`，等待托管实例退出，再执行上面的 `revoke-plugin` 离线命令。

健康重启可结算撤销前已发布、结果尚未提交的宿主产物。服务使用现有信任根核验原签名 ZIP 和精确安装收据，再核对原调用消费的审批以及私有目录中文件的 SHA-256。证据一致时提交 `InvocationReconciled`，结束中断的 Turn 并释放会话执行槽。保留原签名包、撤销记录、审批和产物供核查。遇到证据缺失或不一致时，调用保持 `OutcomeUnknown` 并等待人工核实。对账过程无需启动已撤销的 Worker。

### 发布回滚

服务端和插件版本都保留上一个可用版本。回滚前停止新调用，排空当前版本，恢复路由，再按数据 Schema 和调用账本执行状态检查。


## 发布检查清单

### 构建

- Rust stable 工具链和依赖锁定
- Cargo Feature 与 YAML Profile 一致
- 内建插件清单和替换策略一致
- Protobuf/gRPC 代码生成结果已更新

### 数据和协议

- `sqlx migrate` 脚本通过校验
- SQLite Schema 版本正确
- `/api/v1` API 兼容性已检查
- WebSocket、SSE 和 Worker Envelope 版本一致
- 每个目标平台的签名发行包都已通过相邻版本门禁。首次发行已归档签名声明及当期验证报告。

### 安全

- 安装包内置受信任公钥
- ZIP 插件签名和校验摘要有效
- 权限、密钥和审计配置已检查
- 发布包不包含密钥和未脱敏数据

### 恢复

- 快照和 WAL 备份可读取
- 最近 30 天备份保留策略生效
- 蓝绿回滚流程已验证
- 未知副作用处理流程已验证


## 支持策略

### 版本支持

服务端发布版本绑定对应的 API、Schema、插件 Host API 和文档版本。支持当前版本和一个前一版本。当前版本支持完整安全修复和关键恢复问题，前一版本支持安全修复和关键兼容问题。

### 插件支持

内建插件随服务端版本维护。签名外部插件由插件发布者维护，但必须满足 CodeAgent Host API、协议、权限和数据迁移契约。

### 问题分级

P0 处理安全、数据损坏和无法恢复问题。P1 处理核心执行、持久化和插件装载故障。P2 处理单项能力降级、性能回退和客户端展示问题。


## 默认配置设计

### 默认能力

- Cordis Runtime
- SQLite 状态和事件存储
- WebSocket 和 SSE
- 本机 Executor
- SQLite FTS5
- OpenTelemetry OTLP
- 本机状态 Web UI

### 默认安全策略

- 严格拒绝未知 YAML 字段
- 关键插件禁止普通状态面板停用
- 高风险工具需要 Policy 或审批
- 外部插件必须签名并运行在 WASM 或 Worker
- 备份保留最近 30 天

### 默认资源策略

默认启用 Token Bucket、Session 8 个请求的固定队列上限、每 100 个领域事实或 10 MB 的快照阈值、8 个 SQLite 读连接、60 秒维护排空超时、插件健康阈值和插件 deadline。每日备份默认在用户本地时间凌晨 3 点执行。部署 Profile 可以覆盖非安全参数。安全参数只能提升保护等级，不能关闭签名校验、降低插件风险等级、绕过 Policy 或放宽工作区边界。


## 配置设计

### 配置格式

CodeAgent 使用 YAML 作为运行时配置格式。Cargo Feature 决定能力是否编译进入服务端，YAML Profile 决定已编译能力是否启用、使用哪一个实现和采用哪些参数。YAML 文件用于本机部署、插件 Profile、能力组合和工作区配置。解析后转换为带来源位置和版本的内部配置模型，插件只能读取经过校验的配置对象。

### 配置层级

```text
默认 YAML → 产品包 YAML → 本机部署 YAML → 工作区 YAML → 会话配置 → Turn 快照
```

后层可以覆盖前层允许覆盖的字段。安全策略、插件替换范围和凭据来源由受信任配置层控制，普通会话配置不能提升权限。

### 校验规则

- 解析阶段报告文件、路径和字段位置。
- 插件配置先校验宿主 Schema，再校验插件自身 Schema。
- 配置变更生成版本号和来源摘要。
- Turn 开始后使用配置快照，执行过程不读取漂移中的配置。
- 配置更新按插件声明决定是否触发同 Fiber update 或新的 Fiber replacement。

插件配置字段必须声明更新策略。标记为 `hot-update` 的字段可以在同一 Fiber 上原地更新。影响依赖、权限、Service 位置或资源边界的字段不能原地更新，需要触发新的运行身份或拒绝更新。

安全参数包括签名校验、插件风险等级、Policy 强制执行、工作区根目录、允许的网络目的地、凭据来源、WASM 能力和执行器权限。Profile 只能收紧这些参数，不能关闭校验、降低风险等级、扩大路径或网络范围。


## 通知设计

### 通知类型

- 审批请求
- Turn 完成或失败
- 插件健康异常
- 备份失败
- 安全事件
- 服务进入维护状态

### 通知内容

通知包含级别、标题、Session 或 Turn 摘要、时间、状态面板入口和建议动作。通知不包含凭据、完整提示词、敏感文件内容和未经授权的工具参数。

### 消费端处理

服务端只对审批请求、Turn 或插件失败、安全事件和维护状态发送通知。TUI、Web、Desktop 及各类助手客户端按自身交互方式渲染。重复通知使用 event_id 去重，普通 Token 和进度事件只进入事件流，不触发系统通知。

本机托管服务从当前用户待处理的审批、失败、安全和维护条目投递系统通知。通知使用固定标题和查看建议。具体会话、任务、凭据、文件路径和正文留在经过认证的状态面板。普通插件切换和会话删除等其余提醒继续出现在收件箱。

Windows 使用当前交互会话的系统通知区域。Linux 使用本机 Unix 会话总线与系统安装的 `notify-send`，macOS 使用当前桌面会话的系统通知助手。后台会话没有可用桌面或出现投递失败时，服务保留诊断并继续运行。系统接受投递请求后，免打扰和锁屏显示由操作系统控制。

托管服务在调用系统前将事件标识摘要原子写入独立投递记录，正常和维护入口共用该记录。它限制重启后重复弹出通知，无法确认的请求保留诊断。系统投递与用户确认是两个操作。只读维护确认需要可信本机启动器凭据或托管服务签发的专用短期维护凭据。确认记录告警已查看，服务继续处于维护状态。

收件箱或投递记录暂时不可用时，服务记录状态变化，并在下轮轮询恢复读取。成功登记前不请求系统投递。若系统投递后无法更新结果，服务重新读取登记记录，将未完成的投递标记为中断，并保留原事件的去重记录。

`GET /api/v1/status` 和托管服务命令 `codeagent service-status` 均可读取最近的桌面投递结果。桌面不可用、失败或投递中断时，可从收件箱查看仍待处理的通知。
