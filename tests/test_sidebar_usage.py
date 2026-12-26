"""Memory in the sidebar through the real daemon, TUI and menu."""

import json
import re
import sys
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path

import pytest

from .conftest import TmuxEnvironment, poll_until, poll_until_file_has_content
from .test_popup_navigation import attached_client

pytestmark = [
    pytest.mark.tmux_only,
    pytest.mark.skipif(sys.platform != "linux", reason="reads /proc"),
]

# The first measurement may take a few seconds.
TIMEOUT = 30

# The agent below holds 300 MB, so its window shows at least 0.3G.
WINDOW_MEMORY = re.compile(r"\b0\.[3-9]G\b")
ACCOUNT_MEMORY = re.compile(r"RAM\s+\d")


@dataclass
class Sidebar:
    env: TmuxEnvironment
    pane: str
    config: Path

    def screen(self) -> str:
        return self.env.tmux(["capture-pane", "-p", "-t", self.pane]).stdout

    def press(self, key: str) -> None:
        self.env.tmux(["send-keys", "-t", self.pane, key])

    def shows_memory(self) -> bool:
        screen = self.screen()
        return bool(WINDOW_MEMORY.search(screen) and ACCOUNT_MEMORY.search(screen))


@pytest.fixture
def sidebar(
    mux_server: TmuxEnvironment, workmux_exe_path: Path, tmp_path: Path
) -> Iterator[Sidebar]:
    """A left sidebar next to one agent whose window uses about 300 MB."""
    env = mux_server
    # Unix sidebar sockets must fit macOS sockaddr_un, unlike pytest paths.
    env.env["TMPDIR"] = "/tmp"
    env.tmux(["set-environment", "-g", "TMPDIR", "/tmp"])
    env.env["TMUX"] = f"{env.socket_path},0,0"
    runner = env.runner_pane_id
    assert runner is not None
    env.env["TMUX_PANE"] = runner
    config = env.home_path / ".config/workmux/config.yaml"
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text("sidebar:\n  git_status: false\n")

    ready = tmp_path / "ready"
    agent = tmp_path / "agent.py"
    agent.write_text(
        "import pathlib, time\n"
        "data = b'x' * (300 << 20)\n"
        f"pathlib.Path({str(ready)!r}).write_text('ready')\n"
        "time.sleep(300)\n"
    )
    env.send_keys(runner, f"{sys.executable} {agent}")
    assert poll_until_file_has_content(ready, timeout=15)

    def cli(*args: str):
        env.run_command([str(workmux_exe_path), *args])

    cli("set-window-status", "working")
    with attached_client(env):
        cli("sidebar", "on", "--position", "left", "--width", "40")
        try:
            panes = env.tmux(
                ["list-panes", "-t", "test:", "-F", "#{pane_id} #{@workmux_role}"]
            ).stdout.splitlines()
            pane = next(line.split()[0] for line in panes if line.endswith(" sidebar"))
            yield Sidebar(env, pane, config)
        finally:
            cli("sidebar", "off")


def test_menu_switches_the_window_memory_off(sidebar: Sidebar):
    assert poll_until(sidebar.shows_memory, timeout=TIMEOUT), sidebar.screen()

    sidebar.press("m")
    assert poll_until(lambda: "> [x] window memory" in sidebar.screen()), (
        sidebar.screen()
    )
    sidebar.press("Space")
    assert poll_until(lambda: "> [ ] window memory" in sidebar.screen()), (
        sidebar.screen()
    )
    # The choice is saved before it is drawn.
    settings = sidebar.env.home_path / ".local/state/workmux/settings.json"
    saved = json.loads(settings.read_text())["sidebar_info"]
    assert "memory" not in saved
    assert "account_memory" in saved

    sidebar.press("Escape")
    assert poll_until(lambda: "window memory" not in sidebar.screen()), sidebar.screen()
    assert poll_until(
        lambda: (
            not WINDOW_MEMORY.search(sidebar.screen())
            and bool(ACCOUNT_MEMORY.search(sidebar.screen()))
        ),
        timeout=TIMEOUT,
    ), sidebar.screen()


def test_empty_list_in_the_config_shows_nothing(sidebar: Sidebar):
    # Wait for the numbers first: without them their absence proves nothing.
    assert poll_until(sidebar.shows_memory, timeout=TIMEOUT), sidebar.screen()

    sidebar.config.write_text("sidebar:\n  git_status: false\n  info: []\n")

    def shows_nothing() -> bool:
        screen = sidebar.screen()
        return not (WINDOW_MEMORY.search(screen) or ACCOUNT_MEMORY.search(screen))

    assert poll_until(shows_nothing, timeout=TIMEOUT), sidebar.screen()
    assert "No agents" not in sidebar.screen()

    sidebar.press("m")
    assert poll_until(lambda: "[ ] window memory" in sidebar.screen()), sidebar.screen()
    assert "[x]" not in sidebar.screen()
