//! Authority grants visible in plan views.
use crate::{
    board_actor::BoardRecipient,
    board_domain_error::Result,
    board_ids::{EntryId, PlanId},
    board_protocol::AuthorityRole,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantSource {
    Owner,
    Migration,
}

impl GrantSource {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "owner" => Ok(Self::Owner),
            "migration" => Ok(Self::Migration),
            _ => Err(coded!(InvalidState, "unknown grant source '{value}'").into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRecord {
    pub entry: EntryId,
    pub plan: Option<PlanId>,
    pub owner_user: String,
    pub roles: Vec<AuthorityRole>,
    pub grantee: BoardRecipient,
    pub granted_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_by: Option<EntryId>,
    pub source: GrantSource,
}
