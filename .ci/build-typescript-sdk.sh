#!/usr/bin/env bash
set -euo pipefail

if ! command -v node >/dev/null || ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 22 ? 0 : 1)'; then
    echo "Skipping TypeScript SDK build: Node.js 22 or newer is required."
    exit 0
fi
if ! command -v npm >/dev/null; then
    echo "Skipping TypeScript SDK build: npm is missing."
    exit 0
fi

cd "$(dirname "$0")/../clients/agent-client-sdk/typescript"
npm ci --include=dev --no-audit --no-fund
npm run build
