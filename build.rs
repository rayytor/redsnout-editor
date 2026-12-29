//! Packs Redsnout Editor's own icons (`data/icons`) into the program with GLib's
//! `glib-compile-resources`, which comes with GTK's development files.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=data/redsnout-editor.gresource.xml");
    println!("cargo:rerun-if-changed=data/icons");
    println!("cargo:rerun-if-changed=data/io.github.rayytor.RedsnoutEditor.svg");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("redsnout-editor.gresource");
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir=data")
        .arg(format!("--target={}", out.display()))
        .arg("data/redsnout-editor.gresource.xml")
        .status()
        .expect("glib-compile-resources could not be started");
    assert!(status.success(), "glib-compile-resources failed");
}
