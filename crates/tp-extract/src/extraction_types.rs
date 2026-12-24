//! Compact extraction enums and index newtypes with zero-copy string serialization.

mod provenance;
pub use provenance::Provenance;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, num::NonZeroU32, ops::Deref};

/// Zero-based index into `Extraction::definitions`, stored as `index + 1` so
/// `Option<DefIndex>` uses the zero niche (4 bytes total).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DefIndex(NonZeroU32);

const _: () = assert!(size_of::<DefIndex>() == 4);
const _: () = assert!(size_of::<Option<DefIndex>>() == 4);

impl DefIndex {
    pub fn from_usize(index: usize) -> Option<Self> {
        let raw = u32::try_from(index).ok()?.checked_add(1)?;
        NonZeroU32::new(raw).map(Self)
    }

    pub const fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    pub const fn as_u32(self) -> u32 {
        self.0.get() - 1
    }
}

impl Serialize for DefIndex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.as_u32())
    }
}

impl<'de> Deserialize<'de> for DefIndex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u32::deserialize(deserializer)?;
        raw.checked_add(1)
            .and_then(NonZeroU32::new)
            .map(Self)
            .ok_or_else(|| de::Error::custom("definition index overflow"))
    }
}

macro_rules! closed_str_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        const _: () = assert!(size_of::<$name>() == 1);
        const _: () = assert!(size_of::<Option<$name>>() == 1);

        impl $name {
            /// Every value, in [`Self::code`] order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The value's position in [`Self::ALL`]. Stored facts use it, so
            /// their cache version hashes the whole list.
            pub const fn code(self) -> u8 {
                self as u8
            }

            pub fn from_code(code: u8) -> Option<Self> {
                Self::ALL.get(usize::from(code)).copied()
            }

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                self.as_str()
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct EnumVisitor;
                impl de::Visitor<'_> for EnumVisitor {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str(concat!("a valid ", stringify!($name), " string"))
                    }

                    fn visit_str<E: de::Error>(self, value: &str) -> Result<$name, E> {
                        $name::parse(value)
                            .ok_or_else(|| E::unknown_variant(value, &[$($text),+]))
                    }
                }
                deserializer.deserialize_str(EnumVisitor)
            }
        }
    };
}

closed_str_enum! {
    /// Supported extraction source languages.
    #[derive(Default)]
    pub enum SourceLanguage {
        Rust => "rust",
        TypeScript => "typescript",
        JavaScript => "javascript",
        CSharp => "csharp",
        Php => "php",
        Luau => "luau",
        DreamMaker => "dreammaker",
        #[default]
        Text => "text",
    }
}

closed_str_enum! {
    /// Outcome status of a single-file extraction pass.
    #[derive(Default)]
    pub enum ExtractionStatus {
        Complete => "complete",
        #[default]
        LexicalOnly => "lexical_only",
        Cancelled => "cancelled",
        Recovered => "recovered",
        RecoveredIncomplete => "recovered_incomplete",
        ParseError => "parse_error",
        DepthLimit => "depth_limit",
        FactLimit => "fact_limit",
        InvalidEncoding => "invalid_encoding",
        IncompatibleGrammar => "incompatible_grammar",
        InvalidQuery => "invalid_query",
    }
}

closed_str_enum! {
    /// Declared symbol kind emitted by language extractors.
    pub enum DefinitionKind {
        Alias => "alias",
        Binding => "binding",
        Class => "class",
        Constant => "constant",
        Constructor => "constructor",
        Delegate => "delegate",
        Enum => "enum",
        EnumCase => "enum_case",
        EnumMember => "enum_member",
        Event => "event",
        Field => "field",
        Function => "function",
        Import => "import",
        Interface => "interface",
        Local => "local",
        Macro => "macro",
        Method => "method",
        Module => "module",
        Namespace => "namespace",
        Parameter => "parameter",
        Proc => "proc",
        Property => "property",
        Record => "record",
        Struct => "struct",
        Trait => "trait",
        Type => "type",
        TypeParameter => "type_parameter",
        Var => "var",
        Variable => "variable",
        Variant => "variant",
        Verb => "verb",
    }
}

closed_str_enum! {
    /// Syntactic or semantic role of an identifier occurrence.
    pub enum OccurrenceRole {
        Call => "call",
        Declaration => "declaration",
        Import => "import",
        ImportPath => "import_path",
        Include => "include",
        Macro => "macro",
        MacroReference => "macro_reference",
        Override => "override",
        ParentCall => "parent_call",
        ParentType => "parent_type",
        Read => "read",
        Reference => "reference",
        Require => "require",
        Signal => "signal",
        SignalCall => "signal_call",
        Type => "type",
    }
}

impl OccurrenceRole {
    /// Whether the occurrence spells a path that module resolution follows.
    pub const fn is_module_path(self) -> bool {
        matches!(self, Self::Require | Self::ImportPath | Self::Include)
    }
}

closed_str_enum! {
    /// Directed relationship kind between definitions or unresolved evidence.
    pub enum RelationshipKind {
        Call => "call",
        Calls => "calls",
        ExportCandidate => "export_candidate",
        Extends => "extends",
        Implements => "implements",
        Imports => "imports",
        Inheritance => "inheritance",
        MacroReference => "macro_reference",
        Override => "override",
        ParentCall => "parent_call",
        PhpMarker => "__trufflepig_php_marker_v1",
        Reference => "reference",
        SignalCall => "signal_call",
        UsesTrait => "uses_trait",
    }
}
