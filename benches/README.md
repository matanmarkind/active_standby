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

From 4 runs at once on Blacksmith's `blacksmith-16vcpu-ubuntu-2404-arm` runner
(16 vCPU ARM), likely on different hosts shared with other tenants. Each cell is
the range of criterion's estimates over the runs (see `records/bench-5_0_0.txt`
for every run), to show how noisy this is. Each benchmark times only the lock:
taking and dropping a guard (including any wait for it), and for writes a tiny
update. [`left-right`](https://crates.io/crates/left-right) is included as a
crate with the same objectives, which offers `!Sync` read handles.

### Solo

| guard    | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|----------|----------|----------|--------------|-----------------------|
| `rguard` | 17–18 ns | 23 ns    | 23 ns        | 19–20 ns              |
| `wguard` | 85–87 ns | 93–95 ns | 78–79 ns     | 14 ns                 |

### Contention

`rguard_contention/*`:

| N readers | unsync   | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|----------|------------|--------------|-----------------------|
| 2         | 25–26 ns | 122–164 ns | 57–75 ns     | 312–595 ns            |
| 14        | 20–27 ns | 53–109 ns  | 41–64 ns     | 675–881 ns            |

`wguard_contention/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 666–818 ns | 390–465 ns | 495–693 ns   | 53–66 ns              |
| 14        | 3.6–4 µs   | 1.1–1.2 µs | 1.3–1.4 µs   | 658–777 ns            |

### Work

Readers hold 1-2 µs and think 1-5 µs, and the writer holds 2-10 µs and thinks
10-100 µs. Timing costs an estimated 40 ns of each number, the same for every
variant.

`rguard_work/*`:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 47–53 ns | 58–65 ns | 52–56 ns     | 1–1.5 µs              |
| 14        | 49–52 ns | 61–66 ns | 53–56 ns     | 1.9–2.3 µs            |

`wguard_work/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 440–505 ns | 252–358 ns | 288–351 ns   | 4.6–5.4 µs            |
| 14        | 2–4.8 µs   | 400–614 ns | 554–649 ns   | 23–30 µs              |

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
