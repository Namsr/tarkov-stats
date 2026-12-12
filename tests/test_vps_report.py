import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "vps_report", Path(__file__).resolve().parents[1] / "scripts" / "vps-report.py")
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class ReportTests(unittest.TestCase):
    def test_traffic_series_statuses_and_peak_exclude_boundary_and_secrets(self):
        rows = []
        for bucket, n in enumerate((5, 6, 5, 5, 5, 25)):
            for idx in range(n):
                rows.append({"MESSAGE": json.dumps({"ts": bucket * 300 + 1,
                    "status": 503 if idx == 0 else 429 if idx == 1 else 200,
                    "request": {"remote_ip": "secret-client", "uri": "/secret-path"}})})
        rows += [{"MESSAGE": "bad json"}, {"MESSAGE": json.dumps(
                 {"ts": 1800, "status": 200, "request": {}})}]
        data = report.traffic(rows, 0, 1800)
        self.assertEqual(data["observed_requests"], 51)
        self.assertEqual(data["spikes"][0]["requests"], 25)
        self.assertEqual(data["spikes"][0]["503"], 1)
        self.assertEqual(data["spikes"][0]["429"], 1)
        self.assertNotIn("secret", json.dumps(data))

    def test_errors_emit_categories_not_raw_messages(self):
        rows = [{"MESSAGE": "database is locked: secret-auth", "PRIORITY": "3",
                 "SYSLOG_IDENTIFIER": "tarkovstats-web", "__REALTIME_TIMESTAMP": "800000000"}]
        data = report.errors(rows)
        self.assertEqual(data["counts"], [{"source": "tarkovstats-web",
                                          "category": "sqlite_busy", "count": 1}])
        self.assertNotIn("secret-auth", json.dumps(data))

    def test_du_reports_file_and_directory(self):
        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "data.db").write_bytes(b"test" * 2048)
            (Path(root) / "backups").mkdir()
            results = report.directory_sizes([root], timeout=5)[0]
            self.assertTrue(results["complete"])
            self.assertTrue(any(x["path"].endswith("data.db") for x in results["largest_children"]))

    def test_cloudflare_only_returns_aggregates(self):
        series = [{"dimensions": {"datetimeHour": "2026-12-01T04:00:00Z"},
                   "count": 23, "sum": {"visits": 12}, "avg": {"sampleInterval": 2},
                   "client": "must-not-export"}]
        parsed = report.cloudflare_rows({"data": {"viewer": {"zones": [{"series": series}]}}})
        self.assertEqual(parsed, [{"at_utc": "2026-12-01T04:00:00+00:00",
                                   "requests": 23, "visits": 12, "sample_interval": 2}])
        with self.assertRaisesRegex(ValueError, "cloudflare_query_error"):
            report.cloudflare_rows({"errors": [{"message": "secret from upstream"}]})

    def test_publish_refuses_public_and_pull_requests(self):
        with patch.object(report, "github", return_value={"private": False}) as github:
            with self.assertRaisesRegex(ValueError, "must be a private"):
                report.publish("owner/app", 1, {}, "token")
            self.assertEqual(github.call_count, 1)
        with patch.object(report, "github", side_effect=[
            {"private": True, "visibility": "private"}, {"pull_request": {}, "title": "TarkovStats VPS report"}
        ]) as github:
            with self.assertRaisesRegex(ValueError, "Refusing to overwrite"):
                report.publish("owner/app", 1, {}, "token")
            self.assertEqual(github.call_count, 2)

    def test_publish_updates_exact_private_issue(self):
        with patch.object(report, "github", side_effect=[
            {"private": True, "visibility": "private"}, {"title": "TarkovStats VPS report"}, {}
        ]) as github:
            report.publish("owner/monitoring", 2, {"ok": True}, "token")
            self.assertEqual(github.call_args.args[0], "/repos/owner/monitoring/issues/2")
            self.assertIn('"ok": true', github.call_args.args[2]["body"])


if __name__ == "__main__":
    unittest.main()
