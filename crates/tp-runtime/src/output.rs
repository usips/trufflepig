//! Complete-response accounting against the named o200k_base tokenizer.
use crate::runtime_error::Result;
use serde::Serialize;
use tp_kernel::output_format::OutputFormat;

mod token_counter;
pub use token_counter::count_tokens;

pub struct OutputBudget {
    pub limit: usize,
    pub format: OutputFormat,
}

impl OutputBudget {
    pub fn new(limit: usize) -> Result<Self> {
        Ok(Self {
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
        token_counter::within_token_limit(text, self.limit)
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
