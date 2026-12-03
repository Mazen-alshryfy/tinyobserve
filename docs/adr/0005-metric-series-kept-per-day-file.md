# Metric series are kept in each day file

Amended by ADR 0022: a Summary is a fourth Series kind, stored as one blob value.

A metric point needs a Series, which is its name, unit, kind, resource attributes and point attributes. Retention and the disk cap delete day files whole, so the Series must go with the points that use it. Each metrics day file holds its own `series` table and a `points` table. A series id is a 64-bit FNV-1a hash of the name, unit, kind, monotonic flag, temporality, resource attributes and point attributes, with attributes sorted by key so their order does not split a Series. The monotonic flag and the temporality live on the series row. A histogram value is one blob in the OTLP layout, and NaN is stored as NULL.

Consequences:

- Retention and the disk cap need no extra step, and no series is left behind.
- A Series is written once per day file, about 200 bytes each.
- The id is stable, so a later query can match a Series across days.
- Two different Series that hash to the same id would be mixed up. We accept that at 64 bits.
- A point whose kind, unit or temporality differs becomes a separate Series instead of being mislabelled.

## Considered Options

- **A global series database**: rejected. It needs garbage collection of series that no day file uses, and a commit that spans two files is not atomic.
- **Series fields repeated in every point**: rejected. It wastes disk.
