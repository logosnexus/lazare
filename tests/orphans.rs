//! D-828: the readers of old records in free space take whatever the space
//! holds.
//!
//! The volumes are the first inputs of the `orphan_records` fuzz target:
//! small FAT32, `exFAT` and XFS volumes, each with an old directory, `$MFT`
//! record or inode in space that is free now.

use lazare::fs::{orphans::orphans_fuzz, MetadataLimits, DEFAULT_METADATA_LIMITS};
use std::path::Path;

fn seeds() -> Vec<Vec<u8>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/orphan_records");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
}

fn limits() -> MetadataLimits {
    MetadataLimits {
        max_entries: 64,
        max_runlist_entries: 64,
        max_work_bytes: 64 * 1024,
        min_size: 32,
        ..DEFAULT_METADATA_LIMITS
    }
}

#[test]
fn d828_the_fuzz_inputs_reach_the_record_readers() {
    // The smaller three hold one old directory each, and the last of them an
    // `$MFT` record as well; the others are the heads of XFS volumes.
    let small: Vec<_> = seeds().into_iter().filter(|s| s.len() < 100_000).collect();
    let mut files: Vec<_> = small.iter().map(|s| orphans_fuzz(s, &limits())).collect();
    files.sort_unstable();
    assert_eq!(files.len(), 3);
    assert!(files[0] >= 2, "{files:?}");
    assert_eq!(files[2], files[1] + 1, "{files:?}");
}

struct XorShift(u64);

impl XorShift {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }
}

/// `LAZARE_DAMAGE_ROUNDS` runs more rounds per volume.
#[test]
fn d828_damaged_volumes_never_panic() {
    let rounds = std::env::var("LAZARE_DAMAGE_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(150);
    let mut rng = XorShift(0x5EED_0828_0000_0001);
    for seed in seeds() {
        // Where a volume holds something; most of it is empty.
        let used: Vec<usize> = (0..seed.len()).filter(|&at| seed[at] != 0).collect();
        for _ in 0..rounds {
            let mut bytes = seed.clone();
            for _ in 0..1 + rng.below(12) {
                let near = used[rng.below(used.len())] + rng.below(9);
                let at = near.saturating_sub(4).min(bytes.len() - 1);
                match rng.below(4) {
                    0 => bytes[at] = [0x00, 0xFF, 0x7F, 0x80][rng.below(4)],
                    1 => bytes[at] = bytes[at].wrapping_add(1),
                    2 => bytes[at] ^= 1 << rng.below(8),
                    _ => {
                        let from = used[rng.below(used.len())] & !31;
                        let to = at & !31;
                        if from + 32 <= bytes.len() && to + 32 <= bytes.len() {
                            bytes.copy_within(from..from + 32, to);
                        }
                    }
                }
            }
            if rng.below(8) == 0 {
                bytes.truncate(rng.below(bytes.len()));
            }
            orphans_fuzz(&bytes, &limits());
        }
    }
}
