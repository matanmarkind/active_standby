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
(16 vCPU ARM), likely on different hosts shared with other tenants. Each cell
is the range of criterion's estimates over the 4 runs (see
`records/bench-4_0_0.txt` for every run), to show how noisy this is: solo stays
within a few %, while contention and work vary by up to about 50% (2x for
sync's write with work and 14 readers), so only large differences and trends
are meaningful there. Each benchmark times only the lock: taking and dropping a
guard (including any wait for it), and for writes a tiny update.
[`left-right`](https://crates.io/crates/left-right) is included as a crate with
the same objectives, which offers `!Sync` read handles.

### Solo

| guard    | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|----------|----------|----------|--------------|-----------------------|
| `rguard` | 17 ns    | 23 ns    | 23 ns        | 20 ns                 |
| `wguard` | 91–94 ns | 94–97 ns | 78 ns        | 14 ns                 |

### Contention

`rguard_contention/*`:

| N readers | unsync   | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|----------|------------|--------------|-----------------------|
| 2         | 25–27 ns | 122–131 ns | 41–53 ns     | 390–510 ns            |
| 14        | 18–28 ns | 62–91 ns   | 40–60 ns     | 0.74–1.2 µs           |

`wguard_contention/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 594–786 ns | 429–488 ns | 507–700 ns   | 57–88 ns              |
| 14        | 3.7–4.2 µs | 1.1–1.2 µs | 1.3–1.5 µs   | 618–687 ns            |

### Work

Readers hold 1-2 µs and think 1-5 µs, and the writer holds 2-10 µs and thinks
10-100 µs. Timing costs an estimated 40 ns of each number, the same for every
variant.

`rguard_work/*`:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 48–51 ns | 57–65 ns | 53–55 ns     | 1.1 µs                |
| 14        | 46–57 ns | 58–65 ns | 51–55 ns     | 1.9–2.1 µs            |

`wguard_work/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 395–482 ns | 270–323 ns | 283–378 ns   | 4.6–4.9 µs            |
| 14        | 1.8–2.2 µs | 444–964 ns | 529–796 ns   | 22–31 µs              |

### Takeaways

Unsync, sync and `left-right` reads never wait on the writer, so they stay
within about 130 ns under contention and 65 ns with work, while a plain
`RwLock`'s readers wait out the writer and contend on one lock word, costing
0.4-2 µs. Unsync's reads are the cheapest, about 17 ns solo; sync's pay for
finding their thread's shard and for an RMW (and a fence, see "Loom" in the
crate README), but with work all three are within about 15 ns of each other.

The price is paid by the writer, which applies every update twice and waits for
readers to leave the table it is about to update. Solo, that makes a write
5.5-7x a plain `RwLock`'s. Under contention a plain `RwLock`'s writer is the
cheapest, by 2-6x with 14 readers and more with 2. With work, a plain
`RwLock`'s writer waits out every reader's hold, so active_standby's writer is
at least 10x cheaper.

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
