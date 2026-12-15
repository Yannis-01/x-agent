#!/usr/bin/env python3
"""运行一条按名字筛选用例的 cargo test 命令，筛选没有命中任何用例时以失败退出。

libtest 的过滤条件（含 --exact）匹配不到用例时仍以 0 退出；用例改名或换了模块路径后，
定向运行的 CI 步骤会变成空跑并显示通过。
"""

import re
import subprocess
import sys

SUMMARY = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed;", re.MULTILINE)


def executed_tests(output):
    return sum(int(passed) + int(failed) for passed, failed in SUMMARY.findall(output))


def main(command):
    if not command:
        print("usage: require_tests_ran.py cargo test ... -- <filter> --exact", file=sys.stderr)
        return 2
    process = subprocess.Popen(command, stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
    output = []
    for line in process.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        output.append(line)
    code = process.wait()
    if code:
        return code
    if executed_tests("".join(output)) == 0:
        print("error: the test filter matched no test", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
