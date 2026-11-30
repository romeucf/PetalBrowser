#!/usr/bin/env python3
"""Stage, build, or verify Petal's signed Petal installer inventory."""

from __future__ import annotations

import argparse
import json
import platform
import plistlib
import shutil
import struct
import sys
import tomllib
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from tempfile import TemporaryDirectory

from release_common import (
    ROOT, TEST_PUBLIC_KEY, TEST_SEED, add_signing_arguments, file_record, json_bytes,
    regular_file, run_command, signer_fields, signer_path, signing_key, staged_output,
    validate_hex, version_text,
)

PACKAGING = ROOT / "packaging"
NOTICE = "RELEASE-NOTICE.txt"
WIX = PACKAGING / "windows/petal-browser.wxs"
WINDOWS_ICON = ROOT / "assets/windows/petal.ico"
MAC_APP = "Petal Browser Bootstrap.app/Contents"


@dataclass(frozen=True)
class Layout:
    binary: str
    license: str
    notice: str
    metadata: str | None
    extension: str

    @property
    def paths(self) -> set[str]:
        paths = {self.binary, self.license, self.notice}
        if self.metadata is not None:
            paths.add(self.metadata)
        return paths


LAYOUTS = {
    "windows-x64": Layout("petal-browser.exe", "LICENSE", NOTICE, None, ".msi"),
    "linux-x64": Layout("usr/bin/petal-browser", "usr/share/doc/petal-browser/copyright",
                        f"usr/share/doc/petal-browser/{NOTICE}", "DEBIAN/control", ".deb"),
    "macos-arm64": Layout(f"{MAC_APP}/MacOS/petal-browser", f"{MAC_APP}/Resources/LICENSE",
                          f"{MAC_APP}/Resources/{NOTICE}", f"{MAC_APP}/Info.plist", ".pkg"),
}


def variant(target: str) -> str:
    return "browser" if target == "windows-x64" else "bootstrap"


def active_target() -> str | None:
    system = platform.system()
    machine = platform.machine().lower()
    if system == "Windows" and machine in ("amd64", "x86_64"):
        return "windows-x64"
    if system == "Linux" and machine == "x86_64":
        return "linux-x64"
    if system == "Darwin" and machine in ("arm64", "aarch64"):
        return "macos-arm64"
    return None


def source_version() -> str:
    cargo = tomllib.loads((ROOT / "crates/petal-browser/Cargo.toml").read_text(encoding="utf-8"))
    return version_text(cargo["package"]["version"])


def validate_executable(path: Path, target: str) -> None:
    with regular_file(path).open("rb") as handle:
        header = handle.read(64)
        if target == "windows-x64" and header[:2] == b"MZ" and len(header) == 64:
            handle.seek(struct.unpack_from("<I", header, 60)[0])
            if handle.read(6) == b"PE\0\0\x64\x86":
                return
        if target == "linux-x64" and header[:6] == b"\x7fELF\x02\x01" and header[18:20] == b"\x3e\x00":
            return
        if target == "macos-arm64" and header[:8] == b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01":
            return
    raise ValueError(f"input binary does not match {target}: {path}")


def audit_wix(source: str) -> None:
    # WiX processes includes and conditionals before parsing the XML tree.
    if "<?" in source or "<!" in source:
        raise ValueError("WiX manifest may not use preprocessor elements or declarations")
    namespace = "{http://wixtoolset.org/schemas/v4/wxs}"
    allowed = {
        "Wix": set(),
        "Package": {"Name", "Manufacturer", "Version", "UpgradeCode", "Scope"},
        "MajorUpgrade": {"DowngradeErrorMessage"},
        "Icon": {"Id", "SourceFile"},
        "Property": {"Id", "Value"},
        "MediaTemplate": {"EmbedCab"},
        "StandardDirectory": {"Id"},
        "Directory": {"Id", "Name"},
        "Component": {"Id", "Guid", "Bitness"},
        "File": {"Id", "Source", "KeyPath"},
        "Feature": {"Id", "Title", "Level"},
        "ComponentRef": {"Id"},
    }
    root = ET.fromstring(source)
    for element in root.iter():
        name = element.tag.removeprefix(namespace)
        if not element.tag.startswith(namespace) or name not in allowed or set(element.attrib) != allowed[name]:
            raise ValueError(f"unexpected WiX installer entry: {name}")
    packages = root.findall(f"{namespace}Package")
    icons = root.findall(f".//{namespace}Icon")
    properties = root.findall(f".//{namespace}Property")
    folders = root.findall(f".//{namespace}StandardDirectory")
    directories = root.findall(f".//{namespace}Directory")
    components = root.findall(f".//{namespace}Component")
    references = root.findall(f".//{namespace}ComponentRef")
    files = root.findall(f".//{namespace}File")
    if (
        root.tag != f"{namespace}Wix"
        or len(packages) != 1
        or packages[0].attrib["Version"] != "$(var.PetalVersion)"
        or packages[0].attrib["Scope"] != "perMachine"
        or len(icons) != 1
        or icons[0].attrib != {"Id": "petal.ico", "SourceFile": "$(var.BrandIcon)"}
        or len(properties) != 1
        or properties[0].attrib != {"Id": "ARPPRODUCTICON", "Value": "petal.ico"}
        or len(folders) != 1
        or folders[0].attrib["Id"] != "ProgramFiles64Folder"
        or len(directories) != 1
        or directories[0].attrib["Name"] != "Petal Browser"
        or packages[0].attrib["Name"] != "Petal Browser"
        or len(components) != len(files)
        or len(references) != len(components)
        or {ref.attrib["Id"] for ref in references} != {component.attrib["Id"] for component in components}
        or folders[0].find(f"{namespace}Directory") is not directories[0]
        or set(directories[0].findall(f"{namespace}Component")) != set(components)
        or any(
            component.attrib["Bitness"] != "always64"
            or len(component.findall(f"{namespace}File")) != 1
            for component in components
        )
        or len(files) != len(LAYOUTS["windows-x64"].paths)
        or {item.attrib["Source"] for item in files}
        != {f"$(var.PayloadDir)\\{name}" for name in LAYOUTS["windows-x64"].paths}
    ):
        raise ValueError("WiX installer differs from the expected per-machine file-only layout")


def audit_metadata(payload: Path, target: str, version: str) -> None:
    layout = LAYOUTS[target]
    if target == "windows-x64":
        audit_wix(WIX.read_text(encoding="utf-8"))
    elif target == "linux-x64":
        lines = (payload / layout.metadata).read_text(encoding="utf-8").splitlines()
        fields = dict(line.split(": ", 1) for line in lines)
        allowed = {"Package", "Version", "Section", "Priority", "Architecture", "Maintainer",
                   "Depends", "Homepage", "Description"}
        if set(fields) != allowed or len(lines) != len(allowed) or any(
            fields[name] != val for name, val in {
                "Package": "petal-browser", "Version": version, "Architecture": "amd64",
                "Depends": "libc6, libgcc-s1, libstdc++6",
            }.items()
        ):
            raise ValueError("Debian control metadata differs from the expected package")
    else:
        expected = {
            "CFBundleIdentifier": "org.petalbrowser.bootstrap", "CFBundleExecutable": "petal-browser",
            "CFBundleName": "Petal Browser Bootstrap", "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version, "CFBundleVersion": version,
        }
        if plistlib.loads((payload / layout.metadata).read_bytes()) != expected:
            raise ValueError("macOS app metadata differs from the expected foreground bundle")


def payload_records(payload: Path, target: str, version: str) -> dict:
    if is_link(payload) or not payload.is_dir():
        raise ValueError("expected a regular payload directory")
    inventory = {}
    expected = LAYOUTS[target].paths
    expected_dirs = {parent.as_posix() for name in expected for parent in PurePosixPath(name).parents}
    for path in payload.rglob("*"):
        relative = path.relative_to(payload).as_posix()
        if is_link(path):
            raise ValueError(f"links are not allowed in the installer payload: {path}")
        if path.is_dir():
            if relative not in expected_dirs:
                raise ValueError(f"unexpected installer directory: {relative}")
        else:
            inventory[relative] = path
    if inventory.keys() != expected:
        raise ValueError("installer payload contains missing or unexpected files")
    audit_metadata(payload, target, version)
    validate_executable(payload / LAYOUTS[target].binary, target)
    return {name: file_record(path) for name, path in sorted(inventory.items())}


def is_link(path: Path) -> bool:
    return path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction())


def stage_files(payload: Path, binary: Path, target: str, version: str) -> None:
    layout = LAYOUTS[target]
    for source, relative in ((binary, layout.binary), (ROOT / "LICENSE", layout.license),
                             (PACKAGING / NOTICE, layout.notice)):
        dest = payload / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(regular_file(source), dest)
    (payload / layout.binary).chmod(0o755)
    if layout.metadata is not None:
        template = PACKAGING / ("linux/control.in" if target == "linux-x64" else "macos/Info.plist.in")
        metadata = payload / layout.metadata
        metadata.parent.mkdir(parents=True, exist_ok=True)
        metadata.write_bytes(template.read_bytes().replace(b"@VERSION@", version.encode("ascii")))


def stem(target: str, version: str) -> str:
    return f"petal-browser-{version}-{target}"


def native_package(bundle: Path, target: str, version: str, wix: str) -> Path:
    if active_target() != target:
        raise ValueError(f"native package creation requires a {target} host. Use --stage-only to stage")
    payload = bundle / "payload"
    package = bundle / (stem(target, version) + LAYOUTS[target].extension)
    if target == "windows-x64":
        tool = ["dotnet", wix] if Path(wix).suffix.lower() == ".dll" else [wix]
        run_command([*tool, "build", "-arch", "x64", "-d", f"PetalVersion={version}",
                     "-d", f"PayloadDir={payload}", "-d", f"BrandIcon={regular_file(WINDOWS_ICON)}",
                     "-o", package, WIX])
    elif target == "linux-x64":
        run_command(["dpkg-deb", "--root-owner-group", "--build", payload, package])
    else:
        run_command(["pkgbuild", "--root", payload, "--install-location", "/Applications",
                     "--identifier", "org.petalbrowser.bootstrap", "--version", version, package])
    return regular_file(package)


def metadata_paths(bundle: Path, target: str, version: str) -> tuple[Path, Path, Path]:
    label = stem(target, version)
    return tuple(bundle / (label + suffix) for suffix in (".release.json", ".sig", ".sha256"))


def checksum_bytes(inventory: dict) -> bytes:
    files = {f"payload/{path}": info["sha256"] for path, info in inventory["payload"].items()}
    if inventory["installer"] is not None:
        files[inventory["installer"]["path"]] = inventory["installer"]["sha256"]
    return "".join(f"{validate_hex(digest, 32)}  {path}\n"
                   for path, digest in sorted(files.items())).encode("ascii")


def verify_bundle(bundle: Path, target: str, version: str, signer: Path, key: str,
                  require_payload: bool = False) -> dict:
    manifest, signature, sums = metadata_paths(bundle, target, version)
    sig = validate_hex(regular_file(signature).read_text(encoding="ascii").strip(), 64)
    run_command([signer, "inventory-verify", regular_file(manifest), key, sig])
    inventory = json.loads(manifest.read_bytes())
    layout = LAYOUTS[target]
    if (
        inventory["schema_version"] != 1
        or inventory["variant"] != variant(target)
        or inventory["version"] != version
        or inventory["target"] != target
        or validate_hex(inventory["public_key"], 32) != key
        or inventory["signing"] != ("test" if key == TEST_PUBLIC_KEY else "release")
        or set(inventory["payload"]) != layout.paths
        or inventory["binary"] != {"path": layout.binary, **inventory["payload"][layout.binary]}
    ):
        raise ValueError("signed inventory does not match the expected release identity or layout")
    if regular_file(sums).read_bytes() != checksum_bytes(inventory):
        raise ValueError("SHA-256 sidecar differs from the signed inventory")
    payload = bundle / "payload"
    installer = inventory["installer"]
    if require_payload or installer is None or payload.exists() or payload.is_symlink():
        if payload_records(payload, target, version) != inventory["payload"]:
            raise ValueError("payload SHA-256 or size differs from signed inventory")
    if installer is not None:
        name = stem(target, version) + layout.extension
        if key == TEST_PUBLIC_KEY or installer != {"path": name, **file_record(bundle / name)}:
            raise ValueError("installer SHA-256, size, or signing identity differs from signed inventory")
    return inventory


def sign_windows(path: Path, signtool: str, thumbprint: str) -> None:
    run_command([signtool, "sign", "/sha1", thumbprint, "/fd", "SHA256",
                 "/tr", "http://timestamp.digicert.com", "/td", "SHA256", path])
    run_command([signtool, "verify", "/pa", "/all", "/tw", path])


def build_bundle(bundle: Path, binary: Path, target: str, version: str, signer: Path, seed: bytes,
                 key: str, native: bool, wix: str, authenticode: tuple[str, str] | None = None) -> dict:
    stage_files(bundle / "payload", binary, target, version)
    relative = LAYOUTS[target].binary
    if native and target == "windows-x64":
        if authenticode is None:
            raise ValueError("Windows production packaging requires a signing certificate and SignTool")
        sign_windows(bundle / "payload" / relative, *authenticode)
    records = payload_records(bundle / "payload", target, version)
    installer = native_package(bundle, target, version, wix) if native else None
    if installer is not None and authenticode is not None:
        sign_windows(installer, *authenticode)
    inventory = {
        "schema_version": 1, "variant": variant(target), "version": version, "target": target,
        "signing": "test" if key == TEST_PUBLIC_KEY else "release", "public_key": key,
        "binary": {"path": relative, **records[relative]}, "payload": records,
        "installer": {"path": installer.name, **file_record(installer)} if installer else None,
    }
    manifest, signature, sums = metadata_paths(bundle, target, version)
    manifest.write_bytes(json_bytes(inventory))
    result = signer_fields(signer, ["inventory-sign", manifest], seed)
    if validate_hex(result["public_key"], 32) != key:
        raise ValueError("signing seed does not match the independently pinned public key")
    signature.write_text(validate_hex(result["signature"], 64) + "\n", encoding="ascii")
    sums.write_bytes(checksum_bytes(inventory))
    return verify_bundle(bundle, target, version, signer, key, require_payload=True)


def self_test(signer: Path) -> None:
    with TemporaryDirectory(prefix="petal-packaging-test-") as scratch:
        root = Path(scratch)
        fixtures = {
            "windows-x64": b"MZ" + bytes(58) + struct.pack("<I", 64) + b"PE\0\0\x64\x86",
            "linux-x64": b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00",
            "macos-arm64": b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01",
        }
        for target, header in fixtures.items():
            binary = root / f"{target}.bin"
            binary.write_bytes(header + bytes(64))
            with staged_output(root / target) as bundle:
                build_bundle(bundle, binary, target, "1.0.0", signer, TEST_SEED, TEST_PUBLIC_KEY,
                             native=False, wix="wix")
            installed = root / target
            verify_bundle(installed, target, "1.0.0", signer, TEST_PUBLIC_KEY)
            manifest, _, _ = metadata_paths(installed, target, "1.0.0")
            original = manifest.read_bytes()
            manifest.write_bytes(original.replace(b'"version": "1.0.0"', b'"version": "1.0.1"'))
            expect_rejection(installed, target, signer, "inventory signature")
            manifest.write_bytes(original)
            with (installed / "payload" / LAYOUTS[target].binary).open("ab") as handle:
                handle.write(b"tampered")
            expect_rejection(installed, target, signer, "payload SHA-256")
        rejected = root / "unsigned-production"
        rejected.mkdir()
        try:
            build_bundle(rejected, root / "windows-x64.bin", "windows-x64", "1.0.0", signer,
                         TEST_SEED, TEST_PUBLIC_KEY, native=True, wix="wix")
        except ValueError as error:
            if "requires a signing certificate" not in str(error):
                raise
        else:
            raise ValueError("production Windows packaging accepted missing Authenticode credentials")
        try:
            audit_wix(WIX.read_text(encoding="utf-8").replace("</Package>", "<ServiceInstall /></Package>"))
        except ValueError as error:
            if "ServiceInstall" not in str(error):
                raise
        else:
            raise ValueError("unexpected installer startup service passed audit")
    print("PASS: Windows MSI, Linux DEB and macOS PKG staging layouts and signatures verified offline.")


def expect_rejection(bundle: Path, target: str, signer: Path, reason: str) -> None:
    try:
        verify_bundle(bundle, target, "1.0.0", signer, TEST_PUBLIC_KEY)
    except ValueError as error:
        if reason in str(error):
            return
        raise
    raise ValueError(f"tampered release passed verification despite invalid {reason}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--dry-run", action="store_true", help="Verify temporary staging and signature.")
    modes.add_argument("--stage-only", action="store_true", help="Keep verified staging without native tools.")
    modes.add_argument("--verify", type=Path, help="Verify signed staging or downloaded installer files.")
    modes.add_argument("--self-test", action="store_true", help="Exercise all layouts with synthetic headers.")
    parser.add_argument("--target", choices=LAYOUTS, default=active_target())
    parser.add_argument("--version", type=version_text, help="Defaults to the petal-browser package version.")
    parser.add_argument("--binary", type=Path, help="Release executable for the selected target.")
    parser.add_argument("--output", type=Path, help="New staging or release output directory.")
    parser.add_argument("--wix", default="wix", help="WiX executable or tool DLL for native MSI builds.")
    parser.add_argument("--signtool", default="signtool", help="Windows SDK SignTool executable.")
    parser.add_argument("--certificate-thumbprint", help="SHA-1 thumbprint of the production certificate in the current user store.")
    add_signing_arguments(parser)
    args = parser.parse_args()
    try:
        signer = signer_path(args.signer)
        if args.self_test:
            self_test(signer)
            return 0
        if args.target is None:
            raise ValueError("select a supported --target")
        version = args.version or source_version()
        if args.verify:
            _, key = signing_key(args, preview=False, verify=True)
            inventory = verify_bundle(args.verify, args.target, version, signer, key)
        else:
            if version != source_version():
                raise ValueError("release version must match petal-browser's Cargo package version")
            binary = args.binary
            if binary is None:
                if active_target() != args.target:
                    raise ValueError("--binary is required for cross-platform staging")
                binary = ROOT / "target/release" / Path(LAYOUTS[args.target].binary).name
            preview = args.dry_run or args.stage_only
            seed, key = signing_key(args, preview)
            destination = None if args.dry_run else (
                args.output or ROOT / "target/release-bundles" / stem(args.target, version)
            )
            with staged_output(destination) as bundle:
                inventory = build_bundle(bundle, binary, args.target, version, signer, seed, key,
                                         native=not preview, wix=args.wix,
                                         authenticode=(args.signtool, validate_hex(args.certificate_thumbprint, 20))
                                         if not preview and args.target == "windows-x64" and args.certificate_thumbprint
                                         else None)
        print(f"PASS: {args.target} {version} {inventory['variant']} inventory "
              f"and {inventory['signing']} signature verified")
        print(f"Release executable: {inventory['binary']['size_bytes']:,} bytes")
        print(f"SHA-256: {inventory['binary']['sha256']}")
        return 0
    except (ET.ParseError, KeyError, OSError, TypeError, ValueError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
