//! Decodes one name's occurrence group.
use super::rows::{FactOccurrence, FactOccurrences};
use super::view::FactsView;
use super::wire::WireReader;
use super::{FLAG_BITS, FactsError, HAS_CANDIDATES, HAS_LENGTH, HAS_TARGET, MAX_CANDIDATES};
use std::ops::Range;

type Result<T> = std::result::Result<T, FactsError>;

impl<'a> FactsView<'a> {
    pub(super) fn read_group(
        &self,
        group: &'a [u8],
        name_length: usize,
        found: &mut FactOccurrences,
    ) -> Result<()> {
        let mut reader = WireReader::new(group);
        let (mut start, mut ordinal, mut target) = (0, 0, 0);
        let mut candidates: Range<u32> = 0..0;
        while !reader.is_empty() {
            let flags = reader.varint()?;
            let tag = u32::try_from(flags >> FLAG_BITS)
                .ok()
                .filter(|tag| (*tag as usize) < self.tags.len())
                .ok_or(FactsError::Malformed("occurrence tag out of range"))?;
            let start = reader.delta(&mut start)?;
            let ordinal = reader.delta(&mut ordinal)?;
            let end = if flags & HAS_LENGTH != 0 {
                reader.delta(&mut { start })?
            } else {
                u32::try_from(name_length)
                    .ok()
                    .and_then(|length| start.checked_add(length))
                    .ok_or(FactsError::Malformed("offset out of range"))?
            };
            let target = if flags & HAS_TARGET != 0 {
                self.definition_index(reader.delta(&mut target)?)?
            } else {
                None
            };
            let own = if flags & HAS_CANDIDATES != 0 {
                self.read_candidates(&mut reader, &mut candidates, &mut found.candidates)?;
                candidates.clone()
            } else {
                0..0
            };
            found.rows.push(FactOccurrence {
                ordinal,
                start,
                end,
                target,
                tag,
                candidates_start: own.start,
                candidates_len: own.end - own.start,
            });
        }
        Ok(())
    }

    /// Reads a candidate list, or keeps `current` when the list repeats.
    fn read_candidates(
        &self,
        reader: &mut WireReader<'a>,
        current: &mut Range<u32>,
        output: &mut Vec<u32>,
    ) -> Result<()> {
        let count = reader.number()?;
        if count == 0 {
            return if current.start == current.end {
                Err(FactsError::Malformed("no candidates to repeat"))
            } else {
                Ok(())
            };
        }
        if count as usize > MAX_CANDIDATES {
            return Err(FactsError::Malformed("too many candidates"));
        }
        let start = u32::try_from(output.len())
            .map_err(|_| FactsError::Malformed("too many candidates"))?;
        let mut last = 0;
        for _ in 0..count {
            output.push(self.checked_definition(reader.delta(&mut last)?)?);
        }
        *current = start..start + count;
        Ok(())
    }
}
