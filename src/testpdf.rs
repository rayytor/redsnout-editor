//! A small PDF for the tests, made here so that they need no file from elsewhere: six pages with
//! a line of text each, title and author, and a table of contents of two levels.

const PAGES: usize = 6;

/// The document's bytes.
pub fn sample() -> Vec<u8> {
    // Objects 1 to 4: catalogue, page list, font, properties. Then two for each page (the page
    // and its text), the contents' root, and three for each page's entry with two below it.
    let page = |i: usize| 5 + 2 * i;
    let root = page(PAGES);
    let entry = |i: usize| root + 1 + 3 * i;
    let kids: Vec<String> = (0..PAGES).map(|i| format!("{} 0 R", page(i))).collect();
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /Outlines {root} 0 R >>"),
        format!(
            "<< /Type /Pages /Count {PAGES} /Kids [{}] >>",
            kids.join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Title (Sample) /Author (Redsnout Editor) >>".into(),
    ];
    for i in 0..PAGES {
        let text = format!(
            "BT /F1 14 Tf 72 720 Td (Illustrative text on page {}) Tj ET",
            i + 1
        );
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R \
             /Resources << /Font << /F1 3 0 R >> >> >>",
            page(i) + 1
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    objects.push(format!(
        "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>",
        entry(0),
        entry(PAGES - 1),
        3 * PAGES
    ));
    for i in 0..PAGES {
        let (own, dest) = (entry(i), format!("/Dest [{} 0 R /Fit]", page(i)));
        let mut links = String::new();
        if i > 0 {
            links += &format!(" /Prev {} 0 R", entry(i - 1));
        }
        if i + 1 < PAGES {
            links += &format!(" /Next {} 0 R", entry(i + 1));
        }
        let (a, b, n) = (own + 1, own + 2, i + 1);
        objects.push(format!(
            "<< /Title (Chapter {n}) /Parent {root} 0 R /First {a} 0 R /Last {b} 0 R /Count 2 \
             {dest}{links} >>"
        ));
        objects.push(format!(
            "<< /Title (Part {n}.1) /Parent {own} 0 R /Next {b} 0 R {dest} >>"
        ));
        objects.push(format!(
            "<< /Title (Part {n}.2) /Parent {own} 0 R /Prev {a} 0 R {dest} >>"
        ));
    }
    let mut out = String::from("%PDF-1.7\n");
    let mut places = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        places.push(out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (xref, size) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {size}\n0000000000 65535 f \n");
    for place in places {
        out += &format!("{place:010} 00000 n \n");
    }
    out +=
        &format!("trailer\n<< /Size {size} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    out.into_bytes()
}

/// The PDFs a test runs on: the sample and, where the folder `tests` holds real documents (they
/// are not published), the one called `name`.
pub fn sources(name: &str) -> Vec<Vec<u8>> {
    let real = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name);
    let mut all = vec![sample()];
    if real.exists() {
        all.push(std::fs::read(real).unwrap());
    }
    all
}
