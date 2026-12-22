#!/usr/bin/env python3
"""Generate a minimal SPDX software bill of materials from Cargo metadata.

No new dependency or network access is required. The output is deterministic
for a committed Cargo.lock and is suitable as a CI artifact.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
from pathlib import Path


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=Path("bench/results/sbom.spdx.json"))
    args = parser.parse_args()

    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    try:
        doc = build_document(metadata)
    except ValueError as exc:
        print(f"SBOM FAIL: {exc}")
        return 1
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n")
    print(f"SBOM OK: {len(doc['packages'])} packages -> {args.out}")
    return 0


ROOT_ID = "SPDXRef-Package-lazare"


def root_package_id(metadata: dict) -> str:
    """The cargo id of the package the SBOM describes.

    D-570: `resolve.root` when cargo gives one, else the one workspace member
    named `lazare`. Without either the SBOM would describe a package it never
    lists, so that is an error.
    """
    resolve = metadata.get("resolve") or {}
    if resolve.get("root"):
        return resolve["root"]
    members = set(metadata.get("workspace_members") or [])
    named = [p["id"] for p in metadata["packages"] if p["id"] in members and p["name"] == "lazare"]
    if len(named) == 1:
        return named[0]
    raise ValueError("cannot tell the root package: no resolve.root and no single workspace member named lazare")


def build_document(metadata: dict) -> dict:
    root = root_package_id(metadata)
    packages = sorted(
        metadata["packages"],
        key=lambda p: (p["name"], p["version"], str(p.get("source") or "")),
    )

    doc = {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": "Lazare",
        "documentNamespace": "https://example.invalid/lazare/spdx/cargo-lock",
        "creationInfo": {"created": "1970-01-01T00:00:00Z", "creators": ["Tool: cargo-metadata"]},
        "documentDescribes": [ROOT_ID],
        "packages": [],
        "relationships": [],
    }
    seen: set[str] = set()
    for package in packages:
        ident = ROOT_ID if package["id"] == root else "SPDXRef-Package-" + hashlib.sha256(
            f"{package['name']}@{package['version']}@{package.get('source')}".encode()
        ).hexdigest()[:16]
        if ident in seen:
            continue
        seen.add(ident)
        doc["packages"].append(
            {
                "SPDXID": ident,
                "name": package["name"],
                "versionInfo": package["version"],
                "licenseDeclared": package.get("license") or "NOASSERTION",
                "downloadLocation": package.get("source") or "NOASSERTION",
                "filesAnalyzed": False,
            }
        )
        if package["id"] != root:
            doc["relationships"].append(
                {
                    "spdxElementId": ROOT_ID,
                    "relationshipType": "DEPENDS_ON",
                    "relatedSpdxElement": ident,
                }
            )

    if not any(p["SPDXID"] == ROOT_ID for p in doc["packages"]):
        raise ValueError(f"the root package {root} is not in cargo metadata's package list")
    return doc


if __name__ == "__main__":
    raise SystemExit(main())
