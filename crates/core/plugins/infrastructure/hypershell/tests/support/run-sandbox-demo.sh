#!/usr/bin/env bash
# hypershell 工具沙箱端到端手工验证（可移植版）。
#
# 用法：
#   HYPERSHELL_BIN=/path/to/hypershell \
#     bash crates/core/plugins/infrastructure/hypershell/tests/support/run-sandbox-demo.sh
# 启动后依次输入 apiBaseUrl、apiKey、mainModel。模型预检通过后启动 CodeAgent。
# 可选环境变量：
#   PORT          演示服务器端口，默认由系统分配
#
# 前置条件：
#   1. hypershell release 二进制（本仓外独立工程构建，proto=3）
#   2. 可用的 OpenAI Chat Completions 兼容模型接入
#   3. 本仓已 cargo build -p codeagent-core --bin codeagent（target/debug/codeagent）
#
# 判据：工具进程输出的 mnt ns 与宿主不同 => Bash 工具调用走了沙箱。
# 运行产物全部写入 gitignored 的 tmp/hypershell-demo/，可反复执行。
set -euo pipefail
umask 077

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$SCRIPT_DIR/../../../.." && pwd)
BIN=$REPO/target/debug/codeagent
HOST=127.0.0.1
PORT=${PORT:-0}
H_JSON='Content-Type: application/json'
PROMPT='请用 bash 工具运行命令 readlink /proc/self/ns/mnt ，把输出原样告诉我，不要加任何解释。'

log()  { printf '\e[1m== %s\e[0m\n' "$*"; }

# ---- 0. 前置检查、交互配置与模型预检 ----
[ -x "$BIN" ] || { echo "错误: 缺少 $BIN，请先 cargo build -p codeagent-core --bin codeagent"; exit 1; }
HYPERSHELL_BIN=${HYPERSHELL_BIN:?错误: 请设置 HYPERSHELL_BIN=/path/to/hypershell}
[ -x "$HYPERSHELL_BIN" ] || { echo "错误: HYPERSHELL_BIN 不可执行: $HYPERSHELL_BIN"; exit 1; }
HYPERSHELL_BIN=$(readlink -f -- "$HYPERSHELL_BIN")

printf 'apiBaseUrl: ' >&2
read -r API_BASE_URL
printf 'apiKey: ' >&2
IFS= read -rs API_KEY
printf '\nmainModel: ' >&2
read -r MODEL_ID
[ -n "$API_KEY" ] && [ -n "$MODEL_ID" ] || { echo "错误: apiKey 和 mainModel 均必填" >&2; exit 1; }

log "正在预检模型 $MODEL_ID"
API_BASE_URL=$(GLM_API_KEY="$API_KEY" python3 - "$API_BASE_URL" "$MODEL_ID" <<'PYEOF'
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


base_url = sys.argv[1].rstrip("/")
try:
    url = urllib.parse.urlsplit(base_url)
    if (url.scheme != "https" or not url.hostname or url.port == 0
            or url.username is not None or "?" in base_url or "#" in base_url):
        raise ValueError
except ValueError:
    sys.exit("错误: apiBaseUrl 必须是 HTTPS 基础地址，不含凭据、查询参数或片段")

body = {
    "model": sys.argv[2],
    "messages": [{"role": "user", "content": "Reply with OK."}],
    "stream": False,
}
request = urllib.request.Request(
    base_url + "/chat/completions",
    data=json.dumps(body).encode("utf-8"),
    headers={"Content-Type": "application/json", "Authorization": "Bearer " + os.environ["GLM_API_KEY"]},
    method="POST",
)
try:
    with urllib.request.build_opener(NoRedirect()).open(request, timeout=60) as reply:
        response = json.load(reply)
except urllib.error.HTTPError as error:
    sys.exit(f"模型预检失败（HTTP {error.code}）。请检查 apiBaseUrl、apiKey 和 mainModel。")
except (OSError, ValueError):
    sys.exit("模型预检失败。请检查网关连接及响应格式。")

try:
    message = response["choices"][0]["message"]
    if response.get("error") or message.get("role") != "assistant" or not message["content"].strip():
        raise ValueError
except (AttributeError, IndexError, KeyError, TypeError, ValueError):
    sys.exit("模型预检未收到有效的助手回复。请检查 mainModel 和 Chat Completions 端点。")
print(base_url)
PYEOF
)
log "模型预检通过，准备启动 CodeAgent"

# ---- 1. 运行目录与配置（每次生成，机器无关） ----
mkdir -p "$REPO/tmp/hypershell-demo"
RUN=$(mktemp -d "$REPO/tmp/hypershell-demo/linux-XXXXXXXX")
mkdir -p "$RUN/work" "$RUN/data" "$RUN/config"
log "运行产物目录 $RUN"
python3 - "$RUN" "$API_BASE_URL" "$MODEL_ID" "$HYPERSHELL_BIN" <<'PYEOF'
import json
from pathlib import Path
import sys

run = Path(sys.argv[1])
with (run / "config/settings.json").open("w", encoding="utf-8") as config:
    json.dump({"enterprise": {"providers": {"lab": {
        "protocol": "openai-chat",
        "apiBaseUrl": sys.argv[2],
        "apiKeyEnv": "GLM_API_KEY",
        "mainModel": sys.argv[3],
    }}}}, config, indent=2)
(run / "sandbox-profile.yaml").write_text(f"""sandbox:
  tool_isolation: required
  binary: {json.dumps(sys.argv[4], ensure_ascii=False)}
  max_in_flight: 64
  poll_timeout_ms: 200
  shutdown_grace_seconds: 10
""", encoding="utf-8")
PYEOF

# ---- 2. 启动和清理本次服务 ----
SERVER_PID= SERVER_START= DAEMON_PID= DAEMON_START= BASE_URL=
TOKEN=$(python3 -c 'import secrets; print(secrets.token_hex(24))')
H_AUTH="Authorization: Bearer $TOKEN"

process_start() {
  local stat
  local -a fields
  IFS= read -r stat 2>/dev/null < "/proc/$1/stat" || return 1
  read -ra fields <<< "${stat##*) }"
  # stat 的第 22 列是启动时间。剥离 PID 和括号包住的进程名后，下标为 19。
  [[ ${fields[0]:-Z} != Z && -n ${fields[19]:-} ]] || return 1
  [[ -z ${2:-} || ${fields[1]} == "$2" ]] || return 1
  printf '%s\n' "${fields[19]}"
}

same_process() {
  [[ -n $2 && "$(process_start "$1")" == "$2" ]]
}

remember_daemon() {
  local pid start
  [[ -z $DAEMON_PID ]] && same_process "$SERVER_PID" "$SERVER_START" || return 0
  while read -r pid; do
    start=$(process_start "$pid" "$SERVER_PID") || continue
    if [[ "$(readlink -f "/proc/$pid/exe")" == "$HYPERSHELL_BIN" ]] &&
        same_process "$SERVER_PID" "$SERVER_START" && same_process "$pid" "$start"; then
      DAEMON_PID=$pid DAEMON_START=$start
      return 0
    fi
  done < <(ps -o pid= --ppid "$SERVER_PID")
}

wait_for_exit() {
  local deadline=$((SECONDS + $3))
  while same_process "$1" "$2" && (( SECONDS < deadline )); do sleep 0.2; done
  ! same_process "$1" "$2"
}

stop_process() {
  same_process "$1" "$2" || return 0
  kill -TERM "$1" 2>/dev/null || true
  wait_for_exit "$1" "$2" 5 && return 0
  if same_process "$1" "$2"; then kill -KILL "$1" 2>/dev/null || true; fi
  wait_for_exit "$1" "$2" 3
}

cleanup() {
  local result=$?
  trap - EXIT
  trap '' INT TERM
  if [[ -n $SERVER_PID ]]; then
    remember_daemon
    if [[ -n $BASE_URL ]] && same_process "$SERVER_PID" "$SERVER_START"; then
      if curl --noproxy '*' -fs -m 5 -X POST "$BASE_URL/api/v1/server/shutdown" -H "$H_AUTH" >/dev/null; then
        wait_for_exit "$SERVER_PID" "$SERVER_START" 15 || true
      fi
    fi
    if ! stop_process "$SERVER_PID" "$SERVER_START"; then
      log "本次 CodeAgent（PID $SERVER_PID）未退出" >&2
      result=1
    else
      wait "$SERVER_PID" 2>/dev/null || true
    fi
    if [[ -n $DAEMON_PID ]] && ! wait_for_exit "$DAEMON_PID" "$DAEMON_START" 3; then
      if ! stop_process "$DAEMON_PID" "$DAEMON_START"; then
        log "本次 Hypershell（PID $DAEMON_PID）未退出" >&2
        result=1
      fi
    fi
    if (( result == 0 )); then log "本次演示的 CodeAgent 和 Hypershell 已退出"; fi
  fi
  exit "$result"
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd "$RUN/work"
CODEAGENT3_CONFIG_DIR="$RUN/config" GLM_API_KEY="$API_KEY" \
  "$BIN" serve \
  --config-dir "$RUN/data" --settings "$RUN/sandbox-profile.yaml" \
  --host "$HOST" --port "$PORT" --token "$TOKEN" >"$RUN/server.stdout.log" 2>"$RUN/server.stderr.log" &
SERVER_PID=$!
SERVER_START=$(process_start "$SERVER_PID") || true
unset API_KEY

BASE_URL=$(python3 - "$RUN/server.stdout.log" "$SERVER_PID" "$TOKEN" <<'PYEOF'
import json
import os
import re
import sys
import time

log_path, pid_text, token = sys.argv[1:]
pid = int(pid_text)
deadline = time.monotonic() + 30
with open(log_path, encoding="utf-8", errors="replace") as log:
    while time.monotonic() < deadline:
        position = log.tell()
        line = log.readline()
        if not line.endswith("\n"):
            log.seek(position)
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                sys.exit("本次 CodeAgent 在就绪前已退出")
            time.sleep(0.2)
            continue
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if (record.get("type") == "codeagent.server.ready" and record.get("pid") == pid
                and record.get("auth", {}).get("token") == token):
            base = record.get("base_url", "")
            if re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}", base):
                print(base)
                sys.exit(0)
            sys.exit("CodeAgent 返回了意外的服务地址")
sys.exit("等待本次 CodeAgent 启动超时")
PYEOF
) || { echo "服务器启动失败，日志见 $RUN/server.stderr.log" >&2; exit 1; }
B="$BASE_URL/api/v2"
curl --noproxy '*' -fs -m 5 "$B/global/health" -H "$H_AUTH" >/dev/null
remember_daemon
if [[ -z $DAEMON_PID ]]; then
  echo "错误: 未找到本次 CodeAgent 启动的 Hypershell 进程" >&2
  exit 1
fi
log "CodeAgent 就绪 $BASE_URL（PID $SERVER_PID），Hypershell PID $DAEMON_PID"

HOST_MNT=$(readlink /proc/self/ns/mnt)
log "宿主挂载命名空间（对照组）: $HOST_MNT"

# ---- 3. 建会话 + 发提示词 ----
SID=$(curl -sf -m 10 -X POST $B/session -H "$H_AUTH" -H "$H_JSON" -d '{}' | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])')
log "会话: $SID"
curl -sf -m 15 -X POST $B/session/$SID/prompt_async -H "$H_AUTH" -H "$H_JSON" \
  -d "{\"parts\":[{\"type\":\"text\",\"text\":\"$PROMPT\"}]}" >/dev/null
log "提示词已提交，等待 agent（模型推理 + 工具调用）…"

# ---- 4. 轮询：权限请求自动批准 once，直到会话空闲 ----
DEADLINE=$((SECONDS+240)); APPROVED=0
STATE=""
while [ $SECONDS -lt $DEADLINE ]; do
  STATE=$(curl -sf -m 5 $B/session/status -H "$H_AUTH" | python3 -c "import json,sys;print(json.load(sys.stdin).get('$SID',{}).get('type',''))" 2>/dev/null || echo "?")
  PENDING=$(curl -sf -m 5 $B/permission -H "$H_AUTH" | python3 -c '
import json,sys
for r in json.load(sys.stdin):
    if r.get("status")=="pending": print(r["id"])' 2>/dev/null || true)
  for RID in $PENDING; do
    curl -sf -m 5 $B/permission -H "$H_AUTH" | python3 -c "
import json,sys
for r in json.load(sys.stdin):
    if r['id']=='$RID':
        m=r.get('metadata',{})
        print('   权限门: Bash  command=%s  dangerouslyDisableSandbox=%s' % (m.get('command'), m.get('dangerouslyDisableSandbox')))"
    curl -sf -m 5 -X POST $B/permission/$RID/reply -H "$H_AUTH" -H "$H_JSON" -d '{"reply":"once"}' >/dev/null
    APPROVED=$((APPROVED+1))
  done
  if [ "$STATE" = "idle" ] && [ -z "$PENDING" ]; then break; fi
  sleep 2
done
if [ "$STATE" != "idle" ]; then echo "超时: 会话状态=$STATE，未完成"; exit 1; fi
log "会话完成（自动批准 $APPROVED 次权限请求）"

# ---- 5. 从会话记录抽取工具输出与最终回复 ----
SESS_FILE=$(find "$RUN/data/.cac/projects" -name "$SID.jsonl" -print -quit 2>/dev/null)
log "会话记录: $SESS_FILE"
python3 - "$SESS_FILE" <<'PYEOF'
import json, sys
texts = []
for line in open(sys.argv[1]):
    try: d = json.loads(line)
    except Exception: continue
    stack = [d]
    while stack:
        x = stack.pop()
        if isinstance(x, dict):
            stack += list(x.values())
        elif isinstance(x, list):
            stack += x
        elif isinstance(x, str):
            texts.append(x)
mnt = [t for t in texts if 'mnt:[' in t]
print("   工具输出（含 mnt ns）:")
for t in mnt: print("   " + t.strip())
final = [t for t in texts if t.strip() and len(t) > 5]
print("   最后的模型回复片段:")
for t in final[-3:]: print("   " + t.strip()[:200])
PYEOF

# ---- 6. 判定 ----
log "对照: 工具输出的 mnt:[xxxxx] 若 ≠ $HOST_MNT，即证明 Bash 工具调用走了 hypershell 沙箱"
