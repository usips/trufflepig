//! Every occurrence as a plain SQL row, for tests that query them.
use crate::store::OccurrenceLookup;
use rusqlite::{Connection, params};

/// Fills the temporary table `occurrence_facts` through the lookup queries use.
pub(in crate::store) fn materialize_occurrences(conn: &Connection) {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.occurrence_facts;
         CREATE TEMP TABLE occurrence_facts(id INTEGER PRIMARY KEY,file_id INTEGER,name TEXT,start INTEGER,\"end\" INTEGER,role TEXT,target INTEGER,candidates TEXT,provenance TEXT);",
    )
    .unwrap();
    let names: Vec<String> = conn
        .prepare("SELECT name FROM names ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for name in &names {
        let mut lookup = OccurrenceLookup::new(conn, name).unwrap();
        for file in lookup.files("", "").unwrap() {
            for site in lookup.sites(&file).unwrap() {
                conn.execute(
                    "INSERT INTO temp.occurrence_facts(file_id,name,start,\"end\",role,target,candidates,provenance) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        file.id,
                        name,
                        site.start,
                        site.end,
                        site.role,
                        site.target,
                        serde_json::to_string(&site.candidates[..]).unwrap(),
                        site.provenance
                    ],
                )
                .unwrap();
            }
        }
    }
}
