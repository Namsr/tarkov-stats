#!/usr/bin/python3 -I
"""Forced SSH command: accept only one bounded artifact envelope, never a shell or a password."""
import fcntl
import json
import os
from pathlib import Path
import re
import sys
import signal

QUEUE = Path("/var/spool/tarkovstats-web-release")
LIMIT = 150 << 20

def main():
    signal.alarm(150)
    key = re.fullmatch(r"artifact ([1-9][0-9]{0,15}) ([1-9][0-9]{0,4}) ([1-9][0-9]{0,15})", os.environ.get("SSH_ORIGINAL_COMMAND", ""))
    if not key:
        raise ValueError("expected artifact RUN ATTEMPT ARTIFACT")
    with (QUEUE / "upload.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        tmp = QUEUE / ".part"
        fd = os.open(tmp, os.O_CREAT | os.O_TRUNC | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        try:
            with os.fdopen(fd, "wb") as out:
                out.write((json.dumps(list(map(int, key.groups()))) + "\n").encode())
                total = 0
                while part := sys.stdin.buffer.read(1 << 20):
                    total += len(part)
                    if total > LIMIT: raise ValueError("too large")
                    out.write(part)
                if not total: raise ValueError("empty")
                out.flush()
                os.fsync(out.fileno())
            os.replace(tmp, QUEUE / "incoming")
            print("Queued for independent main/CI/digest verification; not yet deployed.")
        finally:
            Path(tmp).unlink(missing_ok=True)

if __name__ == "__main__":
    main()
