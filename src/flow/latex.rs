//! Finds LaTeX formulas in plain text: `$…$` and `\(…\)` within a line, `$$…$$` and `\[…\]` on
//! lines of their own. Reading the LaTeX itself is WordCraft's work.

/// A stretch of plain text, cut at its formulas.
#[derive(Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Formula {
        /// The LaTeX between the signs.
        source: String,
        /// Meant to stand on a line of its own.
        display: bool,
        /// The whole of it as it was written, signs included.
        written: String,
    },
}

/// What opens a formula, what closes it, and whether it stands on its own line. Two dollar signs
/// come before one, which is their beginning.
const SIGNS: [(&str, &str, bool); 4] = [
    ("$$", "$$", true),
    ("\\[", "\\]", true),
    ("\\(", "\\)", false),
    ("$", "$", false),
];

/// Cuts `text` at its formulas.
pub fn split(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        // A dollar sign written as such (`\$`).
        if rest.starts_with("\\$") {
            plain.push_str("\\$");
            rest = &rest[2..];
            continue;
        }
        if let Some((written, source, display)) = starting_formula(rest) {
            if !plain.is_empty() {
                out.push(Piece::Text(std::mem::take(&mut plain)));
            }
            out.push(Piece::Formula {
                source: source.to_owned(),
                display,
                written: written.to_owned(),
            });
            rest = &rest[written.len()..];
            continue;
        }
        // Two signs that open nothing yet are not two single ones.
        let taken = if rest.starts_with("$$") {
            2
        } else {
            first.len_utf8()
        };
        plain.push_str(&rest[..taken]);
        rest = &rest[taken..];
    }
    if !plain.is_empty() {
        out.push(Piece::Text(plain));
    }
    out
}

/// The formula `text` starts with: as written, its LaTeX, and whether it stands on its own line.
fn starting_formula(text: &str) -> Option<(&str, &str, bool)> {
    let (open, close, display) = SIGNS
        .into_iter()
        .find(|(open, ..)| text.starts_with(open))?;
    let inside = &text[open.len()..];
    let end = closing(inside, close)?;
    let source = &inside[..end];
    let after = &inside[end + close.len()..];
    // "$5" right after a closing sign means money, not a formula.
    if open == "$" && after.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if !is_formula(source, open, display) {
        return None;
    }
    let written = &text[..open.len() + end + close.len()];
    Some((written, source.trim(), display))
}

/// Where `close` stands in `text`, but not behind a backslash.
fn closing(text: &str, close: &str) -> Option<usize> {
    text.match_indices(close)
        .map(|(i, _)| i)
        .find(|&i| close.starts_with('\\') || !text[..i].ends_with('\\'))
}

/// The formula that `line` (the text up to the caret) ends with: where it starts, its LaTeX, and
/// whether it stands on its own line.
pub fn ending_formula(line: &str) -> Option<(usize, String, bool)> {
    let mut at = 0;
    for piece in split(line) {
        match piece {
            Piece::Text(text) => at += text.len(),
            Piece::Formula {
                source,
                display,
                written,
            } => {
                if at + written.len() == line.len() {
                    return Some((at, source, display));
                }
                at += written.len();
            }
        }
    }
    None
}

/// Whether the text between two signs is a formula. A single dollar sign is also money ("$5 and
/// $10"), so between those it has to look like mathematics.
fn is_formula(source: &str, open: &str, display: bool) -> bool {
    if source.trim().is_empty() || source.contains("\n\n") || (!display && source.contains('\n')) {
        return false;
    }
    if open != "$" {
        return true;
    }
    let one_letter = source.chars().count() == 1 && source.chars().all(char::is_alphabetic);
    !source.starts_with(char::is_whitespace)
        && !source.ends_with(char::is_whitespace)
        && (one_letter || source.contains(['\\', '^', '_', '=']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formulas(text: &str) -> Vec<(String, bool)> {
        split(text)
            .into_iter()
            .filter_map(|p| match p {
                Piece::Formula {
                    source, display, ..
                } => Some((source, display)),
                Piece::Text(_) => None,
            })
            .collect()
    }

    #[test]
    fn all_four_ways_of_writing_a_formula_are_found() {
        assert_eq!(
            formulas("a $x^2$ b \\(y_1\\) c\n\\[\n\\frac{a}{b}\n\\]\n$$z=1$$"),
            [
                ("x^2".to_owned(), false),
                ("y_1".to_owned(), false),
                ("\\frac{a}{b}".to_owned(), true),
                ("z=1".to_owned(), true),
            ]
        );
    }

    #[test]
    fn money_and_loose_dollar_signs_stay_text() {
        for text in [
            "It costs $5 and $10.",
            "from $5-$10",
            "US$ = dollar, A$ = dollar",
            "\\$x^2\\$",
            "$x^2",
            "$$",
            "$ x^2 $",
        ] {
            assert_eq!(formulas(text), [], "{text}");
            let pieces = split(text);
            assert_eq!(pieces, [Piece::Text(text.to_owned())], "{text}");
        }
    }

    #[test]
    fn only_a_formula_right_before_the_caret_counts() {
        assert_eq!(
            ending_formula("Işık $E=mc^2$"),
            Some(("Işık ".len(), "E=mc^2".to_owned(), false))
        );
        assert_eq!(ending_formula("$E=mc^2$ ve"), None);
        // The first of two closing signs does not end it yet.
        assert_eq!(ending_formula("$$x^2$"), None);
        assert_eq!(ending_formula("$$x^2$$"), Some((0, "x^2".to_owned(), true)));
    }
}
