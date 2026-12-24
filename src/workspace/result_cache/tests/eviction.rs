use super::*;

#[test]
fn sets_saved_within_one_second_leave_in_insertion_order() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let results = open_results(directory.path())?;
    let mut ids = Vec::new();
    for _ in 0..results::MAX_SETS + 60 {
        ids.push(results.save(empty_set())?);
        // One shared expiry: the time of saving must not decide.
        results
            .conn
            .execute("UPDATE workspace_results SET expires=9999999999", [])?;
    }
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(results.load(id).is_ok(), index >= 60, "set {index}");
    }
    Ok(())
}

#[test]
fn a_set_survives_a_hundred_other_small_searches() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let results = open_results(directory.path())?;
    let first = results.save(empty_set())?;
    for _ in 0..100 {
        results.save(empty_set())?;
    }
    results.load(&first)?;
    Ok(())
}

#[test]
fn the_byte_bound_evicts_the_oldest_sets_first() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let results = open_results(directory.path())?;
    let fitting = results::MAX_STORE_BYTES / results::MAX_SET_BYTES;
    for index in 0..fitting + 3 {
        results.conn.execute(
            "INSERT INTO workspace_results VALUES(?1,9999999999,zeroblob(?2))",
            params![format!("{index:02}"), results::MAX_SET_BYTES as i64],
        )?;
    }
    let newest = results.save(empty_set())?;
    results.load(&newest)?;
    let kept: Vec<String> = results
        .conn
        .prepare("SELECT id FROM workspace_results WHERE id<>?1 ORDER BY rowid")?
        .query_map([&newest], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // The newest set takes a few bytes, so one fewer of the full-size sets fits.
    let expected: Vec<String> = (4..fitting + 3)
        .map(|index| format!("{index:02}"))
        .collect();
    assert_eq!(kept, expected);
    Ok(())
}
