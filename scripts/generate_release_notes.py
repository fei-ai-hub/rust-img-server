#!/usr/bin/env python3
"""Generate rust-img-server release notes from commits since the previous tag.

The output follows docs/release-notes-template.md: a level-2 heading, change
sections derived from conventional commit prefixes, a complete commit list from
the previous tag to the target commit, and compare/image links.
"""

import argparse
import re
import subprocess
import sys
from pathlib import Path

STABLE_VERSION_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")


def git(*args):
    result = subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True
    )
    return result.stdout


def version_key(tag):
    match = STABLE_VERSION_RE.match(tag)
    if not match:
        return None
    return tuple(int(part) for part in match.groups())


def categorize(subject):
    match = re.match(r"^([A-Za-z]+)(?:\([^)]*\))?!?:\s*(.*)$", subject)
    kind = match.group(1).lower() if match else ""
    if kind == "feat":
        return "新增"
    if kind in {"fix", "security", "perf"}:
        return "修复与安全加固"
    return "工程与部署"


def main():
    parser = argparse.ArgumentParser(description="Generate rust-img-server release notes")
    parser.add_argument("--repo", default="fei-ai-hub/rust-img-server")
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", default="HEAD")
    parser.add_argument("--image", default="")
    parser.add_argument("--output", default="")
    args = parser.parse_args()

    if not STABLE_VERSION_RE.match(args.version):
        print(
            f"version must match stable semver vX.Y.Z: {args.version!r}",
            file=sys.stderr,
        )
        return 1

    commit = git("rev-parse", args.commit + "^{commit}").strip()
    all_tags = git("tag", "--merged", commit, "--list", "v*").splitlines()
    candidate_tags = [
        tag for tag in all_tags if tag != args.version and version_key(tag) is not None
    ]
    previous = max(candidate_tags, key=version_key) if candidate_tags else None

    if previous:
        revision_range = f"{previous}..{commit}"
        heading = f"### 提交记录（{previous} → {args.version}）"
        compare_base = previous
    else:
        roots = git("rev-list", "--max-parents=0", commit).splitlines()
        if not roots:
            print("could not determine the initial commit", file=sys.stderr)
            return 1
        revision_range = commit
        heading = "### 提交记录（首次发布）"
        compare_base = roots[0]

    raw_log = git("log", "--reverse", "--format=%H%x1f%s%x1e", revision_range)
    commits = []
    for record in raw_log.split("\x1e"):
        record = record.strip("\n")
        if not record:
            continue
        full_sha, subject = record.split("\x1f", 1)
        commits.append((full_sha[:7], subject))
    if not commits:
        print(
            f"no commits found in range {revision_range}; nothing to release",
            file=sys.stderr,
        )
        return 1

    sections = {"新增": [], "修复与安全加固": [], "工程与部署": []}
    for short_sha, subject in commits:
        sections[categorize(subject)].append((short_sha, subject))

    image = args.image or f"ghcr.io/{args.repo.lower()}:{args.version}"
    lines = [f"## rust-img-server {args.version}", ""]
    for title in ("新增", "修复与安全加固", "工程与部署"):
        entries = sections[title]
        if not entries:
            continue
        lines.append(f"### {title}")
        lines.append("")
        for _, subject in entries:
            lines.append(f"- {subject}")
        lines.append("")
    lines.append(heading)
    lines.append("")
    for short_sha, subject in commits:
        lines.append(f"- `{short_sha}` {subject}")
    lines.append("")
    lines.append(
        f"**完整对比**：https://github.com/{args.repo}/compare/"
        f"{compare_base}...{args.version}"
    )
    lines.append("")
    lines.append(f"**镜像**：`{image}`")
    content = "\n".join(lines) + "\n"

    if args.output:
        Path(args.output).write_text(content, encoding="utf-8")
    else:
        sys.stdout.write(content)
    return 0


if __name__ == "__main__":
    sys.exit(main())
