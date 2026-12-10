# Save format

A save is one SQLite database, `save.db`. It holds any number of resolutions, the named chain maps
and homotopies between them, and their secondary lifts. The authoritative definition of the tables
is `DDL` in `src/save/schema.rs`; this file explains how to read them.

## Writers

Exactly one process writes a save. A job that opens `save.db` directly takes SQLite's exclusive
lock for as long as it runs, so a second job is refused rather than allowed to share the file:
locking a file across the nodes of a network filesystem cannot be relied on, and one torn page can
make the whole database unreadable. Jobs that must share a save go through a server instead
(`examples/save_server.rs`): it holds the file and announces itself in `save.db.addr`, which
names its address and a token and is readable only by its owner. A job that opens the save while
the announcement names a live server sends every statement there; each request is one transaction,
so concurrent jobs interleave by whole bidegrees. If the server goes away, jobs retry until one
announces itself again, and an announcement nobody answers is ignored.

Each job queues its writes and commits them at least every `COMMIT_INTERVAL` (`src/save/queue.rs`).
Everything a resolution step writes commits in one transaction, so a crash loses at most one commit
interval of work and never leaves part of a bidegree.

The lock also keeps other readers out, `sqlite3` included, while a job or server holds the file.
Copy a save only when nothing holds it; copying it mid-write captures a half-written transaction.

## Identity

`complexes` has one row per resolution, identified by `kind` (`standard`, `standard_unstable` or
`nassau`, the algorithm that produced it) and `spec`, the module spec JSON (`null` for a complex
built in code). Reopening a complex over a different algebra is an error. `maps` has one row per named chain map or homotopy,
identified by its source complex and name; `map_provenance` records how a map was built, and
reopening a map with a different provenance or shift is an error.

## Rows

Everything else hangs off a generator `(n, s, idx)`:

| Table | Holds |
| --- | --- |
| `bidegrees` | one row per resolution step done, with its number of generators |
| `generators` | the differential of each generator |
| `augmentations` | the chain map to the resolved complex, for standard resolutions |
| `kernels` | scratch needed to resume a standard resolution |
| `quasi_inverses` | optional cached quasi-inverses, per bidegree |
| `map_values` | the value of a map or homotopy on each source generator |
| `secondary_*` | secondary lifts of a complex (`map = 0`) or of a map |

A row in `bidegrees` is the only explicit completion marker, because zero generators is a real
answer. Any other kind is complete at a bidegree when it has a row for each generator there.

## Encoding

Vectors are `FpVector::to_bytes`: little-endian `u64` limbs. Each vector row records its length in
`dim`, so a row decodes with only the prime (from `complexes`) and `dim`. Blobs are stored raw when
`codec` is 0 and zstd-compressed when it is 1; `crc` is the CRC-32C of the decoded bytes and is
checked on every read.

Kernels and the standard quasi-inverses are `bitcode` serializations of `Subspace` and
`QuasiInverse`. Nassau quasi-inverses are a command stream described in `src/save/nassau_qi.rs`.
Secondary composites are `SecondaryComposite::to_bytes`.

## Python

The standard library reads a save that no job is writing:

```python
import sqlite3
db = sqlite3.connect("file:save.db?mode=ro", uri=True)
for n, s, num_gens in db.execute(
    "SELECT n, s, num_gens FROM bidegrees WHERE complex = 1 ORDER BY s, n"
):
    ...
```
