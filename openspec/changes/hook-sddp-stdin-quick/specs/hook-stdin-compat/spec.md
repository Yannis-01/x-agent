# Spec: hook-stdin-compat

## Purpose

声明式 Hook 执行命令时的 stdin 补齐外部插件依赖的会话事实与工具运行时事实，使 sddp 一类
外部插件能据 stdin 完成遥测、快照、门控与子代理修复回写。

## ADDED Requirements

### Requirement: Base stdin carries transcript path

基础 stdin 注入处 SHALL 在会话存在文件形态转录时写入 `transcript_path`，值为会话转录 JSONL
的绝对路径；会话无文件形态转录或查询不到路径时 SHALL 省略该字段。

#### Scenario: Session hook carries transcript path
- **WHEN** 一个会话事件 Hook 执行，且该会话有转录文件
- **THEN** stdin 含 `transcript_path`，值为绝对路径

#### Scenario: Missing transcript path is omitted
- **WHEN** 会话没有文件形态转录
- **THEN** stdin 不出现 `transcript_path`
