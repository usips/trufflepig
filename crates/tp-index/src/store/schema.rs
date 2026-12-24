//! `index.sqlite3` tables. The live index and in-memory views intern names and
//! keep each file's occurrences inside its facts blob; a staged build keeps
//! plain rows for resolvers and adds the indexes they need after loading
//! ([stored once](../../docs/index-layout-contract.md#stored-once)).
use crate::index_error::Result;
use rusqlite::Connection;

/// Stamped into `PRAGMA user_version`; bump on any table, column, or index
/// change. A cache with another revision is discarded and rebuilt.
pub(super) const INDEX_SCHEMA_REVISION: i64 = 5;

/// `files.first_definition` and `last_definition` repeat
/// [`definition_id`](super::definition_id): id = file << 17 | ordinal.
/// `module_references` marks files whose facts hold a module path to resolve.
const SHARED_TABLES: &str = "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
     INSERT OR IGNORE INTO meta VALUES('generation','0');
     INSERT OR IGNORE INTO meta VALUES('coverage','{\"total_files\":0,\"indexed_files\":0,\"excluded_files\":0,\"parse_failures\":0,\"semantic_files\":0,\"walk_failures\":0,\"truncated_files\":0,\"indexed_bytes\":0}');
     CREATE TABLE IF NOT EXISTS contents(revision TEXT PRIMARY KEY,length INTEGER NOT NULL,last_line INTEGER NOT NULL,bytes BLOB NOT NULL);
     CREATE TABLE IF NOT EXISTS extraction_cache(id INTEGER PRIMARY KEY,revision TEXT NOT NULL,grammar TEXT NOT NULL,version INTEGER NOT NULL,facts BLOB NOT NULL,UNIQUE(revision,grammar,version));
     CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY,path TEXT UNIQUE NOT NULL,revision TEXT,language TEXT NOT NULL,status TEXT NOT NULL,bytes INTEGER NOT NULL,stat_size INTEGER,stat_mtime_ns INTEGER,stat_ctime_ns INTEGER,stat_inode INTEGER,stat_device INTEGER,facts_id INTEGER,module_references INTEGER NOT NULL DEFAULT 0,
         first_definition INTEGER GENERATED ALWAYS AS (id<<17) VIRTUAL,last_definition INTEGER GENERATED ALWAYS AS ((id<<17)|131071) VIRTUAL);
     CREATE TABLE IF NOT EXISTS relationships(source INTEGER NOT NULL,target INTEGER,kind TEXT NOT NULL,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,provenance TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS regions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),start INTEGER NOT NULL,end INTEGER NOT NULL,name TEXT NOT NULL,kind TEXT NOT NULL,content_key BLOB);";

/// `occurrence_resolutions` holds what resolvers changed: an ordinal inside the
/// file's facts, or one of `synthetic_occurrences`, which no source spells out.
/// The view joins plainly so the planner may start from a name or from an id;
/// filter it by `id` range or `name`, since `file_id` is computed.
const LIVE_TABLES: &str = "CREATE TABLE IF NOT EXISTS names(id INTEGER PRIMARY KEY,name TEXT UNIQUE NOT NULL);
     CREATE TABLE IF NOT EXISTS definition_kinds(id INTEGER PRIMARY KEY,kind TEXT UNIQUE NOT NULL);
     CREATE TABLE IF NOT EXISTS provenances(id INTEGER PRIMARY KEY,value TEXT UNIQUE NOT NULL);
     CREATE TABLE IF NOT EXISTS definition_rows(id INTEGER PRIMARY KEY,name_id INTEGER NOT NULL,kind_id INTEGER NOT NULL,start INTEGER NOT NULL,length INTEGER NOT NULL,container_id INTEGER);
     CREATE TABLE IF NOT EXISTS name_files(name_id INTEGER NOT NULL,file_id INTEGER NOT NULL,PRIMARY KEY(name_id,file_id)) WITHOUT ROWID;
     CREATE TABLE IF NOT EXISTS occurrence_resolutions(file_id INTEGER NOT NULL,ordinal INTEGER NOT NULL,target INTEGER,candidates TEXT NOT NULL,provenance_id INTEGER NOT NULL,PRIMARY KEY(file_id,ordinal)) WITHOUT ROWID;
     CREATE TABLE IF NOT EXISTS synthetic_occurrences(file_id INTEGER NOT NULL,ordinal INTEGER NOT NULL,name_id INTEGER NOT NULL,start INTEGER NOT NULL,length INTEGER NOT NULL,role TEXT NOT NULL,PRIMARY KEY(file_id,ordinal)) WITHOUT ROWID;
     CREATE VIEW IF NOT EXISTS definitions AS
         SELECT d.id,d.id>>17 AS file_id,n.name,k.kind,d.start,d.start+d.length AS \"end\",
                (SELECT c.name FROM names c WHERE c.id=d.container_id) AS container
         FROM definition_rows d JOIN names n ON n.id=d.name_id JOIN definition_kinds k ON k.id=d.kind_id;";

const LIVE_INDEXES: &str = "CREATE INDEX IF NOT EXISTS definition_name ON definition_rows(name_id);
     CREATE INDEX IF NOT EXISTS synthetic_name ON synthetic_occurrences(name_id);
     CREATE INDEX IF NOT EXISTS relationship_source ON relationships(source);
     CREATE INDEX IF NOT EXISTS relationship_target ON relationships(target) WHERE target IS NOT NULL;
     CREATE INDEX IF NOT EXISTS relationship_file ON relationships(file_id);
     CREATE INDEX IF NOT EXISTS region_file ON regions(file_id);";

/// The searchable lexical documents; `rowid` is the region id. Contentless: the
/// text lives in `contents`, so columns read back as NULL.
const DOCUMENTS_FTS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS main.documents USING fts5(name,expanded,body,path,content='',contentless_delete=1,tokenize='unicode61');";

/// Plain rows for resolvers. `occurrences` holds only what one of them reads
/// ([`super::stage_rows`]); `ordinal` is NULL on rows a resolver inserts.
/// `restaged` lists the files whose bytes, extraction cache rows, and regions
/// were staged because their published revision does not stand; `standing` lists
/// those whose published rows all stay, staged as a file and a module only.
const STAGED_TABLES: &str = "CREATE TABLE IF NOT EXISTS definitions(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),name TEXT NOT NULL,kind TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,container TEXT);
     CREATE TABLE IF NOT EXISTS occurrences(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files(id),ordinal INTEGER,name TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,role TEXT NOT NULL,target INTEGER,candidates TEXT NOT NULL,provenance TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS documents(id INTEGER PRIMARY KEY,name TEXT NOT NULL,expanded TEXT NOT NULL,body TEXT NOT NULL,path TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS restaged(file_id INTEGER PRIMARY KEY);
     CREATE TABLE IF NOT EXISTS standing(file_id INTEGER PRIMARY KEY);";

const STAGED_INDEXES: &str =
    "CREATE INDEX IF NOT EXISTS definition_file_kind_span ON definitions(file_id,kind,start,end);
     CREATE INDEX IF NOT EXISTS occurrence_file_span_role ON occurrences(file_id,start,end,role);
     CREATE INDEX IF NOT EXISTS relationship_kind_source ON relationships(kind,source);";

/// Publication reads these tables file by file; resolvers only add rows to one.
const PUBLICATION_INDEXES: &str =
    "CREATE INDEX IF NOT EXISTS relationship_file ON relationships(file_id);
     CREATE INDEX IF NOT EXISTS region_file ON regions(file_id);";

/// Creates the schema of the live index and of in-memory views.
pub(super) fn create_live(conn: &Connection) -> Result<()> {
    conn.execute_batch(SHARED_TABLES)?;
    conn.execute_batch(LIVE_TABLES)?;
    conn.execute_batch(LIVE_INDEXES)?;
    conn.execute_batch(DOCUMENTS_FTS)?;
    Ok(())
}

/// Creates a staged build's tables without secondary indexes or FTS.
pub(super) fn create_staged(conn: &Connection) -> Result<()> {
    conn.execute_batch(SHARED_TABLES)?;
    conn.execute_batch(STAGED_TABLES)?;
    Ok(())
}

/// Adds the indexes publication reads by, after the resolvers' inserts.
pub(super) fn create_publication_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(PUBLICATION_INDEXES)?;
    Ok(())
}

/// Adds the secondary indexes the resolvers join on, after the bulk load.
pub(super) fn create_staged_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(STAGED_INDEXES)?;
    Ok(())
}
