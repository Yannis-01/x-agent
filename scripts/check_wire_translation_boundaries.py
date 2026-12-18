#!/usr/bin/env python3
"""检查对外 wire 格式逻辑只出现在 sdk-integration 的 conversions 目录。

业务插件的生产代码不得直接构造 SDK 的 wire 属性类型——对外名与形状一律
在读侧翻译表登记。已知未迁完的旧闭包（等外部仓补 serde）列入豁免清单，
豁免条目随迁移清零。
"""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGINS = ROOT / "crates" / "core" / "plugins"
EXCLUDED = {"sdk-integration"}
WIRE_IMPORT_MARKERS = ("core_wire::events", "core_wire::events::")
ALLOWED_FILES = {
    # 会话生命周期与消息族旧闭包：待 CodeAgentContracts 补 serde 后迁移。
    "session-management/src/plugin/codeagent/session/public_events.rs",
    # 载荷类型复用 core-wire DTO（直通序列化、无整形逻辑）：对外形状在类型上而不在代码里。
    "session-controller/event.rs",
}


def main() -> int:
    violations = []
    for crate in sorted(PLUGINS.iterdir()):
        if not crate.is_dir() or crate.name in EXCLUDED:
            continue
        for source in sorted(crate.glob("src/**/*.rs")):
            rel = f"{crate.name}/{source.relative_to(crate / 'src')}"
            if rel in ALLOWED_FILES:
                continue
            try:
                text = source.read_text(encoding="utf8")
            except OSError:
                continue
            if any(marker in text for marker in WIRE_IMPORT_MARKERS):
                violations.append(rel)
    if violations:
        print("wire 翻译逻辑越界（对外格式只允许出现在 sdk-integration conversions）：")
        for violation in violations:
            print(f"  {violation}")
        return 1
    print("wire translation boundaries are valid.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
