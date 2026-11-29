# Monitors and Connectors are defined in a config file, not in the UI

Monitors and Connectors live in a TOML file that is versioned in git and reloaded on `SIGHUP`. The UI shows them and their Alert states, but does not edit them. This avoids a write API, editing forms and backups of definitions. It keeps changes reviewable, at the cost of a commit to tune a threshold. Connector secrets are referenced from environment variables, so the file is safe to commit.

## Considered Options

- **Edit in the UI, stored in SQLite** (Datadog style): rejected for now. It adds a CRUD API, forms and validation, and turns the database into the only copy of the definitions.
