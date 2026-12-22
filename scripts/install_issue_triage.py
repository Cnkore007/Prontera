#!/usr/bin/env python3
from __future__ import annotations

import argparse
import os
import plistlib
import shutil
import subprocess
import sys
from pathlib import Path


LABEL = "com.prontera.issue-triage"
DEFAULT_REPO = "Cnkore007/Prontera"
DEFAULT_STATE_DIR = Path.home() / ".config" / "prontera-triage"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Install or remove the local Prontera issue triage launchd job."
    )
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--repo", default=DEFAULT_REPO)
    parser.add_argument("--state-dir", type=Path, default=DEFAULT_STATE_DIR)
    parser.add_argument("--agent-cmd", default="codex")
    parser.add_argument("--interval", type=int, default=300)
    parser.add_argument("--print-only", action="store_true")
    parser.add_argument("--uninstall", action="store_true")
    return parser.parse_args()


def launchctl(*arguments: str, check: bool = False) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["launchctl", *arguments],
        check=check,
        capture_output=True,
        text=True,
    )


def main() -> int:
    args = parse_args()
    repo_root = args.repo_root.expanduser().resolve()
    state_dir = args.state_dir.expanduser().resolve()
    plist_path = Path.home() / "Library" / "LaunchAgents" / f"{LABEL}.plist"
    domain = f"gui/{os.getuid()}"

    if args.uninstall:
        launchctl("bootout", f"{domain}/{LABEL}")
        plist_path.unlink(missing_ok=True)
        print(f"removed {plist_path}")
        return 0

    agent_cmd = shutil.which(args.agent_cmd)
    if not agent_cmd:
        raise RuntimeError(f"agent command not found: {args.agent_cmd}")
    if args.interval < 60:
        raise RuntimeError("--interval must be at least 60 seconds")

    log_dir = Path.home() / "Library" / "Logs" / "prontera-triage"
    path_value = os.environ.get("PATH", "")
    path_parts = [
        str(Path(agent_cmd).parent),
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
    ]
    for part in path_value.split(":"):
        if part and part not in path_parts:
            path_parts.append(part)
    plist = {
        "Label": LABEL,
        "ProgramArguments": [
            str(Path(sys.executable).resolve()),
            str(repo_root / "scripts" / "triage_issues.py"),
            "--repo",
            args.repo,
            "--state-dir",
            str(state_dir),
            "--agent-cmd",
            agent_cmd,
        ],
        "WorkingDirectory": str(repo_root),
        "StartInterval": args.interval,
        "RunAtLoad": True,
        "StandardOutPath": str(log_dir / "stdout.log"),
        "StandardErrorPath": str(log_dir / "stderr.log"),
        "EnvironmentVariables": {"PATH": ":".join(path_parts)},
    }
    if args.print_only:
        sys.stdout.buffer.write(plistlib.dumps(plist, fmt=plistlib.FMT_XML))
        return 0

    gh_auth = subprocess.run(
        ["gh", "auth", "status"],
        check=False,
        capture_output=True,
        text=True,
    )
    if gh_auth.returncode != 0:
        raise RuntimeError("gh is not authenticated; run `gh auth login` first")
    codex_auth = subprocess.run(
        [agent_cmd, "login", "status"],
        check=False,
        capture_output=True,
        text=True,
    )
    if codex_auth.returncode != 0:
        raise RuntimeError("codex is not authenticated; run `codex login` first")

    log_dir.mkdir(parents=True, exist_ok=True)
    log_dir.chmod(0o700)
    plist_path.parent.mkdir(parents=True, exist_ok=True)
    with plist_path.open("wb") as handle:
        plistlib.dump(plist, handle, fmt=plistlib.FMT_XML)
    plist_path.chmod(0o600)
    launchctl("bootout", f"{domain}/{LABEL}")
    launchctl("bootstrap", domain, str(plist_path), check=True)
    launchctl("kickstart", "-k", f"{domain}/{LABEL}", check=True)
    print(f"installed {plist_path}")
    print(f"interval={args.interval}s state={state_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
