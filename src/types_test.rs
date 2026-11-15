use super::*;

fn table(counts: &[u16]) -> Vec<AtomicU16> {
    counts.iter().map(|c| AtomicU16::new(*c)).collect()
}

fn counts(table: &[AtomicU16]) -> Vec<u16> {
    table.iter().map(|c| c.load(Ordering::Relaxed)).collect()
}

#[test]
fn claims_lowest_free_index() {
    let table = table(&[0, 0, 0]);
    assert_eq!(claim_thread_index(&table), 0);
    assert_eq!(claim_thread_index(&table), 1);
    assert_eq!(claim_thread_index(&table), 2);
    assert_eq!(counts(&table), [1, 1, 1]);
}

#[test]
fn reuses_released_index() {
    let table = table(&[1, 1, 1]);
    release_thread_index(&table, 1);
    assert_eq!(claim_thread_index(&table), 1);
    assert_eq!(counts(&table), [1, 1, 1]);
}

#[test]
fn spreads_when_full() {
    let table = table(&[2, 1, 2, 1]);
    assert_eq!(claim_thread_index(&table), 1);
    assert_eq!(claim_thread_index(&table), 3);
    assert_eq!(claim_thread_index(&table), 0);
    assert_eq!(counts(&table), [3, 2, 2, 2]);
}

#[test]
#[should_panic(expected = "every AsLock thread index is full")]
fn saturated() {
    claim_thread_index(&table(&[u16::MAX, u16::MAX]));
}

#[test]
fn released_on_thread_exit() {
    // A table of its own, since tests run in parallel and every thread that
    // reads a lock claims an index from the global one.
    static TABLE: [AtomicU16; 4] = [const { AtomicU16::new(0) }; 4];
    std::thread_local! {
        static INDEX: ThreadIndex = ThreadIndex::claim(&TABLE);
    }

    let index = std::thread::spawn(|| {
        let index = INDEX.with(|i| i.index);
        assert_eq!(counts(&TABLE), [1, 0, 0, 0]);
        index
    })
    .join()
    .unwrap();
    assert_eq!(index, 0);
    // Thread locals are destroyed before `join` returns.
    assert_eq!(counts(&TABLE), [0, 0, 0, 0]);
}
