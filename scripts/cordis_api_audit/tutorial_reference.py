"""Render the repository tutorial's Markdown blocks without runtime dependencies.

The source guide uses headings, paragraphs, fenced code, flat lists and tables.
Keep its relative links tied to the source file, and reject broken references.
"""
from __future__ import annotations

import html
import os
from pathlib import Path
import re
import textwrap
from urllib.parse import unquote, urlsplit

SOURCE = "docs/rust-cordis-tutorial.md"
OUTPUT = "docs/rust-cordis-api/index.html"
EXAMPLES = {
    "core": "crates/cordis/cordis-rs/examples/cordis_tutorial.rs",
    "tools": "crates/core/plugins/tools-and-extensions/tool-execution/examples/cordis_tutorial.rs",
}


def example_region(source: str, region: str) -> str:
    start = re.compile(r"^[ \t]*// tutorial:start " + re.escape(region) + r"[ \t]*$", re.MULTILINE)
    end = re.compile(r"^[ \t]*// tutorial:end " + re.escape(region) + r"[ \t]*$", re.MULTILINE)
    starts, ends = list(start.finditer(source)), list(end.finditer(source))
    if len(starts) != 1 or len(ends) != 1 or starts[0].end() >= ends[0].start():
        raise ValueError(f"Missing or ambiguous tutorial example: {region}")
    return textwrap.dedent(source[starts[0].end():ends[0].start()]).strip()


def expand_examples(source: str, root: Path) -> str:
    pattern = re.compile(r"^<!-- tutorial:snippet ([a-z]+):([a-z0-9-]+) -->$", re.MULTILINE)
    loaded = {}

    def include(match: re.Match) -> str:
        name, region = match.groups()
        if name not in EXAMPLES:
            raise ValueError(f"Unknown tutorial example source: {name}")
        path = root / EXAMPLES[name]
        if name not in loaded:
            loaded[name] = path.read_text(encoding="utf-8")
        code = example_region(loaded[name], region)
        link = os.path.relpath(path, (root / SOURCE).parent).replace("\\", "/")
        return f"```rust\n{code}\n```\n\n[完整源码：{path.name}]({link})"

    result = pattern.sub(include, source)
    if "<!-- tutorial:snippet" in result:
        raise ValueError("Malformed tutorial example directive")
    return result


def heading_id(text: str) -> str:
    plain = re.sub(r"[`*]", "", text).lower()
    return "tutorial-" + re.sub(r"\s+", "-", re.sub(r"[^\w\s-]", "", plain)).strip("-")


def inline(text: str, rewrite) -> str:
    tokens = re.compile(r"`([^`]+)`|\[([^\]]+)\]\(([^)]+)\)|\*\*(.+?)\*\*|\*([^*]+)\*")
    result, previous = [], 0
    for match in tokens.finditer(text):
        result.append(html.escape(text[previous:match.start()]))
        code, label, target, strong, emphasis = match.groups()
        if code is not None:
            result.append("<code>" + html.escape(code) + "</code>")
        elif label is not None:
            result.append('<a href="' + html.escape(rewrite(target), quote=True) + '">' + inline(label, rewrite) + '</a>')
        elif strong is not None:
            result.append("<strong>" + inline(strong, rewrite) + "</strong>")
        else:
            result.append("<em>" + inline(emphasis, rewrite) + "</em>")
        previous = match.end()
    result.append(html.escape(text[previous:]))
    return "".join(result)


def table_cells(line: str) -> list[str]:
    # Pipes within inline code do not introduce another table column.
    value = line.strip().strip("|")
    cells, current, quoted = [], [], False
    for char in value:
        if char == "`":
            quoted = not quoted
        if char == "|" and not quoted:
            cells.append("".join(current).strip())
            current = []
        else:
            current.append(char)
    cells.append("".join(current).strip())
    return cells


def markdown(source: str, rewrite=lambda value: value) -> tuple[str, list[tuple[int, str, str]]]:
    lines, result, headings = source.splitlines(), [], []
    index, seen = 0, set()
    while index < len(lines):
        line = lines[index]
        if not line.strip():
            index += 1
            continue
        fence = re.fullmatch(r"```([\w-]*)\s*", line)
        if fence:
            index += 1
            code = []
            while index < len(lines) and lines[index].strip() != "```":
                code.append(lines[index])
                index += 1
            if index == len(lines):
                raise ValueError("Unclosed tutorial code fence")
            result.append('<pre><code class="language-' + html.escape(fence[1]) + '">' +
                          html.escape("\n".join(code)) + '</code></pre>')
            index += 1
            continue
        heading = re.fullmatch(r"(#{1,6})\s+(.+)", line)
        if heading:
            level, title = len(heading[1]), heading[2]
            identity = heading_id(title)
            if identity in seen:
                raise ValueError(f"Duplicate tutorial heading: {title}")
            seen.add(identity)
            headings.append((level, title, identity))
            result.append(f'<h{level} id="{identity}">' + inline(title, rewrite) + f'</h{level}>')
            index += 1
            continue
        if index + 1 < len(lines) and "|" in line and all(
                re.fullmatch(r":?-{3,}:?", cell) for cell in table_cells(lines[index + 1])):
            headers = table_cells(line)
            result.append('<div class="table-wrap"><table><thead><tr>' +
                          "".join('<th>' + inline(cell, rewrite) + '</th>' for cell in headers) +
                          '</tr></thead><tbody>')
            index += 2
            while index < len(lines) and lines[index].strip().startswith("|"):
                cells = table_cells(lines[index])
                if len(cells) != len(headers):
                    raise ValueError("Inconsistent tutorial table columns")
                result.append('<tr>' + "".join('<td>' + inline(cell, rewrite) + '</td>' for cell in cells) + '</tr>')
                index += 1
            result.append('</tbody></table></div>')
            continue
        item = re.match(r"^(?:[-*+] |\d+\. )(.+)", line)
        if item:
            ordered = line[0].isdigit()
            tag, pattern = ("ol", r"^\d+\. (.+)") if ordered else ("ul", r"^[-*+] (.+)")
            result.append(f'<{tag}>')
            while index < len(lines):
                match = re.match(pattern, lines[index])
                if not match:
                    break
                result.append('<li>' + inline(match[1], rewrite) + '</li>')
                index += 1
            result.append(f'</{tag}>')
            continue
        paragraph = [line]
        index += 1
        while index < len(lines) and lines[index].strip() and not re.match(r"^(?:#|```|[-*+] |\d+\. |\|)", lines[index]):
            paragraph.append(lines[index])
            index += 1
        result.append('<p>' + inline(" ".join(paragraph), rewrite) + '</p>')
    return "\n".join(result), headings


def render_tutorial(root: Path) -> tuple[str, str]:
    # Keep both sides of relative links on the same side of Windows junctions.
    root = root.resolve()
    source = root / SOURCE
    output = root / OUTPUT

    def rewrite(value: str) -> str:
        target = urlsplit(value)
        if target.scheme:
            if target.scheme not in {"https", "http", "mailto"}:
                raise ValueError(f"Unsupported tutorial link scheme: {target.scheme}")
            return value
        path = (source.parent / unquote(target.path)).resolve() if target.path else source.resolve()
        if not path.is_file() or not path.is_relative_to(root.resolve()):
            raise ValueError(f"Missing tutorial link: {value}")
        if path == source.resolve():
            return "#tutorial-" + unquote(target.fragment) if target.fragment else "#tutorial"
        if path == output.resolve():
            return "#" + target.fragment if target.fragment else "#overview"
        relative = os.path.relpath(path, output.parent).replace("\\", "/")
        return relative + ("#" + target.fragment if target.fragment else "")

    body, headings = markdown(expand_examples(source.read_text(encoding="utf-8"), root), rewrite)
    if not headings or headings[0][0] != 1:
        raise ValueError("Tutorial needs its source title")
    navigation = ''.join(
        f'<a class="nav-item tutorial-item depth-{level}" data-tutorial href="#{identity}">{html.escape(title)}</a>'
        for level, title, identity in headings if level in {2, 3})
    page = ('<section class="tutorial-page" id="tutorial" data-page="tutorial">'
            '<div class="eyebrow">Tutorial</div>'
            '<p class="muted"><a href="' + html.escape(os.path.relpath(source, output.parent).replace("\\", "/"), quote=True) + '">Markdown 源文 ↗</a></p>'
            '<div class="tutorial-content">' + body + '</div></section>')
    return page, navigation
