"""Shared offline staging and signing helpers for the release commands."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
SEED_ENV = "PETAL_RELEASE_SIGNING_SEED"
# Published RFC 8032 test vector. Its signing key is public.
TEST_SEED = bytes.fromhex(
    "9d61b19deffd5a60ba844af492ec2cc4"
    "4449c5697b326919703bac031cae7f60"
)
TEST_PUBLIC_KEY = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"


def version_text(value: str) -> str:
    if re.fullmatch(r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}", value) is None:
        raise ValueError("expected numeric major.minor.patch release version")
    major, minor, patch = map(int, value.split("."))
    if major > 255 or minor > 255 or patch > 65535:
        raise ValueError("release version exceeds MSI version field bounds")
    return value


def validate_hex(value: object, size: int) -> str:
    if not isinstance(value, str) or re.fullmatch(rf"[0-9A-Fa-f]{{{size * 2}}}", value) is None:
        raise ValueError(f"expected {size}-byte hexadecimal metadata")
    return value.lower()


def run_command(command, input_bytes: bytes | None = None) -> str:
    # Packaging tools and Cargo do not inherit the signing secret.
    env = {key: value for key, value in os.environ.items() if key.upper() != SEED_ENV}
    result = subprocess.run(
        [os.fspath(arg) for arg in command],
        input=input_bytes,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=False,
    )
    if result.returncode:
        diagnostic = (result.stderr or result.stdout).decode("utf-8", errors="replace").strip()
        raise ValueError(f"{Path(command[0]).name} exited {result.returncode}: {diagnostic}")
    return result.stdout.decode("utf-8", errors="replace")


def signer_path(override: Path | None) -> Path:
    if override is not None:
        return regular_file(override).resolve()
    target = ROOT / "target" / "release-tools"
    run_command(["cargo", "build", "--locked", "--manifest-path", ROOT / "Cargo.toml",
                 "-p", "petal-core", "--example", "release_signer", "--target-dir", target])
    name = "release_signer.exe" if os.name == "nt" else "release_signer"
    return regular_file(target / "debug" / "examples" / name)


def signer_fields(signer: Path, command, seed: bytes) -> dict[str, str]:
    response = run_command([signer, *command], seed)
    return dict(line.split("=", 1) for line in response.splitlines())


def add_signing_arguments(parser) -> None:
    parser.add_argument("--key-file", type=Path, help="32 raw seed bytes or a 64-digit hex seed file.")
    parser.add_argument("--public-key", help="Pinned 32-byte Ed25519 public key in hexadecimal.")
    parser.add_argument("--test-key", action="store_true", help="Use the public RFC test key in preview mode.")
    parser.add_argument("--signer", type=Path, help="Use an already-built Petal release_signer.")


def signing_key(args, preview: bool, verify: bool = False) -> tuple[bytes | None, str]:
    if args.test_key:
        if not (preview or verify) or args.key_file is not None or args.public_key:
            raise ValueError("the test key is restricted to preview and verification and takes no key arguments")
        return (None if verify else TEST_SEED), TEST_PUBLIC_KEY
    key = validate_hex(args.public_key, 32)
    if key == TEST_PUBLIC_KEY:
        raise ValueError("the public test key requires --test-key")
    if verify:
        return None, key
    if args.key_file is not None:
        raw = regular_file(args.key_file).read_bytes()
        seed = raw if len(raw) == 32 else bytes.fromhex(validate_hex(raw.decode("ascii").strip(), 32))
    else:
        seed = bytes.fromhex(validate_hex(os.environ.get(SEED_ENV), 32))
    if seed == TEST_SEED:
        raise ValueError("the public test seed requires --test-key")
    return seed, key


def regular_file(path: Path) -> Path:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"expected a regular file: {path}")
    return path


def file_record(path: Path) -> dict[str, int | str]:
    with regular_file(path).open("rb") as handle:
        size = os.fstat(handle.fileno()).st_size
        digest = hashlib.file_digest(handle, "sha256").hexdigest()
    return {"size_bytes": size, "sha256": digest}


def json_bytes(value) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode("utf-8")


@contextmanager
def staged_output(destination: Path | None):
    """Prepare in a fresh temporary directory and move only verified output into place."""
    parent = None
    if destination is not None:
        destination = destination.absolute()
        if destination.exists() or destination.is_symlink():
            raise ValueError(f"output directory already exists: {destination}")
        parent = destination.parent.resolve()
        parent.mkdir(parents=True, exist_ok=True)
        destination = parent / destination.name
    with TemporaryDirectory(prefix="petal-release-", dir=parent) as scratch:
        bundle = Path(scratch) / "bundle"
        bundle.mkdir()
        yield bundle
        if destination is not None:
            if destination.exists() or destination.is_symlink():
                raise ValueError(f"output directory already exists: {destination}")
            bundle.rename(destination)
