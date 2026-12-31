# Contributing to Lazare

## Development environment

- Rust **1.88+** (MSRV, see `Cargo.toml` `rust-version`); edition 2021.
- Python 3.11 or newer for the `bench/` and `scripts/` scripts (the
  performance gates read their thresholds with `tomllib`).
- (Optional) `foremost`, `scalpel`, `photorec` for competitor benchmarks.

```bash
cargo build --release --locked
cargo test --all-features --locked
```

`--all-features` turns on the `test-hooks` feature, which the panic
containment and write-failure tests need. Plain `cargo test` skips those
tests and lists `panic_containment_needs_test_hooks` as ignored (D-144).
Release and distributed builds never enable it (D-143).

## Workflow for a change

1. **Identify the issue or decision ID** (D-xxx, or the next free one in
   `docs/DECISIONS.md`) the change belongs to.
2. **Write the red test first** (correct behavior not yet present), make the
   minimal fix, and get the test green. Name test files and tests after the
   behaviour they check and cite the ID in the doc-comment (D-147).
3. **Run the quality gate** — every command must be green:

   ```bash
   cargo fmt --all -- --check
   cargo clippy --all-targets --all-features --locked -- -D warnings
   cargo test --all-features --locked
   cargo doc --no-deps --locked
   bash scripts/gate.sh          # full: fmt/clippy/test/doc/repro/bench --smoke
   ```

4. **Update documentation:** `CHANGELOG.md` (the *Changed*/*Behavior changes*
   section for behavior changes), `docs/DECISIONS.md` (every consequential
   decision), `docs/PROGRESS.md`.
5. **Commit:** in English, using Conventional Commits, with the ID, e.g.
   `fix(pdf): follow incremental updates past the read window [A-01]`.
   One commit = one logical change + tests + PROGRESS update; do **not** mix
   refactoring with behavior changes.

## Hard rules

- **No `unsafe`.** The crate root forbids `unsafe_code` (`#![forbid(unsafe_code)]`).
  The one exception is `crates/winio` (D-136): three `unsafe` blocks, the
  Windows `DeviceIoControl` calls that size a disk or volume and allow
  extended volume reads, and `GetFinalPathNameByHandleW`, each with its safety
  argument beside it. It is compiled only on Windows and holds no parser.
- **Internal IDs stay out of user-facing text.** Decision and finding
  numbers (`D-…`, `H-…` and the like) may appear in code comments and in the
  developer documents (this file, `docs/ARCHITECTURE.md`,
  `docs/PERFORMANCE.md`, `docs/VALIDATION.md`, `docs/BENCHMARK_PROTOCOL.md`,
  `docs/STYLE.md` and the records `DECISIONS.md`, `PROGRESS.md`, `REVIEW_RESPONSE.md`), never
  in program output, reports or the user documents. `tests/no_internal_codes.rs`
  lists both sets and fails on a new document that is in neither.
- **No panic/`unwrap`/`expect`/unchecked indexing on image data.** The
  `src/fs/*` and `src/signatures/*` modules enable
  `#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]`;
  test modules use `#[allow]` with an explanation.
- **Source image is read-only.** Never open the image file for writing; all
  writes go to the output directory.
- **Image-derived allocations must be bounded** (`--max-memory`,
  `--max-size`, `--max-truncated-size`, number of chunks/extents checked before
  allocation).
- **Backward compatibility:** do not rename/retype/change the meaning of
  published JSON/CSV fields; only add new ones. Changing the shape ⇒ add a
  schema version and keep the old `--report-schema`.
- **Documented figures must be reproducible from `results.json`** or cite
  their source; do not fabricate scientific citations — open the DOI/publisher
  page before including one.

## Testing

<!-- BEGIN GENERATED TEST COUNT -->
The current suite has 1373 tests (631 unit + 10 `archives_media` + 2 `backup_boot` + 35 `cli_contract` + 16 `custom_signatures` + 11 `cut_zips` + 7 `e01_exact_reads` + 7 `e01_hostile` + 15 `e01_segments` + 22 `evidence_formats` + 26 `exfat` + 26 `ext4` + 16 `fat_legacy` + 21 `fragment_kinds` + 18 `fragment_recovery` + 15 `free_stream` + 18 `fs_detect` + 10 `html_report` + 6 `image_reassembly` + 17 `imaging` + 11 `imaging_e01` + 11 `imaging_resume` + 2 `jpeg_frame_budget` + 1 `jpeg_unsupported_validation` + 1 `limit_defaults` + 8 `memory_budget` + 95 `metadata` + 11 `metadata_history` + 7 `nested_files` + 8 `no_internal_codes` + 9 `office_sqlite` + 2 `orphans` + 4 `panic_containment` + 2 `pdf_interleaved_footers` + 3 `pdf_joins` + 19 `pdf_structure_validation` + 3 `pdf_window_independence` + 8 `png_chain` + 3 `png_crc_validity` + 4 `png_decode_budget` + 2 `png_validator_budget` + 7 `properties` + 2 `read_amplification` + 1 `read_amplification_small` + 5 `region_coverage` + 5 `regress_container_limits` + 15 `regress_e01_safety` + 6 `regress_pdf_linear` + 13 `regress_repair_images` + 1 `regress_report_regions` + 5 `regress_tail_padding` + 1 `regress_task_plan` + 7 `regress_verdict_window` + 10 `regress_vmdk_safety` + 1 `repair_budget` + 7 `repair_validation` + 2 `report_rows` + 7 `scan_integration` + 11 `session` + 1 `sigint_escape` + 2 `time_budget_cli` + 38 `ui_output` + 1 `validity_model` + 13 `verify_and_docs` + 5 `volume_parse_errors` + 13 `work_budgets` + 21 `write_durability` + 30 `xfs`).
<!-- END GENERATED TEST COUNT -->

- Unit (`#[cfg(test)]` inside modules), integration (`tests/*.rs`), CLI
  contract (`tests/cli_contract.rs` — exit codes, schema), evidence formats
  (`tests/evidence_formats.rs` — split raw, E01, VHD, VMDK, stdin), FS detection
  (`tests/fs_detect.rs`), property (`tests/properties.rs`).
- Self-generated image fixtures in `tests/common/mod.rs`; do not commit large
  disk images.
- Reproduce independent review scenarios: `scripts/review_repro.py` (R1–R8),
  run with `--assert --xfail scripts/repro_xfail.txt`.

## Releasing

1. Set `version` in `Cargo.toml` and add a matching `## [X.Y.Z] — YYYY-MM-DD`
   section to `CHANGELOG.md` (the release job refuses to publish without it).
2. Run the local release checks:

   ```bash
   actionlint .github/workflows/*.yml
   python3 scripts/release_notes.py --check X.Y.Z
   python3 scripts/package_release.py --version X.Y.Z \
     --target x86_64-unknown-linux-musl \
     --binary target/x86_64-unknown-linux-musl/release/lazare \
     --out /tmp/lazare-package
   ```

3. Commit the version and changelog changes, then tag and push:

   ```bash
   git tag -a vX.Y.Z -m "Lazare X.Y.Z"
   git push origin vX.Y.Z
   ```

The tag triggers `.github/workflows/release.yml`, which verifies that the tag
matches `Cargo.toml`, builds the six targets, runs each binary, packages the
archives, the Debian package and the RPM (installed and run in Fedora and Rocky
Linux containers), writes `SHA256SUMS`, attests the assets and creates the
GitHub Release. The repository does not commit prebuilt binaries (D-146); the
release assets are the only binaries the project publishes. After the workflow is on the default branch, run it manually with
`publish=false` for a dry run that builds and uploads workflow artifacts
without creating a release; do this before pushing a release tag. The job
needs only `GITHUB_TOKEN`; no repository secrets are required.

Do not move or reuse a published tag. If a release fails before publishing,
fix the workflow on the branch, then create a new patch version.

## Decision documentation

Every consequential decision (behavior change, rename, dropping a feature,
change to a documented contract) must have an entry in `docs/DECISIONS.md` using the
template:

```markdown
## D-xx. Title
- **Context:** …
- **Decision:** …
- **Consequences:** …
```
