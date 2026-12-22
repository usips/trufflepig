//! `index.sqlite3` tables. The live index and in-memory views carry secondary
//! indexes and the FTS5 `documents` table; a staged build loads plain tables
//! first and adds the indexes its resolvers need afterwards. The live index
//! stores each distinct candidate list and provenance once; readers of those
//! columns use the `occurrence_facts` view, which every queryable schema has.
use crate::index_error::Result;
use rusqlite::Connection;

/// Stamped into `PRAGMA user_version`; bump on any table, column, or index
/// change. A cache with another revision is discarded and rebuilt.
pub(super) const INDEX_SCHEMA_REVISION: i64 = 3;

const TABLES: &str = "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
     INSERT OR IGNORE INTO meta VALUES('generation','0');
     INSERT OR IGNORE INTO meta VALUES('coverage','{\"total_files\":0,\"indexed_files\":0,\"excluded_files\":0,\"parse_failures\":0,\"semantic_files\":0,\"walk_failures\":0,\"truncated_files\":0,\"indexed_bytes\":0}');
     CREATE TABLE IF NOT EXISTS contents(revision TEXT PRIMARY KEY,bytes BLOB NOT NULL);
     CREATE TABLE IF NOT EXISTS extraction_cache(revision TEXT NOT NULL,grammar TEXT NOT NULL,version INTEGER NOT NULL,facts BLOB NOT NULL,PRIMARY KEY(revision,grammar,version));
     CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY,path TEXT UNIQUE NOT NULL,revision TEXT,language TEXT NOT NULL,status TEXT NOT NULL,bytes INTEGER NOT NULL,stat_size INTEGER,stat_mtime_ns INTEGER,stat_ctime_ns INTEGER,stat_inode INTEGER,stat_device INTEGER);
     CREATE TABLE IF NOT EXISTS definitions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,kind TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,container TEXT);
     CREATE TABLE IF NOT EXISTS relationships(source INTEGER NOT NULL REFERENCES definitions(id),target INTEGER REFERENCES definitions(id),kind TEXT NOT NULL,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,provenance TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS regions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,name TEXT NOT NULL,kind TEXT NOT NULL);";

/// Resolvers rewrite candidates and provenance in place, so staged builds and
/// in-memory views keep both inline.
const INLINE_OCCURRENCES: &str = "CREATE TABLE IF NOT EXISTS occurrences(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,role TEXT NOT NULL,target INTEGER REFERENCES definitions(id),candidates TEXT NOT NULL,provenance TEXT NOT NULL);";
const INLINE_OCCURRENCE_FACTS: &str =
    "CREATE VIEW IF NOT EXISTS occurrence_facts AS SELECT * FROM occurrences;";

/// `candidate_set` is NULL for an empty list. The view's scalar subqueries keep
/// it flattenable, so name and file lookups still use the table's indexes.
const INTERNED_OCCURRENCES: &str = "CREATE TABLE IF NOT EXISTS candidate_sets(id INTEGER PRIMARY KEY,ids TEXT UNIQUE NOT NULL);
     CREATE TABLE IF NOT EXISTS provenances(id INTEGER PRIMARY KEY,value TEXT UNIQUE NOT NULL);
     CREATE TABLE IF NOT EXISTS occurrences(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,role TEXT NOT NULL,target INTEGER REFERENCES definitions(id),candidate_set INTEGER,provenance_id INTEGER NOT NULL);
     CREATE VIEW IF NOT EXISTS occurrence_facts AS
         SELECT o.id,o.file_id,o.name,o.start,o.end,o.role,o.target,
                coalesce((SELECT c.ids FROM candidate_sets c WHERE c.id=o.candidate_set),'[]') AS candidates,
                (SELECT p.value FROM provenances p WHERE p.id=o.provenance_id) AS provenance
         FROM occurrences o;";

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

/// The searchable lexical documents; `rowid` is the region id. Contentless: the
/// text lives in `contents`, so columns read back as NULL.
const DOCUMENTS_FTS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS main.documents USING fts5(name,expanded,body,path,content='',contentless_delete=1,tokenize='unicode61');";

/// Staged documents are only copied into the live FTS table, so they stay plain
/// rows. `restaged` lists the files whose bytes, extraction cache rows, and
/// regions were staged because their published revision does not stand.
const STAGED_ONLY: &str = "CREATE TABLE IF NOT EXISTS documents(id INTEGER PRIMARY KEY,name TEXT NOT NULL,expanded TEXT NOT NULL,body TEXT NOT NULL,path TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS restaged(file_id INTEGER PRIMARY KEY);";

/// Creates the live index's schema, with interned occurrence columns.
pub(super) fn create_live(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    conn.execute_batch(INTERNED_OCCURRENCES)?;
    conn.execute_batch(SECONDARY_INDEXES)?;
    conn.execute_batch(DOCUMENTS_FTS)?;
    Ok(())
}

/// Creates a queryable in-memory view whose occurrences resolvers can update.
pub(super) fn create_in_memory(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    conn.execute_batch(INLINE_OCCURRENCES)?;
    conn.execute_batch(INLINE_OCCURRENCE_FACTS)?;
    conn.execute_batch(SECONDARY_INDEXES)?;
    conn.execute_batch(DOCUMENTS_FTS)?;
    Ok(())
}

/// Creates a staged build's tables without secondary indexes or FTS.
pub(super) fn create_staged(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    conn.execute_batch(INLINE_OCCURRENCES)?;
    conn.execute_batch(STAGED_ONLY)?;
    Ok(())
}

/// Adds the secondary indexes the resolvers join on, after the bulk load.
pub(super) fn create_staged_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(SECONDARY_INDEXES)?;
    Ok(())
}
