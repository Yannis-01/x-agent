# 附录 · 开发第三方插件

**典型插件的最小闭环：**实现服务端已有的 `uppercase` 工具能力，编译独立来宾，将其封装为组件，签名并交给真实 Wasm 宿主执行。组件导出 `codeagent-invoke-v1(list<u8>) -> list<u8>`，用 `InvokeRequest` / `InvokeResponse` 承载 UTF-8 文本。成功回执必须保留 `request_id`、返回 `completed`、声明 `side_effect_state: None`；Manifest 则绑定 `tool / uppercase / 1` 和 `codeagent.v1.worker`。下面的命令从仓库根目录执行：

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --manifest-path codeagent-plugin-tutorial/examples/tools/uppercase-wasi/guest/Cargo.toml --target wasm32-unknown-unknown --release --target-dir target/tutorial-wasi
cargo run --locked -p codeagent-plugin-tutorial --features wasi-example --example uppercase-wasi -- target/tutorial-wasi/wasm32-unknown-unknown/release/tutorial_uppercase_wasi.wasm
```

预期输出 `HELLO, 世界! STRASSE`。这验证的是组件宿主调用，不是模型 Turn 或服务端安装。

**Worker 路线：**先从 [`contracts/proto/codeagent/v1/worker/`](../../contracts/proto/codeagent/v1/worker) 读取 RPC 定义；Rust 类型见 [`agent-worker-protocol`](../../crates/compatibility/external-wire/src/lib.rs)。挑一种宿主已支持的能力，按契约实现相应调用和生命周期 RPC；不要只验证业务函数。用[服务端启动测试](../../crates/core/runtime/bootstrap/tests/worker_startup.rs)及其子套件对照启动、健康检查、调用、取消和退出。核对目标平台的隔离与资源约束。

**Wasm 路线：**先核对所选能力对应的宿主 ABI。若学习 `bytes_v1`，可以从 [echo WAT 及宿主测试](../../crates/core/plugins/infrastructure/sandbox-isolation/_merge/wasm-host/tests/bytes_v1.rs) 读起，理解线性内存、导出签名和输入输出边界；这不是任意 WASI CLI 的兼容承诺。再用[已验证包测试](../../crates/core/plugins/infrastructure/sandbox-isolation/_merge/wasm-host/tests/verified_package.rs)核对包与宿主的装载关系。

)。

## 本地验证：先跑宿主，再换成自己的制品

在仓库根目录执行：

```sh
cargo test --locked -p agent-wasm-host --test bytes_v1 --test verified_package
cargo test --locked -p agent-server --test worker_startup
```

第一组用已有 Wasm 夹具分别验证字节调用与验证包的装载。第二组用已有 Worker 夹具验证启动接线，部分用例由平台条件选择。若看不到对应平台的测试，不代表目标平台已验证。

对自己的 Worker，先选宿主已有路由的一种能力，确认协议版本与目标平台，实现初始化、健康和该能力的请求／响应；分别测试正常输入、无效输入、取消和子进程退出。对自己的 `bytes_v1` 模块，先实现 `memory`、`codeagent-alloc-v1`、`codeagent-invoke-v1`，用字节回显检查空输入和非 UTF-8 输入；再用宿主测试覆盖错误导出和超限。ABI 测试通过只证明能调用该模块，不证明某个业务路由接受它。部署还需有效清单、签名、宿主信任和路由配置。
