//! The newest benchmark record must be the current version's, so a version
//! bump and its benchmark record land in the same commit.
//! Not under Miri, whose isolation blocks reading the records.

#![cfg(not(miri))]

use std::fs;
use std::path::Path;

fn parse_version(file_name: &str) -> [u64; 3] {
    let parts: Option<Vec<u64>> = file_name
        .strip_prefix("bench-")
        .and_then(|rest| rest.strip_suffix(".txt"))
        .and_then(|version| version.split('_').map(|part| part.parse().ok()).collect());
    let version: Option<[u64; 3]> = parts.and_then(|parts| parts.try_into().ok());
    version.unwrap_or_else(|| panic!("{file_name} isn't named bench-X_Y_Z.txt"))
}

#[test]
fn newest_bench_record_is_the_current_version() {
    let records = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/records");
    let newest = fs::read_dir(records)
        .unwrap()
        .map(|entry| parse_version(entry.unwrap().file_name().to_str().unwrap()))
        .max()
        .unwrap();
    let current_version = env!("CARGO_PKG_VERSION").replace('.', "_");
    let current_record = format!("bench-{current_version}.txt");
    assert_eq!(
        newest,
        parse_version(&current_record),
        "add benches/records/{current_record} in the commit that bumps the crate version, and no sooner"
    );
    assert!(
        include_str!("../benches/README.md").contains(&current_record),
        "benches/README.md should show the results in {current_record}"
    );
}
