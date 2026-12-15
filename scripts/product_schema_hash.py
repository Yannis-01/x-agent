"""计算 CodeAgent 产品定义使用的稳定 Schema hash。

产品定义与产品清单用 Schema hash 锁定契约内容。口径：

1. 递归列出 ``contracts/schemas/`` 下的全部普通文件，按相对 ``contracts/schemas/``
   的 POSIX 路径排序。
2. 每个文件先把字节中的 CRLF 归一为 LF，再取 SHA-256 小写十六进制，输出一行
   ``<相对路径>\\t<摘要>\\n``。
3. 追加一行 ``contracts/core-plugins.json\\t<ssot.sha256>\\n``，摘要取 Core 插件
   清单 ``ssot.sha256`` 的原值。
4. 对全部行按 UTF-8 编码后的字节序列取 SHA-256，小写十六进制即 Schema hash。

CRLF 归一保证 Windows（``core.autocrlf=true``）与 Linux 检出得到相同摘要；在 LF
检出上归一前后的字节一致。路径与摘要之间使用制表符，避免路径中的空格造成歧义。
"""

import argparse
import hashlib
import json
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_SCHEMAS_DIR = ROOT / "contracts" / "schemas"
DEFAULT_CATALOG = ROOT / "contracts" / "core-plugins.json"
CATALOG_LINE_PATH = "contracts/core-plugins.json"


class SchemaHashError(Exception):
    """Schema 文件或 Core 插件清单无法读取。"""


def display_path(path):
    path = Path(path)
    try:
        return path.resolve().relative_to(ROOT).as_posix()
    except ValueError:
        return path.as_posix()


def read_catalog_sha256(catalog_path=DEFAULT_CATALOG):
    """Return the ``ssot.sha256`` declared by the Core plugin catalog."""
    path = Path(catalog_path)
    try:
        document = json.loads(path.read_text(encoding="utf-8-sig"))
    except FileNotFoundError as error:
        raise SchemaHashError(f"{display_path(path)}: file not found") from error
    except OSError as error:
        raise SchemaHashError(
            f"{display_path(path)}: cannot read file: {error.strerror or error}"
        ) from error
    except UnicodeDecodeError as error:
        raise SchemaHashError(f"{display_path(path)}: file is not valid UTF-8") from error
    except json.JSONDecodeError as error:
        raise SchemaHashError(
            f"{display_path(path)}: JSON parse error at line {error.lineno}, "
            f"column {error.colno}: {error.msg}"
        ) from error

    ssot = document.get("ssot") if isinstance(document, dict) else None
    value = ssot.get("sha256") if isinstance(ssot, dict) else None
    if not isinstance(value, str) or not value.strip():
        raise SchemaHashError(f"{display_path(path)}: ssot.sha256 must be a non-empty string")
    return value


def schema_entries(schemas_dir=DEFAULT_SCHEMAS_DIR):
    """Return sorted ``(relative POSIX path, sha256)`` pairs for every schema file."""
    root = Path(schemas_dir)
    if not root.is_dir():
        raise SchemaHashError(f"{display_path(root)}: schema directory not found")

    try:
        files = [path for path in root.rglob("*") if path.is_file()]
    except OSError as error:
        raise SchemaHashError(
            f"{display_path(root)}: cannot list schema files: {error.strerror or error}"
        ) from error

    entries = []
    for path in files:
        try:
            relative = path.relative_to(root).as_posix()
            data = path.read_bytes()
        except OSError as error:
            raise SchemaHashError(
                f"{display_path(path)}: cannot read schema file: {error.strerror or error}"
            ) from error
        entries.append((relative, hashlib.sha256(data.replace(b"\r\n", b"\n")).hexdigest()))
    entries.sort(key=lambda entry: entry[0])
    return entries


def schema_hash_payload(schemas_dir=DEFAULT_SCHEMAS_DIR, catalog_sha256=None):
    """Return the UTF-8 bytes that are hashed into the Schema hash."""
    if catalog_sha256 is None:
        catalog_sha256 = read_catalog_sha256()
    lines = [f"{relative}\t{digest}\n" for relative, digest in schema_entries(schemas_dir)]
    lines.append(f"{CATALOG_LINE_PATH}\t{catalog_sha256}\n")
    return "".join(lines).encode("utf-8")


def compute_schema_hash(schemas_dir=DEFAULT_SCHEMAS_DIR, catalog_sha256=None):
    """Return the stable lowercase hexadecimal Schema hash."""
    return hashlib.sha256(schema_hash_payload(schemas_dir, catalog_sha256)).hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description="Print the CodeAgent Schema hash.")
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG,
        help="core plugin catalog JSON (default: contracts/core-plugins.json)",
    )
    args = parser.parse_args(argv)
    try:
        print(compute_schema_hash(catalog_sha256=read_catalog_sha256(args.catalog)))
    except SchemaHashError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
