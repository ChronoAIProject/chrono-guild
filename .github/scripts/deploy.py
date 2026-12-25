"""Roll out one verified Guild image through the deployment platform."""

import http.client
import json
import os
import re
import sys
import time
from urllib.parse import quote_plus, urlencode, urlsplit

from release import COMMIT, DIGEST, IMAGE, Refused, ancestor, command, promoted, verify

TOKEN_URL = "https://api.nyxid.ai/oauth/token"
FIELDS = {"apps_url", "org_id", "app", "service", "public_url"}
LABEL = r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?"
URL = rf"https://{LABEL}(?:\.{LABEL})*(?::[0-9]{{1,5}})?(?:/[a-zA-Z0-9._~-]+)*/?"


def mask(*values):
    if os.getenv("GITHUB_ACTIONS") == "true":
        for value in set(values):
            for text in {value, quote_plus(value)}:
                if text:
                    print("::add-mask::" + text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A"),
                          flush=True)


def unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError
    return dict(pairs)


def settings(raw):
    try:
        target = json.loads(raw, object_pairs_hook=unique)
        if (raw.splitlines() != [raw] or not isinstance(target, dict)
                or set(target) != FIELDS
                or not all(isinstance(v, str) for v in target.values())):
            raise ValueError
        mask(*target.values())
        for key in ("apps_url", "public_url"):
            url = target[key]
            if not re.fullmatch(URL, url):
                raise ValueError
            parts = urlsplit(url)
            segments = parts.path.split("/")
            if parts.port == 0 or "." in segments or ".." in segments:
                raise ValueError
            mask(parts.netloc, parts.hostname, parts.path, parts.netloc + parts.path, *segments)
        for key in ("app", "service"):
            if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}", target[key]):
                raise ValueError
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9:._-]{0,127}", target["org_id"]):
            raise ValueError
        return target
    except (ValueError, RecursionError):
        raise Refused("Invalid GUILD_DEPLOY_TARGET.") from None


def exchange(method, url, headers, body):
    # HTTPSConnection makes exactly one request, including on a redirect.
    parts = urlsplit(url)
    conn = http.client.HTTPSConnection(parts.netloc, timeout=15)
    try:
        conn.request(method, parts.path + ("?" + parts.query if parts.query else ""), body, headers)
        reply = conn.getresponse()
        return reply.status, reply.getheader("X-Guild-Version", ""), reply.read(1024 * 1024)
    finally:
        conn.close()


class Unavailable(Refused):
    pass


class Rollout:
    def __init__(self, target, rehearsal, send=exchange, clock=time.monotonic, sleep=time.sleep, timeout=600):
        self.rehearsal = rehearsal
        self.send, self.clock, self.sleep, self.timeout = send, clock, sleep, timeout
        self.app = target["apps_url"].rstrip("/") + "/" + target["app"]
        self.query = "?" + urlencode({"org_id": target["org_id"]})
        self.service = target["service"]
        self.public = target["public_url"].rstrip("/")
        self.verified = set()

    def request(self, url, method="GET", headers=None, body=None, expected=200):
        # Every request passes here. The sign-in is the only one that a rehearsal sends and that is no read.
        if self.rehearsal and method != "GET" and (method, url) != ("POST", TOKEN_URL):
            raise Refused("A rehearsal changes nothing.")
        try:
            status, version, data = self.send(method, url, headers or {}, body)
        except (OSError, http.client.HTTPException, ValueError):
            raise Unavailable("Connection failed.") from None
        if status != expected and not (method == "PATCH" and 200 <= status < 300):
            error = Unavailable if status in (408, 429) or status >= 500 else Refused
            raise error(f"{method} returned HTTP {status}.")
        if method == "PATCH" or expected == 401:
            return
        try:
            obj = json.loads(data, object_pairs_hook=unique)
            if isinstance(obj, dict):
                return obj, version
        except (ValueError, RecursionError):
            pass
        raise Unavailable("Invalid response.")

    def login(self, client, secret):
        form = urlencode(dict(grant_type="client_credentials", client_id=client, client_secret=secret, scope="proxy"))
        data, _ = self.request(TOKEN_URL, "POST", {"Content-Type": "application/x-www-form-urlencoded"}, form.encode())
        token = data.get("access_token")
        if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9._~+/=-]+", token):
            raise Refused("No valid access token.")
        self.auth = {"Authorization": "Bearer " + token}

    def platform(self, path=""):
        return self.request(self.app + path + self.query, headers=self.auth)[0]

    def image(self):
        try:
            service = self.platform()["spec"]["services"][self.service]
            image = service["image"]
        except (KeyError, TypeError):
            raise Refused("Missing service image.") from None
        if not isinstance(image, str):
            raise Refused("Invalid service image.")
        match = re.fullmatch(rf"{re.escape(IMAGE)}(?::[a-zA-Z0-9_.-]+)?(?:@({DIGEST}))?", image)
        if not match:
            raise Refused("Unexpected current image repository.")
        digest = service.get("image_digest", match[1])
        if not isinstance(digest, str) or not re.fullmatch(DIGEST, digest) or match[1] not in (None, digest):
            raise Refused("Missing or inconsistent current image digest.")
        return IMAGE + "@" + digest

    def readiness(self):
        data, version = self.request(self.public + "/readyz", headers={"Cache-Control": "no-cache"})
        return data.get("status") == "ready", version

    def check(self, image, version):
        deadline = self.clock() + self.timeout
        consecutive = 0
        while self.clock() < deadline:
            try:
                ready, live = self.readiness()
                if (ready and live == version and self.platform("/status").get("phase") == "ready"
                        and self.image() == image):
                    consecutive += 1
                    if consecutive == 3:
                        break
                else:
                    consecutive = 0
            except Unavailable:
                consecutive = 0
            self.sleep(10)
        else:
            raise Refused("Timed out waiting for three ready samples.")
        if self.readiness() != (True, version):
            raise Refused("Readiness or contract version changed.")
        self.request(self.public + "/v1/me", expected=401)

    def verified_image(self, digest, sha):
        verify(digest, sha)
        image = IMAGE + "@" + digest
        self.verified.add(image)
        return image

    def patch(self, image):
        if image not in self.verified:
            raise Refused("Refusing an unverified image.")
        body = json.dumps({"services": {self.service: {"image": image}}}).encode()
        try:
            self.request(self.app + self.query, "PATCH", {**self.auth, "Content-Type": "application/json"}, body)
        except Unavailable:
            # A lost reply is not permission to repeat the write. Reconcile by reading the pin.
            if self.image() != image:
                raise Refused("PATCH outcome uncertain. Check the deployment platform.") from None

    def run(self, sha, digest, contract, client, secret):
        candidate = self.verified_image(digest, sha)
        version = contract + " " + sha
        self.login(client, secret)
        previous = self.image()
        if previous == candidate:
            self.check(candidate, version)
            return
        if self.platform("/status").get("phase") != "ready":
            raise Refused("Current rollout is not stable.")
        ready, old_version = self.readiness()
        if not ready or not re.fullmatch(r"\S+ " + COMMIT, old_version):
            raise Refused("Cannot identify a healthy prior build.")
        old_sha = old_version.split()[1]
        ancestor(old_sha, sha)
        self.verified_image(previous.split("@")[1], old_sha)
        if self.image() != previous:
            raise Refused("Current image changed during preflight.")
        if self.rehearsal:
            return
        self.patch(candidate)
        try:
            self.check(candidate, version)
        except Refused as failure:
            try:
                self.login(client, secret)
                if self.image() != candidate:
                    raise Refused("Image changed.")
                self.patch(previous)
                self.check(previous, old_version)
            except Refused:
                raise Refused(f"{failure} Rollback failed or unsafe. Check the deployment platform.") from None
            raise Refused(f"{failure} Prior digest restored and checked.") from None


def is_rehearsal(environment, options):
    """The event decides. The option only has to agree with it."""
    event = os.environ.get("GITHUB_EVENT_NAME")
    if (event, options) == ("push", []):
        return False
    if (environment, event, options) == ("production", "workflow_dispatch", ["--rehearse"]):
        return True
    raise Refused("Neither clearly a release nor clearly a rehearsal. Nothing was changed.")


def main(environment, options):
    names = ["GUILD_DEPLOY_" + key for key in ("TARGET", "CLIENT_ID", "CLIENT_SECRET")]
    raw, client, secret = (os.environ.pop(name, "") for name in names)
    rehearsal = is_rehearsal(environment, options)
    if rehearsal:
        print("Rehearsal. It changes nothing in production.", flush=True)
    elif environment == "production" and not any((raw, client, secret)):
        print("Production is not configured. No deployment attempted.")
        return
    missing = [name for name, value in zip(names, (raw, client, secret)) if not value.strip()]
    if missing and not rehearsal:
        raise Refused("Missing deployment settings.")
    mask(client, secret)
    target = None if missing else settings(raw)
    sha = os.environ["GITHUB_SHA"]
    if not re.fullmatch(COMMIT, sha):
        raise Refused("Invalid commit.")
    ref = os.environ["GITHUB_REF"]
    production = environment == "production" and ref.startswith("refs/tags/v") and (rehearsal or "-draft." not in ref)
    if not production and (environment, ref) != ("staging", "refs/heads/main"):
        raise Refused("Unexpected deployment ref.")
    contract = json.loads(command("git", "show", sha + ":spec/openapi.json"))["info"]["version"]
    if production and ref != "refs/tags/v" + contract:
        raise Refused("The tag is not the version of its commit.")
    digest = promoted(sha) if production else os.getenv("GUILD_DIGEST", "")
    if missing:
        verify(digest, sha)
        print("The image passed staging, and its provenance is right.")
        raise Refused("The rehearsal ends here, because these secrets are not set: " + ", ".join(missing) + ".")
    Rollout(target, rehearsal).run(sha, digest, contract, client, secret)
    if rehearsal:
        print("Rehearsal: every check up to the change passed, and nothing was changed.")
    else:
        print("Verified the pinned Guild image, readiness, contract and authentication.")


if __name__ == "__main__":
    try:
        main(sys.argv[1], sys.argv[2:])
    except Refused as error:
        sys.exit(str(error))
    except Exception:
        sys.exit("Deployment failed. Check the configuration and deployment platform.")
