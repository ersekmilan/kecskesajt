"""Synthetic encoder reports for the compute scorer. No Metal device required."""
from pathlib import Path
import runpy
import unittest

scorer = runpy.run_path(str(Path(__file__).resolve().parents[1] / "score-compute.py"))
measure = scorer["measure"]
render_sizes = scorer["render_sizes"]
START = "winmac_metal: gpu times (5 s, 1 submits)"


def row(handle, ms, mixed, calls):
    return (f"by pipeline {handle}: {ms} ms in 1 encoders ({mixed} with other pipelines too), "
            f"{calls} dispatches, first 1x1x1 groups of 32x1x1")


class ComputeTests(unittest.TestCase):
    def test_render_window_omits_exit_and_rejects_missing_rows(self):
        sizes = "winmac_metal: render passes by size (5 s): "
        a = sizes + "1120x624 4 passes 8 draws 7 ms; 1920x1080 2 passes 3 draws 5 ms;"
        b = sizes + "1920x1080 3 passes 6 draws 4 ms;"
        log = [START, a, START, b, START, sizes + "1x1 1 passes 1 draws 500 ms;"]
        self.assertEqual([s.split() for s in render_sizes(log, 2, skip_last=1)], [
            ["9.0", "5", "9", "2", "1920x1080"], ["7.0", "4", "8", "1", "1120x624"]])
        for logs in ([START, a, START], [START, a]):
            with self.assertRaises(ValueError):
                list(render_sizes(logs, 2))

    def test_acceleration_labels(self):
        log = [START, row("0xacce11", 4, 0, 1), row("0xacce12", 3, 0, 1)]
        self.assertEqual([s.split()[-1] for s in measure(log, 1, details=True)],
                         ["metal_bottom_refit", "metal_top_build_or_refit"])

    def test_filter_and_ranking(self):
        log = [START, row("0xa", 200, 1, 20), row("0xa", 3, 0, 100), row("0xb", 5, 0, 2)]
        self.assertEqual(list(measure(log, 1))[0].split()[:4], ["203.0", "1.6917", "120", "1"])
        self.assertTrue(list(measure(log, 1, unmixed_only=True))[0].endswith("0xb"))
        fast = list(measure(log, 1, details=True, unmixed_only=True, by_dispatches=True))[0]
        self.assertEqual(fast.split()[:4], ["3.0", "0.0300", "100", "0"])
        self.assertIn("32x1x1", fast)
        with self.assertRaisesRegex(ValueError, "frame marker"):
            list(measure(log, 1, frame_marker="0xa", unmixed_only=True))

    def test_no_single_pipeline(self):
        with self.assertRaisesRegex(ValueError, "no single-pipeline"):
            list(measure([START, row("0xa", 5, 1, 10)], 1, unmixed_only=True))

    def test_reused_handle(self):
        log = ["compute pipeline made handle=0xa shaders=[compute deadbeef]",
               "compute pipeline 0xa dxil 100 bytes fnv 0000000000000001",
               START, row("0xa", 2, 0, 4)]
        self.assertTrue(list(measure(log, 1))[0].endswith("0xa"))


if __name__ == "__main__":
    unittest.main()
