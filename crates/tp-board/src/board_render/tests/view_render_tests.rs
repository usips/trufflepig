use super::*;
use tp_board_domain::{
    board_ids::{PlanRevision, TaskId},
    board_vocabulary::{PlanText, PlanTitle, TaskColumn},
};

fn trial_plan_view(plan: PlanId, body: impl Into<String>, through: u64) -> PlanView {
    PlanView {
        can_change_lifecycle: false,
        repo_keys: Vec::new(),
        plan: PlanRecord {
            lifecycle_state: tp_board_domain::board_protocol::PlanLifecycleState::Open,
            id: plan,
            title: PlanTitle::new("Trial").unwrap(),
            owner_user: "josh".into(),
            head_revision: 1,
            created_at: 100,
        },
        revision: RevisionRecord {
            id: PlanRevision::new(plan, 1).unwrap(),
            body: PlanText::new(body.into()).unwrap(),
            source: RevisionSource::Create,
            entry: EntryId::new(1).unwrap(),
            actor: actor(),
            seq: EventSeq::new(1),
            created_at: 100,
        },
        tasks: Vec::new(),
        grants: Vec::new(),
        can_manage_grants: false,
        task_ceiling: TaskCeiling { plan, ordinal: 0 },
        claims: Vec::new(),
        entries: Vec::new(),
        commits: Vec::new(),
        tasks_omitted: 0,
        claims_omitted: 0,
        entries_omitted: 0,
        commits_omitted: 0,
        tasks_next_after: None,
        claims_next_after: None,
        entries_next_before: None,
        through: EventSeq::new(through),
        can_edit: true,
        server_now: 150,
        claim_ttl_secs: 60,
        sections_without_tasks: Vec::new(),
    }
}

fn trial_claim(
    plan: PlanId,
    ordinal: u64,
    harness: &str,
    ended_at: Option<i64>,
    scope: &str,
) -> ClaimRecord {
    let label = HarnessLabel::parse(harness).unwrap();
    ClaimRecord {
        task: TaskId::new(plan, ordinal).unwrap(),
        actor: BoardActor::new("josh", "laptop", label.clone(), "s").unwrap(),
        vendor: claim_vendor(&label, Some("claimed-model")),
        entry: EntryId::new(ordinal).unwrap(),
        scope: EntryText::new(scope).unwrap(),
        claimed_at: 100,
        last_active: 120,
        ended_at,
        end_reason: ended_at.map(|_| ClaimEndReason::Released),
        stale: false,
        model: Some("claimed-model".into()),
        effort: Some("xhigh".into()),
        delegated_by: None,
        workers: Vec::new(),
        workers_omitted: 0,
        progress: None,
        open_questions: 0,
        oldest_open_question: None,
        oldest_open_question_at: None,
        commit_count: 0,
        latest_commit: None,
        latest_commit_at: None,
    }
}

#[test]
fn show_preserves_labor_and_uncovered_sections_while_trimming_the_body() {
    let plan = PlanId::new(7).unwrap();
    let task = |ordinal, column| TaskRecord {
        transferred_from: None,
        transferred_to: None,
        id: TaskId::new(plan, ordinal).unwrap(),
        title: PlanTitle::new(format!("task {ordinal}")).unwrap(),
        column,
        assignee: None,
        section: Some("Parser".into()),
        seq: EventSeq::new(10),
        done_at: None,
    };
    let mut recent = entry(100);
    recent.kind = EntryKind::Progress;
    recent.body = EntryText::new("recent long evidence ".repeat(150)).unwrap();
    let mut stale_claim = trial_claim(plan, 2, "muse", None, "stale work");
    stale_claim.stale = true;
    let mut view = trial_plan_view(plan, "long SSOT section with facts\n".repeat(1000), 100);
    view.tasks = vec![
        task(1, TaskColumn::Doing),
        task(2, TaskColumn::Doing),
        task(3, TaskColumn::Todo),
        task(4, TaskColumn::Review),
    ];
    view.task_ceiling.ordinal = 4;
    view.claims = vec![
        trial_claim(plan, 1, "codex", None, "parser only"),
        stale_claim,
        trial_claim(
            plan,
            4,
            "claude",
            Some(130),
            "released scope must disappear",
        ),
    ];
    view.entries = vec![recent];
    view.sections_without_tasks = vec!["Uncovered heading".into()];
    let budget = OutputBudget::new(800)
        .unwrap()
        .with_format(OutputFormat::Lines);
    let text = render_reply(
        &BoardReply::new("local", BoardResult::Plan(Box::new(view))),
        &budget,
    )
    .unwrap()
    .text;
    let headings = [
        "--- working now ---",
        "--- open for claiming ---",
        "--- plan sections without tasks ---",
        "--- P7@1 Trial ---",
        "--- recent evidence ---",
        "backend:",
    ];
    let positions = headings.map(|heading| text.find(heading).unwrap());
    assert!(
        positions
            .windows(2)
            .all(|positions| positions[0] < positions[1])
    );
    assert!(text.contains("parser only"));
    assert!(text.contains("claimed-model/xhigh"));
    assert!(text.contains("STALE (claimable)"));
    assert!(text.contains("§ Uncovered heading"));
    assert!(!text.contains("released scope must disappear"));
    assert!(text.contains("entries=1"));
    assert!(text.contains("next: board show P7@1 -b 32768"));
    assert!(budget.fits(&text));
}

#[test]
fn plan_budget_keeps_body_and_tasks_ahead_of_commit_rows() {
    let plan = PlanId::new(7).unwrap();
    let body = (1..=40)
        .map(|line| format!("body fact {line}\n"))
        .collect::<String>();
    let mut view = trial_plan_view(plan, body.clone(), 100);
    view.tasks = (1..=3)
        .map(|ordinal| TaskRecord {
            transferred_from: None,
            transferred_to: None,
            id: TaskId::new(plan, ordinal).unwrap(),
            title: PlanTitle::new(format!("task {ordinal}")).unwrap(),
            column: TaskColumn::Todo,
            assignee: None,
            section: None,
            seq: EventSeq::new(ordinal),
            done_at: None,
        })
        .collect();
    view.task_ceiling.ordinal = 3;
    view.commits = (101..301)
        .map(|number| review_commit(number).commit)
        .collect();
    let budget = OutputBudget::new(8000)
        .unwrap()
        .with_format(OutputFormat::Json);
    let rendered = render_reply(
        &BoardReply::new("local", BoardResult::Plan(Box::new(view))),
        &budget,
    )
    .unwrap()
    .text;
    assert!(budget.fits(&rendered));
    let value: serde_json::Value = serde_json::from_str(&rendered).unwrap();
    let data = &value["result"]["data"];
    assert_eq!(data["revision"]["body"], body);
    assert_eq!(data["tasks"].as_array().unwrap().len(), 3);
    let shown = data["commits"].as_array().unwrap().len();
    assert!(shown > 0 && shown < 200, "shown {shown} commits");
    assert_eq!(value["omitted"]["commits"], 200 - shown);
}

#[test]
fn plan_trim_keeps_newest_entries_behind_a_before_cursor() {
    let plan = PlanId::new(7).unwrap();
    let mut view = trial_plan_view(plan, "# Scope\n", 104);
    view.entries = [104, 103, 102, 101]
        .map(|seq| {
            let mut record = entry(seq);
            record.body = EntryText::new("trimmed plan evidence ".repeat(150)).unwrap();
            record
        })
        .to_vec();
    let budget = OutputBudget::new(1600)
        .unwrap()
        .with_format(OutputFormat::Json);
    let rendered = render_reply(
        &BoardReply::new("local", BoardResult::Plan(Box::new(view))),
        &budget,
    )
    .unwrap()
    .text;
    let value: serde_json::Value = serde_json::from_str(&rendered).unwrap();
    let page: PlanView = serde_json::from_value(value["result"]["data"].clone()).unwrap();
    assert!(!page.entries.is_empty() && page.entries.len() < 4);
    let oldest = page.entries.last().unwrap();
    assert_eq!(
        page.entries_next_before,
        Some(EntryCursor {
            seq: oldest.seq,
            entry: oldest.id,
        })
    );
    assert_eq!(value["omitted"]["entries"], 4 - page.entries.len());
}
