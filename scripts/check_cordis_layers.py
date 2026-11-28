"""Check dependency direction for the Cordis native modules.

This is a source import guard, not a proof of behavioral correctness.
"""
from pathlib import Path
import re

root = Path(__file__).resolve().parents[1] / 'crates/cordis/cordis-rs/src'
failures = []
for path in root.rglob('*.rs'):
    relative = path.relative_to(root)
    if relative.parts[0] in {'sdk', 'compat'} or relative.name in {
        'lib.rs', 'sdk.rs', 'compat.rs', 'timer.rs', 'loader.rs'
    }:
        continue
    source = path.read_text(encoding='utf-8')
    # Comments are excluded; grouped use crate::{sdk,...} is checked too.
    source = re.sub(r'//[^\n]*|/\*.*?\*/', '', source, flags=re.S)
    if re.search(r'\bcrate\s*::\s*(sdk|compat|timer|loader)\b', source) or any(
        re.search(r'\b(sdk|compat|timer|loader)\b', group)
        for group in re.findall(r'\buse\s+crate\s*::\s*\{(.*?)\};', source, flags=re.S)
    ):
        failures.append(str(relative))
if failures:
    raise SystemExit('Native core imports a higher layer: ' + ', '.join(failures))
print('Cordis native dependency direction: OK')
