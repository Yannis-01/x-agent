# context-tool-result-backfill-quick

在 `pre/context` 之后、请求构造之前，倒序识别未配对的工具调用并在内存中回填`tool result lost`的错误结果；仍在执行的调用从请求里移除，不误报丢失。
