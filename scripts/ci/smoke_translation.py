#!/usr/bin/env python3
"""Exercise the native translation utility's binary handshake and EOF exit."""

import argparse
import gzip
import hashlib
from pathlib import Path
import struct
import subprocess
import urllib.request

MODEL_BASE = (
    "https://storage.googleapis.com/moz-fx-translations-data--303e-prod-translations-data/"
    "models/en-es/retrain_hr_fix_names_CUAEXUHoQum_cFqh-ZAryw/exported/"
)
ASSETS = {
    "model.enes.intgemm.alphas.bin": (
        31561787, "3b1c399511c01c84c36fae5c0524df44096288efdc8236e182b5c97d7ad2244c"
    ),
    "vocab.enes.spm": (
        816054, "5ae254fa9b15aa182e70fd2a6186b1333c63a29a48043a9224c6aa4fcac058ad"
    ),
    "lex.50.50.enes.s2t.bin": (
        4198436, "7d51237c0a07027dcd61643cfbbb0f8c48597d19907ef53d2cae9d6bec2cf25c"
    ),
}
HEADER = struct.Struct("<2sBBIQ")


def verify(data: bytes, length: int, digest: str) -> bool:
    return len(data) == length and hashlib.sha256(data).hexdigest() == digest


def model_args(directory: Path) -> list[str]:
    directory.mkdir(parents=True, exist_ok=True)
    for name, (length, digest) in ASSETS.items():
        file = directory / name
        if file.is_file() and verify(file.read_bytes(), length, digest):
            continue
        with urllib.request.urlopen(MODEL_BASE + name + ".gz", timeout=60) as response:
            with gzip.GzipFile(fileobj=response) as archive:
                data = archive.read(length + 1)
        if not verify(data, length, digest):
            raise RuntimeError(f"unexpected Mozilla model contents for {name}")
        file.write_bytes(data)
    model, vocab, shortlist = (str(directory.resolve() / name) for name in ASSETS)
    return [model, vocab, vocab, shortlist, "int8shiftAlphaAll"]


def read(data: bytes, offset: int, kind: int, request_id: int) -> tuple[bytes, int]:
    magic, version, observed_kind, length, observed_id = HEADER.unpack_from(data, offset)
    assert (magic, version, observed_kind, observed_id) == (b"PT", 1, kind, request_id)
    start = offset + HEADER.size
    end = start + length
    assert length <= 8192 and end <= len(data)
    return data[start:end], end


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("utility", type=Path)
    parser.add_argument("--model-dir", type=Path, help="Downloads pinned smoke assets if absent")
    args = parser.parse_args()
    command = [str(args.utility.resolve())]
    text = "Hello, world!\n".encode()
    if args.model_dir:
        command.extend(model_args(args.model_dir))
    else:
        text = "ação\nUTF-8".encode()
    request = HEADER.pack(b"PT", 1, 2, len(text), 17) + text
    result = subprocess.run(command, input=request, capture_output=True, timeout=35)
    if result.returncode:
        raise RuntimeError(
            f"utility exited {result.returncode}: {result.stderr.decode(errors='replace')}"
        )
    ready, offset = read(result.stdout, 0, 1, 0)
    assert not ready
    translated, end = read(result.stdout, offset, 3, 17)
    assert end == len(result.stdout)
    if args.model_dir:
        assert "hola" in translated.decode().casefold(), translated
    else:
        assert translated == b"[native mock] " + text
    print("Native utility handshake, translation frame, and EOF exit verified")


if __name__ == "__main__":
    main()
