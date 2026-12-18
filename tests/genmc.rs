// Runs one of loom's `FAST` programs (tests/loom.rs) on std's threads, for
// Miri's GenMC mode to check (see "GenMC" in tests/README.md). GenMC explores
// every execution of the whole binary, so each program gets its own run,
// picked by its index. `list` prints them all, one per line. genmc.sh runs
// them.

mod programs;

use programs::*;

fn main() {
    let programs: Vec<Program> = [SYNC_FAST, UNSYNC_FAST].iter().flat_map(programs).collect();
    let usage = "usage: genmc <list | index>";
    let arg = std::env::args().nth(1).expect(usage);
    if arg == "list" {
        for program in &programs {
            println!("{program:?}");
        }
        return;
    }
    let index: usize = arg.parse().expect(usage);
    run(&programs[index]);
}
