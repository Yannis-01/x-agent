"""按锁定依赖生成 RustSec 与许可证报告，识别发布阻断项。"""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


class GateError(ValueError):
    """依赖扫描未生成完整或可信的报告。"""


def audit_findings(report, exit_code):
    """从固定扫描器的 SARIF 读取 CVSS 分数，缺失分数始终进入复核。"""
    try:
        if report["version"] != "2.1.0" or len(report["runs"]) != 1:
            raise GateError("unexpected cargo-audit SARIF version or run count")
        run = report["runs"][0]
        driver = run["tool"]["driver"]
        if driver["name"] != "cargo-audit" or not isinstance(driver["rules"], list):
            raise GateError("unexpected cargo-audit SARIF driver")
        rules = {rule["id"]: rule["properties"] for rule in driver["rules"]}
        if len(rules) != len(driver["rules"]) or not isinstance(run["results"], list):
            raise GateError("incomplete cargo-audit SARIF rules or results")
        findings = []
        for result in run["results"]:
            rule_id = result["ruleId"]
            properties = rules[rule_id]
            message = result["message"]["text"]
            level = result["level"]
            if not isinstance(message, str) or not message:
                raise GateError("missing cargo-audit finding message")
            # RustSec 的 SARIF 级别 error 只表示漏洞，CVSS 分数才决定发布严重程度。
            if level == "warning" and "warning" in properties["tags"]:
                severity, score = "informational", None
            elif level == "error" and "vulnerability" in properties["tags"]:
                severity, score = cvss_severity(properties.get("security-severity"))
            else:
                raise GateError("unexpected cargo-audit finding type")
            findings.append({
                "advisory": rule_id, "severity": severity, "cvss": score, "message": message,
            })
        found_vulnerability = any(item["severity"] != "informational" for item in findings)
        if exit_code != int(found_vulnerability):
            raise GateError("cargo-audit exit status disagrees with its vulnerability report")
        return driver["version"], findings
    except (KeyError, IndexError, TypeError) as error:
        raise GateError("incomplete cargo-audit SARIF report") from error


def cvss_severity(value):
    if value is None:
        return "unknown", None
    if not isinstance(value, str) or not re.fullmatch(r"(?:[0-9]\.[0-9]|10\.0)", value):
        raise GateError("invalid CVSS score in cargo-audit SARIF")
    score = float(value)
    if score >= 9:
        return "critical", score
    if score >= 7:
        return "high", score
    if score >= 4:
        return "medium", score
    return ("low" if score > 0 else "none"), score


def package_key(package):
    return package["name"], package["version"], package.get("source")


def license_inventory(lockfile, metadata):
    """按名称、版本和来源对照 Cargo.lock，防止目标平台过滤导致漏报。"""
    try:
        locked = {
            package_key(package)
            for package in tomllib.loads(lockfile.decode("utf-8"))["package"]
            if package.get("source") is not None
        }
        declarations = {}
        for package in metadata["packages"]:
            identity = package_key(package)
            if identity[2] is None:
                continue
            expression = package["license"]
            has_file = package["license_file"] is not None
            if identity in declarations or (expression is not None and not isinstance(expression, str)):
                raise GateError("invalid locked package license metadata")
            declarations[identity] = {
                "name": identity[0], "version": identity[1], "source": identity[2],
                "expression": expression,
                "has_license_file": has_file,
                # 文件本身由人工复核。报告不保存扫描机器的绝对文件路径。
                "declaration": "expression" if expression else "license_file" if has_file else "missing",
            }
        if locked != declarations.keys():
            raise GateError("cargo metadata does not cover the locked external dependency set")
        return [declarations[identity] for identity in sorted(locked)]
    except (KeyError, TypeError, UnicodeError, tomllib.TOMLDecodeError) as error:
        raise GateError("incomplete Cargo license data") from error


def build_report(lockfile, metadata, audit, database_commit, audit_status):
    if not re.fullmatch(r"[0-9a-f]{40}", database_commit):
        raise GateError("missing valid RustSec advisory database commit")
    tool_version, findings = audit_findings(audit, audit_status)
    licenses = license_inventory(lockfile, metadata)
    blocking_findings = sum(item["severity"] in {"high", "critical"} for item in findings)
    requires_review = (
        sum(item["severity"] in {"medium", "unknown", "informational"} for item in findings)
        + sum(item["declaration"] in {"license_file", "missing"} for item in licenses)
    )
    return {
        "format_version": 1,
        "lockfile_sha256": hashlib.sha256(lockfile).hexdigest(),
        "rustsec_database_commit": database_commit,
        "cargo_audit_version": tool_version,
        "status": "blocked" if blocking_findings else "passed",
        "blocking_findings": blocking_findings,
        "requires_review": requires_review,
        "findings": findings,
        "licenses": licenses,
    }


def run_json(command, *, statuses=(0,), cwd=None):
    completed = subprocess.run(
        command, cwd=cwd, stdout=subprocess.PIPE, encoding="utf-8", check=False, timeout=600,
    )
    if completed.returncode not in statuses:
        raise GateError(f"{command[2]} failed with exit code {completed.returncode}")
    return json.loads(completed.stdout), completed.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", type=Path, required=True, help="已更新的 RustSec Git 数据库")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    lock = Path("Cargo.lock").resolve()
    try:
        database = args.db.resolve()
        commit = subprocess.check_output(
            ["git", "-C", str(database), "rev-parse", "HEAD"], encoding="utf-8", timeout=30,
        ).strip()
        source = lock.read_bytes()
        with tempfile.TemporaryDirectory(prefix="codeagent-audit-") as temporary:
            # RustSec 先读当前目录下的配置。空配置保证全量扫描不继承个人忽略规则。
            config = Path(temporary) / ".cargo"
            config.mkdir()
            (config / "audit.toml").touch()
            audit, audit_status = run_json(
                ["cargo", "+stable", "audit", "--format", "sarif", "--file", str(lock),
                 "--db", str(database), "--no-fetch"],
                statuses=(0, 1), cwd=temporary,
            )
        metadata, _ = run_json(
            ["cargo", "+stable", "metadata", "--locked", "--all-features", "--format-version", "1"],
        )
        if lock.read_bytes() != source:
            raise GateError("Cargo.lock changed during the dependency scan")
        report = build_report(source, metadata, audit, commit, audit_status)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Dependency gate failed: {error}", file=sys.stderr)
        return 2

    print(f"Dependency gate {report['status']}. Blocking vulnerabilities: {report['blocking_findings']}. "
          f"Review items: {report['requires_review']}.")
    return int(report["blocking_findings"] > 0)


if __name__ == "__main__":
    sys.exit(main())
