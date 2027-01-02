"""The routectl binary a run tests: resolved, hashed and copied into the run dir.

Stdlib only. The binary is resolved exactly as run_capture.sh resolves it
(ROUTECTL_BIN when set and non-empty, else <repo>/target/release/routectl)
and opened once. snapshot() copies it through that one descriptor to
<report-dir>/routectl.bin (mode 0500) while hashing the bytes it copies, so
the bytes hashed are the bytes every cell mounts; a rebuild of the source
during the run cannot reach a cell. digest() hashes the same way and copies
nothing.

  resolve(environ, repo) -> str            the source path
  digest(path) -> str                      sha256 hex of the binary
  snapshot(path, report_dir, expected) -> str
                                           the snapshot path; refused (and
                                           nothing left behind) on mismatch
  BinaryRefused                            missing, not a regular file, over
                                           MAX_BINARY_BYTES, or a mismatch
"""

from __future__ import annotations

import hashlib
import os
import stat
from typing import Callable, Dict, Optional

BINARY_ENV = "ROUTECTL_BIN"
SNAPSHOT_NAME = "routectl.bin"
SNAPSHOT_MODE = 0o500
# A release build is about 34 MB on Linux x86_64; the cap bounds what each run
# dir holds.
MAX_BINARY_BYTES = 256 * 1024 * 1024
_CHUNK = 1024 * 1024


class BinaryRefused(Exception):
    pass


def resolve(environ: Dict[str, str], repo: str) -> str:
    return environ.get(BINARY_ENV) or os.path.join(repo, "target", "release", "routectl")


def _open_source(path: str) -> int:
    # O_NONBLOCK: a FIFO at the path must be refused, not waited on.
    flags = os.O_RDONLY | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        raise BinaryRefused(f"the routectl binary {path!r} cannot be opened: {exc.strerror}") from None
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise BinaryRefused(f"the routectl binary {path!r} is not a regular file")
        if info.st_size > MAX_BINARY_BYTES:
            raise BinaryRefused(f"the routectl binary {path!r} is over {MAX_BINARY_BYTES} bytes")
    except BaseException:
        os.close(fd)
        raise
    return fd


def _stream(path: str, sink: Optional[Callable[[bytes], None]]) -> str:
    """Read the binary once through one descriptor, passing each chunk to
    `sink`, and return the sha256 of exactly the bytes passed."""
    fd = _open_source(path)
    digest = hashlib.sha256()
    total = 0
    try:
        while True:
            try:
                chunk = os.read(fd, _CHUNK)
            except OSError as exc:
                raise BinaryRefused(f"the routectl binary {path!r} cannot be read: {exc.strerror}") from None
            if not chunk:
                return digest.hexdigest()
            total += len(chunk)
            # The file can grow after the fstat check; the bytes read are what count.
            if total > MAX_BINARY_BYTES:
                raise BinaryRefused(f"the routectl binary {path!r} is over {MAX_BINARY_BYTES} bytes")
            digest.update(chunk)
            if sink is not None:
                sink(chunk)
    finally:
        os.close(fd)


def digest(path: str) -> str:
    return _stream(path, None)


def _write_all(fd: int, chunk: bytes) -> None:
    view = memoryview(chunk)
    while view:
        view = view[os.write(fd, view):]


def snapshot(path: str, report_dir: str, expected: str) -> str:
    """Copy the binary to <report_dir>/routectl.bin and return that path,
    or raise BinaryRefused leaving no snapshot when it cannot be read or
    its sha256 is not `expected`. An existing snapshot is never replaced."""
    dest = os.path.join(report_dir, SNAPSHOT_NAME)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
    out = os.open(dest, flags, 0o600)
    kept = False
    try:
        actual = _stream(path, lambda chunk: _write_all(out, chunk))
        if actual != expected:
            raise BinaryRefused(f"the routectl binary {path!r} has sha256 {actual}, not --binary-sha256 {expected}")
        os.fchmod(out, SNAPSHOT_MODE)
        kept = True
    finally:
        os.close(out)
        if not kept:
            os.unlink(dest)
    return dest
