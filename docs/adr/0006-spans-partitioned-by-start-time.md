# Spans are partitioned by the UTC day of their start time

A Span goes into the traces day file of the UTC day its start time falls in. Each file has a `spans` table with one row per Span and a single index, on `trace_id`. Attributes are stored but not indexed, because they have high cardinality (`client.address` is one example) and an index would grow with every distinct value and slow every write. Resource attributes are repeated in each row, as they are for logs, so a day file stands alone. Events and links are blobs in the OTLP layout, empty when the Span has none.

Consequences:

- A Trace whose spans start on different UTC days is split across day files. A single span that crosses midnight stays in one file. Reading it is one indexed lookup per day file.
- The days of a Trace are not known in advance, so a read must look in every day file that exists.
- Retention and the disk cap need no extra step, and no state is shared between files.
- Once an older day is deleted, part of a Trace can be left. Reads of a Trace, and any later feature built on them, must tolerate a missing parent Span.
- A trace search filtered by Span attribute decodes the attributes of each Span it examines. The search budget bounds that work, not an index.

## Considered Options

- **Partition by the first Span seen for each Trace**: rejected. It needs state kept across Batches.
- **A global trace index database**: rejected. A commit that spans it and the day files is not atomic, and it needs garbage collection.
- **Indexing Span attributes**: rejected. The index grows with each distinct value and costs writes.
