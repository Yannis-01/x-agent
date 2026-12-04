## ADDED Requirements

### Requirement: Only commands backed by a module service are registered

CLI 框架中的命令 SHALL 对应支持的命令清单，并且只适配其他模块已经发布的服务接口。

#### Scenario: Unsupported commands are absent

- WHEN 用户查看帮助或运行不在支持清单里的命令
- THEN 帮助中不出现该命令，运行它时报告未知命令

#### Scenario: A plugin package is verified through the plugin manager

- WHEN 用户运行 plugin validate 并给出一个已签名插件包的路径，或使用 plugins 这一拼写
- THEN 命令把包交给插件管理服务校验，通过时显示插件的标识、版本、运行时和发布者，退出码为 0

#### Scenario: Verification failures are reported

- WHEN 包路径不存在，或包没有通过校验
- THEN 原因写到 stderr，退出码为 2

#### Scenario: A package path is required

- WHEN 用户运行 plugin validate 而没有给出包路径
- THEN 命令以参数错误结束，退出码为 1

#### Scenario: One prompt runs and prints its reply

- WHEN 用户运行 -p 或 --print 并给出提示词
- THEN 命令提交一条提示词，等待运行结束，把模型回复写到标准输出并退出；正常结束时退出码为 0

#### Scenario: A run without a reply fails

- WHEN 运行结束但没有产生回复
- THEN 原因写到 stderr，退出码为 2

#### Scenario: A prompt is required

- WHEN 用户运行 -p 或 --print 而没有给出提示词
- THEN 命令以参数错误结束，退出码为 1

#### Scenario: Prompt options reach the runtime

- WHEN 用户在 -p 或 --print 上给出 --model、--system-prompt、--system-prompt-file、--tools、--allowed-tools、--disallowed-tools 或 --replay-user-messages
- THEN 命令把这些选项原样放进提交请求；给出 --replay-user-messages 时先打印提示词再打印回复

#### Scenario: Conflicting prompt options are rejected

- WHEN --model 不是 <provider>/<model> 的形式，或同时给出 --system-prompt 与 --system-prompt-file，或同时给出 --tools 与 --allowed-tools
- THEN 命令以参数错误结束，退出码为 1，不提交对话
