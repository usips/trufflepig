//! Canonical revision, revision-span, and task addresses within a plan.
use super::{PlanId, check_positive, positive_number};
use crate::board_domain_error::{BoardDomainError, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, num::NonZeroU64, str::FromStr};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PlanRevision {
    pub plan: PlanId,
    pub revision: NonZeroU64,
}

const _: () = assert!(size_of::<PlanRevision>() == 16);
const _: () = assert!(size_of::<Option<PlanRevision>>() == 16);

impl PlanRevision {
    pub fn new(plan: PlanId, revision: u64) -> Result<Self> {
        Ok(Self {
            plan,
            revision: check_positive(revision)?,
        })
    }
    pub fn revision_u64(self) -> u64 {
        self.revision.get()
    }
    pub fn validate(self) -> Result<()> {
        check_positive(self.revision.get())?;
        Ok(())
    }
    pub fn parse(value: &str) -> Result<Self> {
        let (plan, revision) = value
            .split_once('@')
            .ok_or_else(|| coded!(InvalidReference, "expected P#@#"))?;
        Self::new(PlanId::parse(plan)?, positive_number(revision)?)
    }
}
impl fmt::Display for PlanRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.plan, self.revision)
    }
}
impl FromStr for PlanRevision {
    type Err = BoardDomainError;
    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}
string_serde!(PlanRevision);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RevisionSpan {
    pub plan: PlanId,
    pub start: NonZeroU64,
    pub end: Option<NonZeroU64>,
}

const _: () = assert!(size_of::<RevisionSpan>() == 24);
const _: () = assert!(size_of::<Option<RevisionSpan>>() == 24);

impl RevisionSpan {
    pub fn new(plan: PlanId, start: u64, end: Option<u64>) -> Result<Self> {
        let start = check_positive(start)?;
        let end = end.map(check_positive).transpose()?;
        let span = Self { plan, start, end };
        span.validate()?;
        Ok(span)
    }
    pub fn validate(self) -> Result<()> {
        check_positive(self.start.get())?;
        if let Some(end) = self.end {
            check_positive(end.get())?;
            if end < self.start {
                return Err(coded!(InvalidReference, "revision span is reversed").into());
            }
        }
        Ok(())
    }
    pub fn parse(value: &str) -> Result<Self> {
        let (base, end) = value
            .split_once("..")
            .ok_or_else(|| coded!(InvalidReference, "expected P#@#..[#]"))?;
        let base = PlanRevision::parse(base)?;
        Self::new(
            base.plan,
            base.revision.get(),
            if end.is_empty() {
                None
            } else {
                Some(positive_number(end)?)
            },
        )
    }
}
impl fmt::Display for RevisionSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}..", self.plan, self.start)?;
        if let Some(end) = self.end {
            write!(f, "{end}")?;
        }
        Ok(())
    }
}
impl FromStr for RevisionSpan {
    type Err = BoardDomainError;
    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}
string_serde!(RevisionSpan);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct TaskId {
    pub plan: PlanId,
    pub ordinal: NonZeroU64,
}

const _: () = assert!(size_of::<TaskId>() == 16);
const _: () = assert!(size_of::<Option<TaskId>>() == 16);

impl TaskId {
    pub fn new(plan: PlanId, ordinal: u64) -> Result<Self> {
        Ok(Self {
            plan,
            ordinal: check_positive(ordinal)?,
        })
    }
    pub fn ordinal_u64(self) -> u64 {
        self.ordinal.get()
    }
    pub fn validate(self) -> Result<()> {
        check_positive(self.ordinal.get())?;
        Ok(())
    }
    pub fn parse(value: &str) -> Result<Self> {
        let (plan, ordinal) = value
            .split_once('.')
            .ok_or_else(|| coded!(InvalidReference, "expected P#.#"))?;
        Self::new(PlanId::parse(plan)?, positive_number(ordinal)?)
    }
}
impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.plan, self.ordinal)
    }
}
impl FromStr for TaskId {
    type Err = BoardDomainError;
    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}
string_serde!(TaskId);
