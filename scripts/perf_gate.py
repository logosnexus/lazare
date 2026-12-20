#!/usr/bin/env python3
"""G8 performance gate (minimal Phase 0 scaffold).

Runs small perf scenarios and checks absolute thresholds from
bench/perf/thresholds.toml. Known-red scenarios can be marked xfail in the
thresholds file.
"""
from __future__ import annotations
import argparse, json, os, shutil, statistics, subprocess, tempfile, time
from pathlib import Path

# D-236: the thresholds file is the gate; without tomllib (Python < 3.11)
# every absolute limit would be skipped, so the gate refuses to run instead.
try:
    import tomllib
except ImportError:
    tomllib = None


def run(cmd, cwd=None):
    t0 = time.monotonic()
    p = subprocess.run(cmd, capture_output=True, text=True, cwd=cwd)
    return time.monotonic() - t0, p.returncode, p.stderr


def scenario_s9_4m(lazare, work):
    img = work / 'flood4m.img'
    data = bytearray(4 * 1024 * 1024)
    hdr = b'\xff\xd8\xff\xe0\x00\x00'
    for off in range(0, len(data) - len(hdr), 512):
        data[off:off + len(hdr)] = hdr
    img.write_bytes(data)
    times = []
    for i in range(3):
        out = work / f'out-s9-{i}'
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir()
        t, rc, err = run([str(lazare), 'scan', str(img), '-o', str(out), '--mode', 'raw', '--no-fs', '--types', 'jpeg', '--quiet'])
        if rc != 0:
            return None, f'exit {rc}: {err[:200]}'
        times.append(t)
    return statistics.median(times), None


def scenario_rand64m(lazare, work):
    img = work / 'rand64.img'
    img.write_bytes(os.urandom(64 * 1024 * 1024))
    times = []
    for i in range(3):
        out = work / f'out-rand-{i}'
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir()
        t, rc, err = run([str(lazare), 'scan', str(img), '-o', str(out), '--mode', 'raw', '--no-fs', '--quiet'])
        if rc != 0:
            return None, f'exit {rc}: {err[:200]}'
        times.append(t)
    return statistics.median(times), None


SCENARIOS = {
    's9_4m': scenario_s9_4m,
    'rand64m': scenario_rand64m,
}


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
    scenarios_cfg = cfg.get('scenarios', {})
    baseline = load_baseline(args.baseline)

    temp = None
    if args.workdir:
        work = args.workdir.resolve(); work.mkdir(parents=True, exist_ok=True)
    else:
        temp = tempfile.TemporaryDirectory(prefix='lazare-perf-'); work = Path(temp.name)

    failures = 0
    for name, fn in SCENARIOS.items():
        scfg = scenarios_cfg.get(name, {})
        xfail = bool(scfg.get('xfail', False))
        median, err = fn(lazare, work)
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
