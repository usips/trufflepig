use super::*;
use tp_board_domain::board_ids::PlanId;
use tp_board_domain::board_protocol::{CommitPlanLink, WORKER_REF_LIMIT, WorkerAddress};
use tp_kernel::identity::GitOid;

#[test]
fn vendor_attribution_uses_email_domain_and_retains_model_claim() {
    for (domain, label) in [
        ("Anthropic.com", "claude"),
        ("openai.com", "codex"),
        ("moonshot.ai", "kimi"),
        ("x.ai", "grok"),
        ("google.com", "gemini"),
        ("qwen.ai", "qwen"),
        ("meta.com", "muse"),
        ("muse.ai", "muse"),
        ("minimax.io", "minimax"),
    ] {
        let coauthor = parse_coauthor(&format!("Model claim <agent@{domain}>")).unwrap();
        assert_eq!(coauthor.harness.as_str(), label);
        assert_eq!(coauthor.model, "Model claim");
    }
    assert_eq!(
        parse_coauthor("Human <a@openai.com.evil.test>")
            .unwrap()
            .harness
            .as_str(),
        "git:a@openai.com.evil.test"
    );
}

#[test]
fn muse_coauthor_domains_map_by_domain_without_using_the_name() {
    for email in ["noreply@meta.com", "muse-spark@meta.com", "noreply@muse.ai"] {
        let coauthor = parse_coauthor(&format!("Muse Spark <{email}>")).unwrap();
        assert_eq!(coauthor.harness.as_str(), "muse", "{email}");
        assert_eq!(coauthor.email, email);
    }

    assert_eq!(
        parse_coauthor("Claude <noreply@muse.ai>")
            .unwrap()
            .harness
            .as_str(),
        "muse"
    );
    assert_eq!(
        parse_coauthor("Muse Spark <agent@example.test>")
            .unwrap()
            .harness
            .as_str(),
        "git:agent@example.test"
    );
    assert_eq!(
        parse_coauthor("Muse Spark <agent@muse.ai.attacker.test>")
            .unwrap()
            .harness
            .as_str(),
        "git:agent@muse.ai.attacker.test"
    );
}

#[test]
fn unknown_claim_attribution_retains_exact_coauthor_identity() {
    let first = parse_coauthor("First model <a@example.test>").unwrap();
    let second = parse_coauthor("Second model <b@example.test>").unwrap();
    assert!(coauthors_match_claim(
        std::slice::from_ref(&first),
        AgentVendor::Unknown,
        &first.harness,
    ));
    assert!(!coauthors_match_claim(
        std::slice::from_ref(&second),
        AgentVendor::Unknown,
        &first.harness,
    ));
    assert!(!coauthors_match_claim(
        std::slice::from_ref(&first),
        AgentVendor::Codex,
        &HarnessLabel::parse("codex").unwrap(),
    ));
    assert!(coauthors_match_claim(
        &[],
        AgentVendor::Human,
        &HarnessLabel::parse("cli").unwrap(),
    ));
    assert!(!coauthors_match_claim(
        &[],
        AgentVendor::Codex,
        &HarnessLabel::parse("codex").unwrap(),
    ));
}

#[test]
fn invalid_utf8_record_is_skipped_without_losing_raw_count() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let valid = format!("\0{oid}\01700000000\0Fixture <f@example.test>\0valid\0Plan: P7\0\0\0\0\n");
    let mut bytes = valid.as_bytes().to_vec();
    bytes.extend_from_slice(
        b"\0\xff\x001700000000\0Fixture <f@example.test>\0invalid oid\0Plan: P7\0\0\0\0",
    );
    bytes.extend_from_slice(valid.as_bytes());
    let parsed = parse_log(&bytes, &key).unwrap();
    assert_eq!(parsed.record_count, 3);
    assert_eq!(parsed.records.len(), 2);
    assert_eq!(parsed.warnings.len(), 1);
}

#[test]
fn incomplete_framing_is_rejected_without_partial_records() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    assert!(parse_log(b"\0bad\0record", &key).is_err());
    assert!(parse_coauthor("Model <email>").is_err());
}

#[test]
fn malformed_plan_task_value_warns_without_dropping_valid_link() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: P7\0Plan-Task: P7.1\x1dPlan-Task: garbage\0\0\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert_eq!(
        parsed.records[0].commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(7).unwrap(),
            task_ordinal: Some(1),
        }]
    );
    assert_eq!(parsed.warnings.len(), 1);
    assert!(
        parsed.warnings[0].contains("malformed Plan-Task"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
}

#[test]
fn malformed_plan_value_warns_without_dropping_valid_link() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: P7\x1dPlan: garbage\0\0\0\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert_eq!(
        parsed.records[0].commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(7).unwrap(),
            task_ordinal: None,
        }]
    );
    assert_eq!(parsed.warnings.len(), 1);
    assert!(
        parsed.warnings[0].contains("malformed Plan:"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
}

#[test]
fn all_bad_plan_values_still_record_the_commit() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes =
        format!("\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: garbage\0\0\0\0\n");
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert!(parsed.records[0].commit.plans.is_empty());
    assert!(parsed.records[0].has_plan_trailer);
    assert_eq!(parsed.warnings.len(), 1);
}

#[test]
fn mismatched_plan_task_warns() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: P4\0Plan-Task: P3.4\0\0\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert_eq!(
        parsed.records[0].commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(4).unwrap(),
            task_ordinal: None,
        }],
        "a task of another plan never links"
    );
    assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
    assert!(
        parsed.warnings[0].contains("plan_task_without_plan"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
    assert!(
        parsed.warnings[0].contains(&oid),
        "warning must name the commit: {}",
        parsed.warnings[0]
    );
}

#[test]
fn latin1_author_decodes_lossily_with_warning() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let mut bytes = format!("\0{oid}\01700000000\0").into_bytes();
    bytes.extend_from_slice(b"Caf\xe9 <c@example.test>");
    bytes.extend_from_slice(b"\0subject\0Plan: P7\0\0\0\0\n");
    let parsed = parse_log(&bytes, &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert_eq!(
        parsed.records[0].commit.author,
        "Caf\u{fffd} <c@example.test>"
    );
    assert!(!parsed.records[0].commit.plans.is_empty());
    assert_eq!(parsed.warnings.len(), 1);
    assert!(
        parsed.warnings[0].contains("author"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
}

#[test]
fn final_paragraph_trailers_seen_by_git_do_not_warn() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: P7\0Plan-Task: P7.3\0\0Co-authored-by: Model claim <noreply@openai.com>\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert_eq!(parsed.records[0].commit.plans.len(), 1);
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
}

#[test]
fn plan_task_trailer_without_plan_warns_and_stays_unlinked() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0task only\0\0Plan-Task: P7.3\0\0Co-authored-by: Model claim <noreply@openai.com>\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    assert!(
        parsed.records[0].commit.plans.is_empty(),
        "a plan task without a plan never links"
    );
    assert!(!parsed.records[0].has_plan_trailer);
    assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
    assert!(
        parsed.warnings[0].contains("plan_task_without_plan"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
    assert!(
        parsed.warnings[0].contains(&oid),
        "warning must name the commit: {}",
        parsed.warnings[0]
    );
}

#[test]
fn plan_worker_trailer_links_task_and_retains_typed_worker_reference() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0worker task\0\0\0Plan-Worker: P7.3/agent-1\0\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    let record = &parsed.records[0];
    assert_eq!(
        record.commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(7).unwrap(),
            task_ordinal: Some(3),
        }]
    );
    assert_eq!(
        record.commit.worker_refs,
        vec![WorkerAddress::parse("P7.3/agent-1").unwrap()]
    );
    assert!(!record.has_plan_trailer);
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
}

#[test]
fn malformed_plan_worker_handle_keeps_valid_task_link() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let bytes = format!(
        "\0{oid}\01700000000\0Fixture <f@example.test>\0worker task\0\0\0Plan-Worker: P7.3/Agent!\0\0\n"
    );
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(
        parsed.records[0].commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(7).unwrap(),
            task_ordinal: Some(3),
        }]
    );
    assert!(parsed.records[0].commit.worker_refs.is_empty());
    assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
    assert!(parsed.warnings[0].contains("Plan-Worker"));
}

#[test]
fn plan_worker_trailers_past_the_reference_limit_keep_the_first_addresses() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let workers = (0..=WORKER_REF_LIMIT)
        .map(|index| format!("Plan-Worker: P7.3/agent-{index}"))
        .collect::<Vec<_>>()
        .join("\u{1d}");
    let bytes =
        format!("\0{oid}\01700000000\0Fixture <f@example.test>\0worker task\0\0\0{workers}\0\0\n");
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    let record = &parsed.records[0];
    assert_eq!(record.commit.worker_refs.len(), WORKER_REF_LIMIT);
    assert_eq!(
        record.commit.plans,
        vec![CommitPlanLink {
            plan_id: PlanId::new(7).unwrap(),
            task_ordinal: Some(3),
        }]
    );
    assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
    assert!(
        parsed.warnings[0].contains(&format!(
            "skipped 1 Plan-Worker trailer(s) past the {WORKER_REF_LIMIT} limit"
        )),
        "{:?}",
        parsed.warnings
    );
}

#[test]
fn latin1_coauthor_trailer_decodes_lossily_keeping_the_record() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let mut bytes =
        format!("\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0Plan: P7\0\0\0")
            .into_bytes();
    bytes.extend_from_slice(b"Co-authored-by: Caf\xe9 <c@example.test>");
    bytes.extend_from_slice(b"\0\n");
    let parsed = parse_log(&bytes, &key).unwrap();
    assert_eq!(
        parsed.records.len(),
        1,
        "a non-UTF-8 trailer must not drop the commit: {:?}",
        parsed.warnings
    );
    let commit = &parsed.records[0].commit;
    assert_eq!(commit.plans.len(), 1);
    assert_eq!(commit.coauthors.len(), 1);
    assert_eq!(commit.coauthors[0].model, "Caf\u{fffd}");
    assert_eq!(parsed.warnings.len(), 1, "{:?}", parsed.warnings);
    assert!(
        parsed.warnings[0].contains("not valid UTF-8"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
}

#[test]
fn plan_links_past_limit_truncate_with_warning() {
    let key = RepoKey::from_roots([GitOid::parse(&"a".repeat(40)).unwrap()]).unwrap();
    let oid = "b".repeat(40);
    let plans = (1..=260u64)
        .map(|number| format!("Plan: P{number}"))
        .collect::<Vec<_>>()
        .join("\x1d");
    let bytes =
        format!("\0{oid}\01700000000\0Fixture <f@example.test>\0subject\0{plans}\0\0\0\0\n");
    let parsed = parse_log(bytes.as_bytes(), &key).unwrap();
    assert_eq!(parsed.records.len(), 1);
    let links = &parsed.records[0].commit.plans;
    assert_eq!(links.len(), 256);
    assert_eq!(links.first().unwrap().plan_id, PlanId::new(1).unwrap());
    assert_eq!(links.last().unwrap().plan_id, PlanId::new(256).unwrap());
    assert_eq!(parsed.warnings.len(), 1);
    assert!(
        parsed.warnings[0].contains("past the 256 limit"),
        "unexpected warning: {}",
        parsed.warnings[0]
    );
}
