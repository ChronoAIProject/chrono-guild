"""Exercise the deploy step with an in-memory platform, public service and clock."""

import io
import json
import os
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch
from urllib.parse import parse_qs, quote_plus

import deploy
import release
from release import IMAGE, Refused

TARGET = dict(apps_url="https://example.invalid/proxy/apps/", org_id="scope:test", app="sample-app",
              service="sample-service", public_url="https://service.invalid")
APP = "https://example.invalid/proxy/apps/sample-app"
QUERY = "?org_id=scope%3Atest"
CLIENT, SECRET, TOKEN = "test-client", "example +&password", "example.bearer"
OLD, NEW = "1" * 40, "2" * 40
FIRST, SECOND = "sha256:" + "a" * 64, "sha256:" + "b" * 64
BEFORE, AFTER = IMAGE + "@" + FIRST, IMAGE + "@" + SECOND
OTHER = "ghcr.io/example/other"
VERSIONS = {BEFORE: "1.0 " + OLD, AFTER: "1.1 " + NEW}


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        self.target = TARGET.copy()
        self.pin = BEFORE
        self.now = 0
        self.requests = []
        self.writes = []
        self.samples = []
        self.phases = []
        self.smoke = []
        self.patch_result = []
        self.fail_signature = None
        self.base = OLD
        self.calls = []
        self.version = "1.1"
        self.env = dict(GITHUB_SHA=NEW, GITHUB_REF="refs/heads/main", GITHUB_EVENT_NAME="push", GUILD_DIGEST=SECOND,
                        GUILD_DEPLOY_TARGET=json.dumps(TARGET), GUILD_DEPLOY_CLIENT_ID=CLIENT,
                        GUILD_DEPLOY_CLIENT_SECRET=SECRET)
        self.output = io.StringIO()

    def command(self, *args):
        self.assertFalse(any(key.startswith("GUILD_DEPLOY_") for key in os.environ))
        self.calls.append(args)
        if args[:2] == ("git", "show"):
            self.assertEqual(args[2], NEW + ":spec/openapi.json")
            return json.dumps({"info": {"version": self.version}})
        if args[:2] == ("git", "merge-base"):
            self.assertEqual(args[2:], (OLD, NEW))
            return self.base
        self.assertEqual(args[:3], ("gh", "attestation", "verify"))
        digest = args[3]
        self.assertIn(digest, ("oci://" + BEFORE, "oci://" + AFTER))
        sha = OLD if digest.endswith(FIRST) else NEW
        self.assertEqual(args[args.index("--source-digest") + 1], sha)
        self.assertEqual(args[args.index("--source-ref") + 1], "refs/heads/main")
        self.assertEqual(args[args.index("--signer-workflow") + 1], release.REPOSITORY + "/.github/workflows/ci.yml")
        if sha == self.fail_signature:
            raise Refused("Untrusted")
        return ""

    def sleep(self, seconds):
        self.now += seconds

    def send(self, method, url, headers, body):
        self.requests.append((method, url))
        if url == deploy.TOKEN_URL:
            self.assertEqual(method, "POST")
            self.assertEqual(headers, {"Content-Type": "application/x-www-form-urlencoded"})
            self.assertEqual(parse_qs(body.decode()), dict(grant_type=["client_credentials"], scope=["proxy"],
                                                           client_id=[CLIENT], client_secret=[SECRET]))
            return 200, "", json.dumps({"access_token": TOKEN})
        if url.startswith(APP):
            self.assertEqual(headers["Authorization"], "Bearer " + TOKEN)
            if method == "PATCH":
                self.assertEqual(url, APP + QUERY)
                payload = json.loads(body)
                image = payload["services"][TARGET["service"]]["image"]
                self.assertEqual(payload, {"services": {TARGET["service"]: {"image": image}}})
                self.assertIn(image, (BEFORE, AFTER))
                self.writes.append(image)
                status, applied = self.patch_result.pop(0) if self.patch_result else (202, True)
                if applied:
                    self.pin = image
                if status is None:
                    raise TimeoutError(SECRET)
                return status, "", b""
            self.assertEqual(method, "GET")
            if url == APP + "/status" + QUERY:
                phase = self.phases.pop(0) if self.phases else "ready"
                return 200, "", json.dumps(dict(phase=phase))
            self.assertEqual(url, APP + QUERY)
            service = self.pin if isinstance(self.pin, dict) else {"image": self.pin}
            return 200, "", json.dumps({"spec": {"services": {TARGET["service"]: service}}})
        self.assertEqual(method, "GET")
        self.assertNotIn("Authorization", headers)
        if url == TARGET["public_url"] + "/v1/me":
            return self.smoke.pop(0) if self.smoke else 401, "", b""
        self.assertEqual(url, TARGET["public_url"] + "/readyz")
        self.assertEqual(headers["Cache-Control"], "no-cache")
        version = VERSIONS.get(self.pin, "")
        if self.writes and self.samples:
            value = self.samples.pop(0)
            if isinstance(value, int):
                return value, "", b""
            if value == "degraded":
                return 200, version, '{"status":"degraded"}'
            version = value
        return 200, version, '{"status":"ready"}'

    def run_step(self, environment="staging", *options, send=None):
        rollout = deploy.Rollout
        def injected(target, rehearsal):
            return rollout(target, rehearsal, send or self.send, lambda: self.now, self.sleep, 90)

        with patch.dict(os.environ, self.env, clear=True), patch("deploy.Rollout", injected), \
                patch("release.command", self.command), patch("deploy.command", self.command), \
                redirect_stdout(self.output), redirect_stderr(self.output):
            deploy.main(environment, list(options))

    def test_happy_path_with_mixed_replicas_and_transient_errors(self):
        self.samples = [VERSIONS[AFTER], VERSIONS[BEFORE], "degraded", 503]
        self.phases = ["ready", "ready", "progressing"]
        self.run_step()
        self.assertEqual(self.now, 70)
        self.assertEqual(self.writes, [AFTER])
        self.assertEqual(self.requests[-1], ("GET", TARGET["public_url"] + "/v1/me"))
        self.assertEqual(self.requests[0], ("POST", deploy.TOKEN_URL))

    def test_already_current_still_checks(self):
        self.pin = AFTER
        self.run_step()
        self.assertEqual(self.writes, [])
        self.assertEqual(self.now, 20)
        self.assertEqual(self.requests[-1], ("GET", TARGET["public_url"] + "/v1/me"))

    def test_newer_or_divergent_live_commit(self):
        for self.base in (NEW, "3" * 40):
            with self.assertRaisesRegex(Refused, "older or divergent"):
                self.run_step()
        self.assertEqual(self.writes, [])

    def test_ambiguous_patch_reconciles_without_resending(self):
        self.patch_result = [(None, True)]
        self.run_step()
        self.assertEqual(self.writes, [AFTER])
        self.assertEqual(self.now, 20)

    def test_ambiguous_patch_without_observed_change_fails(self):
        self.patch_result = [(502, False)]
        with self.assertRaisesRegex(Refused, "uncertain"):
            self.run_step()
        self.assertEqual(self.writes, [AFTER])

    def test_timeout_restores_exact_pin_and_checks_it(self):
        self.samples = ["degraded"] * 9
        with self.assertRaisesRegex(Refused, "Timed out.*restored and checked"):
            self.run_step()
        self.assertEqual(self.writes, [AFTER, BEFORE])
        self.assertEqual(self.now, 110)
        self.assertEqual(self.requests[-1], ("GET", TARGET["public_url"] + "/v1/me"))

    def test_bad_contract_rolls_back(self):
        self.samples = ["0.9 " + NEW] * 9
        with self.assertRaisesRegex(Refused, "restored"):
            self.run_step()
        self.assertEqual(self.writes, [AFTER, BEFORE])

    def test_smoke_failure_rolls_back(self):
        self.smoke = [200, 401]
        with self.assertRaisesRegex(Refused, "restored"):
            self.run_step()
        self.assertEqual(self.writes, [AFTER, BEFORE])
        self.assertEqual(self.smoke, [])

    def test_failed_rollback(self):
        self.smoke = [403]
        self.patch_result = [(204, True), (403, False)]
        with self.assertRaisesRegex(Refused, "Rollback failed"):
            self.run_step()
        self.assertEqual(self.writes, [AFTER, BEFORE])
        self.assertEqual(self.pin, AFTER)

    def test_failed_rollback_smoke(self):
        self.smoke = [200, 200]
        with self.assertRaisesRegex(Refused, "Rollback failed"):
            self.run_step()
        self.assertEqual(self.pin, BEFORE)

    def test_image_changed_before_write_or_rollback(self):
        for images in ([BEFORE, AFTER], [BEFORE, BEFORE, AFTER, AFTER, AFTER, BEFORE]):
            self.smoke = [403]
            with patch.object(deploy.Rollout, "image", side_effect=images), self.assertRaises(Refused):
                self.run_step()
        self.assertEqual(self.writes, [AFTER])

    def test_malformed_unpinned_or_foreign_current_image(self):
        for self.pin in (None, {}, IMAGE, IMAGE + ":latest", IMAGE + "-other@" + FIRST, "x" + BEFORE,
                         OTHER + "@" + FIRST, {"image": BEFORE, "image_digest": SECOND}):
            with self.subTest(pin=self.pin), self.assertRaises(Refused):
                self.run_step()
        self.assertEqual(self.writes, [])

    def test_patch_refuses_any_pin_not_verified_by_this_run(self):
        rollout = deploy.Rollout(TARGET, False, self.send)
        for pin in (IMAGE + ":latest", AFTER, OTHER + "@" + FIRST):
            with self.assertRaisesRegex(Refused, "unverified"):
                rollout.patch(pin)
        self.assertEqual(self.requests, [])

    def test_bad_candidate_before_authentication(self):
        for digest in ("", FIRST + "\n", AFTER, OTHER + "@" + SECOND, "latest", "sha256:42"):
            self.env["GUILD_DIGEST"] = digest
            with self.assertRaises(Refused):
                self.run_step()
        self.assertEqual(self.requests, [])

    def test_unattested_candidate_and_unverified_rollback_baseline(self):
        self.fail_signature = NEW
        with self.assertRaisesRegex(Refused, "provenance"):
            self.run_step()
        self.assertEqual(self.requests, [])
        self.fail_signature = OLD
        with self.assertRaisesRegex(Refused, "provenance"):
            self.run_step()
        self.assertEqual(self.writes, [])

    def test_empty_production_is_inert_and_partial_configuration_fails(self):
        self.env = {"GITHUB_EVENT_NAME": "push"}
        self.run_step("production")
        self.assertIn("Production is not configured", self.output.getvalue())
        self.env["GUILD_DEPLOY_CLIENT_ID"] = CLIENT
        with self.assertRaises(Refused):
            self.run_step("production")
        self.assertEqual(self.calls + self.requests, [])

    def test_ref_restrictions(self):
        for env, ref in (("production", "refs/heads/main"), ("staging", "refs/pull/1/merge"),
                         ("staging", "refs/tags/v1"), ("production", "refs/tags/latest"),
                         ("production", "refs/tags/v1.0.0-draft.3")):
            self.env["GITHUB_REF"] = ref
            with self.assertRaises(Refused):
                self.run_step(env)
        self.env.update(GITHUB_EVENT_NAME="pull_request", GITHUB_REF="refs/heads/main")
        with self.assertRaises(Refused):
            self.run_step()
        self.assertEqual(self.calls + self.requests, [])

    def test_a_tag_names_the_version_of_its_commit(self):
        for version, ref, event, *options in (("1.1", "refs/tags/v1", "push"), ("1.1", "refs/tags/v1.1.0", "push"),
                                              ("1.0.0-draft.9", "refs/tags/v1.0.0", "push"),
                                              ("1.1", "refs/tags/v1.0.0-draft.9", "workflow_dispatch", "--rehearse")):
            self.version = version
            self.env.update(GITHUB_REF=ref, GITHUB_EVENT_NAME=event)
            with patch("deploy.promoted") as promoted, self.assertRaisesRegex(Refused, "not the version of its commit"):
                self.run_step("production", *options)
            promoted.assert_not_called()
        self.assertEqual(self.requests, [])

    def test_production_uses_only_staged_digest(self):
        self.env.update(GITHUB_REF="refs/tags/v1.1", GUILD_DIGEST=FIRST)
        with patch("deploy.promoted", return_value=SECOND) as promoted:
            self.run_step("production")
        promoted.assert_called_once_with(NEW)
        self.assertEqual(self.writes, [AFTER])

    def rehearse(self):
        self.version = "1.0.0-draft.9"
        self.env.update(GITHUB_REF="refs/tags/v1.0.0-draft.9", GITHUB_EVENT_NAME="workflow_dispatch", GUILD_DIGEST=FIRST)
        with patch("deploy.promoted", return_value=SECOND) as promoted:
            self.run_step("production", "--rehearse")
        promoted.assert_called_once_with(NEW)

    def test_rehearsal_stops_before_the_change(self):
        self.rehearse()
        release_reads = self.requests.copy()
        self.assertEqual((self.writes, self.pin), ([], BEFORE))
        self.assertEqual({method for method, url in self.requests if url != deploy.TOKEN_URL}, {"GET"})
        said = self.output.getvalue().splitlines()
        self.assertEqual(said[0], "Rehearsal. It changes nothing in production.")
        self.assertIn("nothing was changed", said[-1])
        # A release asks the same until its first change.
        self.requests.clear()
        self.version = "1.1"
        self.env.update(GITHUB_REF="refs/tags/v1.1", GITHUB_EVENT_NAME="push")
        with patch("deploy.promoted", return_value=SECOND):
            self.run_step("production")
        self.assertEqual(self.requests[:len(release_reads) + 1], [*release_reads, ("PATCH", APP + QUERY)])

    def test_rehearsal_checks_a_version_that_was_installed_by_hand(self):
        self.pin = AFTER
        self.env.update(GITHUB_REF="refs/tags/v1.1", GITHUB_EVENT_NAME="workflow_dispatch")
        with patch("deploy.promoted", return_value=SECOND):
            self.run_step("production", "--rehearse")
        self.assertEqual((self.writes, self.now), ([], 20))
        self.assertEqual(self.requests[-1], ("GET", TARGET["public_url"] + "/v1/me"))

    def test_rehearsal_cannot_write_at_all(self):
        rollout = deploy.Rollout(TARGET, True, self.send)
        rollout.verified.add(AFTER)
        rollout.auth = {"Authorization": "Bearer " + TOKEN}
        for write in (lambda: rollout.patch(AFTER), lambda: rollout.request(APP, "POST"),
                      lambda: rollout.request(APP, "DELETE")):
            with self.assertRaisesRegex(Refused, "changes nothing"):
                write()
        self.assertEqual(self.requests + self.writes, [])

    def test_rehearsal_finds_what_a_release_would_find(self):
        self.fail_signature = OLD
        with self.assertRaisesRegex(Refused, "provenance"):
            self.rehearse()
        self.fail_signature, self.phases = None, ["progressing"]
        with self.assertRaisesRegex(Refused, "not stable"):
            self.rehearse()
        self.assertNotIn("passed", self.output.getvalue())

    def test_rehearsal_without_secrets_checks_the_image_and_fails(self):
        for name in ("GUILD_DEPLOY_TARGET", "GUILD_DEPLOY_CLIENT_SECRET", "GUILD_DEPLOY_CLIENT_ID"):
            del self.env[name]
            with self.assertRaisesRegex(Refused, "not set: .*" + name):
                self.rehearse()
        self.assertEqual([args[:2] for args in self.calls if args[0] == "gh"], [("gh", "attestation")] * 3)
        self.assertEqual(self.requests, [])
        self.assertNotIn("nothing was changed", self.output.getvalue())

    def test_event_and_option_have_to_agree(self):
        self.env["GITHUB_REF"] = "refs/tags/v1"
        for environment, event, options in (("production", "push", ["--rehearse"]), ("production", "workflow_dispatch", []),
                                            ("production", None, []), ("production", None, ["--rehearse"]),
                                            ("production", "workflow_dispatch", ["--rehearse", "--rehearse"]),
                                            ("production", "workflow_dispatch", ["--release"]),
                                            ("production", "schedule", ["--rehearse"]),
                                            ("staging", "workflow_dispatch", ["--rehearse"])):
            self.env.pop("GITHUB_EVENT_NAME", None)
            if event:
                self.env["GITHUB_EVENT_NAME"] = event
            with self.assertRaisesRegex(Refused, "Neither clearly"):
                self.run_step(environment, *options)
        self.assertEqual(self.calls + self.requests, [])

    def test_redaction_and_no_redirect(self):
        private = [CLIENT, SECRET, TOKEN, *TARGET.values(), quote_plus(SECRET), "/proxy/apps/"]
        for code in (301, 307, 403, 502):
            def failure(method, url, headers, body):
                if url == deploy.TOKEN_URL:
                    return self.send(method, url, headers, body)
                return code, "", json.dumps({"error": " ".join(private)})

            self.requests.clear()
            with self.assertRaises(Refused) as raised:
                self.run_step(send=failure)
            for item in private:
                self.assertNotIn(item, str(raised.exception) + self.output.getvalue())
        self.assertEqual(self.writes, [])

    def test_masks_target_but_never_prints_token(self):
        self.env["GITHUB_ACTIONS"] = "true"
        self.run_step()
        masks = self.output.getvalue().splitlines()[:-1]
        for value in (*TARGET.values(), "example.invalid", "/proxy/apps/", "proxy", CLIENT, SECRET):
            self.assertIn("::add-mask::" + value, masks)
        self.assertNotIn(TOKEN, self.output.getvalue())


if __name__ == "__main__":
    unittest.main()
