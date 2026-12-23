//! Writes the `o200k_base` vocabulary and the Unicode classes of its split pattern as
//! flat tables, read from the `tiktoken-rs` and `regex-syntax` dependencies.
//! `src/output/token_counter.rs` maps them read-only into the binary.

use regex_syntax::hir::{Class, HirKind};
use std::{env, fs, path::Path};

mod vocabulary_layout {
    include!("src/output/token_counter/vocabulary_layout.rs");
}
use vocabulary_layout::{
    CASELESS, LOWER, MARK, MAX_TOKEN_BYTES, NEWLINE, NUMBER, OTHER, SLOT_BITS, SPACE, TOKEN_COUNT,
    UPPER, vocabulary_hash,
};

const CLASS_BLOCK: usize = 256;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/output/token_counter/vocabulary_layout.rs");
    let out = env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    write_vocabulary(Path::new(&out));
    write_character_classes(Path::new(&out));
}

fn write_vocabulary(out: &Path) {
    let tokenizer = tiktoken_rs::o200k_base().expect("load the o200k_base vocabulary");
    let mut bytes = Vec::with_capacity(2 << 20);
    let mut ends = Vec::with_capacity((TOKEN_COUNT as usize + 1) * 4);
    let mut slots = vec![0u32; 1 << SLOT_BITS];
    ends.extend_from_slice(&0u32.to_le_bytes());
    for (rank, token) in
        (0..TOKEN_COUNT).zip(tokenizer._decode_native_and_split((0..TOKEN_COUNT).collect()))
    {
        assert!(
            !token.is_empty() && token.len() <= MAX_TOKEN_BYTES,
            "token {rank} has {} bytes",
            token.len()
        );
        let (mut slot, fingerprint) = vocabulary_hash(&token);
        while slots[slot] != 0 {
            slot = (slot + 1) % slots.len();
        }
        slots[slot] = fingerprint | (rank + 1);
        bytes.extend_from_slice(&token);
        let end = u32::try_from(bytes.len()).expect("vocabulary fits u32 offsets");
        ends.extend_from_slice(&end.to_le_bytes());
    }
    let slots: Vec<u8> = slots.iter().flat_map(|slot| slot.to_le_bytes()).collect();
    write(out, "o200k_token_bytes.bin", &bytes);
    write(out, "o200k_token_ends.bin", &ends);
    write(out, "o200k_slots.bin", &slots);
}

/// A two-stage table: one block index per 256 code points, then the distinct blocks.
fn write_character_classes(out: &Path) {
    let mut classes = vec![OTHER; char::MAX as usize + 1];
    for (pattern, class) in [
        (r"[\p{Lu}\p{Lt}]", UPPER),
        (r"\p{Ll}", LOWER),
        (r"[\p{Lm}\p{Lo}]", CASELESS),
        (r"\p{M}", MARK),
        (r"\p{N}", NUMBER),
        (r"\s", SPACE),
        (r"[\r\n]", NEWLINE),
    ] {
        let hir = regex_syntax::parse(pattern).expect("parse a character class");
        let HirKind::Class(Class::Unicode(ranges)) = hir.kind() else {
            panic!("{pattern} is not a Unicode class");
        };
        for range in ranges.ranges() {
            classes[range.start() as usize..=range.end() as usize].fill(class);
        }
    }
    let mut blocks: Vec<&[u8]> = Vec::with_capacity(CLASS_BLOCK);
    let mut index = Vec::with_capacity(classes.len() / CLASS_BLOCK);
    for block in classes.chunks(CLASS_BLOCK) {
        let position = blocks
            .iter()
            .position(|known| *known == block)
            .unwrap_or_else(|| {
                blocks.push(block);
                blocks.len() - 1
            });
        index.push(u8::try_from(position).expect("at most 256 distinct class blocks"));
    }
    write(out, "character_class_index.bin", &index);
    write(out, "character_class_blocks.bin", &blocks.concat());
}

fn write(out: &Path, name: &str, bytes: &[u8]) {
    fs::write(out.join(name), bytes).unwrap_or_else(|error| panic!("write {name}: {error}"));
}
