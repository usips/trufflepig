//! Byte-preserving token recovery; comments and strings never become declarations.

#[derive(Clone, Debug)]
pub(super) struct DmToken {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub quoted: bool,
}

impl DmToken {
    pub fn identifier(&self) -> bool {
        !self.quoted
            && self
                .text
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
    }
}

pub(super) struct DmLine {
    pub indent: usize,
    pub end: usize,
    pub tokens: Vec<DmToken>,
}

struct LexState {
    comment_depth: usize,
    multiline_quote: bool,
    continued_quote: Option<u8>,
    complete: bool,
}

pub(super) fn tokenize(source: &[u8]) -> (Vec<DmLine>, bool) {
    let mut lines = Vec::with_capacity(source.iter().filter(|&&b| b == b'\n').count() + 1);
    let mut offset = usize::from(source.starts_with(&[0xef, 0xbb, 0xbf])) * 3;
    let mut state = LexState {
        comment_depth: 0,
        multiline_quote: false,
        continued_quote: None,
        complete: true,
    };
    let mut token_count = 0usize;
    while offset < source.len() {
        let line_end = source[offset..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(source.len(), |n| offset + n + 1);
        let line = tokenize_line(source, offset, line_end, &mut state);
        token_count += line.tokens.len();
        if token_count > 250_000 {
            state.complete = false;
            break;
        }
        lines.push(line);
        offset = line_end;
    }
    state.complete &=
        state.comment_depth == 0 && !state.multiline_quote && state.continued_quote.is_none();
    (lines, state.complete)
}

fn tokenize_line(source: &[u8], offset: usize, line_end: usize, state: &mut LexState) -> DmLine {
    let mut index = offset;
    let mut indent = 0;
    while index < line_end && matches!(source[index], b' ' | b'\t') {
        indent += if source[index] == b'\t' { 4 } else { 1 };
        index += 1;
    }
    let mut tokens = Vec::with_capacity((line_end - index).min(128) / 4);
    // Oversized lines still update comment/string state but publish no facts.
    let bounded = line_end - offset <= 16 * 1024;
    state.complete &= bounded;
    while index < line_end {
        if let Some(next_index) = advance_lex_mode(source, index, line_end, state) {
            index = next_index;
            continue;
        }
        let byte = source[index];
        let next = source.get(index + 1).copied();
        if byte.is_ascii_whitespace() {
            index += 1;
        } else if byte == b'/' && next == Some(b'/') {
            break;
        } else if byte == b'/' && next == Some(b'*') {
            state.comment_depth = 1;
            index += 2;
        } else if byte == b'{' && next == Some(b'"') {
            state.multiline_quote = true;
            index += 2;
        } else {
            let (token, end) = scan_token(source, index, line_end, state);
            if bounded {
                tokens.push(token);
            }
            index = end;
        }
    }
    DmLine {
        indent,
        end: line_end,
        tokens,
    }
}

fn advance_lex_mode(
    source: &[u8],
    index: usize,
    line_end: usize,
    state: &mut LexState,
) -> Option<usize> {
    let byte = source[index];
    let next = source.get(index + 1).copied();
    if let Some(quote) = state.continued_quote {
        return Some(if byte == b'\\' {
            (index + 2).min(line_end)
        } else {
            if byte == quote {
                state.continued_quote = None;
            }
            index + 1
        });
    }
    if state.comment_depth > 0 {
        return Some(if byte == b'/' && next == Some(b'*') {
            state.comment_depth += 1;
            index + 2
        } else if byte == b'*' && next == Some(b'/') {
            state.comment_depth -= 1;
            index + 2
        } else {
            index + 1
        });
    }
    if state.multiline_quote {
        return Some(if byte == b'\\' {
            (index + 2).min(line_end)
        } else if byte == b'"' && next == Some(b'}') {
            state.multiline_quote = false;
            index + 2
        } else {
            index + 1
        });
    }
    None
}

fn scan_token(
    source: &[u8],
    start: usize,
    line_end: usize,
    state: &mut LexState,
) -> (DmToken, usize) {
    let byte = source[start];
    let quoted = matches!(byte, b'"' | b'\'');
    let mut index = start + 1;
    if quoted {
        while index < line_end && source[index] != byte && source[index] != b'\n' {
            index += if source[index] == b'\\' && index + 1 < line_end {
                2
            } else {
                1
            };
        }
        if source.get(index) == Some(&byte) {
            index += 1;
        } else {
            state.complete = false;
            state.continued_quote = Some(byte);
        }
    } else if byte.is_ascii_alphanumeric() || byte == b'_' {
        while index < line_end && (source[index].is_ascii_alphanumeric() || source[index] == b'_') {
            index += 1;
        }
    }
    (
        DmToken {
            text: String::from_utf8_lossy(&source[start..index]).into_owned(),
            start,
            end: index,
            quoted,
        },
        index,
    )
}
