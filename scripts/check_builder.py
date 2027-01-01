"""Exercise the image as an author and a mutually authenticated client."""

import base64
import contextlib
import hashlib
from http.client import HTTPConnection, HTTPSConnection, RemoteDisconnected
import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
import time

from builder_cases import CHANGES, costly

IMAGE, COMMIT = sys.argv[1:]
OPTIONS = ["--cpus", "2", "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
           "--memory", "3g", "--tmpfs", "/tmp:size=512m"]
TEXT = Path("contracts/built-in/write-a-text")
SMALL = Path("contracts/builder/tests/small")


def docker(*args, **kw):
    return subprocess.check_output(["docker", *args], text=True, **kw).strip()


def certificates(folder):
    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=folder, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL)
    for issuer in ("ca", "other"):
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", f"/CN={issuer}",
                "-addext", "basicConstraints=critical,CA:TRUE", "-keyout", issuer + ".key", "-out", issuer + ".pem")
    for serial, name in enumerate(("server", "client", "wrong", "expired"), 1):
        issuer = "other" if name == "wrong" else "ca"
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
                "-keyout", name + ".key", "-out", name + ".csr")
        ext = "subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth" if name == "server" else "extendedKeyUsage=clientAuth"
        (folder / "ext").write_text(ext + "\n")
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


class Service:
    def __init__(self, container, folder):
        self.container = container
        self.folder = folder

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
        self.port, self.admin = [int(docker("port", self.container, str(p)).split(":")[-1]) for p in (8443, 9090)]
        eventually(lambda: self.get("/alive")[0] == 200, 30)
        assert self.get("/ready")[0] == 503
        eventually(lambda: self.get("/ready")[0] == 200, 100)

    def post(self, source, path=TEXT, cert="client"):
        ctx = ssl.create_default_context(cafile=str(self.folder / "ca.pem"))
        if cert:
            ctx.load_cert_chain(self.folder / (cert + ".pem"), self.folder / (cert + ".key"))
        conn = HTTPSConnection("127.0.0.1", self.port, context=ctx, timeout=100)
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
        return not docker("exec", self.container, "ls", "-A", "/tmp") and not docker("exec", self.container, "ls", "-A", "/dev/shm")


@contextlib.contextmanager
def serve(image, folder):
    env = dict(os.environ, BUILDER_KEY=(folder / "server.key").read_text())
    container = docker("run", "-d", *OPTIONS, "-p", "127.0.0.1::8443", "-p", "127.0.0.1::9090",
                       "-v", f"{folder}/ca.pem:/certs/ca.pem:ro", "-v", f"{folder}/server.pem:/certs/server.pem:ro",
                       "-e", "BUILDER_KEY", image, "serve", env=env)
    try:
        service = Service(container, folder)
        service.ready()
        yield service
    finally:
        logs = docker("logs", container, stderr=subprocess.STDOUT)
        docker("rm", "-f", container)
        print(logs.splitlines()[-1] if logs else "no server logs")
        assert "fn start" not in logs and "Writing" not in logs and "secret_marker" not in logs


def examples(service):
    source = (TEXT / "contract.rs").read_text()
    for path in (TEXT, Path("contracts/built-in/chrono-harness-engineering")):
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
        service.build(source + marker, outcome, SMALL)
        elapsed = time.monotonic() - before
        print(outcome, round(elapsed, 3))
        if marker == "wait":
            assert 89 <= elapsed < 95
        eventually(service.clean)
    metrics = service.get("/metrics")[1]
    print(metrics)
    for name in ["built", "refused", "tool_fault", "too_much_memory", "too_long"]:
        assert f'outcome="{name}"}} 1' in metrics
    waiting = service.accepted(source + "wait", SMALL)
    time.sleep(1)
    assert docker("exec", service.container, "test", "-e", "/dev/shm/left") == ""
    docker("kill", service.container)
    waiting.close()
    docker("start", service.container)
    service.ready()
    assert service.clean()
    print("killed service restarted clean")


def check(folder):
    local = json.loads(docker("run", "--rm", "--pull=never", "--network", "none", *OPTIONS, "-v",
                              f"{TEXT.absolute()}:/input:ro", IMAGE, "trial"))
    assert local["image_id"] == COMMIT and local["outcome"] == "built"
    assert base64.b64decode(local["module"]) == (TEXT / "contract.wasm").read_bytes()
    assert len(local["record"]["examples"]) == 2 and "source" not in local["record"]
    print("offline trial matched stored bytes and returned two examples")
    writable = subprocess.run(["docker", "run", "--rm", "--network", "none", "--cap-drop", "ALL",
                               "--tmpfs", "/opt/verus/tools:mode=777", IMAGE, "serve"], text=True, capture_output=True)
    assert writable.returncode != 0 and "writable tool path /opt/verus/tools" in writable.stderr, writable.stderr
    print("writable tool path rejected")
    certificates(folder)
    with serve(IMAGE, folder) as service:
        examples(service)
    test = f"builder-tests:{os.getpid()}"
    docker("build", "-t", test, "-f", "-", "scripts", input=f"""FROM {IMAGE}
USER root
COPY builder_test_tool.py /test-tool
RUN chmod 755 /test-tool && for p in /opt/verus/tools/verus /usr/local/rustup/toolchains/*/lib/rustlib/*/bin/rust-lld; do mv "$p" "$p.real"; cp /test-tool "$p"; done
USER 65532:65532
""")
    try:
        with serve(test, folder) as service:
            faults(service)
        pair = folder / "pair"
        pair.mkdir(mode=0o755)
        for name in ("outline.json", "contract.rs"):
            (pair / name).write_bytes((SMALL / name).read_bytes())
        with (pair / "contract.rs").open("a") as source:
            source.write("\n// memory\n")
        small = ["768m" if s == "3g" else s for s in OPTIONS]
        result = docker("run", "--rm", "--network", "none", *small, "--memory-swap", "768m",
                        "-v", f"{pair}:/input:ro", test, "trial")
        assert json.loads(result)["outcome"] == "too_much_memory", result
        print("kernel memory kill reported as too_much_memory")
    finally:
        docker("image", "rm", test)


with tempfile.TemporaryDirectory(dir=Path("target").absolute()) as tmp:
    check(Path(tmp))
