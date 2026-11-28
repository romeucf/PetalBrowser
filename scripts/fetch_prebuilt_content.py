#!/usr/bin/env python3
"""Fetch, verify, and atomically extract prebuilt stripped Chromium //content SDK bundles.

Features:
  - Disk-space guard: refuses to run if <10 GB free on the target drive (protects 512 GB SSDs).
  - HTTP Range resume support (`Range: bytes=<offset>-`) via `.staging/<file>.part`.
  - Strict SHA-256 verification prior to extraction.
  - Atomic extraction with TarSlip/ZipSlip path-traversal protection and `.installed.json` receipt.
  - Offline manifest verification (`--verify-manifest`) and full deterministic `--self-test`.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import platform
import re
import shutil
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
import uuid
import zipfile
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = REPO_ROOT / "chromium" / "PREBUILT_MANIFEST.json"
DEFAULT_DEST = REPO_ROOT / "target" / "prebuilt-content"

MIN_FREE_DISK_GB = 10
BYTES_PER_GIB = 1024 * 1024 * 1024
CHUNK_SIZE = 1024 * 1024
SHA256_HEX_RE = re.compile(r"^[0-9a-f]{64}$")


class PrebuiltError(RuntimeError):
    """Base error raised by fetch_prebuilt_content.py."""


class DiskSpaceError(PrebuiltError):
    """Raised when available disk space is below the mandatory safety floor."""


class ChecksumError(PrebuiltError):
    """Raised when a downloaded archive does not match its expected SHA-256 digest."""


class ArchiveSecurityError(PrebuiltError):
    """Raised when an archive contains unsafe path-traversal entries."""


def detect_host_target() -> str:
    """Maps the current host OS/architecture to a Petal prebuilt target triple."""
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "windows" and machine in {"amd64", "x86_64"}:
        return "windows-x64"
    if system == "linux" and machine in {"amd64", "x86_64"}:
        return "linux-x64"
    if system == "darwin" and machine in {"arm64", "aarch64"}:
        return "macos-arm64"
    raise PrebuiltError(f"Unsupported host platform for prebuilt //content: {system}/{machine}")


def check_disk_space(
    dest_dir: Path,
    min_free_gb: int = MIN_FREE_DISK_GB,
    *,
    free_bytes_override: int | None = None,
) -> int:
    """Refuses to run if free space on the destination volume is below `min_free_gb` GiB."""
    probe_dir = dest_dir
    while not probe_dir.exists() and probe_dir.parent != probe_dir:
        probe_dir = probe_dir.parent
    free_bytes = (
        free_bytes_override if free_bytes_override is not None else shutil.disk_usage(probe_dir).free
    )
    required_bytes = min_free_gb * BYTES_PER_GIB
    if free_bytes < required_bytes:
        free_gb = free_bytes / BYTES_PER_GIB
        raise DiskSpaceError(
            f"Insufficient free disk space at {probe_dir}: {free_gb:.2f} GiB free, "
            f"minimum required is {min_free_gb} GiB."
        )
    return free_bytes


def validate_manifest_data(manifest: dict[str, Any]) -> list[str]:
    """Validates `chromium/PREBUILT_MANIFEST.json` structure and architectural invariants."""
    errors: list[str] = []
    if manifest.get("schema_version") != 1:
        errors.append("Manifest `schema_version` must be 1")
    if manifest.get("engine") != "stripped-chromium-content":
        errors.append("Manifest `engine` must be 'stripped-chromium-content'")
    if not isinstance(manifest.get("chromium_tag"), str) or not manifest["chromium_tag"].strip():
        errors.append("Manifest `chromium_tag` must be a non-empty string")

    min_gb = manifest.get("min_free_disk_gb", 0)
    if not isinstance(min_gb, int) or min_gb < MIN_FREE_DISK_GB:
        errors.append(f"Manifest `min_free_disk_gb` must be >= {MIN_FREE_DISK_GB}")

    invariants = manifest.get("invariants")
    if not isinstance(invariants, dict):
        errors.append("Manifest missing `invariants` object")
    else:
        for key in (
            "zero_chrome",
            "zero_cef",
            "zero_qtwebengine",
            "partition_alloc_preserved",
            "v8_pointer_compression",
            "skia_graphite",
        ):
            if invariants.get(key) is not True:
                errors.append(f"Manifest invariant `{key}` must be true")
        if invariants.get("cc_wrapper") != "sccache":
            errors.append("Manifest invariant `cc_wrapper` must be 'sccache'")

    artifacts = manifest.get("artifacts")
    if not isinstance(artifacts, dict) or not artifacts:
        errors.append("Manifest missing non-empty `artifacts` mapping")
        return errors

    for target, entry in artifacts.items():
        if not isinstance(entry, dict):
            errors.append(f"Artifact entry for `{target}` must be an object")
            continue
        for field in ("filename", "url", "sha256", "required_entries"):
            if field not in entry:
                errors.append(f"Artifact `{target}` missing required field `{field}`")
        sha = str(entry.get("sha256", ""))
        if not SHA256_HEX_RE.match(sha):
            errors.append(f"Artifact `{target}` sha256 must be 64 lowercase hex chars")
        url = str(entry.get("url", ""))
        if not (url.startswith("https://") or url.startswith("file://") or url.startswith("petaltest://")):
            errors.append(f"Artifact `{target}` url must use https:// (got '{url}')")
        req_entries = entry.get("required_entries")
        if not isinstance(req_entries, list) or not req_entries:
            errors.append(f"Artifact `{target}` required_entries must be a non-empty list")

    return errors


def load_and_verify_manifest(manifest_path: Path) -> dict[str, Any]:
    """Loads and validates the prebuilt manifest file offline."""
    if not manifest_path.is_file():
        raise PrebuiltError(f"Manifest file not found: {manifest_path}")
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise PrebuiltError("Manifest root must be a JSON object")
    errors = validate_manifest_data(data)
    if errors:
        raise PrebuiltError("Invalid PREBUILT_MANIFEST.json:\n  - " + "\n  - ".join(errors))
    return data


def compute_sha256(file_path: Path) -> str:
    """Computes lowercase hex SHA-256 of `file_path` in streaming 1 MiB chunks."""
    digest = hashlib.sha256()
    with file_path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(CHUNK_SIZE), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download_with_resume(
    url: str,
    part_path: Path,
    *,
    opener: urllib.request.OpenerDirector | None = None,
) -> Path:
    """Downloads `url` to `part_path`, resuming via HTTP Range headers when partial data exists."""
    part_path.parent.mkdir(parents=True, exist_ok=True)
    existing_size = part_path.stat().st_size if part_path.is_file() else 0

    headers: dict[str, str] = {"User-Agent": "PetalPrebuiltFetcher/1.0"}
    if existing_size > 0:
        headers["Range"] = f"bytes={existing_size}-"

    req = urllib.request.Request(url, headers=headers)
    url_opener = opener or urllib.request.build_opener()

    try:
        with url_opener.open(req, timeout=60) as resp:
            status = getattr(resp, "status", 200)
            if existing_size > 0 and status == 206:
                mode = "ab"
            else:
                mode = "wb"
            with part_path.open(mode) as out_fh:
                while True:
                    chunk = resp.read(CHUNK_SIZE)
                    if not chunk:
                        break
                    out_fh.write(chunk)
    except urllib.error.HTTPError as exc:
        if exc.code == 416 and existing_size > 0:
            # Server indicates local `.part` is already at or past EOF; verify SHA-256 next.
            return part_path
        raise PrebuiltError(f"HTTP error {exc.code} downloading {url}: {exc.reason}") from exc

    return part_path


def _assert_safe_member_path(extract_root: Path, member_name: str) -> Path:
    candidate = (extract_root / member_name).resolve()
    root_resolved = extract_root.resolve()
    try:
        candidate.relative_to(root_resolved)
    except ValueError as exc:
        raise ArchiveSecurityError(
            f"Refused unsafe archive path traversal entry: {member_name!r}"
        ) from exc
    return candidate


def _extract_archive_safely(archive_path: Path, extract_root: Path) -> None:
    extract_root.mkdir(parents=True, exist_ok=True)
    lower_name = archive_path.name.lower().removesuffix(".part")

    if lower_name.endswith((".tar.gz", ".tgz", ".tar")):
        with tarfile.open(archive_path, "r:*") as tar:
            for member in tar.getmembers():
                if member.issym() or member.islnk():
                    raise ArchiveSecurityError(
                        f"Refused symlink/hardlink entry in prebuilt archive: {member.name!r}"
                    )
                dest = _assert_safe_member_path(extract_root, member.name)
                if member.isdir():
                    dest.mkdir(parents=True, exist_ok=True)
                elif member.isfile():
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    src_fh = tar.extractfile(member)
                    if src_fh is None:
                        continue
                    with src_fh, dest.open("wb") as out_fh:
                        shutil.copyfileobj(src_fh, out_fh, length=CHUNK_SIZE)
    elif lower_name.endswith(".zip"):
        with zipfile.ZipFile(archive_path, "r") as zf:
            for info in zf.infolist():
                dest = _assert_safe_member_path(extract_root, info.filename)
                if info.is_dir():
                    dest.mkdir(parents=True, exist_ok=True)
                else:
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    with zf.open(info, "r") as src_fh, dest.open("wb") as out_fh:
                        shutil.copyfileobj(src_fh, out_fh, length=CHUNK_SIZE)
    else:
        raise PrebuiltError(f"Unsupported archive format: {archive_path.name}")


def atomic_extract_and_install(
    archive_path: Path,
    dest_root: Path,
    target: str,
    expected_sha256: str,
    required_entries: list[str],
    chromium_tag: str,
) -> Path:
    """Verifies SHA-256, extracts into staging, validates entries, and atomically swaps into place."""
    actual_sha = compute_sha256(archive_path)
    if actual_sha != expected_sha256.lower():
        archive_path.unlink(missing_ok=True)
        raise ChecksumError(
            f"SHA-256 mismatch for {archive_path.name}: expected {expected_sha256}, got {actual_sha}"
        )

    staging_parent = dest_root / ".staging"
    staging_parent.mkdir(parents=True, exist_ok=True)
    extract_dir = staging_parent / f"extract-{os.getpid()}-{uuid.uuid4().hex[:8]}"
    final_dir = dest_root / target
    backup_dir = staging_parent / f"backup-{target}-{uuid.uuid4().hex[:8]}"

    try:
        _extract_archive_safely(archive_path, extract_dir)
        for rel_entry in required_entries:
            if not (extract_dir / rel_entry).is_file():
                raise PrebuiltError(
                    f"Extracted prebuilt archive missing required entry: {rel_entry}"
                )

        receipt = {
            "target": target,
            "chromium_tag": chromium_tag,
            "sha256": actual_sha,
            "archive": archive_path.name.removesuffix(".part"),
        }
        (extract_dir / ".installed.json").write_text(
            json.dumps(receipt, indent=2) + "\n", encoding="utf-8"
        )

        # Atomic swap: move old installation to backup, rename staged dir to final, remove backup.
        had_previous = final_dir.exists()
        if had_previous:
            os.replace(final_dir, backup_dir)
        try:
            os.replace(extract_dir, final_dir)
        except Exception:
            if had_previous and backup_dir.exists() and not final_dir.exists():
                os.replace(backup_dir, final_dir)
            raise
        if backup_dir.exists():
            shutil.rmtree(backup_dir, ignore_errors=True)
    except Exception:
        if extract_dir.exists():
            shutil.rmtree(extract_dir, ignore_errors=True)
        raise

    return final_dir


def fetch_and_install(
    manifest_path: Path,
    target: str,
    dest_root: Path,
    *,
    min_free_gb: int = MIN_FREE_DISK_GB,
    opener: urllib.request.OpenerDirector | None = None,
    free_bytes_override: int | None = None,
) -> Path:
    """Full pipeline: disk-space guard -> manifest check -> resume download -> verify -> atomic extract."""
    manifest = load_and_verify_manifest(manifest_path)
    effective_min_gb = max(min_free_gb, int(manifest.get("min_free_disk_gb", MIN_FREE_DISK_GB)))
    check_disk_space(dest_root, effective_min_gb, free_bytes_override=free_bytes_override)

    artifacts = manifest["artifacts"]
    if target not in artifacts:
        raise PrebuiltError(f"Target '{target}' not defined in manifest {manifest_path}")
    entry = artifacts[target]

    if entry.get("status") == "pending-ci-publish":
        raise PrebuiltError(
            f"Prebuilt artifact for '{target}' has status 'pending-ci-publish'. "
            "Run `.github/workflows/build-content.yml` first or pass `--self-test`."
        )

    final_dir = dest_root / target
    receipt_path = final_dir / ".installed.json"
    if receipt_path.is_file():
        try:
            receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
            if receipt.get("sha256") == entry["sha256"].lower():
                return final_dir
        except Exception:  # noqa: BLE001
            pass

    part_path = dest_root / ".staging" / f"{entry['filename']}.part"
    download_with_resume(entry["url"], part_path, opener=opener)
    installed = atomic_extract_and_install(
        archive_path=part_path,
        dest_root=dest_root,
        target=target,
        expected_sha256=entry["sha256"],
        required_entries=list(entry["required_entries"]),
        chromium_tag=str(manifest["chromium_tag"]),
    )
    part_path.unlink(missing_ok=True)
    return installed


class _InMemoryRangeHandler(urllib.request.BaseHandler):
    """Zero-socket in-memory urllib handler supporting HTTP Range 206 resume for offline self-tests."""

    def __init__(self, payloads: dict[str, bytes]) -> None:
        self._payloads = payloads
        self.range_requests_seen: list[str] = []

    def petaltest_open(self, req: urllib.request.Request) -> Any:
        url = req.full_url
        if url not in self._payloads:
            raise urllib.error.HTTPError(url, 404, "Not Found", {}, None)
        data = self._payloads[url]
        range_hdr = req.get_header("Range")
        if range_hdr and range_hdr.startswith("bytes="):
            self.range_requests_seen.append(range_hdr)
            start_str = range_hdr.removeprefix("bytes=").split("-", 1)[0]
            start = int(start_str)
            if start >= len(data):
                raise urllib.error.HTTPError(url, 416, "Range Not Satisfiable", {}, None)
            body = data[start:]
            resp = urllib.response.addinfourl(
                io.BytesIO(body),
                headers={"Content-Range": f"bytes {start}-{len(data) - 1}/{len(data)}"},
                url=url,
                code=206,
            )
            return resp
        return urllib.response.addinfourl(io.BytesIO(data), headers={}, url=url, code=200)


def _build_synthetic_tar_gz(entries: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for name, content in entries.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(content)
            tar.addfile(info, io.BytesIO(content))
    return buf.getvalue()


def run_self_test(manifest_path: Path = DEFAULT_MANIFEST) -> None:
    """Runs deterministic offline self-tests for manifest, disk guard, resume, SHA-256, and atomic extract."""
    # 1. Validate real repository manifest offline.
    load_and_verify_manifest(manifest_path)

    with tempfile.TemporaryDirectory() as tmp_str:
        tmp = Path(tmp_str)
        dest_root = tmp / "prebuilt"

        # 2. Verify disk-space guard refuses <10 GiB and accepts >=10 GiB.
        try:
            check_disk_space(dest_root, MIN_FREE_DISK_GB, free_bytes_override=5 * BYTES_PER_GIB)
        except DiskSpaceError:
            pass
        else:
            raise AssertionError("Disk-space guard failed to reject <10 GiB free space")
        check_disk_space(dest_root, MIN_FREE_DISK_GB, free_bytes_override=12 * BYTES_PER_GIB)

        # 3. Build synthetic valid bundle and test Range resume + SHA-256 + atomic extraction.
        bundle_bytes = _build_synthetic_tar_gz(
            {
                "include/petal_content_abi.h": b"#pragma once\nint petal_abi_version(void);\n",
                "lib/petal_content.lib": b"SYNTHETIC-LIB-PAYLOAD" * 64,
                "bin/petal_content.dll": b"SYNTHETIC-DLL-PAYLOAD" * 64,
                "bundle_manifest.json": b'{"schema_version": 1}\n',
            }
        )
        expected_sha = hashlib.sha256(bundle_bytes).hexdigest()
        test_url = "petaltest://local/petal-content-test-windows-x64.tar.gz"
        handler = _InMemoryRangeHandler({test_url: bundle_bytes})
        opener = urllib.request.build_opener(handler)

        synth_manifest = tmp / "manifest.json"
        synth_manifest.write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "engine": "stripped-chromium-content",
                    "chromium_tag": "134.0.6998.88",
                    "petal_content_abi_version": 1,
                    "min_free_disk_gb": 10,
                    "invariants": {
                        "zero_chrome": True,
                        "zero_cef": True,
                        "zero_qtwebengine": True,
                        "partition_alloc_preserved": True,
                        "v8_pointer_compression": True,
                        "skia_graphite": True,
                        "cc_wrapper": "sccache",
                    },
                    "artifacts": {
                        "windows-x64": {
                            "status": "published",
                            "filename": "petal-content-test-windows-x64.tar.gz",
                            "url": test_url,
                            "sha256": expected_sha,
                            "required_entries": [
                                "include/petal_content_abi.h",
                                "lib/petal_content.lib",
                                "bin/petal_content.dll",
                                "bundle_manifest.json",
                            ],
                        }
                    },
                }
            ),
            encoding="utf-8",
        )

        # Seed a partial download (first 128 bytes) to exercise HTTP Range 206 resume.
        part_file = dest_root / ".staging" / "petal-content-test-windows-x64.tar.gz.part"
        part_file.parent.mkdir(parents=True, exist_ok=True)
        part_file.write_bytes(bundle_bytes[:128])

        installed_dir = fetch_and_install(
            synth_manifest,
            target="windows-x64",
            dest_root=dest_root,
            opener=opener,
            free_bytes_override=20 * BYTES_PER_GIB,
        )
        if handler.range_requests_seen != ["bytes=128-"]:
            raise AssertionError(f"Expected Range resume 'bytes=128-', got {handler.range_requests_seen}")
        if not (installed_dir / "include" / "petal_content_abi.h").is_file():
            raise AssertionError("Extracted header missing after atomic install")
        if not (installed_dir / ".installed.json").is_file():
            raise AssertionError(".installed.json receipt missing after atomic install")

        # 4. Verify corrupt SHA-256 rejection.
        corrupt_archive = tmp / "corrupt.tar.gz"
        corrupt_archive.write_bytes(bundle_bytes)
        try:
            atomic_extract_and_install(
                archive_path=corrupt_archive,
                dest_root=dest_root,
                target="windows-x64",
                expected_sha256="f" * 64,
                required_entries=["include/petal_content_abi.h"],
                chromium_tag="134.0.6998.88",
            )
        except ChecksumError:
            pass
        else:
            raise AssertionError("Corrupt SHA-256 archive was not rejected")

        # 5. Verify TarSlip path-traversal rejection.
        evil_bytes = _build_synthetic_tar_gz({"../escape.txt": b"pwned"})
        evil_archive = tmp / "evil.tar.gz"
        evil_archive.write_bytes(evil_bytes)
        try:
            atomic_extract_and_install(
                archive_path=evil_archive,
                dest_root=dest_root,
                target="evil-target",
                expected_sha256=hashlib.sha256(evil_bytes).hexdigest(),
                required_entries=[],
                chromium_tag="134.0.6998.88",
            )
        except ArchiveSecurityError:
            pass
        else:
            raise AssertionError("TarSlip path-traversal archive was not rejected")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Fetch and verify prebuilt stripped Chromium //content SDK bundles."
    )
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--target", default=None, help="Target triple (windows-x64, linux-x64, macos-arm64).")
    parser.add_argument("--dest", type=Path, default=DEFAULT_DEST)
    parser.add_argument("--min-free-gb", type=int, default=MIN_FREE_DISK_GB)
    parser.add_argument("--verify-manifest", action="store_true", help="Validate manifest offline only.")
    parser.add_argument("--self-test", action="store_true", help="Run full offline deterministic self-test.")
    args = parser.parse_args(argv)

    try:
        if args.self_test:
            run_self_test(args.manifest.resolve())
            print(
                "PASS: fetch_prebuilt_content.py --self-test verified "
                "(manifest schema, >=10 GB disk guard, Range resume, SHA-256 verification, "
                "TarSlip protection, atomic extraction)."
            )
            return 0

        if args.verify_manifest:
            manifest = load_and_verify_manifest(args.manifest.resolve())
            print(
                f"PASS: manifest valid (tag={manifest['chromium_tag']}, "
                f"targets={', '.join(sorted(manifest['artifacts'].keys()))})."
            )
            return 0

        target = args.target or detect_host_target()
        installed = fetch_and_install(
            args.manifest.resolve(),
            target=target,
            dest_root=args.dest.resolve(),
            min_free_gb=args.min_free_gb,
        )
        print(f"PASS: Installed prebuilt //content SDK for {target} at {installed}")
        return 0
    except PrebuiltError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
