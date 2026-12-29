//! Derive requirements from the checked-in DDL once, so a schema edit cannot
//! leave a second list behind. Extra fields and plugin tables are allowed.
use std::collections::BTreeSet;
use std::sync::OnceLock;

use crate::{Connection, Error, Result};

type Features = BTreeSet<(String, String, String)>;

// Only inspect columns on contract tables. Extensions might require virtual
// table modules this build does not ship.
fn features(conn: &Connection, tables: &[String]) -> Result<Features> {
    // Released DDL and every supported migration install the same definitions.
    // A matching name alone cannot guarantee uniqueness or history invalidation.
    // Keep table definitions open to compatible additional fields.
    let mut objects = conn.prepare(
        "SELECT type, tbl_name, CASE WHEN type='table' THEN name ELSE name || ':' || replace(sql, char(13)||char(10), char(10)) END
         FROM main.sqlite_schema
         WHERE type IN ('table','view','trigger') OR
         (type='index' AND upper(sql) LIKE 'CREATE UNIQUE INDEX%')",
    )?;
    let mut found = objects
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Features>>()?;
    let mut fields = conn.prepare(
        "SELECT 'column', name || ':' || upper(type) || ':' || pk
           FROM pragma_table_info(?1,'main')
         UNION ALL
         SELECT 'mandatory', name FROM pragma_table_info(?1,'main')
          WHERE \"notnull\"=1 AND (dflt_value IS NULL OR upper(trim(dflt_value, ' ()'))='NULL')
         UNION ALL
         SELECT 'reference', \"from\" || ':' || \"table\" || ':' || \"to\" || ':' || on_delete
           FROM pragma_foreign_key_list(?1,'main')
         UNION ALL
         SELECT 'unique', group_concat(x.name, ',' ORDER BY x.seqno)
           FROM pragma_index_list(?1,'main') i JOIN pragma_index_info(i.name,'main') x
          WHERE i.origin='u' GROUP BY i.name",
    )?;
    for table in tables {
        let rows = fields.query_map([table], |r| Ok((r.get(0)?, table.clone(), r.get(1)?)))?;
        for row in rows {
            found.insert(row?);
        }
    }
    Ok(found)
}

struct Contract {
    tables: Vec<String>,
    required: Features,
}

fn contract() -> Result<Contract> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(crate::SCHEMA)?;
    let tables = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let required = features(&conn, &tables)?;
    Ok(Contract { tables, required })
}

pub(super) fn check(conn: &Connection) -> Result<()> {
    static CONTRACT: OnceLock<Contract> = OnceLock::new();
    if CONTRACT.get().is_none() {
        let _ = CONTRACT.set(contract()?);
    }
    let spec = CONTRACT.get().expect("initialized above");
    let actual = features(conn, &spec.tables)?;
    if let Some((kind, table, name)) = spec
        .required
        .difference(&actual)
        .find(|(kind, ..)| kind != "mandatory")
    {
        let field = name.split(':').next().unwrap_or_default();
        return Err(Error::Invalid(format!(
            "missing or incompatible {kind} {table}.{field}"
        )));
    }
    // Additional columns must allow an old writer to omit them on INSERT.
    if let Some((_, table, field)) = actual
        .difference(&spec.required)
        .find(|(kind, ..)| kind == "mandatory")
    {
        return Err(Error::Invalid(format!(
            "mandatory field without a default {table}.{field}"
        )));
    }
    crate::meta::validate_contract(conn)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejecting_pending_wal_does_not_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("origin.sqlite");
        let copy = dir.path().join("copy.sqlite");
        let wal = dir.path().join("copy.sqlite-wal");
        let w = crate::World::open(&path).unwrap();
        w.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA user_version={}",
            crate::SCHEMA_VERSION + 1
        ))
        .unwrap();
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(dir.path().join("origin.sqlite-wal"), &wal).unwrap();
        drop(w);
        let db = std::fs::read(&copy).unwrap();
        let journal = std::fs::read(&wal).unwrap();
        assert!(crate::check_file(&copy, None).is_err());
        assert!(crate::World::open_existing(&copy, None).is_err());
        assert_eq!(std::fs::read(copy).unwrap(), db);
        assert_eq!(std::fs::read(wal).unwrap(), journal);
    }
    #[test]
    fn incompatible_wal_is_unchanged_on_rejection() {
        for version in [crate::SCHEMA_VERSION - 1, crate::SCHEMA_VERSION + 1] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("incompatible.sqlite");
            let w = crate::World::open(&path).unwrap();
            w.execute_batch(&format!(
                "PRAGMA journal_mode=WAL; PRAGMA user_version={version}"
            ))
            .unwrap();
            drop(w);
            let before = std::fs::read(&path).unwrap();
            assert!(crate::World::open_existing(&path, None).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn current_version_requires_columns_keys_triggers_and_views_but_allows_extensions() {
        for change in [
            "ALTER TABLE message RENAME COLUMN reply_to TO other",
            "DROP TRIGGER history_insert",
            "DROP TRIGGER history_insert; CREATE TRIGGER history_insert AFTER INSERT ON message BEGIN SELECT 1; END",
            "DROP VIEW fact_channels; CREATE VIEW fact_channels AS SELECT 1",
            "DROP INDEX idx_channel_favorites; CREATE UNIQUE INDEX idx_channel_favorites ON channel(id)",
            "DROP VIEW fact_channels",
            "DROP INDEX idx_channel_favorites",
            "DROP TABLE picture; CREATE TABLE picture(hash TEXT, mime TEXT, bytes BLOB)",
            "ALTER TABLE message ADD COLUMN required TEXT NOT NULL",
            "PRAGMA user_version = -1",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("active.sqlite");
            let w = crate::World::open(&path).unwrap();
            w.execute_batch(
                "ALTER TABLE message ADD COLUMN future TEXT; ALTER TABLE message ADD COLUMN added TEXT NOT NULL DEFAULT 'ok'; CREATE TABLE extra(id INTEGER)",
            )
            .unwrap();
            crate::meta::probe(&w).unwrap();
            crate::check_file(&path, None).unwrap();
            w.execute_batch(change).unwrap();
            drop(w);
            let before = std::fs::read(&path).unwrap();
            assert!(crate::meta::peek(&path, None).is_err(), "{change}");
            assert!(crate::check_file(&path, None).is_err(), "{change}");
            assert!(
                crate::World::open_existing(&path, None).is_err(),
                "{change}"
            );
            assert_eq!(before, std::fs::read(&path).unwrap());
        }
    }
}
