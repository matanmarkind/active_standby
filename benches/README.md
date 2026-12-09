# Benchmarks

Each benchmark takes and drops a read guard (`rguard_*`) or a write guard
(`wguard_*`), in one of 3 categories:

- **Solo**: a single guard, with no other threads using the lock. This is the
  read or write path's own cost, and the quietest number, so it shows small
  regressions the other categories hide in noise.
- **Contention**: a guard while N threads read nonstop and, for reads, 1 more
  writes nonstop. Every thread takes and drops guards as fast as it can, so this
  is the lock under maximum contention.
- **Work**: as contention, but every thread holds each guard and thinks between
  guards for a simulated time. This is closer to a real read-heavy workload,
  where the writer writes far less often than readers read.

Run with `cargo bench`. `record.sh` runs bench.yml (4 runs, on 16 vCPU ARM) on
HEAD and saves the results to `records/` as this version's record. It runs on
the ActiveStandby fork, which it pushes to through a git remote named `org`.

## Results

From 3 runs at once on Blacksmith's `blacksmith-16vcpu-ubuntu-2404-arm` runner
(16 vCPU ARM), likely on different hosts shared with other tenants. bench.yml
runs 4, but for this record the 4th never got a runner. Each cell is the range
of criterion's estimates over the runs (see `records/bench-5_0_0.txt` for every
run), to show how noisy this is: solo stays within 10%, while contention and
work vary by up to about 40% (2.5x for `left-right`'s write with work and 14
readers), so only large differences and trends are meaningful there. Each
benchmark times only the lock: taking and dropping a guard (including any wait
for it), and for writes a tiny update.
[`left-right`](https://crates.io/crates/left-right) is included as a crate with
the same objectives, which offers `!Sync` read handles.

### Solo

| guard    | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|----------|----------|----------|--------------|-----------------------|
| `rguard` | 17–18 ns | 23 ns    | 23 ns        | 19–20 ns              |
| `wguard` | 92–95 ns | 92–96 ns | 78–79 ns     | 14 ns                 |

### Contention

`rguard_contention/*`:

| N readers | unsync   | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|----------|------------|--------------|-----------------------|
| 2         | 25–26 ns | 145–158 ns | 53–62 ns     | 403–466 ns            |
| 14        | 19–20 ns | 66–76 ns   | 46–53 ns     | 751–881 ns            |

`wguard_contention/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 624–783 ns | 309–433 ns | 455–550 ns   | 52–60 ns              |
| 14        | 3.5–3.8 µs | 1–1.2 µs   | 1.2–1.4 µs   | 716–779 ns            |

### Work

Readers hold 1-2 µs and think 1-5 µs, and the writer holds 2-10 µs and thinks
10-100 µs. Timing costs an estimated 40 ns of each number, the same for every
variant.

`rguard_work/*`:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 50–52 ns | 59–64 ns | 52–57 ns     | 0.99–1.1 µs           |
| 14        | 49–51 ns | 60–64 ns | 52–55 ns     | 2–2.1 µs              |

`wguard_work/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 432–515 ns | 255–334 ns | 324–345 ns   | 4.3–4.9 µs            |
| 14        | 1.8–2 µs   | 551–595 ns | 0.58–1.5 µs  | 21–23 µs              |

### Takeaways

Unsync, sync and `left-right` reads never wait on the writer, so they stay
within about 160 ns under contention and 65 ns with work, while a plain
`RwLock`'s readers wait out the writer and contend on one lock word, costing
0.4-2 µs. Unsync's reads are the cheapest, about 17 ns solo; sync's pay for
finding their thread's shard and for an RMW (and a fence, see "Loom" in the
crate README), but with work all three are within about 15 ns of each other.

The price is paid by the writer, which applies every update twice and waits for
readers to leave the table it is about to update. Solo, that makes a write
5.5-7x a plain `RwLock`'s. Under contention a plain `RwLock`'s writer is the
cheapest, by 1.3-5x with 14 readers and more with 2. With work, a plain
`RwLock`'s writer waits out every reader's hold, so active_standby's writer is
at least 8x cheaper.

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
