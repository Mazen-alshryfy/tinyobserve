# Reload checks the config before signalling

Amends point 4 of ADR 0023 and reverses its considered option "A validate step before reload" (story #259).

Note: the `--check` line now also counts Dashboards: `config ok (monitors: N, connectors: M, dashboards: K)`.

`systemctl reload tinyobserve` fails when the new config is invalid, and the service keeps its old config.

1. **Two commands.** The unit has two `ExecReload` lines, in this order: `/usr/bin/tinyobserve --check --config /etc/tinyobserve/config.toml`, then `/bin/kill -HUP $MAINPID`. systemd stops at the first command that fails, so a bad config fails the reload job and no SIGHUP is sent.
2. **The same loader.** `--check` calls the `Config::load` that a reload calls, so both accept and reject the same files. It prints `config ok (monitors: N, connectors: M)` and exits 0, or prints `error: ` followed by the reason and exits 1. A wrong command line prints the usage and exits 2.
3. **Same user and sandbox.** The check runs as the service user in the same sandbox, so it reads what the service reads (ADR 0023). It starts no runtime, opens no storage and binds no socket.

Consequences:

- `systemctl` only says that the job failed. The reason goes to `systemctl status` and the journal.
- The check reads the environment of the unit at reload time, and the running service keeps the environment it started with. After a change to an environment variable, restart instead of reloading.
- A file can change between the check and the signal. The reload in the process still rejects it and keeps the old config, but `systemctl reload` has already exited 0.
- An operator can run the same check by hand as the service user before a reload.

## Considered Options

- **Only the in-process reload (ADR 0023)**: rejected. `systemctl reload` exited 0 on an invalid file, and the error was visible only in the journal.
- **Signal first, then wait for the result**: rejected. The reload has no reply channel, and a wait would need a timeout and a log parser.
