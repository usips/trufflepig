//! Definition ids: `files.id << 17 | ordinal`, so a file's definitions are one
//! rowid range and need no index of their own. The ordinal is the extraction
//! position; a file's own module definition always has the last one, so
//! imports of a file stay valid when its contents change.
use super::scan::MAX_FACTS;
use std::ops::RangeInclusive;

const ORDINAL_BITS: u32 = 17;
/// Ordinal of the file-level `module` definition, after every other.
pub(super) const MODULE_ORDINAL: u32 = (1 << ORDINAL_BITS) - 1;

// A file past the fact limit stores no facts at all, so ordinals cannot overflow.
const _: () = assert!(MAX_FACTS < MODULE_ORDINAL as usize);

pub(crate) const fn definition_id(file_id: i64, ordinal: u32) -> i64 {
    (file_id << ORDINAL_BITS) | ordinal as i64
}

/// The file a definition belongs to.
pub(crate) const fn definition_file(id: i64) -> i64 {
    id >> ORDINAL_BITS
}

/// The definition's position within its file.
pub(super) const fn definition_ordinal(id: i64) -> u32 {
    (id & MODULE_ORDINAL as i64) as u32
}

pub(super) const fn file_definitions(file_id: i64) -> RangeInclusive<i64> {
    definition_id(file_id, 0)..=definition_id(file_id, MODULE_ORDINAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_split_into_file_and_ordinal_and_match_the_schema() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::store::schema::create_live(&conn).unwrap();
        for file in [1, 9, 1 << 40] {
            conn.execute(
                "INSERT INTO files(id,path,language,status,bytes) VALUES(?1,?1,'rust','complete',0)",
                [file],
            )
            .unwrap();
            let [first, last]: [i64; 2] = conn
                .query_row(
                    "SELECT first_definition,last_definition FROM files WHERE id=?1",
                    [file],
                    |row| Ok([row.get(0)?, row.get(1)?]),
                )
                .unwrap();
            assert_eq!(file_definitions(file), first..=last);
            for ordinal in [0, 5, MODULE_ORDINAL] {
                let id = definition_id(file, ordinal);
                assert_eq!(
                    (definition_file(id), definition_ordinal(id)),
                    (file, ordinal)
                );
            }
        }
    }
}
