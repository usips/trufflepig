use super::*;

fn fixture() -> Result<(tempfile::TempDir, Store)> {
    let directory = tp_test_support::try_scratch_dir()?;
    let root = directory.path().join("root");
    let cache = directory.path().join("cache");
    std::fs::create_dir(&root)?;
    std::fs::write(root.join("example.rs"), "fn example() {}\n")?;
    let mut store = Store::open(&root, &cache)?;
    store.index()?;
    Ok((directory, store))
}

#[test]
fn probes_observe_source_drift_without_corruption() -> Result<()> {
    let (directory, store) = fixture()?;
    let cache = directory.path().join("cache");
    std::fs::write(store.root.join("example.rs"), "fn changed() {}\n")?;
    let session = SemanticSession::new();
    let report = doctor(&store, &cache, &session)?;
    assert!(
        report
            .probes
            .iter()
            .all(|check| !matches!(check.outcome, ProbeOutcome::Failed))
    );
    let extraction = report
        .probes
        .iter()
        .find(|check| check.name == ProbeName::UnchangedExtractionIdentity)
        .unwrap();
    assert_eq!(extraction.drifted, 1);
    assert!(!session.is_loaded());
    assert_eq!(session.initializations(), 0);
    assert!(!cache.join("inference.lock").exists());
    assert!(!cache.join("embeddings.sqlite").exists());
    Ok(())
}

#[test]
fn probes_detect_corrupt_cached_extraction_on_unchanged_source() -> Result<()> {
    let (directory, store) = fixture()?;
    store
        .conn
        .execute("UPDATE extraction_cache SET facts='{}'", [])?;
    let report = doctor(
        &store,
        &directory.path().join("cache"),
        &SemanticSession::new(),
    )?;
    let extraction = report
        .probes
        .iter()
        .find(|check| check.name == ProbeName::UnchangedExtractionIdentity)
        .unwrap();
    assert!(matches!(extraction.outcome, ProbeOutcome::Failed));
    Ok(())
}

#[test]
fn probes_detect_published_definition_drift_on_unchanged_source() -> Result<()> {
    let (directory, store) = fixture()?;
    store.conn.execute(
        "UPDATE names SET name='incorrect' WHERE id=(SELECT name_id FROM definition_rows LIMIT 1)",
        [],
    )?;
    let report = doctor(
        &store,
        &directory.path().join("cache"),
        &SemanticSession::new(),
    )?;
    let extraction = report
        .probes
        .iter()
        .find(|check| check.name == ProbeName::UnchangedExtractionIdentity)
        .unwrap();
    assert!(matches!(extraction.outcome, ProbeOutcome::Failed));
    Ok(())
}

#[test]
fn probes_healthy_index_passes_without_mutation() -> Result<()> {
    let (directory, store) = fixture()?;
    let before = store.generation()?;
    let report = doctor(
        &store,
        &directory.path().join("cache"),
        &SemanticSession::new(),
    )?;
    for probe in &report.probes {
        if probe.name != ProbeName::SemanticProvenance {
            assert!(matches!(probe.outcome, ProbeOutcome::Passed), "{probe:?}");
        }
    }
    assert_eq!(store.generation()?, before);
    Ok(())
}

#[test]
fn probes_pass_after_a_definition_is_inserted_before_published_ones() -> Result<()> {
    let (directory, mut store) = fixture()?;
    std::fs::write(
        store.root.join("example.rs"),
        "fn inserted() {}\nfn example() {}\n",
    )?;
    store.index()?;
    let report = doctor(
        &store,
        &directory.path().join("cache"),
        &SemanticSession::new(),
    )?;
    let extraction = report
        .probes
        .iter()
        .find(|check| check.name == ProbeName::UnchangedExtractionIdentity)
        .unwrap();
    assert!(
        matches!(extraction.outcome, ProbeOutcome::Passed),
        "{extraction:?}"
    );
    Ok(())
}

#[cfg(feature = "semantic")]
#[test]
fn probes_fail_on_an_invalid_stored_vector() -> Result<()> {
    use tp_semantic::{
        DIMENSIONS, Embedding, content_key,
        embedding_store::{EmbeddingStore, StoreLocation},
    };
    let directory = tp_test_support::try_scratch_dir()?;
    let cache = directory.path();
    let absent = semantic_probe::check(cache, cache);
    assert!(matches!(absent.outcome, ProbeOutcome::Unavailable));
    let vector = Embedding::from_values(&[1.0; DIMENSIONS])?;
    EmbeddingStore::open(&StoreLocation::resolve(cache, cache)?)?
        .put_many([(content_key("a").as_str(), &vector)])?;
    let valid = semantic_probe::check(cache, cache);
    assert!(matches!(valid.outcome, ProbeOutcome::Passed));
    Connection::open(cache.join("vectors-00000001.sqlite3"))?
        .execute("UPDATE vectors SET vector=x'00'", [])?;
    let invalid = semantic_probe::check(cache, cache);
    assert!(matches!(invalid.outcome, ProbeOutcome::Failed));
    Ok(())
}

#[test]
fn probes_foreign_key_failure_is_reported() -> Result<()> {
    let (directory, store) = fixture()?;
    store.conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
        INSERT INTO regions(file_id,name,kind,start,end) VALUES(99999,'broken','function',0,1)",
    )?;
    let report = sql_probe(
        &directory.path().join("cache"),
        ProbeName::ForeignKeys,
        "PRAGMA foreign_key_check",
    );
    assert!(matches!(report.outcome, ProbeOutcome::Failed));
    Ok(())
}

#[test]
fn probes_missing_fts_documents_are_reported() -> Result<()> {
    let (directory, store) = fixture()?;
    store.conn.execute("DELETE FROM documents", [])?;
    let report = fts_probe(&directory.path().join("cache"));
    assert!(matches!(report.outcome, ProbeOutcome::Failed));
    Ok(())
}

#[test]
fn probes_sql_deadline_reports_incomplete() -> Result<()> {
    let (directory, _) = fixture()?;
    let report = sql_probe(
        &directory.path().join("cache"),
        ProbeName::ForeignKeys,
        "WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT sum(n) FROM work",
    );
    assert!(matches!(report.outcome, ProbeOutcome::Incomplete));
    Ok(())
}
