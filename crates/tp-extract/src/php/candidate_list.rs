//! In-file definitions a PHP name may refer to, and whether some were left out.
use super::super::Provenance;

const MAX_CANDIDATES: usize = 64;

/// Ends the provenance of an occurrence whose candidates were cut at the limit.
pub(super) const CUT_SUFFIX: &str = ";php_candidates_truncated";

#[derive(Default)]
pub(super) struct CandidateList {
    pub(super) definitions: Box<[u32]>,
    /// More definitions matched than are kept.
    cut: bool,
}

impl CandidateList {
    /// `provenance` for an occurrence that keeps this list.
    pub(super) fn mark(&self, mut provenance: Provenance) -> Provenance {
        if self.cut {
            provenance.append_suffix(CUT_SUFFIX);
        }
        provenance
    }
}

impl FromIterator<u32> for CandidateList {
    fn from_iter<T: IntoIterator<Item = u32>>(matches: T) -> Self {
        let mut matches = matches.into_iter();
        Self {
            definitions: matches.by_ref().take(MAX_CANDIDATES).collect(),
            cut: matches.next().is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_list_that_lost_matches_is_marked() {
        for (count, provenance) in [
            (0, "php_call"),
            (64, "php_call"),
            (65, "php_call;php_candidates_truncated"),
        ] {
            let list: CandidateList = (0..count).collect();
            assert_eq!(list.definitions.len(), count.min(64) as usize);
            assert_eq!(list.mark(Provenance::PhpCall).as_str(), provenance);
        }
    }
}
