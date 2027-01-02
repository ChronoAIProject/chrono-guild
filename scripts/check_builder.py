"""Exercise the image as an author and a mutually authenticated client."""

import base64
import contextlib
import hashlib
from http.client import HTTPConnection, HTTPSConnection, RemoteDisconnected
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import time

from builder_cases import CHANGES, costly

IMAGE, COMMIT = sys.argv[1:]
BASE_OPTIONS = ["--cpus", "2", "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "--memory", "3g"]
OPTIONS = [*BASE_OPTIONS, "--tmpfs", "/tmp:size=512m"]
TEXT = Path("contracts/built-in/write-a-text")
SMALL = Path("contracts/builder/tests/small")


def docker(*args, **kw):
    return subprocess.check_output(["docker", *args], text=True, **kw).strip()


def certificates(folder):
    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=folder, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL)
    for issuer in ("ca", "other"):
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", f"/CN={issuer}",
                "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "subjectKeyIdentifier=hash",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", issuer + ".key", "-out", issuer + ".pem")
    for serial, name in enumerate(("server", "client", "wrong", "expired"), 1):
        issuer = "other" if name == "wrong" else "ca"
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
                "-keyout", name + ".key", "-out", name + ".csr")
        ext = "subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth" if name == "server" else "extendedKeyUsage=clientAuth"
        (folder / "ext").write_text(ext + "\nauthorityKeyIdentifier=keyid:always\n")
        if name == "expired":
            (folder / "index").touch()
            (folder / "serial").write_text("04\n")
            (folder / "ca.conf").write_text("""[ca]
default_ca=local
[local]
database=index
serial=serial
new_certs_dir=.
certificate=ca.pem
private_key=ca.key
default_md=sha256
policy=names
[names]
commonName=supplied
""")
            openssl("ca", "-batch", "-config", "ca.conf", "-startdate", "200101000000Z", "-enddate",
                    "200102000000Z", "-in", "expired.csr", "-notext", "-out", "expired.pem")
            continue
        openssl("x509", "-req", "-in", name + ".csr", "-CA", issuer + ".pem", "-CAkey", issuer + ".key",
                "-set_serial", str(serial), "-days", "2",
                "-extfile", "ext", "-out", name + ".pem")


def eventually(check, seconds=10):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        if check():
            return
        time.sleep(0.1)
    raise AssertionError("condition did not become true")


def watch_memory(container):
    # The cgroup disappears on exit. Keep its last counters outside the builder's memory and PID limits.
    driver = docker("info", "--format", "{{.CgroupDriver}}")
    group = f"system.slice/docker-{container}.scope" if driver == "systemd" else f"docker/{container}"
    mount = f"type=bind,source=/sys/fs/cgroup/{group}/memory.events,target=/events,readonly"
    return subprocess.Popen(["docker", "run", "--rm", "-i", "--network", "none", "--read-only", "--cap-drop", "ALL",
                             "--security-opt", "no-new-privileges", "--user", "65532:65532", "--mount", mount,
                             "--entrypoint", "python3", IMAGE, "-c", """
import select
with open("/events") as events:
    poll = select.poll()
    poll.register(0, select.POLLIN)
    poll.register(events, select.POLLPRI)
    last = events.read()
    while poll.poll()[0][0] == events.fileno():
        try:
            events.seek(0)
            last = events.read()
        except OSError:
            break
    print(" ".join(last.splitlines()))
"""], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


class Service:
    def __init__(self, container, folder):
        self.container = container
        self.folder = folder
        self.memory = None

    def get(self, path):
        conn = HTTPConnection("127.0.0.1", self.admin, timeout=2)
        try:
            conn.request("GET", path)
            response = conn.getresponse()
            return response.status, response.read().decode()
        except OSError:
            return 0, ""
        finally:
            conn.close()

    def ready(self):
        self.memory = watch_memory(self.container)
        self.port, self.admin = [int(docker("port", self.container, str(p)).split(":")[-1]) for p in (8443, 9090)]
        eventually(lambda: self.get("/alive")[0] == 200, 30)
        assert self.get("/ready")[0] == 503
        eventually(lambda: self.get("/ready")[0] == 200, 100)

    def report(self):
        events = self.memory.communicate()[0].strip() if self.memory else ""
        state = "{{.State.Status}} ExitCode={{.State.ExitCode}} OOMKilled={{.State.OOMKilled}}"
        print("builder", docker("inspect", "-f", state, self.container), "memory.events", events or "unavailable")

    def connection(self, cert="client"):
        ctx = ssl.create_default_context(cafile=str(self.folder / "ca.pem"))
        if cert:
            ctx.load_cert_chain(self.folder / (cert + ".pem"), self.folder / (cert + ".key"))
        return HTTPSConnection("127.0.0.1", self.port, context=ctx, timeout=100)

    def post(self, source, path=TEXT, cert="client"):
        conn = self.connection(cert)
        body = dict(attempt_id="case-1", outline=(path / "outline.json").read_text(), source=source)
        conn.request("POST", "/v1/builds", json.dumps(body), {"Content-Type": "application/json"})
        return conn.getresponse()

    def accepted(self, source, path=TEXT):
        response = self.post(source, path)
        assert response.status == 200, response.status
        assert json.loads(response.readline()) == dict(accepted=True, attempt_id="case-1", image_id=COMMIT)
        return response

    def build(self, source, outcome, path=TEXT):
        response = self.accepted(source, path)
        line = json.loads(response.readline())
        assert response.read() == b""
        assert line["image_id"] == COMMIT and line["attempt_id"] == "case-1"
        assert line["outcome"] == outcome, (outcome, line["outcome"], line.get("refusal", {}).get("problems"))
        assert ("module" in line) == (outcome == "built")
        assert "source" not in line.get("record", {}) and "source" not in line.get("refusal", {})
        if outcome == "refused":
            problem = line["refusal"]["problems"][0]
            assert problem["file"] and problem["line"] >= 1 and problem["column"] >= 1
        return line

    def clean(self):
        processes = docker("top", self.container, "-eo", "pid").splitlines()
        if len(processes) != 2:
            return False
        return all(not docker("exec", self.container, "ls", "-A", folder)
                   for folder in ("/tmp", "/dev/shm", "/dev/mqueue"))


@contextlib.contextmanager
def serve(image, folder, options=OPTIONS):
    env = dict(os.environ, BUILDER_KEY=(folder / "server.key").read_text())
    container = docker("run", "-d", *options, "-p", "127.0.0.1::8443", "-p", "127.0.0.1::9090",
                       "-v", f"{folder}/ca.pem:/certs/ca.pem:ro", "-v", f"{folder}/server.pem:/certs/server.pem:ro",
                       "-e", "BUILDER_KEY", image, "serve", env=env)
    service = Service(container, folder)
    try:
        service.ready()
        yield service
    except Exception:
        with contextlib.suppress(subprocess.TimeoutExpired):
            docker("wait", container, timeout=2)
        raise
    finally:
        try:
            service.report()
            logs = docker("logs", container, stderr=subprocess.STDOUT)
        finally:
            docker("rm", "-f", container)
        print(logs.splitlines()[-1] if logs else "no server logs")
        assert "fn start" not in logs and "Writing" not in logs and "secret_marker" not in logs


def examples(service):
    source = (TEXT / "contract.rs").read_text()
    for path in sorted(Path("contracts/built-in").iterdir()):
        line = service.build((path / "contract.rs").read_text(), "built", path)
        module = base64.b64decode(line["module"], validate=True)
        assert module == (path / "contract.wasm").read_bytes()
        print(path.name, hashlib.sha256(module).hexdigest())
        out = Path("target/builder-modules")
        out.mkdir(exist_ok=True)
        (out / (path.name + ".wasm")).write_bytes(module)
    invoice = service.build(source, "built", Path("contracts/examples/supplier-invoice"))
    promises = invoice["record"]["promises"]
    assert len(promises) == 10 and all(p["proven"] for p in promises)
    print("invoice 10/10")
    assert len(set(CHANGES)) == 40
    for before, after in CHANGES:
        assert before in source
        service.build(source.replace(before, after, 1), "refused")
    print("40/40 planted changes refused without a module")
    for memory, reason in [(False, "fuel"), (True, "memory")]:
        result = service.build(costly(source, memory, True), "refused")
        assert reason in result["refusal"]["problems"][0]["text"]
        service.build(costly(source, memory, False), "built")
        print(reason, "refused on example, built off example")


@contextlib.contextmanager
def neighbor():
    container = docker("run", "-d", "--network", "none", "--user", "65532:65532",
                       "--entrypoint", "python3", IMAGE, "-c", """
import threading, time
for _ in range(64):
    threading.Thread(target=time.sleep, args=(180,)).start()
print("ready", flush=True)
""")
    try:
        eventually(lambda: docker("logs", container) == "ready")
        yield
        assert docker("inspect", "-f", "{{.State.Running}}", container) == "true"
    finally:
        docker("rm", "-f", container)


def oversized_files(service, folder):
    for name, kib in [("outline.json", 32), ("contract.rs", 64)]:
        for file in ("outline.json", "contract.rs"):
            (folder / file).write_bytes((SMALL / file).read_bytes())
        (folder / name).write_text(" " * ((kib << 10) - 1) + "€")
        trial = json.loads(docker("run", "--rm", "--network", "none", *OPTIONS, "-v",
                                  f"{folder}:/input:ro", IMAGE, "trial"))
        line = service.build((folder / "contract.rs").read_text(), "refused", folder)
        assert trial["outcome"] == "refused" and trial["refusal"] == line["refusal"]
        assert trial["refusal"]["problems"] == [
            dict(file=name, line=1, column=(kib << 10) + 1, text=f"{name} exceeds {kib} KiB")]
    print("trial and service located both oversized UTF-8 files")


def idle_connection(service):
    conn = service.connection()
    conn.connect()
    try:
        conn.sock.settimeout(10)
        assert conn.sock.recv(1024) == b""
    finally:
        conn.close()
    print("idle authenticated connection closed")


def failed_measurements(image):
    names = ["built-in/write-a-text", "supplier-invoice", "built-in/chrono-harness-engineering",
             "reviewed", "built-in/chrono-harness-engineering-v2"]
    result = subprocess.run(["docker", "run", "--rm", "--network", "none", *OPTIONS, image, "measure"],
                            capture_output=True, text=True)
    assert result.returncode != 0
    lines = result.stdout.splitlines()
    assert [line.split()[0] for line in lines] == names, (lines, result.stderr)
    for line in lines:
        assert "outcome=refused" in line and "source_ms=" in line, line
    print("measure reported all five refusals and exited with an error")


def accept_error(service):
    building = service.accepted((SMALL / "contract.rs").read_text(), SMALL)
    with contextlib.ExitStack() as stack:
        for _ in range(40):
            stack.enter_context(socket.create_connection(("127.0.0.1", service.port), timeout=2))
        eventually(lambda: "accept" in docker("logs", service.container, stderr=subprocess.STDOUT))
    assert json.loads(building.readline())["outcome"] == "built"
    eventually(lambda: service.get("/ready")[0] == 200)
    print("build and listener survived an accept error")


def restart(image, folder):
    volume = docker("volume", "create")
    options = [*BASE_OPTIONS, "-v", volume + ":/tmp"]
    source = (SMALL / "contract.rs").read_text() + "\n// wait"
    try:
        with serve(image, folder, options) as service:
            for signal in ("KILL", "TERM"):
                waiting = service.accepted(source, SMALL)
                eventually(lambda: "left" in docker("exec", service.container, "ls", "/tmp"))
                docker("kill", "--signal", signal, service.container)
                code = docker("wait", service.container, timeout=10)
                waiting.close()
                files = docker("run", "--rm", "--network", "none", *options, "--entrypoint", "ls", IMAGE, "-A", "/tmp")
                if signal == "KILL":
                    assert "left" in files and "input" in files
                    service.report()
                    docker("start", service.container)
                    service.ready()
                    assert service.clean()
                    print("restart cleaned the persistent volume")
                else:
                    assert code == "0" and not files, (code, files)
                    print("SIGTERM stopped the build, cleaned the volume and exited 0")
    finally:
        docker("volume", "rm", volume)


def faults(service):
    source = (SMALL / "contract.rs").read_text() + "\n// secret_marker\n// "
    for cert in (None, "wrong", "expired"):
        try:
            response = service.post(source, SMALL, cert)
        except (ssl.SSLError, RemoteDisconnected, ConnectionResetError):
            continue
        raise AssertionError((cert, response.status))
    print("no, wrong and expired client certificate rejected")
    service.build(source + "check isolation", "built", SMALL)
    eventually(service.clean)
    print("tool denials and cleanup of files and detached process passed")
    waiting = service.accepted(source + "wait", SMALL)
    before = time.monotonic()
    assert service.post(source, SMALL).status == 503
    assert time.monotonic() - before < 2
    time.sleep(1)
    waiting.close()
    eventually(service.clean)
    print("second build busy, disconnect stopped build")
    line = service.build(source + "oversized", "refused", SMALL)
    assert "program too large" in line["refusal"]["problems"][0]["text"]
    print("1 MiB + 1 refused")
    for marker, outcome in (("tool fault", "tool_fault"), ("memory", "too_much_memory"), ("wait", "too_long")):
        before = time.monotonic()
        line = service.build(source + marker, outcome, SMALL)
        elapsed = time.monotonic() - before
        print(outcome, round(elapsed, 3))
        if marker == "wait":
            assert 89 <= elapsed < 95
            assert "proof" in line["message"]
        eventually(service.clean)
    metrics = service.get("/metrics")[1]
    print(metrics)
    for name in ["built", "refused", "tool_fault", "too_much_memory", "too_long"]:
        assert f'outcome="{name}"}} 1' in metrics
    for marker in ("tasks", "storage"):
        service.build(source + marker, "tool_fault", SMALL)
        eventually(service.clean)
        print(marker, "limit stopped the build")


def check_memory_scores(folder):
    for options in (OPTIONS, [*OPTIONS, "--oom-score-adj=950"]):
        with serve(IMAGE, folder, options) as service:
            service.build((SMALL / "contract.rs").read_text(), "built", SMALL)
            score = docker("exec", service.container, "cat", "/proc/1/oom_score_adj")
            logs = docker("logs", service.container, stderr=subprocess.STDOUT)
            lines = [line for line in logs.splitlines() if "oom_score_adj=" in line]
            assert len(lines) == 1 and f"oom_score_adj={score}" in lines[0], lines
            assert ("restart" in lines[0]) == (score != "-1000"), lines
            docker("stop", service.container)
            assert docker("wait", service.container, timeout=10) == "0"
            print(f"service built the small example at oom_score_adj={score} and exited 0")


def check(folder):
    certificates(folder)
    check_memory_scores(folder)
    with neighbor():
        local = json.loads(docker("run", "--rm", "--pull=never", "--network", "none", *OPTIONS, "-v",
                                  f"{TEXT.absolute()}:/input:ro", IMAGE, "trial"))
    assert local["image_id"] == COMMIT and local["outcome"] == "built"
    assert base64.b64decode(local["module"]) == (TEXT / "contract.wasm").read_bytes()
    assert len(local["record"]["examples"]) == 2 and "source" not in local["record"]
    print("offline trial matched stored bytes beside 64 threads under user 65532 and returned two examples")
    writable = subprocess.run(["docker", "run", "--rm", "--network", "none", "--cap-drop", "ALL",
                               "--tmpfs", "/opt/verus/tools:mode=777", IMAGE, "serve"], text=True, capture_output=True)
    assert writable.returncode != 0 and "writable tool path /opt/verus/tools" in writable.stderr, writable.stderr
    print("writable tool path rejected")
    with serve(IMAGE, folder) as service:
        idle_connection(service)
        inputs = folder / "input"
        inputs.mkdir()
        oversized_files(service, inputs)
        examples(service)
    with serve(IMAGE, folder, [*OPTIONS, "--ulimit", "nofile=32:32"]) as service:
        accept_error(service)
    test = f"builder-tests:{os.getpid()}"
    docker("build", "-t", test, "-f", "-", "scripts", input=f"""FROM {IMAGE}
USER root
COPY builder_test_tool.py /test-tool
RUN find /examples -name outline.json ! -path '/examples/small/*' -exec truncate -s 0 {{}} +
RUN chmod 755 /test-tool && for p in /opt/verus/tools/verus /usr/local/rustup/toolchains/*/lib/rustlib/*/bin/rust-lld; do mv "$p" "$p.real"; cp /test-tool "$p"; done
USER 56419:56419
""")
    try:
        failed_measurements(test)
        with serve(test, folder, [arg for arg in OPTIONS if arg != "--read-only"]) as service:
            faults(service)
        restart(test, folder)
        small = ["768m" if s == "3g" else s for s in OPTIONS]
        with serve(test, folder, [*small, "--memory-swap", "768m", "--oom-score-adj=-1000"]) as service:
            service.build((SMALL / "contract.rs").read_text() + "\n// memory\n", "too_much_memory", SMALL)
            assert service.get("/ready")[0] == 200 and service.clean()
            print("kernel memory kill reported as too_much_memory, service still ready")
    finally:
        docker("image", "rm", test)


with tempfile.TemporaryDirectory(dir=Path("target").absolute()) as tmp:
    check(Path(tmp))
