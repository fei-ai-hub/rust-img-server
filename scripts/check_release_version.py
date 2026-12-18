#!/usr/bin/env python3
"""Verify repository version declarations match a stable release tag.

Run against the commit the release tag points to. Any mismatch aborts release
and image publication so the tagged source, docs and build defaults stay
consistent with the image tag.
"""

import argparse
import re
import sys
from pathlib import Path

STABLE_VERSION_RE = re.compile(r"^v\d+\.\d+\.\d+$")

CHECKS = [
    ("README.md", "当前版本：`{version}`。"),
    ("README.md", "ghcr.io/fei-ai-hub/rust-img-server:{version}"),
    ("AGENTS.md", "- 版本：`{version}`。"),
    ("Dockerfile", "ARG VERSION={version}"),
    ("Makefile", "VERSION ?= {version}"),
    ("compose.yaml", "image: ghcr.io/fei-ai-hub/rust-img-server:{version}"),
    ("compose.dev.yaml", 'VERSION: "{version}"'),
    ("docs/operations.md", "image: ghcr.io/fei-ai-hub/rust-img-server:{version}"),
]


def main():
    parser = argparse.ArgumentParser(description="Check release version declarations")
    parser.add_argument("--version", required=True, help="release tag, e.g. v1.1.2")
    parser.add_argument("--root", default=".", help="repository root")
    args = parser.parse_args()

    if not STABLE_VERSION_RE.match(args.version):
        print(
            f"version must be a stable semver tag vMAJOR.MINOR.PATCH: {args.version!r}",
            file=sys.stderr,
        )
        return 1

    root = Path(args.root)
    errors = []
    for relative_path, template in CHECKS:
        expected = template.format(version=args.version)
        path = root / relative_path
        if not path.is_file():
            errors.append(f"{relative_path}: file not found")
            continue
        content = path.read_text(encoding="utf-8")
        if expected not in content:
            errors.append(f"{relative_path}: missing expected text: {expected}")

    cargo_version = args.version[1:]
    cargo_toml = root / "Cargo.toml"
    if not cargo_toml.is_file():
        errors.append("Cargo.toml: file not found")
    else:
        expected_cargo = f'version = "{cargo_version}"'
        if expected_cargo not in cargo_toml.read_text(encoding="utf-8"):
            errors.append(f"Cargo.toml: missing expected text: {expected_cargo}")

    if errors:
        print(
            f"release version check failed for {args.version}:",
            file=sys.stderr,
        )
        for error in errors:
            print(f"  - {error}", file=sys.stderr)
        return 1
    print(
        f"release version check passed for {args.version} "
        f"({len(CHECKS) + 1} declarations)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
