use super::byte_pair_merge::{count_by_heap, count_by_scan};
use super::*;
use std::path::Path;

/// Characters on both sides of every class the split pattern distinguishes.
const ALPHABET: &[char] = &[
    'a',
    'e',
    'l',
    's',
    't',
    'v',
    'A',
    'L',
    'S',
    'T',
    'Z',
    'ſ',
    'ß',
    'é',
    'É',
    'ǅ',
    'ʰ',
    'ª',
    '中',
    'の',
    'ה',
    'ก',
    '\u{301}',
    '\u{20DD}',
    '\u{903}',
    '0',
    '7',
    '²',
    'Ⅷ',
    '٣',
    ' ',
    ' ',
    '\t',
    '\n',
    '\r',
    '\u{A0}',
    '\u{2003}',
    '\u{2028}',
    '\u{85}',
    '\'',
    '\'',
    '’',
    '/',
    '.',
    '_',
    '{',
    '=',
    '"',
    '€',
    '😀',
    '\u{200D}',
    '\u{FE0F}',
    '\u{FFFD}',
    '\0',
    '\u{E000}',
    '\u{10FFFF}',
    'K',
];

struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

#[track_caller]
fn assert_matches_tiktoken(text: &str) {
    let expected = tiktoken_rs::o200k_base_singleton()
        .encode_ordinary(text)
        .len();
    let shown: String = text.chars().take(80).collect();
    assert_eq!(
        count_tokens(text),
        expected,
        "{shown:?} ({} bytes)",
        text.len()
    );
    assert!(within_token_limit(text, expected), "{shown:?}");
    assert!(
        expected == 0 || !within_token_limit(text, expected - 1),
        "{shown:?}"
    );
}

#[test]
fn counts_match_tiktoken_on_random_class_mixtures() {
    let mut random = Random(0x5EED);
    for _ in 0..60_000 {
        let length = 1 + random.below(14);
        let text: String = (0..length)
            .map(|_| ALPHABET[random.below(ALPHABET.len())])
            .collect();
        assert_matches_tiktoken(&text);
    }
}

#[test]
fn counts_match_tiktoken_on_random_unicode() {
    let mut random = Random(0xC0DE);
    for _ in 0..4_000 {
        let text: String = (0..40)
            .filter_map(|_| {
                let planes = [0x80, 0x800, 0x3000, 0x1_0000, 0x11_0000];
                let plane = planes[random.below(planes.len())];
                char::from_u32(random.below(plane) as u32)
            })
            .collect();
        assert_matches_tiktoken(&text);
    }
}

#[test]
fn every_character_alone_and_after_a_letter_matches_tiktoken() {
    let mut text = String::with_capacity(16);
    for character in ('\0'..=char::MAX).step_by(7).chain('\0'..='\u{2FFF}') {
        text.clear();
        text.extend(['x', character, 'Y', ' ', character]);
        assert_matches_tiktoken(&text);
    }
}

#[test]
fn counts_match_tiktoken_on_long_runs() {
    for character in [
        'a', 'A', ' ', '\n', '=', '-', '/', '0', '\t', 'é', '中', '\u{301}', '😀',
    ] {
        for length in (1..260).chain([1_000, 4_097]) {
            let run: String = std::iter::repeat_n(character, length).collect();
            assert_matches_tiktoken(&run);
            assert_matches_tiktoken(&format!("{run}x"));
        }
    }
}

#[test]
fn counts_match_tiktoken_when_text_is_cut_inside_characters() {
    let text = "fn café(名前: &str) -> Ünïcode { 'l' + \"😀👩‍👩‍👧\" } // naïve\r\n\t½ ‘s’";
    let bytes = text.as_bytes();
    for start in 0..bytes.len() {
        for end in start..=bytes.len() {
            assert_matches_tiktoken(&String::from_utf8_lossy(&bytes[start..end]));
        }
    }
}

#[test]
fn both_merge_strategies_agree() {
    let mut random = Random(0xBEEF);
    for _ in 0..20_000 {
        let length = 2 + random.below(126);
        let spread = 1 + random.below(26);
        let piece: Vec<u8> = (0..length)
            .map(|_| b'a' + random.below(spread) as u8)
            .collect();
        assert_eq!(count_by_scan(&piece), count_by_heap(&piece), "{piece:?}");
    }
}

#[test]
fn a_megabyte_run_is_counted_without_quadratic_work() {
    let started = std::time::Instant::now();
    let counted = count_tokens(&"q".repeat(1 << 20));
    assert!(counted > 1_000);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn repository_sources_and_documents_match_tiktoken() {
    let repository = tp_test_support::repo_root();
    let compared =
        compare_tree(&repository.join("docs")) + compare_tree(&repository.join("crates"));
    assert!(compared > 100, "compared only {compared} files");
}

/// `TOKEN_CORPUS=DIR cargo test -p tp-runtime --release -- --ignored token_corpus`.
#[test]
#[ignore = "needs a corpus directory in TOKEN_CORPUS"]
fn token_corpus_matches_tiktoken() {
    let corpus = std::env::var_os("TOKEN_CORPUS").expect("set TOKEN_CORPUS");
    let compared = std::env::split_paths(&corpus)
        .map(|root| compare_tree(&root))
        .sum::<usize>();
    println!("compared {compared} files");
    assert!(compared > 0);
}

/// Compares every readable file of at most 2 MiB; returns how many.
fn compare_tree(root: &Path) -> usize {
    let mut compared = 0;
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap().flatten() {
            let kind = entry.file_type().unwrap();
            let name = entry.file_name();
            if kind.is_dir() && name != ".git" && name != "target" {
                pending.push(entry.path());
            } else if kind.is_file()
                && entry.metadata().unwrap().len() <= 2 << 20
                && let Ok(bytes) = std::fs::read(entry.path())
            {
                let text = String::from_utf8_lossy(&bytes);
                let expected = tiktoken_rs::o200k_base_singleton()
                    .encode_ordinary(&text)
                    .len();
                assert_eq!(count_tokens(&text), expected, "{}", entry.path().display());
                compared += 1;
            }
        }
    }
    compared
}
