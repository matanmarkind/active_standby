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
the current branch and saves the results to `records/` as this version's record.

## Results

From a 16-core x86_64 machine. Each cell is the range of criterion's estimates
over 4 runs (see `records/bench-*.txt` for every run), to show how noisy this
machine is: solo stays within about 10% between runs, while contention and work
often vary by 2x, so only large differences and trends are meaningful there.
Each benchmark times only the lock: taking and dropping a guard (including any
wait for it), and for writes a tiny update.
[`left-right`](https://crates.io/crates/left-right) is included as a crate with
the same objectives, which offers `!Sync` read handles.

### Solo

| guard    | unsync     | sync     | `left-right` | `parking_lot::RwLock` |
|----------|------------|----------|--------------|-----------------------|
| `rguard` | 5.7–6.5 ns | 14–15 ns | 13–14 ns     | 13 ns                 |
| `wguard` | 43–46 ns   | 24–25 ns | 39–42 ns     | 10 ns                 |

### Contention

`rguard_contention/*`:

| N readers | unsync   | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|----------|------------|--------------|-----------------------|
| 2         | 25–28 ns | 178–279 ns | 44–60 ns     | 1–1.1 µs              |
| 14        | 17–50 ns | 37–85 ns   | 59–74 ns     | 3.8–5.4 µs            |

`wguard_contention/*`:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 316–389 ns | 194–227 ns | 352–369 ns   | 51–110 ns             |
| 14        | 2.4–5.4 µs | 1.2–2 µs   | 2.2–2.4 µs   | 5.1–5.6 µs            |

### Work

Readers hold 1-2 µs and think 1-5 µs, and the writer holds 2-10 µs and thinks
10-100 µs. Timing costs an estimated 40 ns of each number, the same for every
variant.

`rguard_work/*`:

| N readers | unsync    | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|-----------|------------|--------------|-----------------------|
| 2         | 44–49 ns  | 55–62 ns   | 52–68 ns     | 0.8–1 µs              |
| 14        | 70–219 ns | 95–120 ns  | 91–115 ns    | 2.2–2.7 µs            |

`wguard_work/*`:

| N readers | unsync      | sync        | `left-right` | `parking_lot::RwLock` |
|-----------|-------------|-------------|--------------|-----------------------|
| 2         | 179–252 ns  | 150–204 ns  | 175–217 ns   | 2.4–2.6 µs            |
| 14        | 0.98–13 µs  | 0.58–20 µs  | 1.3–10 µs    | 23–29 µs              |

With 14 readers, unsync, sync and `left-right` writes each took 1-2 µs in 3
runs and 10-20 µs in the other, all in the same run, while the plain `RwLock`
didn't change. Not yet explained.

### Takeaways

Unsync, sync and `left-right` reads never wait on the writer, so they stay
within tens of ns under contention and about 100 ns with work, while a plain
`RwLock`'s readers wait out the writer and contend on one lock word, costing
µs. Unsync's reads are the cheapest, about 6 ns solo; sync's pay for finding
their thread's shard and for an RMW (and a fence, see "Loom" in the crate
README), but with work all three are within a few tens of ns of each other.

The price is paid by the writer, which applies every update twice and waits for
readers to leave the table it is about to update. Solo, that makes a write
2.5-4.5x a plain `RwLock`'s. Under contention it depends on N: with 2 readers
a plain `RwLock`'s writer is cheapest, with 14 it is the most expensive. With
work, a plain `RwLock`'s writer waits out every reader's hold, so
active_standby's writer is about 10x cheaper.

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
