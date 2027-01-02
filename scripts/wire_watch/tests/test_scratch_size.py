"""scratch_size.tree_size over trees shaped like what a container can write."""

import errno
import os
import subprocess
import sys
import tempfile
import unittest
from typing import Callable, List, Optional, Tuple
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import scratch_size  # noqa: E402

CAP = 1 << 30


def write(path: str, size: int) -> None:
    with open(path, "wb") as handle:
        handle.write(b"x" * size)


def cost(path: str) -> int:
    return scratch_size.charge(os.lstat(path))


Hook = Callable[[int, str], None]


def ignore(walk: int, name: str) -> None:
    pass


class HookedEntry:
    def __init__(self, item, walk: int, before_stat: Hook, after_stat: Hook) -> None:
        self._item, self._walk, self._before, self._after = item, walk, before_stat, after_stat
        self.name, self.path = item.name, item.path

    def stat(self, *, follow_symlinks: bool = True):
        self._before(self._walk, self.name)
        info = self._item.stat(follow_symlinks=follow_symlinks)
        self._after(self._walk, self.name)
        return info


class HookedWalks:
    """Patches the listing tree_size reads. Entries come in name order, all
    listed before the first is read; each hook gets the walk's number, from
    1, and the entry's name right before or right after its stat."""

    def __init__(self, root: str, before_stat: Hook = ignore, after_stat: Hook = ignore) -> None:
        self.count = 0
        self._unlisted: Tuple[Tuple[int, str], ...] = ()
        self.left_out: List[Tuple[int, str]] = []
        real_scandir, root_inode, walks = os.scandir, os.stat(root).st_ino, self

        class Listing:
            def __init__(self, target) -> None:
                if os.fstat(target).st_ino == root_inode:
                    walks.count += 1
                self._listing = real_scandir(target)

            def __enter__(self):
                return self

            def __exit__(self, *exc) -> None:
                self._listing.close()

            def __iter__(self):
                for item in sorted(self._listing, key=lambda entry: entry.name):
                    if (walks.count, item.name) in walks._unlisted:
                        walks.left_out.append((walks.count, item.name))
                        continue
                    yield HookedEntry(item, walks.count, before_stat, after_stat)

        self._patch = mock.patch.object(scratch_size.os, "scandir", Listing)

    def leaving_out(self, *steps: Tuple[int, str]) -> "HookedWalks":
        """Drop each (walk, name) step from that walk's listing."""
        self._unlisted = steps
        return self

    def __enter__(self) -> "HookedWalks":
        self._patch.start()
        return self

    def __exit__(self, *exc) -> None:
        self._patch.stop()


class Remover:
    """A hook that removes a file or an empty directory of `parent` at each
    (walk, name) step."""

    def __init__(self, parent: str, *steps: Tuple[int, str]) -> None:
        self._parent, self._steps = parent, steps
        self.removed: List[Tuple[int, str]] = []

    def __call__(self, walk: int, name: str) -> None:
        if (walk, name) not in self._steps:
            return
        path = os.path.join(self._parent, name)
        if os.path.isdir(path):
            os.rmdir(path)
        else:
            os.unlink(path)
        self.removed.append((walk, name))


class TreeSizeTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_nested_files_are_summed(self) -> None:
        os.makedirs(os.path.join(self.root, "a", "b"))
        write(os.path.join(self.root, "one"), 100_000)
        write(os.path.join(self.root, "a", "b", "two"), 50_000)

        with HookedWalks(self.root) as walks:
            size = scratch_size.tree_size(self.root, CAP)

        self.assertEqual(walks.count, 1)
        self.assertGreaterEqual(size, 150_000)
        self.assertLess(size, 150_000 + 64 * 1024)

    def test_the_root_directory_inode_is_charged(self) -> None:
        for i in range(512):
            write(os.path.join(self.root, "empty-file-with-a-long-name-%04d" % i), 0)
        root_bytes = os.stat(self.root).st_size
        self.assertGreater(root_bytes, 8192, "the fixture did not grow the root directory")

        self.assertEqual(scratch_size.tree_size(self.root, 8192), 8193)

    def test_a_hardlinked_pair_counts_once(self) -> None:
        write(os.path.join(self.root, "one"), 100_000)
        os.link(os.path.join(self.root, "one"), os.path.join(self.root, "two"))

        size = scratch_size.tree_size(self.root, CAP)

        self.assertGreaterEqual(size, 100_000)
        self.assertLess(size, 200_000)

    def test_a_reserved_but_unwritten_extent_counts(self) -> None:
        path = os.path.join(self.root, "reserved")
        write(path, 0)
        done = subprocess.run(["fallocate", "-n", "-l", "8M", path], capture_output=True)
        if done.returncode != 0 or os.stat(path).st_blocks * 512 < 8 << 20:
            self.skipTest("this filesystem does not reserve extents with fallocate -n")
        self.assertEqual(os.stat(path).st_size, 0, "the fixture must reserve without growing the size")

        self.assertGreaterEqual(scratch_size.tree_size(self.root, CAP), 8 << 20)

    def test_a_symlinked_directory_is_not_followed(self) -> None:
        with tempfile.TemporaryDirectory() as outside:
            write(os.path.join(outside, "big"), 1_000_000)
            os.symlink(outside, os.path.join(self.root, "link"))
            os.makedirs(os.path.join(self.root, "sub"))
            os.symlink(outside, os.path.join(self.root, "sub", "link"))
            # Positive control: the same directory reached for real counts.
            self.assertGreaterEqual(scratch_size.tree_size(outside, CAP), 1_000_000)

            self.assertLess(scratch_size.tree_size(self.root, CAP), 1_000_000)

    def test_a_directory_swapped_for_a_link_after_its_stat_is_not_followed(self) -> None:
        sub = os.path.join(self.root, "sub")
        os.makedirs(sub)
        write(os.path.join(sub, "small"), 10)
        real_scandir = os.scandir
        swapped: List[bool] = []

        class SwapAfterStat:
            """`sub` is a directory when the walk stats it and a link to a
            big outside tree by the time the walk descends into it."""

            def __init__(self, item, outside: str) -> None:
                self._item, self._outside = item, outside
                self.name, self.path = item.name, item.path

            def stat(self, *, follow_symlinks: bool = True):
                info = self._item.stat(follow_symlinks=follow_symlinks)
                if self.name == "sub" and not swapped:
                    os.rename(sub, sub + ".moved")
                    os.symlink(self._outside, sub)
                    swapped.append(True)
                return info

        class Listing:
            def __init__(self, target, outside: str) -> None:
                self._listing, self._outside = real_scandir(target), outside

            def __enter__(self):
                return self

            def __exit__(self, *exc) -> None:
                self._listing.close()

            def __iter__(self):
                return (SwapAfterStat(item, self._outside) for item in self._listing)

        with tempfile.TemporaryDirectory() as outside:
            write(os.path.join(outside, "big"), 1_000_000)
            with mock.patch.object(scratch_size.os, "scandir", lambda target: Listing(target, outside)):
                size = scratch_size.tree_size(self.root, CAP)

        self.assertTrue(swapped, "the swap never ran, so nothing was raced")
        self.assertEqual(size, CAP + 1, "a directory that became a link must stop the walk, not be followed")

    def test_an_entry_gone_in_the_first_walk_is_left_out_of_the_size(self) -> None:
        for kind, hook in (("file", "before_stat"), ("directory", "after_stat")):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as root:
                gone = os.path.join(root, "a")
                if kind == "file":
                    write(gone, 100_000)
                else:
                    os.mkdir(gone)
                for name in ("b", "c"):
                    write(os.path.join(root, name), 100_000)
                remove = Remover(root, (1, "a"))

                with HookedWalks(root, **{hook: remove}) as walks:
                    size = scratch_size.tree_size(root, CAP)

                left = (root, os.path.join(root, "b"), os.path.join(root, "c"))
                self.assertEqual(remove.removed, [(1, "a")])
                self.assertEqual(size, sum(cost(path) for path in left))
                self.assertEqual(walks.count, 3)

    def test_a_tree_without_two_quiet_walks_in_a_row_after_a_change_reads_as_over_cap(self) -> None:
        for changed in ((1, 2), (1, 3), (1, 2, 3)):
            with self.subTest(changed=changed), tempfile.TemporaryDirectory() as root:
                steps = [(walk, "e%d" % walk) for walk in changed]
                for _, name in steps:
                    write(os.path.join(root, name), 10)
                remove = Remover(root, *steps)

                with HookedWalks(root, before_stat=remove) as walks:
                    size = scratch_size.tree_size(root, CAP)

                self.assertEqual(remove.removed, steps)
                self.assertEqual(walks.count, 3)
                self.assertEqual(size, CAP + 1)

    def test_a_root_gone_before_the_next_walk_reads_as_over_cap(self) -> None:
        root = os.path.join(self.root, "cell")
        os.mkdir(root)
        write(os.path.join(root, "a"), 10)
        remove = Remover(root, (1, "a"))

        def remove_with_root(walk: int, name: str) -> None:
            remove(walk, name)
            os.rmdir(root)

        with HookedWalks(root, before_stat=remove_with_root) as walks:
            size = scratch_size.tree_size(root, CAP)

        self.assertEqual(remove.removed, [(1, "a")])
        self.assertFalse(os.path.exists(root))
        self.assertEqual(walks.count, 1)
        self.assertEqual(size, CAP + 1)

    def test_a_renamed_file_over_the_limit_is_reported_by_a_later_walk(self) -> None:
        for reported_by, unlisted in ((2, ()), (3, ((2, "moved"),))):
            with self.subTest(reported_by=reported_by), tempfile.TemporaryDirectory() as root:
                big, moved = os.path.join(root, "big"), os.path.join(root, "moved")
                write(big, 200_000)
                renamed: List[int] = []

                def rename_once(walk: int, name: str) -> None:
                    if name == "big":
                        os.rename(big, moved)
                        renamed.append(walk)

                with HookedWalks(root, before_stat=rename_once).leaving_out(*unlisted) as walks:
                    size = scratch_size.tree_size(root, 150_000)

                self.assertEqual(renamed, [1])
                self.assertEqual(walks.left_out, list(unlisted))
                self.assertEqual(size, 150_001)
                self.assertEqual(walks.count, reported_by)

    def test_a_walk_over_a_limit_after_a_gone_entry_is_the_last(self) -> None:
        raised: List[int] = []

        def fail_once(walk: int, name: str) -> None:
            if name == "c" and not raised:
                raised.append(walk)
                raise OSError(errno.EIO, os.strerror(errno.EIO))

        for limit, cap, max_entries, after_stat, walks_wanted in (
            ("none", CAP, 4, ignore, 3),
            ("bytes", 150_000, 4, ignore, 1),
            ("entries", CAP, 3, ignore, 1),
            ("another error", CAP, 4, fail_once, 1),
        ):
            with self.subTest(limit=limit), tempfile.TemporaryDirectory() as root:
                for name, size in (("a", 10), ("b", 10), ("c", 200_000)):
                    write(os.path.join(root, name), size)
                remove = Remover(root, (1, "a"))

                with HookedWalks(root, before_stat=remove, after_stat=after_stat) as walks:
                    size = scratch_size.tree_size(root, cap, max_entries=max_entries)

                self.assertEqual(remove.removed, [(1, "a")])
                self.assertEqual(walks.count, walks_wanted)
                self.assertEqual(size == cap + 1, limit != "none")
        self.assertEqual(raised, [1])

    def test_a_gone_entry_counts_once_against_the_entry_bound_of_its_walk(self) -> None:
        names = ("a", "b", "c", "d")
        listed = len(names) + 1  # and the root
        for hook in ("before_stat", "after_stat"):
            for max_entries, over in ((listed, False), (listed - 1, True)):
                with self.subTest(hook=hook, max_entries=max_entries), tempfile.TemporaryDirectory() as root:
                    for name in names:
                        os.mkdir(os.path.join(root, name))
                    remove = Remover(root, *((1, name) for name in names))

                    with HookedWalks(root, **{hook: remove}) as walks:
                        size = scratch_size.tree_size(root, CAP, max_entries=max_entries)

                    self.assertEqual(remove.removed, [(1, name) for name in names[: max_entries - 1]])
                    self.assertEqual(walks.count, 1 if over else 3)
                    self.assertEqual(size == CAP + 1, over)

    def test_any_other_error_reads_as_over_cap(self) -> None:
        sub = os.path.join(self.root, "sub")
        os.mkdir(sub)
        write(os.path.join(sub, "small"), 10)
        real_open, real_scandir = os.open, os.scandir
        sub_inode = os.stat(sub).st_ino
        raised: List[int] = []

        def fail(code: int) -> None:
            raised.append(code)
            raise OSError(code, os.strerror(code))

        def at_stat(code: int):
            return HookedWalks(self.root, before_stat=lambda walk, name: fail(code) if name == "sub" else None)

        def at_open(code: int):
            def failing_open(path, flags, mode=0o777, *, dir_fd: Optional[int] = None) -> int:
                if path == "sub":
                    fail(code)
                return real_open(path, flags, mode, dir_fd=dir_fd)

            return mock.patch.object(scratch_size.os, "open", failing_open)

        def at_listing(code: int):
            def failing_scandir(target):
                if os.fstat(target).st_ino == sub_inode:
                    fail(code)
                return real_scandir(target)

            return mock.patch.object(scratch_size.os, "scandir", failing_scandir)

        self.assertLess(scratch_size.tree_size(self.root, CAP), CAP)
        for where, code in (
            (at_stat, errno.EACCES),
            (at_stat, errno.EIO),
            (at_stat, errno.ESTALE),
            (at_open, errno.EACCES),
            (at_open, errno.EIO),
            (at_open, errno.ESTALE),
            (at_listing, errno.ENOENT),
        ):
            with self.subTest(where=where.__name__, error=errno.errorcode[code]):
                raised.clear()
                with where(code):
                    size = scratch_size.tree_size(self.root, CAP)

                self.assertEqual(raised, [code])
                self.assertEqual(size, CAP + 1)

    def test_over_cap_and_over_the_entry_bound_read_as_over_cap(self) -> None:
        write(os.path.join(self.root, "one"), 10_000)
        self.assertEqual(scratch_size.tree_size(self.root, 100), 101)
        for i in range(5):
            write(os.path.join(self.root, f"empty-{i}"), 0)
        self.assertEqual(scratch_size.tree_size(self.root, CAP, max_entries=3), CAP + 1)

    def test_a_tree_deeper_than_the_bound_reads_as_over_cap(self) -> None:
        path = self.root
        for _ in range(4):
            path = os.path.join(path, "d")
            os.mkdir(path)
        with mock.patch.object(scratch_size, "SIZE_WALK_MAX_DEPTH", 2):
            self.assertEqual(scratch_size.tree_size(self.root, CAP), CAP + 1)
        self.assertLess(scratch_size.tree_size(self.root, CAP), CAP)

    def test_a_symlinked_root_is_refused(self) -> None:
        link = os.path.join(self.root, "link")
        os.symlink(self.root, link)
        self.assertEqual(scratch_size.tree_size(link, CAP), CAP + 1)

    def test_the_entry_budget_is_a_parameter(self) -> None:
        for i in range(10):
            write(os.path.join(self.root, f"e{i}"), 0)
        self.assertEqual(scratch_size.tree_size(self.root, CAP, max_entries=5), CAP + 1)
        self.assertLess(scratch_size.tree_size(self.root, CAP, max_entries=50), CAP)

    def test_a_missing_root_reads_as_over_cap(self) -> None:
        self.assertEqual(scratch_size.tree_size(os.path.join(self.root, "absent"), 10), 11)

    def test_no_descriptor_is_left_open_when_the_walk_fails_deep_inside(self) -> None:
        if not os.path.isdir("/proc/self/fd"):
            self.skipTest("no /proc/self/fd")
        deep = os.path.join(self.root, "a", "b", "c")
        os.makedirs(os.path.join(deep, "sub"))
        remove = Remover(deep, (1, "sub"))

        def swap_for_a_file(walk: int, name: str) -> None:
            remove(walk, name)
            if name == "sub":
                write(os.path.join(deep, name), 10)

        before = len(os.listdir("/proc/self/fd"))
        with HookedWalks(self.root, after_stat=swap_for_a_file):
            size = scratch_size.tree_size(self.root, CAP)

        self.assertEqual(remove.removed, [(1, "sub")], "nothing was swapped, so no error path ran")
        self.assertEqual(size, CAP + 1)
        self.assertEqual(len(os.listdir("/proc/self/fd")), before)

    def test_no_descriptor_is_left_open_over_repeated_walks(self) -> None:
        if not os.path.isdir("/proc/self/fd"):
            self.skipTest("no /proc/self/fd")
        for changed, over in ((1, False), (3, True)):
            with self.subTest(changed=changed), tempfile.TemporaryDirectory() as root:
                deep = os.path.join(root, "a", "b", "c")
                files = [(walk, "file%d" % walk) for walk in range(1, changed + 1)]
                dirs = [(walk, "dir%d" % walk) for walk in range(1, changed + 1)]
                for _, name in dirs:
                    os.makedirs(os.path.join(deep, name))
                for _, name in files:
                    write(os.path.join(deep, name), 10)
                remove_file, remove_dir = Remover(deep, *files), Remover(deep, *dirs)

                before = len(os.listdir("/proc/self/fd"))
                with HookedWalks(root, before_stat=remove_file, after_stat=remove_dir):
                    size = scratch_size.tree_size(root, CAP)

                self.assertEqual((remove_file.removed, remove_dir.removed), (files, dirs))
                self.assertEqual(size == CAP + 1, over)
                self.assertEqual(len(os.listdir("/proc/self/fd")), before)

    def test_no_descriptor_is_left_open(self) -> None:
        if not os.path.isdir("/proc/self/fd"):
            self.skipTest("no /proc/self/fd")
        os.makedirs(os.path.join(self.root, "a", "b", "c"))
        write(os.path.join(self.root, "a", "b", "c", "f"), 10)
        before = len(os.listdir("/proc/self/fd"))

        scratch_size.tree_size(self.root, CAP)
        scratch_size.tree_size(self.root, 1)

        self.assertEqual(len(os.listdir("/proc/self/fd")), before)


if __name__ == "__main__":
    unittest.main()
