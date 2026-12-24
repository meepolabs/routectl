"""run.py's main with every runner spawn held until the runner's start record.

The stub run_capture writes log/<cell>.start.json beside itself once it is
up. A cell's timeout is counted from the moment its spawn returns, so with
the spawn held, a short timeout never stops a stub that has not recorded its
start.
"""

import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import run  # noqa: E402

START_TIMEOUT_S = 10


def hold_until_recorded(spawn, wait):
    """`spawn`, returning only after wait(argv) does. When wait raises, the
    runner's process group is killed first: run.py does not track it yet."""

    def spawn_and_wait(argv, *args, **kwargs):
        proc = spawn(argv, *args, **kwargs)
        try:
            wait(argv)
        except BaseException:
            run.cell_process.end_exited(proc)
            raise
        return proc

    return spawn_and_wait


def wait_for_start_record(argv) -> None:
    cell = os.path.basename(argv[argv.index("--scratch") + 1])
    path = os.path.join(os.path.dirname(argv[0]), "log", cell + ".start.json")
    end = time.monotonic() + START_TIMEOUT_S
    while not os.path.exists(path):
        if time.monotonic() > end:
            raise RuntimeError("the runner never recorded its start")
        time.sleep(0.01)


def main(argv) -> int:
    run.cell_process.spawn_runner = hold_until_recorded(run.cell_process.spawn_runner, wait_for_start_record)
    return run.main(argv)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
