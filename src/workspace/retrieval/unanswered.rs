//! The error of a query that none of its selected members could answer.
use crate::workspace::result_cache::IndexProgressSource;
use serde_json::Value;
use tp_kernel::coded_error::CodedError;

/// `index_warming` while any selected index is on its way, because then waiting
/// helps; otherwise `workspace_unavailable` with each member's reason.
pub(super) fn no_member_answered(coverage: &[Value]) -> CodedError {
    let member = |row: &Value| row["member"].as_str().unwrap_or("member").to_owned();
    let warming: Vec<&Value> = coverage
        .iter()
        .filter(|row| row["state"] == "warming")
        .collect();
    let Some(first) = warming.first() else {
        let reasons: Vec<String> = coverage
            .iter()
            .map(|row| {
                let state = row["state"].as_str().unwrap_or("unavailable");
                match row["reason"].as_str() {
                    Some(reason) => format!("{} {state} ({reason})", member(row)),
                    None => format!("{} {state}", member(row)),
                }
            })
            .collect();
        return coded!(
            WorkspaceUnavailable,
            "no selected member can answer: {}",
            reasons.join("; ")
        );
    };
    let builds: Vec<String> = warming
        .iter()
        .map(|row| format!("the index of {} {}", member(row), build_state(row)))
        .collect();
    coded!(
        IndexWarming,
        "{}; the same command answers once it is published. Meanwhile `show --member {} path:FILE` reads a file",
        builds.join("; "),
        member(first)
    )
}

fn build_state(row: &Value) -> String {
    let source =
        serde_json::from_value::<IndexProgressSource>(row["index_progress_source"].clone()).ok();
    if let Some(running) = source.as_ref().and_then(IndexProgressSource::running_build) {
        return format!("is being built, for {} s so far", running.as_secs());
    }
    match source.as_ref().and_then(IndexProgressSource::read) {
        Some(progress) if !progress.maintenance_required => format!(
            "is partly built: {} files prepared, the next command continues",
            progress.completed_files
        ),
        _ => "is waiting to be built".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tp_kernel::coded_error::ErrorCode;

    #[test]
    fn a_running_build_is_named_with_its_age_and_nothing_else_is_advised() {
        let cache = tp_test_support::scratch_dir();
        let source = IndexProgressSource::capture(cache.path(), cache.path()).unwrap();
        let row = json!({"member":"cold","state":"warming","index_progress_source":source});
        let gone = json!({"member":"gone","state":"unavailable","reason":"no such directory"});
        let idle = no_member_answered(&[gone.clone(), row.clone()]);
        assert!(ErrorCode::IndexWarming.matches(&idle));
        assert!(
            idle.to_string().contains("cold is waiting to be built"),
            "{idle}"
        );

        let lease = std::fs::File::create(cache.path().join("index.lock")).unwrap();
        fs2::FileExt::lock_exclusive(&lease).unwrap();
        std::fs::create_dir(cache.path().join("stage-abc")).unwrap();
        let building = no_member_answered(&[row]);
        assert!(
            building
                .to_string()
                .contains("cold is being built, for 0 s"),
            "{building}"
        );
        for text in [idle.to_string(), building.to_string()] {
            assert!(
                !text.contains("--no-daemon") && !text.contains("ws status"),
                "{text}"
            );
        }

        let unavailable = no_member_answered(&[gone]);
        assert!(!ErrorCode::IndexWarming.matches(&unavailable));
        assert!(
            unavailable
                .to_string()
                .contains("gone unavailable (no such directory)")
        );
    }
}
