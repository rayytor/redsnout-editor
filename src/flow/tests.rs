use wordcraft_layout::hit::page_lines;

use super::*;

/// The text with a mark (`OBJ`) where a formula stands.
fn text(editor: &Editor) -> String {
    let doc = editor.doc();
    let paragraphs = doc.para_paths(StoryRef::Body);
    let lines = paragraphs
        .iter()
        .filter_map(|path| doc.para(StoryRef::Body, path));
    lines
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Types letter by letter, as the keyboard does.
fn type_all(editor: &mut Editor, text: &str) {
    for c in text.chars() {
        editor.type_text(&c.to_string()).unwrap();
    }
}

fn long_text() -> String {
    (1..=120)
        .map(|n| {
            format!(
                "{n}. Şu ağır çığlığı, İstanbul'un ıssız sokaklarında güçlükle duyduk; öğleden \
                 sonra yağmur dindi ve herkes işine döndü."
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn turkish_text_is_typed_and_undone_word_by_word() {
    let mut e = Editor::new();
    type_all(&mut e, "Işık çöğü İğde");
    assert_eq!(text(&e), "Işık çöğü İğde");
    e.undo();
    assert_eq!(text(&e), "Işık çöğü ");
    e.undo();
    assert_eq!(text(&e), "Işık ");
    e.redo();
    e.redo();
    assert_eq!(text(&e), "Işık çöğü İğde");
}

#[test]
fn a_long_paste_flows_over_pages_and_comes_back_whole() {
    let mut e = Editor::new();
    let long = long_text();
    e.paste(&long).unwrap();
    assert!(e.pages().pages.len() > 2, "{} pages", e.pages().pages.len());
    assert_eq!(text(&e), long);
    e.select_all();
    assert_eq!(e.copy().as_deref(), Some(long.as_str()));
    e.undo();
    assert_eq!(text(&e), "");
    assert_eq!(e.pages().pages.len(), 1);
}

#[test]
fn no_line_is_cut_off_or_drawn_over_another() {
    let mut e = Editor::new();
    e.paste(&long_text().replace("120. ", "$x^2$ ")).unwrap();
    let mut shown = 0;
    for page in &e.pages().pages {
        let mut below = page.body.y;
        for line in page_lines(page, StoryRef::Body) {
            assert!(line.top >= below - 0.1, "{} over {below}", line.top);
            assert!(line.bottom <= page.body.bottom() + 0.1);
            assert!(line.left >= page.body.x - 0.1);
            // A space at a row's end may hang over the margin; it shows nothing.
            assert!(line.right <= page.body.right() + 5.0, "{}", line.right);
            below = line.bottom;
            shown += line.para.lines[line.li].stop - line.para.lines[line.li].start;
        }
    }
    let written: usize = text(&e).split('\n').map(str::len).sum();
    assert_eq!(shown, written);
}

#[test]
fn enter_splits_and_backspace_joins() {
    let mut e = Editor::new();
    type_all(&mut e, "birinci ikinci");
    e.move_caret(Move::WordLeft, false);
    e.new_paragraph().unwrap();
    assert_eq!(text(&e), "birinci \nikinci");
    e.backspace(false).unwrap();
    assert_eq!(text(&e), "birinci ikinci");
    e.delete_forward(true).unwrap();
    assert_eq!(text(&e), "birinci ");
}

#[test]
fn shift_and_arrows_select_across_paragraphs() {
    let mut e = Editor::new();
    e.paste("ab\ncd").unwrap();
    e.move_caret(Move::Left, false);
    for _ in 0..3 {
        e.move_caret(Move::Left, true);
    }
    assert_eq!(e.copy().as_deref(), Some("b\nc"));
    e.delete_selection().unwrap();
    assert_eq!(text(&e), "ad");
}

#[test]
fn a_double_click_takes_the_word_without_its_space() {
    let mut e = Editor::new();
    e.paste("bir çığlık daha").unwrap();
    let pos = Pos::body(0, "bir çı".len());
    e.click(pos.clone(), 2, false);
    assert_eq!(e.copy().as_deref(), Some("çığlık"));
    e.click(pos, 3, false);
    assert_eq!(e.copy().as_deref(), Some("bir çığlık daha"));
}

#[test]
fn bold_goes_on_and_off_and_is_copied_along() {
    let mut e = Editor::new();
    e.paste("bir iki").unwrap();
    e.select_all();
    e.toggle_bold().unwrap();
    let bold = |e: &Editor, off| {
        e.doc()
            .para_at(&Pos::body(0, off))
            .unwrap()
            .props_of_char(off)
            .bold
    };
    assert_eq!(bold(&e, 1), Some(true));
    let copied = e.copy().unwrap();
    e.toggle_bold().unwrap();
    assert_eq!(bold(&e, 1), Some(false));
    e.move_caret(Move::DocEnd, false);
    e.paste(&copied).unwrap();
    assert_eq!(bold(&e, 8), Some(true));
}

#[test]
fn typed_latex_becomes_a_formula_and_backspace_opens_it() {
    let mut e = Editor::new();
    type_all(&mut e, "Alan $\\frac{a}{b}$");
    assert_eq!(text(&e).chars().filter(|c| *c == OBJ).count(), 1);
    e.select_all();
    assert_eq!(e.copy().as_deref(), Some("Alan $\\frac{a}{b}$"));
    e.move_caret(Move::DocEnd, false);
    e.backspace(false).unwrap();
    assert_eq!(text(&e), "Alan $\\frac{a}{b}");
    type_all(&mut e, "$");
    assert_eq!(text(&e).chars().filter(|c| *c == OBJ).count(), 1);
    // Undo gives back what was typed.
    e.undo();
    assert_eq!(text(&e), "Alan $\\frac{a}{b}$");
}

#[test]
fn a_formula_on_its_own_line_opens_and_closes_too() {
    let mut e = Editor::new();
    type_all(&mut e, "$$x^2$$");
    assert_eq!(text(&e), OBJ.to_string());
    e.backspace(false).unwrap();
    assert_eq!(text(&e), "$$x^2$");
    type_all(&mut e, "$");
    assert_eq!(text(&e), OBJ.to_string());
}

#[test]
fn pasted_latex_becomes_formulas() {
    let mut e = Editor::new();
    e.paste("Kök: $\\sqrt{x}$, fiyat $5.\n\\[\n\\sum_{i=1}^{n} i\n\\]\nson")
        .unwrap();
    let shown = text(&e);
    assert_eq!(shown, format!("Kök: {OBJ}, fiyat $5.\n{OBJ}\nson"));
}

/// What Chrome put on the clipboard for a dark Turkish page with headings, a table and lists.
const CHROME: &[u8] = include_bytes!("testdata/chrome.html");

/// The paragraph that starts with `start`, tables included.
fn paragraph<'a>(e: &'a Editor, start: &str) -> &'a Paragraph {
    let doc = e.doc();
    let paths = doc.para_paths(StoryRef::Body);
    let found = paths
        .iter()
        .filter_map(|path| doc.para(StoryRef::Body, path))
        .find(|p| p.text.starts_with(start));
    found.unwrap_or_else(|| panic!("no paragraph starts with {start}"))
}

/// Pastes a line of HTML into a new document.
fn pasted(html: &str) -> Editor {
    let mut e = Editor::new();
    assert!(e.paste_html(html.as_bytes()).unwrap());
    e
}

#[test]
fn a_browser_copy_keeps_its_structure() {
    let mut e = Editor::new();
    assert!(e.paste_html(CHROME).unwrap());
    let style = |start| paragraph(&e, start).props.style.clone();
    assert_eq!(
        style("1. Divan Edebiyatı Nazım").as_deref(),
        Some("Heading2")
    );
    let table = e.doc().body.iter().find_map(|b| b.as_table()).unwrap();
    assert_eq!(table.rows.len(), 5);
    assert!(table.rows.iter().all(|r| r.cells.len() == 4));
    let level = |start| paragraph(&e, start).props.numbering.as_ref().unwrap().level;
    assert_eq!(level("Münacat"), 0);
    assert_eq!(level("Şair kendini"), 1);
    assert_ne!(
        paragraph(&e, "Münacat").props.numbering,
        paragraph(&e, "Hoca Dehhani").props.numbering
    );
    let link = paragraph(&e, "Mesnevi").props_of_char(0).link.clone();
    assert_eq!(link.as_deref(), Some("https://example.org/mesnevi?a=1&b=ş"));
    let first = paragraph(&e, "Divan edebiyatı temel");
    let bold = first.text.find("nazım biçimleri").unwrap();
    assert_eq!(first.props_of_char(bold).bold, Some(true));
    assert_eq!(first.props_of_char(0).bold, None);
    let italic = first.text.find("edebi akımlar").unwrap();
    assert_eq!(first.props_of_char(italic).italic, Some(true));
    // One undo takes all of it back.
    e.undo();
    assert_eq!(text(&e), "");
}

#[test]
fn a_browser_copy_leaves_the_pages_colours_and_fonts() {
    let mut e = Editor::new();
    e.paste_html(CHROME).unwrap();
    let doc = e.doc();
    for path in doc.para_paths(StoryRef::Body) {
        let p = doc.para(StoryRef::Body, &path).unwrap();
        assert_eq!(p.props.shading, None);
        for (_, look) in p.run_ranges() {
            assert_eq!((look.color.as_ref(), look.shading), (None, None));
            assert_eq!((look.font.as_ref(), look.size), (None, None));
        }
    }
    let width = doc.last_section.text_width();
    let table = doc.body.iter().find_map(|b| b.as_table()).unwrap();
    assert!((table.grid.iter().sum::<f32>() - width).abs() < 1.0);
    // The column with the most text is the widest.
    assert!(table.grid[3] > 1.5 * table.grid[0], "{:?}", table.grid);
}

#[test]
fn a_table_is_copied_as_text_with_tabs() {
    let mut e = pasted(
        "<p>önce</p><table><tr><td>Birim</td><td>Biçim</td></tr><tr><td>Beyit</td><td>Gazel</td></tr></table><p>sonra</p>",
    );
    e.select_all();
    assert_eq!(
        e.copy().as_deref(),
        Some("önce\nBirim\tBiçim\nBeyit\tGazel\nsonra")
    );
}

#[test]
fn text_typed_behind_a_link_is_not_part_of_it() {
    let mut e = pasted("<a href='https://example.org'>bağ</a>");
    type_all(&mut e, "dan");
    let p = paragraph(&e, "bağdan");
    assert!(p.props_of_char(0).link.is_some());
    assert_eq!(p.props_of_char("bağ".len()).link, None);
}

#[test]
fn latex_in_formatted_text_becomes_formulas_too() {
    let e = pasted("<p><b>Alan</b> $x^2$ ve $y_1$, fiyat $5.</p>");
    assert_eq!(text(&e), format!("Alan {OBJ} ve {OBJ}, fiyat $5."));
    let e = pasted("<p>x</p><p>\\[x^2\\]</p>");
    let formula = paragraph(&e, "\u{fffc}").object_at(0).unwrap();
    assert!(matches!(
        formula,
        InlineObject::Equation { display: true, .. }
    ));
}

#[test]
fn enter_ends_a_list_and_leaves_a_heading() {
    let mut e = pasted("<h1>Başlık</h1>");
    assert!(paragraph(&e, "Başlık").props.style.is_some());
    e.new_paragraph().unwrap();
    type_all(&mut e, "metin");
    assert_eq!(paragraph(&e, "metin").props, ParaProps::default());

    let mut e = pasted("<ul><li>bir</li><li>iki</li></ul>");
    e.new_paragraph().unwrap();
    type_all(&mut e, "üç");
    assert!(paragraph(&e, "üç").props.numbering.is_some());
    e.new_paragraph().unwrap();
    e.new_paragraph().unwrap();
    type_all(&mut e, "son");
    assert_eq!(text(&e), "bir\niki\nüç\nson");
    assert_eq!(paragraph(&e, "son").props.numbering, None);
}

#[test]
fn html_without_text_is_not_pasted() {
    let mut e = Editor::new();
    assert!(!e.paste_html(b"<div><br></div>").unwrap());
    assert!(!e.paste_html(b"").unwrap());
    assert!(e.undo.is_empty());
}

/// Pages that show formulas with KaTeX (ChatGPT and others) copy each of them twice: as MathML
/// with its LaTeX, and as the letters seen on the page.
#[test]
fn a_formula_copied_by_chrome_comes_in_once() {
    // Chrome leaves the LaTeX out.
    let mut e = pasted(
        "<p>Alan <span class=\"katex\"><span class=\"katex-mathml\" style=\"position: absolute\"><math xmlns=\"http://www.w3.org/1998/Math/MathML\"><semantics><mrow><mi>A</mi><mo>=</mo><mi>π</mi><msup><mi>r</mi><mn>2</mn></msup></mrow></semantics></math></span><span class=\"katex-html\" aria-hidden=\"true\"><span class=\"base\">A=</span><span class=\"base\">πr2</span></span></span> olur.</p>",
    );
    assert_eq!(text(&e), format!("Alan {OBJ} olur."));
    e.select_all();
    let copied = e.copy().unwrap();
    let source = copied.split('$').nth(1).unwrap();
    assert_eq!(parse_latex(source), parse_latex("A=\\pi r^2"), "{source}");
}

#[test]
fn a_formula_from_a_web_page_comes_in_once() {
    let e = pasted(
        "<p>Alan <span class=\"katex\"><span class=\"katex-mathml\"><math><semantics><mrow><mi>A</mi><mo>=</mo><mi>π</mi><msup><mi>r</mi><mn>2</mn></msup></mrow><annotation encoding=\"application/x-tex\">A=\\pi r^2</annotation></semantics></math></span><span class=\"katex-html\" aria-hidden=\"true\"><span class=\"base\"><span class=\"mord mathnormal\">A</span><span class=\"mrel\">=</span></span><span class=\"base\"><span class=\"mord\">πr<span class=\"msupsub\">2</span></span></span></span></span> olur.</p>",
    );
    assert_eq!(text(&e), format!("Alan {OBJ} olur."));
    let mut e = e;
    e.select_all();
    assert_eq!(e.copy().as_deref(), Some("Alan $A=\\pi r^2$ olur."));
}

#[test]
fn a_big_formula_from_a_web_page_stands_alone() {
    let e = pasted(
        "<p>önce</p><span class=\"katex-display\" style=\"color: red\"><span class=\"katex\"><span class=\"katex-mathml\"><math display=\"block\"><semantics><mi>a</mi><annotation encoding=\"application/x-tex\">a &lt; b</annotation></semantics></math></span><span class=\"katex-html\">a&lt;b</span></span></span><p>sonra</p><span class=\"katex\">x</span>",
    );
    assert_eq!(text(&e), format!("önce\n{OBJ}\nsonra\nx"));
    let formula = paragraph(&e, "\u{fffc}").object_at(0).unwrap();
    assert_eq!(formula_source(formula).as_deref(), Some("$$a < b$$"));
}

#[test]
fn a_table_with_many_columns_stays_on_the_page() {
    let cells = "<td>Çekoslovakyalılaştıramadıklarımız</td>".repeat(9);
    let e = pasted(&format!("<table><tr>{cells}</tr></table>"));
    let table = e.doc().body.iter().find_map(|b| b.as_table()).unwrap();
    let width = e.doc().last_section.text_width();
    assert!(table.grid.iter().sum::<f32>() <= width + 1.0);
}

#[test]
fn a_text_from_a_clipboard_history_gets_paragraphs() {
    let mut e = Editor::new();
    e.commit_text("bir\r\niki\nüç").unwrap();
    assert_eq!(text(&e), "bir\niki\nüç");
    let paragraphs = e.doc().para_paths(StoryRef::Body);
    assert_eq!(paragraphs.len(), 3);
}
