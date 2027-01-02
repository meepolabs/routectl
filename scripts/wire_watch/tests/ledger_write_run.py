"""run.py's main with one run.json write held back or added by the caller.

With WIRE_WATCH_TEST_HOLD_DIR set, the write that records the second RUNNING
cell creates `held` in that directory, then waits for `release` to appear
there. Both cells' runners have been started by then.

With WIRE_WATCH_TEST_WRITE_WHEN_LOCKED set, a run that run.py's own lock
refuses marks the first PENDING cell of the other run's run.json RUNNING
before it exits with that refusal.
"""

import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import run  # noqa: E402
from ledger import CellState  # noqa: E402

RELEASE_TIMEOUT_S = 60


def wait_for_release(directory: str) -> None:
    open(os.path.join(directory, "held"), "x").close()
    end = time.monotonic() + RELEASE_TIMEOUT_S
    while not os.path.exists(os.path.join(directory, "release")):
        if time.monotonic() > end:
            raise RuntimeError("the held write was never released")
        time.sleep(0.01)


def hold_second_running_write(directory: str) -> None:
    write = run.ledger.write_atomic

    def held_write(path, led):
        if [e.state for e in led.entries].count(CellState.RUNNING) == 2:
            run.ledger.write_atomic = write
            wait_for_release(directory)
        write(path, led)

    run.ledger.write_atomic = held_write


def write_when_locked() -> None:
    take_lock = run.take_lock

    def write_then_refuse(report_dir):
        try:
            return take_lock(report_dir)
        except run.Refused as refused:
            if refused.code == run.EXIT_LOCKED:
                path = os.path.join(report_dir, run.RUN_JSON)
                led = run.ledger.load(path)
                pending = next(e.spec.id for e in led.entries if e.state is CellState.PENDING)
                run.ledger.write_atomic(path, led.transition(pending, CellState.RUNNING))
            raise

    run.take_lock = write_then_refuse


def main(argv) -> int:
    hold_dir = os.environ.get("WIRE_WATCH_TEST_HOLD_DIR")
    if hold_dir:
        hold_second_running_write(hold_dir)
    if os.environ.get("WIRE_WATCH_TEST_WRITE_WHEN_LOCKED"):
        write_when_locked()
    return run.main(argv)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
