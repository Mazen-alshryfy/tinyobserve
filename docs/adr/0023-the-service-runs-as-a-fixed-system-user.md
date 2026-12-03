# The service runs as a fixed system user that reads /etc directly

Supersedes point 3 of ADR 0012 and point 5 of ADR 0021, and amends points 1, 2 and 4 of ADR 0012 (story #218). Amended by ADR 0024.

The Debian package installs a system user, and the unit reads `/etc/tinyobserve` as that user. No root step runs at start or reload.

1. **Identity.** `postinst` runs `getent passwd tinyobserve || useradd --system --user-group --home-dir /var/lib/tinyobserve --no-create-home --shell /usr/sbin/nologin --comment tinyobserve tinyobserve`. The unit sets `User=tinyobserve` and `Group=tinyobserve` and has no `DynamicUser`. `PrivateTmp=yes` and `RemoveIPC=yes` are set explicitly, because `DynamicUser` implied them. The rest of the sandbox of ADR 0012 is unchanged. `StateDirectory=tinyobserve` gives a real `/var/lib/tinyobserve`, mode 0700, owned by the user.
2. **Modes.** On every configure, `postinst` sets `/etc/tinyobserve` to `root:tinyobserve` 0750 and `config.toml` to `root:tinyobserve` 0640. It also creates `/etc/tinyobserve/dashboards` as `root:tinyobserve` 0750 with `install -d`. It never recurses into that directory. Operators keep their dashboard files at `root:tinyobserve` 0640. Root owns everything under `/etc/tinyobserve`, so the service can read it and cannot change it.
3. **Reading in place.** `ExecStart` is `/usr/bin/tinyobserve --config /etc/tinyobserve/config.toml`. The unit has no `RuntimeDirectory` and no `ExecStartPre`. Errors name the real path under `/etc/tinyobserve`. The loader reads only top-level, non-hidden `*.toml` files in `dashboards` and follows symlinks. A file the service cannot read fails the start. On reload, such a file keeps the previous set (ADR 0018). A symlink into a directory the service cannot enter is skipped without an error.
4. **The reload signal.** `ExecReload` is `/bin/kill -HUP $MAINPID`, so only the main process gets SIGHUP. (ADR 0024 adds a check before the signal.) The package depends on `procps` for `kill`, and on `passwd` for `useradd`.
5. **No upgrade path.** Versions with the dynamic user (0.6.0 and earlier) cannot be upgraded in place. The project is pre-v1, so this is a decision of the product owner. NSS still resolves the dynamic user of a running 0.6 install, so `useradd` is skipped and the service cannot start. The operator backs up the config and the dashboard files, runs `apt purge tinyobserve`, installs the new package and restores the files with the new owner and modes. Stored data is not carried over, because purge deletes it. `docs/install.md` has the steps.

Consequences:

- A compromised service can no longer plant a symlink in a directory that root writes to. Root writes nothing at start or reload.
- The service user can read the config, so the tokens are readable by that user and by root only.
- `postinst` trusts the layout under `/etc/tinyobserve`, because only root writes `/etc`.
- Purge removes `/etc/tinyobserve` and `/var/lib/tinyobserve` and keeps the system user, as Debian packages do.
- A change to an environment variable still needs a restart, because a reload only rereads the files.
- A manual install creates the user and sets the same owners and modes.

## Considered Options

- **`DynamicUser` with a root copy into `/run` (ADR 0012 and PR #246)**: rejected. Root writes into a runtime directory that the service user owns, so a compromised service can plant symlinks there, which ADR 0021 accepted. Renaming into place fails with `EXDEV`, because `+` hooks run in the mount namespace of the unit, where `/run/tinyobserve` is a bind mount. A workaround needed `nsenter` into the namespace of PID 1, plus `perl` and `setpriv`.
- **`DynamicUser=yes` with `User=` naming a sysusers account**: it works on systemd 247 and 255, which use the static account and keep the implied sandbox. Rejected in favour of the usual fixed-user layout of other packages, such as Vector, with the protections set explicitly.
- **`LoadCredential`**: rejected for the reason in ADR 0012.
- **`BindReadOnlyPaths`**: rejected. The file modes still need a group that the service is in.
- **A validate step before reload**: not taken. (ADR 0024 takes it.) tinyobserve has no validate command, and a failed reload keeps the previous config.
