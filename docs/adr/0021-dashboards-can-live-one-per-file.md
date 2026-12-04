# Dashboards can live one per file in a dashboards directory

Amends ADR 0018 and ADR 0012. `config.toml` grows with every Dashboard, so a Dashboard can also live in its own file (story #213). `[[dashboards]]` in the config file keeps working.

Amended by ADR 0023: the service reads the dashboards directory in place.

1. **The directory.** `Config::load` reads the optional `dashboards` directory next to the config file. There is no setting for it. A missing directory means no files.
2. **The files.** Each `*.toml` file is one Dashboard (a symlink to a file is followed), named after the file stem. The file holds `title`, `range`, `[variable]` and `[[panels]]` at the top level. A `name` key or a `[[dashboards]]` wrapper is refused. Other files, hidden files and subdirectories are ignored.
3. **Order and names.** The Dashboards of `config.toml` come first, then the files by name. A name used twice is refused, and the message names both places.
4. **All or nothing.** Every file is validated with the config. On reload, any error in the config or in a file keeps the previous Monitors and Dashboards (ADR 0018) and logs the error, which names the file. A file the service cannot read is the exception: it is logged and skipped (story #260).
5. **The unit.** **Superseded by ADR 0023.** The dynamic user cannot read `/etc` (ADR 0012), so `ExecStartPre=+` and `ExecReload=+` also run a short script as root. It runs `rm -rf /run/tinyobserve/dashboards`, then, if `/etc/tinyobserve/dashboards` exists, `install -d -m 0555` for the directory and `install -m 0444 -T` for each non-hidden `*.toml` file, following symlinks to files like the loader does. Only root can write the source directory. The Debian package does not ship the directory.

Consequences:

- Superseded by ADR 0023: errors name the copy under `/run/tinyobserve/dashboards`. The operator fixes the file with the same name in `/etc/tinyobserve/dashboards`.
- Superseded by ADR 0023: `RuntimeDirectory` belongs to the service user, so a compromised service could replace `/run/tinyobserve/dashboards` with a symlink between the `rm` and the `install` that root runs. The copy of `config.toml` has the same exposure. We accept it.
- Superseded by ADR 0023: an older unit does not copy the directory, so an upgrade must refresh the unit.

Non-goals: subdirectories, formats other than TOML, and Monitors in files.

## Considered Options

- **A `dashboards_dir` setting**: rejected. A fixed place next to the config file needs no setting, and the unit needs a fixed path to copy.
- **A `name` key in the file**: rejected. A second source for the name allows a mismatch with the file name.
- **`BindReadOnlyPaths` instead of a copy**: rejected. The file modes would depend on the operator's umask, and the dynamic user could not read files that are not world readable.
- **Per-file partial reload**: rejected. It breaks the all-or-nothing reload of ADR 0018.
