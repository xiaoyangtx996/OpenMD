//! Parse latency benchmark: full single-threaded vs parallel vs
//! incremental edit, on research/perf-big.md (5.0 MB).
//! Run: cargo run --release -p openmd-markdown --example parse_bench
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    let path = std::env::args().nth(1)
        .unwrap_or_else(|| "research/perf-big.md".to_string());
    let text = std::fs::read_to_string(&path).expect("read bench file");
    let ext = openmd_markdown::Extensions::default();
    println!("file: {path} ({} bytes)", text.len());

    let mut times = Vec::new();
    let mut blocks = 0;
    for _ in 0..9 {
        let t = Instant::now();
        let doc = openmd_markdown::parse_single(&text, &ext);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        blocks = doc.blocks.len();
    }
    println!("full parse single-thread: median {:.1} ms ({blocks} blocks)", median(times));

    let mut times = Vec::new();
    for _ in 0..9 {
        let t = Instant::now();
        let doc = openmd_markdown::parse(&text, &ext);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(doc.blocks.len(), blocks);
    }
    println!("full parse (parallel):    median {:.1} ms", median(times));

    // Incremental: edit one word in the middle of the document.
    let doc = openmd_markdown::parse(&text, &ext);
    let mut mid = text.len() / 2;
    while !text.is_char_boundary(mid) {
        mid += 1;
    }
    let at = text[mid..].find("\n\n").map(|i| mid + i + 2).unwrap_or(mid);
    let mut edited = text.clone();
    edited.insert_str(at, "Edited word. ");
    let mut times = Vec::new();
    for _ in 0..21 {
        let owned = doc.clone();
        let t = Instant::now();
        let inc = openmd_markdown::parse_incremental(owned, &text, &edited, &ext)
            .expect("incremental applicable");
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(inc.doc.blocks.len(), blocks);
    }
    println!("incremental edit commit:  median {:.2} ms", median(times));

    // Incremental: insert a new paragraph in the middle.
    let mut edited2 = text.clone();
    edited2.insert_str(at, "\n\nA brand new paragraph inserted by the benchmark.\n\n");
    let mut times = Vec::new();
    for _ in 0..21 {
        let owned = doc.clone();
        let t = Instant::now();
        let inc = openmd_markdown::parse_incremental(owned, &text, &edited2, &ext)
            .expect("incremental applicable");
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(inc.doc.blocks.len() > blocks);
    }
    println!("incremental insert para:  median {:.2} ms", median(times));

    bench_scenarios(&ext);
}

/// Synthetic large-document scenarios for the parallel/incremental
/// fallback conditions (v13): reference definitions, HTML comments,
/// headings without a preceding blank line, footnote-heavy
/// incremental edits, and a 3000-node flowchart parse+layout (the
/// per-frame cost the GUI diagram cache now pays only once).
fn bench_scenarios(ext: &openmd_markdown::Extensions) {
    fn para(i: usize) -> String {
        format!(
            "Paragraph {i} with **bold**, a [link](https://example.com/{i}) \
             and enough plain words to make the document realistically sized \
             for parsing benchmarks across many sections of text.\n\n"
        )
    }
    // ~1.2 MB of sections; variants differ only in the feature that
    // used to force the single-threaded fallback.
    let mut plain = String::new();
    let mut refdefs = String::new();
    let mut comments = String::new();
    let mut tight = String::new();
    let mut footnotes = String::new();
    for s in 0..60 {
        plain.push_str(&format!("# Section {s}\n\n"));
        refdefs.push_str(&format!("# Section {s}\n\n"));
        comments.push_str(&format!("# Section {s}\n\n"));
        tight.push_str(&format!("# Section {s}\n"));
        footnotes.push_str(&format!("# Section {s}\n\n"));
        for i in 0..90 {
            plain.push_str(&para(s * 90 + i));
            refdefs.push_str(&format!(
                "Paragraph {} with **bold**, a [link][r{}] and enough plain \
                 words to make the document realistically sized for parsing \
                 benchmarks across many sections of text.\n\n",
                s * 90 + i,
                (s * 90 + i) % 10
            ));
            comments.push_str(&para(s * 90 + i));
            tight.push_str(&para(s * 90 + i));
            footnotes.push_str(&format!(
                "Claim {} needs a note.[^{}] {}\n\n",
                s * 90 + i,
                s * 90 + i,
                "Filler words to bulk the paragraph out to a realistic size."
            ));
        }
        comments.push_str("<!-- a comment\nspanning lines -->\n\n");
        footnotes.push_str(&format!("[^{}]: The note for section {s}.\n\n", s * 90));
    }
    for r in 0..10 {
        refdefs.push_str(&format!("[r{r}]: https://example.com/{r}\n"));
    }
    for (name, doc_text) in [
        ("plain headings", &plain),
        ("+ reference definition", &refdefs),
        ("+ html comments", &comments),
        ("headings, no blank before", &tight),
    ] {
        let mut single = Vec::new();
        let mut routed = Vec::new();
        for _ in 0..7 {
            let t = Instant::now();
            let d = openmd_markdown::parse_single(doc_text, ext);
            single.push(t.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(d.blocks.len());
            let t = Instant::now();
            let d = openmd_markdown::parse(doc_text, ext);
            routed.push(t.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(d.blocks.len());
        }
        println!(
            "scenario {name} ({} KiB): single {:.1} ms, parse() {:.1} ms",
            doc_text.len() / 1024,
            median(single),
            median(routed)
        );
    }
    // Incremental edit in a footnote-heavy document (the `]:`
    // extraction trigger used to fire on every footnote definition).
    let doc = openmd_markdown::parse(&footnotes, ext);
    let mid = footnotes.len() / 2;
    let at = footnotes[mid..].find("\n\n").map(|i| mid + i + 2).unwrap();
    let mut edited = footnotes.clone();
    edited.insert_str(at, "Edited. ");
    let mut times = Vec::new();
    for _ in 0..21 {
        let owned = doc.clone();
        let t = Instant::now();
        let inc = openmd_markdown::parse_incremental(owned, &footnotes, &edited, ext)
            .expect("incremental applicable");
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(inc.doc.blocks.len());
    }
    println!(
        "incremental edit, footnote doc ({} KiB): median {:.2} ms",
        footnotes.len() / 1024,
        median(times)
    );

    // 3000-node flowchart: parse + layout (GUI per-frame cost before
    // the diagram plan cache; now paid once per source change).
    let mut src = String::from("flowchart TD\n");
    for i in 0..3000 {
        src.push_str(&format!("  N{i}[Node {i}] --> N{}\n", i + 1));
    }
    let mut times = Vec::new();
    for _ in 0..7 {
        let t = Instant::now();
        let diagram = openmd_markdown::diagram::parse_diagram("mermaid", &src)
            .expect("flowchart parses");
        let openmd_markdown::diagram::Diagram::Flow(flow) = &diagram else {
            panic!("expected flowchart");
        };
        let layout = openmd_markdown::diagram::layout_flowchart(flow, &|s| {
            s.len() as f32 * 8.0
        });
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box((layout.nodes.len(), layout.height));
    }
    println!(
        "3000-node flowchart parse+layout: median {:.1} ms",
        median(times)
    );
}
