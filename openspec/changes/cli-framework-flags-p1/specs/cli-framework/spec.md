## Purpose

建立可复用、由插件实际注册内容决定可用命令的 CLI 框架。以版本和帮助命令验证命令组注入、动态解析、扩展执行链、结构化输出与受控退出，为后续业务命令提供稳定接入方式，同时保留完整目标设计。

## ADDED Requirements

### Requirement: Host capabilities are available through the framework

框架 SHALL 为调用插件提供只读启动参数、受控退出请求和应用就绪状态，不要求业务命令直接退出进程或自行管理插件清理。

#### Scenario: Host publishes immutable arguments
- **WHEN** 宿主发布参数快照，插件读取本次启动参数
- **THEN** 插件得到原顺序的操作系统参数，读取不会修改快照

#### Scenario: Exit requests are controlled
- **WHEN** 命令请求退出，并在宿主收尾前发生重复请求
- **THEN** 首次退出请求被保留，已登记的清理仍会执行

#### Scenario: Ready follows successful assembly
- **WHEN** 插件正在初始化和注册命令，随后宿主确认装配完成
- **THEN** 用户命令只在装配完成的就绪信号之后执行

#### Scenario: Startup failure wakes waiters
- **WHEN** 已选择插件中的必要组件初始化失败
- **THEN** 用户命令不执行，等待方得到失败，已挂载资源得到清理

### Requirement: Available commands follow actual group registration

框架 SHALL 根据命令组当前有效的注册内容决定可用命令，新增命令组不要求修改通用分发器，未实现命令不冒充已支持能力。

#### Scenario: Groups control available commands
- **WHEN** 宿主装配或不装配版本与帮助命令组
- **THEN** 这两个命令仅在该组有效注册时存在

#### Scenario: Revoked groups disappear
- **WHEN** 命令组所属插件被停用
- **THEN** 新帮助与新调用不再使用该组命令，保存的旧入口不能重新发起有效调用

### Requirement: Help and argument parsing share dynamic declarations

框架 SHALL 使用注册时提供的同一份声明生成帮助和进行本次所需的基础参数解析，支持已声明的命令路径和别名。

#### Scenario: Help and parsing share declarations
- **WHEN** 新命令组声明位置参数，并被请求帮助及执行
- **THEN** 帮助展示声明的用法，有效输入按同一声明解析并传给执行入口

#### Scenario: Registered routes and aliases work
- **WHEN** 调用已注册的命令路径或其别名
- **THEN** 输入分发到所声明的目标，并保留其参数

#### Scenario: Invalid child commands do not fall back
- **WHEN** 已注册父命令下收到未知子命令
- **THEN** 调用返回参数错误和该组用法，不进入交互兜底

#### Scenario: Conflicting registration is atomic
- **WHEN** 新注册与现有 id、命令路径或别名冲突
- **THEN** 新注册被拒绝，原命令保持可用，帮助不出现半注册内容

### Requirement: Execution extensions preserve the checked invocation

框架 SHALL 提供参数规范化、执行前授权和执行包装扩展点；授权后执行的目标和参数必须与已检查调用一致。

#### Scenario: Normalization precedes authorization
- **WHEN** 规范化扩展修改了参数
- **THEN** 修改结果经声明校验后交给授权，执行使用相同结果，无效修改不能执行

#### Scenario: Authorization can abort execution
- **WHEN** 授权扩展拒绝执行
- **THEN** 命令执行端口不被调用，调用方收到明确的终止结果

#### Scenario: Execution wrappers preserve invocation
- **WHEN** 执行扩展在命令前后记录信息并委托执行
- **THEN** 扩展能观察执行前后结果，但不能替换已授权的目标和参数

### Requirement: The first group provides version and dynamic help

首个 CodeAgent 命令组 SHALL 提供可执行的版本与帮助命令，以实际注册过程验证框架接入，不在编排器中写死其处理逻辑。

#### Scenario: Version aliases produce a real result
- **WHEN** 通过任一已声明的版本别名调用版本命令
- **THEN** 得到宿主传入的产品名和版本，并成功退出

#### Scenario: Help aliases reflect registration
- **WHEN** 通过任一已声明的帮助别名请求帮助
- **THEN** 帮助展示相同的当前可用命令，不列出未实现的业务命令

### Requirement: Results support human and machine consumption

框架 SHALL 支持文本呈现和结构化 JSON 结果，命令失败和输出失败不得伪装为成功。

#### Scenario: JSON results retain structured data
- **WHEN** 调用方选择 JSON 输出且命令返回对象或数组
- **THEN** 结果保留对象或数组结构，不只封装终端文字，也不混入启动日志

#### Scenario: Invalid formats and options are errors
- **WHEN** 调用方使用未提供的输出格式、缺少选项值或未知选项
- **THEN** 返回参数错误，不执行目标命令。已选择有效 JSON 格式时，stdout 返回结构化错误。输出格式本身无效时，stderr 返回文本诊断

#### Scenario: Writer failures cannot report success
- **WHEN** 输出写入或刷新失败
- **THEN** 本次调用以失败结束，宿主仍执行已登记清理

### Requirement: The existing Core executable hosts the CLI framework

系统 SHALL 通过现有 `codeagent-core` 可执行程序运行版本和帮助命令。无参数调用、已有服务启动参数及运维子命令继续进入服务入口。

#### Scenario: The Core executable runs registered commands
- **WHEN** 在 `codeagent-core` 执行版本、帮助、JSON 调用或无效调用
- **THEN** bootstrap 在 CLI 运行时的根只挂载 `cordis_loader::LoaderPlugin`。`LoaderPlugin` 按清单加载三个直属 CLI 子插件。进程得到与框架契约一致的输出和退出结果，已有服务启动参数及运维子命令继续进入服务入口

#### Scenario: Development command forwards user arguments
- **WHEN** 开发者使用 cargo run dev 后直接携带版本、帮助或输出格式参数
- **THEN** 开发启动器调用现有开发脚本，由脚本将参数透传给 `codeagent-core`。CLI 框架收到 dev 之后的参数，结果与直接运行 `codeagent-core` 一致
