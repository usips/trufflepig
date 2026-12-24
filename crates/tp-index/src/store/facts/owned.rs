//! Decodes a whole facts blob back into the [`Extraction`] it came from.
use super::FactsError;
use super::rows::FactOccurrences;
use super::view::FactsView;
use tp_extract::{Definition, Extraction, Occurrence, Relationship};

type Result<T> = std::result::Result<T, FactsError>;

impl FactsView<'_> {
    pub(crate) fn to_extraction(&self) -> Result<Extraction> {
        let strings = self.strings()?;
        let string = |position: u32| -> Result<Box<str>> {
            strings
                .get(position as usize)
                .map(|value| Box::from(*value))
                .ok_or(FactsError::Malformed("string out of range"))
        };
        let definitions = self
            .definitions()?
            .into_iter()
            .map(|definition| {
                Ok(Definition {
                    name: string(definition.name)?,
                    container: definition.container.map(&string).transpose()?,
                    start: definition.start,
                    end: definition.end,
                    kind: definition.kind,
                })
            })
            .collect::<Result<_>>()?;
        let relationships = self
            .relationships()?
            .iter()
            .map(|row| {
                Ok(Relationship {
                    provenance: self.relationship_provenance(row)?,
                    source: row.source,
                    target: row.target,
                    evidence_start: row.start,
                    evidence_end: row.end,
                    kind: row.kind,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Extraction {
            language: self.language,
            status: self.status,
            definitions,
            occurrences: self.all_occurrences(&strings)?,
            relationships,
        })
    }

    /// Every occurrence in extraction order; each ordinal must appear once.
    fn all_occurrences(&self, strings: &[&str]) -> Result<Vec<Occurrence>> {
        let capacity = self.groups.bounded_capacity(self.occurrence_count);
        let mut ordered: Vec<(u32, Occurrence)> = Vec::with_capacity(capacity);
        let mut groups = self.groups;
        for _ in 0..self.group_count {
            let position = groups.number()? as usize;
            let name = strings
                .get(position)
                .ok_or(FactsError::Malformed("string out of range"))?;
            let length = groups.number()?;
            let mut found = FactOccurrences::default();
            self.read_group(groups.take(length)?, name.len(), &mut found)?;
            for row in &found.rows {
                let occurrence = Occurrence {
                    name: Box::from(*name),
                    candidates: found.candidates(row).into(),
                    provenance: self.provenance(row)?,
                    target: row.target,
                    start: row.start,
                    end: row.end,
                    role: self.role(row)?,
                };
                ordered.push((row.ordinal, occurrence));
            }
        }
        groups.finish()?;
        ordered.sort_unstable_by_key(|(ordinal, _)| *ordinal);
        let dense = (0..self.occurrence_count).eq(ordered.iter().map(|(ordinal, _)| *ordinal));
        if !dense {
            return Err(FactsError::Malformed("occurrence ordinals"));
        }
        Ok(ordered.into_iter().map(|(_, row)| row).collect())
    }
}
