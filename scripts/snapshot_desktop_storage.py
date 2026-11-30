#!/usr/bin/env python3
"""Copy and restore the local DroidHub Desktop data used for rollback."""

from __future__ import annotations

import argparse
from contextlib import closing, contextmanager
import hashlib
import json
from pathlib import Path
import re
import shutil
import sqlite3
import sys
import time
from urllib.parse import urlsplit

if __package__:
    from . import snapshot_desktop_journal as journal
else:
    import snapshot_desktop_journal as journal

MANIFEST = "manifest.json"
FORMAT = "droidhub-desktop-storage-snapshot"
VERSION = 1
GROUP_FILES = {"device-groups.json", "device-aliases.json"}
HUB = "hub_connection.json"
RUNS = "script-runs.sqlite3"
NETWORK = "network-profiles.sqlite3"
VAULT = "vault.dhv"
USB_INPUT = "usb-input.sqlite3"
LINKS = re.compile(r"links_[0-9a-f]{64}\.json")
DIGEST = re.compile(r"[0-9a-f]{64}")
PROXY_STATE = {"serial", "original", "confirmed", "requested", "action", "operation_id",
               "transport_id", "updated_at"}
MAX_ERROR_LENGTH = 200


class StorageSnapshotError(Exception):
    pass


class StorageSourceError(StorageSnapshotError):
    pass


class StorageOutputExistsError(StorageSnapshotError):
    pass


class StorageValidationError(StorageSnapshotError):
    pass


class StorageSymlinkError(StorageSnapshotError):
    pass


def _kind(name: str) -> str | None:
    if name == VAULT:
        return "vault"
    if name in {RUNS, NETWORK, USB_INPUT}:
        return "sqlite"
    if name in GROUP_FILES or name == HUB or LINKS.fullmatch(name):
        return "json"
    return None


def _require_regular(path: Path) -> None:
    if path.is_symlink():
        raise StorageSymlinkError(f"Symbolic link found for {path.name}")
    if not path.is_file():
        raise StorageValidationError(f"Missing or invalid file: {path.name}")


def _check_source(source: Path) -> None:
    if source.is_symlink():
        raise StorageSymlinkError("Source directory is a symbolic link")
    if not source.is_dir():
        raise StorageSourceError("Source must be an existing directory")


@contextmanager
def _new_output(path: Path):
    try:
        path.mkdir(mode=0o700)
    except FileExistsError:
        raise StorageOutputExistsError("Output already exists") from None
    completed = False
    try:
        path.chmod(0o700)
        yield
        completed = True
    finally:
        if not completed:
            shutil.rmtree(path)


def _object(pairs: list[tuple]) -> dict:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate JSON field")
    return result


def _invalid_constant(_value: str) -> None:
    raise ValueError("Non-finite JSON number")


def _read_json(path: Path) -> dict:
    try:
        value = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_object,
                           parse_constant=_invalid_constant)
    except (ValueError, RecursionError):
        raise StorageValidationError(f"Invalid JSON in {path.name}") from None
    if not isinstance(value, dict):
        raise StorageValidationError(f"Expected a JSON object in {path.name}")
    return value


def _validate_json(path: Path) -> None:
    document = _read_json(path)
    if path.name != HUB:
        return
    if document.keys() != {"url", "connect_on_startup"} or type(document["connect_on_startup"]) is not bool:
        raise StorageValidationError("Invalid Hub settings fields")
    url = document["url"]
    if not isinstance(url, str):
        raise StorageValidationError("Invalid Hub settings URL")
    if not url:
        return
    try:
        if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in url) or "?" in url or "#" in url:
            raise ValueError
        parsed = urlsplit(url)
        if (not parsed.hostname or parsed.username is not None or parsed.port == 0
                or parsed.netloc.endswith(":") or parsed.scheme not in {"http", "https"}
                or (parsed.scheme == "http" and parsed.hostname not in {"localhost", "127.0.0.1", "::1"})):
            raise ValueError
    except ValueError:
        raise StorageValidationError("Invalid Hub settings URL") from None


def _check_sqlite(db: sqlite3.Connection, name: str) -> int | None:
    if db.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
        raise StorageValidationError(f"SQLite integrity check failed for {name}")
    if name == NETWORK:
        version, = db.execute("PRAGMA user_version").fetchone()
        if version not in {1, 2}:
            raise StorageValidationError(f"Unsupported schema in {name}")
        required = {"proxy_state": PROXY_STATE}
        if version == 2:
            required["http_proxy_profiles"] = {"name", "endpoint"}
    elif name == USB_INPUT:
        version = None
        required = {"input_commands": {"id", "target", "action", "status", "created"}}
    else:
        version = None
        required = {"runs": journal.REQUIRED_RUNS_COLUMNS,
                    "run_targets": journal.REQUIRED_RUN_TARGETS_COLUMNS}
    for table, expected in required.items():
        columns = {row[1] for row in db.execute(f"PRAGMA table_info({table})")}
        if not expected <= columns:
            raise StorageValidationError(f"Missing required columns in {name}")
    return version


def _seed_private_file(path: Path) -> None:
    with path.open("xb"):
        path.chmod(0o600)


def _validate_vault(path: Path) -> None:
    size = path.stat().st_size
    with path.open("rb") as source:
        header = source.read(5)
    valid = (header == b"DHV1M" and size >= 33) or (header == b"DHV1W" and size > 5)
    if not valid or size > 4 * 1024 * 1024:
        raise StorageValidationError("Invalid encrypted vault")


def _copy_bytes(source: Path, target: Path) -> None:
    _seed_private_file(target)
    with source.open("rb") as data, target.open("wb") as output:
        shutil.copyfileobj(data, output)


def _copy_sqlite(source: Path, target: Path) -> int | None:
    for suffix in journal.SQLITE_SIDECAR_SUFFIXES:
        sidecar = source.with_name(source.name + suffix)
        if sidecar.exists() or sidecar.is_symlink():
            _require_regular(sidecar)
    if source.name == RUNS:
        try:
            journal.create_snapshot(source, target)
        except journal.SnapshotError:
            raise StorageValidationError(f"Could not snapshot {RUNS}") from None
        return None

    _seed_private_file(target)
    deadline = time.monotonic() + 30

    def progress(_status, _remaining, _total):
        if time.monotonic() >= deadline:
            raise StorageValidationError(f"Backup timed out for {source.name}")

    with (closing(sqlite3.connect(journal.make_sqlite_ro_uri(source), uri=True, timeout=2)) as original,
          closing(sqlite3.connect(target, timeout=2)) as copied):
        original.backup(copied, pages=256, progress=progress, sleep=0.05)
        version = _check_sqlite(copied, source.name)
        if copied.execute("PRAGMA journal_mode = DELETE").fetchone() != ("delete",):
            raise StorageValidationError(f"Could not create standalone {source.name}")
    return version


def _record(path: Path, kind: str, version: int | None = None) -> dict:
    with path.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    record = {"name": path.name, "kind": kind, "sha256": digest, "size_bytes": path.stat().st_size}
    if version is not None:
        record["schema_version"] = version
    return record


def _manifest_digest(document: dict) -> str:
    return hashlib.sha256(json.dumps(document, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def _summary(action: str, records: list[dict]) -> dict:
    return {"ok": True, "action": action, "file_count": len(records),
            "files": [row["name"] for row in records], "manifest_version": VERSION}


def snapshot(source: Path | str, destination: Path | str) -> dict:
    """Snapshot allowed files into a new directory. Quit Desktop for a consistent set."""
    source, destination = Path(source), Path(destination)
    _check_source(source)
    files = sorted(path for path in source.iterdir() if _kind(path.name))
    records = []
    with _new_output(destination):
        for path in files:
            _require_regular(path)
            output = destination / path.name
            kind = _kind(path.name)
            version = None
            if kind == "json":
                _copy_bytes(path, output)
                _validate_json(output)
            elif kind == "vault":
                _validate_vault(path)
                _copy_bytes(path, output)
                _validate_vault(output)
            else:
                try:
                    version = _copy_sqlite(path, output)
                except sqlite3.Error:
                    raise StorageValidationError(f"Could not snapshot {path.name}") from None
            records.append(_record(output, kind, version))
        manifest = {"format": FORMAT, "version": VERSION, "files": records}
        manifest["manifest_sha256"] = _manifest_digest(manifest)
        output = destination / MANIFEST
        _seed_private_file(output)
        output.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return _summary("snapshot", records)


def _read_manifest(source: Path) -> list[dict]:
    path = source / MANIFEST
    _require_regular(path)
    manifest = _read_json(path)
    if manifest.keys() != {"format", "version", "files", "manifest_sha256"}:
        raise StorageValidationError("Invalid snapshot manifest fields")
    digest = manifest.pop("manifest_sha256")
    if (manifest["format"] != FORMAT or type(manifest["version"]) is not int or manifest["version"] != VERSION
            or not isinstance(manifest["files"], list) or digest != _manifest_digest(manifest)):
        raise StorageValidationError("Invalid snapshot manifest version or checksum")

    names = set()
    for record in manifest["files"]:
        if not isinstance(record, dict):
            raise StorageValidationError("Invalid snapshot manifest entry")
        name = record.get("name")
        if not isinstance(name, str) or name in names or not _kind(name) or _kind(name) != record.get("kind"):
            raise StorageValidationError("Invalid or duplicate filename in snapshot manifest")
        fields = {"name", "kind", "sha256", "size_bytes"}
        if name == NETWORK:
            fields.add("schema_version")
            if type(record.get("schema_version")) is not int or record["schema_version"] not in {1, 2}:
                raise StorageValidationError("Invalid proxy schema version in snapshot manifest")
        if (record.keys() != fields or not isinstance(record["sha256"], str) or not DIGEST.fullmatch(record["sha256"])
                or type(record["size_bytes"]) is not int or record["size_bytes"] < 0):
            raise StorageValidationError("Invalid file metadata in snapshot manifest")
        names.add(name)
    if {path.name for path in source.iterdir()} != names | {MANIFEST}:
        raise StorageValidationError("Snapshot directory differs from its manifest")
    return manifest["files"]


def restore(source: Path | str, destination: Path | str) -> dict:
    """Restore the verified snapshot bytes into a new directory."""
    source, destination = Path(source), Path(destination)
    _check_source(source)
    entries = _read_manifest(source)
    with _new_output(destination):
        for entry in entries:
            name = entry["name"]
            path, output = source / name, destination / name
            _require_regular(path)
            _copy_bytes(path, output)
            if _record(output, entry["kind"], entry.get("schema_version")) != entry:
                raise StorageValidationError(f"Checksum mismatch for {name}")
            if entry["kind"] == "json":
                _validate_json(output)
            elif entry["kind"] == "vault":
                _validate_vault(output)
            else:
                try:
                    with closing(sqlite3.connect(journal.make_sqlite_ro_uri(output), uri=True)) as db:
                        if db.execute("PRAGMA journal_mode").fetchone() != ("delete",):
                            raise StorageValidationError(f"Expected standalone SQLite file for {name}")
                        if _check_sqlite(db, name) != entry.get("schema_version"):
                            raise StorageValidationError(f"Schema mismatch for {name}")
                except sqlite3.Error:
                    raise StorageValidationError(f"Invalid SQLite file for {name}") from None
    return _summary("restore", entries)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, operation in (("snapshot", snapshot), ("restore", restore)):
        command = commands.add_parser(name)
        command.set_defaults(operation=operation)
        command.add_argument("--source", "-s", type=Path, required=True)
        command.add_argument("--output", "-o", type=Path, required=True)
        command.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)

    try:
        result = args.operation(args.source, args.output)
    except (StorageSnapshotError, OSError) as exc:
        message = str(exc) if isinstance(exc, StorageSnapshotError) else "Unable to read or write the storage directory"
        message = " ".join(message.splitlines())[:MAX_ERROR_LENGTH]
        if args.json:
            print(json.dumps({"ok": False, "error": message}))
        else:
            print(f"Error: {message}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(result))
    else:
        print(f"{args.command.capitalize()} completed: {result['file_count']} file(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
