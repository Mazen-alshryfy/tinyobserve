# Monitors and Connectors are defined in a config file, not in the UI

Monitors and Connectors live in the TOML config file, with the other settings, and are reloaded on `SIGHUP`. The API does not edit them. For now Monitors and Alert states are shown through the API only (`POST /api/alerts`, ADR 0008). A web page is planned with the UI rebuild (#87). This avoids a write API, editing forms and backups of definitions. It keeps every change in one file, at the cost of editing the file to tune a threshold. Connector secrets stay in environment variables, but the full config file also holds the ingest and API tokens, so keep the file out of version control, or strip the tokens first.

`SIGHUP` rereads and validates the whole file but applies only `[alerting]` and `[[dashboards]]`. If any section is invalid, the running Monitors, Connectors and Dashboards stay. The other sections and the environment variables need a restart.

## Considered Options

- **Edit in the UI, stored in SQLite** (Datadog style): rejected for now. It adds a CRUD API, forms and validation, and turns the database into the only copy of the definitions.
