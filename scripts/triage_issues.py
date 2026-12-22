#!/usr/bin/env python3
from __future__ import annotations

import argparse
import datetime as dt
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any


DEFAULT_REPO = "Cnkore007/Prontera"
DEFAULT_STATE_DIR = Path.home() / ".config" / "prontera-triage"
MAX_TEXT_CHARS = 20_000
STATE_VERSION = 1

PRIVATE_KEY_RE = re.compile(
    r"-----BEGIN [^-]*PRIVATE KEY-----.*?-----END [^-]*PRIVATE KEY-----",
    re.DOTALL,
)
TOKEN_RE = re.compile(
    r"\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b"
)
SECRET_ASSIGNMENT_RE = re.compile(
    r"(?i)([\"']?(?:password|passwd|token|secret|api[_-]?key)[\"']?)\s*[:=]\s*"
    r"(\"[^\"]*\"|'[^']*'|[^\s,;]+)"
)
BEARER_RE = re.compile(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+")
AWS_ACCESS_KEY_RE = re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")
SLACK_TOKEN_RE = re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b")
JWT_RE = re.compile(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b")
CREDENTIAL_URL_RE = re.compile(
    r"(?i)\b([a-z][a-z0-9+.-]*://)[^/\s:@]+:[^/\s@]+@"
)
CONTROL_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")
DISABLED_AGENT_FEATURES = (
    "shell_tool",
    "unified_exec",
    "unified_exec_tty",
    "browser_use",
    "computer_use",
    "apps",
    "image_generation",
    "multi_agent",
    "multi_agent_v2",
    "goals",
)

CATEGORIES = {"bug", "question", "feature", "duplicate", "security", "invalid", "other"}
CONFIDENCES = {"low", "medium", "high"}
REPRODUCTION_QUALITIES = {"none", "partial", "clear"}
RISKS = {"low", "medium", "high"}
AREAS = {
    "protocol",
    "crypto",
    "database",
    "world",
    "http",
    "localization",
    "build-ci",
    "docs",
    "security",
    "other",
}
NEXT_ACTIONS = {
    "ignore",
    "answer",
    "investigate",
    "prepare_fix",
    "escalate_security",
    "needs_human",
}


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")


def redact(text: str) -> str:
    text = PRIVATE_KEY_RE.sub("[REDACTED_PRIVATE_KEY]", text)
    text = TOKEN_RE.sub("[REDACTED_TOKEN]", text)
    text = AWS_ACCESS_KEY_RE.sub("[REDACTED_AWS_ACCESS_KEY]", text)
    text = SLACK_TOKEN_RE.sub("[REDACTED_SLACK_TOKEN]", text)
    text = JWT_RE.sub("[REDACTED_JWT]", text)
    text = SECRET_ASSIGNMENT_RE.sub(r"\1=[REDACTED]", text)
    text = CREDENTIAL_URL_RE.sub(r"\1[REDACTED]@", text)
    return BEARER_RE.sub("Bearer [REDACTED]", text)


def clean_text(value: Any, limit: int = MAX_TEXT_CHARS) -> str:
    if value is None:
        return ""
    text = redact(str(value))
    text = CONTROL_RE.sub("", text).strip()
    if len(text) > limit:
        text = text[:limit] + "\n[TRUNCATED]"
    return text


def encode_untrusted_data(value: Any) -> str:
    return (
        json.dumps(value, ensure_ascii=False, sort_keys=True)
        .replace("<", "\\u003c")
        .replace(">", "\\u003e")
    )


def ensure_private_dir(path: Path) -> None:
    path.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.chmod(0o700)


def save_json_atomic(path: Path, payload: Any) -> None:
    ensure_private_dir(path.parent)
    descriptor, temporary_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary_name, path)
    except Exception:
        try:
            os.unlink(temporary_name)
        except FileNotFoundError:
            pass
        raise


def load_state(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {"version": STATE_VERSION, "last_poll": None, "seen_events": []}
    with path.open(encoding="utf-8") as handle:
        state = json.load(handle)
    if state.get("version") != STATE_VERSION:
        raise RuntimeError(f"unsupported state version in {path}")
    state.setdefault("last_poll", None)
    state.setdefault("seen_events", [])
    return state


def run_json(command: list[str], timeout: int = 60) -> Any:
    completed = subprocess.run(
        command,
        check=False,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if completed.returncode != 0:
        message = clean_text(completed.stderr or completed.stdout, 4_000)
        raise RuntimeError(f"command failed ({completed.returncode}): {message}")
    return json.loads(completed.stdout)


def gh_api(
    repo: str,
    endpoint: str,
    params: dict[str, Any] | None = None,
    paginate: bool = False,
) -> Any:
    command = ["gh", "api", f"repos/{repo}/{endpoint}", "--method", "GET"]
    for key, value in (params or {}).items():
        command.extend(["-f", f"{key}={value}"])
    if paginate:
        command.extend(["--paginate", "--slurp"])
    return run_json(command)


def flatten_pages(pages: Any) -> list[dict[str, Any]]:
    if not isinstance(pages, list):
        raise RuntimeError("expected paginated GitHub API response")
    flattened: list[dict[str, Any]] = []
    for page in pages:
        if not isinstance(page, list):
            raise RuntimeError("expected a list inside paginated GitHub API response")
        flattened.extend(page)
    return flattened


def fetch_issues(repo: str, since: str | None) -> list[dict[str, Any]]:
    params: dict[str, Any] = {
        "state": "all",
        "sort": "updated",
        "direction": "desc",
        "per_page": 100,
    }
    if since:
        params["since"] = since
    return flatten_pages(gh_api(repo, "issues", params, paginate=True))


def fetch_comments(repo: str, issue_number: int) -> list[dict[str, Any]]:
    return flatten_pages(
        gh_api(
            repo,
            f"issues/{issue_number}/comments",
            {"per_page": 100},
            paginate=True,
        )
    )


def is_bot(user: dict[str, Any] | None) -> bool:
    if not user:
        return False
    login = str(user.get("login", ""))
    return user.get("type") == "Bot" or login.endswith("[bot]")


def issue_labels(issue: dict[str, Any]) -> list[str]:
    labels = []
    for label in issue.get("labels", []):
        if isinstance(label, dict):
            labels.append(str(label.get("name", "")))
        else:
            labels.append(str(label))
    return sorted(label for label in labels if label)


def issue_payload(repo: str, issue: dict[str, Any]) -> dict[str, Any]:
    user = issue.get("user") or {}
    return {
        "number": issue["number"],
        "title": clean_text(issue.get("title")),
        "body": clean_text(issue.get("body")),
        "state": issue.get("state"),
        "labels": issue_labels(issue),
        "author": user.get("login"),
        "created_at": issue.get("created_at"),
        "updated_at": issue.get("updated_at"),
        "url": issue.get("html_url"),
        "repository": repo,
    }


def comment_payload(comment: dict[str, Any]) -> dict[str, Any]:
    user = comment.get("user") or {}
    return {
        "id": comment["id"],
        "body": clean_text(comment.get("body")),
        "author": user.get("login"),
        "created_at": comment.get("created_at"),
        "updated_at": comment.get("updated_at"),
        "url": comment.get("html_url"),
    }


def build_events(
    repo: str,
    issues: list[dict[str, Any]],
    comments_by_issue: dict[int, list[dict[str, Any]]],
    seen_events: set[str],
    limit: int,
) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    for issue in issues:
        if "pull_request" in issue or is_bot(issue.get("user")):
            continue
        number = issue["number"]
        issue_event_id = f"issue-{number}-created"
        if issue_event_id not in seen_events:
            events.append(
                {
                    "event_id": issue_event_id,
                    "event_type": "issue_created",
                    "timestamp": issue.get("created_at") or "",
                    "issue": issue_payload(repo, issue),
                    "comment": None,
                }
            )
        for comment in comments_by_issue.get(number, []):
            if is_bot(comment.get("user")):
                continue
            comment_event_id = f"issue-{number}-comment-{comment['id']}"
            if comment_event_id in seen_events:
                continue
            events.append(
                {
                    "event_id": comment_event_id,
                    "event_type": "issue_comment",
                    "timestamp": comment.get("created_at") or "",
                    "issue": issue_payload(repo, issue),
                    "comment": comment_payload(comment),
                }
            )
    events.sort(key=lambda event: (event["timestamp"], event["event_id"]), reverse=True)
    return events[:limit]


def validate_classification(result: Any) -> dict[str, Any]:
    if not isinstance(result, dict):
        raise RuntimeError("classifier result is not a JSON object")
    required = {
        "category",
        "needs_fix",
        "confidence",
        "summary",
        "reason",
        "suggested_area",
        "reproduction_quality",
        "risk",
        "next_action",
    }
    missing = required - result.keys()
    if missing:
        raise RuntimeError(f"classifier result missing fields: {sorted(missing)}")
    extra = result.keys() - required
    if extra:
        raise RuntimeError(f"classifier result has unknown fields: {sorted(extra)}")
    if result["category"] not in CATEGORIES:
        raise RuntimeError("classifier returned an invalid category")
    if not isinstance(result["needs_fix"], bool):
        raise RuntimeError("classifier returned a non-boolean needs_fix")
    if result["confidence"] not in CONFIDENCES:
        raise RuntimeError("classifier returned an invalid confidence")
    if result["reproduction_quality"] not in REPRODUCTION_QUALITIES:
        raise RuntimeError("classifier returned invalid reproduction_quality")
    if result["suggested_area"] not in AREAS:
        raise RuntimeError("classifier returned an invalid suggested_area")
    if result["risk"] not in RISKS:
        raise RuntimeError("classifier returned an invalid risk")
    if result["next_action"] not in NEXT_ACTIONS:
        raise RuntimeError("classifier returned an invalid next_action")
    for field in ("summary", "reason", "suggested_area"):
        if not isinstance(result[field], str) or not result[field].strip():
            raise RuntimeError(f"classifier returned an invalid {field}")
        result[field] = clean_text(result[field], 2_000)
    return result


def classify_event(
    repo_root: Path,
    state_dir: Path,
    event: dict[str, Any],
    agent_cmd: str,
    timeout: int,
) -> dict[str, Any]:
    prompt_path = repo_root / "scripts" / "triage_issue_prompt.md"
    schema_path = repo_root / "scripts" / "triage_issue_schema.json"
    prompt_template = prompt_path.read_text(encoding="utf-8")
    untrusted_data = encode_untrusted_data(event)
    prompt = (
        f"{prompt_template}\n\n<untrusted_data>\n{untrusted_data}\n</untrusted_data>\n"
    )
    temporary_dir = state_dir / "tmp"
    ensure_private_dir(temporary_dir)
    output_path = temporary_dir / f"{event['event_id']}.json"
    output_path.unlink(missing_ok=True)
    command = [
        agent_cmd,
        "exec",
        "--sandbox",
        "read-only",
        "--skip-git-repo-check",
        "--ephemeral",
        "--ignore-user-config",
        "--no-subagents",
        *[argument for feature in DISABLED_AGENT_FEATURES for argument in ("--disable", feature)],
        "--color",
        "never",
        "--output-schema",
        str(schema_path),
        "--output-last-message",
        str(output_path),
        "-C",
        str(repo_root),
        "-",
    ]
    completed = subprocess.run(
        command,
        input=prompt,
        check=False,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if completed.returncode != 0:
        message = clean_text(completed.stderr or completed.stdout, 4_000)
        raise RuntimeError(f"codex failed ({completed.returncode}): {message}")
    if not output_path.exists():
        raise RuntimeError("codex did not write a classification result")
    with output_path.open(encoding="utf-8") as handle:
        result = validate_classification(json.load(handle))
    result["event_id"] = event["event_id"]
    result["issue_number"] = event["issue"]["number"]
    result["issue_url"] = event["issue"]["url"]
    result["classified_at"] = utc_now()
    output_path.unlink(missing_ok=True)
    return result


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Read-only local triage for new GitHub Issues and comments."
    )
    parser.add_argument("--repo", default=DEFAULT_REPO)
    parser.add_argument("--state-dir", type=Path, default=DEFAULT_STATE_DIR)
    parser.add_argument("--agent-cmd", default="codex")
    parser.add_argument("--max-events", type=int, default=10)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Fetch and print new events without writing state or calling the agent.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo):
        raise RuntimeError("--repo must use owner/repository format")
    if args.max_events < 1:
        raise RuntimeError("--max-events must be positive")
    agent_cmd = shutil.which(args.agent_cmd)
    if not agent_cmd and not args.dry_run:
        raise RuntimeError(f"agent command not found: {args.agent_cmd}")

    repo_root = Path(__file__).resolve().parents[1]
    state_dir = args.state_dir.expanduser()
    state_path = state_dir / "state.json"
    state = load_state(state_path)
    issues = fetch_issues(args.repo, state.get("last_poll"))
    comments_by_issue = {
        issue["number"]: fetch_comments(args.repo, issue["number"])
        for issue in issues
        if "pull_request" not in issue
    }
    events = build_events(
        args.repo,
        issues,
        comments_by_issue,
        set(state["seen_events"]),
        args.max_events,
    )
    if args.dry_run:
        print(json.dumps({"repo": args.repo, "events": events}, ensure_ascii=False, indent=2))
        return 0

    ensure_private_dir(state_dir)
    lock_path = state_dir / "triage.lock"
    descriptor = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    with os.fdopen(descriptor, "a+") as lock_handle:
        try:
            fcntl.flock(lock_handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("issue triage is already running")
            return 0

        results_dir = state_dir / "results"
        ensure_private_dir(results_dir)
        processed = 0
        failed = 0
        for event in events:
            try:
                result = classify_event(
                    repo_root,
                    state_dir,
                    event,
                    agent_cmd or args.agent_cmd,
                    args.timeout,
                )
                save_json_atomic(results_dir / f"{event['event_id']}.json", result)
                state["seen_events"].append(event["event_id"])
                processed += 1
                print(
                    f"triaged {event['event_id']}: "
                    f"{result['category']} -> {result['next_action']}"
                )
            except Exception as error:
                failed += 1
                save_json_atomic(
                    results_dir / f"{event['event_id']}.error.json",
                    {
                        "event_id": event["event_id"],
                        "issue_number": event["issue"]["number"],
                        "issue_url": event["issue"]["url"],
                        "failed_at": utc_now(),
                        "error": clean_text(str(error), 4_000),
                    },
                )
                print(f"failed {event['event_id']}: {error}", file=sys.stderr)

        if failed == 0 and len(events) < args.max_events:
            state["last_poll"] = utc_now()
        state["seen_events"] = sorted(set(state["seen_events"]))[-10_000:]
        save_json_atomic(state_path, state)
        print(f"processed={processed} failed={failed} pending={len(events) - processed}")
        return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
