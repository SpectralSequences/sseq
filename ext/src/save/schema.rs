//! The tables of a save database.

use rusqlite::Connection;

/// Bumped on any change a reader of an older version would misread.
pub const FORMAT_VERSION: i64 = 1;

/// How vector blobs are laid out, recorded so that other tools can decode rows with only `p` and
/// `dim`.
const VECTOR_ENCODING: &str = "FpVector::to_bytes: little-endian u64 limbs";

/// The chain-level tables.
///
/// Every value hangs off a generator `(n, s, idx)` of a complex. Only `bidegrees` records
/// completion, because zero generators is a real answer; a per-generator kind is complete at a
/// bidegree when it has a row for every generator there, and each bidegree is written in one
/// transaction. Vector blobs carry their own `dim`, because the target dimension depends on how
/// far the target was resolved when the row was written. `codec` is 0 for raw bytes and 1 for
/// zstd; `crc` is the crc32c of the decoded bytes.
const DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY,
  started INT NOT NULL,              -- unix seconds
  host TEXT,
  pid INT,
  argv TEXT
);

-- One resolution. `spec` is the module spec JSON (`null` for a complex built in code) and is
-- the identity; the algebra fields guard against reopening it over a different basis.
CREATE TABLE IF NOT EXISTS complexes (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('standard', 'standard_unstable', 'nassau')),
  spec TEXT NOT NULL,
  algebra_prefix TEXT NOT NULL,
  prime INT NOT NULL,
  algebra_magic INT NOT NULL,
  name TEXT,
  UNIQUE (kind, spec)
);

-- A row means the resolution step at (n, s) is done and added `num_gens` generators.
CREATE TABLE IF NOT EXISTS bidegrees (
  complex INT NOT NULL REFERENCES complexes,
  n INT NOT NULL, s INT NOT NULL,
  num_gens INT NOT NULL,
  run INT NOT NULL REFERENCES runs,
  PRIMARY KEY (complex, n, s)
) WITHOUT ROWID;

-- The differential of each generator.
CREATE TABLE IF NOT EXISTS generators (
  complex INT NOT NULL, n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  dim INT NOT NULL, codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (complex, n, s, idx),
  FOREIGN KEY (complex, n, s) REFERENCES bidegrees
);

-- The augmentation of each generator, for resolutions whose chain map to the target complex is
-- not determined by the differential.
CREATE TABLE IF NOT EXISTS augmentations (
  complex INT NOT NULL, n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  dim INT NOT NULL, codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (complex, n, s, idx),
  FOREIGN KEY (complex, n, s) REFERENCES bidegrees
);

-- Resume scratch: the kernel at (n, s), deleted once the step above it is written.
CREATE TABLE IF NOT EXISTS kernels (
  complex INT NOT NULL REFERENCES complexes, n INT NOT NULL, s INT NOT NULL,
  codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  PRIMARY KEY (complex, n, s)
);

-- Optional cache. 'res' and 'augmentation' are bitcode `QuasiInverse`s; 'nassau' is a Nassau
-- command stream (see `NassauQiWriter`).
CREATE TABLE IF NOT EXISTS quasi_inverses (
  complex INT NOT NULL REFERENCES complexes,
  kind TEXT NOT NULL CHECK (kind IN ('res', 'augmentation', 'nassau')),
  n INT NOT NULL, s INT NOT NULL,
  codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  PRIMARY KEY (complex, kind, n, s)
);

-- A named chain map out of a complex, or a chain homotopy between two of them. Map id 0 is
-- reserved for the complex itself in the secondary tables. `target` is NULL when the target is
-- not in this save.
CREATE TABLE IF NOT EXISTS maps (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('chain_map', 'chain_homotopy')),
  source INT NOT NULL REFERENCES complexes,
  target INT REFERENCES complexes,
  shift_n INT NOT NULL, shift_s INT NOT NULL,
  name TEXT NOT NULL,
  left INT REFERENCES maps, right INT REFERENCES maps,
  run INT REFERENCES runs,           -- the run that opened it last
  UNIQUE (source, name),
  UNIQUE (left, right),
  CHECK (id > 0)
);

-- How a map was built; reopening a map with a different provenance is an error. 'raw' means
-- unknown (converted from a format that did not record it) and matches anything.
CREATE TABLE IF NOT EXISTS map_provenance (
  map INT PRIMARY KEY REFERENCES maps,
  how TEXT NOT NULL CHECK (how IN ('class', 'module_hom', 'raw')),
  payload BLOB
);

-- f(g) for a chain map, h(g) for a homotopy; (n, s, idx) is the source generator.
CREATE TABLE IF NOT EXISTS map_values (
  map INT NOT NULL REFERENCES maps,
  n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  dim INT NOT NULL, codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (map, n, s, idx)
);

-- Secondary lifts of a complex (map = 0) or of a map, keyed by source generator.
CREATE TABLE IF NOT EXISTS secondary_composite (
  complex INT NOT NULL REFERENCES complexes, map INT NOT NULL,
  n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (complex, map, n, s, idx)
);
CREATE TABLE IF NOT EXISTS secondary_intermediate (
  complex INT NOT NULL REFERENCES complexes, map INT NOT NULL,
  n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  dim INT NOT NULL, codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (complex, map, n, s, idx)
);
CREATE TABLE IF NOT EXISTS secondary_homotopy (
  complex INT NOT NULL REFERENCES complexes, map INT NOT NULL,
  n INT NOT NULL, s INT NOT NULL, idx INT NOT NULL,
  dim INT NOT NULL, codec INT NOT NULL, data BLOB NOT NULL, crc INT NOT NULL,
  UNIQUE (complex, map, n, s, idx)
);

CREATE VIEW IF NOT EXISTS generator_chart AS
  SELECT c.id AS complex, c.name, c.kind, b.n, b.s, b.num_gens
  FROM bidegrees b JOIN complexes c ON c.id = b.complex;
";

/// Create any missing tables and check the format version.
pub fn init(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(DDL)?;
    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'format_version'",
            [],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    match version {
        None => {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('format_version', ?1), ('vector_encoding', \
                 ?2)",
                (FORMAT_VERSION.to_string(), VECTOR_ENCODING),
            )?;
        }
        Some(v) => anyhow::ensure!(
            v == FORMAT_VERSION.to_string(),
            "Save database has format version {v}; this build reads version {FORMAT_VERSION}"
        ),
    }
    Ok(())
}
