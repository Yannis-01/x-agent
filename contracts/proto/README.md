# CodeAgent V1 Protobuf

| 命名空间 | 内容 |
|---|---|
| `codeagent.v1.common` | 持久事件、实时信号及其互斥 Envelope |
| `codeagent.v1.plugin` | 插件及能力的公开发现描述 |
| `codeagent.v1.worker` | Worker 的 8 个 gRPC 方法与消息定义 |
| `codeagent.v1.client` | Session、Turn、审批命令及事件续订 |

Worker 消息字段编号与[Worker v1 兼容性基线](tests/fixtures/worker_v1_baseline.proto) 一致。新增请求关联字段、主体与工作区上下文、停止 deadline 和 force 使用新编号并保留字段缺失语义。二进制 nonce 和调用载荷使用 `bytes`。InvokeStream 是服务端流，分片序号仅在当前调用内使用。

候选 Worker 的 `MigrateState` 使用新增可选字段传输原始 JSON 字节和固定的签名包、Schema 摘要。宿主拒绝缺少这些字段的迁移回执，既有字段编号保持兼容。

`agent-worker-protocol` 通过 `prost` 和 `tonic` 生成消息及 Worker 客户端和服务端。构建以 `Cargo.lock` 固定依赖版本，并使用随依赖分发的 `protoc`。发布描述符为 `codeagent/v1/descriptor.pb`，SHA-256 摘要见同目录 `descriptor.sha256`。Worker Host 负责本机 IPC、独立进程的生命周期和每条连接的一次性 nonce 校验。

在工作区根目录执行：

```powershell
cargo test -p agent-worker-protocol --locked --offline
python -B -m unittest discover -s contracts/proto/tests
```

Rust 测试涵盖固定字段的 wire 字节、可选字段、描述符一致性及内存 gRPC 握手和流式调用。Python 测试检查结构兼容性，找到支持 proto3 optional 的 `protoc` 时还会编译 schema 并验证 nonce 的 wire 字节。

更新 schema 后，在本目录使用与 `Cargo.lock` 中 `protoc-bin-vendored` 对应的 `protoc` 重新生成描述符：

```powershell
protoc -I. --include_imports --descriptor_set_out=codeagent/v1/descriptor.pb codeagent/v1/client/commands.proto codeagent/v1/common/events.proto codeagent/v1/plugin/descriptor.proto codeagent/v1/worker/worker.proto
$descriptorHash = (Get-FileHash -Algorithm SHA256 codeagent/v1/descriptor.pb).Hash.ToLowerInvariant()
Set-Content -Encoding ascii codeagent/v1/descriptor.sha256 "$descriptorHash  descriptor.pb"
```

## 来源

协议源文件的唯一来源是契约仓 [CodeAgentContracts](https://atomgit.com/rit-cac/CodeAgentContracts) 的 `contracts/proto/`。`external-wire` 在构建时通过 `core-proto` crate 取得这些文件并编译，本目录的副本只服务于发行脚本和契约测试；`external-wire` 的 `proto_sources` 测试保证副本与契约仓一致。
