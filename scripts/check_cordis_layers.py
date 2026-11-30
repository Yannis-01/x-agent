"""Check dependency direction for the Cordis native modules.

This is a source import guard, not a proof of behavioral correctness.
"""
from pathlib import Path
import re

def violates_layer(source, layer, module_path=None):
    forbidden = {'sdk', 'compat', 'timer', 'loader'} - {layer}
    module_path = list(module_path if module_path is not None else [layer])
    source = re.sub(r'//[^\n]*|/\*.*?\*/', '', source, flags=re.S)
    def resolves(path):
        parts = re.findall(r'[A-Za-z_][A-Za-z_0-9]*', path.split(' as ')[0])
        if not parts or parts[0] not in {'crate', 'self', 'super'}:
            return False
        current = [] if parts[0] == 'crate' else module_path.copy()
        if parts[0] == 'super':
            if not current: return False
            current.pop()
        for part in parts[1:]:
            if part == 'super':
                if not current: return False
                current.pop()
            elif part != 'self': current.append(part)
        return bool(current and current[0] in forbidden)
    def paths(tree, prefix=''):
        # Expand use trees at every nesting level, including super::{sdk,...}.
        depth = 0
        start = 0
        pieces = []
        for index, char in enumerate(tree):
            depth += (char == '{') - (char == '}')
            if char == ',' and depth == 0:
                pieces.append(tree[start:index]); start = index + 1
        pieces.append(tree[start:])
        for piece in pieces:
            if '{' in piece:
                head, tail = piece.split('{', 1)
                yield from paths(tail.rsplit('}', 1)[0], prefix + head)
            else: yield prefix + piece.strip()
    if any(resolves(path) for tree in re.findall(r'\buse\s+(.*?);', source, flags=re.S) for path in paths(tree)):
        return True
    return any(resolves(path) for path in re.findall(r'\b(?:crate|self|super)\s*::\s*(?:[A-Za-z_][A-Za-z_0-9]*\s*::\s*)*[A-Za-z_][A-Za-z_0-9]*', source))


def main():
    root = Path(__file__).resolve().parents[1] / 'crates/cordis/cordis-rs/src'
    failures = []
    for path in root.rglob('*.rs'):
        relative = path.relative_to(root)
        if relative.parts[0] in {'sdk', 'compat'} or relative.name in {
            'lib.rs', 'sdk.rs', 'compat.rs', 'timer.rs', 'loader.rs'
        }:
            continue
        module_path = list(relative.with_suffix('').parts)
        if module_path[-1] == 'mod': module_path.pop()
        if violates_layer(path.read_text(encoding='utf-8'), relative.parts[0], module_path):
            failures.append(str(relative))
    if failures:
        raise SystemExit('Native core imports a higher layer: ' + ', '.join(failures))
    print('Cordis native dependency direction: OK')


if __name__ == '__main__':
    main()
