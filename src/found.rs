//! Where a query's words stand in a text: the ranges to emphasize, and the piece of the text
//! around them. A word counts as found the way the query finds it: as written, by its stem, as
//! a beginning while it is still typed, and with one letter changed.

use std::ops::Range;

use crate::index::{Engine, FOLD, STEM};

/// A word of the query, as the index holds words.
pub struct Needle {
    pub text: String,
    pub stem: Option<String>,
    /// Still being typed: it also matches as a beginning.
    pub prefix: bool,
    /// Also with one letter changed, for a word long enough.
    pub fuzzy: bool,
}

/// One letter changed, left out, added, or two neighbors swapped.
fn close(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    match long.len() - short.len() {
        0 => {
            let differ: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
            match differ.as_slice() {
                [_] => true,
                [i, j] => *j == i + 1 && a[*i] == b[*j] && a[*j] == b[*i],
                _ => false,
            }
        }
        1 => {
            let mut skipped = false;
            let (mut i, mut j) = (0, 0);
            while i < short.len() && j < long.len() {
                if short[i] == long[j] {
                    i += 1;
                    j += 1;
                } else if skipped {
                    return false;
                } else {
                    skipped = true;
                    j += 1;
                }
            }
            true
        }
        _ => false,
    }
}

fn words(engine: &Engine, tokenizer: &str, text: &str) -> Vec<(String, usize, usize)> {
    let mut analyzer = engine.index.tokenizers().get(tokenizer).expect("registered at open");
    let mut stream = analyzer.token_stream(text);
    let mut out = vec![];
    while let Some(token) = stream.next() {
        out.push((token.text.clone(), token.offset_from, token.offset_to));
    }
    out
}

/// The query's words as needles: `text` as the clause holds it.
pub fn needles(engine: &Engine, text: &str, prefix_last: bool, fuzzy: bool) -> Vec<Needle> {
    let plain = words(engine, FOLD, text);
    let stems = words(engine, STEM, text);
    let aligned = stems.len() == plain.len();
    let last = plain.len().saturating_sub(1);
    plain
        .iter()
        .enumerate()
        .map(|(i, (word, _, _))| Needle {
            text: word.clone(),
            stem: if aligned { Some(stems[i].0.clone()) } else { None },
            prefix: prefix_last && i == last,
            fuzzy,
        })
        .collect()
}

/// The ranges of a text, in bytes, where a needle is found.
pub fn ranges(engine: &Engine, text: &str, needles: &[Needle]) -> Vec<Range<usize>> {
    if needles.is_empty() || text.is_empty() {
        return vec![];
    }
    let plain = words(engine, FOLD, text);
    let stems = words(engine, STEM, text);
    let aligned = stems.len() == plain.len();
    let mut out = vec![];
    for (i, (word, from, to)) in plain.iter().enumerate() {
        let stem = if aligned { Some(&stems[i].0) } else { None };
        let hit = needles.iter().any(|n| {
            let letters = n.text.chars().count();
            n.text == *word
                || (n.prefix && letters >= 2 && word.starts_with(&n.text))
                || (n.stem.is_some() && n.stem.as_ref() == stem)
                || (n.fuzzy && letters >= 5 && close(&n.text, word))
        });
        if hit {
            out.push(*from..*to);
        }
    }
    out
}

fn floor(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The piece of a text around what was found, at most about `max` bytes: where the most of it
/// stands together. Without anything found, or with `start`, the text's beginning, as a list
/// of mails shows a mail. The ranges come back as ranges of the piece.
pub fn piece(text: &str, found: &[Range<usize>], max: usize, start: bool) -> (String, Vec<Range<usize>>) {
    const DOTS: &str = "…";
    if found.is_empty() || start {
        let end = floor(text, max);
        let cut = end < text.len();
        let marks = found.iter().filter(|r| r.end <= end).cloned().collect();
        return (format!("{}{}", &text[..end], if cut { DOTS } else { "" }), marks);
    }
    // The first range of the window that holds the most ranges.
    let reach = max.saturating_sub(max / 4);
    let (mut best, mut count, mut j) = (0, 0, 0);
    for i in 0..found.len() {
        while j < found.len() && found[j].start < found[i].start + reach {
            j += 1;
        }
        if j - i > count {
            count = j - i;
            best = i;
        }
    }
    let mut start = floor(text, found[best].start.saturating_sub(max / 4));
    if start > 0 {
        // Not in the middle of a word, where a space is near.
        if let Some(space) = text[start..found[best].start].find(char::is_whitespace) {
            start += space + 1;
            start = floor(text, start);
        }
    }
    let mut end = floor(text, start + max);
    if end < text.len() {
        if let Some(space) = text[start..end].rfind(char::is_whitespace) {
            if start + space > found[best].end {
                end = start + space;
            }
        }
    }
    let lead = if start > 0 { DOTS } else { "" };
    let tail = if end < text.len() { DOTS } else { "" };
    let shown = format!("{lead}{}{tail}", &text[start..end]);
    let marks = found
        .iter()
        .filter(|r| r.start >= start && r.end <= end)
        .map(|r| (r.start - start + lead.len())..(r.end - start + lead.len()))
        .collect();
    (shown, marks)
}
