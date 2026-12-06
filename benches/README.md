# Benchmarks

Run with `cargo bench`. `record.sh` runs bench.yml (16 vCPU ARM) on the current
branch and saves the results to `records/` as this version's record.
bench.yml's runs on main are charted on the repo's GitHub Pages site, under
`dev/bench`.

Results from a 16-core x86_64 machine. Each cell is the range of criterion's
estimates over 4 runs (see `records/bench-3_0_0.txt` for every run), to show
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
| 5.5–5.6 ns | 14–15 ns | 13 ns        | 13–15 ns              |

The rest run N background threads reading.

`rguard_no_writer/*`: a read while N threads read nonstop and nothing writes,
which shows how reads scale with concurrent readers:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 6–7.2 ns | 15–18 ns | 14 ns        | 253–314 ns            |
| 14        | 10–13 ns | 25–35 ns | 24–36 ns     | 2.1–41 µs             |

`rguard_contention/*`: a read while N threads read nonstop and 1 more writes
nonstop, so the lock is under maximum contention:

| N readers | unsync   | sync      | `left-right` | `parking_lot::RwLock` |
|-----------|----------|-----------|--------------|-----------------------|
| 2         | 15–20 ns | 76–185 ns | 34–64 ns     | 0.76–1.2 µs           |
| 14        | 12–25 ns | 55–87 ns  | 56–86 ns     | 3.1–5.6 µs            |

`wguard_contention/*`: a write while N threads read nonstop:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 305–493 ns | 158–191 ns | 255–319 ns   | 59–80 ns              |
| 14        | 3.3–4.7 µs | 1.1–1.4 µs | 1.8–2.9 µs   | 2.5–3.4 µs            |

`rguard_work/*` and `wguard_work/*`: the same, but every thread holds each
guard and thinks between guards for a simulated time (readers hold 1-2 µs and
think 1-5 µs, the writer holds 2-10 µs and thinks 10-100 µs), closer to a real
read-heavy workload. Timing costs an estimated 40 ns of each number, the same
for every variant.

`rguard_work/*`:

| N readers | unsync   | sync      | `left-right` | `parking_lot::RwLock` |
|-----------|----------|-----------|--------------|-----------------------|
| 2         | 31–45 ns | 40–58 ns  | 37–50 ns     | 735–815 ns            |
| 14        | 54–88 ns | 74–100 ns | 71–105 ns    | 2–3.2 µs              |

`wguard_work/*`:

| N readers | unsync     | sync        | `left-right` | `parking_lot::RwLock` |
|-----------|------------|-------------|--------------|-----------------------|
| 2         | 149–184 ns | 134–159 ns  | 155–379 ns   | 2.4–2.6 µs            |
| 14        | 0.8–2.3 µs | 0.54–5.1 µs | 1–2 µs       | 24–120 µs             |

sync's write with 14 readers varies the most, even within a run. Likely
because a writer that runs out of spins while it waits for a reader sleeps,
and on Linux even a short sleep takes about 50 µs, while most writes take about
1 µs. Not yet verified.

Unsync, sync and `left-right` reads never wait on the writer, so with work they
stay within about 100 ns while a plain `RwLock`'s readers wait out the writer's
holds, and its writer waits out every reader's. Without a writer, they also
scale with readers, since readers rarely share a cache line, while a plain
`RwLock`'s readers all contend on one lock word. Unsync's reads are the
cheapest when they do almost no work; with work, all three are within a few
tens of ns of each other. Under maximum contention the price is paid by the
writer, which must apply every update twice and wait for readers to leave the
table it is about to update. Sync reads pay a few ns for their reader count
(and a fence, see "Loom" in the crate README).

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
