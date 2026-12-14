//! TeX math rendering into a PDF layer.
//!
//! Uses the `openmd_markdown::tex` model (`parse_tex` + `TexNode`):
//! fractions get a real fraction bar, roots a radical sign + vinculum,
//! super/subscripts are raised/lowered at a smaller size, sum/integral
//! operators take limits, matrices get brackets, `align`/`array`/`cases`
//! lay out as aligned rows (with `array` vertical rules),
//! `gathered`/`multline` stack centred / l-c-r rows, `\color` and
//! `\boxed` are honoured. Unknown nodes fall back to their plain-text
//! rendering, so this keeps working if `TexNode` grows new variants
//! (see the `_` arm — do not remove it).
//!
//! Widths come from the real glyph advances of the PDF font
//! ([`FontMetrics`], ttf-parser), the same metrics the body text uses;
//! glyphs missing from the font fall back to the CJK 1 em / Latin
//! 0.55 em heuristic inside `FontMetrics::width_pt`.
//!
//! All metrics are in pt; the caller converts to mm (1 pt = 0.3528 mm).

use crate::pdf_svg::FontMetrics;
use openmd_markdown::tex::{
    CancelKind, MatrixKind, SumOp, TexDoc, TexNode, align_row_labels, row_tag_info,
    strip_row_tags,
};
use printpdf::{Color, IndirectFontRef, Line, Mm, PdfLayerReference, Point, Rgb};

/// Metrics of a laid-out formula (or sub-expression).
#[derive(Debug, Clone, Copy)]
pub struct TexBox {
    /// Width in pt.
    pub w: f32,
    /// Height above the baseline in pt.
    pub above: f32,
    /// Depth below the baseline in pt.
    pub below: f32,
}

impl TexBox {
    pub fn height(&self) -> f32 {
        self.above + self.below
    }

    fn empty() -> Self {
        TexBox { w: 0.0, above: 0.0, below: 0.0 }
    }
}

/// Width of a text run in pt, from real glyph advances of the
/// glyphs that will actually be drawn (after fallback mapping).
fn run_width_pt(text: &str, size: f32, m: &FontMetrics) -> f32 {
    m.width_pt(&pdf_text(text, m), size)
}

/// Approximation for a glyph the PDF font does not cover, chosen
/// from glyphs the embedded subset *does* cover (verified against
/// its cmap; see the coverage test). The subset lacks most
/// post-1990 math symbols — ⟨⟩ ⋃⋂ ⨁⨂ ⟹⟺ ↦ ∼ ∤ ∄, the
/// varepsilon-style variants, ħ ℘ ℜ ℑ ℵ, ⌊⌋⌈⌉ ⟦⟧ and the
/// spacing accents ˇ˘˚˙ among them — and printpdf renders a
/// missing glyph as silent blank, so every such symbol maps to a
/// covered near-equivalent (⟨→〈, ⋃→∪, ⟹→⇒, ⌊→［, …). Negated
/// relations keep a visible `/`. Only applied when the actual PDF
/// font lacks the glyph, so a system font with full coverage
/// still renders the real symbol.
pub(crate) fn pdf_glyph_fallback(c: char) -> Option<&'static str> {
    Some(match c {
        'ħ' => "h", 'ı' => "i", 'Ł' => "L", 'ł' => "l", 'ȷ' => "j", 'ʰ' => "h",
        'ʳ' => "r", 'ˇ' => "∨", '˘' => "∪", '˙' => "·", '˚' => "°", 'ˡ' => "l",
        'ˢ' => "s", 'ˣ' => "x", '̀' => "`", '́' => "´", '̂' => "^", '̃' => "~",
        '̄' => "¯", '̅' => "¯", '̆' => "∪", '̇' => "·", '̈' => "¨", '̊' => "°",
        '̌' => "∨", '̲' => "_", 'ϑ' => "θ", 'ϕ' => "φ", 'ϖ' => "π", 'ϝ' => "F",
        'ϰ' => "κ", 'ϱ' => "ρ", 'ϵ' => "ε", 'ᵃ' => "a", 'ᵇ' => "b", 'ᵈ' => "d",
        'ᵉ' => "e", 'ᵍ' => "g", 'ᵏ' => "k", 'ᵐ' => "m", 'ᵒ' => "o", 'ᵖ' => "p",
        'ᵗ' => "t", 'ᵘ' => "u", 'ᵛ' => "v", 'ᵢ' => "i", 'ᵣ' => "r", 'ᵤ' => "u",
        'ᵥ' => "v", 'ᵦ' => "β", 'ᵧ' => "γ", 'ᵨ' => "ρ", 'ᵩ' => "φ", 'ᵪ' => "χ",
        '‗' => "_", '‾' => "¯", '⁰' => "0", 'ⁱ' => "i", '⁴' => "4", '⁵' => "5",
        '⁶' => "6", '⁷' => "7", '⁸' => "8", '⁹' => "9", '⁺' => "+", '⁻' => "-",
        '⁼' => "=", '⁽' => "(", '⁾' => ")", 'ⁿ' => "n", '₀' => "0", '₁' => "1",
        '₂' => "2", '₃' => "3", '₄' => "4", '₅' => "5", '₆' => "6", '₇' => "7",
        '₈' => "8", '₉' => "9", '₊' => "+", '₋' => "-", '₌' => "=", '₍' => "(",
        '₎' => ")", 'ₐ' => "a", 'ₑ' => "e", 'ₒ' => "o", 'ₓ' => "x", 'ₕ' => "h",
        'ₖ' => "k", 'ₗ' => "l", 'ₘ' => "m", 'ₙ' => "n", 'ₚ' => "p", 'ₛ' => "s",
        'ₜ' => "t", '⃖' => "←", '⃗' => "→", '⃛' => "⋯", '⃡' => "↔", 'ℏ' => "h",
        'ℑ' => "I", 'ℓ' => "l", '℘' => "P", 'ℜ' => "R", '℧' => "Ω", 'Ⅎ' => "F",
        'ℵ' => "N", 'ℶ' => "B", 'ℷ' => "G", 'ℸ' => "D", '⅁' => "C", '↚' => "←/",
        '↛' => "→/", '↞' => "←", '↠' => "→", '↢' => "←", '↣' => "→", '↦' => "∣→",
        '↩' => "←", '↪' => "→", '↫' => "←", '↬' => "→", '↭' => "↔", '↮' => "↔/",
        '↰' => "↖", '↱' => "↗", '↶' => "↖", '↷' => "↗", '↺' => "↖", '↻' => "↗",
        '↼' => "←", '↽' => "←", '⇀' => "→", '⇁' => "→", '⇇' => "←", '⇈' => "↑",
        '⇉' => "→", '⇊' => "↓", '⇍' => "⇐/", '⇎' => "⇔/", '⇏' => "⇒/", '⇑' => "↑",
        '⇓' => "↓", '⇕' => "↕", '⇚' => "←", '⇛' => "→", '⇝' => "→", '⇠' => "←",
        '⇢' => "→", '∁' => "∃", '∄' => "∃/", '∐' => "∏", '∖' => "\\", '∗' => "*",
        '∘' => "○", '∡' => "∠", '∢' => "∠", '∤' => "∣/", '∯' => "∮", '∼' => "∽",
        '≀' => "∽", '≊' => "≈", '≍' => "≌", '≎' => "≈", '≏' => "≈", '≐' => "=",
        '≑' => "=", '≒' => "≈", '≓' => "≈", '≗' => "=", '≜' => "=", '≺' => "<",
        '≻' => ">", '⊈' => "⊆/", '⊉' => "⊇/", '⊎' => "∪", '⊏' => "⊂", '⊐' => "⊃",
        '⊑' => "⊆", '⊒' => "⊇", '⊓' => "∩", '⊔' => "∪", '⊞' => "⊕", '⊟' => "⊖",
        '⊡' => "⊙", '⊢' => "|-", '⊣' => "-|", '⊤' => "T", '⊨' => "|=", '⊩' => "|-",
        '⊬' => "|-/", '⊭' => "|=/", '⊲' => "△", '⊳' => "▽", '⊸' => "→", '⊺' => "⊥",
        '⊻' => "∨", '⊼' => "∧", '⋀' => "∧", '⋁' => "∨", '⋂' => "∩", '⋃' => "∪",
        '⋄' => "◇", '⋅' => "·", '⋆' => "*", '⋇' => "×", '⋈' => "△▽", '⋉' => "△",
        '⋊' => "▽", '⋍' => "∽", '⋎' => "∨", '⋏' => "∧", '⋘' => "≪", '⋙' => "≫",
        '⋮' => "⋯", '⋱' => "⋯", '⌈' => "「", '⌉' => "」", '⌊' => "［", '⌋' => "］",
        '⌜' => "「", '⌝' => "」", '⌞' => "『", '⌟' => "』", '⌢' => "∩", '⌣' => "∪",
        '⎴' => "¯", '⎵' => "_", '⏞' => "¯", '⏟' => "_", '✠' => "†", '⟦' => "［",
        '⟧' => "］", '⟨' => "〈", '⟩' => "〉", '⟮' => "（", '⟯' => "）", '⟵' => "←",
        '⟶' => "→", '⟷' => "↔", '⟸' => "⇐", '⟹' => "⇒", '⟺' => "⇔", '⟼' => "∣→",
        '⨀' => "⊙", '⨁' => "⊕", '⨂' => "⊗", '⨄' => "∪", '⨆' => "∪", '⨿' => "∪",
        '⪕' => "<", '⪖' => ">", '⪯' => "≤", '⪰' => "≥", '⪵' => "<", '⪶' => ">",
        '⫅' => "⊆", '⫆' => "⊇", 'ⱼ' => "j",
        _ => return None,
    })
}

/// Map `text` to glyphs the PDF font covers: covered characters
/// pass through, known symbols use [`pdf_glyph_fallback`], and
/// anything else becomes a visible `□` instead of blank.
fn pdf_text<'a>(text: &'a str, m: &FontMetrics) -> std::borrow::Cow<'a, str> {
    if text.chars().all(|c| m.has_glyph(c)) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if m.has_glyph(c) {
            out.push(c);
        } else if let Some(fallback) = pdf_glyph_fallback(c) {
            out.push_str(fallback);
        } else if c.is_whitespace() {
            out.push(' ');
        } else {
            out.push('□');
        }
    }
    std::borrow::Cow::Owned(out)
}


/// Measure a whole document at `size` pt. `display` selects display-style
/// limits (above/below the operator) for `\sum`/`\prod`/`\lim`.
pub fn measure_tex(doc: &TexDoc, size: f32, display: bool, m: &FontMetrics) -> TexBox {
    measure_nodes(&doc.nodes, size, display, m)
}

fn measure_nodes(nodes: &[TexNode], size: f32, display: bool, m: &FontMetrics) -> TexBox {
    let mut out = TexBox::empty();
    for n in nodes {
        let b = measure_node(n, size, display, m);
        out.w += b.w;
        out.above = out.above.max(b.above);
        out.below = out.below.max(b.below);
    }
    out
}

/// Measure one node. The `_` arm is deliberate: future `TexNode`
/// variants must not break this module — they fall back to plain text.
#[allow(unreachable_patterns)]
fn measure_node(node: &TexNode, size: f32, display: bool, m: &FontMetrics) -> TexBox {
    match node {
        TexNode::Text(s) | TexNode::Symbol(s) => TexBox {
            w: run_width_pt(s, size, m),
            above: size * 0.72,
            below: size * 0.28,
        },
        TexNode::Group(nodes) => measure_nodes(nodes, size, display, m),
        TexNode::Sup { base, sup } => {
            let b = measure_node(base, size, display, m);
            let s = measure_node(sup, size * 0.7, display, m);
            let shift = size * 0.45;
            TexBox {
                w: b.w + s.w,
                above: b.above.max(shift + s.above),
                below: b.below,
            }
        }
        TexNode::Sub { base, sub } => {
            let b = measure_node(base, size, display, m);
            let s = measure_node(sub, size * 0.7, display, m);
            let shift = size * 0.25;
            TexBox {
                w: b.w + s.w,
                above: b.above,
                below: b.below.max(shift + s.below),
            }
        }
        TexNode::SupSub { base, sup, sub } => {
            let b = measure_node(base, size, display, m);
            let s = measure_node(sup, size * 0.7, display, m);
            let u = measure_node(sub, size * 0.7, display, m);
            TexBox {
                w: b.w + s.w.max(u.w),
                above: b.above.max(size * 0.45 + s.above),
                below: b.below.max(size * 0.25 + u.below),
            }
        }
        TexNode::Frac { num, den, display: dfrac } => {
            let fs = if *dfrac { size * 0.9 } else { size * 0.7 };
            let n = measure_node(num, fs, display, m);
            let d = measure_node(den, fs, display, m);
            let gap = size * 0.10;
            let bar = (size * 0.045).max(0.5);
            TexBox {
                w: n.w.max(d.w) + size * 0.20,
                above: n.height() + gap + bar / 2.0,
                below: d.height() + gap + bar / 2.0,
            }
        }
        TexNode::Sqrt { radicand, index } => {
            let r = measure_node(radicand, size, display, m);
            let sign_w = run_width_pt("\u{221A}", size, m);
            let idx_w = match index {
                Some(i) => measure_node(i, size * 0.6, display, m).w * 0.7,
                None => 0.0,
            };
            TexBox {
                w: sign_w + r.w + size * 0.08 + idx_w,
                above: (r.above + size * 0.10).max(size * 0.72),
                below: r.below,
            }
        }
        TexNode::SumLike { op, lower, upper } => {
            let op_w = sum_op_width(*op, size, m);
            let op_above = size * 0.85;
            let op_below = size * 0.30;
            if display && !op.is_integral() {
                let up = upper
                    .as_ref()
                    .map(|u| measure_node(u, size * 0.7, display, m))
                    .unwrap_or_else(TexBox::empty);
                let lo = lower
                    .as_ref()
                    .map(|l| measure_node(l, size * 0.7, display, m))
                    .unwrap_or_else(TexBox::empty);
                let gap = size * 0.08;
                TexBox {
                    w: op_w.max(up.w).max(lo.w),
                    above: up.height() + gap + op_above,
                    below: lo.height() + gap + op_below,
                }
            } else {
                // Inline: limits ride as sub/superscripts to the right.
                let up = upper
                    .as_ref()
                    .map(|u| measure_node(u, size * 0.7, display, m));
                let lo = lower
                    .as_ref()
                    .map(|l| measure_node(l, size * 0.7, display, m));
                let side_w = up.map(|b| b.w).unwrap_or(0.0).max(lo.map(|b| b.w).unwrap_or(0.0));
                let above = op_above.max(
                    up.map(|b| size * 0.45 + b.above).unwrap_or(0.0),
                );
                let below = op_below.max(
                    lo.map(|b| size * 0.25 + b.below).unwrap_or(0.0),
                );
                TexBox { w: op_w + side_w, above, below }
            }
        }
        TexNode::Matrix { rows, kind } => measure_matrix(rows, *kind, size, display, m),
        TexNode::Align { rows, numbered, start } => {
            let labels = align_row_labels(rows, *numbered, *start);
            let clean = strip_row_tags(rows);
            let ncols = clean.iter().map(|r| r.len()).max().unwrap_or(0);
            let aligns: Vec<char> = (0..ncols)
                .map(|i| if i % 2 == 0 { 'r' } else { 'l' })
                .collect();
            measure_aligned(&clean, &aligns, &labels, false, &[], &[], size, display, m)
        }
        TexNode::Array { rows, aligns, rules, widths } => {
            measure_aligned(rows, aligns, &[], false, rules, widths, size, display, m)
        }
        TexNode::Cases { rows } => {
            let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
            let aligns = vec!['l'; ncols];
            measure_aligned(rows, &aligns, &[], true, &[], &[], size, display, m)
        }
        TexNode::Gathered { rows } => measure_stacked(rows, size, display, m),
        TexNode::Multline { rows } => measure_stacked(rows, size, display, m),
        TexNode::OperatorName(name) => TexBox {
            w: run_width_pt(name, size, m),
            above: size * 0.72,
            below: size * 0.28,
        },
        TexNode::DisplayStyle { inner, display: d } => {
            measure_node(inner, if *d { size * 1.15 } else { size }, display, m)
        }
        TexNode::Color { inner, .. } => measure_node(inner, size, display, m),
        TexNode::Label(_) => TexBox::empty(),
        TexNode::Boxed { inner } | TexNode::ColorBox { inner, .. } => {
            let b = measure_node(inner, size, display, m);
            let pad = size * 0.30;
            TexBox {
                w: b.w + pad * 2.0,
                above: b.above + pad,
                below: b.below + pad,
            }
        }
        TexNode::Binom { left, right } => {
            let l = measure_node(left, size * 0.7, display, m);
            let r = measure_node(right, size * 0.7, display, m);
            let gap = size * 0.08;
            let pw = delim_width_pt('(', l.height() + r.height() + 2.0 * gap, size, m);
            TexBox {
                w: l.w.max(r.w) + 2.0 * pw + size * 0.10,
                above: l.height() + gap,
                below: r.height() + gap,
            }
        }
        TexNode::Delimited { left, inner, right } => {
            let inner_b = measure_node(inner, size, display, m);
            let dw = |d: &Option<char>| match d {
                Some(c) => delim_width_pt(*c, inner_b.height(), size, m),
                None => 0.0,
            };
            TexBox {
                w: dw(left) + inner_b.w + dw(right),
                above: inner_b.above.max(size * 0.72),
                below: inner_b.below,
            }
        }
        TexNode::Space(em) => TexBox { w: em * size, above: 0.0, below: 0.0 },
        TexNode::Accent { accent, base } => {
            let b = measure_node(base, size, display, m);
            if accent.is_under() {
                TexBox { below: b.below + size * 0.28, ..b }
            } else {
                TexBox { above: b.above + size * 0.28, ..b }
            }
        }
        TexNode::Stack { top, base, bottom } => {
            let b = measure_node(base, size, display, m);
            let t = top
                .as_ref()
                .map(|t| measure_node(t, size * 0.7, display, m))
                .unwrap_or_else(TexBox::empty);
            let u = bottom
                .as_ref()
                .map(|u| measure_node(u, size * 0.7, display, m))
                .unwrap_or_else(TexBox::empty);
            let gap = size * 0.08;
            TexBox {
                w: b.w.max(t.w).max(u.w),
                above: b.above + if top.is_some() { t.height() + gap } else { 0.0 },
                below: b.below + if bottom.is_some() { u.height() + gap } else { 0.0 },
            }
        }
        TexNode::Style { inner, .. } => measure_node(inner, size, display, m),
        TexNode::Sized { inner, scale } => measure_node(inner, size * scale, display, m),
        TexNode::Cancel { inner, .. } => measure_node(inner, size, display, m),
        TexNode::Tag(tag) => TexBox {
            w: run_width_pt(&format!("  {}", tag), size * 0.9, m),
            above: size * 0.72,
            below: size * 0.28,
        },
        TexNode::NoTag => TexBox::empty(),
        // Future variants: plain-text fallback (see module docs).
        _ => {
            let plain = openmd_markdown::tex::tex_to_plain(&TexDoc {
                nodes: vec![node.clone()],
            });
            TexBox {
                w: run_width_pt(&plain, size, m),
                above: size * 0.72,
                below: size * 0.28,
            }
        }
    }
}

fn sum_op_width(op: SumOp, size: f32, m: &FontMetrics) -> f32 {
    let op_size = if op.is_word() { size } else { size * 1.15 };
    run_width_pt(op.glyph(), op_size, m)
}

/// Advance width (pt) of one delimiter glyph scaled to a box of
/// `total_pt` height, from the real glyph advance at the scaled size.
/// `|` is drawn as a rule; `.` (absent delimiter) takes no space.
fn delim_width_pt(d: char, total_pt: f32, size: f32, m: &FontMetrics) -> f32 {
    match d {
        '|' => size * 0.10,
        '.' => 0.0,
        _ => {
            let fs = (total_pt * 0.95).max(size);
            run_width_pt(&d.to_string(), fs, m)
        }
    }
}

/// Column widths and row (above, below) for a grid of cells.
fn grid_metrics(
    rows: &[Vec<TexNode>],
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> (Vec<f32>, Vec<(f32, f32)>) {
    let mut col_w: Vec<f32> = Vec::new();
    let mut row_h: Vec<(f32, f32)> = Vec::new();
    for row in rows {
        let mut above = 0.0f32;
        let mut below = 0.0f32;
        for (ci, cell) in row.iter().enumerate() {
            let b = measure_node(cell, size, display, m);
            if col_w.len() <= ci {
                col_w.push(0.0);
            }
            col_w[ci] = col_w[ci].max(b.w);
            above = above.max(b.above);
            below = below.max(b.below);
        }
        row_h.push((above, below));
    }
    (col_w, row_h)
}

fn measure_matrix(
    rows: &[Vec<TexNode>],
    kind: MatrixKind,
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> TexBox {
    let (col_w, row_h) = grid_metrics(rows, size, display, m);
    let gap_x = size * 0.55;
    let gap_y = size * 0.30;
    let inner_w: f32 = col_w.iter().sum::<f32>()
        + gap_x * col_w.len().saturating_sub(1) as f32;
    let inner_h: f32 = row_h
        .iter()
        .map(|(a, b)| a + b)
        .sum::<f32>()
        + gap_y * row_h.len().saturating_sub(1) as f32;
    let total_h = inner_h + size * 0.20;
    let bracket_w = match kind {
        MatrixKind::Plain => 0.0,
        MatrixKind::VBar => delim_width_pt('|', total_h, size, m),
        MatrixKind::Paren => delim_width_pt('(', total_h, size, m),
        MatrixKind::Bracket => delim_width_pt('[', total_h, size, m),
    };
    TexBox {
        w: inner_w + 2.0 * bracket_w + size * 0.20,
        above: total_h / 2.0,
        below: total_h / 2.0,
    }
}

/// Shared layout constants for `align` / `array` / `cases`.
struct AlignedLayout {
    col_w: Vec<f32>,
    row_h: Vec<(f32, f32)>,
    gap_x: f32,
    gap_y: f32,
    /// Left padding for an outer `array` rule (pt).
    left_pad: f32,
    /// Width of the `(n)` number column incl. its gap (0 if unnumbered).
    num_w: f32,
    /// Width of the `cases` brace (0 otherwise).
    brace_w: f32,
    total_w: f32,
    total_h: f32,
}

fn aligned_layout(
    rows: &[Vec<TexNode>],
    labels: &[Option<String>],
    brace: bool,
    rules: &[u8],
    widths: &[Option<f32>],
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> AlignedLayout {
    let (mut col_w, row_h) = grid_metrics(rows, size * 0.95, display, m);
    // `p{3cm}` fixed column widths (em at the ambient size).
    for (i, w) in widths.iter().enumerate() {
        if let (Some(w), Some(cw)) = (w, col_w.get_mut(i)) {
            *cw = cw.max(w * size);
        }
    }
    let gap_x = size * 0.60;
    let gap_y = size * 0.35;
    let inner_h: f32 = row_h.iter().map(|(a, b)| a + b).sum::<f32>()
        + gap_y * row_h.len().saturating_sub(1) as f32;
    let left_pad = if rules.first().copied().unwrap_or(0) > 0 { size * 0.40 } else { 0.0 };
    let right_pad = if rules.get(col_w.len()).copied().unwrap_or(0) > 0 {
        size * 0.40
    } else {
        0.0
    };
    let num_w = labels
        .iter()
        .flatten()
        .map(|t| gap_x + run_width_pt(t, size * 0.85, m))
        .fold(0.0f32, f32::max);
    let brace_w = if brace {
        run_width_pt("{", (inner_h * 0.95).max(size), m).max(size * 0.35)
    } else {
        0.0
    };
    let total_w = brace_w
        + left_pad
        + col_w.iter().sum::<f32>()
        + gap_x * col_w.len().saturating_sub(1) as f32
        + right_pad
        + num_w;
    AlignedLayout {
        col_w,
        row_h,
        gap_x,
        gap_y,
        left_pad,
        num_w,
        brace_w,
        total_w,
        total_h: inner_h,
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_aligned(
    rows: &[Vec<TexNode>],
    _aligns: &[char],
    labels: &[Option<String>],
    brace: bool,
    rules: &[u8],
    widths: &[Option<f32>],
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> TexBox {
    let l = aligned_layout(rows, labels, brace, rules, widths, size, display, m);
    TexBox {
        w: l.total_w,
        above: l.total_h / 2.0,
        below: l.total_h / 2.0,
    }
}

/// Per-row metrics for `gathered` / `multline`: each row's cells
/// (usually one) joined with the `align` column gap, plus the total
/// width (widest row) and height (rows + row gaps). Shared by measure
/// and draw so the two cannot drift apart.
fn stacked_layout(
    rows: &[Vec<TexNode>],
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> (Vec<TexBox>, f32, f32, Vec<Option<String>>, f32) {
    let gap_x = size * 0.60;
    let gap_y = size * 0.35;
    let tags: Vec<Option<String>> = rows.iter().map(|r| row_tag_info(r).0).collect();
    let clean = strip_row_tags(rows);
    let row_boxes: Vec<TexBox> = clean
        .iter()
        .map(|row| {
            let mut out = TexBox::empty();
            for (i, cell) in row.iter().enumerate() {
                let b = measure_node(cell, size, display, m);
                if i > 0 {
                    out.w += gap_x;
                }
                out.w += b.w;
                out.above = out.above.max(b.above);
                out.below = out.below.max(b.below);
            }
            out
        })
        .collect();
    let content_w = row_boxes.iter().map(|b| b.w).fold(0.0f32, f32::max);
    let tag_w = tags
        .iter()
        .flatten()
        .map(|t| gap_x + run_width_pt(t, size * 0.85, m))
        .fold(0.0f32, f32::max);
    let total_w = content_w + tag_w;
    let total_h: f32 = row_boxes.iter().map(|b| b.height()).sum::<f32>()
        + gap_y * row_boxes.len().saturating_sub(1) as f32;
    (row_boxes, total_w, total_h, tags, content_w)
}

fn measure_stacked(
    rows: &[Vec<TexNode>],
    size: f32,
    display: bool,
    m: &FontMetrics,
) -> TexBox {
    let (_, total_w, total_h, _, _) = stacked_layout(rows, size, display, m);
    TexBox {
        w: total_w,
        above: total_h / 2.0,
        below: total_h / 2.0,
    }
}

/// Row alignment for `gathered` / `multline`: gathered centres every
/// row; multline puts the first row left, the last row right and
/// middle rows centred (a single row is centred).
fn stacked_align(multline: bool, i: usize, n: usize) -> char {
    if !multline || n <= 1 {
        'c'
    } else if i == 0 {
        'l'
    } else if i == n - 1 {
        'r'
    } else {
        'c'
    }
}

/// Parse a `\color` spec (colour name or `#rgb` / `#rrggbb`; xcolor
/// model forms were normalised to hex by the parser) into an `Rgb`.
/// Unknown names keep the ambient colour.
fn parse_color_spec(spec: &str, default: &Rgb) -> Rgb {
    let s = spec.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        let parse = |h: &str| u8::from_str_radix(h, 16).ok();
        let rgb = if hex.len() == 6 {
            match (parse(&hex[0..2]), parse(&hex[2..4]), parse(&hex[4..6])) {
                (Some(r), Some(g), Some(b)) => Some((r, g, b)),
                _ => None,
            }
        } else if hex.len() == 3 {
            let ch: Vec<char> = hex.chars().collect();
            match (
                parse(&format!("{}{}", ch[0], ch[0])),
                parse(&format!("{}{}", ch[1], ch[1])),
                parse(&format!("{}{}", ch[2], ch[2])),
            ) {
                (Some(r), Some(g), Some(b)) => Some((r, g, b)),
                _ => None,
            }
        } else {
            None
        };
        if let Some((r, g, b)) = rgb {
            return Rgb::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, None);
        }
        return default.clone();
    }
    let (r, g, b) = match s.as_str() {
        "black" => (0x00, 0x00, 0x00),
        "white" => (0xff, 0xff, 0xff),
        "red" => (0xcc, 0x00, 0x00),
        "green" => (0x00, 0x80, 0x00),
        "blue" => (0x00, 0x00, 0xcc),
        "orange" => (0xe6, 0x7e, 0x00),
        "purple" => (0x80, 0x00, 0x80),
        "magenta" => (0xcc, 0x00, 0xcc),
        "cyan" => (0x00, 0x99, 0x99),
        "yellow" => (0xcc, 0xaa, 0x00),
        "gray" | "grey" => (0x80, 0x80, 0x80),
        "brown" => (0x8b, 0x45, 0x13),
        "pink" => (0xe7, 0x5d, 0xa0),
        "teal" => (0x00, 0x80, 0x80),
        _ => return default.clone(),
    };
    Rgb::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, None)
}

/// Background colour for `\colorbox`: true CSS values (bright
/// yellow), unlike the darkened text palette in
/// [`parse_color_spec`] which keeps coloured *text* readable.
fn parse_bg_color_spec(spec: &str) -> Rgb {
    let (r, g, b) = match spec.trim().to_ascii_lowercase().as_str() {
        "yellow" => (0xff, 0xff, 0x00),
        "red" => (0xff, 0x00, 0x00),
        "blue" => (0x00, 0x00, 0xff),
        "cyan" => (0x00, 0xff, 0xff),
        "magenta" => (0xff, 0x00, 0xff),
        "lime" => (0x00, 0xff, 0x00),
        "orange" => (0xff, 0xa5, 0x00),
        "pink" => (0xff, 0xc0, 0xcb),
        _ => return parse_color_spec(spec, &Rgb::new(1.0, 1.0, 0.0, None)),
    };
    Rgb::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, None)
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Draw a whole document with its baseline at (`x_mm`, `baseline_y_mm`)
/// (PDF mm, y up). `size` is the font size in pt.
#[allow(clippy::too_many_arguments)]
pub fn draw_tex(
    layer: &PdfLayerReference,
    doc: &TexDoc,
    x_mm: f32,
    baseline_y_mm: f32,
    size: f32,
    display: bool,
    font: &IndirectFontRef,
    color: Rgb,
    metrics: &FontMetrics,
) {
    let mut cx = Ctx { layer, font, color, m: metrics };
    cx.draw_nodes(&doc.nodes, x_mm, baseline_y_mm, size, display);
}

struct Ctx<'a> {
    layer: &'a PdfLayerReference,
    font: &'a IndirectFontRef,
    color: Rgb,
    m: &'a FontMetrics,
}

impl<'a> Ctx<'a> {
    fn pt_mm(&self, pt: f32) -> f32 {
        pt * 0.3528
    }

    fn text(&self, s: &str, size: f32, x_mm: f32, baseline_y_mm: f32) {
        if s.is_empty() {
            return;
        }
        self.layer.set_fill_color(Color::Rgb(self.color.clone()));
        // Direct glyph writing (see pdf_svg::draw_text): printpdf's
        // use_text clones the whole font bytes on every call.
        crate::pdf_svg::draw_text(
            self.layer,
            &pdf_text(s, self.m),
            size,
            x_mm,
            baseline_y_mm,
            self.font,
            self.m,
            false,
            None,
        );
    }

    fn hline(&self, x_mm: f32, y_mm: f32, w_mm: f32, thick_pt: f32) {
        if w_mm <= 0.0 {
            return;
        }
        self.layer.set_outline_color(Color::Rgb(self.color.clone()));
        self.layer.set_outline_thickness(thick_pt);
        self.layer.add_line(Line {
            points: vec![
                (Point::new(Mm(x_mm), Mm(y_mm)), false),
                (Point::new(Mm(x_mm + w_mm), Mm(y_mm)), false),
            ],
            is_closed: false,
        });
    }

    fn vline(&self, x_mm: f32, y0_mm: f32, y1_mm: f32, thick_pt: f32) {
        if (y1_mm - y0_mm).abs() < 0.01 {
            return;
        }
        self.layer.set_outline_color(Color::Rgb(self.color.clone()));
        self.layer.set_outline_thickness(thick_pt);
        self.layer.add_line(Line {
            points: vec![
                (Point::new(Mm(x_mm), Mm(y0_mm)), false),
                (Point::new(Mm(x_mm), Mm(y1_mm)), false),
            ],
            is_closed: false,
        });
    }

    fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, thick_pt: f32) {
        self.layer.set_outline_color(Color::Rgb(self.color.clone()));
        self.layer.set_outline_thickness(thick_pt);
        self.layer.add_line(Line {
            points: vec![
                (Point::new(Mm(x0), Mm(y0)), false),
                (Point::new(Mm(x1), Mm(y1)), false),
            ],
            is_closed: false,
        });
    }

    /// Draw nodes left to right; returns the x (mm) just past the end.
    fn draw_nodes(
        &mut self,
        nodes: &[TexNode],
        mut x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        // Coalesce consecutive text/symbol nodes into one text run:
        // a long formula (`x+x+...`, thousands of one-char nodes)
        // otherwise issues one PDF text operation per character,
        // which dominates export time and bloats the file.
        let mut i = 0;
        while i < nodes.len() {
            if matches!(nodes[i], TexNode::Text(_) | TexNode::Symbol(_)) {
                let mut run = String::new();
                while i < nodes.len() {
                    match &nodes[i] {
                        TexNode::Text(t) | TexNode::Symbol(t) => {
                            run.push_str(t);
                            i += 1;
                        }
                        _ => break,
                    }
                }
                self.text(&run, size, x_mm, baseline_y_mm);
                x_mm += self.pt_mm(run_width_pt(&run, size, self.m));
                continue;
            }
            x_mm = self.draw_node(&nodes[i], x_mm, baseline_y_mm, size, display);
            i += 1;
        }
        x_mm
    }

    /// Draw one node; returns the x (mm) just past the end.
    #[allow(unreachable_patterns)]
    fn draw_node(
        &mut self,
        node: &TexNode,
        x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        let m = self.m;
        match node {
            TexNode::Text(s) | TexNode::Symbol(s) => {
                self.text(s, size, x_mm, baseline_y_mm);
                x_mm + self.pt_mm(run_width_pt(s, size, m))
            }
            TexNode::Group(nodes) => self.draw_nodes(nodes, x_mm, baseline_y_mm, size, display),
            TexNode::Sup { base, sup } => {
                let x1 = self.draw_node(base, x_mm, baseline_y_mm, size, display);
                self.draw_node(sup, x1, baseline_y_mm + self.pt_mm(size * 0.45), size * 0.7, display)
            }
            TexNode::Sub { base, sub } => {
                let x1 = self.draw_node(base, x_mm, baseline_y_mm, size, display);
                self.draw_node(sub, x1, baseline_y_mm - self.pt_mm(size * 0.25), size * 0.7, display)
            }
            TexNode::SupSub { base, sup, sub } => {
                let x1 = self.draw_node(base, x_mm, baseline_y_mm, size, display);
                let sw = measure_node(sup, size * 0.7, display, m);
                let uw = measure_node(sub, size * 0.7, display, m);
                self.draw_node(sup, x1, baseline_y_mm + self.pt_mm(size * 0.45), size * 0.7, display);
                self.draw_node(sub, x1, baseline_y_mm - self.pt_mm(size * 0.25), size * 0.7, display);
                x1 + self.pt_mm(sw.w.max(uw.w))
            }
            TexNode::Frac { num, den, display: dfrac } => {
                let fs = if *dfrac { size * 0.9 } else { size * 0.7 };
                let b = measure_node(node, size, display, m);
                let n = measure_node(num, fs, display, m);
                let d = measure_node(den, fs, display, m);
                let gap = size * 0.10;
                let bar = (size * 0.045).max(0.5);
                // Bar centre sits `n.height() + gap` above the baseline.
                let bar_y = baseline_y_mm + self.pt_mm(n.height() + gap);
                // Numerator bottom sits `gap` above the bar top; denominator
                // top sits `gap` below the bar bottom.
                let num_base = bar_y + self.pt_mm(gap + bar / 2.0 + n.below);
                let den_base = bar_y - self.pt_mm(gap + bar / 2.0 + d.above);
                let nx = x_mm + self.pt_mm((b.w - n.w) / 2.0);
                let dx = x_mm + self.pt_mm((b.w - d.w) / 2.0);
                self.draw_node(num, nx, num_base, fs, display);
                self.draw_node(den, dx, den_base, fs, display);
                self.hline(x_mm, bar_y, self.pt_mm(b.w), bar);
                x_mm + self.pt_mm(b.w)
            }
            TexNode::Sqrt { radicand, index } => {
                let b = measure_node(node, size, display, m);
                let r = measure_node(radicand, size, display, m);
                let sign_w = run_width_pt("\u{221A}", size, m);
                // Radical sign glyph, then a vinculum over the radicand.
                self.text("\u{221A}", size, x_mm, baseline_y_mm);
                let rx = x_mm + self.pt_mm(sign_w);
                let ix = match index {
                    Some(i) => {
                        let iw = measure_node(i, size * 0.6, display, m);
                        self.draw_node(i, x_mm + self.pt_mm(sign_w * 0.35), baseline_y_mm + self.pt_mm(size * 0.35), size * 0.6, display);
                        self.pt_mm(iw.w * 0.7)
                    }
                    None => 0.0,
                };
                let rx = rx + ix;
                self.draw_node(radicand, rx, baseline_y_mm, size, display);
                let vin_y = baseline_y_mm + self.pt_mm(r.above + size * 0.05);
                self.hline(
                    x_mm + self.pt_mm(sign_w * 0.85) + ix,
                    vin_y,
                    self.pt_mm(r.w + size * 0.08),
                    (size * 0.04).max(0.5),
                );
                x_mm + self.pt_mm(b.w)
            }
            TexNode::SumLike { op, lower, upper } => {
                self.draw_sumlike(*op, lower, upper, x_mm, baseline_y_mm, size, display)
            }
            TexNode::Matrix { rows, kind } => {
                self.draw_matrix(rows, *kind, x_mm, baseline_y_mm, size, display)
            }
            TexNode::Align { rows, numbered, start } => {
                let labels = align_row_labels(rows, *numbered, *start);
                let clean = strip_row_tags(rows);
                let ncols = clean.iter().map(|r| r.len()).max().unwrap_or(0);
                let aligns: Vec<char> = (0..ncols)
                    .map(|i| if i % 2 == 0 { 'r' } else { 'l' })
                    .collect();
                self.draw_aligned(&clean, &aligns, &labels, false, &[], &[], x_mm, baseline_y_mm, size, display)
            }
            TexNode::Array { rows, aligns, rules, widths } => {
                self.draw_aligned(rows, aligns, &[], false, rules, widths, x_mm, baseline_y_mm, size, display)
            }
            TexNode::Cases { rows } => {
                let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
                let aligns = vec!['l'; ncols];
                self.draw_aligned(rows, &aligns, &[], true, &[], &[], x_mm, baseline_y_mm, size, display)
            }
            TexNode::Gathered { rows } => {
                self.draw_stacked(rows, false, x_mm, baseline_y_mm, size, display)
            }
            TexNode::Multline { rows } => {
                self.draw_stacked(rows, true, x_mm, baseline_y_mm, size, display)
            }
            TexNode::OperatorName(name) => {
                self.text(name, size, x_mm, baseline_y_mm);
                x_mm + self.pt_mm(run_width_pt(name, size, m))
            }
            TexNode::DisplayStyle { inner, display: d } => {
                let s = if *d { size * 1.15 } else { size };
                let b = measure_node(inner, s, display, m);
                self.draw_node(inner, x_mm, baseline_y_mm, s, display);
                x_mm + self.pt_mm(b.w)
            }
            TexNode::Color { color, inner } => {
                let saved = self.color.clone();
                self.color = parse_color_spec(color, &saved);
                let x1 = self.draw_node(inner, x_mm, baseline_y_mm, size, display);
                self.color = saved;
                x1
            }
            TexNode::Label(_) => x_mm,
            TexNode::Boxed { inner } => {
                let b = measure_node(node, size, display, m);
                let pad = size * 0.30;
                let x1 = self.draw_node(inner, x_mm + self.pt_mm(pad), baseline_y_mm, size, display);
                let top = baseline_y_mm + self.pt_mm(b.above);
                let bot = baseline_y_mm - self.pt_mm(b.below);
                let w_mm = self.pt_mm(b.w);
                let thick = (size * 0.045).max(0.5);
                self.hline(x_mm, top, w_mm, thick);
                self.hline(x_mm, bot, w_mm, thick);
                self.vline(x_mm, bot, top, thick);
                self.vline(x_mm + w_mm, bot, top, thick);
                let _ = x1;
                x_mm + w_mm
            }
            TexNode::ColorBox { bg, frame, inner } => {
                let b = measure_node(node, size, display, m);
                let pad = size * 0.30;
                let top = baseline_y_mm + self.pt_mm(b.above);
                let bot = baseline_y_mm - self.pt_mm(b.below);
                let w_mm = self.pt_mm(b.w);
                // Background fill first, then the frame (fcolorbox),
                // then the content in a contrasting colour so
                // \colorbox{yellow}{x} is black-on-yellow.
                let bg_rgb = parse_bg_color_spec(bg);
                self.layer.set_fill_color(Color::Rgb(bg_rgb.clone()));
                let rect = printpdf::Rect::new(
                    Mm(x_mm),
                    Mm(bot),
                    Mm(x_mm + w_mm),
                    Mm(top),
                );
                match frame {
                    Some(frame) => {
                        let frame_rgb = parse_color_spec(frame, &self.color);
                        self.layer.set_outline_color(Color::Rgb(frame_rgb));
                        self.layer
                            .set_outline_thickness((size * 0.045).max(0.5));
                        self.layer
                            .add_rect(rect.with_mode(printpdf::path::PaintMode::FillStroke));
                    }
                    None => {
                        self.layer
                            .add_rect(rect.with_mode(printpdf::path::PaintMode::Fill));
                    }
                }
                let luminance =
                    0.2126 * bg_rgb.r + 0.7152 * bg_rgb.g + 0.0722 * bg_rgb.b;
                let saved = self.color.clone();
                self.color = if luminance > 0.45 {
                    Rgb::new(0.0, 0.0, 0.0, None)
                } else {
                    Rgb::new(1.0, 1.0, 1.0, None)
                };
                self.draw_node(inner, x_mm + self.pt_mm(pad), baseline_y_mm, size, display);
                self.color = saved;
                x_mm + w_mm
            }
            TexNode::Binom { left, right } => {
                let b = measure_node(node, size, display, m);
                let l = measure_node(left, size * 0.7, display, m);
                let r = measure_node(right, size * 0.7, display, m);
                let gap = size * 0.08;
                let pw = delim_width_pt('(', b.height(), size, m);
                let paren_size = (b.height() * 0.95).max(size);
                // Left sits in the top half, right in the bottom half;
                // each keeps `gap` clear of the vertical centre.
                let mid = baseline_y_mm + self.pt_mm((b.above - b.below) / 2.0);
                let l_base = mid + self.pt_mm(gap + l.below);
                let r_base = mid - self.pt_mm(gap + r.above);
                let lx = x_mm + self.pt_mm(pw + (b.w - 2.0 * pw - l.w) / 2.0);
                let rx = x_mm + self.pt_mm(pw + (b.w - 2.0 * pw - r.w) / 2.0);
                self.draw_node(left, lx, l_base, size * 0.7, display);
                self.draw_node(right, rx, r_base, size * 0.7, display);
                let gy = baseline_y_mm - self.pt_mm(b.below) + self.pt_mm(paren_size * 0.28);
                self.text("(", paren_size, x_mm, gy);
                self.text(")", paren_size, x_mm + self.pt_mm(b.w - pw), gy);
                x_mm + self.pt_mm(b.w)
            }
            TexNode::Delimited { left, inner, right } => {
                let b = measure_node(node, size, display, m);
                let mut cx = x_mm;
                if let Some(d) = left {
                    cx = self.draw_delim(*d, cx, baseline_y_mm, b.above, b.below, size);
                }
                let x1 = self.draw_node(inner, cx, baseline_y_mm, size, display);
                let mut cx = x1;
                if let Some(d) = right {
                    cx = self.draw_delim(*d, cx, baseline_y_mm, b.above, b.below, size);
                }
                let _ = cx;
                x_mm + self.pt_mm(b.w)
            }
            TexNode::Space(em) => x_mm + self.pt_mm(em * size),
            TexNode::Accent { accent, base } => {
                let b = measure_node(base, size, display, m);
                let x1 = self.draw_node(base, x_mm, baseline_y_mm, size, display);
                let bw = self.pt_mm(b.w);
                if accent.is_line() {
                    // Lines, under/over braces and brackets: a rule
                    // spanning the base, above or below it.
                    let y = if accent.is_under() {
                        baseline_y_mm - self.pt_mm(b.below + size * 0.10)
                    } else {
                        baseline_y_mm + self.pt_mm(b.above + size * 0.06)
                    };
                    self.hline(x_mm, y, bw, (size * 0.04).max(0.5));
                } else {
                    let mark = accent.mark();
                    let mw = self.pt_mm(run_width_pt(mark, size * 0.7, m));
                    let y = if accent.is_under() {
                        baseline_y_mm - self.pt_mm(b.below + size * 0.28)
                    } else {
                        baseline_y_mm + self.pt_mm(b.above + size * 0.10)
                    };
                    self.text(mark, size * 0.7, x_mm + (bw - mw) / 2.0, y);
                }
                x1
            }
            TexNode::Stack { top, base, bottom } => {
                let b = measure_node(node, size, display, m);
                let base_b = measure_node(base, size, display, m);
                let gap = size * 0.08;
                let bx = x_mm + self.pt_mm((b.w - base_b.w) / 2.0);
                self.draw_node(base, bx, baseline_y_mm, size, display);
                if let Some(t) = top {
                    let tb = measure_node(t, size * 0.7, display, m);
                    let tx = x_mm + self.pt_mm((b.w - tb.w) / 2.0);
                    let ty = baseline_y_mm
                        + self.pt_mm(base_b.above + gap + tb.below);
                    self.draw_node(t, tx, ty, size * 0.7, display);
                }
                if let Some(u) = bottom {
                    let ub = measure_node(u, size * 0.7, display, m);
                    let ux = x_mm + self.pt_mm((b.w - ub.w) / 2.0);
                    let uy = baseline_y_mm
                        - self.pt_mm(base_b.below + gap + ub.above);
                    self.draw_node(u, ux, uy, size * 0.7, display);
                }
                x_mm + self.pt_mm(b.w)
            }
            TexNode::Style { inner, .. } => self.draw_node(inner, x_mm, baseline_y_mm, size, display),
            TexNode::Sized { inner, scale } => {
                self.draw_node(inner, x_mm, baseline_y_mm, size * scale, display)
            }
            TexNode::Cancel { inner, kind } => {
                let b = measure_node(inner, size, display, m);
                let x1 = self.draw_node(inner, x_mm, baseline_y_mm, size, display);
                let top = baseline_y_mm + self.pt_mm(b.above);
                let bot = baseline_y_mm - self.pt_mm(b.below);
                let thick = (size * 0.045).max(0.5);
                match kind {
                    CancelKind::Up | CancelKind::Cross => {
                        self.line(x_mm, bot, x1, top, thick);
                    }
                    _ => {}
                }
                match kind {
                    CancelKind::Down | CancelKind::Cross => {
                        self.line(x_mm, top, x1, bot, thick);
                    }
                    CancelKind::Strike => {
                        let ym = baseline_y_mm + self.pt_mm(size * 0.22);
                        self.line(x_mm, ym, x1, ym, thick);
                    }
                    _ => {}
                }
                x1
            }
            TexNode::Tag(tag) => {
                let text = format!("  {}", tag);
                self.text(&text, size * 0.9, x_mm, baseline_y_mm);
                x_mm + self.pt_mm(run_width_pt(&text, size * 0.9, m))
            }
            TexNode::NoTag => x_mm,
            // Future variants: plain-text fallback (see module docs).
            _ => {
                let plain = openmd_markdown::tex::tex_to_plain(&TexDoc {
                    nodes: vec![node.clone()],
                });
                self.text(&plain, size, x_mm, baseline_y_mm);
                x_mm + self.pt_mm(run_width_pt(&plain, size, m))
            }
        }
    }

    /// Draw one delimiter glyph (`(`, `[`, `{`, `|`, ...) scaled to the
    /// box height. Returns the x just past it.
    fn draw_delim(
        &mut self,
        d: char,
        x_mm: f32,
        baseline_y_mm: f32,
        above: f32,
        below: f32,
        size: f32,
    ) -> f32 {
        let total = above + below;
        if d == '|' {
            let y0 = baseline_y_mm - self.pt_mm(below);
            let y1 = baseline_y_mm + self.pt_mm(above);
            self.vline(x_mm + self.pt_mm(size * 0.05), y0, y1, (size * 0.045).max(0.5));
            return x_mm + self.pt_mm(delim_width_pt('|', total, size, self.m));
        }
        if d == '.' {
            return x_mm;
        }
        let fs = (total * 0.95).max(size);
        // Place the glyph baseline so the glyph roughly spans the box.
        let gy = baseline_y_mm - self.pt_mm(below) + self.pt_mm(fs * 0.28);
        self.text(&d.to_string(), fs, x_mm, gy);
        x_mm + self.pt_mm(delim_width_pt(d, total, size, self.m))
    }

    fn draw_sumlike(
        &mut self,
        op: SumOp,
        lower: &Option<Box<TexNode>>,
        upper: &Option<Box<TexNode>>,
        x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        let m = self.m;
        let b = measure_node(
            &TexNode::SumLike { op, lower: lower.clone(), upper: upper.clone() },
            size,
            display,
            m,
        );
        let op_text = op.glyph();
        let op_size = if op.is_word() { size } else { size * 1.15 };
        let op_w = self.pt_mm(sum_op_width(op, size, m));
        if display && !op.is_integral() {
            // Operator centred in the box.
            let ox = x_mm + self.pt_mm((b.w - sum_op_width(op, size, m)) / 2.0);
            self.text(op_text, op_size, ox, baseline_y_mm - self.pt_mm(size * 0.08));
            if let Some(u) = upper {
                let ub = measure_node(u, size * 0.7, display, m);
                let ux = x_mm + self.pt_mm((b.w - ub.w) / 2.0);
                let uy = baseline_y_mm + self.pt_mm(b.above - ub.above);
                self.draw_node(u, ux, uy, size * 0.7, display);
            }
            if let Some(l) = lower {
                let lb = measure_node(l, size * 0.7, display, m);
                let lx = x_mm + self.pt_mm((b.w - lb.w) / 2.0);
                let ly = baseline_y_mm - self.pt_mm(b.below - lb.below);
                self.draw_node(l, lx, ly, size * 0.7, display);
            }
            x_mm + self.pt_mm(b.w)
        } else {
            // Inline: operator, limits as sub/superscripts to the
            // right, both starting at the same x.
            self.text(op_text, op_size, x_mm, baseline_y_mm);
            let x1 = x_mm + op_w;
            let mut x_end = x1;
            if let Some(u) = upper {
                let ux = self.draw_node(u, x1, baseline_y_mm + self.pt_mm(size * 0.45), size * 0.7, display);
                x_end = x_end.max(ux);
            }
            if let Some(l) = lower {
                let lx = self.draw_node(l, x1, baseline_y_mm - self.pt_mm(size * 0.25), size * 0.7, display);
                x_end = x_end.max(lx);
            }
            x_end
        }
    }

    fn draw_matrix(
        &mut self,
        rows: &[Vec<TexNode>],
        kind: MatrixKind,
        x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        let m = self.m;
        let b = measure_matrix(rows, kind, size, display, m);
        let (col_w, _row_h) = grid_metrics(rows, size, display, m);
        let gap_x = size * 0.55;
        let gap_y = size * 0.30;
        let bracket_w = match kind {
            MatrixKind::Plain => 0.0,
            MatrixKind::VBar => delim_width_pt('|', b.height(), size, m),
            MatrixKind::Paren => delim_width_pt('(', b.height(), size, m),
            MatrixKind::Bracket => delim_width_pt('[', b.height(), size, m),
        };
        let inner_x = x_mm + self.pt_mm(bracket_w + size * 0.10);
        let top_y = baseline_y_mm + self.pt_mm(b.above);
        // Cell baselines: first row baseline is `above` of the first row
        // below the top edge (plus the top padding).
        let mut row_y = top_y - self.pt_mm(size * 0.10);
        for row in rows {
            let row_above = row
                .iter()
                .map(|c| measure_node(c, size, display, m).above)
                .fold(0.0f32, f32::max);
            let row_below = row
                .iter()
                .map(|c| measure_node(c, size, display, m).below)
                .fold(0.0f32, f32::max);
            let base_y = row_y - self.pt_mm(row_above);
            let mut cx = inner_x;
            for (ci, cell) in row.iter().enumerate() {
                let cb = measure_node(cell, size, display, m);
                let cell_x = cx + self.pt_mm((col_w[ci] - cb.w) / 2.0);
                self.draw_node(cell, cell_x, base_y, size, display);
                cx += self.pt_mm(col_w[ci] + gap_x);
            }
            row_y -= self.pt_mm(row_above + row_below + gap_y);
        }
        // Brackets.
        let bot_y = baseline_y_mm - self.pt_mm(b.below);
        match kind {
            MatrixKind::Plain => {}
            MatrixKind::VBar => {
                self.vline(x_mm + self.pt_mm(size * 0.05), bot_y, top_y, (size * 0.045).max(0.5));
                self.vline(
                    x_mm + self.pt_mm(b.w - size * 0.05),
                    bot_y,
                    top_y,
                    (size * 0.045).max(0.5),
                );
            }
            MatrixKind::Paren => {
                self.draw_delim('(', x_mm, baseline_y_mm, b.above, b.below, size);
                self.draw_delim(')', x_mm + self.pt_mm(b.w - bracket_w), baseline_y_mm, b.above, b.below, size);
            }
            MatrixKind::Bracket => {
                self.draw_delim('[', x_mm, baseline_y_mm, b.above, b.below, size);
                self.draw_delim(']', x_mm + self.pt_mm(b.w - bracket_w), baseline_y_mm, b.above, b.below, size);
            }
        }
        x_mm + self.pt_mm(b.w)
    }

    /// Draw an `align` / `array` / `cases` grid centred on the baseline.
    #[allow(clippy::too_many_arguments)]
    fn draw_aligned(
        &mut self,
        rows: &[Vec<TexNode>],
        aligns: &[char],
        labels: &[Option<String>],
        brace: bool,
        rules: &[u8],
        widths: &[Option<f32>],
        x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        let m = self.m;
        let l = aligned_layout(rows, labels, brace, rules, widths, size, display, m);
        let cell_size = size * 0.95;
        let top_y = baseline_y_mm + self.pt_mm(l.total_h / 2.0);
        let bot_y = baseline_y_mm - self.pt_mm(l.total_h / 2.0);
        // Column start positions (pt offsets from x_mm).
        let mut col_x: Vec<f32> = Vec::new();
        {
            let mut x = l.brace_w + l.left_pad;
            for cw in &l.col_w {
                col_x.push(x);
                x += cw + l.gap_x;
            }
        }
        let mut row_y = top_y;
        for (ri, row) in rows.iter().enumerate() {
            let (row_above, row_below) = l.row_h[ri];
            let base_y = row_y - self.pt_mm(row_above);
            for (ci, cell) in row.iter().enumerate() {
                let cb = measure_node(cell, cell_size, display, m);
                let cw = l.col_w.get(ci).copied().unwrap_or(cb.w);
                let align = aligns.get(ci).copied().unwrap_or('c');
                let off = match align {
                    'l' => 0.0,
                    'r' => cw - cb.w,
                    _ => (cw - cb.w) / 2.0,
                };
                let cell_x = x_mm + self.pt_mm(col_x.get(ci).copied().unwrap_or(0.0) + off);
                self.draw_node(cell, cell_x, base_y, cell_size, display);
            }
            if let Some(label) = labels.get(ri).and_then(|l| l.as_ref()) {
                let lw = run_width_pt(label, size * 0.85, m);
                let lx = x_mm + self.pt_mm(l.total_w - lw);
                self.text(label, size * 0.85, lx, base_y);
            }
            row_y -= self.pt_mm(row_above + row_below + l.gap_y);
        }
        if brace {
            let fs = (l.total_h * 0.95).max(size);
            let gy = bot_y + self.pt_mm(fs * 0.28);
            self.text("{", fs, x_mm, gy);
        }
        // `array` vertical rules. A double rule draws two lines
        // 0.18 em apart, centred in the column gap / outer padding.
        for (i, &count) in rules.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let cx_pt = if i == 0 {
                l.brace_w + l.left_pad / 2.0
            } else if i < col_x.len() {
                col_x[i] - l.gap_x / 2.0
            } else {
                l.total_w - l.num_w - size * 0.20
            };
            for k in 0..count {
                let off = (k as f32 - (count as f32 - 1.0) / 2.0) * size * 0.18;
                self.vline(
                    x_mm + self.pt_mm(cx_pt + off),
                    bot_y,
                    top_y,
                    (size * 0.045).max(0.5),
                );
            }
        }
        x_mm + self.pt_mm(l.total_w)
    }

    /// Draw `gathered` / `multline` rows centred on the baseline, each
    /// row aligned within the widest row (see [`stacked_align`]).
    fn draw_stacked(
        &mut self,
        rows: &[Vec<TexNode>],
        multline: bool,
        x_mm: f32,
        baseline_y_mm: f32,
        size: f32,
        display: bool,
    ) -> f32 {
        let m = self.m;
        let (row_boxes, total_w, total_h, tags, content_w) =
            stacked_layout(rows, size, display, m);
        let clean = strip_row_tags(rows);
        let gap_x = size * 0.60;
        let gap_y = size * 0.35;
        let mut row_top = baseline_y_mm + self.pt_mm(total_h / 2.0);
        for (i, row) in clean.iter().enumerate() {
            let rb = row_boxes[i];
            let off = match stacked_align(multline, i, clean.len()) {
                'l' => 0.0,
                'r' => content_w - rb.w,
                _ => (content_w - rb.w) / 2.0,
            };
            let base_y = row_top - self.pt_mm(rb.above);
            let mut cx = x_mm + self.pt_mm(off);
            for (ci, cell) in row.iter().enumerate() {
                if ci > 0 {
                    cx += self.pt_mm(gap_x);
                }
                cx = self.draw_node(cell, cx, base_y, size, display);
            }
            if let Some(tag) = tags.get(i).and_then(|t| t.as_ref()) {
                let lw = run_width_pt(tag, size * 0.85, m);
                let lx = x_mm + self.pt_mm(total_w - lw);
                self.text(tag, size * 0.85, lx, base_y);
            }
            row_top -= self.pt_mm(rb.height() + gap_y);
        }
        x_mm + self.pt_mm(total_w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmd_markdown::tex::parse_tex;

    fn doc(src: &str) -> TexDoc {
        parse_tex(src).expect("parse tex")
    }

    fn m() -> FontMetrics {
        FontMetrics::fallback()
    }

    #[test]
    fn measure_plain_text() {
        let b = measure_tex(&doc("x + y"), 12.0, false, &m());
        assert!(b.w > 0.0);
        assert!(b.above > 0.0 && b.below > 0.0);
    }

    #[test]
    fn frac_is_wider_than_parts_and_has_bar_room() {
        let b = measure_tex(&doc(r"\frac{a+b}{c}"), 12.0, false, &m());
        let n = measure_tex(&doc("a+b"), 12.0 * 0.7, false, &m());
        assert!(b.w >= n.w);
        assert!(b.above > 12.0 * 0.5);
        assert!(b.below > 12.0 * 0.5);
    }

    #[test]
    fn sqrt_and_superscript_measure() {
        let s = measure_tex(&doc(r"\sqrt{x^2 + 1}"), 12.0, false, &m());
        let x = measure_tex(&doc("x"), 12.0, false, &m());
        assert!(s.w > x.w);
        let sup = measure_tex(&doc("x^2"), 12.0, false, &m());
        assert!(sup.above > x.above);
    }

    #[test]
    fn sum_display_limits_stack() {
        let d = measure_tex(&doc(r"\sum_{i=1}^{n} x_i"), 12.0, true, &m());
        let inline = measure_tex(&doc(r"\sum_{i=1}^{n} x_i"), 12.0, false, &m());
        assert!(d.above > inline.above, "display limits stack above");
        assert!(d.below > inline.below, "display limits stack below");
    }

    #[test]
    fn matrix_measures_brackets() {
        let mm = measure_tex(&doc(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"), 12.0, false, &m());
        let plain = measure_tex(&doc(r"\begin{matrix} a & b \\ c & d \end{matrix}"), 12.0, false, &m());
        assert!(mm.w > plain.w, "paren matrix is wider than plain");
        assert!(mm.above > 12.0);
    }

    #[test]
    fn aligned_array_cases_measure() {
        // Outer rules reserve padding, so a ruled array is wider.
        let ruled = measure_tex(&doc(r"\begin{array}{|c|c|} a & b \\ c & d \end{array}"), 12.0, true, &m());
        let plain = measure_tex(&doc(r"\begin{array}{cc} a & b \\ c & d \end{array}"), 12.0, true, &m());
        assert!(ruled.w > plain.w, "ruled {ruled:?} vs plain {plain:?}");
        assert!(ruled.above > 12.0);
        // Numbered align is wider than align*.
        let num = measure_tex(&doc(r"\begin{align} x &= 1 \\ y &= 2 \end{align}"), 12.0, true, &m());
        let star = measure_tex(&doc(r"\begin{align*} x &= 1 \\ y &= 2 \end{align*}"), 12.0, true, &m());
        assert!(num.w > star.w);
        // Cases brace adds width.
        let cases = measure_tex(&doc(r"\begin{cases} x & a \\ y & b \end{cases}"), 12.0, true, &m());
        assert!(cases.w > 0.0 && cases.above > 12.0);
        // Color / boxed / operatorname / label measure sanely.
        let c = measure_tex(&doc(r"\color{rgb}{1,0,0}{x}"), 12.0, false, &m());
        let x = measure_tex(&doc("x"), 12.0, false, &m());
        assert!((c.w - x.w).abs() < 0.01);
        let boxed = measure_tex(&doc(r"\boxed{x}"), 12.0, false, &m());
        assert!(boxed.w > x.w && boxed.above > x.above);
        let label = measure_tex(&doc(r"x \label{eq:1}"), 12.0, false, &m());
        assert!((label.w - x.w).abs() < 0.01);
    }

    #[test]
    fn real_glyph_widths_beat_estimate() {
        // With the embedded CJK font's real advances, "WW" is much wider
        // than "ii" — the old 0.55 em estimate made them equal.
        let metrics = FontMetrics::from_bytes(crate::export::EMBEDDED_CJK_FONT.to_vec());
        if metrics.is_fallback() {
            return; // font bytes unparseable in this environment
        }
        let wide = measure_tex(&doc("WW"), 12.0, false, &metrics);
        let narrow = measure_tex(&doc("ii"), 12.0, false, &metrics);
        assert!(
            wide.w > narrow.w * 1.5,
            "WW {} pt vs ii {} pt at 12 pt",
            wide.w,
            narrow.w
        );
    }

    #[test]
    fn gathered_multline_measure_and_draw() {
        // Constructed directly so the test does not depend on the
        // parser accepting the environments yet. Rows are cell lists.
        let cell = |s: &str| vec![TexNode::Text(s.to_string())];
        let rows = vec![cell("a"), cell("longer"), cell("b")];
        let gathered = TexNode::Gathered { rows: rows.clone() };
        let multline = TexNode::Multline { rows };
        let g = measure_node(&gathered, 12.0, true, &m());
        let ml = measure_node(&multline, 12.0, true, &m());
        // Width is the widest row; three rows stack taller than one.
        let widest = measure_tex(&doc("longer"), 12.0, true, &m());
        assert!((g.w - widest.w).abs() < 0.01, "gathered {g:?} vs {widest:?}");
        assert!((ml.w - g.w).abs() < 0.01);
        assert!(g.height() > widest.height() * 2.5, "stacked height {g:?}");
        assert!((g.above - g.below).abs() < 0.01, "centred on baseline");
        // Alignment rule: gathered all centre; multline l/c/r, single c.
        assert_eq!(stacked_align(false, 0, 3), 'c');
        assert_eq!(stacked_align(true, 0, 3), 'l');
        assert_eq!(stacked_align(true, 1, 3), 'c');
        assert_eq!(stacked_align(true, 2, 3), 'r');
        assert_eq!(stacked_align(true, 0, 1), 'c');
        // Drawing both produces a non-empty PDF.
        let (pdf, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = pdf.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = pdf.get_page(page).get_layer(layer);
        for node in [gathered, multline] {
            let d = TexDoc { nodes: vec![node] };
            draw_tex(
                &layer_ref,
                &d,
                20.0,
                250.0,
                12.0,
                true,
                &font,
                Rgb::new(0.0, 0.0, 0.0, None),
                &m(),
            );
        }
        let mut buf = Vec::new();
        pdf.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }

    #[test]
    fn draw_tex_produces_pdf_bytes() {
        let (pdf, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = pdf.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = pdf.get_page(page).get_layer(layer);
        let color = Rgb::new(0.0, 0.0, 0.0, None);
        let metrics = m();
        for src in [
            r"\frac{a+b}{c}",
            r"\sqrt{x^2+1}",
            r"\sum_{i=1}^{n} i^2",
            r"\int_0^1 f(x)\,dx",
            r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}",
            r"\binom{n}{k} x^{n-k}",
            r"\left( \frac{1}{2} \right)",
            r"\begin{array}{|c|c||r|} a & b & 1 \\ c & d & 2 \end{array}",
            r"\begin{align} x &= 1 \\ y &= 2 \end{align}",
            r"\begin{cases} x & a > 0 \\ -x & a < 0 \end{cases}",
            r"\color{rgb}{1,0,0}{\boxed{E = mc^2}}",
            r"\colorbox{yellow}{x+y} \fcolorbox{red}{yellow}{z}",
            r"\langle x \rangle \bigcup_i A_i \implies f \mapsto x \lfloor x \rfloor",
            r"\operatorname{lcm}(a,b) \label{eq:1}",
        ] {
            let d = doc(src);
            let b = measure_tex(&d, 12.0, true, &metrics);
            assert!(b.w > 0.0, "{src}");
            draw_tex(&layer_ref, &d, 20.0, 250.0, 12.0, true, &font, color.clone(), &metrics);
        }
        let mut buf = Vec::new();
        pdf.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }
    #[test]
    fn every_tex_symbol_is_covered_or_has_fallback() {
        // Systematic coverage: extract every non-ASCII glyph the
        // TeX parser can emit (symbol/Greek tables, SumOp glyphs,
        // accent marks, delimiters, script maps) straight from
        // tex.rs source, and require each to either exist in the
        // embedded subset's cmap or map through pdf_glyph_fallback
        // to glyphs that do. A new symbol added to tex.rs without
        // a fallback fails here instead of rendering blank in PDF.
        let src = include_str!("../../openmd-markdown/src/tex.rs");
        let src = src.split("#[cfg(test)]").next().unwrap();
        let mut glyphs = std::collections::BTreeSet::new();
        for chunk in src.split("=>").skip(1) {
            let chunk = chunk.trim_start();
            if let Some(rest) = chunk.strip_prefix('"') {
                let mut escaped = false;
                for c in rest.chars() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    match c {
                        '\\' => escaped = true,
                        '"' => break,
                        c if !c.is_ascii() => {
                            glyphs.insert(c);
                        }
                        _ => {}
                    }
                }
            } else if let Some(rest) = chunk.strip_prefix('\'') {
                if let Some(c) = rest.chars().next() {
                    if !c.is_ascii() {
                        glyphs.insert(c);
                    }
                }
            }
        }
        // Delimiters / accent marks that are not `=>` literals.
        for c in "⟨⟩⌊⌋⌈⌉⟦⟧ˇ˘˚˙".chars() {
            glyphs.insert(c);
        }
        assert!(glyphs.len() > 200, "only {} glyphs extracted", glyphs.len());
        let metrics =
            FontMetrics::from_bytes(crate::export::EMBEDDED_CJK_FONT.to_vec());
        assert!(!metrics.is_fallback());
        let mut uncovered = Vec::new();
        for c in &glyphs {
            if metrics.has_glyph(*c) {
                continue;
            }
            match pdf_glyph_fallback(*c) {
                Some(fallback)
                    if fallback.chars().all(|f| metrics.has_glyph(f)) => {}
                _ => uncovered.push(*c),
            }
        }
        assert!(
            uncovered.is_empty(),
            "tex symbols with no PDF glyph or fallback: {uncovered:?}"
        );
        // The review's named examples map to covered approximations.
        for (src, want) in [
            ("⟨x⟩", "〈x〉"),
            ("⋃⋂⨁⨂", "∪∩⊕⊗"),
            ("⟹⟺↦", "⇒⇔∣→"),
            ("⌊x⌋⌈x⌉⟦x⟧", "［x］「x」［x］"),
        ] {
            assert_eq!(pdf_text(src, &metrics), want, "{src}");
        }
        // (\square itself is a legitimate glyph in the set, so
        // exclude it before checking for placeholder fall-through.)
        let all: String = glyphs.iter().filter(|c| **c != '□').collect();
        assert!(
            !pdf_text(&all, &metrics).contains('□'),
            "a known tex symbol fell through to the placeholder"
        );
    }

}
