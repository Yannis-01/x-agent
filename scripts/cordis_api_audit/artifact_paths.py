"""Keep generated data outside tracked source and documentation directories."""
from pathlib import Path


def intermediate_directory(root: Path, directory: Path) -> Path:
    root = root.resolve()
    directory = (root / directory).resolve()
    if directory.is_relative_to(root) and not any(
            directory.is_relative_to(root / name) for name in ('tmp', 'target')):
        raise ValueError('Intermediate data must use ignored tmp/target or an external directory')
    return directory
