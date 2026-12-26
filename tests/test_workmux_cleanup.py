"""`workmux cleanup` against real processes started from tmux panes."""

import json
import os
import signal
import sys
from pathlib import Path

import pytest

from .conftest import TmuxEnvironment, poll_until, poll_until_file_has_content

pytestmark = [
    pytest.mark.tmux_only,
    pytest.mark.skipif(sys.platform != "linux", reason="reads /proc"),
]


def finding_for(env: TmuxEnvironment, exe: Path, pid: int, min_age: int = 0):
    result = env.run_command([str(exe), "cleanup", "--json", "--min-age", str(min_age)])
    findings = json.loads(result.stdout)["findings"]
    return next((f for f in findings if f["pid"] == pid), None)


def is_running(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def test_dev_server_is_left_behind_once_its_window_closes(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, tmp_path: Path
):
    env = mux_server
    pid_file = tmp_path / "server.pid"
    script = tmp_path / "server.sh"
    # `setsid` detaches the process, so closing the window does not end it.
    script.write_text(f"echo $$ > {pid_file}\nexec -a 'next-server (test)' sleep 120\n")
    env.new_window("web", detached=True)
    env.send_keys("web", f"setsid bash {script} &")
    assert poll_until_file_has_content(pid_file)
    pid = int(pid_file.read_text())

    try:
        assert poll_until(
            lambda: finding_for(env, workmux_exe_path, pid) is not None
        ), "the running dev server is not reported"
        finding = finding_for(env, workmux_exe_path, pid)
        assert finding is not None
        assert finding["verdict"] == "watch"
        assert finding["owner"]["open"] is True

        env.kill_window("web")
        finding = finding_for(env, workmux_exe_path, pid)
        assert finding is not None
        assert finding["verdict"] == "close"
        assert finding["owner"]["open"] is False

        assert finding_for(env, workmux_exe_path, pid, min_age=10) is None
        assert is_running(pid), "cleanup must only report"
    finally:
        if is_running(pid):
            os.kill(pid, signal.SIGKILL)


def test_example_provider_follows_the_contract(
    mux_server: TmuxEnvironment, workmux_exe_path: Path
):
    example = Path(__file__).parent.parent / "examples" / "owner-provider.py"
    result = mux_server.run_command(
        [
            str(workmux_exe_path),
            "provider",
            "check",
            "--command",
            f"{sys.executable} {example}",
        ]
    )
    assert result.stdout.count("✓") == 4, result.stdout


def test_check_rejects_a_provider_that_accepts_anything(
    mux_server: TmuxEnvironment, workmux_exe_path: Path
):
    result = mux_server.run_command(
        [
            str(workmux_exe_path),
            "provider",
            "check",
            "--command",
            """echo '{"protocol": 1, "owners": []}'""",
        ],
        check=False,
    )
    assert result.returncode != 0
    assert "✗ fails on an unknown verb: exited with code 0" in result.stdout


def test_only_the_global_config_adds_providers(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, repo_path: Path
):
    env = mux_server
    marker = repo_path / "started"
    providers = "providers:\n  owners:\n    - name: {}\n      command: {}\n"
    (repo_path / ".workmux.yaml").write_text(
        providers.format("project", f"touch {marker}")
    )
    config = env.home_path / ".config" / "workmux" / "config.yaml"
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(providers.format("broken", "exit 4"))

    result = env.run_command(
        [str(workmux_exe_path), "cleanup", "--json"], cwd=repo_path
    )

    assert json.loads(result.stdout)["failed_providers"] == [
        {"provider": "broken", "error": "exited with code 4"}
    ]
    assert not marker.exists(), "a project started its own program"
