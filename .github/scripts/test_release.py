import json
import subprocess
import unittest
from unittest.mock import patch

import deploy
import release
from release import Refused
from test_deploy import FIRST, IMAGE, NEW, OLD, TARGET


class SettingsTests(unittest.TestCase):
    def test_only_one_flat_single_line_object(self):
        raw = json.dumps(TARGET)
        for value in ("", "null", "[]", raw + "\n", json.dumps(TARGET, indent=2),
                      raw.replace('"app":', '"app": "duplicate", "app":'),
                      json.dumps(dict(TARGET, extra="private")), json.dumps(dict(TARGET, app=["two"]))):
            with self.assertRaisesRegex(Refused, "^Invalid GUILD_DEPLOY_TARGET.$"):
                deploy.settings(value)
        for key in TARGET:
            partial = TARGET.copy()
            del partial[key]
            with self.assertRaises(Refused):
                deploy.settings(json.dumps(partial))

    def test_no_query_credentials_redirects_or_path_injection(self):
        for field in ("apps_url", "public_url"):
            for value in ("http://example.invalid", "https://user:pass@example.invalid", "https://example.invalid/?",
                          "https://example.invalid:0", "https://example.invalid:65536", "https://bad host.invalid",
                          "https://example.invalid/#x", "https://example.invalid/../x", "https://example.invalid/%2f",
                          "https://example.invalid/\nheader", "https://example.invalid\\x"):
                with self.assertRaises(Refused):
                    deploy.settings(json.dumps(dict(TARGET, **{field: value})))
        for field in ("org_id", "app", "service"):
            for value in ([], None, "", "..", "x?y", "/service", "x\ny", "x" * 129):
                with self.assertRaises(Refused):
                    deploy.settings(json.dumps(dict(TARGET, **{field: value})))

    def test_previous_repository_is_a_distinct_exact_repository(self):
        for value in (IMAGE, IMAGE + ":tag", IMAGE + "@" + FIRST, "ghcr.io/*", "ghcr.io/owner", ""):
            with self.assertRaises(Refused):
                deploy.settings(json.dumps(dict(TARGET, previous_repository=value)))

    def test_https_transport_returns_redirect_without_following_it(self):
        with patch("deploy.http.client.HTTPSConnection") as connection:
            conn = connection.return_value
            conn.getresponse.return_value.status = 307
            status, _, _ = deploy.exchange("POST", deploy.TOKEN_URL, {}, b"test")
            self.assertEqual(status, 307)
            connection.assert_called_once()
            conn.request.assert_called_once()
            conn.close.assert_called_once()


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.rules = [{"type": "required_reviewers", "reviewers": [{"type": "Team"}]}]
        self.run_info = dict(event="push", head_branch="main", head_sha=NEW, conclusion="success", id=12, run_attempt=2)
        self.job = dict(name="staging " + FIRST, conclusion="success", head_sha=NEW)

    def api(self, path):
        if path == "environments/production":
            return {"protection_rules": self.rules}
        if path.startswith("actions/workflows/"):
            self.assertEqual(path, "actions/workflows/ci.yml/runs?event=push&branch=main&status=success&head_sha=" + NEW)
            return {"workflow_runs": [self.run_info]}
        self.assertEqual(path, "actions/runs/12/attempts/2/jobs?per_page=100")
        return {"jobs": [self.job]}

    def promote(self, base=NEW):
        with patch("release.command", side_effect=["3" * 40, base]), patch("release.api", self.api):
            return release.promoted(NEW)

    def test_digest_from_successful_attempt_only(self):
        self.assertEqual(self.promote(), FIRST)
        for field, wrong in (("name", "staging " + FIRST + " extra"), ("name", "staging latest"),
                             ("conclusion", "skipped"), ("conclusion", "failure"), ("head_sha", OLD)):
            with patch.dict(self.job, {field: wrong}), self.assertRaisesRegex(Refused, "No successful"):
                self.promote()

    def test_never_promote_pull_requests_other_branches_or_failed_runs(self):
        for field, wrong in (("event", "pull_request"), ("head_branch", "other"), ("head_sha", OLD),
                             ("conclusion", "failure")):
            with patch.dict(self.run_info, {field: wrong}), self.assertRaisesRegex(Refused, "No successful"):
                self.promote()

    def test_tag_off_main(self):
        with self.assertRaisesRegex(Refused, "divergent"):
            self.promote(base=OLD)

    def test_requires_reviewers(self):
        for self.rules in ([], [{"type": "required_reviewers", "reviewers": []}], [{"type": "wait_timer"}]):
            with self.assertRaisesRegex(Refused, "reviewers"):
                self.promote()

    def test_verifier_failure_discards_external_output(self):
        with patch("release.subprocess.run", side_effect=subprocess.CalledProcessError(1, "private")):
            with self.assertRaisesRegex(Refused, "^Could not verify Guild provenance for the commit.$"):
                release.verify(FIRST, NEW)
