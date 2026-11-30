"""Nonblocking, process-scoped ownership via an OS file lock."""

from contextlib import contextmanager
import errno
import os
from pathlib import Path


class ReadinessBusyError(RuntimeError):
    """A readiness run already owns the journal's writer lock."""


@contextmanager
def claim_file_lock(lock_path: Path, *, create: bool = True):
    flags = os.O_RDWR | (os.O_CREAT if create else 0)
    fd = os.open(lock_path, flags, 0o600)
    with os.fdopen(fd, "r+b") as handle:
        try:
            if os.name == "nt":
                import msvcrt

                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno in {errno.EACCES, errno.EAGAIN, errno.EDEADLK}:
                raise ReadinessBusyError("Другой USB-сценарий уже выполняется.") from exc
            raise
        yield
