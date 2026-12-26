use super::{MAX_BATCH_INPUTS, MAX_BATCH_PADDED_TOKENS, MAX_INPUT_TOKENS};
use crate::Embedding;
use crate::semantic_error::{Result, SemanticError};
use fastembed::TextEmbedding;
use std::ops::Range;
use tokenizers::{EncodeOptions, Tokenizer};
use tp_kernel::coded_error::{CodedContext, CodedFailure, CodedFailureContext, format_chain};

fn token_length(tokenizer: &Tokenizer, text: &str, index: usize) -> Result<usize> {
    // Measure the full input including special tokens before FastEmbed can truncate it.
    let options = EncodeOptions::default()
        .without_padding()
        .without_truncation();
    let encodings = tokenizer
        .encode(text, &options)
        .wait()
        .map_err(|e| SemanticError::msg(e.to_string()))?;
    let [encoded] = encodings.as_slice() else {
        return Err(coded!(
            SemanticUnavailable,
            "expected one encoding for input {index}"
        )
        .into());
    };
    let length = encoded.len();
    if length > MAX_INPUT_TOKENS {
        return Err(coded!(
            SemanticUnavailable,
            "input at batch index {index} exceeds {MAX_INPUT_TOKENS} model tokens (got {length})"
        )
        .into());
    }
    Ok(length)
}

pub(super) fn plan_batch_ranges(token_lengths: &[usize]) -> Result<Vec<Range<usize>>> {
    for (index, &length) in token_lengths.iter().enumerate() {
        if length > MAX_INPUT_TOKENS {
            return Err(coded!(
                SemanticUnavailable,
                "input at batch index {index} exceeds {MAX_INPUT_TOKENS} model tokens (got {length})"
            )
            .into());
        }
    }
    let mut ranges = Vec::with_capacity(token_lengths.len().div_ceil(MAX_BATCH_INPUTS));
    let mut start = 0;
    while start < token_lengths.len() {
        let mut end = start;
        let mut padded_tokens = 0;
        while end < token_lengths.len() && end - start < MAX_BATCH_INPUTS {
            let candidate_max = padded_tokens.max(token_lengths[end]);
            let candidate_count = end - start + 1;
            if candidate_max.saturating_mul(candidate_count) > MAX_BATCH_PADDED_TOKENS {
                break;
            }
            padded_tokens = candidate_max;
            end += 1;
        }
        if end == start {
            return Err(coded!(
                SemanticUnavailable,
                "input at batch index {start} cannot fit the padded token limit"
            )
            .into());
        }
        ranges.push(start..end);
        start = end;
    }
    Ok(ranges)
}

pub(super) fn infer_batch(model: &mut TextEmbedding, texts: &[&str]) -> Result<Vec<Embedding>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let token_lengths = texts
        .iter()
        .enumerate()
        .map(|(index, text)| token_length(&model.tokenizer, text, index))
        .collect::<Result<Vec<_>>>()?;
    let ranges = plan_batch_ranges(&token_lengths)?;
    let mut embeddings = Vec::with_capacity(texts.len());
    for range in ranges {
        let batch = model
            .embed(&texts[range.clone()], Some(range.len()))
            .with_coded_context(|| {
                coded!(
                    SemanticUnavailable,
                    "inference failed for batch inputs {}..{}",
                    range.start,
                    range.end
                )
            })?;
        if batch.len() != range.len() {
            return Err(coded!(
                SemanticUnavailable,
                "model returned {} embeddings for {} inputs",
                batch.len(),
                range.len()
            )
            .into());
        }
        for (offset, vector) in batch.iter().enumerate() {
            embeddings.push(Embedding::from_values(vector).with_coded_cause(|| {
                coded!(
                    SemanticUnavailable,
                    "invalid model output for batch input {}",
                    range.start + offset
                )
            })?);
        }
    }
    Ok(embeddings)
}

pub(super) fn infer_batch_isolated(
    model: &mut TextEmbedding,
    texts: &[&str],
) -> Vec<Result<Embedding>> {
    let mut results = (0..texts.len())
        .map(|_| None)
        .collect::<Vec<Option<Result<Embedding>>>>();
    let mut valid = Vec::with_capacity(texts.len());
    for (index, text) in texts.iter().enumerate() {
        match token_length(&model.tokenizer, text, index) {
            Ok(length) => valid.push((index, length)),
            Err(error) => results[index] = Some(Err(error)),
        }
    }

    let lengths = valid.iter().map(|(_, length)| *length).collect::<Vec<_>>();
    let ranges = match plan_batch_ranges(&lengths) {
        Ok(ranges) => ranges,
        Err(error) => {
            let message = format_chain(&error);
            for (index, _) in valid {
                let cloned = match error.coded_error() {
                    Some(coded) => SemanticError::Coded(coded.appended("")),
                    None => SemanticError::msg(message.clone()),
                };
                results[index] = Some(Err(cloned));
            }
            return finalize_isolated_results(results);
        }
    };

    for range in ranges {
        isolate_batch(model, texts, &valid, range, &mut results);
    }
    finalize_isolated_results(results)
}

fn finalize_isolated_results(results: Vec<Option<Result<Embedding>>>) -> Vec<Result<Embedding>> {
    results
        .into_iter()
        .enumerate()
        .map(|(index, result)| {
            result.unwrap_or_else(|| {
                Err(coded!(
                    SemanticUnavailable,
                    "missing isolated inference result for batch input {index}"
                )
                .into())
            })
        })
        .collect()
}

fn isolate_batch(
    model: &mut TextEmbedding,
    texts: &[&str],
    valid: &[(usize, usize)],
    range: Range<usize>,
    results: &mut [Option<Result<Embedding>>],
) {
    let original_indices = valid[range.clone()]
        .iter()
        .map(|(index, _)| *index)
        .collect::<Vec<_>>();
    let batch = original_indices
        .iter()
        .map(|index| texts[*index])
        .collect::<Vec<_>>();
    match infer_one_planned_batch(model, &batch, &original_indices) {
        Ok(embeddings) => {
            for (index, embedding) in original_indices.into_iter().zip(embeddings) {
                results[index] = Some(Ok(embedding));
            }
        }
        Err(error) if range.len() == 1 => {
            results[original_indices[0]] = Some(Err(error));
        }
        Err(_) => {
            let middle = range.start + range.len() / 2;
            isolate_batch(model, texts, valid, range.start..middle, results);
            isolate_batch(model, texts, valid, middle..range.end, results);
        }
    }
}

fn infer_one_planned_batch(
    model: &mut TextEmbedding,
    texts: &[&str],
    original_indices: &[usize],
) -> Result<Vec<Embedding>> {
    let batch = model
        .embed(texts, Some(texts.len()))
        .with_coded_context(|| {
            coded!(
                SemanticUnavailable,
                "inference failed for batch inputs {}..{}",
                original_indices.first().copied().unwrap_or(0),
                original_indices
                    .last()
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1)
            )
        })?;
    if batch.len() != texts.len() {
        return Err(coded!(
            SemanticUnavailable,
            "model returned {} embeddings for {} inputs",
            batch.len(),
            texts.len()
        )
        .into());
    }
    batch
        .iter()
        .enumerate()
        .map(|(offset, vector)| {
            Ok(Embedding::from_values(vector).with_coded_cause(|| {
                coded!(
                    SemanticUnavailable,
                    "invalid model output for batch input {}",
                    original_indices[offset]
                )
            })?)
        })
        .collect()
}

pub(super) fn infer(model: &mut TextEmbedding, text: &str) -> Result<Embedding> {
    Ok(infer_batch(model, &[text])?
        .pop()
        .with_coded_context(|| coded!(SemanticUnavailable, "missing model output"))?)
}

#[cfg(test)]
mod tests {
    use super::{MAX_INPUT_TOKENS, token_length};

    #[test]
    fn reranker_space_normalizer_collapses_repeated_spaces() {
        let tokenizer = tokenizers::from_str(
            r#"{
                "normalizer": {"type": "Replace", "pattern": {"Regex": " {2,}"}, "content": "▁"},
                "pre_tokenizer": {"type": "WhitespaceSplit"},
                "model": {"type": "WordLevel", "unk_token": "[UNK]", "vocab": {"[UNK]": 0}}
            }"#,
        )
        .unwrap();
        assert_eq!(token_length(&tokenizer, "x x", 0).unwrap(), 2);
        assert_eq!(token_length(&tokenizer, "x  x", 0).unwrap(), 1);
    }

    #[test]
    fn token_limit_includes_special_tokens_before_truncation() {
        let tokenizer = tokenizers::from_str(
            r#"{
                "truncation": {"max_length": 8, "strategy": "LongestFirst", "stride": 0},
                "pre_tokenizer": {"type": "WhitespaceSplit"},
                "post_processor": {"type": "BertProcessing", "sep": ["[SEP]", 1], "cls": ["[CLS]", 2]},
                "model": {"type": "WordLevel", "unk_token": "[UNK]",
                          "vocab": {"[UNK]": 0, "[SEP]": 1, "[CLS]": 2, "x": 3}}
            }"#,
        )
        .unwrap();
        let mut input = "x ".repeat(MAX_INPUT_TOKENS - 2);
        assert_eq!(
            token_length(&tokenizer, &input, 0).unwrap(),
            MAX_INPUT_TOKENS
        );
        input.push('x');
        let error = token_length(&tokenizer, &input, 1).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("exceeds 4096 model tokens (got 4097)")
        );
    }
}
