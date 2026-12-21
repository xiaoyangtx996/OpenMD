//! Print the Pandoc JSON AST for a Markdown file (all extensions on).
//! Usage: `cargo run -p openmd-markdown --example pandoc_json -- file.md`
//! Pipe into `pandoc -f json -t docx -o out.docx` to verify exports.

use openmd_markdown::{parse, Extensions};

fn main() {
    let path = std::env::args().nth(1).expect("usage: pandoc_json <file.md>");
    let text = std::fs::read_to_string(&path).expect("read input");
    let ext = Extensions {
        inline_math: true,
        subscript: true,
        superscript: true,
        highlight: true,
        diagrams: true,
        callouts: true,
        autolink: true,
        strict: true,
        unicode_punct: false,
        latex_delimiters: true,
        code_block_math: true,
        physics: false,
        legacy_inline_math: false,
    };
    let doc = parse(&text, &ext);
    let json = openmd_markdown::pandoc::to_pandoc_json(&doc, "Probe");
    println!("{}", serde_json::to_string(&json).unwrap());
}
