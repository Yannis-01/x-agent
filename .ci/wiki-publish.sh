#!/usr/bin/env bash
# The Jenkins publication phase supplies the SDK, trusted build metadata and wiki-input.md on stdin.
set -euo pipefail
source "${CI_WIKI_SDK:?}"
page='代码规范问题.md'
if wikiPageExists "$page"; then
    :
else
    rc=$?
    (( rc == 1 )) || exit "$rc"
    # Another build can create the page between the two calls.
    createWikiPage "$page" || { rc=$?; (( rc == 1 )) || exit "$rc"; }
fi
started=$(TZ=Asia/Shanghai date -d "@${CI_BUILD_STARTED_EPOCH:?}" '+%Y-%m-%d %H:%M:%S')
{
    printf '## %s（北京时间）\n\nPR !%s · Jenkins 构建 #%s\n\n' "$started" "$CI_PR_NUMBER" "$CI_BUILD_NUMBER"
    cat
    printf '\n'
} | insertStart "$page"
