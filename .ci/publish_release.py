"""Replace a Jenkins platform directory after staging its complete release."""

import fcntl
import os
from pathlib import Path
import sys


def publish(staging, destination, *, check_existing=None):
    # dist/ is stable across publishes. Lock only the directory swap, after all copies finish.
    lock = os.open(destination.parent, os.O_RDONLY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if check_existing is not None:
            check_existing(destination)
        previous = staging / "previous"
        if destination.exists():
            destination.rename(previous)
        try:
            # rename never moves the source inside an existing directory.
            (staging / "product").rename(destination)
        except OSError:
            if previous.exists():
                previous.rename(destination)
            raise
    finally:
        os.close(lock)


if __name__ == "__main__":
    publish(Path(sys.argv[1]), Path(sys.argv[2]))
