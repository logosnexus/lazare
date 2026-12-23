"""Wait for a child process with a deadline (D-675).

`os.wait4(pid, 0)` blocks until the child exits, so a scan that hangs would
hang the gate helper that exists to catch hangs. `wait4_deadline` polls with
WNOHANG instead and kills the child once the deadline has passed; its peak
RSS is still read from the final wait4.
"""

from __future__ import annotations

import os
import signal
import time

POLL_SECONDS = 0.02


def wait4_deadline(pid: int, timeout: float):
    """Reap `pid`: (wait status, rusage, timed_out).

    The child is killed with SIGKILL when it is still running `timeout`
    seconds after the call; `timed_out` is then True.
    """
    deadline = time.monotonic() + timeout
    while True:
        done, status, usage = os.wait4(pid, os.WNOHANG)
        if done == pid:
            return status, usage, False
        if time.monotonic() >= deadline:
            break
        time.sleep(POLL_SECONDS)
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    _, status, usage = os.wait4(pid, 0)
    return status, usage, True


def exit_code(status: int) -> int:
    """The exit code, or minus the signal number for a killed child."""
    if os.WIFSIGNALED(status):
        return -os.WTERMSIG(status)
    if os.WIFEXITED(status):
        return os.WEXITSTATUS(status)
    return 999
