"""Exclusive writer lock on the connector's state volume."""

from __future__ import annotations

import fcntl
import os
import stat
from io import FileIO
from pathlib import Path

from .observability import get_logger

log = get_logger(__name__)


class PidfileBusyError(RuntimeError):
    pass


class PidfileLock:
    def __init__(self, path: Path) -> None:
        self._path = path
        self._file: FileIO | None = None

    def acquire(self) -> None:
        self._path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(self._path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
        file = FileIO(fd, "r+")
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ValueError(f"expected a regular pidfile: {self._path}")
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise PidfileBusyError(f"connector state is in use: {self._path}") from exc
            # A PID can be reused after a crash. Only the kernel lock proves ownership.
            previous = file.read(32)
            if len(previous) == 32 or (previous.strip() and not previous.strip().isdigit()):
                raise ValueError(f"refusing to overwrite a non-pidfile: {self._path}")
            file.seek(0)
            file.truncate()
            file.write(str(os.getpid()).encode("ascii"))
        except BaseException:
            file.close()
            raise
        self._file = file
        log.info("pidfile.acquired", path=str(self._path), pid=os.getpid())

    def release(self) -> None:
        file, self._file = self._file, None
        if file is None:
            return
        try:
            # Keep the inode: a contender may already have it open.
            with file:
                file.truncate(0)
            log.info("pidfile.released", path=str(self._path), pid=os.getpid())
        except OSError as exc:
            log.warning("pidfile.release_error", error=str(exc))
