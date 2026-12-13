## 1. analyze_context 明细收集 hook

- [x] 1.1 Write tests：`ContextAnalyzeEvent` 事件名；插件内 waterfall 回填到达 `analyze_context` 结果、`/context` HTTP 投影、无订阅方时明细为空
- [x] 1.2 Implement：契约新增 `ContextAnalyzeEvent` / `ContextAnalyzePayload` 并导出；`analyze_context` 派发 hook 并合并回填的明细
- [x] 1.3 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警
