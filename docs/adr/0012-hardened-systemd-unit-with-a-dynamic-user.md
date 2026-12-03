# The service runs as a dynamic user in a hardened systemd unit

Amended by ADR 0021: root also copies the `dashboards` directory into the runtime directory.
Amended by ADR 0023: a fixed `tinyobserve` user reads `/etc/tinyobserve` directly.

The Debian package installs `deploy/tinyobserve.service`. The unit runs tinyobserve with no fixed account and as little access as it needs. tinyobserve has no TLS, so the example config listens on loopback only.

1. **Identity and state.** Amended by ADR 0023: a fixed `tinyobserve` user replaces `DynamicUser`. `DynamicUser=yes` gives the process a transient user. `StateDirectory=tinyobserve` with `StateDirectoryMode=0700` is its data directory, and `UMask=0077` keeps every file it creates private.
2. **The config file.** Amended by ADR 0023: the file is mode 0640 in a 0750 directory, both `root:tinyobserve`. `/etc/tinyobserve/config.toml` is mode 0600 in a 0700 directory, because it holds the tokens. The package sets both, and `postinst` generates the two tokens on a fresh install.
3. **The copy.** **Superseded by ADR 0023.** The dynamic user cannot read `/etc/tinyobserve`. `ExecStartPre=+` and `ExecReload=+` run `install -m 0444` as root, without the sandbox, and copy the file into `RuntimeDirectory=tinyobserve` (mode 0700). `ExecStart` reads that copy. The reload copies again before it sends SIGHUP, so a reload rereads the real file.
4. **The reload signal.** Amended by ADR 0023: `ExecReload` runs `/bin/kill -HUP $MAINPID`. `ExecReload` runs `systemctl kill --signal=HUP --kill-whom=main`, so only the main process gets SIGHUP.
5. **Restart.** `Restart=on-failure` with `RestartSec=5s`, see ADR 0010. The unit comment says it must not become `on-abnormal`.
6. **Memory.** `MemoryMax=256M` is a starting point and has not been load tested.
7. **Sandbox.** The unit sets `ProtectSystem=strict`, `NoNewPrivileges`, an empty `CapabilityBoundingSet`, `PrivateDevices`, `PrivateUsers`, `ProtectHome`, `ProtectClock`, `ProtectHostname`, `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectProc=invisible`, `ProcSubset=pid`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`, `RestrictNamespaces`, `RestrictRealtime`, `RestrictSUIDSGID`, `LockPersonality`, `MemoryDenyWriteExecute`, `SystemCallArchitectures=native` and a `SystemCallFilter` of `@system-service` without `@privileged`, which fails with `EPERM`.

Consequences:

- A change to an environment variable needs a restart, because a reload only rereads the config file.
- Superseded by ADR 0023: a manual install must refresh the unit file and run `systemctl daemon-reload`, or `reload` does not copy the config.

## Considered Options

- **`LoadCredential`**: rejected. A reload must reread the real file, and a credential copy goes stale.
- **`Restart=on-abnormal`**: rejected. A dead storage writer exits with status 1, which it does not restart.
