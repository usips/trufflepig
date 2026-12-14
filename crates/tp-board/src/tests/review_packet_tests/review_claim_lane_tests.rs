use super::*;

#[test]
fn review_uses_claim_intervals_and_coauthors_to_flag_crossed_lanes() {
    let mut source = evidence();
    source.claims.push(ClaimRecord {
        task: TaskId::new(source.plan.id, 1).unwrap(),
        actor: actor("claude"),
        vendor: AgentVendor::Claude,
        entry: EntryId::new(10).unwrap(),
        scope: EntryText::new("parser only").unwrap(),
        claimed_at: 110,
        last_active: 120,
        ended_at: Some(150),
        end_reason: Some(tp_board_domain::board_protocol::ClaimEndReason::Released),
        stale: false,
        model: Some("opus".into()),
        effort: None,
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
    });
    source.commits = vec![
        commit("codex", 120),
        commit("codex", 150),
        commit("claude", 130),
    ];
    let packet = assemble_review(&source, source.agent.as_ref(), &[], Vec::new(), Vec::new());
    assert_eq!(packet.crossed.len(), 1);
    assert_eq!(packet.crossed[0].claimant.harness.as_str(), "claude");
    assert!(packet.claims.is_empty(), "reviewed agent owns no claims");
    assert_eq!(
        packet.linked.len(),
        3,
        "all plan-linked commits remain reviewable"
    );
}

#[test]
fn review_uses_claim_model_vendor_for_muse_and_omp() {
    for (harness, model, vendor) in [
        ("muse", Some("claude-opus"), "claude"),
        ("omp", Some("gpt-6.1"), "codex"),
        ("omp", Some("Muse Spark"), "muse"),
        ("omp", Some("Llama 4 Maverick"), "muse"),
    ] {
        let mut source = evidence();
        source.claims.push(ClaimRecord {
            task: TaskId::new(source.plan.id, 1).unwrap(),
            actor: actor(harness),
            vendor: claim_vendor(&HarnessLabel::parse(harness).unwrap(), model),
            entry: EntryId::new(10).unwrap(),
            scope: EntryText::new("same vendor").unwrap(),
            claimed_at: 110,
            last_active: 120,
            ended_at: None,
            end_reason: None,
            stale: false,
            model: model.map(str::to_owned),
            effort: None,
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
        });
        let same = commit(vendor, 120);
        source.commits.push(same);
        let packet = assemble_review(&source, None, &[], Vec::new(), Vec::new());
        assert!(
            packet.crossed.is_empty(),
            "same vendor claim crossed for {harness}"
        );
        source.commits = vec![commit("grok", 120)];
        let packet = assemble_review(&source, None, &[], Vec::new(), Vec::new());
        assert_eq!(
            packet.crossed.len(),
            1,
            "different vendor claim not crossed for {harness}"
        );
    }
}

#[test]
fn unlinked_commits_share_the_backend_snapshot_window() {
    let source = evidence();
    let unlinked = [99, 100, 200, 201]
        .into_iter()
        .map(|time| {
            let mut record = commit("codex", time);
            record.oid = GitOid::parse(&format!("{time:040x}")).unwrap();
            record
        })
        .collect();
    let packet = assemble_review(&source, source.agent.as_ref(), &[], unlinked, Vec::new());
    assert_eq!(
        packet
            .unlinked
            .iter()
            .map(|item| item.commit.committed_at)
            .collect::<Vec<_>>(),
        [100, 200]
    );
}

#[test]
fn duplicate_clones_do_not_duplicate_unlinked_commit_evidence() {
    let source = evidence();
    let one = commit("codex", 120);
    let mut other_repo = one.clone();
    other_repo.repo_key = RepoKey::from_roots([GitOid::parse(&"c".repeat(40)).unwrap()]).unwrap();
    let packet = assemble_review(
        &source,
        source.agent.as_ref(),
        &[],
        vec![one.clone(), one, other_repo],
        Vec::new(),
    );
    assert_eq!(packet.unlinked.len(), 2, "identity is repository plus oid");
}
