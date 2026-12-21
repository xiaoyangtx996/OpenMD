//! TeX subset rendering on egui's painter.
//!
//! Lays out a `TexDoc` (from `openmd_markdown::tex`) as a tree of boxes and
//! draws it with `Painter::text` / `line_segment`. This is our own small
//! implementation: fractions, roots, super/subscripts, sum-like operators,
//! matrices, delimiters and accents. Unknown commands degrade to a
//! visible placeholder in the parser; only structural errors fail the
//! parse, and then the caller falls back to showing the literal source.

use egui::{Align2, Color32, FontFamily, FontId, Painter, Pos2, Ui, Vec2};
use openmd_markdown::tex::{
    CancelKind, MatrixKind, TexDoc, TexNode, align_row_labels, parse_tex, row_tag_info,
    strip_row_tags,
};

/// One laid-out box: total size plus the distance from its top edge to its
/// baseline (used to align mixed-height boxes in a row).
struct TBox {
    w: f32,
    h: f32,
    baseline: f32,
    kind: TKind,
}

enum TKind {
    Text { text: String, size: f32 },
    Row(Vec<(f32, TBox)>),
    Frac { num: Box<TBox>, den: Box<TBox>, bar_y: f32 },
    Sqrt { inner: Box<TBox>, index: Option<Box<TBox>> },
    SupSub { base: Box<TBox>, sup: Option<Box<TBox>>, sub: Option<Box<TBox>>, sup_y: f32, sub_y: f32 },
    Op { lower: Option<Box<TBox>>, upper: Option<Box<TBox>>, op_box: Box<TBox> },
    Matrix { cells: Vec<Vec<TBox>>, col_w: Vec<f32>, row_h: Vec<f32>, row_base: Vec<f32>, kind: MatrixKind },
    Delim { left: Option<char>, inner: Box<TBox>, right: Option<char> },
    Space,
    /// `align` / `array` / `cases` rows. `aligns[i]` is the alignment of
    /// column `i` (`l` / `c` / `r`); `row_labels[i]` is the right-aligned
    /// equation number / `\tag` for row `i`, when present.
    Aligned {
        rows: Vec<Vec<TBox>>,
        col_w: Vec<f32>,
        row_h: Vec<f32>,
        row_base: Vec<f32>,
        aligns: Vec<char>,
        row_labels: Vec<Option<String>>,
        brace: bool,
        gap_y: f32,
        brace_w: f32,
        /// `array` vertical rules: `rules[i]` lines before column `i`
        /// (last entry = after the final column). Empty for align/cases.
        rules: Vec<u8>,
        /// Left padding reserved for an outer rule (array only).
        rule_pad: f32,
    },
    /// `gathered` / `multline` rows stacked vertically. `aligns[i]` is
    /// the alignment of row `i` within the widest row (`l` / `c` / `r`):
    /// gathered centres every row; multline puts the first row left,
    /// the last row right and middle rows centred.
    Stacked {
        rows: Vec<TBox>,
        aligns: Vec<char>,
        gap_y: f32,
        /// Per-row `\tag` / automatic number, right-aligned.
        tags: Vec<Option<String>>,
        /// Width reserved for the tag column (incl. gap).
        tag_w: f32,
    },
    /// `\cancel{...}`: inner box with a diagonal strike.
    Cancel { inner: Box<TBox>, kind: CancelKind },
    /// `\color{...}{...}` — drawn in `color` instead of the ambient one.
    /// `spec` is the raw colour spec; it is resolved at draw time so an
    /// unknown name falls back to the ambient colour.
    Color { inner: Box<TBox>, spec: String },
    /// `\boxed{...}` — inner box with a stroked rectangle around it.
    Boxed { inner: Box<TBox> },
    /// `\colorbox{bg}{...}` / `\fcolorbox{frame}{bg}{...}` —
    /// background-filled box, optional frame, contrasting text.
    ColorBox {
        inner: Box<TBox>,
        bg: String,
        frame: Option<String>,
    },
}

/// Parse a CSS-style colour name or `#rgb` / `#rrggbb` into a colour.
/// Unknown names fall back to the ambient `default` colour.
fn parse_color(spec: &str, default: Color32) -> Color32 {
    let s = spec.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        let hex = hex.trim();
        let parse = |h: &str| u8::from_str_radix(h, 16).ok();
        if hex.len() == 6 {
            if let (Some(r), Some(g), Some(b)) = (
                parse(&hex[0..2]),
                parse(&hex[2..4]),
                parse(&hex[4..6]),
            ) {
                return Color32::from_rgb(r, g, b);
            }
        }
        if hex.len() == 3 {
            let (r, g, b) = (
                hex.chars().nth(0).unwrap(),
                hex.chars().nth(1).unwrap(),
                hex.chars().nth(2).unwrap(),
            );
            if let (Some(r), Some(g), Some(b)) = (
                parse(&format!("{r}{r}")),
                parse(&format!("{g}{g}")),
                parse(&format!("{b}{b}")),
            ) {
                return Color32::from_rgb(r, g, b);
            }
        }
        return default;
    }
    match s.as_str() {
        "black" => Color32::BLACK,
        "white" => Color32::WHITE,
        "red" => Color32::from_rgb(0xcc, 0x00, 0x00),
        "green" => Color32::from_rgb(0x00, 0x80, 0x00),
        "blue" => Color32::from_rgb(0x00, 0x00, 0xcc),
        "orange" => Color32::from_rgb(0xe6, 0x7e, 0x00),
        "purple" => Color32::from_rgb(0x80, 0x00, 0x80),
        "magenta" => Color32::from_rgb(0xcc, 0x00, 0xcc),
        "cyan" => Color32::from_rgb(0x00, 0x99, 0x99),
        "yellow" => Color32::from_rgb(0xcc, 0xaa, 0x00),
        "gray" | "grey" => Color32::GRAY,
        "brown" => Color32::from_rgb(0x8b, 0x45, 0x13),
        "pink" => Color32::from_rgb(0xe7, 0x5d, 0xa0),
        "teal" => Color32::from_rgb(0x00, 0x80, 0x80),
        _ => default,
    }
}

/// Background colour for `\colorbox`: true CSS values (bright
/// yellow), unlike the darkened text palette in [`parse_color`]
/// which keeps coloured *text* readable on white.
fn parse_bg_color(spec: &str, default: Color32) -> Color32 {
    match spec.trim().to_ascii_lowercase().as_str() {
        "yellow" => Color32::from_rgb(0xff, 0xff, 0x00),
        "red" => Color32::from_rgb(0xff, 0x00, 0x00),
        "blue" => Color32::from_rgb(0x00, 0x00, 0xff),
        "cyan" => Color32::from_rgb(0x00, 0xff, 0xff),
        "magenta" => Color32::from_rgb(0xff, 0x00, 0xff),
        "lime" => Color32::from_rgb(0x00, 0xff, 0x00),
        "orange" => Color32::from_rgb(0xff, 0xa5, 0x00),
        "pink" => Color32::from_rgb(0xff, 0xc0, 0xcb),
        _ => parse_color(spec, default),
    }
}

/// Lay out the rows of an `align` / `array` / `cases` environment.
fn layout_aligned_rows(
    ui: &Ui,
    rows: &[Vec<TexNode>],
    size: f32,
) -> (Vec<Vec<TBox>>, Vec<f32>, Vec<f32>, Vec<f32>) {
    let mut cells: Vec<Vec<TBox>> = Vec::new();
    let mut col_w: Vec<f32> = Vec::new();
    let mut row_h: Vec<f32> = Vec::new();
    let mut row_base: Vec<f32> = Vec::new();
    for row in rows {
        let mut crow: Vec<TBox> = Vec::new();
        for cell in row {
            let b = layout_node(ui, cell, size * 0.95);
            let ci = crow.len();
            if col_w.len() <= ci {
                col_w.push(0.0);
            }
            col_w[ci] = col_w[ci].max(b.w);
            crow.push(b);
        }
        let rh = crow.iter().map(|b| b.h).fold(0.0f32, f32::max);
        let rb = crow.iter().map(|b| b.baseline).fold(0.0f32, f32::max);
        row_h.push(rh);
        row_base.push(rb);
        cells.push(crow);
    }
    (cells, col_w, row_h, row_base)
}

/// Lay out one `gathered` / `multline` row: its cells (usually one)
/// joined left to right with the same column gap `align` uses, on a
/// shared baseline.
fn layout_stacked_row(ui: &Ui, cells: &[TexNode], size: f32) -> TBox {
    let gap_x = 10.0;
    let mut items: Vec<(f32, TBox)> = Vec::new();
    let mut x = 0.0f32;
    let mut baseline = 0.0f32;
    for cell in cells {
        let b = layout_node(ui, cell, size);
        baseline = baseline.max(b.baseline);
        x += if items.is_empty() { 0.0 } else { gap_x };
        let w = b.w;
        items.push((x, b));
        x += w;
    }
    let mut total_h = 0.0f32;
    for (_, b) in &items {
        total_h = total_h.max(baseline - b.baseline + b.h);
    }
    TBox {
        w: x,
        h: total_h.max(1.0),
        baseline,
        kind: TKind::Row(items),
    }
}

/// Lay out `gathered` (`multline == false`, every row centred) or
/// `multline` (first row left, last row right, middle rows centred; a
/// single row is centred). Width is the widest row, height the rows
/// plus the same row gap `align` uses, baseline vertically centred —
/// matching the `Align` box conventions.
fn layout_stacked(ui: &Ui, rows: &[Vec<TexNode>], size: f32, multline: bool) -> TBox {
    let gap_y = 6.0;
    let tags: Vec<Option<String>> = rows.iter().map(|r| row_tag_info(r).0).collect();
    let clean = strip_row_tags(rows);
    let row_boxes: Vec<TBox> = clean
        .iter()
        .map(|row| layout_stacked_row(ui, row, size))
        .collect();
    let tag_w = tags
        .iter()
        .flatten()
        .map(|t| measure_text(ui, t, size * 0.9).x + 18.0)
        .fold(0.0f32, f32::max);
    let n = row_boxes.len();
    let aligns: Vec<char> = (0..n)
        .map(|i| {
            if !multline || n == 1 {
                'c'
            } else if i == 0 {
                'l'
            } else if i == n - 1 {
                'r'
            } else {
                'c'
            }
        })
        .collect();
    let content_w = row_boxes.iter().map(|b| b.w).fold(0.0f32, f32::max);
    let w = content_w + tag_w;
    let h: f32 = row_boxes.iter().map(|b| b.h).sum::<f32>()
        + gap_y * n.saturating_sub(1) as f32;
    TBox {
        w,
        h: h.max(1.0),
        baseline: h / 2.0,
        kind: TKind::Stacked { rows: row_boxes, aligns, gap_y, tags, tag_w },
    }
}

fn measure_text(ui: &Ui, text: &str, size: f32) -> Vec2 {
    ui.fonts(|f| {
        f.layout_no_wrap(
            text.to_owned(),
            FontId::new(size, FontFamily::Proportional),
            Color32::WHITE,
        )
        .size()
    })
}

fn text_box(ui: &Ui, text: &str, size: f32) -> TBox {
    // GUI fonts lack many math symbols (⋃ ⟹ ⟨ ∼ … render as tofu
    // boxes); map chars the active font cannot draw to the same
    // near-equivalents the PDF path uses.
    let font_id = FontId::new(size, FontFamily::Proportional);
    let mapped: String = text
        .chars()
        .flat_map(|c| {
            if ui.fonts(|f| f.has_glyph(&font_id, c)) {
                c.to_string()
            } else if let Some(fb) = crate::pdf_tex::pdf_glyph_fallback(c) {
                fb.to_string()
            } else {
                c.to_string()
            }
            .chars()
            .collect::<Vec<_>>()
        })
        .collect();
    let s = measure_text(ui, &mapped, size);
    TBox {
        w: s.x.max(1.0),
        h: s.y.max(1.0),
        baseline: s.y * 0.78,
        kind: TKind::Text {
            text: mapped,
            size,
        },
    }
}

fn layout_row(ui: &Ui, nodes: &[TexNode], size: f32) -> TBox {
    let mut items: Vec<(f32, TBox)> = Vec::new();
    let mut x = 0.0f32;
    let mut baseline = 0.0f32;
    for node in nodes {
        let b = layout_node(ui, node, size);
        baseline = baseline.max(b.baseline);
        items.push((x, b));
        x += items.last().unwrap().1.w;
    }
    // Recompute heights with a shared baseline.
    let mut total_h = 0.0f32;
    for (_, b) in &items {
        total_h = total_h.max(baseline - b.baseline + b.h);
    }
    TBox {
        w: x,
        h: total_h.max(1.0),
        baseline,
        kind: TKind::Row(items),
    }
}

fn layout_node(ui: &Ui, node: &TexNode, size: f32) -> TBox {
    match node {
        TexNode::Text(t) | TexNode::Symbol(t) => text_box(ui, t, size),
        TexNode::Group(nodes) => layout_row(ui, nodes, size),
        TexNode::Space(em) => TBox {
            w: em * size,
            h: 0.0,
            baseline: 0.0,
            kind: TKind::Space,
        },
        TexNode::Style { inner, .. } => layout_node(ui, inner, size),
        TexNode::Sup { base, sup } => layout_supsub(ui, base, Some(sup), None, size),
        TexNode::Sub { base, sub } => layout_supsub(ui, base, None, Some(sub), size),
        TexNode::SupSub { base, sup, sub } => {
            layout_supsub(ui, base, Some(sup), Some(sub), size)
        }
        TexNode::Frac { num, den, .. } => {
            // R4 D-45: display fraction ink was too tall and
            // narrow vs MathJax (249x51 vs 259x46 overall);
            // R5 residual 257x51: script sizes trimmed and
            // display size raised so width grows while the
            // integral baseline stops stretching the row.
            let n = layout_node(ui, num, size * 0.72);
            let d = layout_node(ui, den, size * 0.72);
            let gap = 1.0;
            let w = n.w.max(d.w) + 8.0;
            let bar_y = n.h + gap;
            let h = n.h + gap + 1.0 + gap + d.h;
            TBox {
                w,
                h,
                baseline: bar_y + 0.5,
                kind: TKind::Frac {
                    num: Box::new(n),
                    den: Box::new(d),
                    bar_y,
                },
            }
        }
        TexNode::Sqrt { radicand, index } => {
            let inner = layout_node(ui, radicand, size);
            let idx = index.as_ref().map(|i| layout_node(ui, i, size * 0.65));
            let root_w = (inner.h * 0.55).max(10.0);
            let w = root_w + inner.w + 2.0;
            let h = inner.h + 2.0;
            TBox {
                w,
                h,
                baseline: inner.baseline + 1.0,
                kind: TKind::Sqrt {
                    inner: Box::new(inner),
                    index: idx.map(Box::new),
                },
            }
        }
        TexNode::SumLike { op, lower, upper } => {
            let op_size = if op.is_word() {
                size * 1.1
            } else if op.is_integral() {
                // R6 D-45: integral ink top sat 3px high.
                size * 1.15
            } else {
                size * 1.28
            };
            let op_box = text_box(ui, op.glyph(), op_size);
            let lower_b = lower.as_ref().map(|l| layout_node(ui, l, size * 0.72));
            let upper_b = upper.as_ref().map(|u| layout_node(ui, u, size * 0.72));
            if op.is_integral() {
                // Integrals keep limits at the side even in
                // display style (R3 D-45; export/PDF already
                // did, the preview stacked them above/below).
                let script_w = lower_b
                    .as_ref()
                    .map(|b| b.w)
                    .unwrap_or(0.0)
                    .max(upper_b.as_ref().map(|b| b.w).unwrap_or(0.0));
                let sup_y = 0.0;
                let sub_y = lower_b
                    .as_ref()
                    .map(|b| (op_box.h - b.h).max(0.0))
                    .unwrap_or(0.0);
                return TBox {
                    w: op_box.w + script_w,
                    h: op_box.h.max(1.0),
                    baseline: op_box.baseline,
                    kind: TKind::SupSub {
                        base: Box::new(op_box),
                        sup: upper_b.map(Box::new),
                        sub: lower_b.map(Box::new),
                        sup_y,
                        sub_y,
                    },
                };
            }
            let col_w = op_box
                .w
                .max(lower_b.as_ref().map(|b| b.w).unwrap_or(0.0))
                .max(upper_b.as_ref().map(|b| b.w).unwrap_or(0.0));
            let upper_h = upper_b.as_ref().map(|b| b.h).unwrap_or(0.0);
            let lower_h = lower_b.as_ref().map(|b| b.h).unwrap_or(0.0);
            let h = upper_h + op_box.h + lower_h;
            let baseline = upper_h + op_box.baseline;
            TBox {
                w: col_w,
                h,
                baseline,
                kind: TKind::Op {
                    lower: lower_b.map(Box::new),
                    upper: upper_b.map(Box::new),
                    op_box: Box::new(op_box),
                },
            }
        }
        TexNode::Binom { left, right } => {
            // Render like a fraction without the bar.
            let n = layout_node(ui, left, size * 0.85);
            let d = layout_node(ui, right, size * 0.85);
            let w = n.w.max(d.w) + 8.0;
            let gap = 1.0;
            let h = n.h + gap + d.h;
            TBox {
                w,
                h,
                baseline: n.h + gap / 2.0,
                kind: TKind::Frac {
                    num: Box::new(n),
                    den: Box::new(d),
                    bar_y: -1.0, // no bar
                },
            }
        }
        TexNode::Matrix { rows, kind } => {
            let mut cells: Vec<Vec<TBox>> = Vec::new();
            let mut col_w: Vec<f32> = Vec::new();
            let mut row_h: Vec<f32> = Vec::new();
            let mut row_base: Vec<f32> = Vec::new();
            for row in rows {
                let mut crow: Vec<TBox> = Vec::new();
                for cell in row {
                    let b = layout_node(ui, cell, size * 0.70);
                    let ci = crow.len();
                    if col_w.len() <= ci {
                        col_w.push(0.0);
                    }
                    col_w[ci] = col_w[ci].max(b.w);
                    crow.push(b);
                }
                let rh = crow.iter().map(|b| b.h).fold(0.0f32, f32::max);
                let rb = crow.iter().map(|b| b.baseline).fold(0.0f32, f32::max);
                row_h.push(rh);
                row_base.push(rb);
                cells.push(crow);
            }
            let gap_x = 23.0;
            let gap_y = 0.0;
            let w: f32 = col_w.iter().sum::<f32>() + gap_x * col_w.len().saturating_sub(1).max(0) as f32 + 34.0;
            let h: f32 = row_h.iter().sum::<f32>() + gap_y * row_h.len().saturating_sub(1).max(0) as f32;
            TBox {
                w,
                h: h.max(1.0),
                baseline: h / 2.0,
                kind: TKind::Matrix {
                    cells,
                    col_w,
                    row_h,
                    row_base,
                    kind: *kind,
                },
            }
        }
        TexNode::Delimited { left, inner, right } => {
            let inner_b = layout_node(ui, inner, size);
            let delim_w = (inner_b.h * 0.32).max(6.0);
            let w = delim_w * (left.is_some() as usize) as f32
                + inner_b.w
                + delim_w * (right.is_some() as usize) as f32;
            TBox {
                w,
                h: inner_b.h,
                baseline: inner_b.baseline,
                kind: TKind::Delim {
                    left: *left,
                    inner: Box::new(inner_b),
                    right: *right,
                },
            }
        }
        TexNode::Accent { accent, base } => {
            // Mark centred over (or under) the base, reusing the
            // operator column layout.
            let b = layout_node(ui, base, size);
            let mark = text_box(ui, accent.mark(), size * 0.7);
            let w = b.w.max(mark.w);
            let h = b.h + mark.h;
            let baseline = if accent.is_under() {
                b.baseline
            } else {
                b.baseline + mark.h
            };
            let (lower, upper) = if accent.is_under() {
                (Some(Box::new(mark)), None)
            } else {
                (None, Some(Box::new(mark)))
            };
            TBox {
                w,
                h: h.max(1.0),
                baseline,
                kind: TKind::Op {
                    lower,
                    upper,
                    op_box: Box::new(b),
                },
            }
        }
        TexNode::Stack { top, base, bottom } => {
            // Overset / underset / extensible arrows: centred
            // column, same layout as operator limits.
            let base_b = layout_node(ui, base, size);
            let top_b = top.as_ref().map(|t| layout_node(ui, t, size * 0.7));
            let bottom_b = bottom.as_ref().map(|b| layout_node(ui, b, size * 0.7));
            let w = base_b
                .w
                .max(top_b.as_ref().map(|b| b.w).unwrap_or(0.0))
                .max(bottom_b.as_ref().map(|b| b.w).unwrap_or(0.0));
            let top_h = top_b.as_ref().map(|b| b.h).unwrap_or(0.0);
            let bottom_h = bottom_b.as_ref().map(|b| b.h).unwrap_or(0.0);
            TBox {
                w,
                h: (top_h + base_b.h + bottom_h).max(1.0),
                baseline: top_h + base_b.baseline,
                kind: TKind::Op {
                    lower: bottom_b.map(Box::new),
                    upper: top_b.map(Box::new),
                    op_box: Box::new(base_b),
                },
            }
        }
        TexNode::Align { rows, numbered, start } => {
            let row_labels = align_row_labels(rows, *numbered, *start);
            let clean = strip_row_tags(rows);
            let (cells, col_w, row_h, row_base) =
                layout_aligned_rows(ui, &clean, size);
            // Even columns (left of `&`) are right-aligned, odd columns
            // left-aligned — the usual align layout.
            let aligns: Vec<char> = (0..col_w.len())
                .map(|i| if i % 2 == 0 { 'r' } else { 'l' })
                .collect();
            let gap_x = 10.0;
            let gap_y = 6.0;
            let num_w = row_labels
                .iter()
                .flatten()
                .map(|t| measure_text(ui, t, size * 0.9).x + 18.0)
                .fold(0.0f32, f32::max);
            let w: f32 = col_w.iter().sum::<f32>()
                + gap_x * col_w.len().saturating_sub(1).max(0) as f32
                + num_w;
            let h: f32 = row_h.iter().sum::<f32>()
                + gap_y * row_h.len().saturating_sub(1) as f32;
            TBox {
                w,
                h: h.max(1.0),
                baseline: h / 2.0,
                kind: TKind::Aligned {
                    rows: cells,
                    col_w,
                    row_h,
                    row_base,
                    aligns,
                    row_labels,
                    brace: false,
                    gap_y,
                    brace_w: 0.0,
                    rules: Vec::new(),
                    rule_pad: 0.0,
                },
            }
        }
        TexNode::Array { rows, aligns, rules, widths } => {
            let (cells, mut col_w, row_h, row_base) = layout_aligned_rows(ui, rows, size);
            // `p{3cm}` fixed column widths (em at the ambient size).
            for (i, w) in widths.iter().enumerate() {
                if let (Some(w), Some(cw)) = (w, col_w.get_mut(i)) {
                    *cw = cw.max(w * size);
                }
            }
            let aligns: Vec<char> = (0..col_w.len())
                .map(|i| aligns.get(i).copied().unwrap_or('c'))
                .collect();
            let gap_x = 10.0;
            let gap_y = 4.0;
            // Outer `|` rules get their own padding so they do not touch
            // the first/last column; inner rules sit in the column gap.
            let rule_pad = if rules.first().copied().unwrap_or(0) > 0 { 7.0 } else { 0.0 };
            let right_pad = if rules.get(col_w.len()).copied().unwrap_or(0) > 0 { 7.0 } else { 0.0 };
            let w: f32 = rule_pad
                + col_w.iter().sum::<f32>()
                + gap_x * col_w.len().saturating_sub(1).max(0) as f32
                + right_pad;
            let h: f32 = row_h.iter().sum::<f32>()
                + gap_y * row_h.len().saturating_sub(1).max(0) as f32;
            TBox {
                w,
                h: h.max(1.0),
                baseline: h / 2.0,
                kind: TKind::Aligned {
                    rows: cells,
                    col_w,
                    row_h,
                    row_base,
                    aligns,
                    row_labels: vec![None; rows.len()],
                    brace: false,
                    gap_y,
                    brace_w: 0.0,
                    rules: rules.clone(),
                    rule_pad,
                },
            }
        }
        TexNode::Cases { rows } => {
            let (cells, col_w, row_h, row_base) = layout_aligned_rows(ui, rows, size);
            let aligns: Vec<char> = vec!['l'; col_w.len()];
            let gap_x = 10.0;
            let gap_y = 4.0;
            let h: f32 = row_h.iter().sum::<f32>()
                + gap_y * row_h.len().saturating_sub(1).max(0) as f32;
            let brace_w = (h * 0.28).max(6.0);
            let w: f32 = brace_w
                + col_w.iter().sum::<f32>()
                + gap_x * col_w.len().saturating_sub(1).max(0) as f32;
            TBox {
                w,
                h: h.max(1.0),
                baseline: h / 2.0,
                kind: TKind::Aligned {
                    rows: cells,
                    col_w,
                    row_h,
                    row_base,
                    aligns,
                    row_labels: vec![None; rows.len()],
                    brace: true,
                    gap_y,
                    brace_w,
                    rules: Vec::new(),
                    rule_pad: 0.0,
                },
            }
        }
        TexNode::Gathered { rows } => layout_stacked(ui, rows, size, false),
        TexNode::Multline { rows } => layout_stacked(ui, rows, size, true),
        TexNode::OperatorName(name) => text_box(ui, name, size),
        TexNode::DisplayStyle { inner, display } => {
            // Display style renders its content larger (fractions get
            // full-size numerator/denominator via the bigger base size).
            let b = layout_node(ui, inner, if *display { size * 1.15 } else { size });
            TBox {
                w: b.w,
                h: b.h,
                baseline: b.baseline,
                kind: TKind::Row(vec![(0.0, b)]),
            }
        }
        TexNode::Color { color, inner } => {
            let b = layout_node(ui, inner, size);
            TBox {
                w: b.w,
                h: b.h,
                baseline: b.baseline,
                kind: TKind::Color {
                    inner: Box::new(b),
                    spec: color.clone(),
                },
            }
        }
        TexNode::Label(_) => TBox {
            w: 0.0,
            h: 0.0,
            baseline: 0.0,
            kind: TKind::Space,
        },
        TexNode::Boxed { inner } => {
            let b = layout_node(ui, inner, size);
            let pad = 5.0;
            TBox {
                w: b.w + pad * 2.0,
                h: b.h + pad * 2.0,
                baseline: b.baseline + pad,
                kind: TKind::Boxed { inner: Box::new(b) },
            }
        }
        TexNode::ColorBox { bg, frame, inner } => {
            let b = layout_node(ui, inner, size);
            let pad = 5.0;
            TBox {
                w: b.w + pad * 2.0,
                h: b.h + pad * 2.0,
                baseline: b.baseline + pad,
                kind: TKind::ColorBox {
                    inner: Box::new(b),
                    bg: bg.clone(),
                    frame: frame.clone(),
                },
            }
        }
        TexNode::Sized { inner, scale } => {
            // \big( .. \Bigg| graded delimiter sizes.
            layout_node(ui, inner, size * scale)
        }
        TexNode::Cancel { inner, kind } => {
            let b = layout_node(ui, inner, size);
            TBox {
                w: b.w,
                h: b.h,
                baseline: b.baseline,
                kind: TKind::Cancel { inner: Box::new(b), kind: *kind },
            }
        }
        TexNode::Tag(tag) => {
            // Standalone tag (row environments move it to the
            // right-hand column before layout).
            text_box(ui, &format!("  {}", tag), size * 0.9)
        }
        TexNode::NoTag => TBox {
            w: 0.0,
            h: 0.0,
            baseline: 0.0,
            kind: TKind::Space,
        },
    }
}

fn layout_supsub(
    ui: &Ui,
    base: &TexNode,
    sup: Option<&TexNode>,
    sub: Option<&TexNode>,
    size: f32,
) -> TBox {
    let b = layout_node(ui, base, size);
    let sup_b = sup.map(|s| layout_node(ui, s, size * 0.7));
    let sub_b = sub.map(|s| layout_node(ui, s, size * 0.7));
    let raise = size * 0.45;
    let drop = size * 0.25;
    let sup_y = sup_b.as_ref().map(|s| b.baseline - raise - s.baseline);
    let sub_y = sub_b.as_ref().map(|s| b.baseline + drop - s.baseline);
    let mut h = b.h;
    if let (Some(s), Some(y)) = (&sup_b, sup_y) {
        h = h.max(y + s.h);
    }
    if let (Some(s), Some(y)) = (&sub_b, sub_y) {
        h = h.max(y + s.h);
    }
    let w = b.w
        + sup_b.as_ref().map(|s| s.w).unwrap_or(0.0).max(
            sub_b.as_ref().map(|s| s.w).unwrap_or(0.0),
        );
    TBox {
        w,
        h: h.max(1.0),
        baseline: b.baseline,
        kind: TKind::SupSub {
            base: Box::new(b),
            sup: sup_b.map(Box::new),
            sub: sub_b.map(Box::new),
            sup_y: sup_y.unwrap_or(0.0),
            sub_y: sub_y.unwrap_or(0.0),
        },
    }
}

fn draw_box(painter: &Painter, origin: Pos2, b: &TBox, color: Color32) {
    match &b.kind {
        TKind::Text { text, size } => {
            painter.text(
                origin,
                Align2::LEFT_TOP,
                text,
                FontId::new(*size, FontFamily::Proportional),
                color,
            );
        }
        TKind::Row(items) => {
            for (x, child) in items {
                let y = origin.y + (b.baseline - child.baseline);
                draw_box(painter, Pos2::new(origin.x + *x, y), child, color);
            }
        }
        TKind::Frac { num, den, bar_y } => {
            let nx = origin.x + (b.w - num.w) / 2.0;
            let dx = origin.x + (b.w - den.w) / 2.0;
            draw_box(painter, Pos2::new(nx, origin.y), num, color);
            if *bar_y >= 0.0 {
                let y = origin.y + *bar_y;
                painter.line_segment(
                    [Pos2::new(origin.x + 2.0, y), Pos2::new(origin.x + b.w - 2.0, y)],
                    (1.0, color),
                );
            }
            draw_box(
                painter,
                Pos2::new(dx, origin.y + bar_y.abs() + 1.0),
                den,
                color,
            );
        }
        TKind::Sqrt { inner, index } => {
            let root_w = (inner.h * 0.55).max(10.0);
            // Radical sign, sized to the radicand height.
            painter.text(
                Pos2::new(origin.x, origin.y),
                Align2::LEFT_TOP,
                "√",
                FontId::new(inner.h * 0.95, FontFamily::Proportional),
                color,
            );
            // Vinculum over the radicand.
            let vy = origin.y + 1.0;
            painter.line_segment(
                [
                    Pos2::new(origin.x + root_w * 0.55, vy + inner.h * 0.18),
                    Pos2::new(origin.x + root_w, vy),
                ],
                (1.0, color),
            );
            painter.line_segment(
                [
                    Pos2::new(origin.x + root_w, vy),
                    Pos2::new(origin.x + root_w + inner.w, vy),
                ],
                (1.0, color),
            );
            draw_box(
                painter,
                Pos2::new(origin.x + root_w, origin.y + 2.0),
                inner,
                color,
            );
            if let Some(idx) = index {
                draw_box(
                    painter,
                    Pos2::new(origin.x + 1.0, origin.y),
                    idx,
                    color,
                );
            }
        }
        TKind::SupSub { base, sup, sub, sup_y, sub_y } => {
            draw_box(painter, origin, base, color);
            if let Some(s) = sup {
                draw_box(
                    painter,
                    Pos2::new(origin.x + base.w, origin.y + *sup_y),
                    s,
                    color,
                );
            }
            if let Some(s) = sub {
                draw_box(
                    painter,
                    Pos2::new(origin.x + base.w, origin.y + *sub_y),
                    s,
                    color,
                );
            }
        }
        TKind::Op { lower, upper, op_box, .. } => {
            let mut y = origin.y;
            if let Some(u) = upper {
                let ux = origin.x + (b.w - u.w) / 2.0;
                draw_box(painter, Pos2::new(ux, y), u, color);
                y += u.h;
            }
            let ox = origin.x + (b.w - op_box.w) / 2.0;
            draw_box(painter, Pos2::new(ox, y), op_box, color);
            y += op_box.h;
            if let Some(l) = lower {
                let lx = origin.x + (b.w - l.w) / 2.0;
                draw_box(painter, Pos2::new(lx, y), l, color);
            }
        }
        TKind::Matrix { cells, col_w, row_h, row_base, kind } => {
            let gap_x = 23.0;
            let gap_y = 0.0;
            let mut y = origin.y;
            for (ri, row) in cells.iter().enumerate() {
                let mut x = origin.x + 17.0;
                for (ci, cell) in row.iter().enumerate() {
                    let cy = y + (row_base[ri] - cell.baseline);
                    draw_box(painter, Pos2::new(x, cy), cell, color);
                    x += col_w[ci] + gap_x;
                }
                y += row_h[ri] + gap_y;
            }
            // Delimiters by kind: pmatrix gets round
            // parentheses (curved), bmatrix square brackets,
            // vmatrix straight bars. (The old code drew square
            // brackets for every kind.)
            let top = origin.y;
            let bottom = origin.y + b.h;
            let stroke = egui::Stroke::new(1.5_f32, color);
            let curve = |x_edge: f32, dir: f32| {
                // Quadratic-bezier-ish paren sampled as a
                // polyline: tips at x_edge, belly dir*7px out.
                let pts: Vec<Pos2> = (0..=20)
                    .map(|i| {
                        let t = i as f32 / 20.0;
                        let bulge = (1.0 - (2.0 * t - 1.0).powi(2)) * 7.0;
                        Pos2::new(
                            x_edge + dir * bulge,
                            top + (bottom - top) * t,
                        )
                    })
                    .collect();
                for w in pts.windows(2) {
                    painter.line_segment([w[0], w[1]], stroke);
                }
            };
            match kind {
                MatrixKind::Paren => {
                    curve(origin.x + 7.0, -1.0);
                    curve(origin.x + b.w - 7.0, 1.0);
                }
                MatrixKind::Bracket => {
                    painter.line_segment(
                        [Pos2::new(origin.x + 4.0, top), Pos2::new(origin.x, top)],
                        stroke,
                    );
                    painter.line_segment(
                        [Pos2::new(origin.x, top), Pos2::new(origin.x, bottom)],
                        stroke,
                    );
                    painter.line_segment(
                        [Pos2::new(origin.x, bottom), Pos2::new(origin.x + 4.0, bottom)],
                        stroke,
                    );
                    let rx = origin.x + b.w;
                    painter.line_segment(
                        [Pos2::new(rx - 4.0, top), Pos2::new(rx, top)],
                        stroke,
                    );
                    painter.line_segment(
                        [Pos2::new(rx, top), Pos2::new(rx, bottom)],
                        stroke,
                    );
                    painter.line_segment(
                        [Pos2::new(rx, bottom), Pos2::new(rx - 4.0, bottom)],
                        stroke,
                    );
                }
                MatrixKind::VBar => {
                    painter.line_segment(
                        [Pos2::new(origin.x + 2.0, top), Pos2::new(origin.x + 2.0, bottom)],
                        stroke,
                    );
                    painter.line_segment(
                        [
                            Pos2::new(origin.x + b.w - 2.0, top),
                            Pos2::new(origin.x + b.w - 2.0, bottom),
                        ],
                        stroke,
                    );
                }
                MatrixKind::Plain => {}
            }
        }
        TKind::Delim { left, inner, right } => {
            let delim_w = (inner.h * 0.32).max(6.0);
            let mut x = origin.x;
            if let Some(l) = left {
                painter.text(
                    Pos2::new(x, origin.y + (b.h - inner.h) / 2.0),
                    Align2::LEFT_TOP,
                    l.to_string(),
                    FontId::new(inner.h * 0.95, FontFamily::Proportional),
                    color,
                );
                x += delim_w;
            }
            draw_box(painter, Pos2::new(x, origin.y), inner, color);
            if let Some(r) = right {
                painter.text(
                    Pos2::new(x + inner.w, origin.y + (b.h - inner.h) / 2.0),
                    Align2::LEFT_TOP,
                    r.to_string(),
                    FontId::new(inner.h * 0.95, FontFamily::Proportional),
                    color,
                );
            }
        }
        TKind::Aligned { rows, col_w, row_h, row_base, aligns, row_labels, brace, gap_y, brace_w, rules, rule_pad } => {
            let gap_x = 10.0;
            // Column start positions (for cells and vertical rules).
            let mut col_x: Vec<f32> = Vec::new();
            {
                let mut x = origin.x + *brace_w + *rule_pad;
                for cw in col_w {
                    col_x.push(x);
                    x += cw + gap_x;
                }
            }
            let mut y = origin.y;
            for (ri, row) in rows.iter().enumerate() {
                for (ci, cell) in row.iter().enumerate() {
                    let cw = col_w.get(ci).copied().unwrap_or(cell.w);
                    let align = aligns.get(ci).copied().unwrap_or('c');
                    let x = col_x.get(ci).copied().unwrap_or(origin.x);
                    let cx = match align {
                        'l' => x,
                        'r' => x + cw - cell.w,
                        _ => x + (cw - cell.w) / 2.0,
                    };
                    let cy = y + (row_base[ri] - cell.baseline);
                    draw_box(painter, Pos2::new(cx, cy), cell, color);
                }
                if let Some(label) = row_labels.get(ri).and_then(|l| l.as_ref()) {
                    painter.text(
                        Pos2::new(origin.x + b.w - 2.0, y + row_base[ri] - 6.0),
                        Align2::RIGHT_TOP,
                        label,
                        FontId::new(12.0, FontFamily::Proportional),
                        color,
                    );
                }
                y += row_h[ri] + *gap_y;
            }
            if *brace {
                // Left brace, scaled to the full height.
                painter.text(
                    Pos2::new(origin.x, origin.y),
                    Align2::LEFT_TOP,
                    "{",
                    FontId::new(b.h * 0.95, FontFamily::Proportional),
                    color,
                );
            }
            // `array` vertical rules (`|` in the column spec). A double
            // rule draws two lines 3 px apart.
            for (i, &count) in rules.iter().enumerate() {
                if count == 0 {
                    continue;
                }
                let cx = if i == 0 {
                    origin.x + *brace_w + 2.0
                } else if i < col_x.len() {
                    col_x[i] - gap_x / 2.0
                } else {
                    origin.x + b.w - 2.0
                };
                for k in 0..count {
                    let lx = cx + (k as f32 - (count as f32 - 1.0) / 2.0) * 3.0;
                    painter.line_segment(
                        [Pos2::new(lx, origin.y), Pos2::new(lx, origin.y + b.h)],
                        (1.0, color),
                    );
                }
            }
        }
        TKind::Stacked { rows, aligns, gap_y, tags, tag_w } => {
            let content_w = b.w - tag_w;
            let mut y = origin.y;
            for (i, row) in rows.iter().enumerate() {
                let x = match aligns.get(i).copied().unwrap_or('c') {
                    'l' => origin.x,
                    'r' => origin.x + content_w - row.w,
                    _ => origin.x + (content_w - row.w) / 2.0,
                };
                draw_box(painter, Pos2::new(x, y), row, color);
                if let Some(tag) = tags.get(i).and_then(|t| t.as_ref()) {
                    painter.text(
                        Pos2::new(origin.x + b.w - 2.0, y + row.baseline - 6.0),
                        Align2::RIGHT_TOP,
                        tag,
                        FontId::new(12.0, FontFamily::Proportional),
                        color,
                    );
                }
                y += row.h + *gap_y;
            }
        }
        TKind::Cancel { inner, kind } => {
            draw_box(painter, origin, inner, color);
            let (x0, y0) = (origin.x, origin.y);
            let (x1, y1) = (origin.x + b.w, origin.y + b.h);
            let stroke = (1.2, color);
            match kind {
                CancelKind::Up | CancelKind::Cross => {
                    painter.line_segment([Pos2::new(x0, y1), Pos2::new(x1, y0)], stroke);
                }
                _ => {}
            }
            match kind {
                CancelKind::Down | CancelKind::Cross => {
                    painter.line_segment([Pos2::new(x0, y0), Pos2::new(x1, y1)], stroke);
                }
                CancelKind::Strike => {
                    let ym = origin.y + b.baseline - b.h * 0.22;
                    painter.line_segment([Pos2::new(x0, ym), Pos2::new(x1, ym)], stroke);
                }
                _ => {}
            }
        }
        TKind::Color { inner, spec } => {
            let c = parse_color(spec, color);
            draw_box(painter, origin, inner, c);
        }
        TKind::Boxed { inner } => {
            let pad = 5.0;
            painter.rect_stroke(
                egui::Rect::from_min_size(origin, Vec2::new(b.w, b.h)),
                2.0,
                (1.5, color),
                egui::StrokeKind::Middle,
            );
            draw_box(
                painter,
                Pos2::new(origin.x + pad, origin.y + pad),
                inner,
                color,
            );
        }
        TKind::ColorBox { inner, bg, frame } => {
            let pad = 5.0;
            let rect = egui::Rect::from_min_size(origin, Vec2::new(b.w, b.h));
            let bg_color = parse_bg_color(bg, Color32::YELLOW);
            painter.rect_filled(rect, 2.0, bg_color);
            if let Some(frame) = frame {
                painter.rect_stroke(
                    rect,
                    2.0,
                    (1.5, parse_color(frame, color)),
                    egui::StrokeKind::Middle,
                );
            }
            let [r, g, bl, _] = bg_color.to_array();
            let luminance =
                (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * bl as f32) / 255.0;
            let fg = if luminance > 0.45 {
                Color32::BLACK
            } else {
                Color32::WHITE
            };
            draw_box(
                painter,
                Pos2::new(origin.x + pad, origin.y + pad),
                inner,
                fg,
            );
        }
        TKind::Space => {}
    }
}

// ---------------------------------------------------------------------
// Layout cache: parse + layout used to run on *every frame* for
// every visible formula (a formula-dense page paid ~2-3 ms of UI
// CPU per frame re-deriving identical boxes, idle frames
// included). The laid-out box depends only on (tex, size): the
// glyph mapping/measure use the fixed Proportional family, and
// fonts are installed once before the first frame
// (`cjk_fonts::install_scanned`), so nothing else can stale it.
// Colour is applied at draw time and is not part of the key.
// Bounded LRU: at most 256 entries and ~1 MiB of source text;
// parse failures are cached too (a broken formula must not
// re-parse every frame either).
// ---------------------------------------------------------------------

const MAX_CACHED_BOXES: usize = 256;
const MAX_CACHED_TEX_BYTES: usize = 1 << 20;

type CachedBox = Option<std::rc::Rc<TBox>>;

thread_local! {
    static BOX_CACHE: std::cell::RefCell<Vec<(u64, String, u32, CachedBox)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn layout_cached(ui: &Ui, tex: &str, size: f32) -> CachedBox {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tex.hash(&mut hasher);
    size.to_bits().hash(&mut hasher);
    let key = hasher.finish();
    let size_bits = size.to_bits();
    if let Some(hit) = BOX_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let pos = cache
            .iter()
            .position(|(k, t, sb, _)| *k == key && *sb == size_bits && t == tex)?;
        // LRU touch: scrolling back and forth over a dense page
        // must not evict the formulas still on screen.
        let entry = cache.remove(pos);
        let hit = entry.3.clone();
        cache.push(entry);
        Some(hit)
    }) {
        return hit;
    }
    let computed: CachedBox = parse_tex(tex)
        .ok()
        .map(|doc| std::rc::Rc::new(layout_row(ui, &doc.nodes, size)));
    BOX_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|(k, t, sb, _)| !(*k == key && *sb == size_bits && t == tex));
        cache.push((key, tex.to_string(), size_bits, computed.clone()));
        let mut bytes: usize = cache.iter().map(|(_, t, _, _)| t.len()).sum();
        while cache.len() > 1
            && (cache.len() > MAX_CACHED_BOXES || bytes > MAX_CACHED_TEX_BYTES)
        {
            bytes -= cache[0].1.len();
            cache.remove(0);
        }
    });
    computed
}

/// Draw `tex` inline at the current cursor position (inside a
/// `horizontal_wrapped` flow). Returns `false` when the TeX does not parse
/// (caller falls back to literal text).
pub fn draw_math_inline(ui: &mut Ui, tex: &str, base_size: f32, color: Color32) -> bool {
    let Some(b) = layout_cached(ui, tex, base_size) else {
        return false;
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(b.w, b.h), egui::Sense::hover());
    let painter = ui.painter().clone();
    draw_box(&painter, rect.min, &b, color);
    true
}

/// Draw `tex` as a centred display block. Returns `false` on parse error.
/// `number` is the auto-numbering label (`(1)`, …) drawn at
/// the right edge when the Math auto-number setting is on
/// (R7 review P1-2); `None` draws no number.
pub fn draw_math_block(
    ui: &mut Ui,
    tex: &str,
    base_size: f32,
    color: Color32,
    number: Option<&str>,
) -> bool {
    let Some(b) = layout_cached(ui, tex, base_size * 1.41) else {
        return false;
    };
    let avail = ui.available_width();
    let x = ((avail - b.w) / 2.0).max(0.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail, b.h), egui::Sense::hover());
    let painter = ui.painter().clone();
    draw_box(&painter, Pos2::new(rect.min.x + x, rect.min.y), &b, color);
    if let Some(number) = number {
        painter.text(
            Pos2::new(rect.max.x, rect.center().y),
            Align2::RIGHT_CENTER,
            number,
            FontId::new(base_size, FontFamily::Proportional),
            color,
        );
    }
    true
}

/// Parse `tex` into a `TexDoc` for exporters (HTML MathML / PDF plain text).
pub fn parse_math(tex: &str) -> Option<TexDoc> {
    parse_tex(tex).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_cache_reuses_box_and_caches_failures() {
        let ctx = egui::Context::default();
        let mut first: Option<CachedBox> = None;
        let mut second: Option<CachedBox> = None;
        let mut other_size: Option<CachedBox> = None;
        let mut bad: Option<CachedBox> = None;
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                first = Some(layout_cached(ui, "x^2+\\frac{1}{2}", 15.0));
                second = Some(layout_cached(ui, "x^2+\\frac{1}{2}", 15.0));
                other_size = Some(layout_cached(ui, "x^2+\\frac{1}{2}", 20.0));
                bad = Some(layout_cached(ui, "x}", 15.0));
            });
        });
        let (a, b) = (first.unwrap().unwrap(), second.unwrap().unwrap());
        assert!(std::rc::Rc::ptr_eq(&a, &b), "same (tex,size) must hit");
        let c = other_size.unwrap().unwrap();
        assert!(!std::rc::Rc::ptr_eq(&a, &c), "size is part of the key");
        assert!(c.w > a.w, "larger size lays out wider");
        assert!(bad.unwrap().is_none(), "parse failure cached as None");
    }
}
