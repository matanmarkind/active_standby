//! Mutation check for the stress tests (tests/stress.rs) under Miri. Each
//! mutant puts back the plain type where the code holds a table through a raw
//! pointer or an `UnsafeCell`, and Miri must then report Undefined Behavior.
//! See "Mutations" under "Miri" in tests/README.md for why.
//!
//! It also fails if a raw pointer or `UnsafeCell` field in src/ has no mutant
//! (`FIELD_TYPES`).
//!
//! Works on a copy of the crate under `CARGO_TARGET_TMPDIR`, as
//! tests/loom_mutants.rs does. Runs Miri in release, as CI does, on its default
//! seed, which each mutant fails on.
//!
//! Each edit is an exact text replacement that must match once. If the code it
//! targets changes, the mutant reports BROKEN instead of passing silently:
//! update it.
//!
//! A mutant only counts as killed if Miri reports Undefined Behavior from its
//! aliasing model (`ALIASING`). Any other failure (an assert, a deadlock,
//! another kind of Undefined Behavior such as a use after free) is reported as
//! WRONG KILL.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

struct Mutant {
    /// The part before the first `_`, if it is sync or unsync, picks the
    /// stress test that must kill it. Otherwise both run.
    name: &'static str,
    file: &'static str,
    /// Applied in order, each to the result of the previous one.
    edits: &'static [(&'static str, &'static str)],
}

const SYNC: &str = "src/primitives/sync.rs";
const UNSYNC: &str = "src/primitives/unsync.rs";
const TYPES: &str = "src/types.rs";

const TIMEOUT_SECS: u32 = 1200;

/// In each of Miri's messages for Undefined Behavior from its aliasing model:
/// an access its borrow tag doesn't permit, or a race with the write a retag
/// makes (e.g. of a `Box`, which claims unique access).
const ALIASING: &str = "tag";

/// The types that `uncovered` requires a mutant for, when a field has one.
const FIELD_TYPES: [&str; 4] = [
    "*mut ",
    "*const ",
    "std::ptr::NonNull<",
    "std::cell::UnsafeCell<",
];

/// An `UnsafeCell` that holds no data, only there to make a type `!Sync`.
const MARKER: &str = "std::cell::UnsafeCell<fn(";

const MUTANTS: &[Mutant] = &[
    Mutant {
        name: "tracked_cell_without_unsafe_cell",
        file: TYPES,
        edits: &[
            ("    data: std::cell::UnsafeCell<T>,", "    data: T,"),
            (
                "            data: std::cell::UnsafeCell::new(data),",
                "            data,",
            ),
        ],
    },
    Mutant {
        name: "tracked_ref_as_reference",
        file: TYPES,
        edits: &[
            (
                "    data: std::ptr::NonNull<T>,\n    // `None` after `end`",
                "    data: &'a T,\n    // `None` after `end`",
            ),
            (
                "        TrackedRef {\n\
                 \x20           #[cfg(not(loom))]\n\
                 \x20           data: std::ptr::NonNull::from(&self.data).cast(),",
                "        TrackedRef {\n\
                 \x20           #[cfg(not(loom))]\n\
                 \x20           data: unsafe { &*self.data.get() },",
            ),
            (
                "// writes until `end`, after which the guards no longer deref this.\n\
                 \x20       #[cfg(not(loom))]\n\
                 \x20       let data = unsafe { self.data.as_ref() };",
                "// writes until `end`, after which the guards no longer deref this.\n\
                 \x20       #[cfg(not(loom))]\n\
                 \x20       let data = self.data;",
            ),
        ],
    },
    Mutant {
        name: "tracked_mut_as_reference",
        file: TYPES,
        edits: &[
            (
                "    data: std::ptr::NonNull<T>,\n    #[cfg(loom)]\n    data: Option<loom::cell::MutPtr<T>>,",
                "    data: &'a mut T,\n    #[cfg(loom)]\n    data: Option<loom::cell::MutPtr<T>>,",
            ),
            (
                "        TrackedMut {\n\
                 \x20           #[cfg(not(loom))]\n\
                 \x20           data: std::ptr::NonNull::from(&self.data).cast(),",
                "        TrackedMut {\n\
                 \x20           #[cfg(not(loom))]\n\
                 \x20           data: unsafe { &mut *self.data.get() },",
            ),
            (
                "// other access until `end`, after which the guards no longer deref this.\n\
                 \x20       #[cfg(not(loom))]\n\
                 \x20       let data = unsafe { self.data.as_ref() };",
                "// other access until `end`, after which the guards no longer deref this.\n\
                 \x20       #[cfg(not(loom))]\n\
                 \x20       let data = &*self.data;",
            ),
            (
                "        let data = unsafe { self.data.as_mut() };",
                "        let data = &mut *self.data;",
            ),
        ],
    },
    Mutant {
        name: "sync_standby_in_box",
        file: SYNC,
        edits: &[
            ("    standby: *mut Table<T>,", "    standby: Box<Table<T>>,"),
            (
                "standby: Box::into_raw(Box::new(Table::new(t2, num_shards))),",
                "standby: Box::new(Table::new(t2, num_shards)),",
            ),
            (
                "let standby = unsafe { &*writer.standby };",
                "let standby = unsafe { &*std::ptr::from_ref(&*writer.standby) };",
            ),
            ("        let standby = self.writer.get_mut().standby;\n", ""),
            (
                "unsafe { (Box::from_raw(active), Box::from_raw(standby)) }",
                "unsafe { Box::from_raw(active) }",
            ),
            (
                "let active = self.active_table.load(Ordering::Relaxed);",
                "let active = unsafe { Box::from_raw(self.active_table.load(Ordering::Relaxed)) };",
            ),
            (
                "        self.active_table\n\
                 \x20           .store(self.writer.standby, Ordering::Release);\n\
                 \x20       self.writer.standby = active;",
                "        let standby = std::mem::replace(&mut self.writer.standby, active);\n\
                 \x20       self.active_table.store(Box::into_raw(standby), Ordering::Release);",
            ),
        ],
    },
    Mutant {
        name: "unsync_tables_in_boxes",
        file: UNSYNC,
        edits: &[
            (
                "    active_table: *mut TrackedCell<T>,\n    standby_table: *mut TrackedCell<T>,",
                "    active_table: Box<TrackedCell<T>>,\n    standby_table: Box<TrackedCell<T>>,",
            ),
            (
                "            let _active_table = Box::from_raw(self.active_table);\n\
                 \x20           let _standby_table = Box::from_raw(self.standby_table);\n",
                "",
            ),
            (
                "            active_table: Box::into_raw(Box::new(TrackedCell::new(t1))),\n\
                 \x20           standby_table: Box::into_raw(Box::new(TrackedCell::new(t2))),",
                "            active_table: Box::new(TrackedCell::new(t1)),\n\
                 \x20           standby_table: Box::new(TrackedCell::new(t2)),",
            ),
            (
                "table: AtomicPtr::new(self.active_table),",
                "table: AtomicPtr::new(std::ptr::from_ref(&*self.active_table).cast_mut()),",
            ),
            (
                "let mut standby_table = unsafe { (*writer.standby_table).write() };",
                "let mut standby_table =\n\
                 \x20           unsafe { (*std::ptr::from_ref(&*writer.standby_table)).write() };",
            ),
            (
                ".store(writer.active_table, Ordering::Release);",
                ".store(std::ptr::from_ref(&*writer.active_table).cast_mut(), Ordering::Release);",
            ),
        ],
    },
];

/// The output of the stress tests under Miri, or of only `test`'s.
fn run_stress(work: &Path, test: Option<&str>) -> String {
    let log = work.join("log");
    // One file for both, so that stdout and stderr stay in order.
    let file = fs::File::create(&log).unwrap();
    // The repo's own target directory (`CARGO_TARGET_TMPDIR` is inside it), to
    // reuse the dependencies its builds already compiled. The copy's `mutant`
    // feature (see `main`) keeps the copy's own builds apart from the crate's.
    let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let mut command = Command::new("timeout");
    // `timeout` kills its whole process group, so Miri too, not just cargo.
    command.arg(TIMEOUT_SECS.to_string()).args([
        "cargo",
        "+nightly",
        "miri",
        "test",
        "--release",
        "--test",
        "stress",
    ]);
    if let Some(test) = test {
        command.args(["--", "--exact", test]);
    }
    command
        .current_dir(work.join("crate"))
        .env("CARGO_TARGET_DIR", target_dir)
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .status()
        .unwrap();
    fs::read_to_string(log).unwrap()
}

fn tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// Prints how the stress tests did on `mutant`, and returns why it isn't
/// killed, if it isn't.
fn verdict(mutant: &Mutant, log: &str) -> Option<&'static str> {
    let name = mutant.name;
    if log.contains("could not compile") {
        println!(
            "BROKEN    {name}: doesn't compile (see below)\n{}",
            tail(log)
        );
        return Some("broken");
    }
    let ub = log
        .lines()
        .find_map(|line| line.split_once("Undefined Behavior: "))
        .map(|(_, ub)| ub);
    if let Some(ub) = ub {
        if ub.contains(ALIASING) {
            println!("killed    {name}: {ub}");
            return None;
        }
        println!("WRONG KILL {name}: Undefined Behavior outside the aliasing model: {ub}");
        return Some("wrong kill");
    }
    if log.contains("test result: ok. 0 passed") {
        println!("BROKEN    {name}: no test matches");
        return Some("broken");
    }
    if log.contains("test result: ok") {
        println!("SURVIVED  {name}");
        return Some("survived");
    }
    if !log.contains("test result: FAILED") {
        // E.g. the timeout: not proof that Miri sees the bug.
        println!(
            "BROKEN    {name}: no test result (see below)\n{}",
            tail(log)
        );
        return Some("broken");
    }
    println!(
        "WRONG KILL {name}: failed without Undefined Behavior (see below)\n{}",
        tail(log)
    );
    Some("wrong kill")
}

/// Applies `mutant` to the crate in `work`, runs the stress tests, and reverts
/// it. Returns why it isn't killed, if it isn't.
fn check(work: &Path, mutant: &Mutant) -> Option<&'static str> {
    let path = work.join("crate").join(mutant.file);
    let src = fs::read_to_string(&path).unwrap();
    let mut mutated = src.clone();
    for (old, new) in mutant.edits {
        if mutated.matches(old).count() != 1 {
            println!("BROKEN    {}: the code it targets changed", mutant.name);
            return Some("broken");
        }
        mutated = mutated.replacen(old, new, 1);
    }
    fs::write(&path, mutated).unwrap();
    let test = ["sync", "unsync"]
        .into_iter()
        .find(|primitive| mutant.name.starts_with(&format!("{primitive}_")));
    let log = run_stress(work, test);
    fs::write(&path, &src).unwrap();
    verdict(mutant, &log)
}

/// The fields in src/, outside tests, with one of `FIELD_TYPES`, that no
/// mutant replaces.
fn uncovered(repo: &Path) -> Vec<String> {
    // (file, line number) of the lines mutants replace
    let mut replaced: HashSet<(&str, usize)> = HashSet::new();
    for mutant in MUTANTS {
        let src = fs::read_to_string(repo.join(mutant.file)).unwrap();
        for (old, new) in mutant.edits {
            let starts: Vec<usize> = src.match_indices(old).map(|(i, _)| i).collect();
            let [start] = starts[..] else {
                continue; // reported as BROKEN
            };
            let first_line = src[..start].matches('\n').count() + 1;
            for (i, line) in old.lines().enumerate() {
                if !new.lines().any(|kept| kept == line) {
                    replaced.insert((mutant.file, first_line + i));
                }
            }
        }
    }

    let mut missing = Vec::new();
    let mut paths = walk(&repo.join("src"), &[]);
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap().to_str().unwrap();
        if !name.ends_with(".rs") || name.ends_with("_test.rs") {
            continue;
        }
        let file = path.strip_prefix(repo).unwrap().to_str().unwrap();
        let src = fs::read_to_string(&path).unwrap();
        for (i, line) in src.lines().enumerate() {
            let Some((field, ty)) = line.trim().split_once(": ") else {
                continue;
            };
            // Past any visibility, e.g. `pub(crate) `.
            let field = match field.strip_prefix("pub") {
                Some(rest) => rest.split_once(' ').map_or(rest, |(_, field)| field),
                None => field,
            };
            let is_field = field.chars().all(|c| c.is_alphanumeric() || c == '_');
            let needs_mutant =
                FIELD_TYPES.iter().any(|t| ty.starts_with(t)) && !ty.starts_with(MARKER);
            if is_field && needs_mutant && !replaced.contains(&(file, i + 1)) {
                missing.push(format!("{file}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    missing
}

/// Every file under `dir`, skipping the entries of `dir` itself named in
/// `skip`.
fn walk(dir: &Path, skip: &[&str]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if skip.iter().any(|name| path.file_name().unwrap() == *name) {
            continue;
        }
        if path.is_dir() {
            files.extend(walk(&path, &[]));
        } else {
            files.push(path);
        }
    }
    files
}

fn main() -> ExitCode {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("miri_mutants");
    let crate_dir = work.join("crate");
    if crate_dir.exists() {
        fs::remove_dir_all(&crate_dir).unwrap();
    }
    for file in walk(repo, &["target", ".git", ".bin"]) {
        let copy = crate_dir.join(file.strip_prefix(repo).unwrap());
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::copy(&file, &copy).unwrap();
    }
    // A feature only the copy has, which gives its builds their own hashes in
    // the shared target directory. Otherwise the last mutant's build, if a run
    // stops before reverting it, would pass for the real crate's.
    let manifest = crate_dir.join("Cargo.toml");
    let features = "\n[features]\ndefault = [\"mutant\"]\nmutant = []\n";
    let toml = fs::read_to_string(&manifest).unwrap() + features;
    fs::write(&manifest, toml).unwrap();

    let mut failures = Vec::new();
    for mutant in MUTANTS {
        if let Some(why) = check(&work, mutant) {
            failures.push(format!("{} ({why})", mutant.name));
        }
    }
    let killed = MUTANTS.len() - failures.len();

    let missing = uncovered(repo);
    if !missing.is_empty() {
        println!("\nFields no mutant replaces:");
        for at in &missing {
            println!("  {at}");
        }
        failures.push("coverage".to_string());
    }

    println!("\n{killed} killed, {} not", failures.len());
    if failures.is_empty() {
        return ExitCode::SUCCESS;
    }
    for failure in &failures {
        println!("  {failure}");
    }
    ExitCode::FAILURE
}
