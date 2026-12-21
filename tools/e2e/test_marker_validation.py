"""Verify scratchpad refresh using real Ralph prompts and a scripted backend."""

import os
import subprocess
from pathlib import Path

import pytest


@pytest.fixture(scope="module")
def marker_run(tmp_path_factory: pytest.TempPathFactory, project_root: Path) -> Path:
    tmp_path = tmp_path_factory.mktemp("marker-run")
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    binaries = [project_root / target / profile / "ralph" for profile in ("debug", "release")]
    ralph_binary = next((path for path in binaries if path.is_file()), None)
    assert ralph_binary is not None, "Build Ralph with cargo build -p ralph-cli before testing"

    # Fresh runs clear the scratchpad. Seed it on turn one, replace it on turn
    # two, and inspect what Ralph actually delivered to each backend process.
    (tmp_path / "ralph.yml").write_text(
        """\
cli:
  backend: custom
  command: ./backend.sh
  prompt_mode: stdin
event_loop:
  max_iterations: 3
"""
    )
    backend = tmp_path / "backend.sh"
    backend.write_text(
        """\
#!/bin/sh
set -eu
mkdir -p .ralph/agent
if [ ! -f first ]; then
    cat > first
    echo 'Marker: MARKER_ALPHA_INITIAL' > .ralph/agent/scratchpad.md
    ralph emit task.start next
elif [ ! -f second ]; then
    cat > second
    echo 'Marker: MARKER_BETA_UPDATED' > .ralph/agent/scratchpad.md
    ralph emit task.start next
else
    cat > third
    ralph emit LOOP_COMPLETE done
fi
"""
    )
    backend.chmod(0o755)

    # A parent loop's events file or workspace would leak test state into it.
    env = {k: v for k, v in os.environ.items() if not k.startswith("RALPH_")}
    env["PATH"] = os.pathsep.join((str(ralph_binary.parent), env["PATH"]))
    env["RALPH_NO_UPDATE_CHECK"] = "1"
    subprocess.run(
        [ralph_binary, "run", "--no-tui", "--skip-preflight", "-p", "Check latest state"],
        cwd=tmp_path,
        env=env,
        check=True,
        timeout=30,
    )
    return tmp_path


def test_scratchpad_marker_exists(marker_run: Path):
    scratchpad = marker_run / ".ralph/agent/scratchpad.md"
    assert scratchpad.is_file(), "Scratchpad file should exist"
    assert "Marker:" in scratchpad.read_text(), "Scratchpad should contain a Marker line"
    second = (marker_run / "second").read_text()
    assert "Marker: MARKER_ALPHA_INITIAL" in second
    assert "MARKER_BETA_UPDATED" not in second


def test_marker_value_is_beta_updated(marker_run: Path):
    scratchpad = marker_run / ".ralph/agent/scratchpad.md"
    assert "MARKER_BETA_UPDATED" in scratchpad.read_text()
    third = (marker_run / "third").read_text()
    assert "Marker: MARKER_BETA_UPDATED" in third
    assert "MARKER_ALPHA_INITIAL" not in third
