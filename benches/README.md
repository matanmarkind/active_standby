# Benchmarks

Run with `cargo bench`.

Results from a 16-core x86_64 machine. Each cell is the range of criterion's
estimates over 4 runs (see `records/bench-4_0_0.txt` for every run), to show
how noisy this machine is: often 10-30% between runs, and
far more with 14 readers, so only large differences are meaningful. Each
benchmark times only the lock: taking and dropping a guard (including any wait
for it), and for writes a tiny update. [`left-right`](https://crates.io/crates/left-right)
is included as a crate with the same objectives, which offers `!Sync` read
handles.

`rguard_uncontended/*`: a read with no other threads using the lock, the
baseline cost of a read:

| unsync     | sync     | `left-right` | `parking_lot::RwLock` |
|------------|----------|--------------|-----------------------|
| 5.7–5.9 ns | 14 ns    | 13–22 ns     | 13–15 ns              |

The rest run N background threads reading.

`rguard_no_writer/*`: a read while N threads read nonstop and nothing writes,
which shows how reads scale with concurrent readers:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 7.2 ns   | 18–19 ns | 16–18 ns     | 186–309 ns            |
| 14        | 13 ns    | 29–34 ns | 30–34 ns     | 1.2–2.6 µs            |

`rguard_contention/*`: a read while N threads read nonstop and 1 more writes
nonstop, so the lock is under maximum contention:

| N readers | unsync   | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|----------|------------|--------------|-----------------------|
| 2         | 24–46 ns | 197–399 ns | 47–59 ns     | 1–1.2 µs              |
| 14        | 15–30 ns | 44–80 ns   | 54–92 ns     | 3.7–4.4 µs            |

`wguard_contention/*`: a write while N threads read nonstop:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 308–330 ns | 184–202 ns | 275–328 ns   | 62–69 ns              |
| 14        | 2.4–3.9 µs | 1.1–1.4 µs | 2.3–2.7 µs   | 5.6–5.8 µs            |

`rguard_work/*` and `wguard_work/*`: the same, but every thread holds each
guard and thinks between guards for a simulated time (readers hold 1-2 µs and
think 1-5 µs, the writer holds 2-10 µs and thinks 10-100 µs), closer to a real
read-heavy workload. Timing costs an estimated 40 ns of each number, the same
for every variant.

`rguard_work/*`:

| N readers | unsync   | sync      | `left-right` | `parking_lot::RwLock` |
|-----------|----------|-----------|--------------|-----------------------|
| 2         | 43 ns    | 55–63 ns  | 51–53 ns     | 804–832 ns            |
| 14        | 69–89 ns | 92–99 ns  | 85–93 ns     | 2.6–2.9 µs            |

`wguard_work/*`:

| N readers | unsync     | sync        | `left-right` | `parking_lot::RwLock` |
|-----------|------------|-------------|--------------|-----------------------|
| 2         | 167–179 ns | 142–168 ns  | 184–196 ns   | 2.4–3.1 µs            |
| 14        | 1.2–11 µs  | 1.2–8.5 µs  | 1.3–4 µs     | 23–35 µs              |

Unsync's and sync's writes with 14 readers vary the most, even within a run.
Likely because a writer that runs out of spins while it waits for a reader
sleeps, and on Linux even a short sleep takes about 50 µs, while most writes
take about 1 µs. Not yet verified.

Unsync, sync and `left-right` reads never wait on the writer, so with work they
stay within about 100 ns while a plain `RwLock`'s readers wait out the writer's
holds, and its writer waits out every reader's. Without a writer, they also
scale with readers, since readers rarely share a cache line, while a plain
`RwLock`'s readers all contend on one lock word. Unsync's reads are the
cheapest when they do almost no work; with work, all three are within a few
tens of ns of each other. Under maximum contention the writer pays most of
the price, since it must apply every update twice and wait for readers to leave
the table it is about to update. Sync reads pay a few ns for their reader count
(and a fence, see "Loom" in the crate README), and far more under maximum
contention with 2 readers, for reasons not yet investigated.

## Why keep unsync?

With work, sync reads cost within a few tens of ns of unsync's, and sync's
writer is cheaper under contention, so sync suits most uses. The reasons to
keep unsync follow two patterns: it can make stronger promises about its
behavior, and its costs grow with the actual number of handles.

1. One writer per counter. An unsync epoch has one owner, and the writer only
   reads it. In sync, several threads contend on the same counter when there
   are more threads than shards.
2. Wait-free reads. An unsync read is a fixed number of steps. A sync read
   races with the writer and retries if it loses. That's rare in practice, but
   the number of retries has no bound.
3. No global state. Sync depends on the process-wide thread-index allocator
   to pick shards. Unsync has no global state, so a reader's cost doesn't
   depend on how many threads the process has created or how they mapped onto
   shards.
4. Memory scales with readers, not cores. A sync lock always costs 2 tables ×
   shards × 128 bytes on x86_64, which is 4 KiB per lock on 16 cores, even
   with one reader. Unsync's cost grows with the number of handles, which
   matters for many small locks with few readers.
5. The writer's wait scales with readers, not shards. Unsync's writer waits
   only on readers that held a guard during the swap. Sync's writer checks
   every shard.
