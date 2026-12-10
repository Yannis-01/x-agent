## 1. 上下文 LLM 接口与自动压缩修复

- [x] 1.1 Write tests for optimize：上限对齐（提示值与 token 预算）、超限重试一次、重试仍超限
- [x] 1.2 Implement optimize：长度提示与输出预算取 `min(分档上限, maxOutputChars)`，超限带严格约束重试一次，模块文档同步
- [x] 1.3 Write tests for suggestion：中文整句、中文单词白名单内外、混排、词数上限边界（24/25 字）、中文句末标点
- [x] 1.4 Implement suggestion：中日韩感知的词数、中文单词白名单、中文句末标点的多句判定
- [x] 1.5 Write tests for compact：在途守卫在 future 被丢弃时复位标记，会话已清理时不重建状态
- [x] 1.6 Implement compact：`InFlightCompaction` 守卫接入 `start_compaction`；摘要模型调用补开始、首块、结束日志
- [x] 1.7 Implement recap：轮次不足时记录诊断日志（轮次数、消息数）

## 2. 评审后的调整

- [x] 2.1 Write tests for optimize：改写调用关闭思考（调用时思考开关为关闭），默认时限保持 30000
- [x] 2.2 Implement optimize：改写调用在 `RequestOverrides` 作用域内关闭思考；撤回默认时限 120000，新增依赖 `model-providers-contracts`
- [x] 2.3 Write tests for recap：用户输入计入轮次（3 组对话可生成）、未回复的用户输入计入、2 组对话仍不足、重复与错误回复不计数、附件与边界不计数；recap 端点黑盒用例改为 2 组对话
- [x] 2.4 Implement recap：门控按「模型回复轮次 + 用户输入轮次」计数，阈值仍为 5；诊断日志改为 `recap_insufficient_turns`
- [x] 2.5 Write tests for compact：响应开始后的资源耗尽映射为引擎错误，且不触发提示词过长重发
- [x] 2.6 Implement compact：`stream_failure` 区分响应是否已经开始，摘要流被截断时直接结束

## 3. 真实模型复现后的补充

- [x] 3.1 复现并确认截断位置：独立实例 + 真实模型复现摘要流被截断；直接测量网关流式响应的字节数
- [x] 3.2 Write tests for compact：摘要失败而轨迹调用仍未返回时，压缩立即以摘要的错误结束
- [x] 3.3 Implement compact：pass 1 与 pass 2 改为 `select`，pass 1 失败即丢弃轨迹调用；补 `compact_llm_trace_finished` / `compact_llm_trace_abandoned` 日志
- [x] 3.4 Implement compact-auto：记录 `compact_auto_turn_waiting` / `compact_auto_turn_resumed`（token 数、等待时长、是否成功）
- [x] 3.5 Write tests for optimize：思考控制被以 `Validation` 拒绝时退到最低推理强度、再退到不控制；其他失败分类不重试
- [x] 3.6 Implement optimize：思考控制按「关闭 → 最低推理强度 → 不控制」逐级尝试（真实模型不支持关闭思考）
- [x] 3.7 Implement transcript：`encode_line` 的其余键与嵌套键显式排序，不随 `serde_json/preserve_order` 变化
