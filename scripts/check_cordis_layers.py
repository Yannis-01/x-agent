"""Check dependency direction for the Cordis native modules.

This is a source import guard, not a proof of behavioral correctness.
"""
from pathlib import Path
import re

def violates_layer(source, layer):
    forbidden = {'sdk', 'compat', 'timer', 'loader'}
    # A nested Loader module may name its own layer, including visibility paths.
    # It still cannot import the authoring SDK or other optional layers.
    forbidden.discard(layer)
    names = '|'.join(sorted(forbidden))
    # Comments are excluded; grouped use crate::{sdk,...} is checked too.
    source = re.sub(r'//[^\n]*|/\*.*?\*/', '', source, flags=re.S)
    return bool(re.search(r'\bcrate\s*::\s*(' + names + r')\b', source) or any(
        re.search(r'\b(' + names + r')\b', group)
        for group in re.findall(r'\buse\s+crate\s*::\s*\{(.*?)\};', source, flags=re.S)
    ))


def main():
    root = Path(__file__).resolve().parents[1] / 'crates/cordis/cordis-rs/src'
    failures = []
    for path in root.rglob('*.rs'):
        relative = path.relative_to(root)
        if relative.parts[0] in {'sdk', 'compat'} or relative.name in {
            'lib.rs', 'sdk.rs', 'compat.rs', 'timer.rs', 'loader.rs'
        }:
            continue
        if violates_layer(path.read_text(encoding='utf-8'), relative.parts[0]):
            failures.append(str(relative))
    if failures:
        raise SystemExit('Native core imports a higher layer: ' + ', '.join(failures))
    print('Cordis native dependency direction: OK')


if __name__ == '__main__':
    main()
