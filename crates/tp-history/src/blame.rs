use super::{
    GitOid, History, MAX_BLOB_BYTES, OutputBudget, Path, Result, Store, Value, commands,
    comparison, history_error::HistoryContext, staging, targets,
};
use serde_json::json;
use tp_kernel::coded_error::CodedContext;

struct BlameSource {
    bytes: Vec<u8>,
    blob: Option<GitOid>,
    revision: Option<String>,
    publication: Option<tp_index::store::Publication>,
    endpoint: &'static str,
}

fn resolve_blame_source(
    history: &History,
    store: &Store,
    target: &targets::Target,
) -> Result<BlameSource> {
    if let Some(commit) = &target.commit {
        let tree = comparison::tree(history, Some(commit))?;
        let file = tree.get(&target.path).with_coded_context(|| {
            coded!(HistoryUnavailable, "path is absent at selected commit")
        })?;
        let source = comparison::source(history, commit, file)?;
        return Ok(BlameSource {
            bytes: history.repository.blob(&source.blob)?,
            blob: Some(source.blob),
            revision: None,
            publication: None,
            endpoint: "historical_commit",
        });
    }
    ensure_captured_head(history)?;
    let tree = comparison::tree(history, Some(&history.tip))?;
    let file = tree.get(&target.path).with_coded_context(|| {
        coded!(
            HistoryUnavailable,
            "untracked path has no captured HEAD ancestry"
        )
    })?;
    if !matches!(file.mode.as_str(), "100644" | "100755") {
        return Err(coded!(HistoryUnavailable, "blame requires a regular file").into());
    }
    let (bytes, revision, publication) = published_source(store, target)?;
    Ok(BlameSource {
        bytes,
        blob: None,
        revision: Some(revision),
        publication: Some(publication),
        endpoint: "published_working_tree",
    })
}

fn parse_blame_runs(output: &[u8], bytes: &[u8], first: usize, count: usize) -> Result<Vec<Value>> {
    let mut runs: Vec<Value> = Vec::with_capacity(128);
    let mut retained_runs = staging::StagingBudget::new(staging::HUNK_BYTES);
    let mut pending = None;
    let mut ignored_line = false;
    let mut unblamable = false;
    let mut expected_lines = bytes
        .split_inclusive(|&byte| byte == b'\n')
        .enumerate()
        .skip(first - 1)
        .take(count);
    for line in output.split(|&b| b == b'\n') {
        if line.first() == Some(&b'\t') {
            let (oid, original, final_line) = pending
                .take()
                .with_coded_context(|| coded!(HistoryUnavailable, "incomplete blame record"))?;
            let (index, expected) = expected_lines.next().with_coded_context(|| {
                coded!(HistoryUnavailable, "unexpected blame source line")
            })?;
            let expected = expected.strip_suffix(b"\n").unwrap_or(expected);
            if !(line[1..] == *expected && final_line == index as u64 + 1) {
                return Err(coded!(
                    HistoryUnavailable,
                    "Git attributes transformed supplied source bytes"
                )
                .into());
            }
            if let Some(last) = runs.last_mut().filter(|r| {
                r["commit"] == json!(oid)
                    && r["original_start"].as_u64().unwrap_or(0) + r["lines"].as_u64().unwrap_or(0)
                        == original
                    && r["start_line"].as_u64().unwrap_or(0) + r["lines"].as_u64().unwrap_or(0)
                        == final_line
                    && r["ignored"] == json!(ignored_line)
                    && r["unblamable"] == json!(unblamable)
            }) {
                last["lines"] = json!(last["lines"].as_u64().unwrap_or(0) + 1);
            } else {
                // Reserve the run, JSON container clone, and serialized response together.
                retained_runs.reserve(3 * 1024)?;
                runs.push(json!({"commit":oid,"original_start":original,"start_line":final_line,"lines":1,"ignored":ignored_line,"unblamable":unblamable}));
            }
            ignored_line = false;
            unblamable = false;
        } else if line == b"ignored" {
            ignored_line = true;
        } else if line == b"unblamable" {
            unblamable = true;
        } else if let Ok(text) = std::str::from_utf8(line) {
            let fields = text.split_whitespace().collect::<Vec<_>>();
            if fields.len() >= 3 && GitOid::parse(fields[0]).is_ok() {
                pending = Some((
                    fields[0].to_owned(),
                    fields[1].parse::<u64>()?,
                    fields[2].parse::<u64>()?,
                ));
            }
        }
    }
    if !(expected_lines.next().is_none() && pending.is_none()) {
        return Err(coded!(HistoryUnavailable, "incomplete blame source coverage").into());
    }
    Ok(runs)
}

pub(super) fn blame(
    history: &History,
    store: &mut Store,
    target: &str,
    raw: bool,
    ignore_revs_file: Option<&Path>,
    budget: &OutputBudget,
) -> Result<String> {
    let target = match commands::select(store, Some(target), budget)? {
        Ok(target) => target.context("missing target")?,
        Err(response) => return Ok(response),
    };
    let decoded = tp_kernel::path_codec::decode_path(&target.path)?;
    let path = history
        .repository
        .repository_path(decoded.to_str().context("blame path is not UTF-8")?)?;
    let source = resolve_blame_source(history, store, &target)?;
    let span = target
        .span
        .unwrap_or(tp_kernel::identity::ByteSpan::new(0, source.bytes.len())?)
        .validate(source.bytes.len())?;
    let (first, last) =
        tp_index::source::line_span(&source.bytes, span.start_usize(), span.end_usize());
    let range = format!("{first},{last}");
    let mut args = vec![
        "blame",
        "--first-parent",
        "--line-porcelain",
        "-L",
        range.as_str(),
    ];
    if !raw {
        args.extend(["-M", "-w"]);
    }
    let ignored = ignore_revs_file.map(|p| p.canonicalize()).transpose()?;
    if let Some(path) = &ignored {
        if !(path.is_file() && path.metadata()?.len() <= MAX_BLOB_BYTES as u64) {
            return Err(coded!(HistoryResourceLimited, "invalid ignore revisions file").into());
        }
        args.extend([
            "--ignore-revs-file",
            path.to_str()
                .context("ignore revisions file requires UTF-8")?,
        ]);
    }
    let commit_hex = target.commit.as_ref().map(GitOid::to_hex);
    if let Some(commit) = commit_hex.as_deref() {
        args.push(commit);
    } else {
        args.extend(["--contents", "-"]);
    }
    args.extend(["--", path.as_str()]);
    let output = if span.start == span.end {
        Vec::new()
    } else if target.commit.is_some() {
        history.repository.run(&args)?
    } else {
        history.repository.run_with_input(&args, &source.bytes)?
    };
    if target.commit.is_none() {
        ensure_captured_head(history)?;
    }
    let count = if span.start == span.end {
        0
    } else {
        last - first + 1
    };
    let mut runs = parse_blame_runs(&output, &source.bytes, first, count)?;
    let total = runs.len();
    loop {
        let value = json!({"operation":"blame","tip":history.tip,"path":target.path,"commit":target.commit,"blob":source.blob,"revision":source.revision,"publication":source.publication,"endpoint":source.endpoint,"first_parent":true,"movement":!raw,"ignore_whitespace":!raw,"runs":runs,"runs_total":total,"truncated":runs.len()<total,"tokenizer":"o200k_base"});
        let text = budget.encode(&value)?;
        if budget.fits(&text) && (!runs.is_empty() || total == 0) {
            return Ok(text);
        }
        if runs.pop().is_none() {
            return Err(coded!(BudgetTooSmall, "attribution run does not fit").into());
        }
    }
}

fn ensure_captured_head(history: &History) -> Result<()> {
    if history.repository.resolve("HEAD")? != history.tip {
        return Err(coded!(
            HistoryChanged,
            "HEAD moved during supplied-buffer blame; retry with a new captured tip"
        )
        .into());
    }
    Ok(())
}

fn published_source(
    store: &Store,
    target: &targets::Target,
) -> Result<(Vec<u8>, String, tp_index::store::Publication)> {
    store.with_publication(|conn, publication| {
        let revision: Option<String> = conn
            .query_row(
                "SELECT revision FROM files WHERE path=?1",
                [&target.path],
                |row| row.get(0),
            )
            .with_coded_context(|| coded!(HistoryUnavailable, "path has no published source"))?;
        let revision = revision
            .with_coded_context(|| coded!(HistoryUnavailable, "published path is excluded"))?;
        if let Some(expected) = &target.revision
            && expected != &revision
        {
            return Err(
                coded!(StaleSource, "target revision differs from published source").into(),
            );
        }
        let size: i64 = conn.query_row(
            "SELECT length FROM contents WHERE revision=?1",
            [&revision],
            |row| row.get(0),
        )?;
        if !(size >= 0 && size as u64 <= MAX_BLOB_BYTES as u64) {
            return Err(coded!(
                HistoryResourceLimited,
                "published source exceeds blob limit"
            )
            .into());
        }
        let bytes = tp_index::store::read_content(conn, &revision)
            .map_err(|error| {
                if error.is_damaged_contents() {
                    coded!(HistoryUnavailable, "published source identity mismatch").into()
                } else {
                    crate::HistoryError::from(error)
                }
            })?
            .with_coded_context(|| coded!(HistoryUnavailable, "path has no published source"))?;
        if tp_kernel::identity::ContentRevision::of(&bytes)
            != tp_kernel::identity::ContentRevision::parse(&revision)?
        {
            return Err(coded!(HistoryUnavailable, "published source identity mismatch").into());
        }
        Ok((bytes, revision, publication.clone()))
    })
}

#[cfg(test)]
mod tests;
