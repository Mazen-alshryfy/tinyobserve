# CI fails when line coverage drops below a floor

Amended by ADR 0027: coverage merges the default, `--no-default-features` and `fault-injection` runs, test servers stop on SIGTERM, and the floor is 96%.

Nothing measured test coverage, so it could fall without anyone noticing. The product owner wants CI to fail when it drops.

1. **Tool and scope.** `cargo-llvm-cov` 0.9.0 runs the unit and integration tests of the whole workspace with default features. One CI job, `coverage`, runs `scripts/coverage.sh`. It is separate from the `check` matrix.
2. **Floor.** The floor is the `floor` variable in `scripts/coverage.sh`. It is 95%. Main measured 96.34%, and the margin of 1 to 2 points absorbs run-to-run jitter. The floor only goes up: raise it when coverage rises, never lower it to let a change pass.
3. **Message.** The script compares the unrounded line percentage with the floor. On failure it prints both values and exits 1. It also writes them to the job summary.
4. **Install.** CI installs the tool with `taiki-e/install-action`, pinned by commit SHA. The action verifies checksums, and `fallback: none` stops it from building the tool from source. A local run needs a one-time `rustup component add llvm-tools` and `cargo install --locked cargo-llvm-cov@0.9.0`.

## Costs

- The integration tests stop most server children with SIGKILL. Those children write no profile, so the server code they reach is undercounted.
- Builds with `fault-injection` or `--no-default-features` are not measured.
- One more pinned action needs updates.

## Considered Options

- **A container image**: rejected. No maintained upstream image ships `cargo-llvm-cov` with `llvm-tools`. A stock Rust image would install the tool and rebuild cold on every run, and it would leave root-owned files in `target/`.
- **`--fail-under-lines` alone**: rejected. Its failure message omits the floor.
- **Per-crate floors**: out of scope.
