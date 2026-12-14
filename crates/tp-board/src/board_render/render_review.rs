//! Bounded review packets retain recent evidence and explicit drill references.

mod review_packet_text;

use super::{RenderedBoard, fit_items};
use crate::board_transport_error::Result;
use review_packet_text::review_text;
use serde::Serialize;
use tp_board_store::review_packet::ReviewPacket;
use tp_runtime::output::OutputBudget;

pub fn render_review(
    packet: &ReviewPacket,
    budget: &OutputBudget,
    backend: &str,
) -> Result<RenderedBoard> {
    let ctx = ReviewRenderContext {
        packet,
        budget,
        backend,
    };
    let mut visible = packet.clone();
    let mut omitted = ReviewRenderOmitted::default();
    let full = ctx.render(&visible, &omitted)?;
    if budget.fits(&full) {
        return Ok(RenderedBoard {
            text: full,
            acknowledge_seq: None,
        });
    }
    for stage in 0..3 {
        match stage {
            1 => visible.trim_diff_context(),
            2 => visible.trim_diff_body(),
            _ => {}
        }
        let text = ctx.refit_entries(&mut visible, &omitted)?;
        if budget.fits(&text) {
            return Ok(RenderedBoard {
                text,
                acknowledge_seq: None,
            });
        }
    }
    // Keep one record per section before allowing a minimal packet without it.
    for floor in [1, 0] {
        if let Some(text) = ctx.trim_commits(&mut visible, &mut omitted, floor)? {
            return Ok(RenderedBoard {
                text,
                acknowledge_seq: None,
            });
        }
        if let Some(text) = ctx.trim_sections(&mut visible, &mut omitted, floor)? {
            return Ok(RenderedBoard {
                text,
                acknowledge_seq: None,
            });
        }
    }
    Err(coded!(
        BudgetTooSmall,
        "minimal review packet exceeds {} o200k_base tokens; raise -b",
        budget.limit
    )
    .into())
}

struct ReviewRenderContext<'a> {
    packet: &'a ReviewPacket,
    budget: &'a OutputBudget,
    backend: &'a str,
}

impl ReviewRenderContext<'_> {
    fn render(&self, visible: &ReviewPacket, omitted: &ReviewRenderOmitted) -> Result<String> {
        review_text(visible, omitted, self.budget, self.backend)
    }

    fn refit_entries(
        &self,
        visible: &mut ReviewPacket,
        omitted: &ReviewRenderOmitted,
    ) -> Result<String> {
        let total = self.packet.entries.len();
        let kept = fit_items(total, self.budget, |kept| {
            let mut candidate = visible.clone();
            candidate.entries = self.packet.entries[total - kept..].to_vec();
            candidate.omitted.entries = self.packet.omitted.entries + total - kept;
            self.render(&candidate, omitted)
        })?;
        visible.entries = self.packet.entries[total - kept..].to_vec();
        visible.omitted.entries = self.packet.omitted.entries + total - kept;
        self.render(visible, omitted)
    }

    fn trim_commits(
        &self,
        visible: &mut ReviewPacket,
        omitted: &mut ReviewRenderOmitted,
        floor: usize,
    ) -> Result<Option<String>> {
        let mut order = (0..visible.linked.len().saturating_sub(floor))
            .map(|index| (true, index))
            .chain((0..visible.unlinked.len().saturating_sub(floor)).map(|index| (false, index)))
            .collect::<Vec<_>>();
        if order.is_empty() {
            return Ok(None);
        }
        let commit = |linked: bool, index: usize| {
            if linked {
                &visible.linked[index].commit
            } else {
                &visible.unlinked[index].commit
            }
        };
        order.sort_by(|&(a_linked, a), &(b_linked, b)| {
            let (a, b) = (commit(a_linked, a), commit(b_linked, b));
            (a.committed_at, &a.repo_key, &a.oid).cmp(&(b.committed_at, &b.repo_key, &b.oid))
        });
        let kept = fit_items(order.len(), self.budget, |kept| {
            let mut candidate = visible.clone();
            let mut counts = omitted.clone();
            apply_commit_trim(&order, &mut candidate, &mut counts, kept);
            candidate.entries.clear();
            candidate.omitted.entries = self.packet.omitted.entries + self.packet.entries.len();
            self.render(&candidate, &counts)
        })?;
        apply_commit_trim(&order, visible, omitted, kept);
        let text = self.refit_entries(visible, omitted)?;
        Ok(self.budget.fits(&text).then_some(text))
    }

    fn trim_sections(
        &self,
        visible: &mut ReviewPacket,
        omitted: &mut ReviewRenderOmitted,
        floor: usize,
    ) -> Result<Option<String>> {
        macro_rules! trim {
            ($field:ident, $counter:ident) => {{
                let total = visible.$field.len();
                if total > floor {
                    let kept = fit_items(total, self.budget, |kept| {
                        let mut candidate = visible.clone();
                        candidate.$field.drain(..total - kept);
                        candidate.entries.clear();
                        candidate.omitted.entries =
                            self.packet.omitted.entries + self.packet.entries.len();
                        let mut candidate_omitted = omitted.clone();
                        candidate_omitted.$counter += total - kept;
                        self.render(&candidate, &candidate_omitted)
                    })?
                    .max(floor);
                    visible.$field.drain(..total - kept);
                    omitted.$counter += total - kept;
                    let text = self.refit_entries(visible, omitted)?;
                    if self.budget.fits(&text) {
                        return Ok(Some(text));
                    }
                }
            }};
        }
        trim!(tasks, tasks);
        trim!(claims, claims);
        trim!(crossed, crossed_commits);
        trim!(open_proposals, open_proposals);
        trim!(open_questions, open_questions);
        trim!(open_feedback, open_feedback);
        trim!(scan_errors, scan_errors);
        Ok(None)
    }
}

fn apply_commit_trim(
    order: &[(bool, usize)],
    candidate: &mut ReviewPacket,
    omitted: &mut ReviewRenderOmitted,
    kept: usize,
) {
    let lost = &order[..order.len() - kept];
    let linked = lost.iter().filter(|(linked, _)| *linked).count();
    omitted.linked_commits += linked;
    omitted.unlinked_commits += lost.len() - linked;
    let mut index = 0;
    candidate.linked.retain(|_| {
        let keep = !lost.contains(&(true, index));
        index += 1;
        keep
    });
    index = 0;
    candidate.unlinked.retain(|_| {
        let keep = !lost.contains(&(false, index));
        index += 1;
        keep
    });
}

#[derive(Clone, Default, Serialize)]
struct ReviewRenderOmitted {
    linked_commits: usize,
    unlinked_commits: usize,
    tasks: usize,
    claims: usize,
    crossed_commits: usize,
    open_proposals: usize,
    open_questions: usize,
    open_feedback: usize,
    scan_errors: usize,
}
