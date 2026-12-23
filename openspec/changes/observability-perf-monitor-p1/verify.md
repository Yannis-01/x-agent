# /perf 接口手工验证手册

对着跑在 `http://127.0.0.1:8767`、token 为 `my-token` 的服务逐条调用。
预期值全部来自旧系统接口文档（仓库根 `old_perf.md`，出处以 § 标注），已核对本实现逐条一致。

> PowerShell 提示：请用 `curl.exe`（避开 `curl` 的 Invoke-WebRequest 别名）。
> 命令中的 `\` 续行在 PowerShell 里写成一行或用反引号；本文命令均为单行。

---

## 一、基础三件套

### 1. 状态快照 `GET /api/v2/perf/status`

```sh
curl.exe -s -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v2/perf/status
```

**预期**（旧 §3.1，六字段 `.strict()` 结构）：

```json
{
  "enabled": false,               // 未调 enable 前为 false
  "sampleIntervalMs": 1000.0,     // 旧默认 1000
  "logPath": "C:\\Users\\<你>\\.cac\\logs\\perf\\<pid>.jsonl",  // 旧 logDir=<cac>/logs（2026-12-22 旧 server 实测对齐）
  "logSizeBytes": 0.0,            // 文件不存在/不可 stat = 0（旧 §3.1）
  "bufferedEvents": 0.0,          // 环形缓冲当前事件数
  "recentSample": null            // 还没有 sample 时为 null
}
```

### 2. 开启监控 `POST /api/v2/perf/enable`

```sh
curl.exe -s -X POST -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v2/perf/enable
```

**预期**（旧 §3.2，响应字面量固定）：

```json
{"enabled": true, "message": "Perf monitor enabled."}
```

HTTP 200。行为：立即采样一次（首条 `cpuPct=0`，无基准不算）再按 1 秒周期采样。幂等：连续调两次都返回同一字面量、不报错（旧 §9 不变量 1）。

### 3. 关闭监控 `POST /api/v2/perf/disable`

```sh
curl.exe -s -X POST -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v2/perf/disable
```

**预期**（旧 §3.3）：

```json
{"enabled": false, "message": "Perf monitor disabled."}
```

HTTP 200。行为：**不清环形缓冲**（旧 §9 不变量 3——disable 后 timeline 仍可查历史），CPU 基准随任务重置（下次 enable 首条 `cpuPct` 仍为 0，旧 §9 不变量 4）。幂等同上。

---

## 二、查询两件套

### 4. 时间线 `GET /api/v2/perf/timeline`

先 enable 等 2~3 秒再查：

```sh
curl.exe -s -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v2/perf/timeline
```

**预期**（旧 §3.4）：

```json
{
  "events": [
    {
      "ts": 1797927872080.0,       // 毫秒时间戳
      "pid": 9896.0,               // 服务进程 pid
      "module": "process",         // sample 固定为 process（旧 §2）
      "type": "sample",
      "rss": 139857920.0,          // 实测 RSS（字节）
      "heapUsed": 0.0,             // 见文末「已声明偏差」
      "heapTotal": 0.0,
      "external": 0.0,
      "arrayBuffers": 0.0,
      "cpuPct": 0.0                // 空闲进程取整后为 0；首条恒为 0
    }
  ],
  "total": 3.0                     // 窗口内事件总数（截断前计数）
}
```

带参数的三个变体（旧 §3.4 query 契约）：

```sh
# 窗口过滤：正则 ^(\d+)([smh])$，如 10m/30s/1h
curl.exe -s -H "Authorization: Bearer my-token" "http://127.0.0.1:8767/api/v2/perf/timeline?last=1s"

# 条数上限：缺省 50、上限 200，取窗口内「最后」N 条
curl.exe -s -H "Authorization: Bearer my-token" "http://127.0.0.1:8767/api/v2/perf/timeline?limit=2"
```

`limit=2` 预期：`events` 恰 2 条且是时间最新的两条（正序排列），`total` 仍是窗口内总数。

### 5. 热点聚合 `GET /api/v2/perf/hotspots`

```sh
curl.exe -s -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v2/perf/hotspots
```

**预期**（旧 §3.5）：

```json
{"hotspots": [], "totalSpans": 0.0}
```

空为正确行为：热点只聚合 `type=span` 事件，本实现是独立进程监控、不埋业务路径，无 span 生产者（响应形状与字段结构不变）。若有 span，形状为：

```json
{"hotspots": [{"module": "fs", "name": "readFile", "count": 15.0, "totalMs": 680.0, "maxMs": 95.0}], "totalSpans": 18.0}
```

`limit` 缺省 20、上限 50，按 `totalMs` 降序（旧 §3.5）。

---

## 三、鉴权与错误模型（旧 §4/§5）

### 6. 无 token

```sh
curl.exe -s -w "\nHTTP %{http_code}\n" http://127.0.0.1:8767/api/v2/perf/status
```

**预期**：HTTP **401**，统一错误信封（旧 §5.1）：

```json
{"error": {"code": "unauthorized", "error_code": "auth.invalid_request", "message": "Missing authentication token"}}
```

### 7. limit 非正整数

```sh
curl.exe -s -w "\nHTTP %{http_code}\n" -H "Authorization: Bearer my-token" "http://127.0.0.1:8767/api/v2/perf/timeline?limit=0"
```

**预期**：HTTP **400**，`error_code` 为 `config.invalid_request`（旧 §5.2）：

```json
{"error": {"code": "invalid_request", "error_code": "config.invalid_request", "message": "Validation failed: query field \"limit\" — 0 (expected: a positive integer)"}}
```

`limit=-1`、`limit=abc` 同为 400（旧 §5.3 zod 拒绝）。

### 8. 未知 query 字段（strict 校验）

```sh
curl.exe -s -o NUL -w "HTTP %{http_code}\n" -H "Authorization: Bearer my-token" "http://127.0.0.1:8767/api/v2/perf/timeline?foo=bar"
```

**预期**：HTTP **400**（旧 §5.3：未知字段被 `.strict()` 拒绝）。PowerShell 下 `-o NUL` 写作 `-o $null` 或直接看响应体。

### 9. v1 前缀不存在

```sh
curl.exe -s -o NUL -w "HTTP %{http_code}\n" -H "Authorization: Bearer my-token" http://127.0.0.1:8767/api/v1/perf/status
```

**预期**：HTTP **404**（旧 §1.3：V1 空挂载，有效路由仅在 `/api/v2`）。

---

## 四、降级语义（旧 §6：失败不报错）

### 10. 无效时间窗口

```sh
curl.exe -s -w "\nHTTP %{http_code}\n" -H "Authorization: Bearer my-token" "http://127.0.0.1:8767/api/v2/perf/timeline?last=abc"
```

**预期**：HTTP **200**，`last` 不匹配正则时**不过滤返回全部**（不报错）。注意默认 limit 50 生效：`total` 是全部条数、`events` 最多 50 条。

---

## 五、持久化与进程证据

### 11. JSONL 落盘（enable 后执行）

```sh
type C:\Users\<你>\.cac\logs\perf\<pid>.jsonl    # PowerShell 用 Get-Content
```

**预期**：文件存在（父目录自动创建），每行一个 JSON 事件，与 timeline 返回的事件同构。`status` 的 `logSizeBytes` 等于该文件字节数。写盘失败（如目录删掉）不影响接口与缓冲，只降级（旧 §6）。

### 12. 环境变量启动形态（可选，需重启服务验证）

```powershell
$env:CODEAGENT_PERF_MONITOR = 'true'
./target/debug/codeagent.exe serve --host 127.0.0.1 --port 8767 --token my-token
```

**预期**（变更设计 D10，对齐旧调用链）：`status.enabled=true`、埋点门开，但**不自动采样**——`recentSample=null`，直到调 `POST /perf/enable` 才出现 sample 事件。

---

## 已声明偏差（预期内，勿当 bug 报）

1. `heapUsed/heapTotal/external/arrayBuffers` 恒为 `0.0`：旧系统是 Node V8 堆真实值，Rust 无此语义；字段保留保结构（旧 schema `.strict()` 消费方不炸）。
2. `eventLoopLagMs` 键省略：旧系统本就未采集。
3. 403 的 `error_code` 措辞与旧 `auth.scope_insufficient` 不同：鉴权按宿主方法级（GET=读、POST=写）映射，token 无写作用域时 enable/disable 被拒；普通 root token（如 `my-token`）不受影响。
4. hotspots 无 span 数据：独立进程监控不埋业务路径，接口形状不变。
