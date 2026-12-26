//! One client emission boundary for execution, parsing, and delivery failures.
mod outcome_classes;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use outcome_classes::error_outcome;

use super::emitted_evidence::{SavedEntries, capture_emitted};
use super::{Arguments, request_context};
use crate::diagnostics::{DiagnosticsMode, Operation, Outcome, RequestEvent};
use clap::{CommandFactory, Parser};
use serde_json::{Value, json};
use std::{io::Write, time::Instant};
use tp_runtime::build_identity::BuildIdentity;
use tp_runtime::output::OutputBudget;

#[expect(
    clippy::too_many_lines,
    reason = "single top-level CLI execution, error formatting, and exit-code emission"
)]
pub fn execute(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    BuildIdentity::install_current_exe(env!("CARGO_PKG_VERSION"));
    if let Some(answer) = super::board_api_probe::probe_board_api(args) {
        return match answer {
            Ok(output) => {
                if stdout.write_all(output.as_bytes()).is_ok() {
                    0
                } else {
                    2
                }
            }
            Err(error) => {
                let _ = writeln!(stderr, "{error:#}");
                2
            }
        };
    }
    let started = Instant::now();
    let mut stderr = CountingWriter {
        writer: stderr,
        accepted: 0,
    };
    let mut parsed =
        Arguments::try_parse_from(std::iter::once("trufflepig".into()).chain(args.iter().cloned()));
    if let Ok(options) = &mut parsed {
        options.resolve_root_selection(args);
    }
    let fallback;
    let options = match &parsed {
        Ok(options) => options,
        Err(_) => {
            fallback = fallback_options(args);
            &fallback
        }
    };
    let (mut context, context_error) = match request_context(options) {
        Ok(context) => (context, None),
        Err(error) => (
            tp_kernel::request_context::RequestContext::new(
                options.session.clone(),
                options.client.clone(),
            ),
            Some(format!("{error:#}")),
        ),
    };
    let mut operation = operation(options);
    let mut failed_reads = false;
    if let Some(value) = wrapper_request_id(operation) {
        context.request_id = value;
    }
    let skip_recording = options.no_cache
        || matches!(
            operation,
            Operation::ForgetLogs | Operation::Board | Operation::Feedback
        );
    let diagnostic_location = (context_error.is_none() && !skip_recording)
        .then(|| crate::workspace::diagnostic_location(options));
    let (response, outcome, mut exit_code) = match &parsed {
        Ok(options) if options.words.len() == 1 && options.words[0] == "help" => {
            operation = Operation::Help;
            let help = Arguments::command().render_long_help().to_string();
            (help, Outcome::Success, 0)
        }
        Ok(_) if let Some(message) = context_error => {
            let stderr_message = message.replace(['\n', '\r'], " ");
            let _ = writeln!(stderr, "{stderr_message}");
            (
                render(options.budget, &json!({"error":message})),
                Outcome::InvalidInput,
                2,
            )
        }
        Ok(_) => match super::retry::run_with_retry(args, options, &context) {
            Ok(text) => (text, Outcome::Success, 0),
            Err(error) => match error.downcast::<super::current_paths::FailedReads>() {
                Ok(reads) => {
                    failed_reads = true;
                    let _ = writeln!(stderr, "{reads}");
                    (reads.response.into_string(), Outcome::Failure, 2)
                }
                Err(error) => {
                    let hint = super::usage_hints::read_error_hint(options, &error)
                        .or_else(|| warming_read_hint(options, &error).map(str::to_owned));
                    let message = match hint {
                        Some(hint) => format!("{error:#}; {hint}"),
                        None => format!("{error:#}"),
                    };
                    let outcome = outcome_classes::error_outcome(&error);
                    let stderr_message = message.replace(['\n', '\r'], " ");
                    let stderr_message = if outcome == Outcome::BudgetTooSmall {
                        format!(
                            "{stderr_message}; {}",
                            retry_hint_for_args(args, options.budget)
                        )
                    } else {
                        stderr_message
                    };
                    let _ = writeln!(stderr, "{stderr_message}");
                    (
                        render(options.budget, &json!({"error":message})),
                        outcome,
                        crate::system::router_lifecycle::exit_status(&error).unwrap_or(2),
                    )
                }
            },
        },
        Err(error) => {
            let code = match error.kind() {
                clap::error::ErrorKind::DisplayHelp => {
                    operation = Operation::Help;
                    0
                }
                clap::error::ErrorKind::DisplayVersion => {
                    operation = Operation::Version;
                    0
                }
                _ => {
                    operation = Operation::Usage;
                    2
                }
            };
            let mut message = error.to_string();
            if code != 0
                && let Some(hint) = super::usage_hints::refused_option_hint(args)
            {
                // The parser's own tip offers the refused option back as query text.
                message = message
                    .split_inclusive('\n')
                    .filter(|line| !line.trim_start().starts_with("tip: to pass"))
                    .collect();
                message.push_str(&format!("tip: {hint}\n"));
            }
            // Usage errors also go to stderr, where wrappers classify them.
            if code != 0 {
                let _ = write!(stderr, "{message}");
            }
            (
                // Help, version, and usage errors are plain text and never
                // budgeted: a truncated usage summary is worse than a long one.
                message,
                if code == 0 {
                    Outcome::Success
                } else {
                    Outcome::InvalidInput
                },
                code,
            )
        }
    };
    // A batch carries successes and per-file errors together on stdout.
    let failed_lines = exit_code != 0 && options.format == "lines" && !failed_reads;
    let response = if options.budget == 0 || failed_lines {
        String::new()
    } else {
        response
    };
    let mut event = RequestEvent::new(context, operation, outcome);
    event.stderr_accepted_bytes = stderr.accepted;
    event.elapsed_micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let audited = std::env::var_os("TRUFFLEPIG_AUDIT_LANES").is_some_and(|value| value == "1");
    let response = delivered_page(options, &response, audited);
    match crate::diagnostics::emit_response(stdout, response) {
        Ok(receipt) => {
            if !receipt.complete {
                exit_code = 2;
            }
            event.receipt = Some(receipt);
        }
        Err(_) => exit_code = 2,
    }
    // Logging cannot replace or retry the response, including partial delivery.
    if !skip_recording && let Some(Ok((root, cache, workspace, member))) = diagnostic_location {
        event.workspace = workspace.clone();
        event.member = member;
        let saved = if workspace.is_some() {
            crate::workspace::resolve(options)
                .ok()
                .flatten()
                .and_then(|config| {
                    let cache_base = options
                        .cache
                        .as_deref()
                        .and_then(|path| std::path::absolute(path).ok());
                    crate::workspace::cache_path(&config, cache_base.as_deref()).ok()
                })
                .map(|workspace_cache| SavedEntries::workspace(&root, &workspace_cache))
        } else {
            Some(SavedEntries::singleton(&root, &cache))
        };
        capture_emitted(
            &root,
            response,
            &mut event,
            saved.as_ref(),
            options.words.get(1).map(String::as_str),
        );
        if matches!(operation, Operation::Search) && options.diagnostics == "detailed" {
            event.raw_query = Some(options.words[1..].join(" "));
        }
        // Deletion itself must leave no fresh journal or revived session behind.
        if !skip_recording {
            let _ =
                crate::diagnostics::best_effort_record(&cache, diagnostics_mode(options), event);
        }
    }
    exit_code
}

/// Only the emitting client consumes a wrapper ID. Daemons use the wire context.
fn wrapper_request_id(operation: Operation) -> Option<String> {
    if matches!(
        operation,
        Operation::Board | Operation::Feedback | Operation::Other
    ) {
        return None;
    }
    let value = std::env::var("TRUFFLEPIG_REQUEST_ID").ok()?;
    let id = uuid::Uuid::try_parse(&value).ok()?;
    let mut buffer = uuid::Uuid::encode_buffer();
    let canonical: &str = id.hyphenated().encode_lower(&mut buffer);
    (id.get_variant() == uuid::Variant::RFC4122
        && id.get_version() == Some(uuid::Version::Random)
        && value == canonical)
        .then_some(value)
}

pub(super) fn diagnostics_mode(options: &Arguments) -> DiagnosticsMode {
    match options.diagnostics.as_str() {
        "off" => DiagnosticsMode::Off,
        "detailed" => DiagnosticsMode::Detailed,
        _ => DiagnosticsMode::Metadata,
    }
}

pub(super) fn operation(options: &Arguments) -> Operation {
    match options
        .words
        .first()
        .map(String::as_str)
        .unwrap_or("status")
    {
        "show" => Operation::Show,
        "ctx" => Operation::Context,
        "more" => Operation::More,
        "refs" => Operation::References,
        "map" => Operation::Map,
        verb if verb.starts_with("refs:") => Operation::References,
        "hist-index" => Operation::HistoryIndex,
        "hist-status" => Operation::HistoryStatus,
        "hist" => Operation::History,
        "since" => Operation::Since,
        "diff" => Operation::Diff,
        "blame" => Operation::Blame,
        "index" | "init" => Operation::Index,
        "status" => Operation::Status,
        "doctor" => Operation::Doctor,
        "session" if options.words.get(1).is_some_and(|s| s == "start") => Operation::SessionStart,
        "session" => Operation::SessionEnd,
        "audit" => Operation::Audit,
        "forget-logs" => Operation::ForgetLogs,
        "board" | "board-serve" => Operation::Board,
        "feedback" => Operation::Feedback,
        "search" => Operation::Search,
        "serve" | "history-serve" | "stop" | "ws" | "workspace-serve" | "system"
        | "system-serve" | "semantic-check" => Operation::Other,
        _ => Operation::Usage,
    }
}

/// The page a caller receives: its lane line stays only for a caller that audits lanes.
fn delivered_page<'a>(options: &Arguments, response: &'a str, audited: bool) -> &'a str {
    let page_verb = matches!(
        options.words.first().map(String::as_str),
        Some("search" | "refs" | "map" | "more")
    );
    if audited || !page_verb || options.format != "lines" {
        return response;
    }
    tp_kernel::output_format::lines_format::without_lanes(response)
}

fn retry_budget(current: usize) -> Option<usize> {
    let maximum = tp_kernel::output_format::MAX_BUDGET;
    (current < maximum).then(|| current.saturating_mul(2).max(2_000).min(maximum))
}

pub(super) fn retry_hint(current: usize) -> String {
    match retry_budget(current) {
        Some(suggestion) => format!("retry with -b {suggestion}"),
        None => format!(
            "maximum budget is {}; narrow the request",
            tp_kernel::output_format::MAX_BUDGET
        ),
    }
}

/// Names the reads that need no published index when a read refusal is `index_warming`.
pub(super) fn warming_read_hint(
    options: &Arguments,
    error: &anyhow::Error,
) -> Option<&'static str> {
    use crate::cli_errors::ErrorCodeExt as _;
    let verb = options.words.first().map(String::as_str);
    (!options.no_cache
        && matches!(verb, Some("search" | "refs" | "map" | "show"))
        && tp_kernel::coded_error::ErrorCode::IndexWarming.is_anywhere_in(error))
    .then_some(
        "while the index warms, read current bytes with `show path:FILE[:START-END]`, or add `--no-cache` to `search`, `refs NAME`, `map PATH`, or `show sym:NAME`",
    )
}

pub(super) fn retry_hint_for_args(args: &[String], fallback_budget: usize) -> String {
    let effective_budget = super::parse(args)
        .map(|options| options.budget)
        .unwrap_or(fallback_budget);
    retry_hint(effective_budget)
}

fn render(limit: usize, value: &Value) -> String {
    let Ok(budget) = OutputBudget::new(limit.min(1_000_000)) else {
        return String::new();
    };
    budget
        .render(value)
        .or_else(|_| budget.render(&json!({"error":"budget_too_small"})))
        .unwrap_or_default()
}

/// Preserve delivery and diagnostic scope even when clap rejects another option.
fn fallback_options(args: &[String]) -> Arguments {
    let mut options = Arguments::default();
    for (index, arg) in args.iter().enumerate() {
        match arg.as_str() {
            "--" => break,
            "--implicit-root" => options.implicit_root = true,
            "--no-cache" => options.no_cache = true,
            "--no-workspace" => options.no_workspace = true,
            _ => {}
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
        let value = inline.or_else(|| {
            args.get(index + 1)
                .map(String::as_str)
                .filter(|value| !value.starts_with('-'))
        });
        if matches!(flag, "--root" | "--cache" | "--workspace" | "--member")
            && value.is_none_or(str::is_empty)
        {
            // An incomplete selector cannot establish a safe journal location.
            options.no_cache = true;
        }
        if let Some(value) = value {
            match flag {
                "--root" => options.root = value.into(),
                "--cache" => options.cache = Some(value.into()),
                "--workspace" => options.workspace = Some(value.into()),
                "--member" => options.member = Some(value.into()),
                "--diagnostics" => options.diagnostics = value.into(),
                "--session" => options.session = Some(value.into()),
                "--client" => options.client = Some(value.into()),
                "--format" => options.format = value.into(),
                "--budget" | "-b" => {
                    if let Ok(limit) = value.parse() {
                        options.budget = limit;
                    }
                }
                _ => (),
            }
        }
    }
    options.resolve_root_selection(args);
    options
}

struct CountingWriter<'a, W> {
    writer: &'a mut W,
    accepted: usize,
}
impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = self.writer.write(bytes)?;
        self.accepted = self.accepted.saturating_add(count);
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }
}
