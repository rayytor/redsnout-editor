<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="data/branding/redsnout-silhouette-with-text-light.svg">
    <img src="data/branding/redsnout-silhouette-with-text-dark.svg" alt="Redsnout Editor" width="480">
  </picture>
</p>

A PDF library, reader and editor for GNOME. Click a paragraph in a PDF and type: the paragraph
wraps again in the file's own font, and the other pages stay as they were.

![The library, with a cover for each PDF](docs/library.png)

![A document open in the editor](docs/editor.png)

## What it does

- **Library:** your PDFs as covers, with search, tags and collections. It remembers the page
  where you stopped reading.
- **Text:** type directly on the page, change font, size, colour, alignment, spacing and lists,
  find and replace, check English spelling.
- **Pictures and objects:** add, move, resize, turn, crop and arrange them; draw rectangles,
  ellipses and lines.
- **Pages:** reorder, delete, merge, split, crop and resize pages; add headers, footers and
  page numbers.
- **Links:** follow, add, change and remove them.

## Before you use it

This is an early version (0.1.0). **Save overwrites the file you opened,** so work on a copy of
anything important, or use Save As.

Editing text that is already in a PDF is hard, and some pages still go wrong: text around
charts and tables, tables of contents, and multi-column pages are the most likely. Check the
page before you save. If a page goes wrong, please open an issue
and say what you did.

## Build and run

There is no ready-made package yet. It is developed and tested on Ubuntu 26.04 with GNOME 50. You
need GTK 4.22 or newer, libadwaita 1.9 or newer, and Rust 1.95 or newer
([rustup.rs](https://rustup.rs)).

On Ubuntu 26.04:

```bash
sudo apt install build-essential git libgtk-4-dev libadwaita-1-dev libgio-2.0-dev-bin
```

Then, in the folder with this source code:

```bash
cargo run --release
```

The first build downloads and compiles the PDF engine, which takes a few minutes.

To add it to your applications menu:

```bash
cargo install --path . --locked
install -Dm644 data/io.github.rayytor.RedsnoutEditor.svg -t ~/.local/share/icons/hicolor/scalable/apps
install -Dm644 data/io.github.rayytor.RedsnoutEditor.desktop -t ~/.local/share/applications
```

This needs `~/.cargo/bin` in your `PATH`, which rustup sets up.

## Built on

- [PdfCraft](https://github.com/storytold/pdfcraft) reads, draws and writes the PDFs, through
  [a fork](https://github.com/rayytor/pdfcraft) with fixes for text editing. The licences of the
  fonts and data it contains are in its
  [NOTICE](https://github.com/rayytor/pdfcraft/blob/dokuman/NOTICE).
- [GTK](https://gtk.org) and [libadwaita](https://gnome.pages.gitlab.gnome.org/libadwaita/) for the
  window.

Redsnout Editor was called Dokuman during development; the engine fork's branch and tags still
have that name.

## Licence

The code is under the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at
your choice.

Some of the toolbar icons in `data/icons` are adapted from the
[Adwaita icon theme](https://gitlab.gnome.org/GNOME/adwaita-icon-theme) by the
[GNOME Project](https://www.gnome.org), which is under
[CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/) or LGPL 3.
