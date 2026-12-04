# Coverage merges the no-default-features and fault-injection runs

Amends points 1 and 2 of ADR 0025. The coverage job no longer measures default features only, and the floor is higher.

ADR 0025 measured default features only, and the integration tests stopped most server children with SIGKILL, so those children wrote no profile. Both are listed under its Costs.

1. **Merged runs.** `scripts/coverage.sh` cleans old profiles. It runs the default workspace tests, `-p tinyobserve --no-default-features`, and `-p tinyobserve --features fault-injection --test ingest --test alerting`, all without a report. It then prints the merged report and checks the floor against its line coverage. The runs mirror the Gate's test commands.
2. **Graceful stop.** The test guard for a server child sends SIGTERM and waits up to five seconds before SIGKILL. The server exits through main and writes its profile. Tests that restart a server after a crash still kill it with SIGKILL.
3. **Floor.** The floor is 96%. Main measured 96.34% before this change and the merged run measures 97.43%.

## Costs

- The coverage job builds and runs two more test sets.
- A test that fails while its server hangs waits up to five seconds more.

## Considered Options

- **Running the whole crate with `fault-injection`**: rejected. Only the ingest and alerting tests reach fault-injection code, and the rest repeats the default tests.
- **Only `--test search` for `--no-default-features`**: rejected. It drifts from the Gate.
