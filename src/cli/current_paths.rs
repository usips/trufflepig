//! Explicit path reads share one checkout and deadline, with a separate page per target.
use super::Arguments;
use crate::cli_errors::{ErrorCodeExt, error_code};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fmt;
use tp_index::source::{AcquiredSource, render_owned};
use tp_kernel::{
    coded_error::ErrorCode,
    output_format::{MAX_BUDGET, OutputFormat},
};
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

pub(super) const MAX_PATHS: usize = 8;

/// A completed batch with failed entries still delivers its ordered evidence.
pub(super) struct FailedReads {
    pub(super) response: Box<str>,
    failed: usize,
}

impl fmt::Display for FailedReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let noun = if self.failed == 1 { "path" } else { "paths" };
        write!(
            f,
            "show failed for {} {noun}, see per-file errors",
            self.failed
        )
    }
}

impl fmt::Debug for FailedReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for FailedReads {}

pub(super) fn validate(options: &Arguments) -> Result<()> {
    if options.is_symbol_show() {
        ensure!(
            !options.words[2..]
                .iter()
                .any(|word| word.starts_with("path:")),
            coded!(
                Usage,
                "read symbols and paths separately, use file: to filter a symbol query"
            )
        );
    }
    if !options.is_path_batch() {
        return Ok(());
    }
    let targets = &options.words[1..];
    ensure!(
        targets.len() <= MAX_PATHS && targets.iter().all(|target| target.starts_with("path:")),
        coded!(
            Usage,
            "show accepts up to {MAX_PATHS} explicit paths, e.g. show path:a.rs:1-3 path:b.rs:4-6"
        )
    );
    ensure!(
        options.side.is_none(),
        coded!(InvalidSide, "current path reads have no historical side")
    );
    let maximum = MAX_BUDGET / targets.len();
    ensure!(
        options.budget <= maximum,
        coded!(
            InvalidBudget,
            "maximum per path for {} reads is {maximum} tokens",
            targets.len()
        )
    );
    Ok(())
}

pub(crate) fn render(
    options: &Arguments,
    deadline: &QueryDeadline,
    metadata: &Value,
    acquire: impl Fn(&str) -> Result<AcquiredSource>,
) -> Result<String> {
    // Workspace defaults may have changed the effective per-file budget.
    validate(options)?;
    let targets = &options.words[1..];
    let format = options.output_format();
    let check = || {
        ensure!(
            !deadline.expired(),
            coded!(TimedOut, "query deadline expired")
        );
        Ok::<_, anyhow::Error>(())
    };
    let read = |target: &str, budget: &OutputBudget| -> Result<String> {
        check()?;
        let source = acquire(target)?;
        check()?;
        let page = render_owned(source, budget, metadata)
            .map_err(|error| error.classify_deadline(deadline))?;
        check()?;
        Ok(page)
    };
    if let [target] = targets {
        return read(
            target,
            &OutputBudget::new(options.budget)?.with_format(format),
        );
    }

    // Leave room for the JSON object, array and delimiters. Verify the final
    // serialization as well because token boundaries may cross page edges.
    let framing = if format == OutputFormat::Json { 4 } else { 0 };
    let budget = OutputBudget::new(options.budget.saturating_sub(framing))?.with_format(format);
    let mut failed = 0;
    let mut pages = Vec::with_capacity(targets.len());
    for (index, target) in targets.iter().enumerate() {
        let page = match read(target, &budget) {
            Ok(page) => page,
            Err(error) if ErrorCode::TimedOut.is_anywhere_in(&error) => return Err(error),
            Err(error) => {
                check()?;
                failed += 1;
                error_page(options, &budget, target, index + 1, &error)?
            }
        };
        pages.push(page);
    }
    let response = match format {
        OutputFormat::Json => {
            let mut out = String::with_capacity(16 + pages.iter().map(String::len).sum::<usize>());
            out.push_str("{\"reads\":[");
            for (index, page) in pages.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(page.trim_end());
            }
            out.push_str("]}\n");
            out
        }
        OutputFormat::Lines => pages.concat(),
    };
    let total = OutputBudget::new(options.budget * targets.len())?;
    ensure!(
        total.fits(&response),
        coded!(
            BudgetTooSmall,
            "complete path batch exceeds {} tokens",
            total.limit
        )
    );
    check()?;
    if failed != 0 {
        return Err(FailedReads {
            response: response.into(),
            failed,
        }
        .into());
    }
    Ok(response)
}

fn error_page(
    options: &Arguments,
    budget: &OutputBudget,
    target: &str,
    ordinal: usize,
    error: &anyhow::Error,
) -> Result<String> {
    let mut child = options.clone();
    child.words.truncate(2);
    child.words[1] = target.to_owned();
    let code = error_code(error).unwrap_or(ErrorCode::SourceUnavailable);
    let hint = if code == ErrorCode::BudgetTooSmall {
        Some(format!(
            "for this path alone, {}",
            super::emission::retry_hint(options.budget)
        ))
    } else {
        super::usage_hints::read_error_hint(&child, error)
    };
    let message = match hint {
        Some(hint) => format!("{error:#}; {hint}"),
        None => format!("{error:#}"),
    };
    let render = |label: &str, detail: &str| -> Result<String> {
        Ok(match budget.format {
            OutputFormat::Json => budget.encode(&json!({
                "target":label, "error":detail, "verified":false
            }))?,
            OutputFormat::Lines => format!(
                "{}\nerror: {}\nverified: false\n",
                label.replace(['\n', '\r'], " "),
                detail.replace(['\n', '\r'], " ")
            ),
        })
    };
    for detail in [message.as_str(), code.as_str()] {
        let page = render(target, detail)?;
        if budget.fits(&page) {
            return Ok(page);
        }
    }
    let page = render(&format!("#{ordinal}"), code.as_str())?;
    ensure!(
        budget.fits(&page),
        coded!(
            BudgetTooSmall,
            "per-file error does not fit the path budget"
        )
    );
    Ok(page)
}

#[cfg(test)]
mod tests;
