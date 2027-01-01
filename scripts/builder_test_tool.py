#!/usr/bin/python3 -I
"""Run in the verifier's place in the test image, with the same inherited filter."""

import ctypes
import errno
import os
from pathlib import Path
import socket
import subprocess
import sys
import time


def denied(operation, expected):
    try:
        operation()
    except OSError as error:
        assert error.errno in expected, error
    else:
        raise AssertionError("operation unexpectedly allowed")


def check_isolation():
    assert "BUILDER_KEY" not in os.environ
    for pid in (1, os.getppid()):
        for name in ("environ", "mem"):
            denied(lambda: open(f"/proc/{pid}/{name}", "rb"), {errno.EACCES, errno.EPERM})
    libc = ctypes.CDLL(None, use_errno=True)
    assert libc.ptrace(-1, 0, 0, 0) == -1 and ctypes.get_errno() == errno.ENOSYS
    denied(socket.socket, {errno.ENOSYS})
    denied(socket.socketpair, {errno.ENOSYS})
    denied(lambda: os.kill(1, 0), {errno.ENOSYS})
    denied(lambda: os.kill(-1, 0), {errno.ENOSYS})
    denied(lambda: open("/builder", "ab"), {errno.EACCES, errno.EROFS, errno.ETXTBSY})
    Path("/dev/shm/left").touch()
    Path("/tmp/left").touch()
    subprocess.Popen(["/bin/sleep", "180"], start_new_session=True, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


if Path(sys.argv[0]).name == "rust-lld":
    if "// oversized" in Path("logic/contract.rs").read_text():
        Path("adapter.wasm").write_bytes(bytes(1048577))
        sys.exit(0)
elif "--version" not in sys.argv:
    source = Path("contract.rs").read_text()
    if "// check isolation" in source:
        check_isolation()
    if "// tool fault" in source:
        sys.exit(1)
    if "// wait" in source:
        check_isolation()
        time.sleep(150)
    if "// memory" in source:
        pages = []
        for _ in range(140):
            pages.append(bytearray(16 << 20))
            time.sleep(0.01)
        time.sleep(5)

os.execv(str(Path(sys.argv[0]).resolve()) + ".real", sys.argv)
