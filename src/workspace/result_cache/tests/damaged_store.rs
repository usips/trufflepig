//! A store damaged by a power loss is replaced and searches keep working.
use super::*;
use std::path::Path;

const DEADLINE: Duration = Duration::from_secs(20);

/// A closed store holding result sets, with every page in the main file.
fn filled_store(cache: &Path) -> Result<()> {
    let results = open_results(cache)?;
    for _ in 0..40 {
        let mut set = empty_set();
        set.coverage = vec![json!({"detail":"x".repeat(3_000)})];
        results.save(set)?;
    }
    results
        .conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

fn overwrite(cache: &Path, from: usize) -> Result<()> {
    let path = cache.join(STORE_NAME);
    let mut bytes = std::fs::read(&path)?;
    assert!(bytes.len() > from + 8_192, "the damaged range holds rows");
    bytes[from..].fill(0xa5);
    std::fs::write(path, bytes)?;
    Ok(())
}

#[test]
fn a_damaged_header_or_page_is_replaced_before_the_next_search() -> Result<()> {
    // The whole file, then every page after the schema.
    for from in [0, 4_096] {
        let directory = tp_test_support::try_scratch_dir()?;
        filled_store(directory.path())?;
        overwrite(directory.path(), from)?;
        // Every coordinator start and local command creates, then opens.
        WorkspaceResults::create(directory.path(), &QueryDeadline::after(DEADLINE))?;
        let results =
            WorkspaceResults::open(directory.path(), &QueryDeadline::after(DEADLINE))?;
        let id = results.save(empty_set())?;
        results.load(&id)?;
    }
    Ok(())
}

#[test]
fn damage_met_while_serving_costs_one_query() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    filled_store(directory.path())?;
    let open = || WorkspaceResults::open(directory.path(), &QueryDeadline::after(DEADLINE));
    let results = open()?;
    overwrite(directory.path(), 4_096)?;
    let error = results.save(empty_set()).unwrap_err();
    assert!(error.to_string().contains("rerun the query"), "{error:#}");
    drop(results);

    let results = open()?;
    let id = results.save(empty_set())?;
    results.load(&id)?;

    drop(results);
    overwrite_header(directory.path())?;
    let id = open()?.save(empty_set())?;
    open()?.load(&id)?;
    Ok(())
}

fn overwrite_header(cache: &Path) -> Result<()> {
    std::fs::write(cache.join(STORE_NAME), [0xa5; 16_384])?;
    Ok(())
}
