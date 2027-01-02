"""run.py's main with the clocks run.py reads held by the caller.

The wall clock run.py reads is fixed at WIRE_WATCH_TEST_WALL_CLOCK, so the
seat horizon does not depend on how long this process took to start. The
monotonic clock it reads stands still except that each runner spawn moves it
on by WIRE_WATCH_TEST_CELL_SECONDS, so whether the deadline has passed at an
admission depends on how many cells were started, not on how fast they ran.
Every other module keeps the real clocks.
"""

import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import run  # noqa: E402


class HeldClock:
    def __init__(self, wall: float, cell_seconds: float) -> None:
        self.wall = wall
        self.cell_seconds = cell_seconds
        self.mono = time.monotonic()

    def __getattr__(self, name: str):
        return getattr(time, name)

    def time(self) -> float:
        return self.wall

    def monotonic(self) -> float:
        return self.mono


def main(argv) -> int:
    wall = float(os.environ["WIRE_WATCH_TEST_WALL_CLOCK"])
    clock = HeldClock(wall, float(os.environ["WIRE_WATCH_TEST_CELL_SECONDS"]))
    spawn = run.cell_process.spawn_runner

    def spawn_and_advance(*args, **kwargs):
        proc = spawn(*args, **kwargs)
        clock.mono += clock.cell_seconds
        return proc

    run.time = clock
    run.cell_process.spawn_runner = spawn_and_advance
    return run.main(argv)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
