"""Emit the pinned public key or a signed Workbench Windows update manifest."""
import argparse
import base64
import getpass
import hashlib
import json
from pathlib import Path
import re

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils


def b64(value):
    return base64.b64encode(value).decode("ascii")


def seal(key, document):
    payload = json.dumps(document, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    r, s = utils.decode_dss_signature(key.sign(payload, ec.ECDSA(hashes.SHA256())))
    return dict(payload_base64=b64(payload), signature_base64=b64(r.to_bytes(32, "big") + s.to_bytes(32, "big")))


def address(raw):
    match = re.fullmatch(r"https://([A-Za-z0-9.-]+)(?::([0-9]{1,5}))?(/[^\s]+)", raw)
    if not match:
        raise ValueError("update URL must be a named HTTPS file")
    host, port, path = match.groups()
    labels = host.split(".")
    if (len(host) > 253 or len(labels) < 2 or not all(
        re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?", label)
        for label in labels
    ) or not 1 <= int(port or 443) <= 65535 or len(path[1:]) > 2048 or not all(
        item not in (".", "..") and re.fullmatch(r"[A-Za-z0-9._~-]+", item)
        for item in path[1:].split("/")
    )):
        raise ValueError("invalid HTTPS update URL")
    return host.lower(), int(port or 443)


def key_from(args):
    password = getpass.getpass("Signing key password: ").encode() if args.prompt_key_password else None
    key = serialization.load_pem_private_key(args.key.read_bytes(), password=password)
    if not isinstance(key, ec.EllipticCurvePrivateKey) or not isinstance(key.curve, ec.SECP256R1):
        raise ValueError("an ECDSA P-256 signing key is required")
    return key


def signed(key, bundle, setup, manifest_url, setup_url, notes):
    meta = json.loads(bundle.read_text(encoding="utf-8"))
    version = meta["version"]
    if meta["schema_version"] != 1 or not re.fullmatch(r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}", version):
        raise ValueError("invalid Windows bundle version")
    if address(manifest_url) != address(setup_url) or manifest_url == setup_url:
        raise ValueError("Setup and manifest must be distinct files from the same HTTPS origin")
    if len(notes.encode("utf-8")) > 4096:
        raise ValueError("update notes exceed 4096 UTF-8 bytes")
    setup_hash = hashlib.sha256()
    size = 0
    with setup.open("rb") as file:
        if file.read(2) != b"MZ":
            raise ValueError("Setup is not a Windows executable")
        file.seek(0)
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            size += len(chunk)
            if size > 1024**3:
                raise ValueError("Setup exceeds the 1 GiB client limit")
            setup_hash.update(chunk)
    return seal(key, dict(schema_version=1, platform="windows-x64", version=version,
                          setup_url=setup_url, size=size, sha256=setup_hash.hexdigest(), notes=notes))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    public = commands.add_parser("public-key")
    manifest = commands.add_parser("sign")
    for command in (public, manifest):
        command.add_argument("--key", type=Path, required=True)
        command.add_argument("--prompt-key-password", action="store_true")
    manifest.add_argument("--bundle", type=Path, required=True)
    manifest.add_argument("--setup", type=Path, required=True)
    manifest.add_argument("--manifest-url", required=True)
    manifest.add_argument("--setup-url", required=True)
    manifest.add_argument("--notes", type=Path)
    manifest.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        key = key_from(args)
        if args.command == "public-key":
            point = key.public_key().public_numbers()
            print(b64(point.x.to_bytes(32, "big") + point.y.to_bytes(32, "big")))
        else:
            notes = args.notes.read_text(encoding="utf-8").strip() if args.notes else ""
            data = signed(key, args.bundle, args.setup, args.manifest_url, args.setup_url, notes)
            with args.output.open("x", encoding="utf-8", newline="\n") as file:
                json.dump(data, file, separators=(",", ":"))
                file.write("\n")
    except (OSError, TypeError, KeyError, ValueError) as exc:
        parser.exit(1, f"update-manifest: {exc}\n")


if __name__ == "__main__":
    main()
