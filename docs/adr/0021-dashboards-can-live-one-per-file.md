# Dashboards can live one per file in a dashboards directory

Amends ADR 0018 and ADR 0012. `config.toml` grows with every Dashboard, so a Dashboard can also live in its own file (story #213). `[[dashboards]]` in the config file keeps working.

1. **The directory.** `Config::load` reads the optional `dashboards` directory next to the config file. There is no setting for it. A missing directory means no files.
2. **The files.** Each `*.toml` file is one Dashboard (a symlink to a file is followed), named after the file stem. The file holds `title`, `range`, `[variable]` and `[[panels]]` at the top level. A `name` key or a `[[dashboards]]` wrapper is refused. Other files, hidden files and subdirectories are ignored.
3. **Order and names.** The Dashboards of `config.toml` come first, then the files by name. A name used twice is refused, and the message names both places.
4. **All or nothing.** Every file is validated with the config. On reload, any error in the config or in a file keeps the previous Monitors and Dashboards (ADR 0018) and logs the error, which names the file.
5. **The unit.** The dynamic user cannot read `/etc` (ADR 0012), so `ExecStartPre=+` and `ExecReload=+` run a short script as root. Root builds `config.toml` (mode 0444) and, if `/etc/tinyobserve/dashboards` exists, a copy of that directory in a fresh `mktemp -d` directory that only root can reach. The copy has mode 0555 for the directory and 0444 for each non-hidden `*.toml` file, following symlinks to files like the loader does. Root gives the staged dashboards copy to the service user. Root then moves each copy into `/run/tinyobserve` with `rename(2)`, called through `perl`, because `mv` can fall back to copy and delete. The script runs in the host mount namespace through `nsenter`, because the unit's own namespace bind-mounts `/run/tinyobserve`, and `rename(2)` fails across mounts. The service user, through `setpriv`, deletes the old dashboards copy: it opens the copy without following links, makes it writable, and removes it. Root never writes, deletes or changes a path inside `/run/tinyobserve`. Any failure fails the start or reload before the SIGHUP. `config.toml` may already be replaced at that point. Only root can write the source directory. The Debian package does not ship the directory.

Consequences:

- Errors name the copy under `/run/tinyobserve/dashboards`. The operator fixes the file with the same name in `/etc/tinyobserve/dashboards`.
- A link planted in `/run/tinyobserve` is replaced by the rename, not followed. The service user's rights delete the old dashboards copy, so a planted link reaches nothing the service could not already change (issue #218).
- Anything else the service plants fails the start or reload before the SIGHUP.
- The dashboards copy belongs to the service user. `config.toml` stays owned by root, so the service cannot rewrite it in place.
- A copy made by an older unit belongs to root, and the service user cannot delete it. After refreshing the unit, restart once instead of reloading.
- An older unit does not copy the directory, so an upgrade must refresh the unit.

Non-goals: subdirectories, formats other than TOML, and Monitors in files.

## Considered Options

- **A `dashboards_dir` setting**: rejected. A fixed place next to the config file needs no setting, and the unit needs a fixed path to copy.
- **A `name` key in the file**: rejected. A second source for the name allows a mismatch with the file name.
- **`BindReadOnlyPaths` instead of a copy**: rejected. The file modes would depend on the operator's umask, and the dynamic user could not read files that are not world readable.
- **`mv` with a same-device check**: rejected. `mv` can fall back to copy and delete, and `mv --no-copy` and `mv --exchange` are too new for Debian 11.
- **Root moves the old `dashboards` aside and deletes it**: rejected. The service may still hold the tree open and change it during the delete.
- **Per-file partial reload**: rejected. It breaks the all-or-nothing reload of ADR 0018.
