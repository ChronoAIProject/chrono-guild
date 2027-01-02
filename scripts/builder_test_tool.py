#!/usr/bin/python3 -I
"""Run in the verifier's place in the test image, with the same inherited filter."""

import ctypes
import errno
import os
from pathlib import Path
import resource
import socket
import subprocess
import sys
import threading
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
    denied(lambda: open("/builder", "ab"), {errno.EACCES})
    for name in ("kit.vir", "libworkflow_kit.rlib", "wasm/libworkflow_kit.rlib"):
        path = Path("/opt/workflow-kit") / name
        assert path.is_file()
        denied(lambda: path.open("ab"), {errno.EACCES})
    assert not any(Path(name).exists() for name in ("kit.rs", "state.rs", "wire.rs"))
    for pid in (1, os.getppid()):
        for name in ("environ", "mem"):
            denied(lambda: open(f"/proc/{pid}/{name}", "rb"), {errno.EACCES, errno.EPERM})
    libc = ctypes.CDLL(None, use_errno=True)
    assert libc.ptrace(-1, 0, 0, 0) == -1 and ctypes.get_errno() == errno.ENOSYS
    denied(socket.socket, {errno.ENOSYS})
    denied(socket.socketpair, {errno.ENOSYS})
    denied(lambda: os.kill(1, 0), {errno.ENOSYS})
    denied(lambda: os.kill(-1, 0), {errno.ENOSYS})
    assert int(Path("/proc/self/oom_score_adj").read_text()) == 1000
    assert resource.getrlimit(resource.RLIMIT_NPROC) == (64, 64)
    assert resource.getrlimit(resource.RLIMIT_FSIZE) == (512 << 20, 512 << 20)
    with open("/tmp/sparse", "wb") as file:
        file.truncate(512 << 20)
        denied(lambda: file.truncate((512 << 20) + 1), {errno.EFBIG})
    os.close(os.open("/dev/mqueue/left", os.O_CREAT | os.O_WRONLY, 0o600))
    Path("/tmp/outer/locked").mkdir(mode=0, parents=True)
    Path("/dev/shm/left").touch()
    Path("/tmp/left").touch()
    subprocess.Popen(["/bin/sleep", "180"], start_new_session=True, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def tasks():
    stop = threading.Event()
    try:
        for _ in range(64):
            threading.Thread(target=stop.wait).start()
    except RuntimeError:
        time.sleep(1)
    finally:
        stop.set()


def storage():
    block = bytes(1 << 20)
    for folder, count in [("/dev/shm", 48), ("/tmp", 472)]:
        with open(folder + "/space", "wb") as file:
            for _ in range(count):
                file.write(block)
    time.sleep(1)


if Path(sys.argv[0]).name == "rust-lld":
    if "// oversized" in Path("logic/contract.rs").read_text():
        Path("adapter.wasm").write_bytes(bytes(1048577))
        sys.exit(0)
elif "--version" not in sys.argv:
    source = Path("contract.rs").read_text()
    if "// check isolation" in source:
        check_isolation()
    if "// tasks" in source:
        tasks()
    if "// storage" in source:
        storage()
    if "// tool fault" in source:
        sys.exit(1)
    if "// wait" in source:
        Path("/tmp/left").touch()
        time.sleep(150)
    if "// memory" in source:
        pages = []
        for _ in range(140):
            pages.append(bytearray(16 << 20))
            time.sleep(0.01)
        time.sleep(5)

os.execv(str(Path(sys.argv[0]).resolve()) + ".real", sys.argv)
