//! Standalone linked-worktree reads keep parent and child result identities separate.

mod standalone_cache_progress_tests;
mod worktree_fixture;

use anyhow::{Context, Result};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::PermissionsExt,
    time::Instant,
};
use worktree_fixture::{
    WorktreeFixture, assert_unpublished_index, in_isolated_child, invoke, json, path_cursor_span,
    saved_generation, stateless_cursor_parts,
};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end worktree parent-fallback scenario"
)]
fn cold_parent_fallback_reads_current_worktree_without_child_publication() -> Result<()> {
    if !in_isolated_child("cold_parent_fallback_reads_current_worktree_without_child_publication")?
    {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    fixture.assert_child_unpublished();

    let search = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["search", "sym:WorktreeOnlySymbol"],
        &[],
    )?)?;
    assert_eq!(
        search["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    assert_eq!(
        search["coverage"]["parent_index"]["root"],
        tp_kernel::path_codec::encode_path(&fixture.main)
    );
    assert_eq!(search["hits"].as_array().unwrap().len(), 2, "{search}");
    let handle = search["hits"][0]["handle"]
        .as_str()
        .context("search hit has no handle")?;
    let shown = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", handle],
        &[],
    )?)?;
    assert!(
        shown["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["text"]
                .as_str()
                .unwrap_or_default()
                .contains("WorktreeOnlySymbol")),
        "show must read current worktree bytes: {shown}"
    );

    let map = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["map", "src/lib.rs"],
        &[],
    )?)?;
    assert_eq!(
        map["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    assert!(
        map["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["name"] == "worktree_only_helper"),
        "map must include the changed worktree definition: {map}"
    );

    let new_file_map = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["map", "src/only.rs"],
        &[],
    )?)?;
    assert_eq!(
        new_file_map["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    assert!(
        new_file_map["coverage"].get("no_indexed_path").is_none(),
        "mapping a newly added worktree file clears the parent-index miss: {new_file_map}"
    );
    assert!(
        new_file_map["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["name"] == "WorktreeOnlySymbol"),
        "map must extract the new worktree file outline: {new_file_map}"
    );

    let refs = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["refs", "WorktreeOnlySymbol"],
        &[],
    )?)?;
    assert_eq!(
        refs["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    assert_eq!(refs["coverage"]["reference_sites"], 2, "{refs}");
    assert_eq!(refs["coverage"]["reference_files"], 2, "{refs}");
    assert_eq!(refs["hits"].as_array().unwrap().len(), 2, "{refs}");
    let ref_handle = refs["hits"][0]["handle"]
        .as_str()
        .context("refs hit has no handle")?;
    let shown_ref = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", ref_handle],
        &[],
    )?)?;
    assert_eq!(shown_ref["verified"], true, "{shown_ref}");
    assert!(
        shown_ref["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["text"]
                .as_str()
                .unwrap_or_default()
                .contains("WorktreeOnlySymbol")),
        "show on parent-fallback refs handle must read worktree bytes: {shown_ref}"
    );

    let path_read = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", "path:src/long.txt:1-240"],
        &["--budget".into(), "350".into()],
    )?)?;
    assert_eq!(path_read["source"], "current_file", "{path_read}");
    assert_eq!(path_read["verified"], false, "{path_read}");
    let cursor = path_read["next"]
        .as_str()
        .context("long current-file read must return a continuation")?;
    assert!(cursor.starts_with("read:path:"), "{cursor}");
    let (cursor_span, cursor_revision, cursor_offset) = stateless_cursor_parts(cursor)?;
    assert_eq!(
        cursor_span,
        path_cursor_span(&fixture.worktree, &path_read["start"], &path_read["end"])?
    );
    assert_eq!(cursor_revision, path_read["revision"].as_str().unwrap());
    assert!(cursor_offset > path_read["start"].as_u64().unwrap() as usize);
    assert_eq!(
        path_read["lines"].as_array().unwrap().last().unwrap()["end"],
        cursor_offset,
        "cursor must start at the first unread byte: {path_read}"
    );

    let continued = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", cursor],
        &[],
    )?)?;
    assert_eq!(continued["verified"], false, "{continued}");
    assert_eq!(continued["source"], "current_file", "{continued}");
    assert_eq!(continued["revision"], path_read["revision"], "{continued}");
    assert_eq!(continued["start"], cursor_offset, "{continued}");
    assert_eq!(continued["end"], path_read["end"], "{continued}");
    assert!(
        continued["lines"]
            .as_array()
            .unwrap()
            .first()
            .is_some_and(|line| {
                line["start"] == cursor_offset
                    && line["text"].as_str().unwrap_or_default().contains(&format!(
                        "child_current_line_{:03}",
                        path_read["lines"].as_array().unwrap().len() + 1
                    ))
            }),
        "continuation must advance to the next current worktree line: {continued}"
    );
    if let Some(next) = continued["next"].as_str() {
        let (next_span, next_revision, next_offset) = stateless_cursor_parts(next)?;
        assert_eq!(next_span, cursor_span);
        assert_eq!(next_revision, cursor_revision);
        assert_eq!(
            continued["lines"].as_array().unwrap().last().unwrap()["end"],
            next_offset,
            "next cursor must start at the first unread byte: {continued}"
        );
        assert!(next_offset > cursor_offset, "{continued}");
    }
    fixture.assert_child_unpublished();
    assert_eq!(
        fixture.current_parent_generation()?,
        fixture.parent_generation
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end saved parent-handle lifecycle test"
)]
fn saved_parent_handle_and_more_keep_parent_origin_after_child_publication() -> Result<()> {
    if !in_isolated_child(
        "saved_parent_handle_and_more_keep_parent_origin_after_child_publication",
    )? {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    let first = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["search", "sym:WorktreeOnlySymbol"],
        &["--limit".into(), "1".into()],
    )?)?;
    assert_eq!(
        first["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    let handle = first["hits"][0]["handle"]
        .as_str()
        .context("fallback hit has no handle")?
        .to_owned();
    let cursor = first["next"]
        .as_str()
        .context("multiple current worktree hits should paginate")?
        .to_owned();
    assert_eq!(
        saved_generation(&fixture.worktree, &fixture.child_cache, &handle)?,
        fixture.parent_generation
    );
    fixture.assert_child_unpublished();

    let current = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", "path:src/long.txt:1-240"],
        &["--budget".into(), "350".into()],
    )?)?;
    assert_eq!(current["verified"], false, "{current}");
    assert_eq!(current["source"], "current_file", "{current}");
    let current_cursor = current["next"]
        .as_str()
        .context("expected path continuation")?;
    assert!(current_cursor.starts_with("read:path:"), "{current_cursor}");
    let (cursor_span, cursor_revision, cursor_offset) = stateless_cursor_parts(current_cursor)?;
    assert_eq!(
        cursor_span,
        path_cursor_span(&fixture.worktree, &current["start"], &current["end"])?
    );
    assert_eq!(cursor_revision, current["revision"].as_str().unwrap());
    assert!(cursor_offset > current["start"].as_u64().unwrap() as usize);
    assert_eq!(
        current["lines"].as_array().unwrap().last().unwrap()["end"],
        cursor_offset,
        "cursor must start at the first unread byte: {current}"
    );

    let mut child = tp_index::store::Store::open(&fixture.worktree, &fixture.child_cache)?;
    child.index()?;
    assert_eq!(child.generation()?, 1);
    drop(child);
    assert_eq!(
        fixture.current_parent_generation()?,
        fixture.parent_generation
    );

    // A generation-zero source read stays valid after a child publication.
    let continued = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", current_cursor],
        &[],
    )?)?;
    assert_eq!(continued["verified"], false, "{continued}");
    assert_eq!(continued["source"], "current_file", "{continued}");
    assert_eq!(continued["revision"], current["revision"], "{continued}");
    assert_eq!(continued["start"], cursor_offset, "{continued}");
    assert_eq!(continued["end"], current["end"], "{continued}");
    assert!(
        continued["lines"]
            .as_array()
            .unwrap()
            .first()
            .is_some_and(|line| {
                line["start"] == cursor_offset
                    && line["text"].as_str().unwrap_or_default().contains(&format!(
                        "child_current_line_{:03}",
                        current["lines"].as_array().unwrap().len() + 1
                    ))
            }),
        "continuation must advance to the next current worktree line: {continued}"
    );
    if let Some(next) = continued["next"].as_str() {
        let (next_span, next_revision, next_offset) = stateless_cursor_parts(next)?;
        assert_eq!(next_span, cursor_span);
        assert_eq!(next_revision, cursor_revision);
        assert_eq!(
            continued["lines"].as_array().unwrap().last().unwrap()["end"],
            next_offset,
            "next cursor must start at the first unread byte: {continued}"
        );
        assert!(next_offset > cursor_offset, "{continued}");
    }

    let next = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["more", &cursor],
        &["--limit".into(), "1".into()],
    )?)?;
    assert_eq!(next["generation"], fixture.parent_generation, "{next}");
    assert_eq!(
        next["coverage"]["parent_index"]["generation"], fixture.parent_generation,
        "more must page the saved parent result set: {next}"
    );
    assert_eq!(next["hits"].as_array().unwrap().len(), 1, "{next}");

    let error = invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["ctx", &handle],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("stale_result"),
        "a saved parent hit whose current source differs must not be resolved against child graph IDs: {error}"
    );
    assert_eq!(
        fixture.current_parent_generation()?,
        fixture.parent_generation
    );

    fs::write(
        fixture.main.join("src/new_parent.rs"),
        "pub fn parent_added() {}\n",
    )?;
    let mut parent = tp_index::store::Store::open(&fixture.main, &fixture.main_cache)?;
    parent.index()?;
    assert!(parent.generation()? > fixture.parent_generation);
    drop(parent);

    let next = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["more", &cursor],
        &[],
    )?)?;
    assert_eq!(next["generation"], fixture.parent_generation, "{next}");
    let error = invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", &handle],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("stale_result: parent index changed"),
        "{error}"
    );

    // Saved pages and path cursors also work when neither index can be opened.
    let child_database = fixture.child_cache.join("index.sqlite3");
    fs::set_permissions(&child_database, fs::Permissions::from_mode(0o000))?;
    let error = tp_index::store::Store::open_read(
        &fixture.worktree,
        &fixture.child_cache,
        tp_runtime::query_deadline::QueryDeadline::start(),
    )
    .err()
    .context("fixture must deny opening the index")?;
    assert!(tp_index::store::is_index_cannot_open(&error), "{error:#}");
    for words in [
        vec!["search", "sym:WorktreeOnlySymbol"],
        vec!["map", "src/only.rs"],
    ] {
        let fallback = json(invoke(
            &fixture.worktree,
            &fixture.child_cache,
            &words,
            &[],
        )?)?;
        assert_eq!(
            fallback["coverage"]["state"], "parent_fallback",
            "{fallback}"
        );
        assert!(
            !fallback["hits"].as_array().unwrap().is_empty(),
            "{fallback}"
        );
    }
    fs::remove_file(fixture.main_cache.join("index.sqlite3"))?;
    let next = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["more", &cursor],
        &[],
    )?)?;
    assert_eq!(next["generation"], fixture.parent_generation, "{next}");
    let continued = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", current_cursor],
        &[],
    )?)?;
    assert_eq!(continued["verified"], false, "{continued}");
    assert_eq!(continued["source"], "current_file", "{continued}");
    assert_eq!(continued["revision"], current["revision"], "{continued}");
    assert_eq!(continued["start"], cursor_offset, "{continued}");
    assert_eq!(continued["end"], current["end"], "{continued}");
    assert!(
        continued["lines"]
            .as_array()
            .unwrap()
            .first()
            .is_some_and(|line| {
                line["start"] == cursor_offset
                    && line["text"].as_str().unwrap_or_default().contains(&format!(
                        "child_current_line_{:03}",
                        current["lines"].as_array().unwrap().len() + 1
                    ))
            }),
        "continuation must advance to the next current worktree line: {continued}"
    );
    if let Some(next) = continued["next"].as_str() {
        let (next_span, next_revision, next_offset) = stateless_cursor_parts(next)?;
        assert_eq!(next_span, cursor_span);
        assert_eq!(next_revision, cursor_revision);
        assert_eq!(
            continued["lines"].as_array().unwrap().last().unwrap()["end"],
            next_offset,
            "next cursor must start at the first unread byte: {continued}"
        );
        assert!(next_offset > cursor_offset, "{continued}");
    }
    fs::set_permissions(&child_database, fs::Permissions::from_mode(0o600))?;

    let moved = fixture.scratch.path().join("replaced-worktree");
    fs::rename(&fixture.worktree, &moved)?;
    fs::create_dir(&fixture.worktree)?;
    fs::copy(moved.join(".git"), fixture.worktree.join(".git"))?;
    let error = invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["more", &cursor],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("stale_result: linked worktree was replaced"),
        "{error}"
    );
    Ok(())
}

#[test]
fn no_daemon_read_serves_parent_hit_promptly_while_child_writer_is_held() -> Result<()> {
    if !in_isolated_child("no_daemon_read_serves_parent_hit_promptly_while_child_writer_is_held")? {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    fs::create_dir_all(&fixture.child_cache)?;
    let lease = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(fixture.child_cache.join("index.lock"))?;
    lease.lock()?;
    let options = crate::cli::parse(&[
        "--root".into(),
        fixture.worktree.display().to_string(),
        "--cache".into(),
        fixture.child_cache.display().to_string(),
        "--no-daemon".into(),
        "--format".into(),
        "json".into(),
        "--diagnostics".into(),
        "off".into(),
        "search".into(),
        "sym:WorktreeOnlySymbol".into(),
    ])?;

    let _budget = tp_runtime::output::OutputBudget::new(options.budget)?;
    let started = Instant::now();
    let output = crate::cli::local(&fixture.worktree, &fixture.child_cache, &options, false)?;
    let elapsed = started.elapsed();
    // Waiting for the held lease would spend the whole maintenance slice.
    assert!(
        elapsed < tp_index::store::INLINE_MAINTENANCE_MAX,
        "parent cache hit took {elapsed:?}: {output}"
    );
    let response = json(output)?;
    assert_eq!(
        response["coverage"]["parent_index"]["generation"], fixture.parent_generation,
        "{response}"
    );
    assert!(
        response["hits"]
            .as_array()
            .is_some_and(|hits| hits.iter().any(|hit| hit["name"] == "WorktreeOnlySymbol")),
        "{response}"
    );
    assert_unpublished_index(&fixture.worktree, &fixture.child_cache)?;
    drop(lease);
    Ok(())
}

#[test]
fn subdirectory_search_and_path_batch_share_the_repository_journal() -> Result<()> {
    use super::workspace_emission::wait_for_stage;
    use crate::cli::{cache_path, emission::execute};
    use crate::diagnostics::{DiagnosticStore, DiagnosticsMode, EventStage};
    use tp_kernel::path_codec::encode_path;

    if !in_isolated_child("subdirectory_search_and_path_batch_share_the_repository_journal")? {
        return Ok(());
    }
    let fixture = WorktreeFixture::new()?;
    let root = fixture.main.canonicalize()?;
    let nested = root.join("src");
    let cache = cache_path(&root, None)?;
    DiagnosticStore::open(&cache, DiagnosticsMode::Metadata)?;
    let invoke = |words: &[&str]| {
        let mut args = vec![
            "--no-workspace".into(),
            "--no-daemon".into(),
            "--implicit-root".into(),
            "--root".into(),
            nested.display().to_string(),
        ];
        args.extend(words.iter().map(|word| (*word).to_owned()));
        let mut stderr = Vec::new();
        let exit = execute(&args, &mut Vec::new(), &mut stderr);
        assert_eq!(exit, 0, "{}", String::from_utf8_lossy(&stderr));
    };
    invoke(&["search", "sym:SharedThing"]);
    let server = wait_for_stage(&cache, EventStage::Server, 1);
    let search = wait_for_stage(&cache, EventStage::Delivery, 1);
    assert_eq!(server[0].context.request_id, search[0].context.request_id);
    assert_eq!(search[0].emitted.len(), 1);
    let repository = encode_path(&root);
    assert_eq!(search[0].emitted[0].repository, repository);
    assert_eq!(search[0].emitted[0].path, "src/lib.rs");

    fs::write(root.join("README.md"), "repository file\n")?;
    invoke(&["show", "path:lib.rs:1-1", "path:README.md"]);
    let receipts = wait_for_stage(&cache, EventStage::Delivery, 2);
    let batch = receipts
        .iter()
        .find(|event| event.context.request_id != search[0].context.request_id)
        .context("expected a separate receipt for the batch")?;
    assert_eq!(batch.emitted.len(), 2);
    for (identity, path) in batch.emitted.iter().zip(["src/lib.rs", "README.md"]) {
        assert_eq!(identity.repository, repository);
        assert_eq!(identity.owner_root.as_deref(), Some(repository.as_str()));
        assert_eq!(identity.path, path);
        assert!(identity.source_body);
    }
    assert!(!cache_path(&nested, None)?.join("diagnostics").exists());
    let pinned = crate::cli::parse(&[
        "--no-workspace".into(),
        "--root".into(),
        nested.display().to_string(),
        "show".into(),
        "path:lib.rs".into(),
    ])?;
    let (selected, selected_cache, _, _) = crate::workspace::diagnostic_location(&pinned)?;
    assert_eq!(selected, nested);
    assert_eq!(selected_cache, cache_path(&nested, None)?);
    Ok(())
}

#[test]
fn parent_file_hit_handle_shows_changed_worktree_file() -> Result<()> {
    if !in_isolated_child("parent_file_hit_handle_shows_changed_worktree_file")? {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    let found = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["search", "file:src/lib.rs"],
        &[],
    )?)?;
    let hit = &found["hits"][0];
    assert_eq!(hit["differs"], true, "{found}");
    let handle = hit["handle"].as_str().context("file hit has no handle")?;
    let shown = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", handle],
        &[],
    )?)?;
    assert_eq!(shown["verified"], true, "{shown}");
    assert_eq!(
        shown["served_from"], "main index; re-extracted in worktree",
        "{shown}"
    );
    assert!(
        shown["lines"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("worktree_marker")),
        "{shown}"
    );
    Ok(())
}

#[test]
fn parent_hit_handle_names_absent_worktree_file_divergence() -> Result<()> {
    if !in_isolated_child("parent_hit_handle_names_absent_worktree_file_divergence")? {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    let found = json(invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["search", "file:src/lib.rs"],
        &[],
    )?)?;
    let handle = found["hits"][0]["handle"]
        .as_str()
        .context("file hit has no handle")?
        .to_owned();
    fs::remove_file(fixture.worktree.join("src/lib.rs"))?;
    let error = invoke(
        &fixture.worktree,
        &fixture.child_cache,
        &["show", &handle],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(error.starts_with("source_unavailable:"), "{error}");
    assert!(
        error.contains("absent in this worktree") && error.contains("parent index"),
        "{error}"
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end explicit-cache parent-read test"
)]
fn explicit_cache_reads_through_parent_and_keeps_selected_result_identity() -> Result<()> {
    if !in_isolated_child("explicit_cache_reads_through_parent_and_keeps_selected_result_identity")?
    {
        return Ok(());
    }

    let fixture = WorktreeFixture::new()?;
    let custom_cache = fixture.scratch.path().join("custom-worktree-cache");
    fs::create_dir_all(&custom_cache)?;
    let explicit_cache = [
        "--cache".to_owned(),
        custom_cache.display().to_string(),
        "--no-daemon".to_owned(),
    ];
    let search_options = [
        explicit_cache[0].clone(),
        explicit_cache[1].clone(),
        explicit_cache[2].clone(),
        "--limit".to_owned(),
        "1".to_owned(),
    ];
    let search = json(invoke(
        &fixture.worktree,
        &custom_cache,
        &["search", "sym:WorktreeOnlySymbol"],
        &search_options,
    )?)?;
    assert!(
        search["hits"]
            .as_array()
            .is_some_and(|hits| !hits.is_empty()),
        "explicit-cache search reads through the verified parent: {search}"
    );
    assert_eq!(
        search["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    let handle = search["hits"][0]["handle"]
        .as_str()
        .context("parent hit has no handle")?
        .to_owned();
    let cursor = search["next"]
        .as_str()
        .context("parent search must paginate")?
        .to_owned();
    assert_eq!(
        saved_generation(&fixture.worktree, &custom_cache, &handle)?,
        fixture.parent_generation,
        "result handles use the selected cache and retain their parent generation"
    );

    let shown = json(invoke(
        &fixture.worktree,
        &custom_cache,
        &["show", &handle],
        &explicit_cache,
    )?)?;
    assert!(
        shown["lines"].as_array().unwrap().iter().any(|line| {
            line["text"]
                .as_str()
                .unwrap_or_default()
                .contains("WorktreeOnlySymbol")
        }),
        "saved parent show uses current worktree bytes: {shown}"
    );

    let next = json(invoke(
        &fixture.worktree,
        &custom_cache,
        &["more", &cursor],
        &explicit_cache,
    )?)?;
    assert_eq!(next["generation"], fixture.parent_generation, "{next}");
    assert_eq!(
        next["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    let context_error = invoke(
        &fixture.worktree,
        &custom_cache,
        &["ctx", &handle],
        &explicit_cache,
    )
    .unwrap_err()
    .to_string();
    assert!(context_error.contains("stale_result"), "{context_error}");

    let map = json(invoke(
        &fixture.worktree,
        &custom_cache,
        &["map", "src/lib.rs"],
        &explicit_cache,
    )?)?;
    assert_eq!(
        map["coverage"]["parent_index"]["generation"],
        fixture.parent_generation
    );
    assert!(
        map["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["name"] == "worktree_only_helper"),
        "explicit-cache map uses the parent index with worktree bytes: {map}"
    );

    let wrong_root_cache = fixture.scratch.path().join("wrong-root-cache");
    let mut foreign = tp_index::store::Store::open(&fixture.main, &wrong_root_cache)?;
    foreign.index()?;
    drop(foreign);
    let wrong_root_error = invoke(
        &fixture.worktree,
        &wrong_root_cache,
        &["search", "sym:WorktreeOnlySymbol"],
        &["--cache".into(), wrong_root_cache.display().to_string()],
    )
    .unwrap_err()
    .to_string();
    assert!(
        wrong_root_error.contains("cache belongs to another repository root"),
        "a custom cache with the wrong identity must not fall back to the parent: {wrong_root_error}"
    );

    assert!(custom_cache.join("results.sqlite3").is_file());
    assert!(!custom_cache.join("index.sqlite3").exists());
    fixture.assert_child_unpublished();
    assert_eq!(
        fixture.current_parent_generation()?,
        fixture.parent_generation
    );
    Ok(())
}
