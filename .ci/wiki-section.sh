#!/usr/bin/env bash
# Format the confirmed stock findings. The publisher reads the completed file.
set -euo pipefail

body=${1:?expected stock Markdown path}
output=${2:?expected output path}
[[ -f "$body" && -r "$body" ]] || { echo "Cannot read Wiki stock findings: $body" >&2; exit 1; }
section=$(mktemp -- "${output}.XXXXXX")
trap 'rm -f -- "$section"' EXIT
if [[ -s "$body" ]]; then
    started=$(TZ=Asia/Shanghai date -d "@${CI_BUILD_STARTED_EPOCH:?}" '+%Y-%m-%d %H:%M:%S')
    {
        printf '## %s（北京时间）\n\nPR !%s · Jenkins 构建 #%s\n\n' \
            "$started" "${CI_PR_NUMBER:?}" "${CI_BUILD_NUMBER:?}"
        cat -- "$body"
    } > "$section"
fi
mv -fT -- "$section" "$output"
