#!/usr/bin/env bash
set -euo pipefail

# 代码仓动态构建脚本（随 PR / 分支动态修改生效）
# Jenkins 门禁外壳会自动完成：PR 检视上锁 -> 拉取目标分支并合并 PR -> 执行本脚本 -> 归档产物 -> 回写 GitCode

export PATH="$HOME/.cargo/bin:$PATH"

ci_step() {
    local name=$1
    shift
    local start_ts dur status=0
    start_ts=$(date +%s)
    echo "=== [${name}] ==="
    if "$@"; then
        status=0
    else
        status=$?
    fi
    dur=$(( $(date +%s) - start_ts ))

    if [[ -n ${JENKINS_STAGE_REPORT:-} ]]; then
        STEP_NAME="$name" STEP_STATUS=$([[ $status -eq 0 ]] && echo PASS || echo FAIL) STEP_DUR="$dur" \
            python3 - <<'PY'
import json, os
path = os.environ["JENKINS_STAGE_REPORT"]
stages = []
if os.path.isfile(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            stages = json.load(f)
    except Exception:
        stages = []
stages.append({
    "name": os.environ["STEP_NAME"],
    "status": os.environ["STEP_STATUS"],
    "duration_s": int(os.environ["STEP_DUR"]),
})
with open(path, "w", encoding="utf-8") as f:
    json.dump(stages, f, ensure_ascii=False)
PY
    fi
    return "$status"
}

# 按项目实际情况自由增删检查步骤（如果存量代码暂时没过 fmt/clippy，可先注释掉对应行）：
#ci_step "Rust Format" cargo fmt --all -- --check
#ci_step "Rust Clippy" cargo clippy --workspace --all-targets -- -D warnings
#ci_step "Rust Test" cargo test --workspace
ci_step "Rust Release Build" cargo build --release

# 将需要归档到 /opt/jenkins/artifacts 的产物拷入 $CI_ARTIFACT_DIR
# （如果不写下面拷贝，Jenkins 外壳也会自动兜底收集 target/release/ 下所有可执行文件）
if [[ -n ${CI_ARTIFACT_DIR:-} ]]; then
    for bin in codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack; do
        if [[ -x "target/release/${bin}" ]]; then
            cp -a "target/release/${bin}" "${CI_ARTIFACT_DIR}/"
        fi
    done
fi