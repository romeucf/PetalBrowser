#!/usr/bin/env python3
"""Compare Petal's Chromium pin with desktop Stable releases and public CVE notices."""

from __future__ import annotations

import argparse
import json
import re
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlencode
from urllib.request import Request, urlopen

REPO_ROOT = Path(__file__).resolve().parents[2]
PLATFORMS = ("Windows", "Mac", "Linux")
RELEASES_URL = "https://chromiumdash.appspot.com/fetch_releases"
NOTICES_URL = (
    "https://chromereleases.googleblog.com/feeds/posts/default/-/Stable%20updates"
    "?alt=json&max-results=25"
)
MAX_RESPONSE_BYTES = 4 * 1024 * 1024

Version = tuple[int, int, int, int]
VERSION_TEXT = r"[0-9]{1,10}(?:\.[0-9]{1,10}){3}"
ANNOUNCED_VERSION = re.compile(rf"\b({VERSION_TEXT})((?:/\.[0-9]{{1,10}})*)\b")
CVE_ID = re.compile(r"\bCVE-[0-9]{4}-[0-9]{4,}\b", re.IGNORECASE)
NOTICE_LINK = re.compile(r"https://chromereleases\.googleblog\.com/[0-9/]+/[a-zA-Z0-9_-]+\.html")


def parse_version(value: object) -> Version:
    if not isinstance(value, str) or re.fullmatch(VERSION_TEXT, value) is None:
        raise ValueError("expected a four-component numeric Chromium version")
    major, minor, build, patch = map(int, value.split("."))
    return major, minor, build, patch


def display_version(version: Version) -> str:
    return ".".join(map(str, version))


def latest_stable(rows: object, platform: str) -> Version:
    if not isinstance(rows, list) or not rows:
        raise ValueError(f"{platform} Stable feed is empty or is not an array")
    versions = []
    for row in rows:
        if not isinstance(row, dict) or row.get("channel") != "Stable" or row.get("platform") != platform:
            raise ValueError(f"{platform} Stable feed returned an unexpected release row")
        versions.append(parse_version(row.get("version")))
    return max(versions)


class NoticeText(HTMLParser):
    """Keep inline text together and delimit paragraphs and line breaks."""

    def __init__(self) -> None:
        super().__init__()
        self.parts: list[str] = []

    def handle_data(self, data: str) -> None:
        self.parts.append(data)

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag in {"br", "div", "li", "p"}:
            self.parts.append("\n")

    def handle_endtag(self, tag: str) -> None:
        if tag in {"div", "li", "p"}:
            self.parts.append("\n")


def recent_notices(payload: dict, pinned: Version, newest: Version) -> list[tuple[str, list[str]]]:
    entries = payload["feed"]["entry"]
    if not isinstance(entries, list) or not entries:
        raise ValueError("Chrome Releases feed has no recent Stable posts")
    notices = {}
    desktop_posts = 0
    for entry in entries:
        if entry["title"]["$t"] != "Stable Channel Update for Desktop":
            continue
        desktop_posts += 1
        parser = NoticeText()
        parser.feed(entry["content"]["$t"])
        parser.close()
        body = "".join(parser.parts)
        cve_ids = sorted({match.group().upper() for match in CVE_ID.finditer(body)})
        if not cve_ids:
            continue
        first_release_line = next(
            (line for line in body.splitlines() if ANNOUNCED_VERSION.search(line)), ""
        )
        for match in ANNOUNCED_VERSION.finditer(first_release_line):
            base = parse_version(match[1])
            versions = [base]
            versions.extend((*base[:3], int(patch)) for patch in match[2].split("/.") if patch)
            if any(pinned < version <= newest for version in versions):
                for link in entry["link"]:
                    url = link.get("href", "")
                    if link.get("rel") == "alternate" and NOTICE_LINK.fullmatch(url):
                        notices[url] = cve_ids
                        break
                break
    if not desktop_posts:
        raise ValueError("Chrome Releases feed has no desktop Stable posts")
    return list(notices.items())


def request_json(url: str) -> object:
    request = Request(url, headers={"User-Agent": "PetalBrowser-CVE-Watch/1"})
    with urlopen(request, timeout=15) as response:
        body = response.read(MAX_RESPONSE_BYTES + 1)
    if len(body) > MAX_RESPONSE_BYTES:
        raise ValueError("upstream response exceeds the size limit")
    return json.loads(body)


def load_sources(fixture: Path | None) -> tuple[dict, dict]:
    if fixture is not None:
        data = json.loads(fixture.read_text(encoding="utf-8"))
        return data["releases"], data["announcements"]
    releases = {}
    for platform in PLATFORMS:
        query = urlencode({"channel": "Stable", "platform": platform, "num": 5})
        releases[platform] = request_json(f"{RELEASES_URL}?{query}")
    return releases, request_json(NOTICES_URL)


def build_report(fixture: Path | None, manifest: Path) -> tuple[str, tuple[str, ...]]:
    pinned = parse_version(json.loads(manifest.read_text(encoding="utf-8"))["chromium_tag"])
    releases, announcements = load_sources(fixture)
    upstream = {platform: latest_stable(releases[platform], platform) for platform in PLATFORMS}
    lagging = tuple(platform for platform, version in upstream.items() if version > pinned)
    report = [
        "## Chromium upstream watch",
        "",
        f"Petal Chromium pin `{display_version(pinned)}`",
        "",
        "| Platform | Highest Stable version | Comparison |",
        "| --- | --- | --- |",
    ]
    for platform, version in upstream.items():
        comparison = "Newer Stable available" if platform in lagging else "Pin at or ahead of Stable"
        report.append(f"| {platform} | `{display_version(version)}` | {comparison} |")
    notices = recent_notices(announcements, pinned, max(upstream.values()))
    report.extend(("", "### Recent desktop Stable CVE notices", ""))
    if notices:
        report.extend(f"- {', '.join(ids)} ([Chrome Releases notice]({url}))" for url, ids in notices)
    else:
        report.append("The sampled desktop posts list no CVE IDs in the compared version range.")
    report.extend(("", "Review listed CVEs for applicability to Petal's Chromium build."))
    return "\n".join(report), lagging


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="Use only the local feed fixture.")
    parser.add_argument("--fixture", type=Path, help="Fixture with release lists and announcements.")
    parser.add_argument("--manifest", type=Path, default=REPO_ROOT / "chromium/PREBUILT_MANIFEST.json")
    parser.add_argument("--github-actions", action="store_true", help="Emit a version lag annotation.")
    args = parser.parse_args(argv)
    if args.dry_run != (args.fixture is not None):
        parser.error("--dry-run and --fixture must be supplied together")
    try:
        report, lagging = build_report(args.fixture, args.manifest)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        print(f"FAIL: Chromium upstream watch could not read or validate its inputs: {error}", file=sys.stderr)
        return 1
    print(report)
    if args.github_actions and lagging:
        print(f"::warning title=Chromium Stable update available::Newer Stable on {', '.join(lagging)}")
    print("\nPASS: Chromium upstream watch completed" + (" from fixture." if args.dry_run else "."))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
