//! The warning about letters that were drawn in another font than the paragraph's: which
//! substitutes call for a warning, and the plain-English text that names them.

use pdfcraft_engine::FontSubstitute;

/// The substitutes that look different from the text around them (the others need no warning).
pub fn warnings(substitutes: impl IntoIterator<Item = FontSubstitute>) -> Vec<FontSubstitute> {
    substitutes
        .into_iter()
        .filter(|s| s.kind.differs())
        .collect()
}

/// A font's name as a person reads it: `LiberationSerif` becomes "Liberation Serif",
/// `TimesNewRomanPSMT` becomes "Times New Roman", `Arial-BoldMT` becomes "Arial Bold".
/// Names that are already spaced are kept. A subset tag (`ABCDEF+`) is dropped, and so is a
/// "Regular" after another style ("Helvetica-Medium-Bold-Regular" is "Helvetica Medium Bold").
pub fn readable_name(name: &str) -> String {
    let mut name = name.trim();
    if let Some((tag, rest)) = name.split_once('+')
        && tag.len() == 6
        && tag.chars().all(|c| c.is_ascii_uppercase())
    {
        name = rest;
    }
    for suffix in ["PSMT", "MT"] {
        if let Some(rest) = name.strip_suffix(suffix)
            && rest.chars().last().is_some_and(|c| c.is_lowercase())
        {
            name = rest;
            break;
        }
    }
    let mut out = String::new();
    let mut previous: Option<char> = None;
    for c in name.chars() {
        let c = if matches!(c, '-' | '_' | ',') { ' ' } else { c };
        if let Some(p) = previous
            && c.is_uppercase()
            && (p.is_lowercase() || p.is_ascii_digit())
        {
            out.push(' ');
        }
        out.push(c);
        previous = Some(c);
    }
    let mut words: Vec<&str> = out.split_whitespace().collect();
    const STYLES: [&str; 9] = [
        "Bold", "Italic", "Oblique", "Medium", "Light", "Black", "Heavy", "Semibold", "Thin",
    ];
    if words.len() > 2
        && words
            .last()
            .is_some_and(|w| w.eq_ignore_ascii_case("Regular"))
        && words[..words.len() - 1]
            .iter()
            .any(|w| STYLES.iter().any(|s| w.eq_ignore_ascii_case(s)))
    {
        words.pop();
    }
    words.join(" ")
}

/// The text of the warning: one short line for each font that was asked for and could not be
/// used, naming the font that stood in for it, or `None` when no substitute calls for a
/// warning. The letters are not listed: a jumble of every letter written in the stand-in
/// ("“(.)Japony’ı186deBtskr…” were written in …") told the reader nothing.
pub fn message(substitutes: &[FontSubstitute]) -> Option<String> {
    let mut lines: Vec<(String, String)> = Vec::new();
    for s in substitutes.iter().filter(|s| s.kind.differs()) {
        let pair = (readable_name(&s.requested), readable_name(&s.used));
        if !lines.contains(&pair) {
            lines.push(pair);
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(
        lines
            .iter()
            .map(|(requested, used)| {
                // A font of drawn signs often has no name in the file, and its name can't be
                // said to be missing from the computer.
                if requested.is_empty() {
                    format!("This text's font lacks some letters. They are written in {used}.")
                } else {
                    format!(
                        "{requested} is not on this computer. Some letters are written in {used}."
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_engine::SubstituteKind;

    fn sub(requested: &str, used: &str, kind: SubstituteKind, chars: &str) -> FontSubstitute {
        FontSubstitute {
            requested: requested.into(),
            used: used.into(),
            kind,
            chars: chars.into(),
        }
    }

    #[test]
    fn only_a_look_different_substitute_warns() {
        let list = vec![
            sub("A", "A", SubstituteKind::SameFontInstalled, "w"),
            sub("B", "C", SubstituteKind::OtherInstalledFont, "x"),
            sub("D", "Inter", SubstituteKind::BuiltIn, "y"),
        ];
        let kept = warnings(list);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|s| s.kind.differs()));
    }

    #[test]
    fn the_same_font_installed_gives_no_message() {
        let list = [sub(
            "TimesNewRomanPSMT",
            "TimesNewRomanPSMT",
            SubstituteKind::SameFontInstalled,
            "ğ",
        )];
        assert_eq!(message(&list), None);
        assert_eq!(message(&[]), None);
    }

    #[test]
    fn names_are_made_readable() {
        assert_eq!(readable_name("LiberationSerif"), "Liberation Serif");
        assert_eq!(readable_name("TimesNewRomanPSMT"), "Times New Roman");
        assert_eq!(readable_name("Arial-BoldMT"), "Arial Bold");
        assert_eq!(readable_name("Inter"), "Inter");
        assert_eq!(readable_name("Times-Roman"), "Times Roman");
        assert_eq!(readable_name("Liberation Serif"), "Liberation Serif");
    }

    #[test]
    fn the_message_names_both_fonts_and_no_letters() {
        let list = [sub(
            "CenturySchoolbook",
            "LiberationSerif",
            SubstituteKind::OtherInstalledFont,
            "şğİü",
        )];
        assert_eq!(
            message(&list).unwrap(),
            "Century Schoolbook is not on this computer. Some letters are written in Liberation Serif."
        );
    }

    #[test]
    fn a_font_without_a_name_is_not_named() {
        for nameless in ["", "ABCDEF+", " "] {
            let list = [sub(
                nameless,
                "LiberationSans",
                SubstituteKind::OtherInstalledFont,
                "a",
            )];
            assert_eq!(
                message(&list).unwrap(),
                "This text's font lacks some letters. They are written in Liberation Sans."
            );
        }
    }

    #[test]
    fn subset_tags_and_a_regular_after_a_style_are_dropped() {
        assert_eq!(
            readable_name("Helvetica-Medium-Bold-Regular"),
            "Helvetica Medium Bold"
        );
        assert_eq!(readable_name("ABCDEF+Futura-Bold"), "Futura Bold");
        assert_eq!(readable_name("Arial,Bold"), "Arial Bold");
        assert_eq!(readable_name("Roboto-Regular"), "Roboto Regular");
    }

    #[test]
    fn one_line_for_each_pair_of_fonts() {
        let list = [
            sub("A", "X", SubstituteKind::BuiltIn, "ab"),
            sub("B", "Y", SubstituteKind::OtherInstalledFont, "c"),
            sub("A", "X", SubstituteKind::BuiltIn, "bd"),
            sub("A", "A", SubstituteKind::SameFontInstalled, "z"),
        ];
        let text = message(&list).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "A is not on this computer. Some letters are written in X."
        );
        assert_eq!(
            lines[1],
            "B is not on this computer. Some letters are written in Y."
        );
    }
}
