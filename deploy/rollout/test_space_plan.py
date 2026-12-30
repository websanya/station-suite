import unittest
from dataclasses import replace
from unittest.mock import patch
import subprocess

from space_plan import DATA_RESERVE, LIMIT, TMP_RESERVE, Volume, plan, probe


class SpacePlanTest(unittest.TestCase):
    def setUp(self):
        data = Volume(1, 0, 0, 1, 100000000, 110000000, 500, 300, 11)
        self.stats = dict(staging=data, hw=replace(data, current=7),
                          bridge=replace(data, current=18), temporary=replace(data, dev=2, mount=12))
        self.sizes = dict(hw=15, bridge=30)

    def test_exact_and_one_byte_short(self):
        peak = DATA_RESERVE + 15 + 30 + 7 + 18 + 18
        for delta in (0, -1, 1, -18, -43):
            self.stats["hw"] = replace(self.stats["hw"], available=peak + delta)
            data, tmp = plan(self.stats, self.sizes)
            self.assertEqual(data["required_bytes"], peak)
            self.assertEqual(data["ok"], delta >= 0)
            self.assertEqual(data["shortage_bytes"], max(0, -delta))
            self.assertEqual(tmp["required_bytes"], TMP_RESERVE)

    def test_same_device_rounds_each_file_and_reserves_once(self):
        self.stats["temporary"] = self.stats["staging"]
        stats = {k: replace(v, block=8) for k, v in self.stats.items()}
        data, = plan(stats, self.sizes, archive=25, unpack=1)
        self.assertEqual(data["required_bytes"], DATA_RESERVE + 16+32+8+24+32+8)
        self.assertEqual(data["required_inodes"], 22)

    def test_copy_and_rename_across_mounts_blocked(self):
        for dev in (1, 3):
            self.stats["hw"] = replace(self.stats["hw"], dev=dev, mount=13, available=DATA_RESERVE)
            groups = plan(self.stats, self.sizes)
            hw, = [g for g in groups if "hw" in g["roles"]]
            self.assertFalse(hw["ok"])
            self.assertTrue(hw["cross_mount"])
            if dev == 3:
                self.assertEqual(hw["shortage_bytes"], 15 + 7)
                self.assertEqual(groups[0]["required_bytes"], DATA_RESERVE + 25 + 30 + 18)

    def test_ro_or_out_of_inodes(self):
        self.stats["temporary"] = replace(self.stats["temporary"], readonly=1)
        self.stats["bridge"] = replace(self.stats["bridge"], inodes=19)
        data, tmp = plan(self.stats, self.sizes)
        self.assertFalse(tmp["ok"])
        self.assertFalse(data["ok"])
        self.assertEqual(data["shortage_inodes"], 1)

    def test_bad_stats_or_package_fail_closed(self):
        for kw in [dict(files=LIMIT, inodes=LIMIT),dict(files=0),dict(block=0),dict(inodes=-1),dict(available=LIMIT),
                   dict(total=1),dict(readonly=2),dict(current=LIMIT),dict(mount=0)]:
            with self.assertRaises(ValueError):
                plan(dict(self.stats, hw=replace(self.stats["hw"], **kw)), self.sizes)
        for sizes in [dict(hw=0, bridge=10),dict(hw=3),dict(hw=1,bridge=-1),dict(hw=LIMIT,bridge=1)]:
            with self.assertRaises(ValueError):
                plan(self.stats, sizes)

    def test_probe_rejects_malformed_and_duplicate(self):
        row = "hw 1 7 0 1 100000000 110000000 500 300 11\n"
        for text in [row+row,"hw broken\n",row+"\n"]:
            with patch("space_plan.subprocess.run",return_value=subprocess.CompletedProcess([],0,text)):
                with self.assertRaises(ValueError):
                    probe("unused", ["hw"])


if __name__ == "__main__":
    unittest.main()
