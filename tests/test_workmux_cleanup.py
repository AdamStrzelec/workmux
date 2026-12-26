"""`workmux cleanup` against real processes started from tmux panes."""

import json
import os
import signal
import subprocess
import sys
from collections.abc import Iterator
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


@pytest.fixture
def dev_server(mux_server: TmuxEnvironment, tmp_path: Path) -> Iterator[int]:
    """PID of a detached stand-in for a dev server, started from window `web`."""
    pid_file = tmp_path / "server.pid"
    script = tmp_path / "server.sh"
    # `setsid` detaches the process, so closing the window does not end it.
    script.write_text(f"echo $$ > {pid_file}\nexec -a 'next-server (test)' sleep 120\n")
    mux_server.new_window("web", detached=True)
    mux_server.send_keys("web", f"setsid bash {script} &")
    assert poll_until_file_has_content(pid_file)
    pid = int(pid_file.read_text())
    yield pid
    if is_running(pid):
        os.kill(pid, signal.SIGKILL)


def test_dev_server_is_left_behind_once_its_window_closes(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, dev_server: int
):
    env, exe, pid = mux_server, workmux_exe_path, dev_server
    assert poll_until(lambda: finding_for(env, exe, pid) is not None)
    finding = finding_for(env, exe, pid)
    assert finding is not None
    assert finding["verdict"] == "idle"
    assert finding["owner"]["open"] is True

    env.kill_window("web")
    finding = finding_for(env, exe, pid)
    assert finding is not None
    assert finding["verdict"] == "close"
    assert finding["owner"]["open"] is False

    assert finding_for(env, exe, pid, min_age=10) is None
    assert is_running(pid), "the report must not close anything"


def test_close_ends_only_the_named_process(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, dev_server: int
):
    # Always name the PID: without one, `close` would also end what other
    # programs on this machine left behind.
    env, exe, pid = mux_server, workmux_exe_path, dev_server
    assert poll_until(lambda: finding_for(env, exe, pid) is not None)
    env.kill_window("web")
    close = [str(exe), "cleanup", "close", str(pid), "--min-age", "0"]

    refused = env.run_command(close, check=False)
    assert refused.returncode != 0, "it must not close without a question"
    assert is_running(pid)

    env.run_command([*close, "--yes"])
    assert poll_until(lambda: not is_running(pid))
    log = json.loads(env.run_command([str(exe), "cleanup", "log", "--json"]).stdout)
    assert [(e["action"], e["pid"]) for e in log] == [("closed", pid)]


def test_timer_run_reports_only_after_the_grace_period(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, dev_server: int
):
    env, exe, pid = mux_server, workmux_exe_path, dev_server
    assert poll_until(lambda: finding_for(env, exe, pid) is not None)
    env.kill_window("web")

    def run() -> list[str]:
        env.run_command([str(exe), "cleanup", "auto", "--min-age", "0"])
        log = env.run_command([str(exe), "cleanup", "log", "--json", "--last", "999"])
        return (
            [e["action"] for e in json.loads(log.stdout) if e["pid"] == pid]
            if log.stdout.startswith("[")
            else []
        )

    assert run() == []
    [history] = env.home_path.rglob("cleanup/history.json")
    data = json.loads(history.read_text())
    for entry in data["entries"].values():
        entry["since"] -= 600
    history.write_text(json.dumps(data))

    assert run() == ["would_close"]
    assert run() == ["would_close"], "it is logged once"
    assert is_running(pid), "auto_close is off by default"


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


def test_window_limit_closes_the_command_and_spares_the_agent(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, tmp_path: Path
):
    env, exe = mux_server, workmux_exe_path
    # Outside a pane workmux asks the default server; point it to this one.
    env.env["TMUX"] = f"{env.socket_path},0,0"
    pids = tmp_path / "pids"
    command = tmp_path / "command.py"
    command.write_text("import time\ndata = b'x' * (1200 << 20)\ntime.sleep(120)\n")
    agent = tmp_path / "agent.py"
    # The agent keeps asking for memory while its command uses too much. With a
    # limit set in the kernel this alone would get the agent killed.
    agent.write_text(
        "import os, subprocess, time\n"
        f"child = subprocess.Popen([{sys.executable!r}, {str(command)!r}])\n"
        f"open({str(pids)!r}, 'w').write(f'{{os.getpid()}} {{child.pid}}')\n"
        "data = []\n"
        "while True:\n"
        "    data.append(b'x' * (1 << 20))\n"
        "    child.poll()\n"
        "    time.sleep(0.5)\n"
    )
    env.new_window("web", detached=True)
    env.send_keys("web", f"bash -c 'exec -a claude {sys.executable} {agent}'")
    assert poll_until_file_has_content(pids)
    agent_pid, command_pid = map(int, pids.read_text().split())

    config = env.home_path / ".config" / "workmux" / "config.yaml"
    config.parent.mkdir(parents=True, exist_ok=True)
    limit = "cleanup:\n  window_limit_gb: 1\n"
    config.write_text(limit)

    def windows() -> list[dict]:
        return json.loads(
            env.run_command([str(exe), "cleanup", "limit", "--json"]).stdout
        )

    def actions() -> list[str]:
        log = env.run_command([str(exe), "cleanup", "log", "--json"]).stdout
        return (
            [e["action"] for e in json.loads(log) if e["pid"] == command_pid]
            if log.startswith("[")
            else []
        )

    def largest() -> dict:
        return max(windows(), key=lambda window: window["memory_bytes"])

    assert poll_until(lambda: largest()["memory_bytes"] > 1 << 30, timeout=20)
    assert [job["pid"] for job in largest()["jobs"]] == [command_pid]

    watcher = subprocess.Popen([str(exe), "cleanup", "limit", "watch"], env=env.env)
    try:
        assert poll_until(lambda: actions() == ["would_close"], timeout=20)
        assert is_running(command_pid), "by default it only writes to the log"

        # Picked up without a restart.
        config.write_text(limit + "  window_limit_close: true\n")
        assert poll_until(lambda: not is_running(command_pid), timeout=20)
        assert poll_until(lambda: "closed" in actions(), timeout=20)
        assert is_running(agent_pid)
    finally:
        watcher.kill()
        watcher.wait()
        for pid in (command_pid, agent_pid):
            if is_running(pid):
                os.kill(pid, signal.SIGKILL)
