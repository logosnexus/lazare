#!/usr/bin/env python3
"""G9 documentation renderer/checker.

The generated blocks are delimited by markers.  The scan flag table lives in
docs/USAGE.md and is derived only from `lazare scan --help`; the test
count/breakdown lives in CONTRIBUTING.md and is derived from
`cargo test --all-features --locked -- --list`, so stale documentation fails
the check.

Usage:
    python3 bench/render_docs.py --check [--lazare PATH]
    python3 bench/render_docs.py --write [--lazare PATH]
"""
from __future__ import annotations

import argparse
import os
import re
import subprocess
from pathlib import Path

START = "<!-- BEGIN GENERATED SCAN FLAG TABLE -->"
END = "<!-- END GENERATED SCAN FLAG TABLE -->"
TEST_START = "<!-- BEGIN GENERATED TEST COUNT -->"
TEST_END = "<!-- END GENERATED TEST COUNT -->"
ROOT = Path(__file__).resolve().parent.parent

# clap prints a counted flag (`-v`, `-vv`) as `-v, --verbose...`.
OPTION_RE = re.compile(r"^\s{2,6}(?:-(\w),\s+)?(--[\w-]+)(?:\s+<([^>]+)>)?(?:\.\.\.)?\s*$")
DEFAULT_RE = re.compile(r"\[default:\s*([^\]]+)\]")
ALIAS_RE = re.compile(r"\[alias:\s*([^\]]+)\]")
# D-679: an option whose default is computed (no clap default) states it in
# its help as "(...; default: TEXT)"; without this the table showed `off`.
PROSE_DEFAULT_RE = re.compile(r"\((?:[^()]*;\s*)?default:\s*([^()]+)\)")
ANSI_RE = re.compile(r"\x1B\[[0-9;]*[A-Za-z]")


def parse_scan_help(text: str) -> list[dict[str, str]]:
    """Return ordered option records from clap's long-help output."""
    records: list[dict[str, str]] = []
    current: dict[str, str] | None = None
    collecting_description = False

    for raw in text.splitlines():
        match = OPTION_RE.match(raw)
        if match:
            short, long, value = match.groups()
            current = {
                "short": short or "",
                "long": long,
                "value": value or "",
                "description": "",
                "default": "",
                "alias": "",
            }
            records.append(current)
            collecting_description = True
            continue
        if current is None:
            continue

        stripped = raw.strip()
        if not stripped:
            collecting_description = False
            continue

        default = DEFAULT_RE.search(stripped)
        alias = ALIAS_RE.search(stripped)
        if default or alias:
            if default:
                current["default"] = default.group(1).strip()
            if alias:
                current["alias"] = alias.group(1).strip()
            # D-571: clap puts a short help and its marker on one line
            # ("Volumes to scan ... [default: all]"); keep the text before it.
            first = min(m.start() for m in (default, alias) if m)
            text = stripped[:first].strip()
            if collecting_description and text and not current["description"]:
                current["description"] = text
            collecting_description = False
            continue
        if stripped.startswith("[possible values:") or stripped.startswith("- "):
            collecting_description = False
            continue
        if stripped.startswith("Possible values:"):
            collecting_description = False
            continue
        if collecting_description and not stripped.startswith("["):
            current["description"] = stripped
            if "on by default" in stripped:
                current["default"] = "on"
            implied = re.search(r"'([^']+)'\s+\(default\)", stripped)
            if implied:
                current["default"] = implied.group(1)
            prose = PROSE_DEFAULT_RE.search(stripped)
            if prose and not current["default"]:
                current["default"] = prose.group(1).strip()
            collecting_description = False

    return records


def render_table(records: list[dict[str, str]]) -> str:
    lines = [
        "| Option | Default | Meaning |",
        "|---|---|---|",
    ]
    for option in records:
        if option["long"] in {"--help"}:
            continue
        name = option["long"]
        if option["value"]:
            name += f" <{option['value']}>"
        meaning = option["description"]
        if option["alias"]:
            meaning += f" (alias: `{option['alias']}`)"
        default = option["default"] or (
            "required" if option["long"] == "--output" else "off"
        )
        lines.append(
            f"| `{name}` | `{default}` | {meaning} |"
        )
    return "\n".join(lines)


# Sources that a rebuilt binary would reflect (D-571).
SOURCE_GLOBS = ("src/**/*.rs", "build.rs")


def default_binary() -> Path:
    """The release binary of the current target directory."""
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")
    return target / "release" / "lazare"


def stale_against_sources(lazare: Path) -> Path | None:
    """The newest source file when it is newer than `lazare`, else None."""
    built = lazare.stat().st_mtime
    newest = None
    for pattern in SOURCE_GLOBS:
        for path in ROOT.glob(pattern):
            if path.stat().st_mtime > built and (newest is None or path.stat().st_mtime > newest.stat().st_mtime):
                newest = path
    return newest


def generated_block(lazare: Path, allow_stale: bool = False) -> str:
    if not lazare.is_file():
        raise SystemExit(f"lazare binary not found: {lazare}")
    # D-571: a binary older than the sources prints an old --help, so --check
    # would report a mismatch that is not in the docs and --write would write
    # an old table. Refuse it unless --allow-stale.
    newer = None if allow_stale else stale_against_sources(lazare)
    if newer is not None:
        raise SystemExit(
            f"G9 FAIL: {lazare} is older than {newer.relative_to(ROOT)}; rebuild it "
            "(cargo build --release --locked) or pass --lazare with a current binary"
        )
    text = subprocess.run(
        [str(lazare), "scan", "--help"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    records = parse_scan_help(text)
    if not records:
        raise SystemExit("no scan options parsed from --help")
    return "\n".join([START, render_table(records), END])


RUNNING_RE = re.compile(r"^\s*Running (?:unittests )?(\S+)")
COUNT_RE = re.compile(r"^(\d+) tests?, \d+ benchmarks?$")


def parse_test_list(text: str) -> tuple[int, list[tuple[str, int]]]:
    """Count registered tests per binary from `cargo test -- --list` output."""
    counts: dict[str, int] = {}
    current = ""
    for line in text.splitlines():
        raw = ANSI_RE.sub("", line)
        running = RUNNING_RE.match(raw)
        if running:
            path = running.group(1)
            current = "unit" if path == "src/lib.rs" else Path(path).stem
            continue
        count = COUNT_RE.match(raw.strip())
        if count and current and current != "main" and int(count.group(1)):
            counts[current] = counts[current] + int(count.group(1)) if current in counts else int(count.group(1))
            current = ""
    total = sum(counts.values())
    if total == 0:
        raise SystemExit("no tests parsed from cargo test --list")
    groups = [("unit", counts.pop("unit"))] if "unit" in counts else []
    groups.extend(sorted(counts.items()))
    return total, groups


def generated_test_block() -> tuple[str, int]:
    # CI exports CARGO_TERM_COLOR=always; cargo's "Running ..." lines then
    # contain ANSI colour codes and the test-list parser cannot see them.
    env = dict(os.environ)
    env["CARGO_TERM_COLOR"] = "never"
    result = subprocess.run(
        ["cargo", "test", "--all-features", "--locked", "--", "--list"],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        stderr=subprocess.STDOUT,
        env=env,
    )
    total, groups = parse_test_list(result.stdout)
    breakdown = " + ".join(
        f"{count} {name if name == 'unit' else f'`{name}`'}" for name, count in groups
    )
    block = "\n".join(
        [TEST_START, f"The current suite has {total} tests ({breakdown}).", TEST_END]
    )
    return block, total


def replace_block(text: str, start_marker: str, end_marker: str, block: str) -> str:
    start = text.find(start_marker)
    end = text.find(end_marker)
    if start < 0 or end < 0 or end <= start:
        raise SystemExit(f"generated markers missing: {start_marker}")
    return text[:start] + block + text[end + len(end_marker):]


def report_diff(what: str, actual: str, expected: str) -> None:
    print(f"G9 FAIL: {what} does not match generated output")
    a_lines = actual.splitlines()
    e_lines = expected.splitlines()
    for index in range(max(len(a_lines), len(e_lines))):
        actual_line = a_lines[index] if index < len(a_lines) else "<missing>"
        expected_line = e_lines[index] if index < len(e_lines) else "<missing>"
        if actual_line != expected_line:
            print(
                f"G9 DIFF {what} line {index + 1}: "
                f"doc={actual_line!r} expected={expected_line!r}"
            )
            break


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="fail if a generated block is stale")
    parser.add_argument("--write", action="store_true", help="rewrite the generated blocks")
    parser.add_argument(
        "--lazare", type=Path, default=None,
        help="binary whose --help is rendered (default: the release binary of $CARGO_TARGET_DIR or target/)",
    )
    parser.add_argument(
        "--allow-stale", action="store_true",
        help="use the binary even when a source file is newer than it",
    )
    parser.add_argument(
        "--flags-doc", type=Path, default=Path("docs/USAGE.md"),
        help="file holding the generated scan flag table",
    )
    parser.add_argument(
        "--tests-doc", type=Path, default=Path("CONTRIBUTING.md"),
        help="file holding the generated test count",
    )
    args = parser.parse_args()
    if args.check == args.write:
        parser.error("choose exactly one of --check or --write")

    lazare = (args.lazare or default_binary()).resolve()
    args.lazare = lazare
    flags = generated_block(lazare, args.allow_stale)
    tests, total = generated_test_block()
    flags_doc = args.flags_doc.resolve()
    tests_doc = args.tests_doc.resolve()

    if args.write:
        flags_doc.write_text(replace_block(flags_doc.read_text(), START, END, flags))
        tests_doc.write_text(replace_block(tests_doc.read_text(), TEST_START, TEST_END, tests))
        print(
            f"G9 WROTE generated flag table in {flags_doc} "
            f"and test count in {tests_doc}"
        )
        return 0

    flags_text = flags_doc.read_text()
    if flags_text.find(START) < 0 or flags_text.find(END) < 0:
        raise SystemExit(f"generated markers missing in {flags_doc}: {START}")
    actual_flags = flags_text[flags_text.find(START):flags_text.find(END) + len(END)]
    if actual_flags != flags:
        report_diff(f"{args.flags_doc} flag table", actual_flags, flags)
        return 1
    tests_text = tests_doc.read_text()
    if tests_text.find(TEST_START) < 0 or tests_text.find(TEST_END) < 0:
        raise SystemExit(f"generated markers missing in {tests_doc}: {TEST_START}")
    actual_tests = tests_text[tests_text.find(TEST_START):tests_text.find(TEST_END) + len(TEST_END)]
    if actual_tests != tests:
        report_diff(f"{args.tests_doc} test count", actual_tests, tests)
        return 1
    options = len(parse_scan_help(subprocess.run(
        [str(args.lazare.resolve()), "scan", "--help"],
        check=True, capture_output=True, text=True,
    ).stdout))
    print(f"G9 GREEN: {options} scan options and {total} tests match docs")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
