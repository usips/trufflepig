//! Packed 1-byte capability bitset for `EntryView`; wire format stays five flat booleans.
use serde::{Deserialize, Serialize, de, ser::SerializeStruct};
use std::fmt;

/// Packed 1-byte capability bitset for `EntryView`; wire format stays five flat booleans.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EntryCapabilities(u8);

const _: () = assert!(size_of::<EntryCapabilities>() == 1);

impl EntryCapabilities {
    pub const NONE: Self = Self(0);
    pub const DECIDE: u8 = 1 << 0;
    pub const SUPERSEDE: u8 = 1 << 1;
    pub const ANSWER: u8 = 1 << 2;
    pub const TRIAGE: u8 = 1 << 3;
    pub const CLOSE: u8 = 1 << 4;

    const FIELDS: [(u8, &'static str); 5] = [
        (Self::DECIDE, "can_decide"),
        (Self::SUPERSEDE, "can_supersede"),
        (Self::ANSWER, "can_answer"),
        (Self::TRIAGE, "can_triage"),
        (Self::CLOSE, "can_close"),
    ];

    pub const fn can_decide(self) -> bool {
        self.0 & Self::DECIDE != 0
    }
    pub const fn can_supersede(self) -> bool {
        self.0 & Self::SUPERSEDE != 0
    }
    pub const fn can_answer(self) -> bool {
        self.0 & Self::ANSWER != 0
    }
    pub const fn can_triage(self) -> bool {
        self.0 & Self::TRIAGE != 0
    }
    pub const fn can_close(self) -> bool {
        self.0 & Self::CLOSE != 0
    }

    pub const fn with_decide(self, enabled: bool) -> Self {
        self.with_bit(Self::DECIDE, enabled)
    }
    pub const fn with_supersede(self, enabled: bool) -> Self {
        self.with_bit(Self::SUPERSEDE, enabled)
    }
    pub const fn with_answer(self, enabled: bool) -> Self {
        self.with_bit(Self::ANSWER, enabled)
    }
    pub const fn with_triage(self, enabled: bool) -> Self {
        self.with_bit(Self::TRIAGE, enabled)
    }
    pub const fn with_close(self, enabled: bool) -> Self {
        self.with_bit(Self::CLOSE, enabled)
    }

    const fn with_bit(self, bit: u8, enabled: bool) -> Self {
        if enabled {
            Self(self.0 | bit)
        } else {
            Self(self.0 & !bit)
        }
    }
}

impl Serialize for EntryCapabilities {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("EntryCapabilities", Self::FIELDS.len())?;
        for (bit, name) in Self::FIELDS {
            state.serialize_field(name, &(self.0 & bit != 0))?;
        }
        state.end()
    }
}

impl<'de> Deserialize<'de> for EntryCapabilities {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        enum Key {
            Bit(u8, &'static str),
            Other,
        }
        impl<'de> Deserialize<'de> for Key {
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct KeyVisitor;
                impl de::Visitor<'_> for KeyVisitor {
                    type Value = Key;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("entry capability field name")
                    }
                    fn visit_str<E: de::Error>(
                        self,
                        value: &str,
                    ) -> std::result::Result<Self::Value, E> {
                        Ok(EntryCapabilities::FIELDS
                            .into_iter()
                            .find_map(|(bit, name)| (name == value).then_some(Key::Bit(bit, name)))
                            .unwrap_or(Key::Other))
                    }
                }
                deserializer.deserialize_identifier(KeyVisitor)
            }
        }
        struct CapabilitiesVisitor;
        impl<'de> de::Visitor<'de> for CapabilitiesVisitor {
            type Value = EntryCapabilities;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("entry capability flags")
            }
            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut bits = 0u8;
                let mut seen = 0u8;
                while let Some(key) = map.next_key::<Key>()? {
                    match key {
                        Key::Bit(bit, name) => {
                            if seen & bit != 0 {
                                return Err(de::Error::duplicate_field(name));
                            }
                            seen |= bit;
                            if map.next_value::<bool>()? {
                                bits |= bit;
                            }
                        }
                        Key::Other => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                for (bit, name) in EntryCapabilities::FIELDS {
                    if seen & bit == 0 {
                        return Err(de::Error::missing_field(name));
                    }
                }
                Ok(EntryCapabilities(bits))
            }
        }
        deserializer.deserialize_struct(
            "EntryCapabilities",
            &[
                "can_decide",
                "can_supersede",
                "can_answer",
                "can_triage",
                "can_close",
            ],
            CapabilitiesVisitor,
        )
    }
}
