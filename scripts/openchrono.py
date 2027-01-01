import hashlib
import os
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

RELEASE = "https://github.com/ChronoAIProject/OpenChrono/releases/download/v0.5.7"
BINARIES = {
    "Linux-x86_64": ("openchrono-linux-x86_64", "eb9543e233b06b933bd5e28e1f8d68e277ac1b7e08b24ac7a229aa91830e3d9d"),
    "Darwin-arm64": ("openchrono-macos-aarch64", "8c5e597883ddacd0201edc5781a9976a21010a75900869fcd1b51e1014b2649f"),
}


def release(unsupported):
    system = subprocess.check_output(["uname", "-s"], text=True).strip()
    machine = subprocess.check_output(["uname", "-m"], text=True).strip()
    host = f"{system}-{machine}"
    if host not in BINARIES:
        print(f"Nothing verified: no pinned openchrono for {host}", file=sys.stderr)
        sys.exit(unsupported)
    return BINARIES[host]


def install(work):
    name, expected = release(unsupported=1)
    binary = work / "openchrono"
    download = ["curl", "--proto", "=https", "-fsSL", "--retry", "3", f"{RELEASE}/{name}", "-o", binary]
    if subprocess.run(download).returncode:
        sys.exit(f"Could not download {name}")
    if hashlib.sha256(binary.read_bytes()).hexdigest() != expected:
        sys.exit(f"Wrong SHA-256 for {name}")
    binary.chmod(0o700)
    return binary


def checkout():
    top = subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).rstrip("\n")
    if Path(top).resolve() != Path(__file__).resolve().parents[1]:
        sys.exit("The scripts must be in the top folder of their own checkout")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    changed = subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=normal"])
    if "CHECK_COMMIT" in os.environ:
        if commit != os.environ["CHECK_COMMIT"]:
            sys.exit(f"HEAD {commit} does not match CHECK_COMMIT")
        if changed:
            sys.exit("CHECK_COMMIT requires a clean tree")
    return commit, bool(changed)


def execute(command, **kwargs):
    with subprocess.Popen(command, start_new_session=True, **kwargs) as child:
        try:
            output, _ = child.communicate()
        except BaseException:
            os.killpg(child.pid, signal.SIGTERM)
            raise
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, command)
        return output


stopping = False


def interrupted(signum, frame):
    global stopping
    # A second signal must not interrupt the clean-up.
    if not stopping:
        stopping = True
        sys.exit(128 + signum)


def run(name, check):
    if len(sys.argv) != 1:
        print(f"usage: scripts/{name}", file=sys.stderr)
        sys.exit(2)
    os.chdir(Path(__file__).resolve().parents[1])
    for key in list(os.environ):
        if key.startswith("GIT_"):
            del os.environ[key]
    os.environ["GIT_NO_REPLACE_OBJECTS"] = "1"
    for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT):
        if signal.getsignal(sig) != signal.SIG_IGN:
            signal.signal(sig, interrupted)
    try:
        release(unsupported=3)
        commit, changed = checkout()
        Path("target").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir="target") as work:
            summary = check(Path(work).resolve())
        head, final_changed = checkout()
        if head != commit:
            sys.exit("HEAD changed during the check")
        tree = "changed" if changed or final_changed else "clean"
        print(f"check={name} status=passed commit={commit} tree={tree}")
        print(summary)
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError) as error:
        sys.exit(f"{name} failed: {error}")


if __name__ == "__main__":
    install(Path(sys.argv[1]))
