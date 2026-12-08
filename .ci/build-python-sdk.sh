#!/usr/bin/env bash
set -euo pipefail

sdk_dir=$(cd "$(dirname "$0")/../clients/agent-client-sdk/python" && pwd)
python3 -m pip wheel --no-deps --wheel-dir "$sdk_dir/dist" "$sdk_dir"
