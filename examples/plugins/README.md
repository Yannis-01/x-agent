# CodeAgent 插件示例

示例按学习主题分模块，而不是按运行时分目录：同一种能力的不同实现放在一起，方便对照。

```text
examples/plugins/
├── http/                    # 自定义 HTTP 路由与 SDK 错误
│   └── custom-route/
├── lifecycle/               # Cordis 生命周期：Service 与事件监听
│   ├── hello/               # 发布、查找和撤回 Service
│   ├── events/              # 注册、发送和撤回事件监听
│   └── namespace-skeleton/  # 六层位置、绑定调用、取消和任务收束
└── tools/                   # 工具开发：进程内注册与第三方能力对照
    ├── greet-tool/          # 进程内目录插件，独立 workspace 成员
    └── uppercase-wasi/      # 签名 WASI 工具与宿主验证
        └── guest/           # 独立来宾 crate 和 WIT 接口
```

- [自定义 HTTP 接口](http/custom-route/README.md)：注册版本化路径、返回标准 SDK 错误、验证卸载后路由撤销。
- [生命周期模块](lifecycle/README.md)：从注册到卸载，了解服务和监听器如何随插件代次撤回。
- [工具模块](tools/README.md)：对照本地工具注册与第三方签名工具，选择适合你的开发路线。

命令均从仓库根目录运行，无需启动生产服务端或配置模型。

完整教程见[插件开发教程](../../docs/plugin-development/index.md)。示例的 Cargo package 名保持兼容，命令统一从仓库根目录执行。
