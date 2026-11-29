# Storage behind a port, SQLite first, own append-only engine later

Storage sits behind a port (hexagonal architecture) that speaks in append-only terms: append a batch, scan a time range with filters, drop a whole time partition. It never exposes SQL. The first adapter is SQLite through `rusqlite` (bundled), with one database file per signal per day, so retention deletes files instead of rows. The long-term adapter is our own append-only segment format with compaction, which will be pure Rust and tighter on disk.

## Considered Options

- **sqlx**: rejected. Its SQLite driver adds a worker thread and channel hop per connection, and its proc macros make builds slower. It brings no runtime gain because SQLite is synchronous.
- **libsql**: rejected. It is a C fork of SQLite, not a Rust rewrite, so it gives no footprint gain.
- **Turso's Rust rewrite (formerly Limbo)**: rejected for now. It is beta, and reliability comes before purity.
- **Parquet + DataFusion**: rejected. Query memory spikes do not fit in a 1 GB host.
