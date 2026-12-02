#! /bin/bash

# Need to escape quotes when calling here to make sure they are retained.
echo_and_run() {
    echo "
!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!
$*
!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!
"
    eval $*  # Use eval to handle strings (Eg RUSTFLAGS=\"--cfg=loom\")
}


# Tooling prerequisites. Cargo subcommands (udeps, outdated, audit) are pinned
# in Cargo.toml under [package.metadata.bin] and run via cargo-run-bin aliases
# in .cargo/config.toml; they're built into .bin/ on first use.
echo_and_run cargo install --locked cargo-run-bin
echo_and_run rustup component add --toolchain nightly rust-src miri clippy

echo_and_run cargo clean

echo_and_run cargo +nightly udeps --all-targets
echo_and_run cargo update
echo_and_run cargo outdated
echo_and_run cargo audit
echo_and_run cargo tree --duplicate

echo_and_run cargo +nightly clippy --all-targets

echo_and_run cargo clean

echo_and_run cargo test --quiet

echo_and_run RUSTFLAGS=\"--cfg loom\" cargo +nightly test --test loom \
    --release --quiet

# Check that the loom models fail on known bugs, not just pass on the real code.
echo_and_run tests/loom_mutants.py

# tsan requires all libraries to be built with instrumentation, including std,
# not just the local crate.
echo_and_run RUSTFLAGS=\"-Zsanitizer=thread -g\" cargo +nightly bench \
    -Z build-std --quiet --target x86_64-unknown-linux-gnu

echo_and_run RUSTFLAGS=-Zsanitizer=thread RUSTDOCFLAGS=-Zsanitizer=thread \
    cargo +nightly test -Z build-std --target x86_64-unknown-linux-gnu

echo_and_run RUSTFLAGS=-Zsanitizer=address RUSTDOCFLAGS=-Zsanitizer=address \
    cargo +nightly test -Z build-std --target x86_64-unknown-linux-gnu

# Miri specifies the crate should be cleaned beforehand.
echo_and_run cargo clean
echo_and_run cargo +nightly miri test --quiet

# Check that the stress test fails under Miri on known Undefined Behavior.
echo_and_run tests/miri_mutants.py

echo_and_run cargo bench --quiet