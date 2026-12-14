//! Complete-response accounting against the named o200k_base tokenizer.
use crate::runtime_error::Result;
use serde::Serialize;
use tp_kernel::output_format::OutputFormat;

/// Builds the shared o200k_base tokenizer ahead of its first budget.
pub fn prewarm_tokenizer() {
    let _ = tiktoken_rs::o200k_base_singleton();
}

/// Counts exact `o200k_base` ordinary tokens for a rendered UTF-8 response.
pub fn count_tokens(text: &str) -> usize {
    tiktoken_rs::o200k_base_singleton()
        .encode_ordinary(text)
        .len()
}

pub struct OutputBudget {
    /// The process-wide o200k_base tokenizer, built once on first use and owned
    /// by `tiktoken_rs` for the life of the process (an interner-style static:
    /// immutable, shared by every budget and request thread).
    tokenizer: &'static tiktoken_rs::CoreBPE,
    pub limit: usize,
    pub format: OutputFormat,
}

impl OutputBudget {
    pub fn new(limit: usize) -> Result<Self> {
        Ok(Self {
            tokenizer: tiktoken_rs::o200k_base_singleton(),
            limit,
            format: OutputFormat::Json,
        })
    }

    /// Selects the serialization page verbs fit; `render` stays JSON regardless.
    pub fn with_format(mut self, format: OutputFormat) -> Self {
        self.format = format;
        self
    }

    pub fn encode(&self, value: &impl Serialize) -> Result<String> {
        let mut text = serde_json::to_string(value)?;
        text.push('\n');
        Ok(text)
    }

    pub fn fits(&self, text: &str) -> bool {
        self.tokenizer.encode_ordinary(text).len() <= self.limit
    }

    pub fn render(&self, value: &impl Serialize) -> Result<String> {
        let text = self.encode(value)?;
        if !self.fits(&text) {
            return Err(coded!(
                BudgetTooSmall,
                "complete response exceeds {} o200k_base tokens",
                self.limit
            )
            .into());
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_complete_serialization() {
        let budget = OutputBudget::new(8).unwrap();
        assert!(budget.render(&serde_json::json!({"x":"hi"})).is_ok());
        assert!(
            budget
                .render(&serde_json::json!({"a very long header":"repeated words ".repeat(20)}))
                .is_err()
        );
        assert!(
            OutputBudget::new(0)
                .unwrap()
                .render(&serde_json::json!({}))
                .is_err()
        );
        assert_eq!(
            OutputBudget::new(1)
                .unwrap()
                .with_format(OutputFormat::Lines)
                .format,
            OutputFormat::Lines
        );
    }
}
