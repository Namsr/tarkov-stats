"""Exercise the deployed publication coordinator against caller-owned temporary files.

Only the systemd guard and unit paths/lock FDs are substituted. execute(), the
timeouts, native children, receipt verification, freshness and events are real.
"""
import contextlib
import importlib.util
import os
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("night", "ops/night/night.py")
night = importlib.util.module_from_spec(spec)
spec.loader.exec_module(night)
directory = Path(sys.argv[1]).resolve(strict=True)
night.PROGRESS = directory / "progression.db"
night.AVERAGES = directory / "averages.db"
night.APP = directory / "bin"
assert directory.is_dir() and directory.name.startswith("untar-active-integration-")
assert all(p.is_file() for p in (night.PROGRESS, night.AVERAGES))
night.checked_guard = lambda *_: None
with contextlib.ExitStack() as stack:
    # Descriptor 3/4/5 belong entirely to this subprocess under the test runner.
    while True:
        handle = stack.enter_context(open(os.devnull, "rb"))
        if handle.fileno() >= 5:
            break
    ok = night.untar_publications((dict(os.environ), set(), "", night.UNTAR))
    night.event("integration-result", ok=ok)
