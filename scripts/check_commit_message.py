"""Check the proposed commit message against the local repository template."""

import argparse
import re
import subprocess
import sys
from pathlib import Path

COMMIT_TITLE_PATTERN = re.compile(r"\[(?:Bug|Feature|Doc|Other)\] \S.*")

COMMIT_MESSAGE_PATTERN = re.compile(
    r"^.+\n\n?# 自测与验证\n"
    r"- \*类型：\*.*\n"
    r"- \*验证方式：\*.*\n"
    r"- \*覆盖场景：\*.*\n"
    r"- \*异常/边界检查：\*.*\n"
    r"- \*潜在影响与风险：\*.*\n"
    r"- \*验证截图：\*.*\n"
    r"\n?# 关联信息\n"
    r"- \*Refs / Closes：\*.*(\n.*)*$"
)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("message_file", type=Path)
    args = parser.parse_args()
    try:
        message = subprocess.run(
            ["git", "stripspace", "--strip-comments"],
            input=args.message_file.read_bytes(),
            stdout=subprocess.PIPE,
            check=True,
        ).stdout.decode("utf-8")
    except (OSError, subprocess.CalledProcessError, UnicodeError) as error:
        print(f"无法读取或清理提交信息：{error}", file=sys.stderr)
        return 1

    title = message.partition("\n")[0]
    if not COMMIT_TITLE_PATTERN.fullmatch(title):
        print(
            "提交标题格式不符。请使用 [Bug]、[Feature]、[Doc] 或 [Other]，"
            "空格后填写一句话描述。",
            file=sys.stderr,
        )
        return 1

    if COMMIT_MESSAGE_PATTERN.fullmatch(message):
        return 0
    print(
        "提交信息格式不符。请按 .gitmessage 保留「自测与验证」的六个字段，"
        "以及「关联信息」和 *Refs / Closes：*。字段名及冒号须用成对星号包裹。"
        "请用 git config --local core.commentChar ';' 保留 Markdown 标题。",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
