# A retried Batch is stored once, by a content key kept in each day file

A Batch that spans several UTC days commits one day file at a time, and a collector retries a Batch after a failure or a lost 200. Each day file therefore records which parts of a Batch it already holds, in the same transaction as the rows, so a retry stores each row once. This covers logs, metrics and traces, which share one write path. Reads are untouched.

1. **A `batches` table in every day file.** It is `batches(key INTEGER PRIMARY KEY) STRICT`, created when a day file is opened for writing. An older day file gets the table on its next write.
2. **A content key per day file.** For the rows a Batch puts in one day file, the writer folds every bound parameter into an FNV-1a 64 hash: the statement index, the parameter count, then for each parameter a type tag and its value, with text and blobs prefixed by their length. The statement index and tag make a NULL, an empty blob and an empty text hash differently, and the length prefix keeps two splits of the same bytes apart.
3. **Rows and key commit together.** After the rows, the writer runs `INSERT OR IGNORE INTO batches(key)` in the same transaction. If the key was already there, the transaction is rolled back and the day file is left as it was. Otherwise it commits.
4. **A retry skips what is committed.** After a failure part way through a multi-day Batch, the retry finds its key in the days that committed and rolls those back, then stores the days that did not.

Consequences:

- The key depends on content only. Byte-identical rows sent again to the same day file are dropped, in a single-day Batch too and from a different client. Rows that differ in time, observed time, body, attributes or resource are kept.
- A record with no `time` and no `observed_time` gets the receipt time in Ingest. That time differs on every request, so a retry of such a record is stored twice. This is a known ceiling. A fix needs a request identity to reach the storage port.
- Two different Batch parts with the same 64-bit key lose the second one without an error. We accept that at 64 bits, as ADR 0005 does for a Series id.
- The table stays small. Retention deletes whole files (ADR 0011), and a file holds one 8-byte key per Batch part.
- A retry redoes the insert work and then rolls it back. The cost is bounded by the size cap of a Batch.
- WAL with `synchronous=FULL` makes the rows and the key atomic in one file. It cannot tell that two requests are the same Batch. Only the content key does.

## Considered Options

- **`ATTACH` all day files and commit them in one transaction**: rejected. In WAL mode, a transaction over attached files is atomic per file, not across files. `SQLITE_MAX_ATTACHED` is 10 by default, so a Batch over more than 10 days could not be written.
- **A key taken from the request body**: rejected. It changes the storage port, and it merges two senders that send the same body without timestamps.
- **One key for the whole Batch**: rejected. It needs a pass over the Batch before any write, and rows with a receipt time defeat it for every day.
