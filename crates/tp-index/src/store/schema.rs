//! `index.sqlite3` tables. The live index and in-memory views carry secondary
//! indexes and the FTS5 `documents` table; a staged build loads plain tables
//! first and adds the indexes its resolvers need afterwards.
use crate::index_error::Result;
use rusqlite::Connection;

/// Stamped into `PRAGMA user_version`; bump on any table, column, or index
/// change. A cache with another revision is discarded and rebuilt.
pub(super) const INDEX_SCHEMA_REVISION: i64 = 2;

const TABLES: &str = "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
     INSERT OR IGNORE INTO meta VALUES('generation','0');
     INSERT OR IGNORE INTO meta VALUES('coverage','{\"total_files\":0,\"indexed_files\":0,\"excluded_files\":0,\"parse_failures\":0,\"semantic_files\":0,\"walk_failures\":0,\"truncated_files\":0,\"indexed_bytes\":0}');
     CREATE TABLE IF NOT EXISTS contents(revision TEXT PRIMARY KEY,bytes BLOB NOT NULL);
     CREATE TABLE IF NOT EXISTS extraction_cache(revision TEXT NOT NULL,grammar TEXT NOT NULL,version INTEGER NOT NULL,facts TEXT NOT NULL,PRIMARY KEY(revision,grammar,version));
     CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY,path TEXT UNIQUE NOT NULL,revision TEXT,language TEXT NOT NULL,status TEXT NOT NULL,bytes INTEGER NOT NULL,stat_size INTEGER,stat_mtime_ns INTEGER,stat_ctime_ns INTEGER,stat_inode INTEGER,stat_device INTEGER);
     CREATE TABLE IF NOT EXISTS definitions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,kind TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,container TEXT);
     CREATE TABLE IF NOT EXISTS occurrences(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,role TEXT NOT NULL,target INTEGER REFERENCES definitions(id),candidates TEXT NOT NULL,provenance TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS relationships(source INTEGER NOT NULL REFERENCES definitions(id),target INTEGER REFERENCES definitions(id),kind TEXT NOT NULL,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,provenance TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS regions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,name TEXT NOT NULL,kind TEXT NOT NULL,body TEXT NOT NULL);";

const SECONDARY_INDEXES: &str = "CREATE INDEX IF NOT EXISTS definition_name ON definitions(name);
     CREATE INDEX IF NOT EXISTS definition_file ON definitions(file_id);
     CREATE INDEX IF NOT EXISTS definition_file_kind_span ON definitions(file_id,kind,start,end);
     CREATE INDEX IF NOT EXISTS occurrence_name ON occurrences(name);
     CREATE INDEX IF NOT EXISTS occurrence_target ON occurrences(target);
     CREATE INDEX IF NOT EXISTS occurrence_file_span_role ON occurrences(file_id,start,end,role);
     CREATE INDEX IF NOT EXISTS relationship_kind_source ON relationships(kind,source);
     CREATE INDEX IF NOT EXISTS relationship_kind_target ON relationships(kind,target);
     CREATE INDEX IF NOT EXISTS relationship_file ON relationships(file_id);
     CREATE INDEX IF NOT EXISTS region_file ON regions(file_id);";

/// The searchable lexical documents; `rowid` is the region id.
const DOCUMENTS_FTS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS main.documents USING fts5(name,expanded,body,path,tokenize='unicode61');";

/// Staged documents are only copied into the live FTS table, so they stay plain
/// rows. `restaged` lists the files whose bytes, extraction cache rows, and
/// regions were staged because their published revision does not stand.
const STAGED_ONLY: &str = "CREATE TABLE IF NOT EXISTS documents(id INTEGER PRIMARY KEY,name TEXT NOT NULL,expanded TEXT NOT NULL,body TEXT NOT NULL,path TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS restaged(file_id INTEGER PRIMARY KEY);";

/// Creates the complete queryable schema (live index, in-memory views, tests).
pub(super) fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    conn.execute_batch(SECONDARY_INDEXES)?;
    conn.execute_batch(DOCUMENTS_FTS)?;
    Ok(())
}

/// Creates a staged build's tables without secondary indexes or FTS.
pub(super) fn create_staged(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    conn.execute_batch(STAGED_ONLY)?;
    Ok(())
}

/// Adds the secondary indexes the resolvers join on, after the bulk load.
pub(super) fn create_staged_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(SECONDARY_INDEXES)?;
    Ok(())
}
