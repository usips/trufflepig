use super::*;
use crate::board_actor::AgentVendor;
use crate::board_vocabulary::FeedbackKind;

fn sample_entry_record() -> EntryRecord {
    EntryRecord {
        id: EntryId::new(7).unwrap(),
        via: None,
        plan: Some(PlanId::new(1).unwrap()),
        kind: EntryKind::Question,
        body: EntryText::new("wire check").unwrap(),
        to: None,
        supersedes: None,
        actor: BoardActor::new(
            "josh",
            "laptop",
            HarnessLabel::parse("codex").unwrap(),
            "c1",
        )
        .unwrap(),
        vendor: AgentVendor::Codex,
        model: None,
        effort: None,
        origin: None,
        authority: None,
        verdict: None,
        repo_key: None,
        state: None,
        refs: Vec::new(),
        seq: EventSeq::new(3),
        created_at: 100,
    }
}

#[test]
fn entry_view_flattens_capabilities_to_five_top_level_booleans() {
    let capabilities = EntryCapabilities::NONE
        .with_decide(true)
        .with_supersede(false)
        .with_answer(true)
        .with_triage(false)
        .with_close(true);
    assert!(capabilities.can_decide());
    assert!(!capabilities.can_supersede());
    assert!(capabilities.can_answer());
    assert!(!capabilities.can_triage());
    assert!(capabilities.can_close());

    let view = EntryView {
        entry: sample_entry_record(),
        replies: Vec::new(),
        replies_omitted: 0,
        backrefs: Vec::new(),
        backrefs_omitted: 0,
        replies_next_after: None,
        backrefs_next_after: None,
        through: EventSeq::new(3),
        proposal: None,
        feedback: None,
        linked_commit: None,
        capabilities,
        plan_head_revision: Some(2),
    };
    let encoded = serde_json::to_value(&view).unwrap();
    let object = encoded.as_object().unwrap();
    assert!(!object.contains_key("capabilities"));
    assert_eq!(object.get("can_decide"), Some(&serde_json::json!(true)));
    assert_eq!(object.get("can_supersede"), Some(&serde_json::json!(false)));
    assert_eq!(object.get("can_answer"), Some(&serde_json::json!(true)));
    assert_eq!(object.get("can_triage"), Some(&serde_json::json!(false)));
    assert_eq!(object.get("can_close"), Some(&serde_json::json!(true)));

    let decoded: EntryView = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded, view);

    // Extra fields on EntryView remain ignored while missing capability flags fail.
    let mut with_extra = encoded.clone();
    with_extra["future_field"] = serde_json::json!(123);
    assert_eq!(
        serde_json::from_value::<EntryView>(with_extra).unwrap(),
        view
    );

    let mut missing = encoded;
    missing.as_object_mut().unwrap().remove("can_triage");
    assert!(serde_json::from_value::<EntryView>(missing).is_err());

    let duplicate = r#"{"can_decide":true,"can_decide":false,"can_supersede":false,"can_answer":false,"can_triage":false,"can_close":false}"#;
    assert!(serde_json::from_str::<EntryCapabilities>(duplicate).is_err());
}

#[test]
fn boxed_board_result_variants_keep_identical_tagged_wire_format() {
    let view = EntryView {
        entry: sample_entry_record(),
        replies: Vec::new(),
        replies_omitted: 0,
        backrefs: Vec::new(),
        backrefs_omitted: 0,
        replies_next_after: None,
        backrefs_next_after: None,
        through: EventSeq::new(3),
        proposal: None,
        feedback: None,
        linked_commit: None,
        capabilities: EntryCapabilities::NONE.with_triage(true),
        plan_head_revision: None,
    };
    let result = BoardResult::Entry(Box::new(view));
    let encoded = serde_json::to_value(&result).unwrap();
    assert_eq!(encoded["result"], "entry");
    assert_eq!(encoded["data"]["can_triage"], true);
    assert_eq!(encoded["data"]["can_close"], false);
    assert_eq!(
        serde_json::from_value::<BoardResult>(encoded).unwrap(),
        result
    );

    let change = BoardResult::Change(Box::new(BoardChange {
        entry: EntryId::new(1).unwrap(),
        seq: EventSeq::new(2),
        plan: Some(PlanId::new(3).unwrap()),
        revision: None,
        task: None,
        transferred_to: None,
        deduplicated: false,
    }));
    let encoded = serde_json::to_value(&change).unwrap();
    assert_eq!(encoded["result"], "change");
    assert_eq!(encoded["data"]["entry"], "E1");
    assert_eq!(
        serde_json::from_value::<BoardResult>(encoded).unwrap(),
        change
    );
}

#[test]
fn boxed_board_op_payloads_keep_flat_wire_format_and_deny_unknown_fields() {
    let worker_add = BoardOp::WorkerAdd(Box::new(WorkerAddOp {
        task: TaskId::new(PlanId::new(1).unwrap(), 2).unwrap(),
        handle: WorkerHandle::parse("helper").unwrap(),
        role: WorkerRole::Code,
        model: "model".into(),
        effort: None,
        scope: EntryText::new("scope").unwrap(),
        files: vec!["src/lib.rs".into()],
    }));
    let encoded = serde_json::to_value(&worker_add).unwrap();
    assert_eq!(encoded["op"], "worker_add");
    assert_eq!(encoded["task"], "P1.2");
    assert_eq!(encoded["handle"], "helper");
    assert_eq!(
        serde_json::from_value::<BoardOp>(encoded.clone()).unwrap(),
        worker_add
    );
    let mut extra = encoded;
    extra["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<BoardOp>(extra).is_err());

    let entries = BoardOp::Entries(Box::new(EntriesQuery {
        plan: Some(PlanId::new(1).unwrap()),
        kind: None,
        harness: None,
        user: None,
        host: None,
        task: None,
        references: None,
        after: None,
        before: None,
        through: None,
        limit: 10,
    }));
    let encoded = serde_json::to_value(&entries).unwrap();
    assert_eq!(encoded["op"], "entries");
    assert_eq!(encoded["plan"], "P1");
    assert_eq!(encoded["limit"], 10);
    assert_eq!(
        serde_json::from_value::<BoardOp>(encoded.clone()).unwrap(),
        entries
    );
    let mut extra = encoded;
    extra["unexpected"] = serde_json::json!(1);
    assert!(serde_json::from_value::<BoardOp>(extra).is_err());

    let feedback = BoardOp::Feedback {
        kind: FeedbackKind::Wrong,
        summary: EntryText::new("summary").unwrap(),
        body: None,
        plan: None,
        metadata: Box::new(FeedbackMetadata::default()),
        import_key: None,
    };
    let encoded = serde_json::to_value(&feedback).unwrap();
    assert_eq!(encoded["op"], "feedback");
    assert_eq!(
        serde_json::from_value::<BoardOp>(encoded).unwrap(),
        feedback
    );
}
