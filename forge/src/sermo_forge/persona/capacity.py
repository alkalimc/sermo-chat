"""One process-independent request budget for the local Forge installation."""

import time
from collections.abc import Iterator
from contextlib import contextmanager

from filelock import FileLock, Timeout

from .endpoints import sermo_home

MAX_JOBS = 5


def try_slot() -> FileLock | None:
    """Claim one OS lock, automatically released even when a worker is killed."""
    root = sermo_home() / ".state" / "persona"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    for index in range(MAX_JOBS):
        slot = FileLock(root / f"{index}.lock")
        try:
            slot.acquire(blocking=False)
        except Timeout:
            continue
        return slot
    return None


@contextmanager
def request_slot() -> Iterator[None]:
    """Wait outside the network client. Backoff and local assembly need no slot."""
    while (slot := try_slot()) is None:
        time.sleep(0.25)
    try:
        yield
    finally:
        slot.release()
