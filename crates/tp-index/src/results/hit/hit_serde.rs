//! Wire-compatible flat JSON serialization for [`Hit`] without `serde(flatten)`.

use super::{DefinitionTarget, Hit, HitExtras};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
    ser::SerializeStruct,
};
use std::{fmt, num::NonZeroU32};

impl Serialize for Hit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let candidates = self.candidates();
        let field_count = 8
            + usize::from(!self.handle.is_empty())
            + usize::from(self.container().is_some())
            + usize::from(self.provenance().is_some())
            + usize::from(self.resolution().is_some())
            + usize::from(!candidates.is_empty())
            + usize::from(self.target().is_some())
            + usize::from(self.snippet().is_some())
            + usize::from(self.repeats.is_some())
            + usize::from(self.differs);
        let mut state = serializer.serialize_struct("Hit", field_count)?;
        if !self.handle.is_empty() {
            state.serialize_field("handle", self.handle.as_ref())?;
        }
        state.serialize_field("path", self.path.as_ref())?;
        state.serialize_field("revision", &self.revision())?;
        state.serialize_field("start", &self.start)?;
        state.serialize_field("end", &self.end)?;
        state.serialize_field("start_line", &self.start_line)?;
        state.serialize_field("end_line", &self.end_line)?;
        state.serialize_field("name", self.name.as_ref())?;
        state.serialize_field("kind", self.kind.as_ref())?;
        if let Some(container) = self.container() {
            state.serialize_field("container", container)?;
        }
        if let Some(provenance) = self.provenance() {
            state.serialize_field("provenance", provenance)?;
        }
        if let Some(resolution) = self.resolution() {
            state.serialize_field("resolution", resolution)?;
        }
        if !candidates.is_empty() {
            state.serialize_field("candidates", candidates)?;
        }
        if let Some(target) = self.target() {
            state.serialize_field("target", target)?;
        }
        if let Some(snippet) = self.snippet() {
            state.serialize_field("snippet", snippet)?;
        }
        if let Some(repeats) = self.repeats {
            state.serialize_field("repeats", &repeats)?;
        }
        if self.differs {
            state.serialize_field("differs", &self.differs)?;
        }
        state.end()
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum HitField {
    Handle,
    Path,
    Revision,
    Start,
    End,
    StartLine,
    EndLine,
    Name,
    Kind,
    Container,
    Provenance,
    Resolution,
    Candidates,
    Target,
    Snippet,
    Repeats,
    Differs,
    #[serde(other)]
    Ignore,
}

impl<'de> Deserialize<'de> for Hit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HitVisitor;

        impl<'de> Visitor<'de> for HitVisitor {
            type Value = Hit;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a Hit object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Hit, A::Error> {
                let mut handle: Option<Box<str>> = None;
                let mut path: Option<Box<str>> = None;
                let mut start: Option<u32> = None;
                let mut end: Option<u32> = None;
                let mut start_line: Option<u32> = None;
                let mut end_line: Option<u32> = None;
                let mut name: Option<Box<str>> = None;
                let mut kind: Option<Box<str>> = None;
                let mut repeats: Option<NonZeroU32> = None;
                let mut differs = false;
                let mut extras = HitExtras::default();

                while let Some(field) = map.next_key::<HitField>()? {
                    match field {
                        HitField::Handle => handle = Some(map.next_value()?),
                        HitField::Path => path = Some(map.next_value()?),
                        HitField::Revision => extras.revision = map.next_value()?,
                        HitField::Start => start = Some(map.next_value()?),
                        HitField::End => end = Some(map.next_value()?),
                        HitField::StartLine => start_line = Some(map.next_value()?),
                        HitField::EndLine => end_line = Some(map.next_value()?),
                        HitField::Name => name = Some(map.next_value()?),
                        HitField::Kind => kind = Some(map.next_value()?),
                        HitField::Container => extras.container = map.next_value()?,
                        HitField::Provenance => extras.provenance = map.next_value()?,
                        HitField::Resolution => extras.resolution = map.next_value()?,
                        HitField::Candidates => {
                            let list: Vec<DefinitionTarget> = map.next_value()?;
                            extras.candidates = list.into_boxed_slice();
                        }
                        HitField::Target => extras.target = map.next_value()?,
                        HitField::Snippet => extras.snippet = map.next_value()?,
                        HitField::Repeats => repeats = map.next_value()?,
                        HitField::Differs => differs = map.next_value()?,
                        HitField::Ignore => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }

                Ok(Hit {
                    handle: handle.unwrap_or_default(),
                    path: path.ok_or_else(|| de::Error::missing_field("path"))?,
                    name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                    kind: kind.ok_or_else(|| de::Error::missing_field("kind"))?,
                    start: start.ok_or_else(|| de::Error::missing_field("start"))?,
                    end: end.ok_or_else(|| de::Error::missing_field("end"))?,
                    start_line: start_line.ok_or_else(|| de::Error::missing_field("start_line"))?,
                    end_line: end_line.ok_or_else(|| de::Error::missing_field("end_line"))?,
                    repeats,
                    differs,
                    extras: (!extras.is_empty()).then(|| Box::new(extras)),
                })
            }
        }

        deserializer.deserialize_struct(
            "Hit",
            &[
                "handle",
                "path",
                "revision",
                "start",
                "end",
                "start_line",
                "end_line",
                "name",
                "kind",
                "container",
                "provenance",
                "resolution",
                "candidates",
                "target",
                "snippet",
                "repeats",
                "differs",
            ],
            HitVisitor,
        )
    }
}
