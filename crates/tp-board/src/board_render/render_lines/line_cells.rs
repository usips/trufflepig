//! Escaped cells keep user-authored text inside controlled line-format grammar.

use std::fmt::Write;
use tp_board_domain::board_actor::{AgentVendor, BoardActor, BoardRecipient};
use tp_board_domain::board_ids::PlanId;
use tp_board_domain::board_protocol::AuthoritySource;
use tp_kernel::request_context::ActorOrigin;

pub(in crate::board_render) fn author(
    actor: &BoardActor,
    model: Option<&str>,
    effort: Option<&str>,
) -> String {
    format!(
        "{}({}/{})",
        cell(&actor.identity()),
        cell(model.unwrap_or("unclaimed")),
        cell(effort.unwrap_or("unclaimed"))
    )
}

pub(in crate::board_render) fn recipient(to: &Option<BoardRecipient>) -> String {
    to.as_ref()
        .map_or_else(String::new, |to| format!(" (to {})", cell(to.as_str())))
}

pub(in crate::board_render) fn source_suffix(
    origin: Option<&ActorOrigin>,
    authority: Option<&AuthoritySource>,
) -> String {
    let mut suffix = String::new();
    if let Some(origin) = origin {
        let _ = write!(
            suffix,
            "\torigin={}/{}",
            cell(origin.harness.as_str()),
            cell(&origin.session)
        );
        if let Some(peer_ip) = origin.peer_ip {
            let _ = write!(suffix, "\tpeer_ip={}", cell(&peer_ip.to_string()));
        }
    }
    if let Some(authority) = authority {
        let _ = write!(suffix, "\tauthority={}", cell(&authority.to_string()));
    }
    suffix
}

pub(in crate::board_render) fn vendor_suffix(vendor: AgentVendor) -> &'static str {
    if vendor == AgentVendor::System {
        "\tvendor=system"
    } else {
        ""
    }
}

pub(in crate::board_render) fn footer(text: &mut String, backend: &str, plan: Option<PlanId>) {
    let _ = writeln!(text, "backend: {}", cell(backend));
    if let Some(plan) = plan {
        let _ = writeln!(text, "commit trailer: Plan: {plan}");
    }
}

/// Keep user-authored text inside one controlled line, including terminal escapes.
pub(in crate::board_render) fn cell(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\\' => escaped.push_str("\\\\"),
            ch if ch.is_control() => {
                let _ = write!(escaped, "\\u{{{:x}}}", u32::from(ch));
            }
            ch => escaped.push(ch),
        }
    }
    escaped
}
