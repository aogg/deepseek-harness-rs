//! Text normalization shared by indexing, queries, verification, and excerpts —
//! Rust port of official `session-search-sqlite/src/text.ts`.
//!
//! Stored text is NFC with whitespace runs collapsed; matching compares the
//! folded form, which maps each code point independently so a substring of a
//! text always folds to a substring of the folded text.

use unicode_normalization::UnicodeNormalization;

/// Normalize extracted text for storage: canonical composition (NFC), NUL
/// removal, and one space for every whitespace run.
pub fn clean_text(text: &str) -> String {
    let nfc: String = text.nfc().collect();
    let replaced = nfc.replace('\0', " ");
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Apply NFKC to one code point, then Unicode default full case folding to the
/// result. The Rust port keeps the common full-fold mappings the official
/// `unicode-case-folding` table covers; the remaining code points fold through
/// NFKC + lowercase, which equals the full fold for all ASCII and most BMP text.
pub fn fold_code_point(code_point: char) -> String {
    let nfkc: String = code_point.to_string().nfkc().collect();
    let mut out = String::with_capacity(nfkc.len());
    for folded in nfkc.chars() {
        let lower: Vec<char> = folded.to_lowercase().collect();
        for ch in lower {
            match ch {
                // Latin small letter sharp s: full case fold maps it to "ss".
                'ß' => out.push_str("ss"),
                // Greek final sigma folds to sigma (context-independent full fold).
                'ς' => out.push('σ'),
                // Latin small letter long s folds to "s".
                'ſ' => out.push('s'),
                // Greek capital sigma lowercases to final sigma contextually;
                // the per-code-point fold maps it to sigma.
                'σ' | 'Σ' => out.push('σ'),
                other => out.push(other),
            }
        }
    }
    out
}

/// Fold text for matching, equal to [`fold_code_point`] applied to each code
/// point. ASCII text takes the fast lowercase path.
pub fn fold_text(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        out.push_str(&fold_code_point(ch));
    }
    out
}

/// Folded text with the stored-text byte offset each folded char came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedText {
    /// Folded text, equal to [`fold_text`] of the source.
    pub folded: String,
    /// `starts[i]` is the source byte offset of the code point that produced
    /// folded char `i`; `starts[folded.chars().count()]` is the source length.
    pub starts: Vec<usize>,
    /// `ends[i]` is the source byte offset just after that code point.
    pub ends: Vec<usize>,
}

/// Fold text and record where each folded char came from, so folded match
/// intervals map back to intervals of the stored text.
pub fn fold_with_offsets(text: &str) -> FoldedText {
    let mut folded = String::new();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for (offset, code_point) in text.char_indices() {
        let end = offset + code_point.len_utf8();
        let piece = fold_code_point(code_point);
        for _ in piece.chars() {
            starts.push(offset);
            ends.push(end);
        }
        folded.push_str(&piece);
    }
    starts.push(text.len());
    ends.push(text.len());
    FoldedText {
        folded,
        starts,
        ends,
    }
}

/// Count the Unicode code points of a string.
pub fn code_point_length(text: &str) -> usize {
    text.chars().count()
}

/// Whether a folded term is CJK text only (Han, Hiragana, Katakana, or Hangul).
pub fn is_cjk(folded: &str) -> bool {
    !folded.is_empty() && folded.chars().all(is_cjk_char)
}

/// Whether a char belongs to the scripts written without spaces between words.
pub fn is_cjk_char(ch: char) -> bool {
    matches!(ch as u32,
        0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7AF // Hangul Syllables
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x2A6DF // CJK Extension B
        | 0x2A700..=0x2EBEF // CJK Extensions C-F
        | 0x2F800..=0x2FA1F // CJK Compatibility Ideographs Supplement
        | 0x1100..=0x11FF // Hangul Jamo
        | 0x3130..=0x318F // Hangul Compatibility Jamo
    )
}

/// Space-separated CJK grams of folded text: each pair of adjacent characters
/// in a CJK run, and the run's last character alone, so every one- and
/// two-character CJK substring is a token or a token prefix.
pub fn cjk_grams(folded: &str) -> String {
    let mut grams = Vec::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |run: &mut Vec<char>, grams: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        for pair in run.windows(2) {
            grams.push(format!("{}{}", pair[0], pair[1]));
        }
        if let Some(last) = run.last() {
            grams.push(last.to_string());
        }
        run.clear();
    };
    for ch in folded.chars() {
        if is_cjk_char(ch) {
            run.push(ch);
        } else {
            flush(&mut run, &mut grams);
        }
    }
    flush(&mut run, &mut grams);
    grams.join(" ")
}

/// Encode stored text for the index: long text becomes a Zstandard frame.
/// `compress_from_bytes == 0` stores plain text.
pub fn encode_stored_text(text: &str, compress_from_bytes: usize) -> StoredText {
    let bytes = text.as_bytes();
    if compress_from_bytes == 0 || bytes.len() < compress_from_bytes {
        StoredText::Plain(text.to_string())
    } else {
        match zstd::stream::encode_all(bytes, 3) {
            Ok(compressed) => StoredText::Zstd(compressed),
            Err(_) => StoredText::Plain(text.to_string()),
        }
    }
}

/// Stored representation of one text column value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredText {
    Plain(String),
    Zstd(Vec<u8>),
}

/// Decode text written by [`encode_stored_text`].
pub fn decode_stored_text(value: &StoredText) -> String {
    match value {
        StoredText::Plain(text) => text.clone(),
        StoredText::Zstd(bytes) => zstd::stream::decode_all(bytes.as_slice())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_composes_nfc_drops_nul_and_collapses_whitespace() {
        assert_eq!(clean_text("  a\0b \n\t c  "), "a b c");
        // e + combining acute accents compose into a single NFC code point.
        assert_eq!(clean_text("Cafe\u{0301}"), "Caf\u{00e9}");
        assert_eq!(clean_text("\0 \0"), "");
    }

    #[test]
    fn folding_matches_official_examples() {
        // Full caseless match: German sharp s unfolds to "ss".
        assert_eq!(fold_text("STRASSE"), fold_text("Stra\u{00df}e"));
        assert_eq!(fold_text("Stra\u{00df}e"), "strasse");
        // NFKC maps fullwidth forms onto ASCII before folding.
        assert_eq!(fold_text("\u{ff21}\u{ff30}\u{ff29}"), "api");
        assert_eq!(fold_text("api"), "api");
        // Accents are preserved (remove_diacritics 0 semantics).
        assert_eq!(fold_text("Caf\u{00e9}"), "caf\u{00e9}");
        // CJK text is unchanged by folding.
        assert_eq!(
            fold_text("\u{4f1a}\u{8bdd}\u{641c}\u{7d22}"),
            "\u{4f1a}\u{8bdd}\u{641c}\u{7d22}"
        );
        // Greek final sigma folds to sigma.
        assert_eq!(
            fold_text("\u{03a3}\u{03bf}\u{03c6}\u{03cc}\u{03c2}"),
            "\u{03c3}\u{03bf}\u{03c6}\u{03cc}\u{03c3}"
        );
    }

    #[test]
    fn folded_substrings_map_back_to_original_offsets() {
        let source = "A Stra\u{00df}e end";
        let folded = fold_with_offsets(source);
        assert_eq!(folded.folded, fold_text(source));
        assert_eq!(folded.folded, "a strasse end");
        assert_eq!(folded.starts.len(), folded.folded.chars().count() + 1);
        assert_eq!(folded.ends.len(), folded.starts.len());
        let byte = source.find("Stra").unwrap();
        // "s" and "t" of the folded text point at distinct source chars,
        // while the "ss" produced by one sharp s share its source span.
        let strasse_start = folded.folded.find("strasse").unwrap();
        let s_index = folded.folded[..strasse_start].chars().count();
        assert_eq!(folded.starts[s_index], byte);
        let sharp = source.find('\u{00df}').unwrap();
        let sharp_index = s_index + "stra".len();
        assert_eq!(folded.starts[sharp_index], sharp);
        assert_eq!(folded.ends[sharp_index + 1], sharp + '\u{00df}'.len_utf8());
        assert_eq!(*folded.starts.last().unwrap(), source.len());
        assert_eq!(*folded.ends.last().unwrap(), source.len());
    }

    #[test]
    fn cjk_grams_emit_bigrams_and_run_tail_across_mixed_text() {
        assert_eq!(cjk_grams("abc"), "");
        assert!(is_cjk("\u{4f1a}\u{8bdd}\u{641c}\u{7d22}"));
        assert!(!is_cjk("api"));
        assert!(!is_cjk(""));
        assert_eq!(cjk_grams("abc"), "");
        assert_eq!(cjk_grams("会话搜索"), "会话 话搜 搜索 索");
        // Runs split across non-CJK text; each run gets its trailing character.
        assert_eq!(cjk_grams("搜索api笔记"), "搜索 索 笔记 记");
        assert_eq!("\u{3042}\u{3044}\u{3093}".chars().count(), 3);
        assert_eq!(cjk_grams("あいん"), "あい いん ん");
    }

    #[test]
    fn stored_text_round_trips_plain_and_zstd() {
        let short = "small text";
        let plain = encode_stored_text(short, 1024);
        assert_eq!(plain, StoredText::Plain(short.to_string()));
        assert_eq!(decode_stored_text(&plain), short);
        let long = "会话搜索 ".repeat(200);
        let compressed = encode_stored_text(&long, 64);
        assert!(matches!(compressed, StoredText::Zstd(_)));
        assert!(compressed != StoredText::Plain(long.clone()));
        assert_eq!(decode_stored_text(&compressed), long);
        let forced_plain = encode_stored_text(&long, 0);
        assert_eq!(forced_plain, StoredText::Plain(long));
    }
}
