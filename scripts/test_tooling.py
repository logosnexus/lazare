#!/usr/bin/env python3
"""Regression tests for the gate's own tooling (D-560..D-572, D-300).

Each check below once passed while doing nothing, or hung, or crashed with a
traceback. The tests run without root, images, strace or a built binary; a
stub shell script stands in for lazare where one is needed.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
for sub in ("scripts", "bench", "bench/perf"):
    sys.path.insert(0, str(ROOT / sub))

import ab_bench  # noqa: E402
import bench_o  # noqa: E402
import check_status  # noqa: E402
import golden  # noqa: E402
import make_corpus  # noqa: E402
import make_images  # noqa: E402
import perf_gate  # noqa: E402
import perf_gate_o  # noqa: E402
import render_docs  # noqa: E402
import repro_x26  # noqa: E402
import review_repro  # noqa: E402
import sbom  # noqa: E402

BASH = shutil.which("bash") or "/bin/bash"


def run_main(module, argv: list[str]) -> tuple[int, str]:
    """Call `module.main()` with `argv`; return (exit code, stdout)."""
    output = io.StringIO()
    old_argv = sys.argv
    sys.argv = [module.__name__, *argv]
    try:
        with contextlib.redirect_stdout(output):
            try:
                code = module.main()
            except SystemExit as exc:
                code = exc.code if isinstance(exc.code, int) else 2
                output.write(str(exc.code))
    finally:
        sys.argv = old_argv
    return code, output.getvalue()


def write_stub(path: Path, body: str) -> Path:
    path.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
    path.chmod(0o755)
    return path


@contextlib.contextmanager
def time_limit(seconds: int):
    """Fail the test instead of hanging forever (needs SIGALRM)."""
    if not hasattr(signal, "SIGALRM"):
        yield
        return

    def expired(_signum, _frame):
        raise TimeoutError(f"no result within {seconds} s")

    old = signal.signal(signal.SIGALRM, expired)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, old)


class TempDirTest(unittest.TestCase):
    def setUp(self) -> None:
        self._temp = tempfile.TemporaryDirectory(prefix="lazare-tooling-test-")
        self.root = Path(self._temp.name)

    def tearDown(self) -> None:
        self._temp.cleanup()


class GoldenTest(TempDirTest):
    """D-561: the golden check fails closed."""

    def setUp(self) -> None:
        super().setUp()
        self.images = self.root / "images"
        self.images.mkdir()
        self.lazare = write_stub(self.root / "lazare", "exit 0")

    def manifest(self, name: str) -> None:
        meta = {"image": f"{name}.img", "image_path": f"{name}.img", "deleted": []}
        (self.images / f"{name}.json").write_text(json.dumps(meta))

    def test_d561_missing_binary_fails(self) -> None:
        code, out = run_main(golden, ["--lazare", str(self.root / "nope"), "--images-dir", str(self.images)])
        self.assertEqual(code, 1)
        self.assertIn("GOLDEN FAIL", out)

    def test_d561_empty_or_unknown_modes_are_errors(self) -> None:
        for modes in ("", " , ", "raw,bogus"):
            with self.subTest(modes=modes), self.assertRaises(SystemExit):
                golden.parse_modes(modes)
        self.assertEqual(golden.parse_modes("raw, unallocated"), ["raw", "unallocated"])

    def test_d561_manifest_without_image_fails(self) -> None:
        self.manifest("mixed_fat32")
        code, out = run_main(golden, ["--lazare", str(self.lazare), "--images-dir", str(self.images)])
        self.assertEqual(code, 1)
        self.assertIn("FAIL golden mixed_fat32.json: image missing", out)

    def test_d561_allow_missing_skips_visibly(self) -> None:
        self.manifest("mixed_fat32")
        code, out = run_main(
            golden, ["--lazare", str(self.lazare), "--images-dir", str(self.images), "--allow-missing"]
        )
        self.assertEqual(code, 0)
        self.assertIn("SKIPPED golden", out)
        self.assertNotIn("GOLDEN GREEN", out)

    def test_d561_no_manifest_fails(self) -> None:
        code, out = run_main(golden, ["--lazare", str(self.lazare), "--images-dir", str(self.images)])
        self.assertEqual(code, 1)
        self.assertIn("no image manifests", out)


class CheckStatusTest(TempDirTest):
    """D-564: statuses are whole words from a fixed vocabulary."""

    def test_d564_in_progress_is_not_in_review(self) -> None:
        for raw in ("IN PROGRESS", "IN REVIEW", "", "  ", "Closedish"):
            with self.subTest(raw=raw), self.assertRaises(check_status.StatusError):
                check_status.status_word(raw)
        self.assertEqual(check_status.status_word("**Closed** (D-12)"), "CLOSED")

    def test_d564_done_belongs_to_progress_only(self) -> None:
        self.assertEqual(check_status.canonical_status("DONE", "progress"), "FIXED")
        self.assertEqual(check_status.canonical_status("Mitigated", "review"), "PARTIAL")
        with self.assertRaises(check_status.StatusError):
            check_status.canonical_status("DONE", "review")

    def test_d564_missing_document_is_a_status_fail(self) -> None:
        code, out = run_main(check_status, ["--progress", str(self.root / "nope.md")])
        self.assertEqual(code, 1)
        self.assertIn("STATUS FAIL: cannot read", out)


class HarnessRunTest(TempDirTest):
    """D-569: the A/B harnesses neither hang on stderr nor count a crash."""

    def setUp(self) -> None:
        super().setUp()
        # More stderr than any pipe buffer; an undrained pipe blocks the child.
        self.noisy = write_stub(self.root / "lazare", "head -c 2097152 /dev/zero >&2\nexit 0")
        self.image = self.root / "image.img"
        self.image.write_bytes(b"\0" * 512)

    def test_d569_ab_bench_run_survives_a_large_stderr(self) -> None:
        with time_limit(60):
            result = ab_bench.run(str(self.noisy), str(self.image), [], str(self.root), "a")
        self.assertEqual(result["rc"], 0)

    def test_d569_bench_o_one_survives_a_large_stderr(self) -> None:
        work = self.root / "work"
        work.mkdir()
        with time_limit(60):
            _wall, _peak, rc, err, _out, _rep = bench_o.one(
                str(self.noisy), str(self.image), [], str(work), False
            )
        self.assertEqual(rc, 0)
        self.assertEqual(len(err), 2097152)

    def test_d569_only_completed_scans_count(self) -> None:
        runs = {"a0": {"rc": 0}, "a1": {"rc": 3}, "b0": {"rc": 1}, "b1": {"rc": -11}, "b2": {"rc": 2}}
        self.assertEqual(
            ab_bench.rc_failures(runs, set()), ["b0 exited 1", "b1 exited -11", "b2 exited 2"]
        )
        self.assertEqual(ab_bench.rc_failures(runs, {1, 2, -11}), [])


class PerfGateTest(TempDirTest):
    """D-567 and D-300: perf_gate.py checks every threshold it holds."""

    def test_d567_unknown_scenario_or_key_is_an_error(self) -> None:
        cfg = {
            "scenarios": {
                "s9_4m": {"max_seconds": 3.0, "max_rss_mib": 256, "baseline_seconds": 1.0},
                "s10": {"max_seconds": 1.0},
            },
            "extra": {},
        }
        errors = perf_gate.threshold_errors(cfg)
        self.assertIn("unknown top-level key 'extra'", errors)
        self.assertIn("scenarios.s9_4m.baseline_seconds is not evaluated", errors)
        self.assertIn("scenario 's10' has no implementation in perf_gate.py", errors)

    @unittest.skipIf(perf_gate.tomllib is None, "tomllib needs Python 3.11")
    def test_d567_committed_thresholds_are_all_evaluated(self) -> None:
        text = (ROOT / "bench/perf/thresholds.toml").read_text()
        self.assertEqual(perf_gate.threshold_errors(perf_gate.tomllib.loads(text)), [])

    def test_d300_missing_binary_stops_the_gate(self) -> None:
        code, out = run_main(perf_gate, ["--lazare", str(self.root / "nope")])
        self.assertEqual(code, 2)
        self.assertIn("lazare binary not found", out)
        self.assertNotIn("PERF GREEN", out)

    def test_d300_missing_thresholds_stops_the_gate(self) -> None:
        lazare = write_stub(self.root / "lazare", "exit 0")
        code, out = run_main(
            perf_gate, ["--lazare", str(lazare), "--thresholds", str(self.root / "nope.toml")]
        )
        self.assertEqual(code, 2)
        self.assertIn("thresholds file not found", out)

    def test_d567_run_reports_peak_rss(self) -> None:
        if not hasattr(os, "wait4"):
            self.skipTest("no os.wait4")
        _t, rc, _err, peak = perf_gate.run(["sh", "-c", "exit 4"])
        self.assertEqual(rc, 4)
        self.assertIsNotNone(peak)
        self.assertGreater(peak, 0)


    @unittest.skipIf(perf_gate.tomllib is None, "tomllib needs Python 3.11")
    def test_d672_missing_or_mistyped_limit_is_an_error(self) -> None:
        text = (ROOT / "bench/perf/thresholds.toml").read_text()
        cfg = perf_gate.tomllib.loads(text)
        del cfg["scenarios"]["s9_4m"]
        self.assertIn("scenario 's9_4m' has no [scenarios.s9_4m] table", perf_gate.threshold_errors(cfg))
        cfg = perf_gate.tomllib.loads(text)
        del cfg["scenarios"]["s9_4m"]["max_rss_mib"]
        cfg["scenarios"]["rand64m"]["max_regression_ratio"] = "1.1"
        errors = perf_gate.threshold_errors(cfg)
        self.assertIn("scenarios.s9_4m.max_rss_mib is missing", errors)
        self.assertIn("scenarios.rand64m.max_regression_ratio must be a positive number", errors)
        self.assertEqual(perf_gate.threshold_errors({"scenarios": {}})[:1], ["scenario 's9_4m' has no [scenarios.s9_4m] table"])

    @unittest.skipIf(perf_gate.tomllib is None, "tomllib needs Python 3.11")
    def test_d672_deleted_scenario_stops_the_gate(self) -> None:
        lazare = write_stub(self.root / "lazare", "exit 0")
        thresholds = self.root / "t.toml"
        thresholds.write_text("[scenarios.rand64m]\nmax_regression_ratio = 1.10\n")
        code, out = run_main(perf_gate, ["--lazare", str(lazare), "--thresholds", str(thresholds)])
        self.assertEqual(code, 2, out)
        self.assertIn("s9_4m", out)
        self.assertNotIn("PERF GREEN", out)

    def test_d672_relative_limit_needs_a_baseline(self) -> None:
        cfg = {"scenarios": {"rand64m": {"max_regression_ratio": 1.1}}}
        self.assertEqual(perf_gate.baseline_errors(cfg, {"rand64m": {"median_seconds": 0.03}}), [])
        self.assertEqual(len(perf_gate.baseline_errors(cfg, {})), 1)

    def test_d675_a_hung_scan_is_killed_at_the_deadline(self) -> None:
        if not hasattr(os, "wait4"):
            self.skipTest("no os.wait4")
        with time_limit(30):
            seconds, rc, err, _peak = perf_gate.run(["sleep", "60"], timeout=0.5)
        self.assertIsNone(rc)
        self.assertIn("timeout", err)
        self.assertLess(seconds, 20)


class PerfGateOTest(unittest.TestCase):
    """D-562: Part O compares only what it measured."""

    @unittest.skipIf(perf_gate_o.tomllib is None, "tomllib needs Python 3.11")
    def test_d562_committed_thresholds_are_all_read(self) -> None:
        self.assertEqual(perf_gate_o.threshold_errors(perf_gate_o.load_thresholds()), [])

    @unittest.skipIf(perf_gate_o.tomllib is None, "tomllib needs Python 3.11")
    def test_d562_unread_key_and_wrong_pin_are_errors(self) -> None:
        th = perf_gate_o.load_thresholds()
        th["meta"]["run_fixture_sha256"] = "0" * 64
        th["raw"]["image_sha256"] = "1" * 64
        th["extra"] = {"x": 1}
        errors = perf_gate_o.threshold_errors(th)
        self.assertIn("[meta] run_fixture_sha256 is not read by the gate", errors)
        self.assertIn("unknown table [extra]", errors)
        self.assertTrue(any(e.startswith("[raw] image_sha256") for e in errors), errors)

    def test_d562_unmeasured_reads_are_not_equal(self) -> None:
        self.assertIsNone(perf_gate_o.same_read_bytes({}, {}))
        self.assertIsNone(perf_gate_o.same_read_bytes({"read_bytes": 5}, {"read_bytes": None}))
        self.assertTrue(perf_gate_o.same_read_bytes({"read_bytes": 5}, {"read_bytes": 5}))
        self.assertFalse(perf_gate_o.same_read_bytes({"read_bytes": 5}, {"read_bytes": 6}))

    def test_d562_unmeasured_peak_is_not_a_pass(self) -> None:
        failures: list[str] = []
        notes: list[str] = []
        perf_gate_o.check_vmhwm("O-SYNTH", {"rss_peak_mib": None}, 64, failures, notes)
        if os.path.isdir("/proc/self"):
            self.assertEqual(failures, ["O-SYNTH: peak VmHWM was not measured"])
        else:
            self.assertEqual(len(notes), 1)
        failures.clear()
        perf_gate_o.check_vmhwm("O-SYNTH", {"rss_peak_mib": 65}, 64, failures, notes)
        self.assertEqual(failures, ["O-SYNTH: VmHWM 65 MiB > 64 MiB"])

    def test_d562_counter_skip_fails_when_required(self) -> None:
        failures: list[str] = []
        notes: list[str] = []
        perf_gate_o.counter_unavailable("O-SYNTH", {"reason": "no strace"}, True, failures, notes)
        perf_gate_o.counter_unavailable("O-SYNTH", {"reason": "no strace"}, False, failures, notes)
        self.assertEqual(len(failures), 1)
        self.assertEqual(len(notes), 1)


    @unittest.skipIf(perf_gate_o.tomllib is None, "tomllib needs Python 3.11")
    def test_d672_missing_or_mistyped_key_is_an_error(self) -> None:
        th = perf_gate_o.load_thresholds()
        del th["synthetic"]["max_read_ratio"]
        del th["wall"]
        th["e01"]["max_vmhwm_mib_t2"] = "64"
        th["synthetic"]["candidates"] = 40.5
        errors = perf_gate_o.threshold_errors(th)
        self.assertIn("[synthetic] max_read_ratio is missing", errors)
        self.assertIn("table [wall] is missing", errors)
        self.assertIn("[e01] max_vmhwm_mib_t2 must be a number", errors)
        self.assertIn("[synthetic] candidates must be a whole number", errors)

    @unittest.skipIf(perf_gate_o.tomllib is None, "tomllib needs Python 3.11")
    def test_d672_missing_key_exits_2_not_a_traceback(self) -> None:
        th = perf_gate_o.load_thresholds()
        del th["synthetic"]["max_read_ratio"]
        with mock.patch.object(perf_gate_o, "load_thresholds", return_value=th):
            code, out = run_main(perf_gate_o, ["--lazare", "/nonexistent/lazare"])
        self.assertEqual(code, 2, out)
        self.assertIn("max_read_ratio is missing", out)

    def test_d673_measured_zero_peak_is_a_measurement(self) -> None:
        failures: list[str] = []
        notes: list[str] = []
        perf_gate_o.check_vmhwm("O-SYNTH", {"rss_peak_mib": 0.0}, 64, failures, notes)
        self.assertEqual(failures, [])
        self.assertEqual(notes, [])

    def test_d824_shared_runners_report_the_self_check_wall_ratio(self) -> None:
        fast, slow = {"wall_median_s": 0.02}, {"wall_median_s": 0.09}
        for setting, gates in (("", True), ("1", False)):
            for first, second, ratio in ((fast, slow, "4.50"), (slow, fast, "0.22")):
                failures: list[str] = []
                output = io.StringIO()
                with mock.patch.dict(os.environ, {"LAZARE_TIMING_ADVISORY": setting}):
                    with contextlib.redirect_stdout(output):
                        perf_gate_o.self_check_wall(first, second, failures)
                        perf_gate_o.self_check_wall(fast, fast, failures)
                message = f"self-check: wall ratio {ratio} outside 0.5..2.0"
                self.assertEqual(failures, [message] if gates else [])
                self.assertEqual(output.getvalue(), "" if gates else f"ADVISORY timing: {message}\n")

    def test_d671_self_check_fails_when_a_count_is_missing(self) -> None:
        cases = [
            # (first, second, require_counter, failures expected)
            ({"status": "OK", "read_bytes": 5}, {"status": "OK"}, False, 1),
            ({"status": "OK", "read_bytes": 5}, {"status": "SKIP"}, False, 1),
            ({"status": "SKIP"}, {"status": "SKIP"}, True, 1),
            ({"status": "SKIP"}, {"status": "SKIP"}, False, 0),
            ({"status": "OK", "read_bytes": 5}, {"status": "OK", "read_bytes": 5}, True, 0),
            ({"status": "OK", "read_bytes": 5}, {"status": "OK", "read_bytes": 6}, False, 1),
        ]
        for first, second, require, expected in cases:
            with self.subTest(first=first, second=second, require=require):
                failures: list[str] = []
                perf_gate_o.self_check_reads(first, second, require, failures)
                self.assertEqual(len(failures), expected, failures)


class ReproX26Test(unittest.TestCase):
    """D-563: exit 1 passes only with the refusal it is meant to show."""

    def test_d563_outcomes(self) -> None:
        refusal = repro_x26.REFUSALS["vhd"]
        self.assertTrue(repro_x26.outcome_ok(0, True, "", refusal))
        self.assertTrue(repro_x26.outcome_ok(3, True, "", refusal))
        self.assertFalse(repro_x26.outcome_ok(0, False, "", refusal))
        self.assertTrue(repro_x26.outcome_ok(1, False, f"error: {refusal} 9", refusal))
        self.assertFalse(repro_x26.outcome_ok(1, False, "error: cannot open", refusal))
        self.assertFalse(repro_x26.outcome_ok(1, False, f"{refusal} ... panicked at", refusal))
        self.assertFalse(repro_x26.outcome_ok(2, True, refusal, refusal))
        self.assertFalse(repro_x26.outcome_ok(-9, True, refusal, refusal))


class ChildDeadlineTest(TempDirTest):
    """D-675: the gate helpers kill a scan that does not finish."""

    def test_d675_x26_child_is_killed_at_the_deadline(self) -> None:
        if not hasattr(os, "wait4") or not hasattr(os, "fork"):
            self.skipTest("needs os.fork and os.wait4")
        import argparse

        stub = write_stub(self.root / "lazare", "exec sleep 60")
        image = self.root / "x.img"
        image.write_bytes(b"\0" * 512)
        args = argparse.Namespace(
            lazare=stub, time_budget=5, rlimit_mib=1024, max_seconds=7.0, kill_after=0.5
        )
        with time_limit(30), contextlib.redirect_stderr(io.StringIO()):
            code, elapsed, _rss, _log = repro_x26.run_case(args, image, "raw")
        self.assertEqual(code, -signal.SIGKILL)
        self.assertLess(elapsed, 20)

    def test_d675_default_deadline_is_past_the_checked_limit(self) -> None:
        import argparse

        args = argparse.Namespace(max_seconds=7.0, kill_after=None)
        self.assertGreater(repro_x26.child_timeout(args), args.max_seconds)
        self.assertEqual(repro_x26.child_timeout(argparse.Namespace(max_seconds=7.0, kill_after=2.0)), 2.0)

    def test_d675_no_helper_waits_without_a_deadline(self) -> None:
        for script in ("perf_gate.py", "repro_x08b.py", "repro_x26.py"):
            with self.subTest(script=script):
                text = (ROOT / "scripts" / script).read_text()
                self.assertNotRegex(text, r"os\.wait4\([^)]*,\s*0\)")
                self.assertIn("wait4_deadline", text)


class ReviewReproScenarioTest(TempDirTest):
    """D-674 and D-676: two review scenarios test what they name."""

    def test_d674_x15_checks_the_median_pair(self) -> None:
        times = [1.0] * 9
        # Five slow pairs of nine: the median is slow, the second-smallest is not.
        self.assertIn("exceeds", review_repro.x15_slow_median([1.0] * 4 + [1.2] * 5, times, times))
        self.assertEqual(review_repro.x15_slow_median([1.0] * 5 + [1.2] * 4, times, times), "")
        self.assertNotEqual(review_repro.x15_slow_median([], [], []), "")

    def test_d785_x18_second_run_leaves_detection_to_lazare(self) -> None:
        args = review_repro.auto_x18_args(Path("lazare"), Path("x.img"), Path("o"), Path("r.json"))
        for flag in ("--mode", "--no-fs", "--input-format"):
            self.assertNotIn(flag, args)
        self.assertIn("--json-report", args)

    def test_d676_x08_fixture_has_its_descriptor_where_the_header_says(self) -> None:
        if not hasattr(os, "wait4"):
            self.skipTest("X08 needs os.wait4")
        stub = write_stub(
            self.root / "lazare",
            "echo 'error: no FAT32/NTFS filesystem found at offset 0' >&2; exit 1",
        )
        error = review_repro.case_x08(stub, self.root, self.root, None)
        self.assertEqual(error, "")
        data = (self.root / "x08.vmdk").read_bytes()
        offset = int.from_bytes(data[28:36], "little")
        size = int.from_bytes(data[36:44], "little")
        self.assertEqual((offset, size), (1, 1))
        self.assertTrue(data[offset * 512:].startswith(b"# Disk DescriptorFile"))

    def test_d676_x08_fails_when_the_vmdk_is_refused(self) -> None:
        refused = "error: VMDK sparse extent has no embedded descriptor"
        self.assertNotEqual(review_repro.x08_reader_reached(1, refused), "")
        self.assertNotEqual(review_repro.x08_reader_reached(2, "usage"), "")
        self.assertEqual(review_repro.x08_reader_reached(0, ""), "")
        self.assertEqual(
            review_repro.x08_reader_reached(1, "error: no FAT32/NTFS filesystem found at offset 0"), ""
        )


class RenderDocsTest(TempDirTest):
    """D-571: one-line help keeps its text; a stale binary is refused."""

    def test_d571_one_line_help_keeps_its_description(self) -> None:
        text = (
            "Options:\n"
            "      --partition <PARTITION>\n"
            "          Volumes to scan: all, largest or a 1-based partition number [default: all]\n"
            "\n"
            "  -t, --types <TYPES>\n"
            "          File types to look for, comma-separated [alias: --type]\n"
        )
        records = {r["long"]: r for r in render_docs.parse_scan_help(text)}
        self.assertEqual(
            records["--partition"]["description"],
            "Volumes to scan: all, largest or a 1-based partition number",
        )
        self.assertEqual(records["--partition"]["default"], "all")
        self.assertEqual(records["--types"]["description"], "File types to look for, comma-separated")
        self.assertEqual(records["--types"]["alias"], "--type")

    def test_d679_computed_default_is_read_from_the_help(self) -> None:
        text = (
            "Limits:\n"
            "      --max-work-per-candidate <SIZE>\n"
            "          Bytes analysed and validated for one candidate (0 = unlimited; default: 8 x --max-size, at least 256 MiB)\n"
            "\n"
            "      --max-memory <SIZE>\n"
            "          Memory the scan may hold (default: half of it)\n"
            "\n"
            "          [default: 1G]\n"
            "\n"
            "      --verify\n"
            "          Check every file again\n"
        )
        records = {r["long"]: r for r in render_docs.parse_scan_help(text)}
        self.assertEqual(records["--max-work-per-candidate"]["default"], "8 x --max-size, at least 256 MiB")
        # clap's own default wins over a prose one.
        self.assertEqual(records["--max-memory"]["default"], "1G")
        table = render_docs.render_table(list(records.values()))
        self.assertIn("| `--max-work-per-candidate <SIZE>` | `8 x --max-size, at least 256 MiB` |", table)
        self.assertIn("| `--verify` | `off` |", table)

    def test_d571_binary_older_than_sources_is_stale(self) -> None:
        binary = write_stub(self.root / "lazare", "exit 0")
        os.utime(binary, (0, 0))
        self.assertIsNotNone(render_docs.stale_against_sources(binary))
        with self.assertRaises(SystemExit):
            render_docs.generated_block(binary)
        os.utime(binary, None)
        self.assertIsNone(render_docs.stale_against_sources(binary))

    def test_d571_default_binary_follows_cargo_target_dir(self) -> None:
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(self.root)}):
            self.assertEqual(render_docs.default_binary(), self.root / "release" / "lazare")


class SbomTest(unittest.TestCase):
    """D-570: the SBOM always lists the package it describes."""

    PACKAGES = [
        {"id": "lazare 0.1.0 (path+file:///w)", "name": "lazare", "version": "0.1.0", "source": None,
         "license": "MIT", "dependencies": []},
        {"id": "winio 0.1.0 (path+file:///w/crates/winio)", "name": "winio", "version": "0.1.0",
         "source": None, "license": "MIT", "dependencies": []},
    ]

    def test_d570_root_without_resolve_root(self) -> None:
        metadata = {
            "packages": self.PACKAGES,
            "workspace_members": [p["id"] for p in self.PACKAGES],
            "resolve": {"root": None, "nodes": []},
        }
        self.assertEqual(sbom.root_package_id(metadata), self.PACKAGES[0]["id"])
        doc = sbom.build_document(metadata)
        self.assertIn(sbom.ROOT_ID, [p["SPDXID"] for p in doc["packages"]])

    def test_d570_unknown_root_is_an_error(self) -> None:
        metadata = {"packages": self.PACKAGES[1:], "workspace_members": [], "resolve": None}
        with self.assertRaises(ValueError):
            sbom.root_package_id(metadata)


class ImportableTest(unittest.TestCase):
    def test_d570_ntfs_history_eval_imports_without_running(self) -> None:
        result = subprocess.run(
            [sys.executable, "-c", "import ntfs_history_eval"],
            cwd=ROOT / "scripts",
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")


class HelperArgsTest(TempDirTest):
    """D-783: the developer helpers parse their arguments with argparse."""

    def run_helper(self, script: str, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", str(ROOT / "scripts" / script), *args],
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_d783_ntfs_history_eval_help_and_missing_arguments(self) -> None:
        shown = self.run_helper("ntfs_history_eval.py", "--help")
        self.assertEqual(shown.returncode, 0, shown.stderr)
        self.assertIn("usage:", shown.stdout)
        missing = self.run_helper("ntfs_history_eval.py")
        self.assertEqual(missing.returncode, 2)
        self.assertNotIn("Traceback", missing.stderr)
        self.assertIn("required", missing.stderr)

    def test_d783_ext4_fixture_payloads_help_writes_nothing(self) -> None:
        shown = self.run_helper("ext4_fixture_payloads.py", "--help")
        self.assertEqual(shown.returncode, 0, shown.stderr)
        self.assertIn("usage:", shown.stdout)
        self.assertEqual(list(self.root.iterdir()), [])
        missing = self.run_helper("ext4_fixture_payloads.py")
        self.assertEqual(missing.returncode, 2)
        self.assertEqual(list(self.root.iterdir()), [])
        written = self.run_helper("ext4_fixture_payloads.py", "payload")
        self.assertEqual(written.returncode, 0, written.stderr)
        self.assertTrue((self.root / "payload" / "keep.png").is_file())


class MakeImagesTest(TempDirTest):
    """D-560: a tracked manifest without its image is rebuilt."""

    def test_d560_manifest_alone_is_not_a_built_image(self) -> None:
        (self.root / "mixed_fat32.json").write_text("{}")

        class Built(Exception):
            pass

        with mock.patch.object(make_images, "make_image", side_effect=Built), mock.patch.object(
            make_images.subprocess, "run"
        ):
            with self.assertRaises(Built):
                make_images.build_one(
                    "mixed", "fat32", str(self.root), {"files": []}, str(self.root), 64, "", False
                )

    def test_d560_manifest_and_image_are_kept(self) -> None:
        (self.root / "mixed_fat32.json").write_text("{}")
        (self.root / "mixed_fat32.img").write_bytes(b"\0")
        with mock.patch.object(make_images, "make_image", side_effect=AssertionError):
            with contextlib.redirect_stdout(io.StringIO()):
                meta = make_images.build_one(
                    "mixed", "fat32", str(self.root), {"files": []}, str(self.root), 64, "", False
                )
        self.assertEqual(meta, str(self.root / "mixed_fat32.json"))


    def test_d670_fat32_images_need_no_root(self) -> None:
        with mock.patch.object(make_images.shutil, "which", return_value="/usr/bin/tool"), mock.patch.object(
            make_images.os, "geteuid", return_value=1000
        ):
            make_images.check_tools(["fat32"])
            with self.assertRaises(SystemExit) as raised:
                make_images.check_tools(["fat32", "ntfs"])
        self.assertIn("root", str(raised.exception))

    @unittest.skipUnless(
        all(shutil.which(t) for t in make_images.TOOLS["fat32"]), "parted, dosfstools or mtools missing"
    )
    def test_d670_fat32_image_is_written_without_a_mount(self) -> None:
        image = str(self.root / "t.img")
        payload = self.root / "a.jpg"
        payload.write_bytes(b"\xff\xd8\xff" + bytes(range(256)) * 40)
        with contextlib.redirect_stdout(io.StringIO()):
            volume = make_images.make_image(image, 64, "fat32")
            self.assertEqual(make_images.partition_extent(image)[0], 1024 * 1024)
            volume.copy(str(payload), "photos/a.jpg")
            volume.copy(str(payload), "photos/b.jpg")
            volume.delete("photos/a.jpg")
            listing = volume.listing()
            volume.close()
        self.assertTrue(any(line.endswith("b.jpg") for line in listing), listing)
        self.assertFalse(any(line.endswith("a.jpg") for line in listing), listing)
        # The deleted file's bytes stay in the image for the carver.
        self.assertIn(payload.read_bytes()[:1024], Path(image).read_bytes())


class MakeCorpusTest(TempDirTest):
    """D-677: an edge-case sample is never silently written without its property."""

    def test_d677_missing_tool_stops_the_corpus(self) -> None:
        missing = {"exiftool": None, "convert": "/usr/bin/convert"}
        with mock.patch.object(make_corpus, "found_tools", return_value=missing), mock.patch.object(
            make_corpus, "MISSING_DEPENDENCY", None
        ):
            code, out = run_main(make_corpus, ["--out", str(self.root / "corpus")])
        self.assertNotEqual(code, 0)
        self.assertIn("exiftool (EXIF thumbnail sample)", out)
        self.assertIn("--allow-missing-tools", out)
        self.assertFalse((self.root / "corpus").exists())

    def test_d677_properties_are_read_from_the_bytes(self) -> None:
        corpus = ROOT / "bench/corpus"
        self.assertTrue(make_corpus.has_exif_thumbnail(corpus / "jpeg/jpeg_08_exif_thumb_900x700.jpg"))
        self.assertFalse(make_corpus.has_exif_thumbnail(corpus / "jpeg/jpeg_01_baseline_640x480.jpg"))
        self.assertTrue(make_corpus.png_interlaced(corpus / "png/png_08_interlaced_700x500.png"))
        self.assertFalse(make_corpus.png_interlaced(corpus / "png/png_02_rgb_800x600.png"))
        self.assertIsNone(make_corpus.missing_tool_error({"exiftool": "/x", "convert": "/y"}))


class GateSkipsTest(TempDirTest):
    """D-560: a gate skip passes only when it is allowed, and is named."""

    def gate(self, script: str, **env: str) -> subprocess.CompletedProcess:
        clean = {k: v for k, v in os.environ.items() if not k.startswith(("LAZARE_GATE", "LAZARE_REQUIRE", "GITHUB_"))}
        clean.update(env)
        return subprocess.run(
            [BASH, "-c", f"set -euo pipefail; source scripts/gate_skips.sh; {script}"],
            cwd=ROOT,
            env=clean,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_d560_default_allows_and_names_every_skip(self) -> None:
        result = self.gate("skip golden 'no images'; skip fuzz-smoke 'no nightly'; gate_summary")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("SKIPPED golden (no images)", result.stdout)
        self.assertIn("GATE GREEN WITH 2 ALLOWED SKIP(S): golden fuzz-smoke", result.stdout)

    def test_d560_nothing_skipped_is_plain_green(self) -> None:
        result = self.gate("gate_summary")
        self.assertEqual(result.stdout.strip(), "GATE GREEN")

    def test_d560_a_skip_outside_the_list_fails(self) -> None:
        result = self.gate(
            "skip golden 'no images'; skip part-o-synth 'no Pillow'; gate_summary",
            LAZARE_GATE_ALLOW_SKIPS="bench-images,golden",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("FAIL: part-o-synth skipped", result.stdout)
        self.assertNotIn("GATE GREEN", result.stdout)

    def test_d560_require_images_and_strict(self) -> None:
        result = self.gate("skip bench-images 'not root'", LAZARE_REQUIRE_IMAGES="1")
        self.assertEqual(result.returncode, 1)
        result = self.gate("skip_allowed fuzz-smoke", LAZARE_REQUIRE_IMAGES="1")
        self.assertEqual(result.returncode, 0)
        result = self.gate("skip fuzz-smoke 'no nightly'", LAZARE_GATE_STRICT="1")
        self.assertEqual(result.returncode, 1)

    def test_d560_repro_ids_and_skip_log(self) -> None:
        log = self.root / "skips.txt"
        log.write_text("R7 no NTFS image\nX17 no qemu-img\n")
        result = self.gate(
            f"allowed_repro_ids; skip_allowed 'repro:*' && echo ALL; record_repro_skips '{log}'; gate_summary",
            LAZARE_GATE_ALLOW_SKIPS="golden repro:R7 repro:X17",
            GITHUB_ACTIONS="true",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(lines[:2], ["R7", "X17"])
        self.assertNotIn("ALL", lines)
        self.assertIn("::warning title=review scenario skipped::R7: no NTFS image", lines)
        self.assertEqual(lines[-1], "GATE GREEN WITH 2 ALLOWED SKIP(S): repro:R7 repro:X17")

    def test_d560_ci_allow_list_names_only_known_keys(self) -> None:
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        match = re.search(r'LAZARE_GATE_ALLOW_SKIPS:\s*"([^"]*)"', ci)
        self.assertIsNotNone(match, "ci.yml sets LAZARE_GATE_ALLOW_SKIPS for the release gate")
        gate = (ROOT / "scripts/gate.sh").read_text()
        for key in match.group(1).split():
            with self.subTest(key=key):
                if key.startswith("repro:"):
                    self.assertIn(f'"{key[6:]}"', (ROOT / "scripts/review_repro.py").read_text())
                else:
                    self.assertRegex(gate, rf"skip {re.escape(key)}\b")

    def test_d670_ci_builds_and_requires_the_bench_images(self) -> None:
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        gate_job = ci[ci.index("  release-gate:"):ci.index("  musl-smoke:")]
        allowed = re.search(r'LAZARE_GATE_ALLOW_SKIPS:\s*"([^"]*)"', gate_job).group(1).split()
        self.assertEqual(allowed, ["perf-o-images"])
        self.assertRegex(gate_job, r'LAZARE_REQUIRE_IMAGES:\s*"1"')
        self.assertIn("sudo python3 bench/make_images.py", gate_job)
        self.assertIn("qemu-utils", gate_job)
        self.assertLess(gate_job.index("bench/make_images.py"), gate_job.index("bash scripts/gate.sh --ci"))

    def test_d670_image_tool_check_lists_what_make_images_runs(self) -> None:
        skips = (ROOT / "scripts/gate_skips.sh").read_text()
        line = re.search(r"for tool in ([^;]+); do", skips[skips.index("bench_image_tools_present()"):]).group(1)
        listed = set(line.split())
        needed = {t for tools in make_images.TOOLS.values() for t in tools} - {"sync"}
        self.assertEqual(needed - listed, set())

    def test_d560_gate_script_parses(self) -> None:
        for script in ("scripts/gate.sh", "scripts/gate_skips.sh", "scripts/fuzz.sh", "scripts/check-msrv.sh"):
            with self.subTest(script=script):
                result = subprocess.run([BASH, "-n", script], cwd=ROOT, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)


class MkntfsTestsTest(unittest.TestCase):
    """D-680: the mkntfs tests run on every push, not in the nightly."""

    def test_d680_mkntfs_tests_run_in_the_push_jobs(self) -> None:
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        test_job = ci[ci.index("  test:"):ci.index("  msrv:")]
        self.assertIn("LAZARE_REQUIRE_MKNTFS: ${{ matrix.os == 'ubuntu-latest' && '1' || '0' }}", test_job)
        self.assertIn("cargo test --all-features --locked", test_job)
        self.assertNotIn("--ignored", test_job)
        # With the variable set, build.rs enables the cfg that un-ignores
        # them; a plain #[ignore] would hide them from every push.
        self.assertIn("lazare_has_mkntfs", (ROOT / "build.rs").read_text())
        metadata = (ROOT / "tests/metadata.rs").read_text()
        gated = re.findall(r"#\[cfg_attr\(\s*not\(lazare_has_mkntfs\),\s*ignore", metadata)
        self.assertGreaterEqual(len(gated), 7)
        self.assertNotRegex(metadata, r'#\[ignore = "[^"]*mkntfs')


class ReleaseBuildTest(unittest.TestCase):
    """D-821: a published binary is compiled whole in the run that attests it."""

    def test_d821_release_jobs_restore_no_cache(self) -> None:
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        steps = re.split(r"^      - ", workflow, flags=re.M)
        setups = [step for step in steps if "./.github/actions/setup-rust" in step]
        self.assertGreaterEqual(len(setups), 2)
        for step in setups:
            self.assertRegex(step, r'\n          cache: "false"\n')
        self.assertNotRegex(workflow, r"uses:\s*(actions/cache|Swatinem/rust-cache)\b")
        action = (ROOT / ".github/actions/setup-rust/action.yml").read_text()
        self.assertRegex(action, r"- if: inputs\.cache != 'false'\n      uses: Swatinem/rust-cache@")


class StaticBuildTest(unittest.TestCase):
    """D-818, D-820 and D-823: the memory of the static Linux builds."""

    def test_d820_d823_every_static_target_gets_the_checked_settings(self) -> None:
        release = (ROOT / ".github/workflows/release.yml").read_text()
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        config = (ROOT / ".cargo/config.toml").read_text()
        env = dict(re.findall(r'^(CFLAGS_\w+) = "([^"]+)"$', config, flags=re.M))
        targets = re.findall(r"- target: (\S+-linux-musl)\n", release)
        self.assertEqual(len(targets), 2)
        for target in targets:
            with self.subTest(target=target):
                flags = env["CFLAGS_" + target.replace("-", "_")]
                settings = dict(re.findall(r"-DMI_DEFAULT_(\w+)=(\d+)", flags))
                self.assertEqual(set(settings), {"ARENA_MAX_OBJECT_SIZE", "REMAP_THRESHOLD"})
                for name, kib in settings.items():
                    expected = f"option '{name.lower()}': {kib} KiB"
                    self.assertIn(expected, release)
                    self.assertIn(expected, ci)

    def test_d818_ci_and_release_measure_a_long_file(self) -> None:
        for name in ("ci", "release"):
            with self.subTest(workflow=name):
                workflow = (ROOT / f".github/workflows/{name}.yml").read_text()
                self.assertIn("python3 scripts/long_file_memory.py", workflow)


class DocsMatchCodeTest(unittest.TestCase):
    """D-682: the user documents name what the schema and the parser allow."""

    def test_d682_reports_names_every_join_method(self) -> None:
        schema = json.loads((ROOT / "docs/report.schema.json").read_text())
        methods = schema["$defs"]["join_evidence"]["properties"]["method"]["enum"]
        reports = (ROOT / "docs/REPORTS.md").read_text()
        self.assertGreaterEqual(len(methods), 8)
        for method in methods:
            with self.subTest(method=method):
                self.assertIn(f"`{method}`", reports)


class FuzzTargetsTest(unittest.TestCase):
    """D-572: the local fuzz run and CI cover every fuzz target."""

    def test_d572_fuzz_list_matches_cargo_toml_and_ci(self) -> None:
        manifest = (ROOT / "fuzz/Cargo.toml").read_text()
        bins = re.findall(r'\[\[bin\]\]\s*\nname\s*=\s*"([^"]+)"', manifest)
        self.assertTrue(bins)
        listed = subprocess.run(
            [BASH, "scripts/fuzz.sh", "--list"], cwd=ROOT, capture_output=True, text=True, check=True
        ).stdout.split()
        self.assertEqual(listed, bins)
        workflow = (ROOT / ".github/workflows/fuzz.yml").read_text()
        matrix = re.search(r"target:\s*\n\s*\[([^\]]*)\]", workflow)
        self.assertIsNotNone(matrix)
        self.assertEqual(sorted(t.strip() for t in matrix.group(1).split(",")), sorted(bins))


class ShellDiagnosticsTest(TempDirTest):
    """D-565 and D-300: shell checks say why they stop."""

    def msrv_tree(self, cargo_toml: str) -> Path:
        (self.root / "scripts").mkdir()
        shutil.copy(ROOT / "scripts/check-msrv.sh", self.root / "scripts/check-msrv.sh")
        (self.root / "Cargo.toml").write_text(cargo_toml)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        write_stub(bin_dir / "rustup", "exit 0")  # lists no toolchain
        return bin_dir

    def run_msrv(self, bin_dir: Path, **env: str) -> subprocess.CompletedProcess:
        merged = {k: v for k, v in os.environ.items() if k != "LAZARE_SKIP_MSRV"}
        merged["PATH"] = f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}"
        merged.update(env)
        return subprocess.run(
            [BASH, str(self.root / "scripts/check-msrv.sh")], env=merged, capture_output=True, text=True
        )

    def test_d565_missing_rust_version_is_named(self) -> None:
        bin_dir = self.msrv_tree('[package]\nname = "x"\n')
        result = self.run_msrv(bin_dir)
        self.assertEqual(result.returncode, 1)
        self.assertIn("rust-version not found in Cargo.toml", result.stderr)

    def test_d300_missing_msrv_toolchain_fails(self) -> None:
        bin_dir = self.msrv_tree('[package]\nname = "x"\nrust-version = "1.0.0"\n')
        result = self.run_msrv(bin_dir)
        self.assertEqual(result.returncode, 1)
        self.assertIn("toolchain is not installed", result.stderr)
        result = self.run_msrv(bin_dir, LAZARE_SKIP_MSRV="1")
        self.assertEqual(result.returncode, 0)
        self.assertIn("SKIPPED MSRV 1.0.0", result.stdout)

    def test_d300_fetch_cfreds_needs_a_sha1_tool(self) -> None:
        empty = self.root / "empty-path"
        empty.mkdir()
        result = subprocess.run(
            [BASH, str(ROOT / "scripts/fetch_cfreds.sh"), str(self.root / "dest")],
            env={"PATH": str(empty), "HOME": str(self.root)},
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("sha1sum or shasum is required", result.stderr)
        self.assertFalse((self.root / "dest").exists(), "nothing is downloaded")


if __name__ == "__main__":
    unittest.main()
