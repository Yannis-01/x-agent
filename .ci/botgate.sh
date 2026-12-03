#!/usr/bin/env bash
set -euo pipefail
parallel_dir=$1

ensure_cargo_tool() {
    local crate=$1
    local bin=$2
    local version=$3
    local tool_root="${CI_TOOLS_CACHE}/${crate}-${version}"
    if [[ ! -x "${tool_root}/bin/${bin}" ]]; then
        echo "Installing ${crate} ${version} into ${tool_root}..."
        mkdir -p "${tool_root}" || return $?
        cargo install "${crate}" --version "${version}" --root "${tool_root}" --locked || return $?
    fi
    export PATH="${tool_root}/bin:$PATH"
}

prepare_ci_tools() {
    if ! command -v cargo-fmt >/dev/null 2>&1 || ! command -v cargo-clippy >/dev/null 2>&1; then
        rustup component add rustfmt clippy || return $?
    fi
    ensure_cargo_tool "bot-gate" "bot-gate" "${BOT_GATE_VERSION}" || return $?
    if [[ "${CI_EVENT:-}" != merge_request ]]; then
        ensure_cargo_tool "bot-metric" "bot-metric" "${BOT_METRIC_VERSION}" || return $?
    fi
    bot-gate --version || return $?
    if [[ "${CI_EVENT:-}" != merge_request ]]; then
        bot-metric --version || return $?
    fi
    bot-gate config validate bot-gate.toml
}

run_botgate() {
    set +e
    echo "=== [Prepare Gate Tools] ==="
    local args=(run "${GATE_PROFILE}" --out-dir "${GATE_OUT_DIR}" --locked --strict-artifacts)
    local gate_rc=0 started
    if [[ "${CI_EVENT:-}" == merge_request ]]; then
        # parallel.py has already checked that this path cannot remove a release cache.
        rm -rf -- "${GATE_OUT_DIR}" || return $?
        touch "$parallel_dir/gate.output-ready" || return $?
        local script_dir tools_rc metric_tools_rc
        script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd) || return $?
        ensure_cargo_tool "bot-metric" "bot-metric" "${BOT_METRIC_VERSION}" && bot-metric --version
        metric_tools_rc=$?
        prepare_ci_tools
        tools_rc=$?
        started=$SECONDS
        if (( metric_tools_rc != 0 )); then
            echo "BotMetric tool preparation failed (exit $metric_tools_rc)" >&2
        fi
        if (( tools_rc == 0 )); then
            echo "=== [BotGate: ${GATE_PROFILE} (non-blocking)] ==="
            python3 -B "$script_dir/mr_gate.py" "${GATE_OUT_DIR}" "${args[@]}"
            gate_rc=$?
            python3 -B "$script_dir/mr_gate_baseline.py" "${GATE_OUT_DIR}" "$GATE_PROFILE" "$gate_rc" "$metric_tools_rc" ||
                echo "MR baseline worker exited with code $?" >&2
        elif (( metric_tools_rc == 0 )); then
            python3 -B "$script_dir/mr_metric.py" "${GATE_OUT_DIR}" || echo "BotMetric exited with code $?" >&2
        fi
        printf '%d %d %d\n' "$tools_rc" "$gate_rc" "$((SECONDS - started))" > "$parallel_dir/gate.status"
        return
    fi

    prepare_ci_tools
    local tools_rc=$?
    if (( tools_rc != 0 )); then
        printf '%d 0 0\n' "$tools_rc" > "$parallel_dir/gate.status"
        return 0
    fi

    echo "=== [BotGate: ${GATE_PROFILE} (non-blocking)] ==="
    rm -rf -- "${GATE_OUT_DIR}"
    started=$SECONDS
    bot-gate "${args[@]}"
    gate_rc=$?
    printf '0 %d %d\n' "$gate_rc" "$((SECONDS - started))" > "$parallel_dir/gate.status"
}

run_botgate
