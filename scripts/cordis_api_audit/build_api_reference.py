"""Build the reader-facing, offline Rust Cordis API reference from reviewed APIs.

Signatures and behavior come from the existing AST/review inventory. This renderer
does not approve changed Rust implementations or invent TS equivalences.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import hashlib
import html
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

from api_reference_content import (
    EXAMPLE_SOURCE, MODULES, NON_AUTHOR_APIS, NON_AUTHOR_MODULES,
    NON_AUTHOR_OWNERS, OVERRIDES, PRIMITIVES, TOPIC_ORDER, TS_LINKS, TYPE_GUIDES,
)
from build_native_review import check_reviewed_sources, review_inventory
from tutorial_reference import render_tutorial
from artifact_paths import intermediate_directory

ROOT = Path(__file__).resolve().parents[2]
BEHAVIOR = {"method", "trait-fn", "trait-method", "fn"}
DECLARATIONS = {"struct", "enum", "trait", "type"}
MEMBERS = {"field", "variant", "variant-field", "associated-type", "associated-const", "const"}


def escape(value: object) -> str:
    return html.escape(str(value), quote=True)


def anchor(identity: str) -> str:
    return "api-" + re.sub(r"[^a-z0-9]+", "-", identity.lower()).strip("-")


def classify(identity: str, modules: list[dict] = MODULES,
             overrides: dict[str, str] = OVERRIDES) -> str:
    if identity in overrides:
        return overrides[identity]
    matches = [(len(owner), module["id"]) for module in modules
               for owner in module["owners"]
               if identity == owner or identity.startswith(owner + "::")]
    if not matches:
        raise ValueError(f"Public API has no primitive module: {identity}")
    longest = max(length for length, _ in matches)
    targets = {target for length, target in matches if length == longest}
    if len(targets) != 1:
        raise ValueError(f"Ambiguous primitive module: {identity}")
    return targets.pop()


def validate_inventory(root: Path, inventory: dict,
                       modules: list[dict] = MODULES,
                       overrides: dict[str, str] = OVERRIDES,
                       ts_links: list[dict] = TS_LINKS) -> tuple[dict, dict]:
    rows = inventory["apis"]
    ids = {row["id"] for row in rows}
    if len(ids) != len(rows) or inventory["count"] != len(rows):
        raise ValueError("Duplicate or inconsistent Rust API inventory")
    if len({anchor(identity) for identity in ids}) != len(ids):
        raise ValueError("Rust API anchors collide")
    module_ids = {module["id"] for module in modules}
    if len(module_ids) != len(modules):
        raise ValueError("Duplicate primitive module")
    if set(overrides) - ids or set(overrides.values()) - module_ids:
        raise ValueError("Stale Rust API module override")
    digests: dict[str, set[str]] = {}
    for row in rows:
        if row["kind"] not in BEHAVIOR | DECLARATIONS | MEMBERS:
            raise ValueError(f"Undocumented Rust record kind: {row['kind']}")
        classify(row["id"], modules, overrides)
        if row["kind"] in BEHAVIOR and (not row.get("notes") or not row.get("verification")):
            raise ValueError(f"API needs an explicit behavior review: {row['id']}")
        source = root / row["file"]
        if row["file"] not in digests:
            raw = source.read_bytes()
            digests[row["file"]] = {
                hashlib.sha256(raw).hexdigest(),
                hashlib.sha256(source.read_text(encoding="utf-8").encode()).hexdigest(),
            }
        if row.get("source_sha256") not in digests[row["file"]]:
            raise ValueError(f"API inventory is stale: {row['file']}; regenerate AST and review it")
    pinned_sources = {"https://unpkg.com/@deepseek-ai/cordis@4.0.5/src/" + name
                      for name in ("context.ts", "events.ts", "fiber.ts", "index.ts", "logger.ts",
                                   "reflect.ts", "registry.ts", "service.ts", "utils.ts")}
    counterparts = {}
    for group in ts_links:
        for identity in group["rust"]:
            if identity not in ids or identity in counterparts:
                raise ValueError(f"Stale or duplicate TS correspondence: {identity}")
            counterparts[identity] = []
            for label, url in group["ts"]:
                if url not in pinned_sources:
                    raise ValueError(f"Unknown pinned TS API source: {url}")
                counterparts[identity].append((label, url))
    return {row["id"]: row for row in rows}, counterparts


def source_link(row: dict) -> str:
    return (f'<a class="source" href="../../{escape(row["file"])}#L{row["line"]}">'
            f'源码 · {escape(row["file"].split("/src/")[-1])}:{row["line"]}</a>')


def ts_badge(identity: str, counterparts: dict) -> str:
    links = counterparts.get(identity, [])
    if not links:
        return ""
    return '<p class="counterpart">TS 用途对应 ' + "、".join(
        f'<a href="{escape(url)}" target="_blank" rel="noopener noreferrer">{escape(label)}</a>'
        for label, url in links) + '</p>'


def signature(value: str) -> str:
    # Whitespace only. Protect string literals used in attributes and constants.
    parts = re.split(r'("(?:\\.|[^"\\])*")', value)
    for index in range(0, len(parts), 2):
        text = parts[index].replace(" :: ", "::")
        text = re.sub(r"\s*([<>])\s*", r"\1", text)
        text = re.sub(r"\s+([,;)\]])", r"\1", text)
        text = re.sub(r"([\[(])\s+", r"\1", text)
        text = re.sub(r"(?<!:)\s*:\s*(?!:)", ": ", text)
        text = re.sub(r"([\w>])\s+\(", r"\1(", text)
        text = text.replace("& self", "&self").replace("& mut", "&mut").replace("& '", "&'")
        text = re.sub(r">(?=(where|\w))", "> ", text)
        text = re.sub(r"\s*->\s*", " -> ", text)
        parts[index] = text
    return "".join(parts).replace(" where ", "\nwhere\n    ").strip()


def render_api(row: dict, counterparts: dict, guide: str | None = None) -> str:
    identity = row["id"]
    body = [f'<article class="api-card" id="{anchor(identity)}" data-api="{escape(identity)}">',
            f'<div class="api-heading"><h3><a href="#{anchor(identity)}"><code>{escape(identity)}</code></a></h3>',
            source_link(row), '</div>', ts_badge(identity, counterparts),
            f'<pre class="signature"><code>{escape(signature(row["signature"]))}</code></pre>']
    if row["kind"] in BEHAVIOR:
        body.append(f'<p>{escape(row["notes"])}</p>')
        if row.get("remaining_gap"):
            body.append(f'<p class="boundary"><strong>行为边界：</strong>{escape(row["remaining_gap"])}</p>')
    elif identity in TYPE_GUIDES:
        body.append(f'<p>{escape(TYPE_GUIDES[identity])}</p>')
    if row["layer"] in {"loader", "timer", "sdk::environment"}:
        feature = {"sdk::environment": "environment"}.get(row["layer"], row["layer"])
        body.append(f'<span class="feature">feature: {feature}</span>')
    if guide:
        body.append(f'<p class="examples"><a href="#{escape(guide)}">相关用法与示例 ↗</a></p>')
    body.append('</article>')
    return "\n".join(body)


def render_api_index(records: list[dict]) -> str:
    kinds = {
        "method": "方法", "fn": "函数", "trait-fn": "trait 关联函数",
        "trait-method": "trait 方法", "struct": "结构体", "enum": "枚举",
        "trait": "trait", "type": "类型别名", "field": "字段",
        "variant": "枚举值", "variant-field": "枚举值字段",
        "associated-const": "关联常量", "associated-type": "关联类型", "const": "常量",
    }
    parts = ['<div class="table-wrap"><table class="api-index">',
             '<thead><tr><th>API</th><th>类别</th><th>用途或声明</th></tr></thead><tbody>']
    for row in sorted(records, key=lambda item: item["id"].casefold()):
        description = (row["notes"] if row["kind"] in BEHAVIOR
                       else TYPE_GUIDES.get(row["id"], signature(row["signature"])))
        summary = description.split("。", 1)[0].split("\n", 1)[0]
        if len(summary) > 160:
            summary = summary[:157] + "…"
        parts.append(
            f'<tr data-api-index="{escape(row["id"])}"><td><a href="#{anchor(row["id"])}">'
            f'<code>{escape(row["id"])}</code></a></td><td>{kinds[row["kind"]]}</td>'
            f'<td>{escape(summary)}</td></tr>'
        )
    parts.append('</tbody></table></div>')
    return "\n".join(parts)

def render_guide_block(block: str | dict) -> str:
    if isinstance(block, str):
        return f'<p>{escape(block)}</p>'
    if block["kind"] == "operations":
        return '<ul class="guide-operations">' + "".join(
            f'<li><strong>{escape(label)}</strong>：<code>{escape(code)}</code>'
            f'<p>{escape(description)}</p></li>'
            for label, code, description in block["items"]) + '</ul>'
    if block["kind"] == "details":
        return '<details class="guide-details">' + f'<summary>{escape(block["title"])}</summary>' + "".join(
            f'<p>{escape(paragraph)}</p>' for paragraph in block["paragraphs"]) + '</details>'
    raise ValueError(f'Unknown guide block: {block["kind"]}')


def is_author_api(identity: str) -> bool:
    if classify(identity) in NON_AUTHOR_MODULES or identity in NON_AUTHOR_APIS:
        return False
    if any(part.startswith("__") for part in identity.split("::")):
        return False
    return not any(identity == owner or identity.startswith(owner + "::")
                   for owner in NON_AUTHOR_OWNERS)


def example_region(region: str, root: Path = ROOT) -> str:
    source = (root / EXAMPLE_SOURCE).read_text(encoding="utf-8")
    start, end = f"// guide:start {region}\n", f"// guide:end {region}\n"
    if source.count(start) != 1 or source.count(end) != 1:
        raise ValueError(f"Missing or ambiguous compiled example: {region}")
    import textwrap
    return textwrap.dedent(source.split(start, 1)[1].split(end, 1)[0]).strip()


def render(inventory: dict, counterparts: dict, root: Path = ROOT) -> str:
    tutorial_page, tutorial_nav = render_tutorial(root)
    rows = [row for row in inventory["apis"] if is_author_api(row["id"])]
    ids = {row["id"] for row in rows}
    modules = {module["id"]: [] for module in MODULES}
    module_info = {module["id"]: module for module in MODULES}
    homes, api_guides = {}, {}
    nav, overview, sections, search = [], [], [], []
    for row in rows:
        modules[classify(row["id"])].append(row)
    for index, primitive in enumerate(PRIMITIVES, 1):
        groups = {}
        for module_id, kind in primitive["modules"]:
            if module_id not in modules or module_id in homes:
                raise ValueError(f"Unknown or duplicate navigation module: {module_id}")
            homes[module_id] = (primitive, kind)
            for number, lesson in enumerate(module_info[module_id]["sections"], 1):
                target = f"guide-{module_id}-{number}"
                if not lesson["paragraphs"] or not lesson["operations"]:
                    raise ValueError(f"Guide needs a scenario and operations: {target}")
                example_region(lesson["example"], root)
                for identity in lesson["apis"]:
                    if identity not in ids:
                        raise ValueError(f"Guide references a missing/non-author API: {identity}")
                    if classify(identity) == module_id:
                        api_guides.setdefault(identity, target)
                groups.setdefault(lesson["group"], []).append((module_id, target, lesson))
        reference_links = []
        for module_id, _ in primitive["modules"]:
            if not modules[module_id]:
                continue
            reference_links.append(
                f'<a class="nav-item nav-reference" href="#reference-{module_id}" data-module="{module_id}">'
                f'{escape(module_info[module_id]["title"])}<small>{len(modules[module_id])}</small></a>'
            )
        links = []
        if set(groups) != set(TOPIC_ORDER[primitive["id"]]):
            raise ValueError(f'Stale topic navigation: {primitive["id"]}')
        for group in TOPIC_ORDER[primitive["id"]]:
            lessons = groups[group]
            direct = len(lessons) == 1
            leaves = ''.join(
                f'<a class="nav-item{" nav-direct" if direct else ""}" href="#{target}" data-module="{module_id}">{escape(lesson["title"])}</a>'
                for module_id, target, lesson in lessons)
            if direct:
                links.append(leaves)
            else:
                links.append('<details class="topic-nav"><summary>' + escape(group) +
                             '</summary><div class="lesson-nav">' + leaves + '</div></details>')
        nav.append(f'<details class="primitive-nav" data-primitive="{primitive["id"]}" open>'
                   f'<summary>{escape(primitive["title"])}</summary><div class="module-nav">' +
                   "".join(reference_links) + '<details class="topic-nav usage-nav"><summary>按用法查找</summary>' +
                   "".join(links) + '</details></div></details>')
        module_tiles = ''.join(
            f'<li><a href="#reference-{module_id}">{escape(module_info[module_id]["title"])}</a>'
            f'<small>{len(modules[module_id])} 个 API 条目</small></li>'
            for module_id, _ in primitive["modules"] if modules[module_id]
        )
        overview.append('<article class="module-tile">'
                        f'<span class="tile-number">{index:02d}</span>'
                        f'<h3>{escape(primitive["title"])}</h3><p>{escape(primitive["summary"])}</p>'
                        '<ul class="module-links">' + module_tiles + '</ul></article>')
    if set(homes) != {identity for identity, records in modules.items() if records}:
        raise ValueError("Every topic module needs a primitive navigation home")
    if len({primitive["id"] for primitive in PRIMITIVES}) != len(PRIMITIVES):
        raise ValueError("Duplicate primitive navigation group")
    for module in MODULES:
        module_id = module["id"]
        if module_id not in homes:
            continue
        records = modules[module_id]
        apis = [row for row in records if row["kind"] in BEHAVIOR | DECLARATIONS]
        members = [row for row in records if row["kind"] in MEMBERS]
        primitive, kind = homes[module_id]
        content = [f'<section class="module-page" id="module-{module_id}" data-page="{module_id}">',
                   f'<div class="eyebrow">{escape(primitive["title"])} / {escape(module["title"])}</div>',
                   f'<h1>{escape(module["title"])}</h1>',
                   f'<p class="module-kind">{escape(kind)}</p>',
                   f'<p class="lead">{escape(module["summary"])}</p>']
        guides = []
        for index, lesson in enumerate(module["sections"], 1):
            target = f"guide-{module_id}-{index}"
            guides += [f'<section class="lesson" id="{target}" data-lesson="{target}">',
                        f'<div class="eyebrow">{escape(lesson["group"])}</div>',
                        f'<h2>{escape(lesson["title"])}</h2>']
            badges = dict.fromkeys(ts_badge(identity, counterparts) for identity in lesson["apis"])
            guides += [badge for badge in badges if badge]
            guides += [render_guide_block(paragraph) for paragraph in lesson["paragraphs"]]
            guides += [render_guide_block(dict(kind="operations", items=lesson["operations"])),
                        '<h3>Example</h3>',
                        f'<pre class="example-code"><code>{escape(example_region(lesson["example"], root))}</code></pre>',
                        '<p class="examples"><a href="../../' + escape(EXAMPLE_SOURCE) + '">完整可运行示例 ↗</a></p>',
                        '<p class="guide-refs">API Reference：' + ' · '.join(
                            f'<a href="#{anchor(identity)}"><code>{escape(identity)}</code></a>'
                            for identity in lesson["apis"]) + '</p>', '</section>']
            search.append(dict(id=lesson["title"], anchor=target, module=module_id, guide=target,
                               kind="guide", title=f'{primitive["title"]} / {lesson["group"]}',
                               aliases=lesson["aliases"], text=" ".join(lesson["paragraphs"])))
        examples = module.get("examples", [])
        if examples:
            guides += ['<p class="examples">继续阅读：' + " · ".join(
                f'<a href="../../{escape(path)}">{escape(label)}</a>' for label, path in examples) + '</p>']
        content += [f'<section class="reference-group" id="reference-{module_id}" data-reference="{module_id}">',
                    '<h2>API 列表</h2>',
                    '<p class="muted">点击名称查看该项签名、用途与行为边界。签名包含参数、返回类型和泛型约束；有明确 TS 用途对应时显示链接。</p>',
                    render_api_index(records), '<h2>逐项介绍</h2>']
        content += [render_api(row, counterparts, api_guides.get(row["id"])) for row in apis]
        if members:
            content += ['<h2>字段、枚举值与关联项</h2>', '<div class="table-wrap"><table>',
                        '<thead><tr><th>公开项</th><th>声明</th></tr></thead><tbody>']
            for row in members:
                content += [f'<tr id="{anchor(row["id"])}" data-api="{escape(row["id"])}">'
                            f'<td><code>{escape(row["id"])}</code>{ts_badge(row["id"], counterparts)}</td>'
                            f'<td><code>{escape(signature(row["signature"]))}</code><br>{source_link(row)}</td></tr>']
            content += ['</tbody></table></div>']
        content += ['</section>', '<details class="module-guides" id="usage-' + module_id + '">',
                    '<summary>用法说明与完整示例</summary>', *guides, '</details></section>']
        sections.append("\n".join(content))
        for row in records:
            search.append(dict(id=row["id"], anchor=anchor(row["id"]), module=module_id, kind="api",
                               guide=api_guides.get(row["id"], f"guide-{module_id}-1"),
                               title=f'{primitive["title"]} / {module["title"]}', aliases=" ".join(label for label, _ in counterparts.get(row["id"], [])),
                               text=(row.get("notes", "") if row["kind"] in BEHAVIOR
                                     else TYPE_GUIDES.get(row["id"], row["signature"]))))
    version = inventory["native_version"]
    method_count = sum(row["kind"] in BEHAVIOR for row in rows)
    payload = json.dumps(search, ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c")
    return TEMPLATE.replace("{{STYLE}}", STYLE).replace("{{NAV}}", "\n".join(nav)).replace(
        "{{TUTORIAL_NAV}}", tutorial_nav).replace("{{TUTORIAL}}", tutorial_page).replace(
        "{{OVERVIEW}}", "\n".join(overview)).replace("{{SECTIONS}}", "\n".join(sections)).replace(
        "{{VERSION}}", escape(version)).replace("{{PRIMITIVE_COUNT}}", str(len(PRIMITIVES))).replace(
        "{{MODULE_COUNT}}", str(len(homes))).replace("{{GUIDE_COUNT}}", str(sum(
            len(module_info[identity]["sections"]) for identity in homes))).replace(
        "{{METHOD_COUNT}}", str(method_count)).replace("{{COUNT}}", str(len(rows))).replace(
        "{{SEARCH_DATA}}", payload).replace("{{SCRIPT}}", SCRIPT)


def build(root: Path = ROOT, check: bool = False, work_dir: Path | None = None) -> Path:
    root = root.resolve()
    with ExitStack() as stack:
        if work_dir is None:
            temporary = root / "tmp"
            temporary.mkdir(parents=True, exist_ok=True)
            work_dir = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="cordis-api-", dir=temporary)))
        work_dir = intermediate_directory(root, work_dir)
        work_dir.mkdir(parents=True, exist_ok=True)
        inventory = generate_inventory(root, work_dir)
        return build_from_inventory(root, inventory, check)


def generate_inventory(root: Path, work_dir: Path) -> dict:
    root = root.resolve()
    work_dir = intermediate_directory(root, work_dir)
    work_dir.mkdir(parents=True, exist_ok=True)
    check_reviewed_sources(root)
    ast_output = work_dir / "ast.json"
    environment = os.environ.copy()
    environment.setdefault("CARGO_TARGET_DIR", str(root / "target/cordis-api-inventory"))
    subprocess.run(["cargo", "run", "--quiet", "--locked", "--manifest-path",
                    str(root / "scripts/rust_api_inventory/Cargo.toml"), "--", str(root), str(ast_output)],
                   cwd=root, env=environment, check=True)
    inventory = review_inventory(root, json.loads(ast_output.read_text(encoding="utf-8")))
    (work_dir / "reviewed-api.json").write_text(
        json.dumps(inventory, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return inventory


def build_from_inventory(root: Path, inventory: dict, check: bool) -> Path:
    version = tomllib.loads((root / "crates/cordis/cordis-rs/Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if inventory.get("native_version") != version:
        raise ValueError("API inventory version is stale")
    _, counterparts = validate_inventory(root, inventory)
    for module in MODULES:
        for _, path in module.get("examples", []):
            if not (root / path).is_file():
                raise ValueError(f"Missing reference example: {path}")
    output = root / "docs/rust-cordis-api/index.html"
    rendered = render(inventory, counterparts, root)
    write_or_check(output, rendered, check)
    count = sum(is_author_api(row["id"]) for row in inventory["apis"])
    print(f"{'Checked' if check else 'Generated'} Rust Cordis HTML: {count} author records / {len(inventory['apis'])} reviewed records, {len(PRIMITIVES)} reading groups")
    return output


def write_or_check(output: Path, rendered: str, check: bool) -> None:
    if check:
        if not output.is_file() or output.read_text(encoding="utf-8") != rendered:
            raise ValueError("Rust Cordis HTML API reference is stale; run build_api_reference.py")
    else:
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(rendered, encoding="utf-8", newline="\n")


STYLE = r'''
:root{color-scheme:light;--ink:#182738;--muted:#526579;--line:#dce5ed;--blue:#1759bd;--paper:#fff;--wash:#f5f8fc;--side:310px}
*{box-sizing:border-box}html{scroll-behavior:smooth;scroll-padding-top:95px}body{margin:0;color:var(--ink);background:var(--paper);font:15px/1.8 system-ui,-apple-system,"Segoe UI","Microsoft YaHei",sans-serif}a{color:var(--blue);text-decoration:none}a:hover{text-decoration:underline}button,input{font:inherit}code{font-family:"Cascadia Code",Consolas,monospace;font-size:.88em}pre{padding:18px 20px;border:1px solid var(--line);border-radius:10px;overflow:auto;background:var(--wash);font-size:14px;line-height:1.75}pre code{font-size:inherit}p{max-width:940px}h1{font-size:36px;letter-spacing:-1px;line-height:1.3;margin:12px 0 20px}h2{font-size:22px;margin:38px 0 14px;line-height:1.5}h3{line-height:1.5}.topbar{height:72px;position:fixed;inset:0 0 auto;display:flex;align-items:center;gap:24px;padding:0 28px;border-bottom:1px solid var(--line);background:#fff;z-index:20}.brand{display:flex;align-items:center;gap:11px;color:var(--ink);white-space:nowrap;font-weight:750;font-size:18px}.brand-mark{display:grid;place-items:center;width:32px;height:32px;background:var(--ink);color:#fff;border-radius:9px;font:700 16px Consolas,monospace}.version{padding:2px 8px;background:#eef3fb;border-radius:6px;color:var(--muted);font-size:12px;font-weight:500}.top-label{color:var(--muted);font-size:13px}.search-box{margin-left:auto;width:min(420px,42vw);position:relative}.search-box input{width:100%;padding:10px 46px 10px 16px;border:1px solid #cbd8e5;background:var(--wash);border-radius:9px;outline:none}.search-box input:focus{border-color:var(--blue);box-shadow:0 0 0 3px #1759bd15}.search-box kbd{position:absolute;right:13px;top:12px;font:12px/24px Consolas;color:var(--muted)}.sidebar{position:fixed;inset:72px auto 0 0;width:var(--side);overflow:auto;padding:28px 18px;border-right:1px solid var(--line);background:#fafbfd}.nav-label{font-size:11px;letter-spacing:1.8px;font-weight:700;color:#74869a;margin:24px 13px 10px}.nav-item{padding:9px 13px;display:flex;gap:12px;align-items:center;justify-content:space-between;font-size:14px;border-radius:7px;color:#3b5066;margin:3px 0}.nav-item small{font:11px Consolas;color:#7d8d9c}.nav-item:hover{background:#eef3fa;text-decoration:none}.nav-item.active{color:var(--blue);background:#e9f0fc;font-weight:650}.nav-footer{margin:28px 13px;color:var(--muted);font-size:12px}.nav-footer a{display:block;margin:8px 0}main{margin-left:var(--side);padding:116px 54px 90px;max-width:1500px}.eyebrow{font:600 12px/1.5 system-ui;color:var(--blue);letter-spacing:1px}.lead{font-size:17px;color:var(--muted);max-width:850px}.hero{padding-bottom:24px;border-bottom:1px solid var(--line)}.stats{display:flex;gap:26px;margin-top:26px;font-size:13px;color:var(--muted);flex-wrap:wrap}.stats strong{font-size:21px;color:var(--ink);padding-right:5px}.intro-note{background:#f0f5fc;border-left:3px solid #6393da;padding:14px 18px;margin:26px 0;border-radius:0 8px 8px 0}.module-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:16px;margin-top:26px}.module-tile{padding:23px;border:1px solid var(--line);border-radius:11px;color:var(--ink);transition:border-color .15s,box-shadow .15s}.module-tile:hover{border-color:#8aacd8;box-shadow:0 3px 16px #1c33550a;text-decoration:none}.tile-number{font:12px Consolas;color:#8798ad}.module-tile h3{margin:8px 0;font-size:18px}.module-tile p{font-size:13px;color:var(--muted);margin:0 0 12px}.module-tile small{font-size:12px;color:var(--blue)}.api-section-title{padding-top:24px;border-top:1px solid var(--line)}.api-card{padding:23px 0;border-bottom:1px solid var(--line);scroll-margin-top:95px;min-width:0}.api-heading{display:flex;align-items:baseline;justify-content:space-between;gap:16px;flex-wrap:wrap}.api-heading h3{margin:0;max-width:100%;overflow-wrap:anywhere;font-size:18px}.api-heading h3 a{color:var(--ink)}.source{font-size:11px;color:#657c93;overflow-wrap:anywhere}.api-card p{font-size:14px}.signature{margin:14px 0 18px;white-space:pre-wrap;overflow-wrap:anywhere;font-size:13px}.counterpart{font-size:12px!important;margin:5px 0;color:var(--muted)}.boundary{padding:12px 15px;border-radius:7px;background:#fff8ed;color:#6d542d}.feature{display:inline-block;padding:1px 8px;background:#edf6f3;color:#326454;border-radius:4px;font:11px/1.8 Consolas}.muted{color:var(--muted);font-size:13px}.examples{font-size:13px}.table-wrap{overflow:auto}table{border-collapse:collapse;width:100%;font-size:12px}th,td{border-bottom:1px solid var(--line);padding:12px;text-align:left;vertical-align:top}th{background:var(--wash)}td:first-child{min-width:210px}td code{white-space:pre-wrap;overflow-wrap:anywhere}.search-results{position:fixed;top:66px;right:28px;width:min(680px,calc(100vw - 35px));max-height:70vh;overflow:auto;background:#fff;border:1px solid var(--line);box-shadow:0 14px 45px #152a4930;border-radius:10px;z-index:30;padding:8px}.search-result{display:block;padding:12px 14px;border-radius:6px;color:var(--ink)}.search-result:hover,.search-result:focus{background:#eef3fa;text-decoration:none}.search-result code{color:var(--blue)}.search-result small{display:block;color:var(--muted);font-size:12px}.result-note{padding:12px;color:var(--muted);font-size:13px}.menu-button{display:none;border:1px solid var(--line);background:white;border-radius:6px;padding:4px 10px}.api-card:target,tr:target{background:#f0f6ff}.maintenance{padding-top:35px;margin-top:40px;border-top:1px solid var(--line)}[hidden]{display:none!important}:focus-visible{outline:2px solid var(--blue);outline-offset:4px}
.primitive-nav{margin:3px 0}.primitive-nav>summary{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:10px 13px;cursor:pointer;list-style:none;color:#3b5066;border-radius:7px;font:14px/1.7 "Cascadia Code",Consolas,monospace;overflow-wrap:anywhere}.primitive-nav>summary::-webkit-details-marker{display:none}.primitive-nav>summary::after{content:"›";font:20px/1 system-ui;color:#7d8d9c;flex-shrink:0;transition:transform .15s}.primitive-nav[open]>summary::after{transform:rotate(90deg)}.primitive-nav>summary:hover{background:#eef3fa}.primitive-nav.active>summary{color:var(--blue);background:#e9f0fc;font-weight:650}.module-nav{margin:3px 0 10px 20px;padding-left:8px;border-left:1px solid var(--line)}.module-nav .nav-item{font-size:12px;line-height:1.7;padding:7px 12px;overflow-wrap:anywhere}h2[id]{scroll-margin-top:95px}
.module-links{padding:0;margin:16px 0 0;list-style:none}.module-links li{padding:9px 0;border-top:1px solid var(--line)}.module-links a{display:block;overflow-wrap:anywhere;font:13px/1.8 "Cascadia Code",Consolas,monospace}.module-links small{display:block;font:11px/1.7 system-ui;color:var(--muted)}.module-kind{display:inline-block;font:12px/1.8 system-ui;color:var(--muted);background:var(--wash);padding:3px 10px;border:1px solid var(--line);border-radius:5px}
.guide-operations{padding-left:22px;max-width:940px}.guide-operations li{padding:8px 0}.guide-operations li p{margin:5px 0 0}.guide-details{max-width:940px;margin:24px 0;padding:14px 18px;border:1px solid var(--line);border-radius:8px;background:var(--wash)}.guide-details>summary{cursor:pointer;color:var(--muted);font-size:13px}.guide-details p{font-size:14px}
.topic-nav>summary{cursor:pointer;list-style:none;padding:7px 10px;color:#526579;font-size:13px;line-height:1.7}.topic-nav>summary::-webkit-details-marker{display:none}.topic-nav>summary::before{content:"›";display:inline-block;margin-right:8px;transition:transform .15s}.topic-nav[open]>summary::before{transform:rotate(90deg)}.topic-nav.active>summary{color:var(--blue);font-weight:650}.lesson-nav{padding-left:9px;margin-left:9px;border-left:1px solid var(--line)}.lesson{padding-top:24px;margin-top:30px;border-top:1px solid var(--line);scroll-margin-top:90px}.lesson h2{margin-top:8px}.lesson h3{font-size:15px;margin-top:24px}.guide-refs{font-size:12px;color:var(--muted);overflow-wrap:anywhere}.reference-group{margin-top:40px}.reference-group>summary,.maintenance>summary{cursor:pointer;font-weight:650;padding:12px 0}.example-code{font-size:13px}
.lesson,.api-card{scroll-margin-top:0}.example-code{white-space:pre-wrap;overflow-wrap:anywhere}
@media(min-width:1600px){main{padding-right:90px}}@media(max-width:1050px){:root{--side:238px}main{padding-left:30px;padding-right:30px}.top-label{display:none}.module-grid{grid-template-columns:1fr}.brand{font-size:16px}}@media(max-width:720px){:root{--side:260px}.topbar{height:64px;padding:0 14px;gap:10px}.brand{font-size:14px;gap:7px}.brand-mark{width:27px;height:27px}.version{display:none}.search-box{width:auto;flex:1;min-width:0}.search-box input{font-size:12px;padding:9px 10px}.search-box kbd{display:none}.menu-button{display:block}.sidebar{top:64px;z-index:15;box-shadow:8px 0 25px #18334f15}.sidebar.closed{display:none}main{margin-left:0;padding:94px 20px 60px}h1{font-size:29px}.lead{font-size:15px}.api-heading h3{font-size:16px}.search-results{right:10px;top:62px}.stats{gap:14px}}
body{overflow-wrap:anywhere}.top-nav{display:flex;gap:6px;align-items:center;white-space:nowrap}.top-nav a{font-size:13px;padding:6px 11px;border:1px solid var(--line);border-radius:7px;color:var(--muted)}.top-nav a.active{background:#e9f0fc;border-color:#cbdcf5;color:var(--blue);font-weight:650}.tutorial-nav .nav-item{font-size:13px;line-height:1.65;justify-content:flex-start}.tutorial-nav .depth-3{margin-left:14px;font-size:12px}.tutorial-content [id]{scroll-margin-top:0}.tutorial-content pre{font-size:13px;white-space:pre-wrap;overflow-wrap:anywhere}.tutorial-content h2{padding-top:22px;border-top:1px solid var(--line)}
@media(max-width:720px){html{scroll-padding-top:120px}.topbar{height:104px;flex-wrap:wrap;align-content:center;row-gap:4px}.menu-button{order:1}.brand{order:2}.search-box{order:3}.top-nav{order:4;width:100%;justify-content:center}.top-nav a{padding:3px 16px;font-size:12px}.sidebar{top:104px}main{padding-top:130px}.search-results{top:100px}}
@media print{.topbar,.sidebar,.search-results{display:none!important}main{margin:0;padding:0;max-width:none}.module-page[hidden],#overview[hidden]{display:block!important}.module-grid{display:none}.api-card{break-inside:avoid}pre{white-space:pre-wrap}.api-heading .source{display:none}}
'''

TEMPLATE = '''<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="description" content="Rust Cordis API 参考：按模块枚举 API，逐项查看签名、用途和行为边界；用法与教程作为辅助阅读。">
<title>Rust Cordis · API 参考</title><style>{{STYLE}}</style></head><body>
<header class="topbar"><button class="menu-button" id="menu" aria-label="切换导航" aria-expanded="false">☰</button>
<a class="brand" href="#overview"><span class="brand-mark">rc</span>Rust Cordis<span class="version">{{VERSION}}</span></a>
<nav class="top-nav" id="top-nav" aria-label="Documentation"><a href="#overview" data-view="overview">API 参考</a><a href="#tutorial" data-view="tutorial">教程</a></nav><div class="search-box"><label for="search" class="visually-hidden" hidden>搜索 API</label>
<input id="search" type="search" aria-label="搜索 API 名称或用途" placeholder="搜索原语、API 或用途…" aria-controls="search-results" autocomplete="off"><kbd>/</kbd></div></header>
<aside class="sidebar closed" id="sidebar"><div class="nav-label" id="nav-label">Primitives</div>
<nav id="api-nav" aria-label="Primitives">{{NAV}}</nav><nav id="tutorial-nav" class="tutorial-nav" aria-label="Tutorial" hidden>{{TUTORIAL_NAV}}</nav></aside>
<div class="search-results" id="search-results" role="region" aria-label="搜索结果" hidden></div>
<main id="main"><section id="overview" data-page="overview"><div class="hero"><div class="eyebrow">RUST CORDIS / API REFERENCE</div>
<h1>Rust Cordis API 参考</h1><p class="lead">按模块枚举插件作者使用的类型、方法、字段和枚举值。先找到具体 API，再查看完整签名、用途和行为边界。</p>
<div class="stats"><span><strong>{{PRIMITIVE_COUNT}}</strong> 模块组</span><span><strong>{{COUNT}}</strong> API 条目</span><span><strong>{{METHOD_COUNT}}</strong> 方法与函数</span></div></div>
<div class="intro-note">API 参考面向编写插件的开发者，逐项说明接口怎样使用。LLD 解释框架架构与实现机制；两份文档各自对照源码维护。</div>
<h2>查找 API</h2><p>从下面或左侧选择模块，先查看 API 列表，再点击名称跳到逐项介绍。签名给出参数、返回类型和泛型约束；条目说明接口行为、错误和资源寿命。字段、枚举值与关联项同时列出各自声明。</p>
<p>搜索支持 Rust 名称、用途和已确认的 TS 名称，结果优先显示 API。组合用法与最小例子位于各模块的「用法说明与完整示例」，首次学习可以打开顶部教程。</p>
<p>接口旁的「对应 ctx.on()」等链接指向固定版本 <code>@deepseek-ai/cordis 4.0.5</code> 的源码，只说明功能用途的对应关系；时序、返回值及清理差异会在行为边界中解释。没有明确对应项的 Rust API 不显示 TS 标签。</p>
<div class="module-grid">{{OVERVIEW}}</div>
<details class="maintenance" id="maintenance"><summary>Documentation Maintenance</summary><p><a href="../cordis-followups.md">已知边界 ↗</a> · <a href="../cordis-plugin-guide.md#设计与契约">设计与契约 ↗</a></p><p>Rust 源码定义签名；已有逐 API 审查规则定义方法行为和差异；<code>api_reference_content.py</code> 维护作者导读、受众归属和明确的 TS 链接。宿主启动、Loader 内部接线及底层目录反射不进入作者正文和搜索；完整 AST 和审查记录继续保留。本 HTML 是生成结果，不手工修改。</p>
<p>源码变化后，先检查实现与受影响测试，再更新既有源码审查记录、提取 AST 并更新行为说明。新增或删除接口、过期源码快照、遗漏模块、无效 TS 对应、版本变化或 HTML 未重新生成都会使检查失败。自然语言导读仍需维护者审阅，生成器不会自动认定新实现正确。</p>
<pre><code>cargo run --locked --manifest-path scripts/rust_api_inventory/Cargo.toml -- .
python -B scripts/cordis_api_audit/build_native_review.py
python -B scripts/cordis_api_audit/build_api_reference.py
python -B scripts/cordis_api_audit/build_api_reference.py --check</code></pre>
<p class="muted">在仓库根目录运行；Windows 先执行开发环境脚本。最小代码来自 <code>crates/cordis/cordis-rs/examples/plugin_author.rs</code> 的具名片段，CI 编译并运行完整示例。普通网页无需网络、服务器或前端构建即可阅读。</p></details></section>
{{SECTIONS}}{{TUTORIAL}}</main><script id="search-data" type="application/json">{{SEARCH_DATA}}</script><script>{{SCRIPT}}</script></body></html>
'''

SCRIPT = r'''
(function(){
  'use strict';
  var rows=JSON.parse(document.getElementById('search-data').textContent);
  var input=document.getElementById('search'), results=document.getElementById('search-results');
  var sidebar=document.getElementById('sidebar'), menu=document.getElementById('menu');
  var pages=Array.from(document.querySelectorAll('[data-page]'));
  var byId=new Map(rows.map(function(row){return [row.anchor,row];}));
  function route(){
    var hash='';try{hash=decodeURIComponent(location.hash.slice(1));}catch(_){}
    var row=byId.get(hash);
    var target=document.getElementById(hash), page=target&&target.closest('[data-page]');
    var module=row?row.module:(page?page.dataset.page:'overview');
    if(!pages.some(function(page){return page.dataset.page===module;})) module='overview';
    pages.forEach(function(page){page.hidden=page.dataset.page!==module;});
    var tutorial=module==='tutorial';
    document.getElementById('api-nav').hidden=tutorial;
    document.getElementById('tutorial-nav').hidden=!tutorial;
    document.getElementById('nav-label').textContent=tutorial?'Tutorial':'Primitives';
    document.querySelectorAll('[data-view]').forEach(function(link){
      var active=link.dataset.view===(tutorial?'tutorial':'overview');link.classList.toggle('active',active);
      if(active)link.setAttribute('aria-current','page');else link.removeAttribute('aria-current');
    });
    var lesson=row&&row.kind==='guide'?row.guide:
      (target&&target.closest('.lesson')?target.closest('.lesson').id:'reference-'+module);
    document.querySelectorAll('.module-nav .nav-item').forEach(function(link){
      var active=link.getAttribute('href')==='#'+lesson;
      link.classList.toggle('active',active);
      if(active)link.setAttribute('aria-current','location');else link.removeAttribute('aria-current');
    });
    document.querySelectorAll('.topic-nav,[data-primitive]').forEach(function(group){
      var active=!!group.querySelector('.nav-item.active');group.classList.toggle('active',active);
      if(active)group.open=true;
    });
    document.querySelectorAll('[data-tutorial]').forEach(function(link){
      var active=tutorial&&link.getAttribute('href')==='#'+hash;link.classList.toggle('active',active);
      if(active)link.setAttribute('aria-current','location');else link.removeAttribute('aria-current');
    });
    var currentLink=document.querySelector('.nav-item.active');
    if(currentLink){var item=currentLink.getBoundingClientRect(),panel=sidebar.getBoundingClientRect();
      if(item.top<panel.top+16||item.bottom>panel.bottom-16)sidebar.scrollTop+=item.top-panel.top-panel.height/3;
    }
    for(var ancestor=target;ancestor;ancestor=ancestor.parentElement){if(ancestor.tagName==='DETAILS')ancestor.open=true;}
    results.hidden=true; sidebar.classList.add('closed'); menu.setAttribute('aria-expanded','false');
    var currentPage=pages.find(function(page){return page.dataset.page===module;});
    document.title=(module==='overview'?'Rust Cordis':currentPage.querySelector('h1').textContent)+(tutorial?' · Tutorial':' · API 参考');
    requestAnimationFrame(function(){var target=document.getElementById(hash);if(target)target.scrollIntoView({block:'start'});else window.scrollTo(0,0);});
  }
  function search(){
    var query=input.value.trim().toLowerCase();results.replaceChildren();
    if(!query){results.hidden=true;return;}
    var terms=query.split(/\s+/), found=rows.filter(function(row){
      var value=(row.id+' '+row.title+' '+row.text+' '+row.aliases).toLowerCase();return terms.every(function(term){return value.includes(term);});
    }).sort(function(a,b){return Number(b.id.toLowerCase()===query)-Number(a.id.toLowerCase()===query)||Number(b.id.toLowerCase().includes(query))-Number(a.id.toLowerCase().includes(query))||Number(b.kind==='api')-Number(a.kind==='api')||a.id.localeCompare(b.id);});
    var note=document.createElement('div');note.className='result-note';note.textContent=found.length?'找到 '+found.length+' 项，显示前 '+Math.min(40,found.length)+' 项':'没有找到匹配的 API';results.append(note);
    found.slice(0,40).forEach(function(row){
      var link=document.createElement('a');link.className='search-result';link.href='#'+row.anchor;
      var code=document.createElement('code');code.textContent=row.id;
      var detail=document.createElement('small');detail.textContent=row.title+' · '+row.text.slice(0,100);
      link.append(code,detail);link.addEventListener('click',function(){if(location.hash==='#'+row.anchor)route();results.hidden=true;});results.append(link);
    });results.hidden=false;
  }
  input.addEventListener('input',search);input.addEventListener('focus',function(){if(input.value.trim())search();});
  input.addEventListener('keydown',function(event){if(event.key==='ArrowDown'){event.preventDefault();var first=results.querySelector('a');if(first)first.focus();}});
  document.addEventListener('keydown',function(event){
    if(event.key==='Escape'){results.hidden=true;input.blur();}
    if(event.key==='/'&&!['INPUT','TEXTAREA'].includes(document.activeElement.tagName)){event.preventDefault();input.focus();}
  });
  document.addEventListener('click',function(event){if(!results.contains(event.target)&&event.target!==input)results.hidden=true;});
  menu.addEventListener('click',function(){var closed=sidebar.classList.toggle('closed');menu.setAttribute('aria-expanded',String(!closed));});
  sidebar.addEventListener('click',function(event){var link=event.target.closest('a.nav-item');if(link&&link.hash===location.hash)route();});
  document.getElementById('top-nav').addEventListener('click',function(event){var link=event.target.closest('a');if(link&&link.hash===location.hash)route();});
  window.addEventListener('hashchange',route);route();
})();
'''


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the committed HTML differs")
    parser.add_argument("--work-dir", type=Path, help="retain intermediate data in ignored tmp/target or outside the checkout")
    try:
        args = parser.parse_args()
        build(check=args.check, work_dir=args.work_dir)
    except (ValueError, OSError, KeyError, subprocess.CalledProcessError) as error:
        print(f"API reference: {error}", file=sys.stderr)
        raise SystemExit(1)
