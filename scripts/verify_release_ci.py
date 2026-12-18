#!/usr/bin/env python3
"""Verify that a commit on the default branch has a passing CI run.

Used by the release gate workflows before creating a Release or publishing an
image. It requires the latest push run of the project CI workflow on the target
branch for the exact commit to be completed with conclusion "success", and all
required jobs (test, e2e, docker-build-amd64, docker-build-arm64) to have succeeded.
"""

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request


def api_get(url, token):
    request = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "rust-img-server-release-gate",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", "replace")[:500]
        raise RuntimeError(f"GitHub API {url} returned HTTP {exc.code}: {detail}") from exc
    except urllib.error.URLError as exc:
        raise RuntimeError(f"GitHub API {url} request failed: {exc.reason}") from exc


def main():
    parser = argparse.ArgumentParser(description="Verify passing CI for a release commit")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--sha", default=os.environ.get("GITHUB_SHA", ""))
    parser.add_argument("--branch", default="main")
    parser.add_argument("--workflow", default=".github/workflows/ci.yml")
    parser.add_argument(
        "--required-jobs",
        default="test,e2e,docker-build-amd64,docker-build-arm64",
        help="comma-separated CI job names that must all have succeeded",
    )
    parser.add_argument(
        "--api-url",
        default=os.environ.get("GITHUB_API_URL", "https://api.github.com"),
    )
    parser.add_argument(
        "--wait-seconds",
        type=int,
        default=0,
        help="wait up to this many seconds for the CI run to appear and complete",
    )
    parser.add_argument(
        "--poll-seconds",
        type=int,
        default=10,
        help="polling interval while waiting for CI",
    )
    args = parser.parse_args()

    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if not token:
        parser.error("GH_TOKEN or GITHUB_TOKEN is required")
    if "/" not in args.repo:
        parser.error("--repo must be owner/name (or set GITHUB_REPOSITORY)")
    if not args.sha:
        parser.error("--sha is required (or set GITHUB_SHA)")

    required_jobs = [item.strip() for item in args.required_jobs.split(",") if item.strip()]
    if not required_jobs:
        parser.error("--required-jobs must contain at least one job name")

    api_base = args.api_url.rstrip("/")
    query = urllib.parse.urlencode(
        {
            "event": "push",
            "branch": args.branch,
            "head_sha": args.sha,
            "per_page": "100",
        }
    )
    poll_seconds = max(args.poll_seconds, 1)
    deadline = time.monotonic() + max(args.wait_seconds, 0)
    last_state = "no matching workflow run yet"
    run = None
    while True:
        runs = api_get(f"{api_base}/repos/{args.repo}/actions/runs?{query}", token)
        matches = [
            item
            for item in runs.get("workflow_runs", [])
            if item.get("path") == args.workflow
            and item.get("head_sha") == args.sha
            and item.get("event") == "push"
            and item.get("head_branch") == args.branch
        ]
        if matches:
            run = max(
                matches,
                key=lambda item: (item.get("created_at", ""), item.get("id", 0)),
            )
            last_state = (
                f"run {run.get('id')} status={run.get('status')} "
                f"conclusion={run.get('conclusion')}"
            )
            if run.get("status") == "completed":
                break

        remaining = deadline - time.monotonic()
        if remaining <= 0:
            if run is None:
                print(
                    f"CI gate failed: no push run of {args.workflow} found on "
                    f"{args.branch} for commit {args.sha} ({last_state})",
                    file=sys.stderr,
                )
            else:
                print(
                    f"CI gate failed: latest {args.workflow} push run {run.get('id')} "
                    f"on {args.branch} for {args.sha} did not complete with success "
                    f"({last_state})",
                    file=sys.stderr,
                )
            return 1
        print(f"waiting for CI: {last_state}; {int(remaining)}s remaining", file=sys.stderr)
        time.sleep(min(poll_seconds, remaining))

    run_id = run.get("id")
    if run.get("conclusion") != "success":
        print(
            f"CI gate failed: latest {args.workflow} push run {run_id} on {args.branch} "
            f"for {args.sha} is status={run.get('status')} conclusion={run.get('conclusion')}",
            file=sys.stderr,
        )
        return 1

    jobs_payload = api_get(
        f"{api_base}/repos/{args.repo}/actions/runs/{run_id}/jobs?per_page=100",
        token,
    )
    passed = {
        job.get("name")
        for job in jobs_payload.get("jobs", [])
        if job.get("status") == "completed" and job.get("conclusion") == "success"
    }
    missing = [name for name in required_jobs if name not in passed]
    if missing:
        available = ", ".join(sorted(name for name in passed if name)) or "none"
        print(
            f"CI gate failed: run {run_id} for {args.sha} is missing successful "
            f"required jobs: {', '.join(missing)} (successful jobs: {available})",
            file=sys.stderr,
        )
        return 1

    print(
        f"CI gate passed: {args.workflow} run {run_id} on {args.branch} "
        f"for {args.sha} (jobs: {', '.join(required_jobs)})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
