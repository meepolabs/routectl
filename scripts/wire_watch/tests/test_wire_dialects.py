"""Which wire lanes read as translated, welded to the daemon's own rule."""

from __future__ import annotations

import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import wire_dialects  # noqa: E402

LANE_RS = os.path.join(HERE, "..", "..", "..", "crates", "routectl-core", "src", "wire_check", "lane.rs")


@unittest.skipUnless(os.path.isfile(LANE_RS), "crates/ absent: no source to weld against")
class WeldTests(unittest.TestCase):
    def test_every_pair_reads_as_the_daemon_classes_it(self) -> None:
        with open(LANE_RS, encoding="utf-8") as handle:
            text = handle.read()

        def labels(enum: str) -> dict:
            body = re.search(rf"impl {enum} \{{.*?\n\}}", text, re.DOTALL)
            assert body is not None, enum
            return dict(re.findall(r'Self::(\w+) => "([a-z-]+)"', body.group(0)))

        ingresses, egresses = labels("IngressDialect"), labels("EgressKind")
        rule = re.search(r"fn wire_dialect\(.*?\n    \}", text, re.DOTALL)
        assert rule is not None
        arms = re.findall(r"((?:Self::\w+[\s|]*)+)=>\s*\{?\s*(None|Some\(IngressDialect::(\w+)\))", rule.group(0))
        speaks = {name: ingress for names, _, ingress in arms for name in re.findall(r"Self::(\w+)", names)}
        self.assertEqual(sorted(speaks), sorted(egresses))
        self.assertEqual(len(ingresses), 3)

        for ingress, ingress_label in ingresses.items():
            for egress, egress_label in egresses.items():
                lane = f"{ingress_label}->{egress_label}"
                with self.subTest(lane):
                    self.assertEqual(wire_dialects.is_translated(lane), speaks[egress] != ingress)


class UnknownLaneTests(unittest.TestCase):
    def test_a_label_that_is_no_known_pair_reads_as_translated(self) -> None:
        for lane in ("chat->new-egress", "new->openai-compat", "openai-compat", "", None, 3, ["chat->openai-compat"]):
            with self.subTest(lane):
                self.assertTrue(wire_dialects.is_translated(lane))


if __name__ == "__main__":
    unittest.main()
