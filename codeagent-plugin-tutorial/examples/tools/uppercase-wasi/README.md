# 典型插件：签名 WASI `uppercase` 文本工具

这个插件实现 CodeAgent 服务端已支持的只读 `uppercase` 能力，而不是给本地 `ToolCatalog` 补一项。它有独立来宾制品、WIT 导出、版本化调用协议、Manifest 和签名包。宿主示例实际执行验签、能力匹配、WASI 装载和调用，不需要模型、服务端或生产密钥。

## 1. 构建并调用

在 CodeAgentCore 根目录运行：

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --manifest-path codeagent-plugin-tutorial/examples/tools/uppercase-wasi/guest/Cargo.toml --target wasm32-unknown-unknown --release --target-dir target/tutorial-wasi
cargo run --locked -p codeagent-plugin-tutorial --features wasi-example --example uppercase-wasi -- target/tutorial-wasi/wasm32-unknown-unknown/release/tutorial_uppercase_wasi.wasm
```

最后一条应输出 `HELLO, 世界! STRASSE`。可在制品路径后追加一条自定义文本。命令同时断言不匹配的能力和无效 UTF-8 不能成功。构建目标刻意选 `wasm32-unknown-unknown`：来宾只做纯计算；宿主示例用 WIT 元数据将核心模块封装为组件，不引入 WASI 适配器或额外系统接口。

## 2. 从一次调用理解插件的组成

```text
文本 "Straße"
  → InvokeRequest { request_id, capability: "uppercase", input: UTF-8 }
  → WIT: codeagent-invoke-v1(list<u8>) -> list<u8>
  → guest: 校验能力和 UTF-8，执行 Unicode 大写转换
  → InvokeResponse { 同一 request_id, status: "completed", output: "STRASSE", side_effect_state: "None" }
```

- [`guest/src/lib.rs`](guest/src/lib.rs)：独立插件的入口和业务实现。Prost 类型只声明该能力使用的字段，字段号与仓库协议一致；宿主验证程序使用仓库生成的完整消息做往返。新增能力时不要自行重定义字段号。
- [`guest/wit/world.wit`](guest/wit/world.wit)：导出宿主要求的组件函数。字节只是承载层，不能把原始文本直接当 `InvokeRequest`。
- [`manifest.yaml.in`](manifest.yaml.in)：声明 `tool / uppercase / 1`、`codeagent.v1.worker` 协议、资源上限和零额外权限；宿主示例根据平台和制品补齐占位值。
- [`main.rs`](main.rs)：组装组件，生成校验摘要，使用固定公开测试种子签名，通过真实 `TrustedKeyRing` 验包，再以 `EmptyEnvironment` 装载并调用。

## 3. 从本地验证走向部署

示例用的测试密钥只在当前进程创建的信任环中生效，ZIP 也仅保存在内存中；不要把测试公钥加入生产信任。需要发布时，用下列命令导出未签名草稿，再用正式密钥签名。示例会创建一个新目录，拒绝覆盖现有草稿。

```sh
cargo run --locked -p codeagent-plugin-tutorial --features wasi-example --example uppercase-wasi -- target/tutorial-wasi/wasm32-unknown-unknown/release/tutorial_uppercase_wasi.wasm --draft target/uppercase-draft YOUR_KEY_ID
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- prepare target/uppercase-draft target/uppercase.signing-message
```

将 `YOUR_KEY_ID` 替换为正式发布者密钥 ID。`prepare` 产出待签字节，不会签名；后续用正式签名执行 `assemble` 与 `verify`。签名安装后为目标服务设置 `uppercase=tutorial.uppercase@1.0.0` 的选路绑定。服务端还会检查策略、路由与健康状态。本示例验证的是宿主调用边界，不等同于生产安装或模型 Turn 验收。
