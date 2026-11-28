#!/usr/bin/env python3
"""Build or verify a signed Petal PTDP delta using the runtime updater."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from release_common import (
    ROOT, TEST_PUBLIC_KEY, TEST_SEED, add_signing_arguments, file_record, json_bytes,
    regular_file, run_command, signer_fields, signer_path, signing_key, staged_output,
    validate_hex, version_text,
)

PATCH = "update.ptdp"
MANIFEST = "update.json"
CHANNELS = ("stable", "beta")


def verify_delta(directory: Path, base: Path, signer: Path, public_key: str) -> dict:
    package = json.loads(regular_file(directory / MANIFEST).read_bytes())
    if package["format"] != "petal-ptdp-v1":
        raise ValueError("unsupported signed delta format")
    if validate_hex(package["public_key"], 32) != public_key:
        raise ValueError("delta public key differs from the independently pinned key")
    if package["signing"] != ("test" if public_key == TEST_PUBLIC_KEY else "release"):
        raise ValueError("delta signing classification does not match the pinned key")
    manifest = package["manifest"]
    size = manifest["target_size_bytes"]
    if type(size) is not int or not 0 <= size <= 2**64 - 1:
        raise ValueError("invalid delta target size")
    version = version_text(manifest["version"])
    channel = manifest["channel"]
    if channel not in CHANNELS:
        raise ValueError("invalid release channel")
    run_command([
        signer, "delta-verify", regular_file(base), regular_file(directory / PATCH),
        version, channel, validate_hex(manifest["base_sha256"], 32),
        validate_hex(manifest["patch_sha256"], 32), validate_hex(manifest["target_sha256"], 32),
        str(size), public_key, validate_hex(package["signature"], 64),
    ])
    return manifest


def build_delta(directory: Path, base: Path, target: Path, version: str, channel: str,
                signer: Path, seed: bytes, key: str) -> dict:
    base = regular_file(base)
    target = regular_file(target)
    fields = signer_fields(signer, ["delta-create", base, target, directory / PATCH, version, channel], seed)
    if validate_hex(fields["public_key"], 32) != key:
        raise ValueError("signing seed does not match the independently pinned public key")
    manifest = {
        "version": version,
        "channel": channel,
        "base_sha256": validate_hex(fields["base_sha256"], 32),
        "patch_sha256": validate_hex(fields["patch_sha256"], 32),
        "target_sha256": validate_hex(fields["target_sha256"], 32),
        "target_size_bytes": int(fields["target_size_bytes"]),
    }
    if file_record(target) != {
        "sha256": manifest["target_sha256"], "size_bytes": manifest["target_size_bytes"],
    }:
        raise ValueError("target size or SHA-256 differs from the verified delta")
    if file_record(directory / PATCH)["sha256"] != manifest["patch_sha256"]:
        raise ValueError("delta binary SHA-256 mismatch")
    (directory / MANIFEST).write_bytes(json_bytes({
        "format": "petal-ptdp-v1",
        "manifest": manifest,
        "signature": validate_hex(fields["signature"], 64),
        "public_key": key,
        "signing": "test" if key == TEST_PUBLIC_KEY else "release",
    }))
    return verify_delta(directory, base, signer, key)


def self_test(signer: Path) -> None:
    with TemporaryDirectory(prefix="petal-delta-test-") as scratch:
        root = Path(scratch)
        base = root / "old.bin"
        target = root / "new.bin"
        base.write_bytes(b"petal-old-" + b"unchanged" * 20)
        target.write_bytes(b"petal-next-" + b"unchanged" * 20)
        first = root / "first"
        second = root / "second"
        first.mkdir()
        second.mkdir()
        for directory in (first, second):
            build_delta(directory, base, target, "1.0.0", "stable", signer, TEST_SEED, TEST_PUBLIC_KEY)
        for filename in (PATCH, MANIFEST):
            if (first / filename).read_bytes() != (second / filename).read_bytes():
                raise ValueError("identical inputs produced differing delta artifacts")
        candidate = first / MANIFEST
        package = json.loads(candidate.read_bytes())
        original = candidate.read_bytes()
        package["manifest"]["version"] = "1.0.1"
        candidate.write_bytes(json_bytes(package))
        expect_rejection(first, base, signer, "signature")
        candidate.write_bytes(original)
        with (first / PATCH).open("ab") as handle:
            handle.write(b"x")
        expect_rejection(first, base, signer, "patch SHA-256")
    print("PASS: deterministic signed PTDP round trip, SHA-256 and Ed25519 verified, tampering rejected.")


def expect_rejection(directory: Path, base: Path, signer: Path, reason: str) -> None:
    try:
        verify_delta(directory, base, signer, TEST_PUBLIC_KEY)
    except ValueError as error:
        if reason in str(error):
            return
        raise
    raise ValueError(f"tampered delta was accepted despite invalid {reason}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--dry-run", action="store_true", help="Sign and verify in a temporary directory.")
    modes.add_argument("--stage-only", action="store_true", help="Write verified local staging files.")
    modes.add_argument("--verify", type=Path, help="Verify an existing delta directory.")
    modes.add_argument("--self-test", action="store_true", help="Run offline integrity tests.")
    parser.add_argument("--base", type=Path)
    parser.add_argument("--target", type=Path)
    parser.add_argument("--version", type=version_text)
    parser.add_argument("--channel", choices=CHANNELS, default="stable")
    parser.add_argument("--output", type=Path)
    add_signing_arguments(parser)
    args = parser.parse_args()
    try:
        signer = signer_path(args.signer)
        if args.self_test:
            self_test(signer)
            return 0
        if args.base is None:
            raise ValueError("--base is required")
        if args.verify:
            _, key = signing_key(args, preview=False, verify=True)
            manifest = verify_delta(args.verify, args.base, signer, key)
        else:
            if args.target is None or args.version is None:
                raise ValueError("--target and --version are required to build a delta")
            seed, key = signing_key(args, preview=args.dry_run or args.stage_only)
            destination = None if args.dry_run else (
                args.output or ROOT / "target/release-delta" / args.version
            )
            with staged_output(destination) as directory:
                manifest = build_delta(directory, args.base, args.target, args.version,
                                       args.channel, signer, seed, key)
        print(f"PASS: signed delta {manifest['version']} reconstructs "
              f"{manifest['target_size_bytes']:,} bytes, SHA-256 {manifest['target_sha256']}")
        return 0
    except (KeyError, OSError, TypeError, ValueError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
