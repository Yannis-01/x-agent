//! MCP stdio 启动器的装配别名。
//!
//! 进程实现归 `local-subprocess-executor` 插件，MCP 适配归 `mcp` 插件；组合根
//! 只保留这个别名，让工具装配继续用原来的名字取得启动器。
pub(crate) use codeagent_plugin_mcp::StreamingStdioLauncher as LocalStdioLauncher;
