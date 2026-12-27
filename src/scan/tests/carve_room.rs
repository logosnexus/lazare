use super::*;

const MIB: u64 = 1024 * 1024;

/// Grow a carve buffer from its first window to `hard_limit`; the length and
/// the capacity after every step.
fn grow_to_the_limit(hard_limit: u64, one_room: bool) -> Vec<(u64, u64)> {
    let budget = &MemoryBudget::new(256 * MIB);
    let cand = Candidate {
        offset: 0,
        extent_end: hard_limit,
        extent_id: 0,
        kind: FileType::Zip,
    };
    let stop = Stop::new(Instant::now(), Duration::from_secs(3600), None);
    let mut buf_len = initial_carve_len(cand.kind, hard_limit);
    let mut guard = BudgetGuard::reserve(budget, buf_len, "test").unwrap();
    let mut scratch = vec![0u8; buf_len as usize];
    let mut read_from = buf_len;
    let mut steps = Vec::new();
    while buf_len < hard_limit {
        let growth = CarveGrowth {
            hard_limit,
            one_room,
            budget,
            cand: &cand,
            stop: &stop,
        };
        let stopped = grow_carve_buffer(
            &mut scratch,
            &mut guard,
            &mut buf_len,
            &mut read_from,
            growth,
        );
        assert!(stopped.unwrap().is_none());
        assert_eq!(scratch.len() as u64, buf_len);
        assert_eq!(*budget.used.lock().unwrap(), buf_len, "counted as held");
        steps.push((buf_len, scratch.capacity() as u64));
    }
    steps
}

/// D-818: a vector that grows moves, and where the allocator copies it the
/// old and the new block are held together, one of them uncounted. Past
/// 16 MiB the buffer takes its room once: the capacity never changes again.
#[test]
fn d818_a_long_carve_buffer_takes_its_room_once() {
    let steps = grow_to_the_limit(40 * MIB, true);
    let (small, long): (Vec<_>, Vec<_>) = steps.iter().partition(|(len, _)| *len <= 16 * MIB);
    assert!(small.iter().all(|(_, room)| *room < 40 * MIB), "{small:?}");
    assert_eq!(long, [(32 * MIB, 40 * MIB), (40 * MIB, 40 * MIB)]);
}

/// Room is address space, and a process may have little of it (`ulimit -v`).
/// A build whose allocator does not copy takes none ahead of use.
#[test]
fn d818_other_builds_take_no_room_ahead_of_use() {
    assert_eq!(GROWTH_COPIES, cfg!(target_env = "musl"));
    let steps = grow_to_the_limit(160 * MIB, false);
    assert!(
        steps.iter().all(|(len, room)| *room <= 2 * len),
        "{steps:?}"
    );
}

/// The room never exceeds what the budget could ever grant, and a room that
/// cannot be had leaves the buffer as it is.
#[test]
fn d818_the_room_is_bounded_and_may_be_refused() {
    let budget = MemoryBudget::new(32 * MIB);
    let mut scratch = vec![7u8; 16 * MIB as usize];
    take_carve_room(&mut scratch, 32 * MIB, (1024 * MIB).min(budget.limit()));
    assert_eq!(scratch.capacity() as u64, 32 * MIB);

    let mut scratch = vec![7u8; 1024];
    take_carve_room(&mut scratch, 32 * MIB, u64::MAX);
    assert_eq!((scratch.len(), scratch.capacity()), (1024, 1024));
    assert!(scratch.iter().all(|&byte| byte == 7));
}
