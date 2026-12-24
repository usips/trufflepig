//! Compact provenance tags: static tags avoid heap allocation while dynamic
//! payloads (PHP class markers, truncated DM recovery tags) box on demand.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, ops::Deref};

/// Heap-allocated dynamic provenance wrapper (8-byte thin pointer when boxed).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct DynamicProvenance(Box<str>);

/// Static or dynamic extraction provenance (16 bytes inline).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum Provenance {
    SyntaxDeclaration,
    LexicalBinding,
    DirectLexicalCall,
    CandidateName,
    CandidateNameTruncated,
    ObservedSyntax,
    LiteralModulePath,
    RojoInstancePath,
    ShadowedRequirePath,
    ObservedReturnOrExport,
    PhpImport,
    PhpFunctionImport,
    PhpConstImport,
    PhpCall,
    PhpParentCall,
    PhpParentCallUnresolved,
    PhpMemberName,
    PhpConstant,
    PhpFqcn,
    PhpLocalBinding,
    PhpAmbiguousImport,
    UnresolvedInheritance,
    UnresolvedTraitUse,
    XenforoGeneratedPlaceholder,
    DmInclude,
    DmExplicitParentType,
    DmExplicitParentTypeNoPreproc,
    DmSameTypeOverrideOrder,
    DmParentUnverified,
    DmLexicalBinding,
    DmObservedSignalPattern,
    DmNameCandidatesNoPreproc,
    DmObservedSignalArgument,
    Dynamic(Box<DynamicProvenance>),
}

const _: () = assert!(size_of::<Provenance>() == 16);

impl Provenance {
    /// Every tag without a payload, in [`Self::static_code`] order.
    pub const STATIC: &'static [Self] = &[
        Self::SyntaxDeclaration,
        Self::LexicalBinding,
        Self::DirectLexicalCall,
        Self::CandidateName,
        Self::CandidateNameTruncated,
        Self::ObservedSyntax,
        Self::LiteralModulePath,
        Self::RojoInstancePath,
        Self::ShadowedRequirePath,
        Self::ObservedReturnOrExport,
        Self::PhpImport,
        Self::PhpFunctionImport,
        Self::PhpConstImport,
        Self::PhpCall,
        Self::PhpParentCall,
        Self::PhpParentCallUnresolved,
        Self::PhpMemberName,
        Self::PhpConstant,
        Self::PhpFqcn,
        Self::PhpLocalBinding,
        Self::PhpAmbiguousImport,
        Self::UnresolvedInheritance,
        Self::UnresolvedTraitUse,
        Self::XenforoGeneratedPlaceholder,
        Self::DmInclude,
        Self::DmExplicitParentType,
        Self::DmExplicitParentTypeNoPreproc,
        Self::DmSameTypeOverrideOrder,
        Self::DmParentUnverified,
        Self::DmLexicalBinding,
        Self::DmObservedSignalPattern,
        Self::DmNameCandidatesNoPreproc,
        Self::DmObservedSignalArgument,
    ];

    /// The tag's position in [`Self::STATIC`], or `None` for a dynamic payload.
    pub fn static_code(&self) -> Option<u8> {
        let position = Self::STATIC.iter().position(|tag| tag == self)?;
        u8::try_from(position).ok()
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::SyntaxDeclaration => "syntax_declaration",
            Self::LexicalBinding => "lexical_binding",
            Self::DirectLexicalCall => "direct_lexical_call",
            Self::CandidateName => "candidate_name",
            Self::CandidateNameTruncated => "candidate_name_truncated",
            Self::ObservedSyntax => "observed_syntax",
            Self::LiteralModulePath => "literal_module_path",
            Self::RojoInstancePath => "rojo_instance_path",
            Self::ShadowedRequirePath => "shadowed_require_path",
            Self::ObservedReturnOrExport => "observed_return_or_export",
            Self::PhpImport => "php_import",
            Self::PhpFunctionImport => "php_function_import",
            Self::PhpConstImport => "php_const_import",
            Self::PhpCall => "php_call",
            Self::PhpParentCall => "php_parent_call",
            Self::PhpParentCallUnresolved => "php_parent_call_unresolved",
            Self::PhpMemberName => "php_member_name",
            Self::PhpConstant => "php_constant",
            Self::PhpFqcn => "php_fqcn",
            Self::PhpLocalBinding => "php_local_binding",
            Self::PhpAmbiguousImport => "php_ambiguous_import",
            Self::UnresolvedInheritance => "unresolved_inheritance",
            Self::UnresolvedTraitUse => "unresolved_trait_use",
            Self::XenforoGeneratedPlaceholder => "xenforo_generated_placeholder",
            Self::DmInclude => "dm-recovery:include;preprocessor-not-evaluated",
            Self::DmExplicitParentType => "dm-recovery:explicit-parent-type",
            Self::DmExplicitParentTypeNoPreproc => {
                "dm-recovery:explicit-parent-type;preprocessor-not-evaluated"
            }
            Self::DmSameTypeOverrideOrder => "dm-recovery:same-type-override-order",
            Self::DmParentUnverified => {
                "dm-recovery:parent;project-order-or-inheritance-unverified"
            }
            Self::DmLexicalBinding => "dm-recovery:lexical-binding",
            Self::DmObservedSignalPattern => "dm-recovery:observed-signal-pattern",
            Self::DmNameCandidatesNoPreproc => {
                "dm-recovery:name-candidates;preprocessor-not-evaluated"
            }
            Self::DmObservedSignalArgument => "dm-recovery:observed-signal-argument",
            Self::Dynamic(value) => value.0.as_ref(),
        }
    }

    pub fn from_static(value: &str) -> Option<Self> {
        match value {
            "syntax_declaration" => Some(Self::SyntaxDeclaration),
            "lexical_binding" => Some(Self::LexicalBinding),
            "direct_lexical_call" => Some(Self::DirectLexicalCall),
            "candidate_name" => Some(Self::CandidateName),
            "candidate_name_truncated" => Some(Self::CandidateNameTruncated),
            "observed_syntax" => Some(Self::ObservedSyntax),
            "literal_module_path" => Some(Self::LiteralModulePath),
            "rojo_instance_path" => Some(Self::RojoInstancePath),
            "shadowed_require_path" => Some(Self::ShadowedRequirePath),
            "observed_return_or_export" => Some(Self::ObservedReturnOrExport),
            "php_import" => Some(Self::PhpImport),
            "php_function_import" => Some(Self::PhpFunctionImport),
            "php_const_import" => Some(Self::PhpConstImport),
            "php_call" => Some(Self::PhpCall),
            "php_parent_call" => Some(Self::PhpParentCall),
            "php_parent_call_unresolved" => Some(Self::PhpParentCallUnresolved),
            "php_member_name" => Some(Self::PhpMemberName),
            "php_constant" => Some(Self::PhpConstant),
            "php_fqcn" => Some(Self::PhpFqcn),
            "php_local_binding" => Some(Self::PhpLocalBinding),
            "php_ambiguous_import" => Some(Self::PhpAmbiguousImport),
            "unresolved_inheritance" => Some(Self::UnresolvedInheritance),
            "unresolved_trait_use" => Some(Self::UnresolvedTraitUse),
            "xenforo_generated_placeholder" => Some(Self::XenforoGeneratedPlaceholder),
            "dm-recovery:include;preprocessor-not-evaluated" => Some(Self::DmInclude),
            "dm-recovery:explicit-parent-type" => Some(Self::DmExplicitParentType),
            "dm-recovery:explicit-parent-type;preprocessor-not-evaluated" => {
                Some(Self::DmExplicitParentTypeNoPreproc)
            }
            "dm-recovery:same-type-override-order" => Some(Self::DmSameTypeOverrideOrder),
            "dm-recovery:parent;project-order-or-inheritance-unverified" => {
                Some(Self::DmParentUnverified)
            }
            "dm-recovery:lexical-binding" => Some(Self::DmLexicalBinding),
            "dm-recovery:observed-signal-pattern" => Some(Self::DmObservedSignalPattern),
            "dm-recovery:name-candidates;preprocessor-not-evaluated" => {
                Some(Self::DmNameCandidatesNoPreproc)
            }
            "dm-recovery:observed-signal-argument" => Some(Self::DmObservedSignalArgument),
            _ => None,
        }
    }

    pub fn from_owned(value: String) -> Self {
        Self::from_static(&value)
            .unwrap_or_else(|| Self::Dynamic(Box::new(DynamicProvenance(value.into_boxed_str()))))
    }

    pub fn append_suffix(&mut self, suffix: &str) {
        let current = self.as_str();
        let mut combined = String::with_capacity(current.len() + suffix.len());
        combined.push_str(current);
        combined.push_str(suffix);
        *self = Self::Dynamic(Box::new(DynamicProvenance(combined.into_boxed_str())));
    }
}

impl From<&str> for Provenance {
    fn from(value: &str) -> Self {
        Self::from_static(value)
            .unwrap_or_else(|| Self::Dynamic(Box::new(DynamicProvenance(value.into()))))
    }
}

impl From<String> for Provenance {
    fn from(value: String) -> Self {
        Self::from_owned(value)
    }
}

impl Deref for Provenance {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Provenance {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<&str> for Provenance {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for Provenance {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<Provenance> for &str {
    fn eq(&self, other: &Provenance) -> bool {
        *self == other.as_str()
    }
}

impl fmt::Display for Provenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Provenance {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Provenance {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ProvenanceVisitor;
        impl de::Visitor<'_> for ProvenanceVisitor {
            type Value = Provenance;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a provenance string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Provenance, E> {
                Ok(Provenance::from(value))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Provenance, E> {
                Ok(Provenance::from_owned(value))
            }
        }
        deserializer.deserialize_str(ProvenanceVisitor)
    }
}
