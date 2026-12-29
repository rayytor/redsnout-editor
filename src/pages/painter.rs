//! "Copy formatting" (Google Docs' paint roller): the look of some text is picked up and given
//! to other text. With the button the next selection made gets it; with the keys
//! (Ctrl+Alt+C, Ctrl+Alt+V) it is applied when asked.

use pdfcraft_engine::FontFamily;

use super::PageView;
use crate::editing::{Format, FormatChange, Paint, font_family, readable_font};

/// What was picked up: the look, and the font (`/BaseFont`) of the letter it came from, empty
/// when not known.
#[derive(Clone, Debug)]
pub(super) struct Copied {
    look: Format,
    face: String,
}

/// The font to change the target to, so that it matches the source's.
#[derive(Debug, PartialEq)]
enum FontChoice {
    /// Both are in the same typeface already: bold and italic pick the face.
    Keep,
    Family(FontFamily),
    Resource(String),
    /// The source's font cannot be used there.
    Missing,
}

/// A font's name without the tag of a subset ("ABCDEF+").
fn untagged(face: &str) -> &str {
    match face.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => face,
    }
}

/// Which font to set on text in `target` (`None`: several fonts, or not known) so that it looks
/// like text in `source`. `fonts` are the target page's, as `(resource, face)`.
fn choose_font(source: &str, target: Option<&str>, fonts: &[(String, String)]) -> FontChoice {
    if source.is_empty() || target.is_some_and(|t| font_family(t) == font_family(source)) {
        return FontChoice::Keep;
    }
    if let Some((resource, _)) = fonts
        .iter()
        .find(|(_, face)| untagged(face) == untagged(source))
    {
        return FontChoice::Resource(resource.clone());
    }
    let family = font_family(source);
    [
        FontFamily::Helvetica,
        FontFamily::Times,
        FontFamily::Courier,
    ]
    .into_iter()
    .find(|f| {
        let name = f.label().replace(' ', "");
        family == name || family.strip_suffix("Roman") == Some(name.as_str())
    })
    .map_or(FontChoice::Missing, FontChoice::Family)
}

impl PageView {
    /// Whether the paint roller is waiting for a selection.
    pub fn painting(&self) -> bool {
        self.painting.get()
    }

    /// The paint roller button: picks up the look of the text selected or at the cursor, or,
    /// pressed again, puts the roller down.
    pub fn toggle_painting(&self) {
        let on = !self.painting.get() && self.copy_formatting();
        self.painting.set(on);
        self.changed();
    }

    /// Puts the roller down. Gives whether it was up.
    pub fn stop_painting(&self) -> bool {
        let was = self.painting.replace(false);
        if was {
            self.changed();
        }
        was
    }

    /// Picks up the look of the first selected letter, or of the text at the cursor. Gives
    /// whether there was such text.
    pub fn copy_formatting(&self) -> bool {
        self.flush_draft();
        let in_paragraph = self.edit.borrow().as_ref().map(|e| {
            let look = e
                .draft
                .selection()
                .and_then(|range| e.draft.formats_in(range).into_iter().next())
                .unwrap_or_else(|| e.draft.caret_format());
            (e.page, look)
        });
        let (page, look, face) = if let Some((page, look)) = in_paragraph {
            (page, look, self.face_at_caret())
        } else {
            let first = self.span.borrow().as_ref().and_then(|span| {
                let (text, formats) = span.rich_text();
                let at = text.chars().position(|c| !c.is_whitespace())?;
                Some((span.edge(false), formats.get(at)?.clone()))
            });
            let Some((place, look)) = first else {
                return false;
            };
            let face = self.face_at(place.page, place.block, place.at, true, None);
            (place.page, look, face)
        };
        // A font chosen in this visit is not in the page's text yet: its name is the choice's.
        let face = match &look.resource {
            Some(resource) => self
                .fonts_of(page)
                .into_iter()
                .find(|(r, _)| r == resource)
                .map(|(_, face)| face),
            None => face,
        };
        self.copied.replace(Some(Copied {
            look,
            face: face.unwrap_or_default(),
        }));
        true
    }

    /// Whether any text is selected.
    fn has_selection(&self) -> bool {
        match self.edit.borrow().as_ref() {
            Some(e) => e.draft.selection().is_some(),
            None => self.span.borrow().as_ref().is_some_and(|s| !s.is_empty()),
        }
    }

    /// A selection was just made with the pointer: with the roller up, it gets the look.
    pub(super) fn paint_if_selected(&self) {
        if self.painting.get() && self.has_selection() {
            self.painting.set(false);
            self.paste_formatting();
            self.changed();
        }
    }

    /// Gives the selected text the look picked up last: one undo step.
    pub fn paste_formatting(&self) {
        let Some(copied) = self.copied.borrow().clone() else {
            self.report("Copy formatting from some text first");
            return;
        };
        self.flush_draft();
        if !self.has_selection() {
            self.report("Select the text to format");
            return;
        }
        // Where the selection is: its page, whether it is on one page only, and the font of
        // its first letter (`None` when its paragraphs differ).
        let in_paragraph = self.edit.borrow().as_ref().map(|e| e.page);
        let (page, one_page, target) = if let Some(page) = in_paragraph {
            (page, true, self.face_at_caret())
        } else {
            let ends = self.span.borrow().as_ref().map(|s| {
                (
                    s.edge(false),
                    s.edge(true).page,
                    s.family().map(str::to_owned),
                )
            });
            let Some((start, last, family)) = ends else {
                return;
            };
            (start.page, start.page == last, family)
        };
        let choice = if copied.look.family.is_some() {
            FontChoice::Keep
        } else {
            choose_font(&copied.face, target.as_deref(), &self.fonts_of(page))
        };
        let (family, resource, missing) = match choice {
            FontChoice::Keep => (copied.look.family, None, false),
            FontChoice::Family(family) => (Some(family), None, false),
            // A page's font cannot be named for text on another page.
            FontChoice::Resource(resource) if one_page => (None, Some(resource), false),
            FontChoice::Resource(_) | FontChoice::Missing => (None, None, true),
        };
        let look = &copied.look;
        self.format(FormatChange::Paint(Box::new(Paint {
            bold: look.bold,
            italic: look.italic,
            underline: look.underline,
            strikethrough: look.strikethrough,
            color: look.color,
            size: look.size,
            family,
            resource,
        })));
        if missing {
            let name = readable_font(&font_family(&copied.face));
            self.notify(&format!(
                "The font {name} is not on this page, so the text keeps its own font"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_font_is_changed_only_to_another_typeface() {
        let fonts = vec![
            ("F1".to_owned(), "ABCDEF+OpenSans-Bold".to_owned()),
            ("F2".to_owned(), "Garamond".to_owned()),
        ];
        let choose = |s, t| choose_font(s, t, &fonts);
        assert_eq!(
            choose("Garamond-Italic", Some("Garamond")),
            FontChoice::Keep
        );
        assert_eq!(choose("", Some("Garamond")), FontChoice::Keep);
        assert_eq!(
            choose("OpenSans-Bold", Some("Garamond")),
            FontChoice::Resource("F1".into())
        );
        assert_eq!(
            choose("Helvetica-Bold", None),
            FontChoice::Family(FontFamily::Helvetica)
        );
        assert_eq!(
            choose("Times-Roman", Some("Garamond")),
            FontChoice::Family(FontFamily::Times)
        );
        assert_eq!(choose("Futura", Some("Garamond")), FontChoice::Missing);
    }
}
