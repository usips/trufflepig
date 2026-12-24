//! Whether a method is called on a value of unknown type.

/// How a language writes a method call on a value.
struct ReceiverSyntax {
    /// Written between a value and its method, longest first.
    separators: &'static [&'static [u8]],
    /// Values whose type is the enclosing one or its parent.
    enclosing: &'static [&'static [u8]],
}

impl ReceiverSyntax {
    const PHP: Self = Self {
        separators: &[b"?->", b"->", b"::"],
        enclosing: &[b"$this"],
    };
    const RUST: Self = Self {
        separators: &[b"."],
        enclosing: &[b"self"],
    };
    const SCRIPT: Self = Self {
        separators: &[b"?.", b"."],
        enclosing: &[b"this", b"super"],
    };
    const CSHARP: Self = Self {
        separators: &[b"?.", b"."],
        enclosing: &[b"this", b"base"],
    };
    const LUAU: Self = Self {
        separators: &[b":", b"."],
        enclosing: &[b"self"],
    };

    fn of(language: &str) -> Option<Self> {
        match language {
            "php" => Some(Self::PHP),
            "rust" => Some(Self::RUST),
            "typescript" | "javascript" => Some(Self::SCRIPT),
            "csharp" => Some(Self::CSHARP),
            "luau" => Some(Self::LUAU),
            _ => None,
        }
    }
}

/// Whether the name at `start` is called on a value other than the enclosing
/// object: `a.b()` or `self.a.b()`, but not `self.b()`, `b()` or `A::b()`.
pub(super) fn on_value(language: &str, source: &[u8], start: usize) -> bool {
    let (Some(syntax), Some(before)) = (ReceiverSyntax::of(language), source.get(..start)) else {
        return false;
    };
    let before = before.trim_ascii_end();
    let Some((separator, receiver)) = syntax.separators.iter().find_map(|separator| {
        let receiver = before.strip_suffix(*separator)?;
        Some((*separator, receiver.trim_ascii_end()))
    }) else {
        return false;
    };
    // `0..b()`, `...b()` and `x..b()` are ranges, spreads and concatenation.
    if separator == b"." && receiver.ends_with(b".") {
        return false;
    }
    let name = receiver
        .iter()
        .rposition(|&byte| {
            !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80)
        })
        .map_or(0, |index| index + 1);
    let written = &receiver[name..];
    // A member that happens to be called `self` is an ordinary value.
    let member = receiver[..name].ends_with(b".") || receiver[..name].ends_with(b"->");
    if syntax.enclosing.contains(&written) && !member {
        return false;
    }
    // Before `::`, a bare name is a class, while a variable or expression holds one.
    separator != b"::" || written.is_empty() || written.starts_with(b"$")
}
