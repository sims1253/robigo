#!/usr/bin/env python3
"""Tests of scripts/heap-image-mutate.py's own logic: where its damage
lands and how a run's end is judged, with no image tool."""
import importlib.util
import os
import random
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("heap_image_mutate", os.path.join(HERE, "heap-image-mutate.py"))
him = importlib.util.module_from_spec(spec)
spec.loader.exec_module(him)


def image(tables_len=4096, body=65536):
    """A file shaped as an image: a header naming its tables' range, the
    tables, a body."""
    h = bytearray(him.HEADER_LEN)
    h[72:80] = him.HEADER_LEN.to_bytes(8, "little")
    h[80:88] = tables_len.to_bytes(8, "little")
    return bytes(h) + bytes(range(256)) * (tables_len // 256) + b"\x00" * body


class HeapImageMutate(unittest.TestCase):
    def test_damage_lands_in_the_header_or_the_tables_or_the_length(self):
        data = image()
        (h0, h1), (t0, t1) = him.checked_ranges(data)
        self.assertEqual((h0, h1, t0, t1), (0, him.HEADER_LEN, him.HEADER_LEN, him.HEADER_LEN + 4096))
        rng = random.Random(7)
        kinds = set()
        for _ in range(500):
            b, kind, at = him.mutate(data, rng)
            kinds.add(kind)
            if kind == "cut":
                self.assertLess(len(b), len(data))
            elif kind == "append":
                self.assertGreater(len(b), len(data))
                self.assertEqual(b[:len(data)], data)
            else:
                self.assertEqual(len(b), len(data))
                diff = [i for i in range(len(b)) if b[i] != data[i]]
                self.assertTrue(diff, kind)
                self.assertTrue(all(h0 <= i < h1 or t0 <= i < t1 for i in diff), (kind, diff[:4]))
        self.assertEqual(kinds, {"flip", "bytes", "cut", "append"})

    def test_a_region_confines_the_damage(self):
        data = image()
        rng = random.Random(3)
        for _ in range(200):
            b, kind, at = him.mutate(data, rng, region=(300, 400))
            self.assertIn(kind, ("flip", "bytes"))
            diff = [i for i in range(len(b)) if b[i] != data[i]]
            self.assertTrue(diff and all(300 <= i < 400 for i in diff))

    def test_only_a_miss_with_a_reason_passes(self):
        self.assertEqual(him.judge(3, "miss: the tables are damaged: x\n"), "miss")
        self.assertEqual(him.judge(0, "hit: ...\n"), "load")
        self.assertEqual(him.judge(0, "ok\n", forged=True), "accepted")
        self.assertEqual(him.judge(3, "something else\n"), "exit 3")
        self.assertEqual(him.judge(-11, ""), "signal")
        self.assertEqual(him.judge(101, "thread 'main' panicked at src/x.rs"), "panic")
        self.assertEqual(him.judge("hang", ""), "hang")


if __name__ == "__main__":
    unittest.main()
