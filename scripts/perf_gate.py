#!/usr/bin/env python3
"""G8 performance gate (minimal Phase 0 scaffold).

Runs small perf scenarios and checks absolute thresholds from
bench/perf/thresholds.toml. Known-red scenarios can be marked xfail in the
thresholds file.
"""
from __future__ import annotations
import argparse, json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path

from child_wait import wait4_deadline

# D-236: the thresholds file is the gate; without tomllib (Python < 3.11)
# every absolute limit would be skipped, so the gate refuses to run instead.
try:
    import tomllib
except ImportError:
    tomllib = None


# D-675: one scan that runs past this is killed and fails its scenario, so a
# hang fails the gate instead of hanging it.
RUN_TIMEOUT_SECONDS = 300.0


def run(cmd, cwd=None, timeout=None):
    """Run `cmd`; return (seconds, exit code, stderr, peak RSS MiB or None).

    D-567: the peak RSS comes from wait4 (KiB on Linux, bytes on macOS) so
    `max_rss_mib` can be checked; it is None where wait4 does not exist.
    D-675: the child is killed after `timeout` seconds (default
    RUN_TIMEOUT_SECONDS); the exit code is then None and stderr says so.
    """
    limit = RUN_TIMEOUT_SECONDS if timeout is None else timeout
    t0 = time.monotonic()
    timed_out = False
    with tempfile.TemporaryFile() as err:
        p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=err, cwd=cwd)
        peak = None
        if hasattr(os, 'wait4'):
            status, usage, timed_out = wait4_deadline(p.pid, limit)
            p.returncode = os.waitstatus_to_exitcode(status)
            scale = 1024 * 1024 if sys.platform == 'darwin' else 1024
            peak = usage.ru_maxrss / scale
        else:
            try:
                p.wait(timeout=limit)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
                timed_out = True
        err.seek(0)
        stderr = err.read().decode(errors='replace')
    if timed_out:
        return time.monotonic() - t0, None, f'killed after {limit:.0f} s (timeout)\n' + stderr, peak
    return time.monotonic() - t0, p.returncode, stderr, peak


def scenario_s9_4m(lazare, work):
    img = work / 'flood4m.img'
    data = bytearray(4 * 1024 * 1024)
    hdr = b'\xff\xd8\xff\xe0\x00\x00'
    for off in range(0, len(data) - len(hdr), 512):
        data[off:off + len(hdr)] = hdr
    img.write_bytes(data)
    return repeat(lazare, img, work, 's9', ['--types', 'jpeg'])


def scenario_rand64m(lazare, work):
    img = work / 'rand64.img'
    img.write_bytes(os.urandom(64 * 1024 * 1024))
    return repeat(lazare, img, work, 'rand', [])


def repeat(lazare, img, work, tag, extra):
    """Scan `img` three times: (median seconds, peak RSS MiB, error)."""
    times = []
    peaks = []
    for i in range(3):
        out = work / f'out-{tag}-{i}'
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir()
        t, rc, err, peak = run([str(lazare), 'scan', str(img), '-o', str(out), '--mode', 'raw', '--no-fs', '--quiet', *extra])
        if rc != 0:
            return None, None, f'exit {rc}: {err[:200]}'
        times.append(t)
        if peak is not None:
            peaks.append(peak)
    return statistics.median(times), (max(peaks) if peaks else None), None


SCENARIOS = {
    's9_4m': scenario_s9_4m,
    'rand64m': scenario_rand64m,
}

# D-567: the keys a scenario table may hold. A scenario or key the gate does
# not evaluate is an error, so a threshold cannot sit in the file unchecked.
SCENARIO_KEYS = {'max_seconds', 'max_rss_mib', 'max_regression_ratio', 'xfail'}

# D-672: the limits each implemented scenario must carry. Deleting a table or
# one of these keys used to drop its check while the gate stayed green.
REQUIRED_KEYS = {
    's9_4m': {'max_seconds', 'max_rss_mib'},
    'rand64m': {'max_regression_ratio'},
}


def _positive_number(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and value > 0


def threshold_errors(cfg: dict) -> list[str]:
    errors = [f'unknown top-level key {key!r}' for key in cfg if key != 'scenarios']
    scenarios = cfg.get('scenarios', {})
    if not isinstance(scenarios, dict):
        return errors + ['[scenarios] is not a table']
    for name, scfg in scenarios.items():
        if name not in SCENARIOS:
            errors.append(f'scenario {name!r} has no implementation in perf_gate.py')
            continue
        if not isinstance(scfg, dict):
            errors.append(f'scenarios.{name} is not a table')
            continue
        for key in sorted(set(scfg) - SCENARIO_KEYS):
            errors.append(f'scenarios.{name}.{key} is not evaluated')
        for key in sorted(set(scfg) & SCENARIO_KEYS):
            value = scfg[key]
            if key == 'xfail':
                if not isinstance(value, bool):
                    errors.append(f'scenarios.{name}.xfail must be true or false')
            elif not _positive_number(value):
                errors.append(f'scenarios.{name}.{key} must be a positive number')
    for name in SCENARIOS:
        scfg = scenarios.get(name)
        if not isinstance(scfg, dict):
            if scfg is None:
                errors.append(f'scenario {name!r} has no [scenarios.{name}] table')
            continue
        for key in sorted(REQUIRED_KEYS.get(name, set()) - set(scfg)):
            errors.append(f'scenarios.{name}.{key} is missing')
    return errors


def baseline_errors(cfg: dict, baseline: dict) -> list[str]:
    """D-672: a relative limit needs its committed baseline median."""
    errors = []
    for name, scfg in cfg.get('scenarios', {}).items():
        if isinstance(scfg, dict) and 'max_regression_ratio' in scfg:
            median = baseline.get(name, {}).get('median_seconds')
            if not _positive_number(median):
                errors.append(f'scenario {name!r} has max_regression_ratio but no baseline median_seconds')
    return errors


def load_baseline(path: Path) -> dict:
    # D-300: a missing baseline is an error, not an empty one that turns the
    # relative checks off.
    data = json.loads(path.read_text())
    return data.get('scenarios', {})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--lazare', type=Path, default=Path('target/release/lazare'))
    ap.add_argument('--thresholds', type=Path, default=Path('bench/perf/thresholds.toml'))
    ap.add_argument('--baseline', type=Path, default=Path('bench/perf/baseline-0.0.2.json'))
    ap.add_argument('--workdir', type=Path, default=None)
    ap.add_argument('--strict', action='store_true',
                    help='fail when a scenario exceeds its committed relative baseline ratio')
    args = ap.parse_args()
    lazare = args.lazare.resolve()
    # D-300: a missing binary, thresholds file or baseline stops the gate
    # (exit 2) instead of printing PERF GREEN with checks left out.
    if not lazare.is_file():
        print(f'ERROR perf: lazare binary not found: {lazare}')
        return 2
    for label, path in (('thresholds file', args.thresholds), ('baseline', args.baseline)):
        if not path.is_file():
            print(f'ERROR perf: {label} not found: {path}')
            return 2
    if tomllib is None:
        print('ERROR perf: reading the thresholds file needs Python 3.11 or newer (tomllib)')
        return 2
    cfg = tomllib.loads(args.thresholds.read_text())
    errors = threshold_errors(cfg)
    if errors:
        for error in errors:
            print(f'ERROR perf: {args.thresholds}: {error}')
        return 2
    scenarios_cfg = cfg.get('scenarios', {})
    baseline = load_baseline(args.baseline)
    errors = baseline_errors(cfg, baseline)
    if errors:
        for error in errors:
            print(f'ERROR perf: {args.baseline}: {error}')
        return 2

    temp = None
    if args.workdir:
        work = args.workdir.resolve(); work.mkdir(parents=True, exist_ok=True)
    else:
        temp = tempfile.TemporaryDirectory(prefix='lazare-perf-'); work = Path(temp.name)

    failures = 0
    for name, fn in SCENARIOS.items():
        scfg = scenarios_cfg.get(name, {})
        xfail = bool(scfg.get('xfail', False))
        median, peak, err = fn(lazare, work)
        if err:
            print(f'FAIL perf {name}: {err}')
            if not xfail: failures += 1
            continue
        max_s = scfg.get('max_seconds')
        ok = True
        if max_s is not None and median > float(max_s):
            ok = False
        status = 'PASS' if ok else ('XFAIL' if xfail else 'FAIL')
        print(f'{status} perf {name}: median {median:.3f}s' + (f' (max {max_s}s)' if max_s else ''))
        max_rss = scfg.get('max_rss_mib')
        if max_rss is not None:
            if peak is None:
                print(f'NOTE perf {name}: peak RSS not measured on this platform (max {max_rss} MiB)')
            else:
                rss_ok = peak <= float(max_rss)
                rss_status = 'PASS' if rss_ok else ('XFAIL' if xfail else 'FAIL')
                print(f'{rss_status} perf {name}: peak RSS {peak:.1f} MiB (max {max_rss} MiB)')
                if not rss_ok:
                    ok = False

        base = baseline.get(name, {})
        base_median = base.get('median_seconds')
        max_ratio = scfg.get('max_regression_ratio', 1.10)
        if base_median:
            ratio = median / float(base_median)
            relative_ok = ratio <= float(max_ratio)
            print(
                f'{"PASS" if relative_ok else "REGRESSION"} perf {name}: '
                f'{ratio:.3f}x committed baseline {float(base_median):.3f}s '
                f'(max {float(max_ratio):.2f}x)'
            )
            if not relative_ok and args.strict and not xfail:
                failures += 1
        if not ok and not xfail:
            failures += 1
    if temp: temp.cleanup()
    if failures:
        print(f'PERF FAIL ({failures})')
        return 1
    print('PERF GREEN')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
