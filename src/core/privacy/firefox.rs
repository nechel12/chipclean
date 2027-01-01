//! Transaction contract for a future supported Places database backend. Only
//! exercised against fixture-owned, standalone databases. Do not pass a live
//! browser profile: connection ownership alone is not a guard for WAL sidecars.
use anyhow::{Result, bail};
use rusqlite::{Connection, TransactionBehavior};

pub(super) fn clear_fixture_visits(conn: &mut Connection) -> Result<u64> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (table, cols) in [
        (
            "moz_places",
            &["id", "foreign_count", "visit_count", "last_visit_date"][..],
        ),
        ("moz_bookmarks", &["fk"][..]),
        ("moz_historyvisits", &["place_id", "visit_date"][..]),
    ] {
        for col in cols {
            let known: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
                [table, col],
                |r| r.get(0),
            )?;
            if !known {
                bail!("Неподдерживаемая схема Places: {table}.{col}");
            }
        }
    }
    // Capture only URLs represented by this history. A dangling reference or
    // a stale count must not turn a bookmark into a pure-history place.
    tx.execute_batch("CREATE TEMP TABLE chipclean_fixture_history_ids (id INTEGER PRIMARY KEY); INSERT INTO chipclean_fixture_history_ids SELECT DISTINCT place_id FROM moz_historyvisits WHERE place_id IS NOT NULL;")?;
    let had_input: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='moz_inputhistory')",
        [],
        |r| r.get(0),
    )?;
    let deleted = tx.execute("DELETE FROM moz_historyvisits", [])?;
    if had_input {
        tx.execute("DELETE FROM moz_inputhistory", [])?;
    }
    tx.execute("DELETE FROM moz_places WHERE foreign_count=0 AND id IN (SELECT id FROM chipclean_fixture_history_ids) AND NOT EXISTS(SELECT 1 FROM moz_bookmarks b WHERE b.fk=moz_places.id)",[])?;
    tx.execute("UPDATE moz_places SET visit_count=0,last_visit_date=NULL WHERE visit_count!=0 OR last_visit_date IS NOT NULL",[])?;
    tx.execute("DROP TABLE temp.chipclean_fixture_history_ids", [])?;
    tx.commit()?;
    Ok(deleted as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, foreign_count INTEGER NOT NULL, visit_count INTEGER NOT NULL, last_visit_date INTEGER); CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY,fk INTEGER,title TEXT);CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY,place_id INTEGER,visit_date INTEGER);CREATE TABLE moz_inputhistory(place_id INTEGER,input TEXT);INSERT INTO moz_places VALUES(1,'https://bookmark.invalid',0,2,200),(2,'https://history.invalid',0,1,100),(3,'https://other.invalid',1,3,300),(4,'https://never-visited.invalid',0,0,NULL);INSERT INTO moz_bookmarks VALUES(1,1,'Book');INSERT INTO moz_historyvisits VALUES(1,1,200),(2,2,100);INSERT INTO moz_inputhistory VALUES(2,'h');").unwrap();
        conn
    }
    #[test]
    fn resets_visit_metadata_without_deleting_bookmarks_or_unvisited_rows() {
        let mut c = fixture();
        assert_eq!(clear_fixture_visits(&mut c).unwrap(), 2);
        assert_eq!(
            c.query_row("SELECT count(*) FROM moz_places", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(c.query_row("SELECT p.url FROM moz_places p JOIN moz_bookmarks b ON b.fk=p.id AND b.title='Book'",[],|r|r.get::<_,String>(0)).unwrap(),"https://bookmark.invalid");
        for sql in [
            "SELECT COUNT(*) FROM moz_places WHERE last_visit_date IS NOT NULL OR visit_count!=0",
            "SELECT COUNT(*) FROM moz_historyvisits",
            "SELECT COUNT(*) FROM moz_inputhistory",
            "SELECT COUNT(*) FROM moz_places WHERE id=2",
        ] {
            assert_eq!(c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        }
        assert_eq!(clear_fixture_visits(&mut c).unwrap(), 0);
    }
    #[test]
    fn unsupported_schema_and_write_errors_leave_the_source_unchanged() {
        for fault in [
            "ALTER TABLE moz_places DROP COLUMN last_visit_date",
            "CREATE TRIGGER stop_update BEFORE UPDATE ON moz_places BEGIN SELECT RAISE(ABORT,'fixture refusal'); END;",
        ] {
            let mut c = fixture();
            c.execute_batch(fault).unwrap();
            assert!(clear_fixture_visits(&mut c).is_err());
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM moz_historyvisits", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                2
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM moz_bookmarks", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        }
    }
}
