"""Offline checks for ChromiumDash release ordering and the CVE watch report."""

import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from scripts.ci import check_upstream_cve as watch

FIXTURE = Path(__file__).parent / "fixtures" / "cve_feed_sample.json"


class TestCveWatch(unittest.TestCase):
    def test_selects_numeric_max_across_all_five_release_rows(self):
        releases, _ = watch.load_sources(FIXTURE)
        windows = releases["Windows"]
        self.assertLess(watch.parse_version(windows[0]["version"]), watch.parse_version(windows[1]["version"]))
        self.assertEqual(watch.latest_stable(windows, "Windows"), (134, 0, 6998, 105))
        self.assertEqual(watch.latest_stable(list(reversed(windows)), "Windows"), (134, 0, 6998, 105))

    def test_requests_five_stable_rows_for_each_desktop_platform(self):
        with patch.object(watch, "request_json", return_value={}) as request:
            watch.load_sources(None)
        queries = [parse_qs(urlsplit(call.args[0]).query) for call in request.call_args_list[:3]]
        self.assertEqual(queries, [
            {"channel": ["Stable"], "platform": [platform], "num": ["5"]}
            for platform in watch.PLATFORMS
        ])

    def test_fixture_report_is_offline_and_filters_notices(self):
        with TemporaryDirectory() as directory:
            manifest = Path(directory) / "manifest.json"
            manifest.write_text('{"chromium_tag":"134.0.6998.88"}', encoding="utf-8")
            with patch.object(watch, "request_json", side_effect=AssertionError("fixture used network")):
                report, lagging = watch.build_report(FIXTURE, manifest)
        self.assertEqual(lagging, watch.PLATFORMS)
        self.assertIn("| Windows | `134.0.6998.105`", report)
        self.assertEqual(report.count("CVE-2099-1001"), 1)
        self.assertIn("CVE-2099-1002", report)
        for cve_id in ("CVE-2099-1003", "CVE-2099-1004", "CVE-2099-1005"):
            self.assertNotIn(cve_id, report)

    def test_rejects_empty_feeds_and_invalid_versions(self):
        with self.assertRaises(ValueError):
            watch.latest_stable([], "Linux")
        with self.assertRaises(ValueError):
            watch.latest_stable([{"channel": "Stable", "platform": "Linux", "version": "1.0.beta"}], "Linux")
