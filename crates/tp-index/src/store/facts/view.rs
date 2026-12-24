//! Borrowed, bounds-checked access to one facts blob. Looking up a name skips
//! the other names' occurrences, so a reference query decodes little.
use super::rows::{
    FactDefinition, FactOccurrence, FactOccurrences, FactProvenance, FactRelationship,
};
use super::wire::WireReader;
use super::{CHECKSUM_BYTES, DYNAMIC_PROVENANCE, FORMAT, FactsError, checksum};
use tp_extract::{
    DefIndex, DefinitionKind, ExtractionStatus, OccurrenceRole, Provenance, RelationshipKind,
    SourceLanguage,
};

type Result<T> = std::result::Result<T, FactsError>;

pub(crate) struct FactsView<'a> {
    pub(crate) language: SourceLanguage,
    pub(crate) status: ExtractionStatus,
    pub(super) strings: WireReader<'a>,
    pub(super) string_count: u32,
    pub(super) definitions: WireReader<'a>,
    pub(super) definition_count: u32,
    pub(super) tags: Vec<(OccurrenceRole, FactProvenance)>,
    pub(super) occurrence_count: u32,
    pub(super) group_count: u32,
    pub(super) groups: WireReader<'a>,
    pub(super) relationships: WireReader<'a>,
}

impl<'a> FactsView<'a> {
    /// Checks the encoding, the checksum, and every section boundary.
    pub(crate) fn parse(blob: &'a [u8]) -> Result<Self> {
        let (&format, rest) = blob.split_first().ok_or(FactsError::Truncated)?;
        if format != FORMAT {
            return Err(FactsError::Format(format));
        }
        let (sum, payload) = rest
            .split_at_checked(CHECKSUM_BYTES)
            .ok_or(FactsError::Truncated)?;
        if sum != checksum(payload) {
            return Err(FactsError::Checksum);
        }
        Self::parse_payload(payload)
    }

    fn parse_payload(payload: &'a [u8]) -> Result<Self> {
        let mut reader = WireReader::new(payload);
        let language = SourceLanguage::from_code(reader.byte()?)
            .ok_or(FactsError::Malformed("unknown language"))?;
        let status = ExtractionStatus::from_code(reader.byte()?)
            .ok_or(FactsError::Malformed("unknown status"))?;
        let mut lengths = [0; 4];
        for length in &mut lengths {
            *length = reader.number()?;
        }
        let mut sections = [WireReader::new(&[]); 4];
        for (section, length) in sections.iter_mut().zip(lengths) {
            *section = WireReader::new(reader.take(length)?);
        }
        reader.finish()?;
        let [mut strings, mut definitions, mut groups, relationships] = sections;
        let string_count = strings.number()?;
        let definition_count = definitions.number()?;
        let tag_count = groups.number()?;
        let mut tags = Vec::with_capacity(groups.bounded_capacity(tag_count));
        for _ in 0..tag_count {
            let role = OccurrenceRole::from_code(groups.byte()?)
                .ok_or(FactsError::Malformed("unknown role"))?;
            tags.push((role, read_provenance(&mut groups)?));
        }
        let occurrence_count = groups.number()?;
        let group_count = groups.number()?;
        Ok(Self {
            language,
            status,
            strings,
            string_count,
            definitions,
            definition_count,
            tags,
            occurrence_count,
            group_count,
            groups,
            relationships,
        })
    }

    /// Whether an occurrence names a module path for the module resolver.
    pub(crate) fn has_module_references(&self) -> bool {
        self.tags.iter().any(|(role, _)| role.is_module_path())
    }

    /// The position of `value`; strings are sorted, so the scan stops early.
    pub(crate) fn find(&self, value: &str) -> Result<Option<u32>> {
        let mut strings = self.strings;
        for position in 0..self.string_count {
            let length = strings.number()?;
            let candidate = strings.take(length)?;
            if candidate >= value.as_bytes() {
                return Ok((candidate == value.as_bytes()).then_some(position));
            }
        }
        Ok(None)
    }

    pub(crate) fn string(&self, position: u32) -> Result<&'a str> {
        let mut strings = self.strings;
        if position >= self.string_count {
            return Err(FactsError::Malformed("string out of range"));
        }
        for _ in 0..position {
            let length = strings.number()?;
            strings.take(length)?;
        }
        let length = strings.number()?;
        text(strings.take(length)?)
    }

    /// Every string by position, for callers that need many of them.
    pub(crate) fn strings(&self) -> Result<Vec<&'a str>> {
        let mut strings = self.strings;
        let mut values = Vec::with_capacity(strings.bounded_capacity(self.string_count));
        for _ in 0..self.string_count {
            let length = strings.number()?;
            values.push(text(strings.take(length)?)?);
        }
        strings.finish()?;
        Ok(values)
    }

    /// Definitions in extraction order.
    pub(crate) fn definitions(&self) -> Result<Vec<FactDefinition>> {
        let mut reader = self.definitions;
        let mut values = Vec::with_capacity(reader.bounded_capacity(self.definition_count));
        let mut start = 0;
        for _ in 0..self.definition_count {
            let name = self.checked_string(reader.number()?)?;
            let kind = DefinitionKind::from_code(reader.byte()?)
                .ok_or(FactsError::Malformed("unknown definition kind"))?;
            let start = reader.delta(&mut start)?;
            let end = reader.delta(&mut { start })?;
            let container = match reader.number()? {
                0 => None,
                position => Some(self.checked_string(position - 1)?),
            };
            values.push(FactDefinition {
                name,
                container,
                start,
                end,
                kind,
            });
        }
        reader.finish()?;
        Ok(values)
    }

    /// The occurrences named `name`, in extraction order.
    pub(crate) fn occurrences_named(&self, name: &str) -> Result<FactOccurrences> {
        let mut found = FactOccurrences::default();
        let Some(wanted) = self.find(name)? else {
            return Ok(found);
        };
        let mut groups = self.groups;
        for _ in 0..self.group_count {
            let position = groups.number()?;
            let length = groups.number()?;
            let group = groups.take(length)?;
            if position == wanted {
                self.read_group(group, name.len(), &mut found)?;
                break;
            }
            if position > wanted {
                break;
            }
        }
        Ok(found)
    }

    /// String positions of every name that has an occurrence, ascending.
    pub(crate) fn occurrence_names(&self) -> Result<Vec<u32>> {
        let mut groups = self.groups;
        let mut names = Vec::with_capacity(groups.bounded_capacity(self.group_count));
        for _ in 0..self.group_count {
            names.push(self.checked_string(groups.number()?)?);
            let length = groups.number()?;
            groups.take(length)?;
        }
        groups.finish()?;
        Ok(names)
    }

    pub(crate) fn role(&self, occurrence: &FactOccurrence) -> Result<OccurrenceRole> {
        self.tag(occurrence).map(|tag| tag.0)
    }

    pub(crate) fn provenance(&self, occurrence: &FactOccurrence) -> Result<Provenance> {
        self.owned_provenance(self.tag(occurrence)?.1)
    }

    pub(crate) fn relationship_provenance(&self, row: &FactRelationship) -> Result<Provenance> {
        self.owned_provenance(row.provenance)
    }

    pub(crate) fn relationships(&self) -> Result<Vec<FactRelationship>> {
        let mut reader = self.relationships;
        let count = reader.number()?;
        let mut values = Vec::with_capacity(reader.bounded_capacity(count));
        let (mut source, mut start) = (0, 0);
        for _ in 0..count {
            let kind = RelationshipKind::from_code(reader.byte()?)
                .ok_or(FactsError::Malformed("unknown relationship kind"))?;
            let provenance = read_provenance(&mut reader)?;
            let source = self.checked_definition(reader.delta(&mut source)?)?;
            let start = reader.delta(&mut start)?;
            let end = reader.delta(&mut { start })?;
            let target = match reader.number()? {
                0 => None,
                position => self.definition_index(position - 1)?,
            };
            values.push(FactRelationship {
                source,
                target,
                start,
                end,
                kind,
                provenance,
            });
        }
        reader.finish()?;
        Ok(values)
    }

    fn tag(&self, occurrence: &FactOccurrence) -> Result<(OccurrenceRole, FactProvenance)> {
        self.tags
            .get(occurrence.tag as usize)
            .copied()
            .ok_or(FactsError::Malformed("occurrence tag out of range"))
    }

    fn owned_provenance(&self, provenance: FactProvenance) -> Result<Provenance> {
        match provenance {
            FactProvenance::Static(code) => Provenance::STATIC
                .get(usize::from(code))
                .cloned()
                .ok_or(FactsError::Malformed("unknown provenance")),
            FactProvenance::Dynamic(position) => Ok(Provenance::from(self.string(position)?)),
        }
    }

    const fn checked_string(&self, position: u32) -> Result<u32> {
        if position < self.string_count {
            Ok(position)
        } else {
            Err(FactsError::Malformed("string out of range"))
        }
    }

    pub(super) const fn checked_definition(&self, position: u32) -> Result<u32> {
        if position < self.definition_count {
            Ok(position)
        } else {
            Err(FactsError::Malformed("definition out of range"))
        }
    }

    pub(super) fn definition_index(&self, position: u32) -> Result<Option<DefIndex>> {
        self.checked_definition(position)
            .map(|position| DefIndex::from_usize(position as usize))
    }
}

fn read_provenance(reader: &mut WireReader<'_>) -> Result<FactProvenance> {
    match reader.byte()? {
        DYNAMIC_PROVENANCE => Ok(FactProvenance::Dynamic(reader.number()?)),
        code => Ok(FactProvenance::Static(code)),
    }
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| FactsError::Malformed("string is not UTF-8"))
}
