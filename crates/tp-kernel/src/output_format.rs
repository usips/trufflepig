//! Pure output format selection, response budget ceiling, and lines grammar.
pub mod lines_format;

use crate::kernel_error::Result;

/// Largest serialized response budget in `o200k_base` tokens.
pub const MAX_BUDGET: usize = 1_000_000;

/// Serialization a page verb renders and budgets: JSON objects or tab lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputFormat {
    #[default]
    Json,
    Lines,
}

impl OutputFormat {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "json" => Ok(Self::Json),
            "lines" => Ok(Self::Lines),
            other => Err(coded!(InvalidOptions, "unknown output format {other}").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parses_known_names_only() {
        assert_eq!(OutputFormat::parse("json").unwrap(), OutputFormat::Json);
        assert_eq!(OutputFormat::parse("lines").unwrap(), OutputFormat::Lines);
        assert!(OutputFormat::parse("yaml").is_err());
    }
}
