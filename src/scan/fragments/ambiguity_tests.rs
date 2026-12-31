//! D-152: what B-06 reports when more than one stitch of a SQLite or MP4 head
//! passes validation.

use super::*;

const RULE: Ambiguity = Ambiguity {
    method: "sqlite_page_walk",
    check: "sqlite_join_ambiguous",
    format: "SQLite",
};

fn stitch(sha256: &str) -> CarvedData {
    CarvedData {
        candidate: Candidate {
            offset: 4096,
            extent_end: 1 << 20,
            extent_id: 0,
            kind: FileType::Sqlite,
        },
        payload: PayloadSpec::Join {
            fragments: Vec::new(),
        },
        output_len: 8192,
        analysis: Analysis {
            end: 8192,
            complete: true,
            score: 100,
            width: None,
            height: None,
            notes: Vec::new(),
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        },
        sha256: sha256.to_string(),
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: None,
        recovered_rows: None,
        total_rows: None,
        validation: Validation::Decoded,
        validity: Validity::Verified,
        tail_trimmed_bytes: 0,
        validation_notes: Vec::new(),
        validated_bytes: 8192,
        validation_checks: Vec::new(),
        fragments: Vec::new(),
        checks: None,
        confidence: Some(100),
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: None,
    }
}

/// A join of `gap` clusters of which `matches` look like filler.
fn join(cut: u64, gap: u64, matches: u64) -> FragmentJoin {
    FragmentJoin {
        cut,
        tail_start: cut + gap * 512,
        footer_end: 0,
        gap_clusters: gap,
        gap_matches: matches,
        png_oracle: false,
    }
}

/// The state of a head after its stitches, in rank order, passed validation.
fn attempt(stitches: &[(FragmentJoin, &str)]) -> JoinAttemptState {
    let mut state = JoinAttemptState::new(100);
    for (join, sha256) in stitches {
        let data = stitch(sha256);
        state.note_solution(join, &data, false);
        state.alternatives += 1;
        state.checks += 1;
        state.note_success(join, data);
    }
    state
}

#[test]
fn one_stitch_is_unique_and_names_what_proved_it() {
    let state = attempt(&[(join(8192, 2, 2), "aa")]);
    let row = finish_ambiguous_join(RULE, state).unwrap();
    let evidence = row.join.unwrap();
    assert_eq!(evidence.method, "sqlite_page_walk");
    assert_eq!((evidence.cut, evidence.tail_start), (8192, 8192 + 1024));
    assert_eq!(evidence.gap_clusters, 2);
    assert!(evidence.unique);
    assert!(row.join_alternatives.is_none());
    assert_eq!(row.validity, Validity::Verified);
    assert_eq!(row.validation, Validation::Decoded);
    assert_eq!((row.checks, row.alternatives), (Some(1), Some(1)));
}

#[test]
fn two_stitches_with_other_bytes_make_the_best_one_suspect() {
    let state = attempt(&[(join(8192, 2, 2), "aa"), (join(8704, 2, 2), "bb")]);
    let row = finish_ambiguous_join(RULE, state).unwrap();
    // The best ranked stitch is the result; nothing says it is the right one.
    assert_eq!(row.sha256, "aa");
    assert_eq!(row.validity, Validity::Suspect);
    assert_eq!(row.validation, Validation::Structure);
    let evidence = row.join.unwrap();
    assert!(!evidence.unique);
    assert_eq!(evidence.cut, 8192);
    let listed: Vec<_> = row
        .join_alternatives
        .unwrap()
        .into_iter()
        .map(|alternative| (alternative.cut, alternative.sha256))
        .collect();
    assert_eq!(listed, [(8192, "aa".to_string()), (8704, "bb".to_string())]);
    let check = row
        .validation_checks
        .iter()
        .find(|check| check.name == "sqlite_join_ambiguous")
        .unwrap();
    assert_eq!(check.ok, Some(false));
    assert!(check.note.contains("2 different SQLite stitches"));
    assert_eq!(row.alternatives, Some(2));
}

#[test]
fn another_geometry_with_the_same_bytes_is_the_same_solution() {
    let state = attempt(&[(join(8192, 2, 2), "aa"), (join(8704, 2, 2), "aa")]);
    assert_eq!(state.solutions.len(), 1);
    let row = finish_ambiguous_join(RULE, state).unwrap();
    assert!(row.join.unwrap().unique);
    assert_eq!(row.validity, Validity::Verified);
    // Both stitches were validated and are counted as such.
    assert_eq!(row.alternatives, Some(2));
}

#[test]
fn a_worse_explained_gap_cannot_make_a_better_one_ambiguous() {
    // The second gap has a cluster that is neither filler nor another file's
    // header: only the first stitch is explained.
    let state = attempt(&[(join(8192, 2, 2), "aa"), (join(8704, 3, 2), "bb")]);
    let row = finish_ambiguous_join(RULE, state).unwrap();
    assert!(row.join.unwrap().unique);
    assert_eq!(row.validity, Validity::Verified);
}

#[test]
fn the_alternatives_listed_are_capped() {
    let hashes: Vec<String> = (0..2 * MAX_FRAG_ALTERNATIVES)
        .map(|i| format!("{i:02x}"))
        .collect();
    let stitches: Vec<(FragmentJoin, &str)> = hashes
        .iter()
        .enumerate()
        .map(|(i, sha256)| (join(8192 + 512 * i as u64, 2, 2), sha256.as_str()))
        .collect();
    let row = finish_ambiguous_join(RULE, attempt(&stitches)).unwrap();
    assert_eq!(
        row.join_alternatives.unwrap().len(),
        MAX_FRAG_ALTERNATIVES as usize
    );
    assert_eq!(row.validity, Validity::Suspect);
}

#[test]
fn a_head_without_a_stitch_has_no_row() {
    assert!(finish_ambiguous_join(RULE, JoinAttemptState::new(100)).is_none());
}

/// A stitch whose bytes another head had already emitted is noted as a
/// solution but is not the result; when the next result is worse explained it
/// is not a solution of its own, and its evidence must still describe it.
#[test]
fn a_result_missing_from_the_solutions_keeps_its_own_evidence() {
    let mut state = JoinAttemptState::new(100);
    let emitted_elsewhere = join(8192, 2, 2);
    state.note_solution(&emitted_elsewhere, &stitch("aa"), false);
    let result = join(8704, 3, 1);
    let data = stitch("bb");
    state.note_solution(&result, &data, false);
    state.note_success(&result, data);
    assert_eq!(state.solutions.len(), 1, "the worse gap is not a solution");
    let row = finish_ambiguous_join(RULE, state).unwrap();
    assert_eq!(row.sha256, "bb");
    let evidence = row.join.unwrap();
    assert_eq!((evidence.cut, evidence.gap_clusters), (8704, 3));
    assert!(!evidence.unique);
    assert_eq!(row.validity, Validity::Suspect);
    let listed: Vec<_> = row
        .join_alternatives
        .unwrap()
        .into_iter()
        .map(|alternative| (alternative.cut, alternative.sha256))
        .collect();
    assert_eq!(listed, [(8704, "bb".to_string()), (8192, "aa".to_string())]);
}

/// D-176 (M3): a PNG head whose oracle stitches all failed keeps the stitch
/// that did succeed instead of dropping it.
#[test]
fn d176_png_head_keeps_a_non_oracle_success() {
    let state = attempt(&[(join(8192, 2, 2), "aa")]);
    let row = finish_oracle_join(state).unwrap();
    assert_eq!(row.sha256, "aa");
    assert_eq!(row.validity, Validity::Verified);
}

/// D-176: the evidence names the stitch whose bytes were written, and bytes
/// no oracle stitch produced make the head ambiguous.
#[test]
fn d176_png_evidence_describes_the_emitted_bytes() {
    let emitted = join(8704, 3, 3);
    let mut state = attempt(&[(emitted, "aa")]);
    let oracle = FragmentJoin {
        png_oracle: true,
        ..join(8192, 2, 2)
    };
    state.oracle_results.push((
        oracle,
        JoinAlternative {
            cut: oracle.cut,
            tail_start: oracle.tail_start,
            gap_clusters: oracle.gap_clusters,
            sha256: "bb".to_string(),
            validity: Validity::Verified,
        },
    ));
    let row = finish_oracle_join(state).unwrap();
    let evidence = row.join.unwrap();
    assert_eq!((evidence.cut, evidence.gap_clusters), (8704, 3));
    assert!(!evidence.unique);
    assert_eq!(row.validity, Validity::Suspect);
    assert_eq!(row.join_alternatives.unwrap().len(), 2);
}

/// D-176: one oracle stitch that produced the emitted bytes stays verified.
#[test]
fn d176_png_unique_oracle_stitch_stays_verified() {
    let oracle = FragmentJoin {
        png_oracle: true,
        ..join(8192, 2, 2)
    };
    let mut state = attempt(&[(oracle, "aa")]);
    state.oracle_results.push((
        oracle,
        JoinAlternative {
            cut: oracle.cut,
            tail_start: oracle.tail_start,
            gap_clusters: oracle.gap_clusters,
            sha256: "aa".to_string(),
            validity: Validity::Verified,
        },
    ));
    let row = finish_oracle_join(state).unwrap();
    assert!(row.join.unwrap().unique);
    assert_eq!(row.validity, Validity::Verified);
}

/// D-178 (M5): a suspect stitch does not replace a verified carve of the same
/// head under `--verified-only`; without it, the stitch does.
#[test]
fn d178_verified_only_keeps_the_verified_carve() {
    for (verified_only, expected) in [(true, "carve"), (false, "stitch")] {
        let mut suspect = stitch("stitch");
        suspect.validity = Validity::Suspect;
        let opts = ScanOptions::default();
        let mut state = FragmentScanState::new(Instant::now(), &[], &opts, &[]);
        state
            .successful_keys
            .insert((suspect.candidate.offset, suspect.candidate.kind));
        state.successes.push(suspect);
        let result = finalize_fragment_files(vec![stitch("carve")], state, verified_only);
        let hashes: Vec<&str> = result.files.iter().map(|f| f.sha256.as_str()).collect();
        assert_eq!(hashes, [expected], "verified_only {verified_only}");
    }
}

/// D-178: a verified stitch still replaces the carve under `--verified-only`.
#[test]
fn d178_verified_stitch_still_replaces_the_carve() {
    let opts = ScanOptions::default();
    let mut state = FragmentScanState::new(Instant::now(), &[], &opts, &[]);
    state.successes.push(stitch("stitch"));
    let result = finalize_fragment_files(vec![stitch("carve")], state, true);
    let hashes: Vec<&str> = result.files.iter().map(|f| f.sha256.as_str()).collect();
    assert_eq!(hashes, ["stitch"]);
}

/// D-840: two stitches behind one junction that end at different footers are
/// one solution, read to its later revision.
#[test]
fn d840_a_later_revision_behind_one_junction_is_no_second_solution() {
    let mut state = JoinAttemptState::new(100);
    let older = FragmentJoin {
        footer_end: 20_000,
        ..join(8192, 2, 2)
    };
    let newer = FragmentJoin {
        footer_end: 30_000,
        ..join(8192, 2, 2)
    };
    state.note_solution(&older, &stitch("aa"), true);
    state.note_solution(&newer, &stitch("bb"), true);
    assert_eq!(state.solutions.len(), 1);
    assert_eq!(state.solutions[0].1.sha256, "bb");
    // Another junction is still a second solution.
    state.note_solution(&join(8704, 2, 2), &stitch("cc"), true);
    assert_eq!(state.solutions.len(), 2);
}

/// D-840: a later footer that did not pass is said, and the result is not
/// `verified`; one that passed and was kept is not.
#[test]
fn d840_a_later_footer_that_failed_is_named() {
    let mut row = stitch("aa");
    note_older_revision(&mut row, Some(20_000), Some(30_000));
    assert_eq!(row.validity, Validity::Structural);
    assert!(row
        .validation_checks
        .iter()
        .any(|check| check.name == "later_revision" && check.ok.is_none()));
    let mut row = stitch("aa");
    note_older_revision(&mut row, Some(30_000), Some(20_000));
    note_older_revision(&mut row, Some(30_000), None);
    assert_eq!(row.validity, Validity::Verified);
    assert!(row.validation_checks.is_empty());
}
