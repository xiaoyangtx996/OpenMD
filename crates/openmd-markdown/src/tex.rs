//! TeX subset parser for OpenMD (math support, Typora-style).
//!
//! Parses a TeX math string (the content between `$...$`, `$$...$$`,
//! `\[...\]` delimiters — delimiters themselves are stripped by the
//! caller) into a small syntax tree ([`TexNode`]), and renders that tree
//! as MathML (for HTML export) or as a plain-text approximation (for
//! PDF / plain-text fallback).
//!
//! Only `std` is used: no JS engine, no external crates. This module is
//! intentionally a *subset*: it covers the constructs listed in the
//! module tests (fractions, roots, super/subscripts, sum-like operators,
//! matrices, binomials, delimiters, text styles, accents, spacing,
//! Greek letters and common symbols). An *unknown command* degrades to a
//! visible placeholder (its `\name` as text, with any braced arguments
//! still parsed) instead of rejecting the whole formula; only
//! structural errors (unmatched braces / delimiters / environments,
//! missing arguments, nesting past [`MAX_TEX_DEPTH`]) are rejected with
//! a readable [`Err`] so the caller can fall back to showing the source
//! verbatim. The parser never panics or aborts on input, however deeply
//! nested.

use crate::escape_xml;

// ---------------------------------------------------------------------------
// Public AST
// ---------------------------------------------------------------------------

/// One node of a parsed TeX formula.
#[derive(Debug, Clone, PartialEq)]
pub enum TexNode {
    /// Ordinary characters: letters and digits (one node per char, except
    /// multi-letter operator names such as `sin`).
    Text(String),
    /// A named symbol / operator: a single Unicode character such as
    /// `α`, `×`, `∑` (or a punctuation character such as `+`, `(`).
    Symbol(String),
    /// A `{...}` group (transparent in both renderers).
    Group(Vec<TexNode>),
    /// `x^2`
    Sup { base: Box<TexNode>, sup: Box<TexNode> },
    /// `x_2`
    Sub { base: Box<TexNode>, sub: Box<TexNode> },
    /// `x^2_3`
    SupSub { base: Box<TexNode>, sup: Box<TexNode>, sub: Box<TexNode> },
    /// `\frac{a}{b}` (`display` is true for `\dfrac`).
    Frac { num: Box<TexNode>, den: Box<TexNode>, display: bool },
    /// `\sqrt{x}` / `\sqrt[n]{x}`
    Sqrt { radicand: Box<TexNode>, index: Option<Box<TexNode>> },
    /// `\sum`, `\int`, `\prod`, `\lim` with optional limits.
    SumLike { op: SumOp, lower: Option<Box<TexNode>>, upper: Option<Box<TexNode>> },
    /// `\begin{matrix}...\end{matrix}` and friends.
    Matrix { rows: Vec<Vec<TexNode>>, kind: MatrixKind },
    /// `\begin{align}...\end{align}` / `align*` / `aligned`: rows of
    /// cells separated by `&`; `numbered` is false for `align*` /
    /// `aligned`.
    Align {
        rows: Vec<Vec<TexNode>>,
        numbered: bool,
        /// Equation number of the first numbered row (document-level
        /// numbering: a second `align` block continues where the
        /// previous one stopped; `\setcounter{equation}{n}` resets).
        start: usize,
    },
    /// `\begin{array}{spec}...\end{array}`: like a matrix, with a
    /// per-column alignment spec (`l` / `c` / `r`). `rules[i]` is the
    /// number of `|` vertical rules before column `i`;
    /// `rules.len() == aligns.len() + 1`, so the last entry counts rules
    /// after the final column.
    Array {
        rows: Vec<Vec<TexNode>>,
        aligns: Vec<char>,
        rules: Vec<u8>,
        /// Fixed column widths in em from `p{3cm}` / `m{..}` / `b{..}`
        /// (`None` = natural width), parallel to `aligns`.
        widths: Vec<Option<f32>>,
    },
    /// `\begin{cases}...\end{cases}`: rows shown with a left brace.
    Cases { rows: Vec<Vec<TexNode>> },
    /// `\begin{gathered}...\end{gathered}` (and `gathered*`): rows of
    /// cells separated by `&` (usually a single cell per row), every
    /// row centred.
    Gathered { rows: Vec<Vec<TexNode>> },
    /// `\begin{multline}...\end{multline}` (and `multline*`): a long
    /// equation broken over rows — first row left-aligned, last row
    /// right-aligned, middle rows centred.
    Multline { rows: Vec<Vec<TexNode>> },
    /// `\operatorname{...}` (upright operator name, e.g. `lcm`).
    OperatorName(String),
    /// `\displaystyle` / `\textstyle` applied to the following argument.
    DisplayStyle { inner: Box<TexNode>, display: bool },
    /// `\color{red}{...}` / `\color{#rrggbb}{...}` /
    /// `\color{rgb}{r,g,b}{...}` (colour models are normalised to
    /// `#rrggbb` at parse time).
    Color { color: String, inner: Box<TexNode> },
    /// `\label{...}` — invisible in every renderer.
    Label(String),
    /// `\boxed{...}`.
    Boxed { inner: Box<TexNode> },
    /// `\colorbox{bg}{...}` / `\fcolorbox{frame}{bg}{...}`: a
    /// background-filled box (frame colour only for `\fcolorbox`).
    /// Renderers fill the background and pick a contrasting text
    /// colour, so `\colorbox{yellow}{x}` is black-on-yellow, not
    /// yellow text in a box.
    ColorBox {
        bg: String,
        frame: Option<String>,
        inner: Box<TexNode>,
    },
    /// `\binom{a}{b}`
    Binom { left: Box<TexNode>, right: Box<TexNode> },
    /// `\left( ... \right)`; either side may be absent (`\left.`).
    Delimited { left: Option<char>, inner: Box<TexNode>, right: Option<char> },
    /// Horizontal space, in em units (`\quad` = 1.0, `\qquad` = 2.0, ...).
    Space(f32),
    /// `\overline`, `\hat`, `\vec`, `\tilde`, `\bar`, `\dot`, `\underline`,
    /// `\overbrace`, ... (see [`AccentKind`]).
    Accent { accent: AccentKind, base: Box<TexNode> },
    /// `\text{}`, `\mathrm`, `\mathbf`, `\mathit`, `\mathbb`, `\mathcal`,
    /// `\mathfrak`, `\mathscr`, `\mathsf`, `\mathtt`, `\boldsymbol`, ...
    Style { style: TextStyle, inner: Box<TexNode> },
    /// Something stacked over / under a base: `\overset{a}{b}`,
    /// `\underset{a}{b}`, `\stackrel{a}{b}`, `{a \atop b}`, and the
    /// extensible arrows `\xrightarrow[below]{above}` (base is the
    /// arrow glyph). Either side may be absent, not both.
    Stack {
        top: Option<Box<TexNode>>,
        base: Box<TexNode>,
        bottom: Option<Box<TexNode>>,
    },
    /// `\big(` … `\Bigg|` sized delimiter: inner drawn at `scale`
    /// times the ambient size (1.2 / 1.6 / 2.0 / 2.4).
    Sized { inner: Box<TexNode>, scale: f32 },
    /// `\cancel{...}` / `\bcancel` / `\xcancel` / `\sout`: inner
    /// with a diagonal (or horizontal) strike drawn over it.
    Cancel { inner: Box<TexNode>, kind: CancelKind },
    /// `\tag{*}` / `\tag*{custom}`: equation tag, shown text
    /// (parenthesised unless starred). Inside `align` / `gathered`
    /// rows renderers move it to the right-hand number column.
    Tag(String),
    /// `\notag` / `\nonumber`: suppress this row's equation number.
    NoTag,
}

/// Strike direction for [`TexNode::Cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelKind {
    /// `\cancel`: bottom-left to top-right (/).
    Up,
    /// `\bcancel`: top-left to bottom-right (\).
    Down,
    /// `\xcancel`: both diagonals.
    Cross,
    /// `\sout`: horizontal strike.
    Strike,
}

/// Sum-like operators: big operators (`\sum`, `\bigcup`, `\oint`, ...)
/// and word operators that take limits (`\lim`, `\sup`, `\det`, ...).
/// Scripts on a `SumLike` become its lower / upper limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SumOp {
    Sum,
    Int,
    Prod,
    Lim,
    Coprod,
    BigCup,
    BigCap,
    BigVee,
    BigWedge,
    BigOplus,
    BigOtimes,
    BigOdot,
    BigUplus,
    BigSqCup,
    Oint,
    Iint,
    Iiint,
    Oiint,
    LimSup,
    LimInf,
    InjLim,
    ProjLim,
    Sup,
    Inf,
    Det,
    Gcd,
    Pr,
}

impl SumOp {
    /// The glyph (or word) every renderer draws for this operator.
    pub fn glyph(self) -> &'static str {
        match self {
            SumOp::Sum => "∑",
            SumOp::Int => "∫",
            SumOp::Prod => "∏",
            SumOp::Lim => "lim",
            SumOp::Coprod => "∐",
            SumOp::BigCup => "⋃",
            SumOp::BigCap => "⋂",
            SumOp::BigVee => "⋁",
            SumOp::BigWedge => "⋀",
            SumOp::BigOplus => "⨁",
            SumOp::BigOtimes => "⨂",
            SumOp::BigOdot => "⨀",
            SumOp::BigUplus => "⨄",
            SumOp::BigSqCup => "⨆",
            SumOp::Oint => "∮",
            SumOp::Iint => "∬",
            SumOp::Iiint => "∭",
            SumOp::Oiint => "∯",
            SumOp::LimSup => "lim sup",
            SumOp::LimInf => "lim inf",
            SumOp::InjLim => "inj lim",
            SumOp::ProjLim => "proj lim",
            SumOp::Sup => "sup",
            SumOp::Inf => "inf",
            SumOp::Det => "det",
            SumOp::Gcd => "gcd",
            SumOp::Pr => "Pr",
        }
    }

    /// Integral-family operators keep their limits at the side
    /// (sub/superscript position) even in display style.
    pub fn is_integral(self) -> bool {
        matches!(
            self,
            SumOp::Int | SumOp::Oint | SumOp::Iint | SumOp::Iiint | SumOp::Oiint
        )
    }

    /// Word operators (`lim`, `sup`, ...) are drawn at text size,
    /// not enlarged like the big glyph operators.
    pub fn is_word(self) -> bool {
        matches!(
            self,
            SumOp::Lim
                | SumOp::LimSup
                | SumOp::LimInf
                | SumOp::InjLim
                | SumOp::ProjLim
                | SumOp::Sup
                | SumOp::Inf
                | SumOp::Det
                | SumOp::Gcd
                | SumOp::Pr
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixKind {
    Plain,
    Paren,
    Bracket,
    VBar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentKind {
    Overline,
    Hat,
    Vec,
    Tilde,
    Bar,
    Dot,
    Ddot,
    Dddot,
    Check,
    Acute,
    Grave,
    Breve,
    Mathring,
    Widehat,
    Widetilde,
    Underline,
    Overbrace,
    Underbrace,
    Overbracket,
    Underbracket,
    Overleftarrow,
    Overrightarrow,
    Overleftrightarrow,
    Underleftarrow,
    Underrightarrow,
    Underleftrightarrow,
}

impl AccentKind {
    /// The mark drawn over (or under) the base.
    pub fn mark(self) -> &'static str {
        match self {
            AccentKind::Overline => "‾",
            AccentKind::Hat | AccentKind::Widehat => "^",
            AccentKind::Vec | AccentKind::Overrightarrow | AccentKind::Underrightarrow => "→",
            AccentKind::Tilde | AccentKind::Widetilde => "~",
            AccentKind::Bar => "¯",
            AccentKind::Dot => "˙",
            AccentKind::Ddot => "¨",
            AccentKind::Dddot => "⃛",
            AccentKind::Check => "ˇ",
            AccentKind::Acute => "´",
            AccentKind::Grave => "`",
            AccentKind::Breve => "˘",
            AccentKind::Mathring => "˚",
            AccentKind::Underline => "‗",
            AccentKind::Overbrace => "⏞",
            AccentKind::Underbrace => "⏟",
            AccentKind::Overbracket => "⎴",
            AccentKind::Underbracket => "⎵",
            AccentKind::Overleftarrow | AccentKind::Underleftarrow => "←",
            AccentKind::Overleftrightarrow | AccentKind::Underleftrightarrow => "↔",
        }
    }

    /// True for accents drawn below the base (`\underline`,
    /// `\underbrace`, ...).
    pub fn is_under(self) -> bool {
        matches!(
            self,
            AccentKind::Underline
                | AccentKind::Underbrace
                | AccentKind::Underbracket
                | AccentKind::Underleftarrow
                | AccentKind::Underrightarrow
                | AccentKind::Underleftrightarrow
        )
    }

    /// True for accents best drawn as a horizontal rule spanning the
    /// base (lines and braces/brackets) rather than a centred glyph.
    pub fn is_line(self) -> bool {
        matches!(
            self,
            AccentKind::Overline
                | AccentKind::Bar
                | AccentKind::Underline
                | AccentKind::Overbrace
                | AccentKind::Underbrace
                | AccentKind::Overbracket
                | AccentKind::Underbracket
        )
    }

    /// Combining character for the plain-text rendering of a
    /// single-character base, when one exists.
    pub fn combining(self) -> Option<char> {
        Some(match self {
            AccentKind::Overline => '\u{0305}',
            AccentKind::Hat | AccentKind::Widehat => '\u{0302}',
            AccentKind::Vec | AccentKind::Overrightarrow => '\u{20d7}',
            AccentKind::Tilde | AccentKind::Widetilde => '\u{0303}',
            AccentKind::Bar => '\u{0304}',
            AccentKind::Dot => '\u{0307}',
            AccentKind::Ddot => '\u{0308}',
            AccentKind::Dddot => '\u{20db}',
            AccentKind::Check => '\u{030c}',
            AccentKind::Acute => '\u{0301}',
            AccentKind::Grave => '\u{0300}',
            AccentKind::Breve => '\u{0306}',
            AccentKind::Mathring => '\u{030a}',
            AccentKind::Underline => '\u{0332}',
            AccentKind::Overleftarrow => '\u{20d6}',
            AccentKind::Overleftrightarrow => '\u{20e1}',
            _ => return None,
        })
    }

    /// Command name, for the plain-text `name(base)` fallback.
    pub fn name(self) -> &'static str {
        match self {
            AccentKind::Overline => "overline",
            AccentKind::Hat => "hat",
            AccentKind::Vec => "vec",
            AccentKind::Tilde => "tilde",
            AccentKind::Bar => "bar",
            AccentKind::Dot => "dot",
            AccentKind::Ddot => "ddot",
            AccentKind::Dddot => "dddot",
            AccentKind::Check => "check",
            AccentKind::Acute => "acute",
            AccentKind::Grave => "grave",
            AccentKind::Breve => "breve",
            AccentKind::Mathring => "mathring",
            AccentKind::Widehat => "widehat",
            AccentKind::Widetilde => "widetilde",
            AccentKind::Underline => "underline",
            AccentKind::Overbrace => "overbrace",
            AccentKind::Underbrace => "underbrace",
            AccentKind::Overbracket => "overbracket",
            AccentKind::Underbracket => "underbracket",
            AccentKind::Overleftarrow => "overleftarrow",
            AccentKind::Overrightarrow => "overrightarrow",
            AccentKind::Overleftrightarrow => "overleftrightarrow",
            AccentKind::Underleftarrow => "underleftarrow",
            AccentKind::Underrightarrow => "underrightarrow",
            AccentKind::Underleftrightarrow => "underleftrightarrow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Normal,
    Rm,
    Bf,
    It,
    Bb,
    Cal,
    Text,
    /// `\mathfrak`
    Frak,
    /// `\mathscr`
    Scr,
    /// `\mathsf` / `\textsf`
    Sf,
    /// `\mathtt` / `\texttt`
    Tt,
    /// `\mathbfit`
    BfIt,
    /// `\mathbfsf`
    BfSf,
    /// `\textsc` (small caps; MathML has no variant, rendered normal)
    Sc,
}

/// A parsed formula: the top-level node list.
#[derive(Debug, Clone, PartialEq)]
pub struct TexDoc {
    pub nodes: Vec<TexNode>,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Maximum parser recursion depth, counted in nested
/// sequence / argument / atom entries. One level of `\frac{...}{...}`
/// nesting costs about 3 entries and one level of bare `{{{...}}}`,
/// `\left(...\right)` or environment nesting about 2, so this allows
/// roughly 64 nested fractions or 96 nested brace groups — far beyond
/// any real document — while guaranteeing the parser, the renderers
/// and `Drop` of the resulting tree stay inside even a 2 MiB thread
/// stack in a debug build (measured: the parser's per-level frames
/// are several KiB unoptimised, which is what sets this value).
/// Input nested deeper than this is rejected with `Err` (the caller
/// shows the source verbatim) instead of overflowing the stack.
pub const MAX_TEX_DEPTH: usize = 192;

/// Maximum `^` / `_` / `'` chain on one atom (`x^a^a^a...`). The
/// chain is parsed flat but builds a tree as deep as it is long.
const MAX_TEX_SCRIPTS: usize = 128;

/// Parse a TeX math string into a [`TexDoc`].
///
/// Unknown commands degrade to a visible `\name` placeholder (their
/// braced arguments are still parsed), so one unsupported command does
/// not reject the whole formula. Returns `Err` with a readable message
/// only for structural problems — mismatched braces / delimiters /
/// environments, missing arguments, or nesting past [`MAX_TEX_DEPTH`];
/// the caller should fall back to displaying the source verbatim in
/// that case.
pub fn parse_tex(src: &str) -> Result<TexDoc, String> {
    let mut ctx = TexContext::new();
    parse_tex_with_context(src, &mut ctx)
}

/// One user macro (`\newcommand` / `\def`): parameter count, the
/// optional-argument default for `#1` when present, and the raw body
/// with `#1`…`#9` placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroDef {
    pub params: usize,
    pub default: Option<String>,
    pub body: String,
}

/// Document-level TeX state shared across formula blocks: the macro
/// table (`\newcommand` in one block is usable in later blocks), the
/// label → equation-number map (`\label` / `\ref` / `\eqref`), and
/// the running equation counter (`align` numbering continues across
/// blocks; `\setcounter{equation}{n}` in any block resets it).
#[derive(Debug, Clone, Default)]
pub struct TexContext {
    pub macros: std::collections::HashMap<String, MacroDef>,
    pub labels: std::collections::HashMap<String, String>,
    pub eq_counter: usize,
}

impl TexContext {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Parse with shared document state (see [`TexContext`]). Macro
/// definitions in `src` are registered into `ctx` and removed from
/// the rendered output; uses are expanded before parsing. Labels
/// defined later in the same formula still resolve (a probe parse
/// collects them first), as do labels from earlier blocks in `ctx`.
pub fn parse_tex_with_context(src: &str, ctx: &mut TexContext) -> Result<TexDoc, String> {
    // Probe pass: collect this formula's labels (with their numbers)
    // so a `\ref` before its `\label` resolves too.
    let mut probe = ctx.clone();
    let probe_src = expand_tex_macros(src, &mut probe.macros);
    let _ = parse_expanded(&probe_src, &mut probe);
    for (k, v) in probe.labels {
        ctx.labels.insert(k, v);
    }
    let expanded = expand_tex_macros(src, &mut ctx.macros);
    parse_expanded(&expanded, ctx)
}

fn parse_expanded(src: &str, ctx: &mut TexContext) -> Result<TexDoc, String> {
    let mut p = Parser {
        chars: src.chars().collect(),
        pos: 0,
        depth: 0,
        pending_switches: Vec::new(),
        labels: &mut ctx.labels,
        eq_counter: &mut ctx.eq_counter,
    };
    let nodes = p.parse_sequence(Stop::default())?;
    p.skip_ws();
    if p.pos < p.chars.len() {
        return Err(format!("unexpected trailing input at character {}", p.pos));
    }
    // A top-level `\tag{*} \label{a}` pair (display block without an
    // environment) registers the tag as the label's number.
    let mut tag: Option<String> = None;
    for n in &nodes {
        match n {
            TexNode::Tag(t) => tag = Some(t.clone()),
            TexNode::Label(name) => {
                if let Some(t) = &tag {
                    let num = t.trim().trim_start_matches('(').trim_end_matches(')');
                    ctx.labels.insert(name.clone(), num.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(TexDoc { nodes })
}

/// The `\tag` / `\notag` carried by an environment row, if any
/// (searched through groups, but not into nested environments,
/// whose tags belong to their own rows).
pub fn row_tag_info(row: &[TexNode]) -> (Option<String>, bool) {
    fn walk(node: &TexNode, tag: &mut Option<String>, notag: &mut bool) {
        match node {
            TexNode::Tag(t) => *tag = Some(t.clone()),
            TexNode::NoTag => *notag = true,
            TexNode::Group(nodes) => {
                for n in nodes {
                    walk(n, tag, notag);
                }
            }
            _ => {}
        }
    }
    let (mut tag, mut notag) = (None, false);
    for cell in row {
        walk(cell, &mut tag, &mut notag);
    }
    (tag, notag)
}

/// Clone environment rows with `\tag` / `\notag` nodes removed
/// (renderers draw the tag in the number column instead).
pub fn strip_row_tags(rows: &[Vec<TexNode>]) -> Vec<Vec<TexNode>> {
    fn strip(node: &TexNode) -> Option<TexNode> {
        match node {
            TexNode::Tag(_) | TexNode::NoTag => None,
            TexNode::Group(nodes) => Some(TexNode::Group(
                nodes.iter().filter_map(strip).collect(),
            )),
            other => Some(other.clone()),
        }
    }
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|cell| strip(cell).unwrap_or(TexNode::Group(Vec::new())))
                .collect()
        })
        .collect()
}

/// Per-row number-column labels for an `align`-like environment:
/// a `\tag` wins, `\notag` suppresses, otherwise numbered rows
/// count up from `start` (tagged / suppressed rows do not consume
/// a number, matching LaTeX).
pub fn align_row_labels(
    rows: &[Vec<TexNode>],
    numbered: bool,
    start: usize,
) -> Vec<Option<String>> {
    let mut counter = start.saturating_sub(1);
    rows.iter()
        .map(|row| {
            let (tag, notag) = row_tag_info(row);
            if let Some(t) = tag {
                Some(t)
            } else if notag || !numbered {
                None
            } else {
                counter += 1;
                Some(format!("({})", counter))
            }
        })
        .collect()
}

/// All `\label{...}` names inside a node tree.
fn collect_labels(node: &TexNode, out: &mut Vec<String>) {
    match node {
        TexNode::Label(name) => out.push(name.clone()),
        TexNode::Group(nodes) => {
            for n in nodes {
                collect_labels(n, out);
            }
        }
        TexNode::Sup { base, sup } => {
            collect_labels(base, out);
            collect_labels(sup, out);
        }
        TexNode::Sub { base, sub } => {
            collect_labels(base, out);
            collect_labels(sub, out);
        }
        TexNode::SupSub { base, sup, sub } => {
            collect_labels(base, out);
            collect_labels(sup, out);
            collect_labels(sub, out);
        }
        TexNode::Align { rows, .. }
        | TexNode::Array { rows, .. }
        | TexNode::Cases { rows }
        | TexNode::Gathered { rows }
        | TexNode::Multline { rows }
        | TexNode::Matrix { rows, .. } => {
            for row in rows {
                for cell in row {
                    collect_labels(cell, out);
                }
            }
        }
        TexNode::Frac { num, den, .. } => {
            collect_labels(num, out);
            collect_labels(den, out);
        }
        TexNode::Sqrt { radicand, index } => {
            collect_labels(radicand, out);
            if let Some(i) = index {
                collect_labels(i, out);
            }
        }
        TexNode::SumLike { lower, upper, .. } => {
            if let Some(l) = lower {
                collect_labels(l, out);
            }
            if let Some(u) = upper {
                collect_labels(u, out);
            }
        }
        TexNode::Binom { left, right } => {
            collect_labels(left, out);
            collect_labels(right, out);
        }
        TexNode::Delimited { inner, .. }
        | TexNode::DisplayStyle { inner, .. }
        | TexNode::Color { inner, .. }
        | TexNode::Boxed { inner }
        | TexNode::ColorBox { inner, .. }
        | TexNode::Style { inner, .. }
        | TexNode::Sized { inner, .. }
        | TexNode::Cancel { inner, .. } => collect_labels(inner, out),
        TexNode::Accent { base, .. } => collect_labels(base, out),
        TexNode::Stack { top, base, bottom } => {
            if let Some(t) = top {
                collect_labels(t, out);
            }
            collect_labels(base, out);
            if let Some(b) = bottom {
                collect_labels(b, out);
            }
        }
        _ => {}
    }
}

/// Render a parsed formula as MathML, wrapped in a `<math>` element.
pub fn tex_to_mathml(doc: &TexDoc) -> String {
    let mut out = String::from("<math xmlns=\"http://www.w3.org/1998/Math/MathML\">");
    out.push_str(&nodes_to_mathml(&doc.nodes));
    out.push_str("</math>");
    out
}

/// Render a parsed formula as a plain-text approximation.
pub fn tex_to_plain(doc: &TexDoc) -> String {
    nodes_to_plain(&doc.nodes)
}

/// Render a parsed formula as a self-contained inline SVG
/// (Typora's "Use SVG" for plain HTML, R7 review P1-2).
/// This is a small box-layout renderer over the same
/// `TexNode` tree the MathML renderer walks: fractions get
/// a bar, roots a vinculum, scripts shrink and shift,
/// matrices/align stack as grids. Text runs carry a
/// `textLength` matching the estimated advance so a
/// different serif face on the viewing machine cannot make
/// neighbouring boxes overlap. Colour is `currentColor`,
/// so the formula follows the surrounding text colour.
pub fn tex_to_svg(doc: &TexDoc) -> String {
    let b = svg_layout_nodes(&doc.nodes, 16.0, "");
    let w = (b.w + 2.0).max(1.0);
    let h = (b.above + b.below + 2.0).max(1.0);
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.1}\" height=\"{h:.1}\" \
         viewBox=\"0 0 {w:.1} {h:.1}\" role=\"img\" fill=\"currentColor\" \
         font-family=\"'Times New Roman', Times, serif\" \
         style=\"vertical-align:{:.1}px\"><g transform=\"translate(1,{:.1})\">{}</g></svg>",
        -b.below,
        b.above + 1.0,
        b.body
    )
}

/// One laid-out SVG box: width plus height above / depth
/// below the baseline. `body` is drawn with the origin at
/// the box's left edge on the baseline, y growing down.
struct SvgBox {
    w: f32,
    above: f32,
    below: f32,
    body: String,
}

impl SvgBox {
    fn empty() -> Self {
        SvgBox { w: 0.0, above: 0.0, below: 0.0, body: String::new() }
    }
    fn height(&self) -> f32 {
        self.above + self.below
    }
    /// Move the box `dx` right and `dy` down (negative up).
    fn shifted(self, dx: f32, dy: f32) -> Self {
        SvgBox {
            w: self.w,
            above: self.above - dy,
            below: self.below + dy,
            body: if self.body.is_empty() {
                self.body
            } else {
                format!("<g transform=\"translate({dx:.1},{dy:.1})\">{}</g>", self.body)
            },
        }
    }
}

/// Estimated advance of a text run at `size` px in a serif
/// face; paired with `textLength` so the estimate is also
/// the rendered width.
fn svg_text_width(text: &str, size: f32) -> f32 {
    let factor = |c: char| -> f32 {
        match c {
            ' ' => 0.30,
            'i' | 'j' | 'l' | '|' | '!' | '\'' => 0.30,
            'm' | 'w' => 0.82,
            'M' | 'W' => 0.92,
            '0'..='9' => 0.55,
            'a'..='z' => 0.50,
            'A'..='Z' => 0.68,
            '+' | '-' | '=' | '<' | '>' | '±' | '×' | '÷' | '≤' | '≥' | '≠' | '≈'
            | '→' | '←' | '↔' | '⇒' | '⇔' | '∈' | '∉' | '⊂' | '⊃' | '∪' | '∩' => 0.78,
            '(' | ')' | '[' | ']' | '{' | '}' => 0.40,
            ',' | '.' | ':' | ';' => 0.32,
            _ if (c as u32) >= 0x2E80 => 0.95,
            _ => 0.58,
        }
    };
    text.chars().map(factor).sum::<f32>() * size
}

fn svg_text(text: &str, size: f32, attrs: &str) -> SvgBox {
    if text.is_empty() {
        return SvgBox::empty();
    }
    let w = svg_text_width(text, size);
    SvgBox {
        w,
        above: size * 0.78,
        below: size * 0.22,
        body: format!(
            "<text x=\"0\" y=\"0\" font-size=\"{size:.1}\" textLength=\"{w:.1}\" \
             lengthAdjust=\"spacingAndGlyphs\"{attrs}>{}</text>",
            escape_xml(text)
        ),
    }
}

/// Horizontal sequence of boxes on a shared baseline.
fn svg_seq(boxes: Vec<SvgBox>) -> SvgBox {
    let mut out = SvgBox::empty();
    let mut x = 0.0;
    for b in boxes {
        out.above = out.above.max(b.above);
        out.below = out.below.max(b.below);
        if !b.body.is_empty() {
            out.body.push_str(&format!(
                "<g transform=\"translate({x:.1},0)\">{}</g>",
                b.body
            ));
        }
        x += b.w;
    }
    out.w = x;
    out
}

/// Centre `b` horizontally inside width `w`.
fn svg_centered(b: SvgBox, w: f32) -> SvgBox {
    let dx = ((w - b.w) / 2.0).max(0.0);
    let mut b = b.shifted(dx, 0.0);
    b.w = w.max(b.w);
    b
}

fn svg_line(x1: f32, y1: f32, x2: f32, y2: f32, width: f32) -> String {
    format!(
        "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" \
         stroke=\"currentColor\" stroke-width=\"{width:.2}\"/>"
    )
}

/// A delimiter glyph stretched to `height`, baseline centred
/// on the math axis of a box with the given above/below.
fn svg_delim(c: char, above: f32, below: f32, size: f32) -> SvgBox {
    let height = (above + below).max(size);
    let glyph_size = height * 1.05;
    let w = size * 0.45;
    // Glyph ink spans roughly [baseline-0.78em, baseline+0.22em];
    // place it so that span covers [-above, below].
    let dy = -above + glyph_size * 0.78;
    let mut b = svg_text(&c.to_string(), glyph_size, "");
    b.w = w;
    b.above = above;
    b.below = below;
    b.body = format!(
        "<g transform=\"translate(0,{dy:.1})\"><text x=\"0\" y=\"0\" \
         font-size=\"{glyph_size:.1}\" textLength=\"{w:.1}\" \
         lengthAdjust=\"spacingAndGlyphs\">{}</text></g>",
        escape_xml(&c.to_string())
    );
    b
}

/// Grid of cells (matrix / array / align / cases / gathered
/// / multline). `aligns` is per-column `l`/`c`/`r`;
/// `labels` adds a right-hand equation-number column.
fn svg_grid(
    rows: Vec<Vec<SvgBox>>,
    aligns: &[char],
    labels: &[Option<String>],
    size: f32,
    rules: &[u8],
) -> SvgBox {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let gap_x = size * 0.7;
    let gap_y = size * 0.35;
    let mut col_w = vec![0.0f32; cols];
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            col_w[i] = col_w[i].max(cell.w);
        }
    }
    let label_w = labels
        .iter()
        .flatten()
        .map(|l| svg_text_width(l, size * 0.9))
        .fold(0.0f32, f32::max);
    let label_gap = if label_w > 0.0 { size * 1.2 } else { 0.0 };
    let grid_w: f32 = col_w.iter().sum::<f32>()
        + gap_x * cols.saturating_sub(1) as f32
        + label_gap
        + label_w;
    let row_h: Vec<f32> = rows
        .iter()
        .map(|r| r.iter().map(|c| c.height()).fold(size, f32::max))
        .collect();
    let total_h: f32 =
        row_h.iter().sum::<f32>() + gap_y * rows.len().saturating_sub(1) as f32;
    let mut body = String::new();
    // Vertical array rules.
    let mut rule_x = 0.0;
    for (i, &count) in rules.iter().enumerate() {
        for k in 0..count {
            let x = rule_x + k as f32 * 3.0;
            body.push_str(&svg_line(x, -total_h / 2.0, x, total_h / 2.0, 0.8));
        }
        if count > 0 {
            rule_x += count as f32 * 3.0 + 2.0;
        }
        if i < cols {
            rule_x += col_w[i] + gap_x;
        }
    }
    let mut y = -total_h / 2.0;
    for (ri, row) in rows.into_iter().enumerate() {
        let baseline = y + row_h[ri] * 0.72;
        let mut x = 0.0;
        for (ci, cell) in row.into_iter().enumerate() {
            let dx = match aligns.get(ci).copied().unwrap_or('c') {
                'l' => x,
                'r' => x + (col_w[ci] - cell.w).max(0.0),
                _ => x + ((col_w[ci] - cell.w) / 2.0).max(0.0),
            };
            if !cell.body.is_empty() {
                body.push_str(&format!(
                    "<g transform=\"translate({dx:.1},{baseline:.1})\">{}</g>",
                    cell.body
                ));
            }
            x += col_w[ci] + gap_x;
        }
        if let Some(Some(label)) = labels.get(ri) {
            let lw = svg_text_width(label, size * 0.9);
            let lx = grid_w - lw;
            body.push_str(&format!(
                "<g transform=\"translate({lx:.1},{baseline:.1})\">{}</g>",
                svg_text(label, size * 0.9, "").body
            ));
        }
        y += row_h[ri] + gap_y;
    }
    SvgBox { w: grid_w, above: total_h / 2.0, below: total_h / 2.0, body }
}

fn svg_layout_nodes(nodes: &[TexNode], size: f32, attrs: &str) -> SvgBox {
    svg_seq(nodes.iter().map(|n| svg_layout_node(n, size, attrs)).collect())
}

fn svg_layout_node(node: &TexNode, size: f32, attrs: &str) -> SvgBox {
    match node {
        TexNode::Text(t) | TexNode::Symbol(t) => svg_text(t, size, attrs),
        TexNode::Group(nodes) => svg_layout_nodes(nodes, size, attrs),
        TexNode::OperatorName(name) => {
            svg_text(name, size, &format!("{attrs} font-style=\"normal\""))
        }
        TexNode::Space(w) => SvgBox {
            w: (w.max(0.0)) * size,
            ..SvgBox::empty()
        },
        TexNode::Label(_) | TexNode::NoTag => SvgBox::empty(),
        TexNode::Tag(tag) => {
            let mut b = svg_text(tag, size * 0.9, attrs);
            b = b.shifted(size * 1.2, 0.0);
            b.w += size * 1.2;
            b
        }
        TexNode::Sup { base, sup } => {
            let base = svg_layout_node(base, size, attrs);
            let sup = svg_layout_node(sup, size * 0.7, attrs)
                .shifted(base.w, -size * 0.45);
            let mut out = svg_seq(vec![
                SvgBox { w: base.w, above: base.above, below: base.below, body: base.body },
                SvgBox { w: sup.w, above: sup.above, below: sup.below, body: String::new() },
            ]);
            out.body.push_str(&sup.body);
            out.above = out.above.max(sup.above);
            out
        }
        TexNode::Sub { base, sub } => {
            let base = svg_layout_node(base, size, attrs);
            let sub = svg_layout_node(sub, size * 0.7, attrs)
                .shifted(base.w, size * 0.28);
            let mut out = svg_seq(vec![
                SvgBox { w: base.w, above: base.above, below: base.below, body: base.body },
                SvgBox { w: sub.w, above: sub.above, below: sub.below, body: String::new() },
            ]);
            out.body.push_str(&sub.body);
            out.below = out.below.max(sub.below);
            out
        }
        TexNode::SupSub { base, sup, sub } => {
            let base = svg_layout_node(base, size, attrs);
            let sup = svg_layout_node(sup, size * 0.7, attrs)
                .shifted(base.w, -size * 0.45);
            let sub = svg_layout_node(sub, size * 0.7, attrs)
                .shifted(base.w, size * 0.28);
            let script_w = sup.w.max(sub.w);
            let mut out = SvgBox {
                w: base.w + script_w,
                above: base.above.max(sup.above),
                below: base.below.max(sub.below),
                body: base.body,
            };
            out.body.push_str(&sup.body);
            out.body.push_str(&sub.body);
            out
        }
        TexNode::Frac { num, den, display } => {
            let inner = if *display { size } else { size * 0.88 };
            let num = svg_layout_node(num, inner, attrs);
            let den = svg_layout_node(den, inner, attrs);
            let w = num.w.max(den.w) + size * 0.35;
            let bar_y = -size * 0.25;
            // Numerator depth ends just above the bar line.
            let num_below = num.below;
            let num = svg_centered(num, w)
                .shifted(0.0, bar_y - size * 0.14 - num_below);
            let den_above = den.above;
            let den = svg_centered(den, w).shifted(0.0, bar_y + size * 0.14 + den_above);
            let mut body = num.body.clone();
            body.push_str(&svg_line(0.0, bar_y, w, bar_y, (size * 0.045).max(0.7)));
            body.push_str(&den.body);
            SvgBox { w, above: num.above, below: den.below, body }
        }
        TexNode::Binom { left, right } => {
            let top = svg_layout_node(left, size * 0.88, attrs);
            let bottom = svg_layout_node(right, size * 0.88, attrs);
            let w = top.w.max(bottom.w) + size * 0.3;
            let top = svg_centered(top, w).shifted(0.0, -size * 0.55);
            let bottom = svg_centered(bottom, w).shifted(0.0, size * 0.55);
            let inner = SvgBox {
                w,
                above: top.above,
                below: bottom.below,
                body: format!("{}{}", top.body, bottom.body),
            };
            svg_seq(vec![
                svg_delim('(', inner.above, inner.below, size),
                inner,
                svg_delim(')', top.above, bottom.below, size),
            ])
        }
        TexNode::Sqrt { radicand, index } => {
            let rad = svg_layout_node(radicand, size, attrs);
            let sign_w = size * 0.62;
            let top_y = -rad.above - size * 0.14;
            let mut body = String::new();
            // Radical sign as a polyline: hook, dip, rise to
            // the vinculum over the radicand.
            let dip_y = rad.below;
            body.push_str(&format!(
                "<polyline points=\"{:.1},{:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{:.1}\" \
                 fill=\"none\" stroke=\"currentColor\" stroke-width=\"{:.2}\"/>",
                0.0,
                -size * 0.1,
                sign_w * 0.35,
                -size * 0.1,
                sign_w * 0.62,
                dip_y,
                sign_w,
                top_y,
                (size * 0.05).max(0.8)
            ));
            body.push_str(&svg_line(
                sign_w,
                top_y,
                sign_w + rad.w + size * 0.12,
                top_y,
                (size * 0.045).max(0.7),
            ));
            let rad = rad.shifted(sign_w + size * 0.06, 0.0);
            body.push_str(&rad.body);
            let mut above = -top_y;
            if let Some(index) = index {
                let idx = svg_layout_node(index, size * 0.62, attrs)
                    .shifted(0.0, top_y + size * 0.35);
                above = above.max(idx.above);
                body.push_str(&idx.body);
            }
            SvgBox {
                w: sign_w + rad.w + size * 0.18,
                above,
                below: rad.below,
                body,
            }
        }
        TexNode::SumLike { op, lower, upper } => {
            let op_size = if op.is_word() { size } else { size * 1.45 };
            let op_box = svg_text(op.glyph(), op_size, attrs);
            if op.is_integral() {
                // Limits at the side, like scripts.
                let mut boxes = vec![op_box];
                let mut scripts = Vec::new();
                if let Some(u) = upper {
                    scripts.push(
                        svg_layout_node(u, size * 0.7, attrs).shifted(0.0, -size * 0.5),
                    );
                }
                if let Some(l) = lower {
                    scripts.push(
                        svg_layout_node(l, size * 0.7, attrs).shifted(0.0, size * 0.32),
                    );
                }
                if !scripts.is_empty() {
                    let w = scripts.iter().map(|b| b.w).fold(0.0f32, f32::max);
                    let above = scripts.iter().map(|b| b.above).fold(0.0f32, f32::max);
                    let below = scripts.iter().map(|b| b.below).fold(0.0f32, f32::max);
                    let body: String = scripts.into_iter().map(|b| b.body).collect();
                    boxes.push(SvgBox { w, above, below, body });
                }
                return svg_seq(boxes);
            }
            let upper_b = upper
                .as_ref()
                .map(|u| svg_layout_node(u, size * 0.72, attrs));
            let lower_b = lower
                .as_ref()
                .map(|l| svg_layout_node(l, size * 0.72, attrs));
            let w = op_box
                .w
                .max(upper_b.as_ref().map_or(0.0, |b| b.w))
                .max(lower_b.as_ref().map_or(0.0, |b| b.w));
            let mut body = String::new();
            let mut above = op_box.above;
            let mut below = op_box.below;
            if let Some(u) = upper_b {
                let u = svg_centered(u, w);
                let dy = -op_box.above - size * 0.08 - u.below;
                let u = u.shifted(0.0, dy);
                above = above.max(u.above);
                body.push_str(&u.body);
            }
            let op_below = op_box.below;
            body.push_str(&svg_centered(op_box, w).body);
            if let Some(l) = lower_b {
                let l = svg_centered(l, w);
                let dy = op_below + size * 0.08 + l.above;
                let l = l.shifted(0.0, dy);
                below = below.max(l.below);
                body.push_str(&l.body);
            }
            SvgBox { w, above, below, body }
        }
        TexNode::Matrix { rows, kind } => {
            let cells: Vec<Vec<SvgBox>> = rows
                .iter()
                .map(|r| r.iter().map(|c| svg_layout_node(c, size * 0.95, attrs)).collect())
                .collect();
            let grid = svg_grid(cells, &[], &[], size, &[]);
            let (l, r) = match kind {
                MatrixKind::Plain => (None, None),
                MatrixKind::Paren => (Some('('), Some(')')),
                MatrixKind::Bracket => (Some('['), Some(']')),
                MatrixKind::VBar => (Some('|'), Some('|')),
            };
            let mut boxes = Vec::new();
            if let Some(l) = l {
                boxes.push(svg_delim(l, grid.above, grid.below, size));
            }
            let (above, below) = (grid.above, grid.below);
            boxes.push(grid);
            if let Some(r) = r {
                boxes.push(svg_delim(r, above, below, size));
            }
            svg_seq(boxes)
        }
        TexNode::Align { rows, numbered, start } => {
            let labels = align_row_labels(rows, *numbered, *start);
            let clean = strip_row_tags(rows);
            let cells: Vec<Vec<SvgBox>> = clean
                .iter()
                .map(|r| r.iter().map(|c| svg_layout_node(c, size, attrs)).collect())
                .collect();
            // Align columns alternate right/left in LaTeX.
            let cols = cells.iter().map(|r| r.len()).max().unwrap_or(0);
            let aligns: Vec<char> =
                (0..cols).map(|i| if i % 2 == 0 { 'r' } else { 'l' }).collect();
            svg_grid(cells, &aligns, &labels, size, &[])
        }
        TexNode::Array { rows, aligns, rules, .. } => {
            let cells: Vec<Vec<SvgBox>> = rows
                .iter()
                .map(|r| r.iter().map(|c| svg_layout_node(c, size * 0.95, attrs)).collect())
                .collect();
            svg_grid(cells, aligns, &[], size, rules)
        }
        TexNode::Cases { rows } => {
            let cells: Vec<Vec<SvgBox>> = rows
                .iter()
                .map(|r| r.iter().map(|c| svg_layout_node(c, size * 0.95, attrs)).collect())
                .collect();
            let cols = cells.iter().map(|r| r.len()).max().unwrap_or(0);
            let aligns = vec!['l'; cols];
            let grid = svg_grid(cells, &aligns, &[], size, &[]);
            let brace = svg_delim('{', grid.above, grid.below, size);
            svg_seq(vec![brace, grid])
        }
        TexNode::Gathered { rows } | TexNode::Multline { rows } => {
            let multline = matches!(node, TexNode::Multline { .. });
            let labels: Vec<Option<String>> =
                rows.iter().map(|r| row_tag_info(r).0).collect();
            let clean = strip_row_tags(rows);
            let cells: Vec<Vec<SvgBox>> = clean
                .iter()
                .map(|r| {
                    vec![svg_seq(
                        r.iter().map(|c| svg_layout_node(c, size, attrs)).collect(),
                    )]
                })
                .collect();
            let n = cells.len();
            // Per-row alignment is approximated by the single
            // column alignment of the widest row for gathered;
            // multline rows keep their own alignment via the
            // column rule below (first left, last right).
            let align = if multline && n > 1 { 'l' } else { 'c' };
            svg_grid(cells, &[align], &labels, size, &[])
        }
        TexNode::Delimited { left, inner, right } => {
            let inner = svg_layout_node(inner, size, attrs);
            let mut boxes = Vec::new();
            if let Some(l) = left {
                boxes.push(svg_delim(*l, inner.above, inner.below, size));
            }
            let (above, below) = (inner.above, inner.below);
            boxes.push(inner);
            if let Some(r) = right {
                boxes.push(svg_delim(*r, above, below, size));
            }
            svg_seq(boxes)
        }
        TexNode::DisplayStyle { inner, display } => {
            svg_layout_node(inner, if *display { size * 1.08 } else { size * 0.92 }, attrs)
        }
        TexNode::Color { color, inner } => {
            let safe: String = color
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '#')
                .collect();
            svg_layout_node(inner, size, &format!("{attrs} fill=\"{safe}\""))
        }
        TexNode::Boxed { inner } => {
            let inner = svg_layout_node(inner, size, attrs);
            let pad = size * 0.22;
            let body = format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" \
                 fill=\"none\" stroke=\"currentColor\" stroke-width=\"0.8\"/>{}",
                -pad,
                -inner.above - pad,
                inner.w + pad * 2.0,
                inner.height() + pad * 2.0,
                inner.body
            );
            SvgBox {
                w: inner.w + pad * 2.0,
                above: inner.above + pad,
                below: inner.below + pad,
                body: format!("<g transform=\"translate({pad:.1},0)\">{body}</g>"),
            }
        }
        TexNode::ColorBox { bg, frame, inner } => {
            let inner = svg_layout_node(inner, size, attrs);
            let pad = size * 0.22;
            let safe_bg: String =
                bg.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '#').collect();
            let stroke = frame
                .as_ref()
                .map(|f| {
                    let safe: String =
                        f.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '#').collect();
                    format!(" stroke=\"{safe}\" stroke-width=\"0.8\"")
                })
                .unwrap_or_default();
            let body = format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" \
                 fill=\"{safe_bg}\"{stroke}/>{}",
                -pad,
                -inner.above - pad,
                inner.w + pad * 2.0,
                inner.height() + pad * 2.0,
                inner.body
            );
            SvgBox {
                w: inner.w + pad * 2.0,
                above: inner.above + pad,
                below: inner.below + pad,
                body: format!("<g transform=\"translate({pad:.1},0)\">{body}</g>"),
            }
        }
        TexNode::Accent { accent, base } => {
            let base = svg_layout_node(base, size, attrs);
            if accent.is_line() {
                let y = if accent.is_under() {
                    base.below + size * 0.14
                } else {
                    -base.above - size * 0.14
                };
                let mut body = base.body.clone();
                body.push_str(&svg_line(0.0, y, base.w, y, (size * 0.045).max(0.7)));
                return SvgBox {
                    w: base.w,
                    above: if accent.is_under() { base.above } else { -y + size * 0.05 },
                    below: if accent.is_under() { y + size * 0.05 } else { base.below },
                    body,
                };
            }
            let mark = svg_text(accent.mark(), size * 0.8, attrs);
            let w = base.w.max(mark.w);
            let base = svg_centered(base, w);
            let mark = svg_centered(mark, w);
            if accent.is_under() {
                let dy = base.below + size * 0.1 + mark.above;
                let mark = mark.shifted(0.0, dy);
                SvgBox {
                    w,
                    above: base.above,
                    below: mark.below,
                    body: format!("{}{}", base.body, mark.body),
                }
            } else {
                let dy = -base.above - size * 0.06 - mark.below;
                let mark = mark.shifted(0.0, dy);
                SvgBox {
                    w,
                    above: mark.above,
                    below: base.below,
                    body: format!("{}{}", base.body, mark.body),
                }
            }
        }
        TexNode::Style { style, inner } => {
            let extra = match style {
                TextStyle::Bf => " font-weight=\"bold\"",
                TextStyle::It => " font-style=\"italic\"",
                TextStyle::BfIt => " font-weight=\"bold\" font-style=\"italic\"",
                TextStyle::Sf => " font-family=\"Helvetica, Arial, sans-serif\"",
                TextStyle::BfSf => {
                    " font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\""
                }
                TextStyle::Tt => " font-family=\"Menlo, Consolas, monospace\"",
                _ => "",
            };
            svg_layout_node(inner, size, &format!("{attrs}{extra}"))
        }
        TexNode::Stack { top, base, bottom } => {
            let base = svg_layout_node(base, size, attrs);
            let top_b = top.as_ref().map(|t| svg_layout_node(t, size * 0.72, attrs));
            let bottom_b =
                bottom.as_ref().map(|b| svg_layout_node(b, size * 0.72, attrs));
            let w = base
                .w
                .max(top_b.as_ref().map_or(0.0, |b| b.w))
                .max(bottom_b.as_ref().map_or(0.0, |b| b.w));
            let base = svg_centered(base, w);
            let mut body = base.body.clone();
            let mut above = base.above;
            let mut below = base.below;
            if let Some(t) = top_b {
                let t = svg_centered(t, w);
                let dy = -base.above - size * 0.06 - t.below;
                let t = t.shifted(0.0, dy);
                above = above.max(t.above);
                body.push_str(&t.body);
            }
            if let Some(b) = bottom_b {
                let b = svg_centered(b, w);
                let dy = base.below + size * 0.06 + b.above;
                let b = b.shifted(0.0, dy);
                below = below.max(b.below);
                body.push_str(&b.body);
            }
            SvgBox { w, above, below, body }
        }
        TexNode::Sized { inner, scale } => {
            svg_layout_node(inner, size * scale.clamp(0.5, 3.0), attrs)
        }
        TexNode::Cancel { inner, kind } => {
            let inner = svg_layout_node(inner, size, attrs);
            let (x1, y1, x2, y2) = match kind {
                CancelKind::Up => (0.0, inner.below, inner.w, -inner.above),
                CancelKind::Down => (0.0, -inner.above, inner.w, inner.below),
                CancelKind::Cross => (0.0, inner.below, inner.w, -inner.above),
                CancelKind::Strike => {
                    (0.0, -size * 0.25, inner.w, -size * 0.25)
                }
            };
            let mut body = inner.body.clone();
            body.push_str(&svg_line(x1, y1, x2, y2, (size * 0.045).max(0.7)));
            if matches!(kind, CancelKind::Cross) {
                body.push_str(&svg_line(
                    0.0,
                    -inner.above,
                    inner.w,
                    inner.below,
                    (size * 0.045).max(0.7),
                ));
            }
            SvgBox { w: inner.w, above: inner.above, below: inner.below, body }
        }
    }
}

// ---------------------------------------------------------------------------
// Macro expansion (\newcommand / \renewcommand / \def / \let)
// ---------------------------------------------------------------------------

/// Expand user macros in `src`, registering definitions into
/// `macros` (so later formula blocks can use them) and removing the
/// definitions themselves from the output. Supports
/// `\newcommand{\R}{...}`, `\newcommand{\vect}[1]{\mathbf{#1}}`,
/// an optional-argument default (`[2][x]`), `\renewcommand`,
/// `\providecommand`, `\def\R{...}`, `\def\foo#1#2{...}`, `\gdef`,
/// and `\let\a\b`. Recursive / explosive macros are capped: past
/// the depth or expansion budget the macro name is left as a
/// visible `\name` placeholder instead of hanging or overflowing.
/// Strip TeX `%` comments (to end of line). `\%` is an escaped
/// percent and stays; `\\%` is a row break followed by a comment.
/// `\verb|...|` content is copied verbatim. The newline ending a
/// comment is kept (whitespace in math, a space in `\text{...}`).
pub fn strip_tex_comments(src: &str) -> String {
    if !src.contains('%') {
        return src.to_string();
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            // \verb<d>...<d> / \verb*<d>...<d>: verbatim. The
            // delimiter must not be a letter, so \verbatim /
            // \verbxxx macros are not mistaken for \verb.
            let rest: String = chars[i + 1..].iter().take(5).collect();
            if rest.starts_with("verb")
                && chars
                    .get(i + 5)
                    .is_some_and(|c| *c == '*' || !c.is_ascii_alphabetic())
            {
                let mut j = i + 5;
                if chars.get(j) == Some(&'*') {
                    j += 1;
                }
                if let Some(&delim) = chars.get(j) {
                    out.extend(&chars[i..=j]);
                    i = j + 1;
                    while i < chars.len() && chars[i] != delim {
                        out.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    }
                    continue;
                }
            }
            // \url{...} / \href{...}: a % inside the braces is
            // part of the URL (percent-encoding), not a comment.
            let word: String = chars[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            if matches!(word.as_str(), "url" | "href" | "nolinkurl") {
                let mut j = i + 1 + word.len();
                // Optional [..] argument, then the URL brace
                // group (href's second group is link text, where
                // % keeps its comment meaning).
                let mut groups = 0;
                loop {
                    while chars.get(j).is_some_and(|c| c.is_whitespace()) {
                        j += 1;
                    }
                    match chars.get(j) {
                        Some('{') => {
                            groups += 1;
                            let mut depth = 0usize;
                            while j < chars.len() {
                                match chars[j] {
                                    '\\' => j += 1,
                                    '{' => depth += 1,
                                    '}' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            j += 1;
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                                j += 1;
                            }
                        }
                        Some('[') => {
                            while j < chars.len() && chars[j] != ']' {
                                j += 1;
                            }
                            j = (j + 1).min(chars.len());
                        }
                        _ => break,
                    }
                    if groups >= 1 {
                        break;
                    }
                }
                out.extend(&chars[i..j]);
                i = j;
                continue;
            }
            // Escaped character: copy both verbatim.
            out.push(c);
            if i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if c == '%' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

pub fn expand_tex_macros(
    src: &str,
    macros: &mut std::collections::HashMap<String, MacroDef>,
) -> String {
    let src_owned = strip_tex_comments(src);
    let src = &src_owned;
    let mut budget = MacroBudget {
        expansions: 2000,
        // Total substituted bytes across the whole expansion.
        // Counting expansions alone does not bound output: a macro
        // repeating a large argument (`\f{#1#1#1…}` with a 50 KB
        // argument) produces megabytes from a single expansion.
        bytes: 200_000,
    };
    expand_macros_inner(src, macros, 0, &mut budget)
}

/// Shared expansion budget: number of macro expansions and total
/// substituted bytes (charged *before* the substituted string is
/// built, from an exact length estimate).
struct MacroBudget {
    expansions: usize,
    bytes: usize,
}

/// Replace `\ref{label}` / `\eqref{label}` (and `cref`/`autoref`)
/// with the resolved equation number when `label` is known; unknown
/// labels are left for the parser's visible-label fallback. Used by
/// the document layer, which knows every block's labels before
/// rendering any of them (forward references included).
pub fn resolve_tex_refs(
    src: &str,
    labels: &std::collections::HashMap<String, String>,
) -> String {
    if labels.is_empty() || !src.contains('\\') {
        return src.to_string();
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' {
            if let Some((name, after)) = read_command(&chars, i) {
                if matches!(name.as_str(), "ref" | "eqref" | "cref" | "Cref" | "autoref") {
                    if let Some((label, end)) = read_braced(&chars, after) {
                        if let Some(num) = labels.get(label.trim()) {
                            if name == "ref" {
                                out.push_str(num);
                            } else {
                                out.push_str(&format!("({})", num));
                            }
                            i = end;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Read `\name` at `i` (chars[i] == '\\'); returns (name, index past it).
fn read_command(chars: &[char], i: usize) -> Option<(String, usize)> {
    if chars.get(i) != Some(&'\\') {
        return None;
    }
    let mut j = i + 1;
    let mut name = String::new();
    while let Some(&c) = chars.get(j) {
        if c.is_ascii_alphabetic() || c == '@' {
            name.push(c);
            j += 1;
        } else {
            break;
        }
    }
    if name.is_empty() {
        None
    } else {
        Some((name, j))
    }
}

/// Read a balanced `{...}` group at or after `i` (skipping
/// whitespace); returns (inner text, index past `}`).
fn read_braced(chars: &[char], mut i: usize) -> Option<(String, usize)> {
    while chars.get(i).map(|c| c.is_whitespace()).unwrap_or(false) {
        i += 1;
    }
    if chars.get(i) != Some(&'{') {
        return None;
    }
    i += 1;
    let mut depth = 1usize;
    let mut out = String::new();
    while let Some(&c) = chars.get(i) {
        i += 1;
        match c {
            '{' => {
                depth += 1;
                out.push(c);
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((out, i));
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    None
}

/// Read a `[...]` group starting exactly at `i`.
fn read_bracket(chars: &[char], i: usize) -> Option<(String, usize)> {
    if chars.get(i) != Some(&'[') {
        return None;
    }
    let mut j = i + 1;
    let mut depth = 1usize;
    let mut out = String::new();
    while let Some(&c) = chars.get(j) {
        j += 1;
        match c {
            '[' => {
                depth += 1;
                out.push(c);
            }
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((out, j));
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    None
}

/// Commands whose first braced argument is raw text (a label, a
/// colour name, chemistry, …): macros inside it must not expand,
/// and the argument is copied verbatim.
fn is_raw_first_arg_command(name: &str) -> bool {
    matches!(
        name,
        "text" | "label" | "ref" | "eqref" | "pageref" | "autoref" | "cref" | "Cref"
            | "labelcref" | "tag" | "ce" | "pu" | "ch" | "operatorname" | "begin" | "end"
            | "url" | "nolinkurl" | "require" | "setcounter" | "addtocounter"
    )
}

fn expand_macros_inner(
    src: &str,
    macros: &mut std::collections::HashMap<String, MacroDef>,
    depth: usize,
    budget: &mut MacroBudget,
) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '\\' {
            out.push(c);
            i += 1;
            continue;
        }
        // Escaped character (\%, \$, \{, \\, \( …): copy verbatim.
        let Some((name, after)) = read_command(&chars, i) else {
            out.push(c);
            if i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        };
        match name.as_str() {
            "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand" => {
                let mut j = after;
                if chars.get(j) == Some(&'*') {
                    j += 1;
                }
                // Name: {\R} or \R.
                let macro_name = if let Some((inner, end)) = read_braced(&chars, j) {
                    j = end;
                    inner.trim().trim_start_matches('\\').to_string()
                } else if let Some((n, end)) = read_command(&chars, {
                    let mut k = j;
                    while chars.get(k).map(|c| c.is_whitespace()).unwrap_or(false) {
                        k += 1;
                    }
                    k
                }) {
                    j = end;
                    n
                } else {
                    String::new()
                };
                let mut params = 0usize;
                let mut default: Option<String> = None;
                if let Some((n, end)) = read_bracket(&chars, j) {
                    params = n.trim().parse().unwrap_or(0).min(9);
                    j = end;
                    if let Some((d, end)) = read_bracket(&chars, j) {
                        default = Some(d);
                        j = end;
                    }
                }
                if let Some((body, end)) = read_braced(&chars, j) {
                    if !macro_name.is_empty()
                        && (name != "providecommand" || !macros.contains_key(&macro_name))
                    {
                        macros.insert(
                            macro_name,
                            MacroDef { params, default, body },
                        );
                    }
                    i = end;
                    continue;
                }
                // Malformed definition: leave it for the parser's
                // unknown-command placeholder.
                out.push_str(&format!("\\{}", name));
                i = after;
            }
            "def" | "gdef" | "edef" | "xdef" => {
                let mut j = after;
                while chars.get(j).map(|c| c.is_whitespace()).unwrap_or(false) {
                    j += 1;
                }
                if let Some((macro_name, end)) = read_command(&chars, j) {
                    j = end;
                    // Parameter text up to the body brace: #1..#9
                    // (delimiter tokens between them are accepted
                    // and ignored — arguments are then read as
                    // ordinary undelimited arguments).
                    let mut params = 0usize;
                    let mut k = j;
                    while let Some(&ch) = chars.get(k) {
                        if ch == '{' {
                            break;
                        }
                        if ch == '#' {
                            if let Some(d) = chars.get(k + 1).and_then(|c| c.to_digit(10)) {
                                params = params.max(d as usize);
                                k += 1;
                            }
                        }
                        k += 1;
                    }
                    if let Some((body, end)) = read_braced(&chars, k) {
                        macros.insert(
                            macro_name,
                            MacroDef { params: params.min(9), default: None, body },
                        );
                        i = end;
                        continue;
                    }
                }
                out.push_str(&format!("\\{}", name));
                i = after;
            }
            "let" => {
                let mut j = after;
                while chars.get(j).map(|c| c.is_whitespace()).unwrap_or(false) {
                    j += 1;
                }
                let lhs = read_command(&chars, j);
                if let Some((lhs_name, end)) = lhs {
                    j = end;
                    while chars
                        .get(j)
                        .map(|c| c.is_whitespace() || *c == '=')
                        .unwrap_or(false)
                    {
                        j += 1;
                    }
                    if let Some((rhs_name, end)) = read_command(&chars, j) {
                        let def = macros.get(&rhs_name).cloned().unwrap_or(MacroDef {
                            params: 0,
                            default: None,
                            body: format!("\\{}", rhs_name),
                        });
                        macros.insert(lhs_name, def);
                        i = end;
                        continue;
                    }
                }
                out.push_str(&format!("\\{}", name));
                i = after;
            }
            _ if macros.contains_key(&name) => {
                let def = macros.get(&name).cloned().unwrap();
                // Read arguments first, even when the expansion
                // will be refused below: a placeholder that leaves
                // its arguments in the output leaks them as text
                // (and defeats the output cap).
                let mut args: Vec<String> = Vec::new();
                let mut j = after;
                for p in 0..def.params {
                    if p == 0 {
                        if let Some(default) = &def.default {
                            if let Some((v, end)) = read_bracket(&chars, j) {
                                args.push(v);
                                j = end;
                                continue;
                            }
                            args.push(default.clone());
                            continue;
                        }
                    }
                    while chars.get(j).map(|c| c.is_whitespace()).unwrap_or(false) {
                        j += 1;
                    }
                    if let Some((v, end)) = read_braced(&chars, j) {
                        args.push(v);
                        j = end;
                    } else if let Some((n, end)) = read_command(&chars, j) {
                        args.push(format!("\\{}", n));
                        j = end;
                    } else if let Some(&ch) = chars.get(j) {
                        args.push(ch.to_string());
                        j += 1;
                    } else {
                        args.push(String::new());
                    }
                }
                if depth >= 50 || budget.expansions == 0 || out.len() > 200_000 {
                    // Recursive / explosive macro: visible
                    // placeholder instead of a hang or stack overflow.
                    out.push_str(&format!("\\{}", name));
                    i = j;
                    continue;
                }
                budget.expansions -= 1;
                // Charge the substituted length against the total
                // byte budget *before* building it: estimate exactly
                // (body bytes + each `#n` replaced by its argument),
                // so an argument-repetition bomb is refused without
                // ever allocating the explosive string.
                let body_chars: Vec<char> = def.body.chars().collect();
                let mut estimate = def.body.len();
                {
                    let mut k = 0usize;
                    while k < body_chars.len() {
                        if body_chars[k] == '#' {
                            match body_chars.get(k + 1) {
                                Some('#') => {
                                    estimate = estimate.saturating_sub(1);
                                    k += 2;
                                    continue;
                                }
                                Some(d) if d.is_ascii_digit() && *d != '0' => {
                                    let idx = (*d as usize) - ('1' as usize);
                                    let arg_len =
                                        args.get(idx).map(|a| a.len()).unwrap_or(0);
                                    estimate = estimate
                                        .saturating_sub(2)
                                        .saturating_add(arg_len);
                                    k += 2;
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        k += 1;
                    }
                }
                if estimate > budget.bytes {
                    // Over the total-output cap: visible placeholder,
                    // arguments still consumed so they do not leak.
                    out.push_str(&format!("\\{}", name));
                    i = j;
                    continue;
                }
                budget.bytes -= estimate;
                // Substitute #1..#9 (## is a literal #).
                let mut substituted = String::with_capacity(estimate);
                let mut k = 0usize;
                while k < body_chars.len() {
                    if body_chars[k] == '#' {
                        match body_chars.get(k + 1) {
                            Some('#') => {
                                substituted.push('#');
                                k += 2;
                                continue;
                            }
                            Some(d) if d.is_ascii_digit() && *d != '0' => {
                                let idx = (*d as usize) - ('1' as usize);
                                if let Some(a) = args.get(idx) {
                                    substituted.push_str(a);
                                }
                                k += 2;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    substituted.push(body_chars[k]);
                    k += 1;
                }
                let expanded = expand_macros_inner(&substituted, macros, depth + 1, budget);
                out.push_str(&expanded);
                i = j;
            }
            _ => {
                out.push_str(&format!("\\{}", name));
                i = after;
                if is_raw_first_arg_command(&name) {
                    // Copy an optional [..] / * and the first braced
                    // argument verbatim (no expansion inside).
                    if chars.get(i) == Some(&'*') {
                        out.push('*');
                        i += 1;
                    }
                    if let Some((inner, end)) = read_bracket(&chars, i) {
                        out.push_str(&format!("[{}]", inner));
                        i = end;
                    }
                    if let Some((inner, end)) = read_braced(&chars, i) {
                        out.push_str(&format!("{{{}}}", inner));
                        i = end;
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct Stop {
    brace: bool,
    bracket: bool,
    amp: bool,
    double_backslash: bool,
    right: bool,
    end: bool,
    /// Stop before an infix `\over`-family command (declaration
    /// switches parse their scope this way so `a \small b \over c`
    /// keeps the fraction at group level instead of swallowing it
    /// into the switch scope).
    infix: bool,
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    /// Document label map (see [`TexContext`]).
    labels: &'a mut std::collections::HashMap<String, String>,
    /// Running equation counter (see [`TexContext`]).
    eq_counter: &'a mut usize,
    /// Current recursion depth (see [`MAX_TEX_DEPTH`]). Incremented by
    /// the `parse_sequence` / `parse_arg` / `parse_atom` wrappers,
    /// which are the only routes back into the parser, so every
    /// recursive construct (groups, `\frac`, `\sqrt`, `\left`,
    /// environments, accents, fonts, ...) is bounded by it.
    depth: usize,
    /// Declaration-switch templates whose scope was cut short by
    /// an infix (`a \small b \over c`): in TeX the switch is a
    /// declaration in the group `\over` splits, so it applies to
    /// the denominator too. `parse_infix` wraps the denominator
    /// in these (innermost first) and clears the list.
    pending_switches: Vec<TexNode>,
}

/// Wrap `inner` in the node a declaration switch produces
/// (`\color{red}`, `\small`, `\bfseries`, `\displaystyle`, ...).
/// Also used with an empty inner as a template for the
/// denominator-inheritance above.
fn wrap_switch(switch: &str, color: Option<String>, inner: TexNode) -> TexNode {
    match switch {
        "color" => TexNode::Color {
            color: color.unwrap_or_default(),
            inner: Box::new(inner),
        },
        "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" => {
            // scriptstyle/scriptscriptstyle also shrink
            // (TeX: ~0.7 / ~0.5 of text size), not just
            // flip displaystyle off.
            let styled = TexNode::DisplayStyle {
                inner: Box::new(inner),
                display: switch == "displaystyle",
            };
            match switch {
                "scriptstyle" => TexNode::Sized {
                    inner: Box::new(styled),
                    scale: 0.7,
                },
                "scriptscriptstyle" => TexNode::Sized {
                    inner: Box::new(styled),
                    scale: 0.5,
                },
                _ => styled,
            }
        }
        "tiny" | "scriptsize" | "footnotesize" | "small" | "normalsize" | "large"
        | "Large" | "LARGE" | "huge" | "Huge" => {
            let scale = match switch {
                "tiny" => 0.5,
                "scriptsize" => 0.7,
                "footnotesize" => 0.8,
                "small" => 0.9,
                "large" => 1.2,
                "Large" => 1.44,
                "LARGE" => 1.73,
                "huge" => 2.07,
                "Huge" => 2.49,
                _ => 1.0,
            };
            TexNode::Sized {
                inner: Box::new(inner),
                scale,
            }
        }
        _ => {
            let style = match switch {
                "bfseries" | "bf" => TextStyle::Bf,
                "itshape" | "slshape" | "em" | "it" | "mit" => TextStyle::It,
                "sffamily" | "sf" => TextStyle::Sf,
                "ttfamily" | "tt" => TextStyle::Tt,
                "scshape" => TextStyle::Sc,
                "cal" => TextStyle::Cal,
                _ => TextStyle::Rm,
            };
            TexNode::Style {
                style,
                inner: Box::new(inner),
            }
        }
    }
}

/// Replace the innermost empty group of a switch template with
/// `content` (templates nest for `\scriptstyle`: Sized over
/// DisplayStyle over the empty group).
fn fill_switch_template(template: TexNode, content: TexNode) -> TexNode {
    match template {
        TexNode::Group(g) if g.is_empty() => content,
        TexNode::Sized { inner, scale } => TexNode::Sized {
            inner: Box::new(fill_switch_template(*inner, content)),
            scale,
        },
        TexNode::DisplayStyle { inner, display } => TexNode::DisplayStyle {
            inner: Box::new(fill_switch_template(*inner, content)),
            display,
        },
        TexNode::Color { color, inner } => TexNode::Color {
            color,
            inner: Box::new(fill_switch_template(*inner, content)),
        },
        TexNode::Style { style, inner } => TexNode::Style {
            style,
            inner: Box::new(fill_switch_template(*inner, content)),
        },
        other => other,
    }
}

impl Parser<'_> {
    fn enter(&mut self) -> Result<(), String> {
        if self.depth >= MAX_TEX_DEPTH {
            return Err(format!(
                "TeX nesting too deep (limit {} levels)",
                MAX_TEX_DEPTH
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, off: usize) -> Option<char> {
        self.chars.get(self.pos + off).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += 1;
        }
    }

    fn is_double_backslash(&self) -> bool {
        self.peek() == Some('\\') && self.peek_at(1) == Some('\\')
    }

    /// Name of the `\command` starting at the current position, if any.
    fn peek_command_name(&self) -> Option<String> {
        if self.peek() != Some('\\') {
            return None;
        }
        match self.peek_at(1) {
            Some(c) if c.is_ascii_alphabetic() => {
                let mut name = String::new();
                let mut i = 1;
                while let Some(c) = self.peek_at(i) {
                    if c.is_ascii_alphabetic() {
                        name.push(c);
                        i += 1;
                    } else {
                        break;
                    }
                }
                Some(name)
            }
            _ => None,
        }
    }

    fn expect_char(&mut self, want: char, what: &str) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(want) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected '{}' ({}) but found {}",
                want,
                what,
                match self.peek() {
                    Some(c) => format!("'{}'", c),
                    None => "end of input".to_string(),
                }
            ))
        }
    }

    /// Parse nodes until a stop condition (or EOF). `Stop::default()`
    /// stops only at EOF. Depth-guarded wrapper (see [`MAX_TEX_DEPTH`]).
    fn parse_sequence(&mut self, stop: Stop) -> Result<Vec<TexNode>, String> {
        self.enter()?;
        let result = self.parse_sequence_inner(stop);
        self.leave();
        result
    }

    fn parse_sequence_inner(&mut self, stop: Stop) -> Result<Vec<TexNode>, String> {
        let mut nodes = Vec::new();
        loop {
            self.skip_ws();
            // Declaration (switch) commands apply to the rest of
            // the current group: `\color{red} x + y` colours both
            // terms, `{\color{red} x} + y` only x; likewise
            // `\displaystyle`, font switches (`\bfseries`, `\em`)
            // and size switches (`\small`, `\large`). They are
            // handled here, at sequence level, so the remainder of
            // this sequence (up to the same stop condition) becomes
            // their inner node. `\textcolor{red}{x}` keeps its
            // argument form in the atom dispatcher.
            if let Some(switch) = self.peek_command_name() {
                let is_switch = matches!(
                    switch.as_str(),
                    "color"
                        | "displaystyle"
                        | "textstyle"
                        | "scriptstyle"
                        | "scriptscriptstyle"
                        | "bfseries"
                        | "itshape"
                        | "rmfamily"
                        | "sffamily"
                        | "ttfamily"
                        | "scshape"
                        | "slshape"
                        | "mdseries"
                        | "upshape"
                        | "normalfont"
                        | "em"
                        | "bf"
                        | "it"
                        | "rm"
                        | "sf"
                        | "tt"
                        | "cal"
                        | "mit"
                        | "tiny"
                        | "scriptsize"
                        | "footnotesize"
                        | "small"
                        | "normalsize"
                        | "large"
                        | "Large"
                        | "LARGE"
                        | "huge"
                        | "Huge"
                );
                if is_switch {
                    self.pos += 1 + switch.len();
                    let color = if switch == "color" {
                        Some(self.parse_color_arg_full()?)
                    } else {
                        None
                    };
                    let rest = self.parse_sequence(Stop { infix: true, ..stop })?;
                    let wrapped =
                        wrap_switch(&switch, color.clone(), TexNode::Group(rest));
                    nodes.push(wrapped);
                    // Stopped at an infix (`a \small b \over c`):
                    // fall through so the infix splits the whole
                    // group; otherwise the switch scope was the rest
                    // of the sequence and we are done.
                    if matches!(
                        self.peek_command_name().as_deref(),
                        Some("over" | "atop" | "choose" | "brace" | "brack")
                    ) && !stop.infix
                    {
                        // The denominator inherits the switch
                        // (see `pending_switches`).
                        self.pending_switches.push(wrap_switch(
                            &switch,
                            color,
                            TexNode::Group(Vec::new()),
                        ));
                        continue;
                    }
                    return Ok(nodes);
                }
            }
            // `a \over b` is an infix fraction: everything parsed so far
            // in this sequence is the numerator, the rest (up to the same
            // stop condition) is the denominator. `\atop`, `\choose`,
            // `\brace` and `\brack` are the same shape without the bar /
            // with binomial parentheses / with a brace / bracket.
            if stop.infix
                && matches!(
                    self.peek_command_name().as_deref(),
                    Some("over" | "atop" | "choose" | "brace" | "brack")
                )
            {
                break;
            }
            if let Some(infix @ ("over" | "atop" | "choose" | "brace" | "brack")) =
                self.peek_command_name().as_deref()
            {
                let infix = infix.to_string();
                return self.parse_infix(stop, &infix, nodes);
            }
            match self.peek() {
                None => break,
                Some('}') => {
                    if stop.brace {
                        break;
                    }
                    return Err("unmatched '}'".to_string());
                }
                Some(']') => {
                    if stop.bracket {
                        break;
                    }
                    return Err("unmatched ']'".to_string());
                }
                Some('&') => {
                    if stop.amp {
                        break;
                    }
                    return Err("unexpected '&' outside a matrix".to_string());
                }
                Some('\\') if self.is_double_backslash() => {
                    if stop.double_backslash {
                        break;
                    }
                    return Err("unexpected '\\\\' outside a matrix".to_string());
                }
                Some('\\') => {
                    if let Some(name) = self.peek_command_name() {
                        if stop.right && name == "right" {
                            break;
                        }
                        if stop.end && name == "end" {
                            break;
                        }
                        if name == "right" {
                            return Err("unexpected '\\right' without '\\left'".to_string());
                        }
                        if name == "end" {
                            return Err("unexpected '\\end' without '\\begin'".to_string());
                        }
                    }
                }
                _ => {}
            }
            let node = self.parse_atom_with_scripts()?;
            nodes.push(node);
        }
        Ok(nodes)
    }


    /// Infix `\over` / `\atop` / `\choose` / `\brace` / `\brack`:
    /// everything parsed so far in the sequence is the numerator, the
    /// rest (up to the same stop condition) the denominator. Split
    /// out of `parse_sequence_inner` to keep its stack frame small
    /// (it recurses once per nesting level).
    #[inline(never)]
    fn parse_infix(
        &mut self,
        stop: Stop,
        infix: &str,
        nodes: Vec<TexNode>,
    ) -> Result<Vec<TexNode>, String> {
        if nodes.is_empty() {
            return Err(format!("unexpected '\\{}' with no numerator", infix));
        }
        self.pos += 1; // '\'
        self.pos += infix.len();
        let switches = std::mem::take(&mut self.pending_switches);
        let rest = self.parse_sequence(stop)?;
        let num = match nodes.len() {
            0 => TexNode::Group(Vec::new()),
            1 => nodes.into_iter().next().unwrap(),
            _ => TexNode::Group(nodes),
        };
        // Declaration switches cut short by this infix apply to
        // the denominator as well (`a \small b \over c`: both b
        // and c are small; a is not). Templates were pushed
        // innermost-first, so wrap in that order.
        let mut den = TexNode::Group(rest);
        for template in switches {
            den = fill_switch_template(template, den);
        }
        let node = match infix {
            "over" => TexNode::Frac {
                num: Box::new(num),
                den: Box::new(den),
                display: false,
            },
            "choose" => TexNode::Binom {
                left: Box::new(num),
                right: Box::new(den),
            },
            "brace" => TexNode::Delimited {
                left: Some('{'),
                inner: Box::new(TexNode::Stack {
                    top: Some(Box::new(num)),
                    base: Box::new(den),
                    bottom: None,
                }),
                right: None,
            },
            "brack" => TexNode::Delimited {
                left: Some('['),
                inner: Box::new(TexNode::Stack {
                    top: Some(Box::new(num)),
                    base: Box::new(den),
                    bottom: None,
                }),
                right: Some(']'),
            },
            _ => TexNode::Stack {
                top: Some(Box::new(num)),
                base: Box::new(den),
                bottom: None,
            },
        };
        return Ok(vec![node]);
    }

    /// Parse one atom, then any `^` / `_` scripts (and `'` primes)
    /// that follow it. `\limits` / `\nolimits` between an operator and
    /// its scripts are skipped. The script chain itself is capped:
    /// `x^a^a^a...` builds a tree as deep as the chain is long even
    /// though this loop is flat, so an unbounded chain would overflow
    /// the renderers / `Drop` exactly like deep nesting.
    fn parse_atom_with_scripts(&mut self) -> Result<TexNode, String> {
        let mut node = self.parse_atom()?;
        let mut scripts = 0usize;
        loop {
            self.skip_ws();
            if matches!(
                self.peek_command_name().as_deref(),
                Some("limits" | "nolimits" | "displaylimits")
            ) {
                // Consume the modifier and keep looking for scripts.
                let name_len = self.peek_command_name().map(|n| n.len()).unwrap_or(0);
                self.pos += 1 + name_len;
                continue;
            }
            match self.peek() {
                Some('\'') => {
                    self.pos += 1;
                    scripts += 1;
                    if scripts > MAX_TEX_SCRIPTS {
                        return Err(format!(
                            "TeX nesting too deep (limit {} levels)",
                            MAX_TEX_DEPTH
                        ));
                    }
                    node = combine_script(node, true, TexNode::Symbol("′".to_string()))?;
                }
                Some('^') | Some('_') => {
                    let is_sup = self.peek() == Some('^');
                    self.pos += 1;
                    scripts += 1;
                    if scripts > MAX_TEX_SCRIPTS {
                        return Err(format!(
                            "TeX nesting too deep (limit {} levels)",
                            MAX_TEX_DEPTH
                        ));
                    }
                    let arg = self.parse_arg()?;
                    node = combine_script(node, is_sup, arg)?;
                }
                _ => break,
            }
        }
        Ok(node)
    }

    /// Parse one argument: a `{...}` group, or a single atom.
    /// (Single atoms are parsed without scripts so that e.g. in
    /// `\frac12^2` the `^2` attaches to the whole fraction, not to `1`.)
    /// Depth-guarded wrapper (see [`MAX_TEX_DEPTH`]).
    fn parse_arg(&mut self) -> Result<TexNode, String> {
        self.enter()?;
        let result = self.parse_arg_inner();
        self.leave();
        result
    }

    fn parse_arg_inner(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("missing argument: expected '{...}' or a single character".to_string()),
            Some('{') => {
                self.pos += 1;
                let nodes = self.parse_sequence(Stop { brace: true, ..Stop::default() })?;
                self.expect_char('}', "closing a '{...}' group")?;
                Ok(TexNode::Group(nodes))
            }
            Some(_) => self.parse_atom(),
        }
    }

    /// Parse a raw `{...}` argument and return its literal contents
    /// (used by `\operatorname`, `\color`, `\label`).
    fn parse_raw_braced(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.peek() != Some('{') {
            return Err("expected '{...}'".to_string());
        }
        self.pos += 1; // consume '{'
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(c) = self.bump() {
            match c {
                '{' => {
                    depth += 1;
                    out.push(c);
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(out);
                    }
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        Err("unmatched '{'".to_string())
    }

    /// Parse the literal (non-math) content of `\text{...}`.
    /// Reads raw characters until the matching `}`, honouring `\{`, `\}`
    /// and `\\` escapes and nested braces.
    fn parse_text_arg(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        if self.peek() != Some('{') {
            // `\text x` — single character of text.
            return match self.bump() {
                Some(c) => Ok(TexNode::Text(c.to_string())),
                None => Err("missing argument for \\text".to_string()),
            };
        }
        self.pos += 1; // consume '{'
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(c) = self.bump() {
            match c {
                '\\' => match self.peek() {
                    Some('{') | Some('}') | Some('\\') => {
                        out.push(self.bump().unwrap_or('\\'));
                    }
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                        self.pos += 1;
                    }
                    None => out.push('\\'),
                },
                '{' => {
                    depth += 1;
                    out.push(c);
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(TexNode::Group(vec![TexNode::Text(out)]));
                    }
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        Err("unmatched '{' in \\text{...}".to_string())
    }

    /// Consume a `*` immediately following a command name
    /// (`\operatorname*`, `\tag*`, `\hspace*`, ...), if present.
    fn eat_star(&mut self) -> bool {
        if self.peek() == Some('*') {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Parse an optional `[...]` argument, only when `[` follows
    /// immediately (no intervening whitespace — otherwise the bracket
    /// is ordinary content, as in `\foo [x]`).
    fn parse_optional_bracket_arg(&mut self) -> Result<Option<TexNode>, String> {
        if self.peek() != Some('[') {
            return Ok(None);
        }
        self.pos += 1;
        let nodes = self.parse_sequence(Stop { bracket: true, ..Stop::default() })?;
        self.expect_char(']', "closing an optional '[...]' argument")?;
        Ok(Some(TexNode::Group(nodes)))
    }

    /// Consume an optional `[...]` argument as raw text (for options
    /// we accept and ignore: `\framebox[2cm][l]{...}`, `\colorbox[rgb]`,
    /// `\begin{aligned}[t]`, ...). Only when `[` follows immediately.
    fn eat_optional_bracket_raw(&mut self) {
        if self.peek() != Some('[') {
            return;
        }
        let save = self.pos;
        self.pos += 1;
        let mut depth = 1usize;
        while let Some(c) = self.bump() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
        self.pos = save;
    }

    /// Parse a TeX dimension (`1em`, `-2.5pt`, `3mu`, `0.5cm`, ...)
    /// either braced (`\hspace{1em}`) or bare (`\kern1em`), and return
    /// it in em units. Unparseable dimensions degrade to 0 rather
    /// than rejecting the formula.
    fn parse_dimension(&mut self) -> Result<f32, String> {
        self.skip_ws();
        if self.peek() == Some('{') {
            let raw = self.parse_raw_braced()?;
            return Ok(dimension_to_em(&raw));
        }
        // Bare dimension: sign, digits/dot, unit letters.
        let mut raw = String::new();
        if matches!(self.peek(), Some('-' | '+')) {
            raw.push(self.bump().unwrap());
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '.') {
            raw.push(self.bump().unwrap());
        }
        self.skip_ws();
        while matches!(self.peek(), Some(c) if c.is_ascii_alphabetic()) {
            raw.push(self.bump().unwrap());
        }
        Ok(dimension_to_em(&raw))
    }

    /// Parse a colour argument: `{red}`, `{#rrggbb}`, or with an
    /// xcolor model ` [rgb]{r,g,b}` / `[HTML]{RRGGBB}` / `[gray]{g}`
    /// (normalised to `#rrggbb`; a malformed spec degrades to black).
    fn parse_color_arg(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.peek() == Some('[') {
            // Optional model: read it raw, then the spec group.
            let save = self.pos;
            self.pos += 1;
            let mut model = String::new();
            while let Some(c) = self.peek() {
                if c == ']' {
                    break;
                }
                model.push(c);
                self.pos += 1;
            }
            if self.peek() == Some(']') {
                self.pos += 1;
                let spec = self.parse_raw_braced()?;
                return Ok(color_model_to_hex(model.trim(), &spec)
                    .unwrap_or_else(|_| "#000000".to_string()));
            }
            self.pos = save;
        }
        self.parse_raw_braced()
    }

    /// Colour argument in every accepted form: `[model]{spec}`
    /// (standard xcolor), `{model}{spec}` (legacy), `{name}` and
    /// `{#rrggbb}`. Model forms normalise to `#rrggbb`.
    fn parse_color_arg_full(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.peek() == Some('[') {
            return self.parse_color_arg();
        }
        let first = self.parse_raw_braced()?;
        let color = match first.trim() {
            model @ ("rgb" | "RGB" | "cmyk" | "HTML") => {
                let spec = self.parse_raw_braced()?;
                color_model_to_hex(model, &spec)
                    .unwrap_or_else(|_| "#000000".to_string())
            }
            // `gray` is both a colour name and a model; treat it as
            // the model only when the next braced group is a bare
            // number (`\color{gray}{0.5}{x}`), not content.
            "gray" => {
                let save = self.pos;
                let is_model = self
                    .parse_raw_braced()
                    .map(|s| s.trim().parse::<f32>().is_ok())
                    .unwrap_or(false);
                self.pos = save;
                if is_model {
                    let spec = self.parse_raw_braced()?;
                    color_model_to_hex("gray", &spec)
                        .unwrap_or_else(|_| "#000000".to_string())
                } else {
                    first
                }
            }
            _ => first,
        };
        Ok(color)
    }

    /// Degrade an unknown command to a visible placeholder: the
    /// `\name` itself as text, followed by its arguments parsed as
    /// usual — one optional `[...]` and up to three `{...}` groups —
    /// so the rest of the formula still renders normally instead of
    /// the whole formula falling back to source.
    fn unknown_command_placeholder(&mut self, name: &str) -> Result<TexNode, String> {
        let starred = self.eat_star();
        let label = if starred {
            format!("\\{}*", name)
        } else {
            format!("\\{}", name)
        };
        let mut parts: Vec<TexNode> = vec![TexNode::Text(label)];
        if let Some(opt) = self.parse_optional_bracket_arg()? {
            parts.push(opt);
        }
        for _ in 0..3 {
            let save = self.pos;
            self.skip_ws();
            if self.peek() == Some('{') {
                parts.push(self.parse_arg()?);
            } else {
                self.pos = save;
                break;
            }
        }
        Ok(TexNode::Group(parts))
    }

    /// `\substack{row1 \\ row2}`: rows separated by `\\` (cells by
    /// `&`), centred — the same shape as a `gathered` environment but
    /// terminated by `}` instead of `\end{...}`.
    fn parse_substack(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        self.expect_char('{', "the rows after \\substack")?;
        let mut rows: Vec<Vec<TexNode>> = Vec::new();
        loop {
            let mut row: Vec<TexNode> = Vec::new();
            let ended_by_brace;
            loop {
                let cell_nodes = self.parse_sequence(Stop {
                    brace: true,
                    amp: true,
                    double_backslash: true,
                    ..Stop::default()
                })?;
                let cell = match cell_nodes.len() {
                    0 => TexNode::Group(Vec::new()),
                    1 => cell_nodes.into_iter().next().unwrap(),
                    _ => TexNode::Group(cell_nodes),
                };
                row.push(cell);
                self.skip_ws();
                if self.peek() == Some('&') {
                    self.pos += 1;
                    continue;
                }
                if self.is_double_backslash() {
                    self.pos += 2;
                    self.eat_star();
                    ended_by_brace = false;
                    break;
                }
                if self.peek() == Some('}') {
                    ended_by_brace = true;
                    break;
                }
                if self.peek().is_none() {
                    return Err("unterminated \\substack{...}".to_string());
                }
                return Err("unexpected input inside \\substack".to_string());
            }
            let row_is_empty =
                row.len() == 1 && matches!(&row[0], TexNode::Group(v) if v.is_empty());
            if !(ended_by_brace && row_is_empty) {
                rows.push(row);
            }
            if ended_by_brace {
                break;
            }
        }
        self.expect_char('}', "closing \\substack{...}")?;
        Ok(TexNode::Gathered { rows })
    }

    /// Depth-guarded wrapper (see [`MAX_TEX_DEPTH`]).
    fn parse_atom(&mut self) -> Result<TexNode, String> {
        self.enter()?;
        let result = self.parse_atom_inner();
        self.leave();
        result
    }

    fn parse_atom_inner(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some('{') => {
                self.pos += 1;
                let nodes = self.parse_sequence(Stop { brace: true, ..Stop::default() })?;
                self.expect_char('}', "closing a '{...}' group")?;
                Ok(TexNode::Group(nodes))
            }
            Some('^') => Err("unexpected '^' with no base".to_string()),
            Some('_') => Err("unexpected '_' with no base".to_string()),
            Some('}') => Err("unmatched '}'".to_string()),
            Some('&') => Err("unexpected '&' outside a matrix".to_string()),
            Some('\\') => {
                if self.is_double_backslash() {
                    return Err("unexpected '\\\\' outside a matrix".to_string());
                }
                self.parse_command()
            }
            Some(c) if c.is_alphanumeric() => {
                self.pos += 1;
                Ok(TexNode::Text(c.to_string()))
            }
            // A stray prime (not after an atom, where the script loop
            // handles it) still renders as ′, not a straight quote.
            Some('\'') => {
                self.pos += 1;
                Ok(TexNode::Symbol("′".to_string()))
            }
            Some(c) => {
                self.pos += 1;
                Ok(TexNode::Symbol(c.to_string()))
            }
        }
    }

    fn parse_command(&mut self) -> Result<TexNode, String> {
        // Consume '\'.
        self.pos += 1;
        let c = match self.peek() {
            None => return Err("trailing '\\' at end of input".to_string()),
            Some(c) => c,
        };
        if c.is_ascii_alphabetic() {
            let mut name = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_alphabetic() {
                    name.push(c);
                    self.pos += 1;
                } else {
                    break;
                }
            }
            return self.dispatch_command(&name);
        }
        // Single-character (non-letter) command.
        self.pos += 1;
        match c {
            ' ' => Ok(TexNode::Space(1.0 / 3.0)),
            ',' => Ok(TexNode::Space(1.0 / 6.0)),
            ';' => Ok(TexNode::Space(5.0 / 18.0)),
            ':' => Ok(TexNode::Space(2.0 / 9.0)),
            '!' => Ok(TexNode::Space(-1.0 / 6.0)),
            '{' => Ok(TexNode::Symbol("{".to_string())),
            '}' => Ok(TexNode::Symbol("}".to_string())),
            '|' => Ok(TexNode::Symbol("‖".to_string())),
            '%' | '$' | '#' | '&' | '_' => Ok(TexNode::Symbol(c.to_string())),
            // Italic correction, discretionary hyphen, end-of-sentence
            // marker and math delimiters that reach us unstripped:
            // all invisible.
            '/' | '-' | '@' | '(' | ')' | '[' | ']' => Ok(TexNode::Group(Vec::new())),
            // Text accents: \'e, \`e, \^o, \~n, \"u, \=a, \.a, ...
            '\'' | '`' | '^' | '~' | '"' | '=' | '.' => {
                let combining = match c {
                    '\'' => '\u{0301}',
                    '`' => '\u{0300}',
                    '^' => '\u{0302}',
                    '~' => '\u{0303}',
                    '"' => '\u{0308}',
                    '=' => '\u{0304}',
                    _ => '\u{0307}',
                };
                let arg = self.parse_arg()?;
                Ok(apply_combining(arg, combining))
            }
            // Unknown single-character command: visible placeholder,
            // same degradation as unknown named commands.
            _ => Ok(TexNode::Text(format!("\\{}", c))),
        }
    }

    /// Route a named command to its category handler. The split into
    /// small handlers is deliberate: one giant `match` gives this
    /// function a huge stack frame in debug builds, and it sits on
    /// the stack once per nesting level (`\frac{\frac{...}}`), which
    /// overflowed a 2 MiB thread stack at ~50 levels. Keep handlers
    /// small; add new commands to the matching category.
    fn dispatch_command(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            "frac" | "dfrac" | "tfrac" | "cfrac" | "genfrac" | "sqrt" | "binom" | "dbinom" |
            "tbinom" => self.dispatch_frac(name),
            "sum" | "int" | "prod" | "lim" | "coprod" | "bigcup" | "bigcap" | "bigvee" |
            "bigwedge" | "bigoplus" | "bigotimes" | "bigodot" | "biguplus" | "bigsqcup" | "oint" |
            "iint" | "iiint" | "oiint" | "limsup" | "liminf" | "injlim" | "projlim" | "sup" |
            "inf" | "det" | "gcd" | "Pr" | "left" | "right" | "begin" | "end" | "langle" |
            "rangle" | "lbrace" | "rbrace" | "lfloor" | "rfloor" | "lceil" | "rceil" | "vert" |
            "Vert" | "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "bigm" | "Bigl" | "Bigr" |
            "Bigm" | "biggl" | "biggr" | "biggm" | "Biggl" | "Biggr" | "Biggm" | "middle" => self.dispatch_op_delim(name),
            "operatorname" | "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" |
            "color" | "textcolor" | "label" | "ref" | "pageref" | "autoref" | "cref" | "Cref" |
            "labelcref" | "eqref" | "tag" | "notag" | "nonumber" | "boxed" | "fbox" | "colorbox" |
            "setcounter" | "addtocounter" | "stepcounter" | "ce" | "pu" | "ch" |
            "fcolorbox" | "definecolor" | "colorlet" | "pagecolor" | "over" | "atop" | "choose" |
            "brace" | "brack" => self.dispatch_color_ref(name),
            "verb" | "text" | "mathrm" | "mathbf" | "mathit" | "mathbb" | "mathcal" | "mathfrak" |
            "mathscr" | "mathsf" | "mathtt" | "boldsymbol" | "bm" | "pmb" | "mathbfit" |
            "mathbfsf" | "mathnormal" | "mathbold" | "textbf" | "textit" | "textrm" | "textsf" |
            "texttt" | "textsc" | "textsl" | "textmd" | "textup" | "textnormal" | "emph" | "mbox" |
            "intertext" | "shortintertext" | "overline" | "hat" | "vec" | "tilde" | "bar" | "dot" |
            "ddot" | "dddot" | "ddddot" | "check" | "acute" | "grave" | "breve" | "mathring" |
            "widehat" | "widetilde" | "underline" | "overbrace" | "underbrace" | "overbracket" |
            "underbracket" | "overleftarrow" | "overrightarrow" | "overleftrightarrow" |
            "underleftarrow" | "underrightarrow" | "underleftrightarrow" => self.dispatch_style_accent(name),
            "quad" | "qquad" | "thinspace" | "medspace" | "thickspace" | "enspace" |
            "nobreakspace" | "negthinspace" | "negmedspace" | "negthickspace" | "hfill" | "hfil" |
            "vfill" | "vfil" | "hspace" | "vspace" | "kern" | "mkern" | "mskip" | "hskip" |
            "vskip" | "mspace" | "pmod" | "mod" | "bmod" | "pod" => self.dispatch_spacing(name),
            "overset" | "stackrel" | "underset" | "xrightarrow" | "xleftarrow" | "xRightarrow" |
            "xLeftarrow" | "xleftrightarrow" | "xLeftrightarrow" | "xmapsto" | "xhookrightarrow" |
            "xhookleftarrow" | "xlongequal" | "substack" | "mathbin" | "mathrel" | "mathord" |
            "mathopen" | "mathclose" | "mathpunct" | "mathinner" | "mathop" | "mathalpha" |
            "ensuremath" | "smash" | "cancel" | "bcancel" | "xcancel" | "sout" | "cancelto" | "reflectbox" |
            "mathchoice" | "phantom" | "hphantom" | "vphantom" | "mathstrut" | "strut" |
            "framebox" | "makebox" | "parbox" | "raisebox" | "rotatebox" | "scalebox" |
            "resizebox" | "rule" | "href" | "hyperref" | "url" | "nolinkurl" | "require" |
            "class" | "cssId" | "style" | "enclose" | "not" | "limits" | "nolimits" |
            "displaylimits" | "bfseries" | "itshape" | "rmfamily" | "sffamily" | "ttfamily" |
            "scshape" | "slshape" | "mdseries" | "upshape" | "normalfont" | "em" | "bf" | "it" |
            "rm" | "sf" | "tt" | "cal" | "mit" | "tiny" | "scriptsize" | "footnotesize" | "small" |
            "normalsize" | "large" | "Large" | "LARGE" | "huge" | "Huge" | "centering" |
            "raggedright" | "raggedleft" | "noindent" | "par" | "newline" | "linebreak" |
            "pagebreak" | "clearpage" | "newpage" | "smallskip" | "medskip" | "bigskip" | "vss" |
            "hss" => self.dispatch_misc(name),
            _ => self.dispatch_fallback(name),
        }
    }

    /// Greek letters, named symbols, operator names, single-letter
    /// text accents, and the unknown-command placeholder.
    fn dispatch_fallback(&mut self, name: &str) -> Result<TexNode, String> {
        if let Some(sym) = greek_symbol(name) {
            return Ok(TexNode::Symbol(sym.to_string()));
        }
        if let Some(sym) = named_symbol(name) {
            return Ok(TexNode::Symbol(sym.to_string()));
        }
        if let Some(word) = operator_name(name) {
            return Ok(TexNode::Text(word.to_string()));
        }
        // Single-letter text accents: \u{a} \v{s} \H{o} \t{oo}
        // \c{c} \d{a} \b{a} \r{a} \k{a}.
        let combining = match name {
            "u" => Some('\u{0306}'),
            "v" => Some('\u{030c}'),
            "H" => Some('\u{030b}'),
            "t" => Some('\u{0361}'),
            "c" => Some('\u{0327}'),
            "d" => Some('\u{0323}'),
            "b" => Some('\u{0331}'),
            "r" => Some('\u{030a}'),
            "k" => Some('\u{0328}'),
            _ => None,
        };
        if let Some(combining) = combining {
            let arg = self.parse_arg()?;
            return Ok(apply_combining(arg, combining));
        }
        // Unknown command: degrade to a visible placeholder with its
        // arguments parsed, instead of rejecting the whole formula.
        self.unknown_command_placeholder(name)
    }

    #[inline(never)]
    fn dispatch_frac(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            "frac" | "dfrac" | "tfrac" | "cfrac" => self.parse_frac_cmd(name),
            "genfrac" => self.parse_genfrac_cmd(),
            "sqrt" => self.parse_sqrt_cmd(),
            "binom" | "dbinom" | "tbinom" => self.parse_binom_cmd(name),
            _ => self.unknown_command_placeholder(name),
        }
    }

    #[inline(never)]
    fn parse_frac_cmd(&mut self, name: &str) -> Result<TexNode, String> {
        if name == "cfrac" {
            // `\cfrac[l]{a}{b}`: continued fraction; the optional
            // alignment is accepted and ignored.
            self.eat_optional_bracket_raw();
        }
        let num = self.parse_arg()?;
        let den = self.parse_arg()?;
        Ok(TexNode::Frac {
            num: Box::new(num),
            den: Box::new(den),
            display: matches!(name, "dfrac" | "cfrac"),
        })
    }

    /// `\genfrac{ld}{rd}{thick}{style}{num}{den}`: generalised
    /// fraction. Delimiters / rule thickness are approximated away;
    /// style 0 is display, 1 text, 2 script, 3 scriptscript.
    #[inline(never)]
    fn parse_genfrac_cmd(&mut self) -> Result<TexNode, String> {
        let _ld = self.parse_raw_braced()?;
        let _rd = self.parse_raw_braced()?;
        let _thick = self.parse_raw_braced()?;
        let style = self.parse_raw_braced()?;
        let num = self.parse_arg()?;
        let den = self.parse_arg()?;
        Ok(TexNode::Frac {
            num: Box::new(num),
            den: Box::new(den),
            display: style.trim() == "0",
        })
    }

    #[inline(never)]
    fn parse_sqrt_cmd(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        let index = if self.peek() == Some('[') {
            self.pos += 1;
            let nodes = self.parse_sequence(Stop { bracket: true, ..Stop::default() })?;
            self.expect_char(']', "closing the optional index of \\sqrt")?;
            Some(Box::new(TexNode::Group(nodes)))
        } else {
            None
        };
        let radicand = self.parse_arg()?;
        Ok(TexNode::Sqrt { radicand: Box::new(radicand), index })
    }

    #[inline(never)]
    fn parse_binom_cmd(&mut self, name: &str) -> Result<TexNode, String> {
        let left = self.parse_arg()?;
        let right = self.parse_arg()?;
        let binom = TexNode::Binom { left: Box::new(left), right: Box::new(right) };
        if name == "dbinom" {
            Ok(TexNode::DisplayStyle { inner: Box::new(binom), display: true })
        } else {
            Ok(binom)
        }
    }

    /// `\left( ... \right)` with either side possibly empty (`\left.`).
    #[inline(never)]
    fn parse_left_right(&mut self) -> Result<TexNode, String> {
        let left = self.parse_delimiter()?;
        let inner = self.parse_sequence(Stop { right: true, ..Stop::default() })?;
        self.skip_ws();
        match self.peek_command_name().as_deref() {
            Some("right") => {}
            _ => return Err("\\left without a matching \\right".to_string()),
        }
        // Consume `\right`.
        self.pos += 1; // '\'
        self.pos += "right".len();
        let right = self.parse_delimiter()?;
        Ok(TexNode::Delimited { left, inner: Box::new(TexNode::Group(inner)), right })
    }

    #[inline(never)]
    fn dispatch_op_delim(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            // Sum-like operators: big operators and word operators
            // that take limits (`\sup`, `\det`, `\limsup`, ...).
            "sum" | "int" | "prod" | "lim" | "coprod" | "bigcup" | "bigcap"
            | "bigvee" | "bigwedge" | "bigoplus" | "bigotimes" | "bigodot"
            | "biguplus" | "bigsqcup" | "oint" | "iint" | "iiint" | "oiint"
            | "limsup" | "liminf" | "injlim" | "projlim" | "sup" | "inf"
            | "det" | "gcd" | "Pr" => Ok(TexNode::SumLike {
                op: sum_op_for_name(name),
                lower: None,
                upper: None,
            }),
            "left" => self.parse_left_right(),
            "right" => Err("unexpected '\\right' without '\\left'".to_string()),
            // Matrices and other environments.
            "begin" => self.parse_begin_env(),
            "end" => Err("unexpected '\\end' without '\\begin'".to_string()),
            // Delimiter names usable as standalone symbols.
            "langle" => Ok(TexNode::Symbol("⟨".to_string())),
            "rangle" => Ok(TexNode::Symbol("⟩".to_string())),
            "lbrace" => Ok(TexNode::Symbol("{".to_string())),
            "rbrace" => Ok(TexNode::Symbol("}".to_string())),
            "lfloor" => Ok(TexNode::Symbol("⌊".to_string())),
            "rfloor" => Ok(TexNode::Symbol("⌋".to_string())),
            "lceil" => Ok(TexNode::Symbol("⌈".to_string())),
            "rceil" => Ok(TexNode::Symbol("⌉".to_string())),
            "vert" => Ok(TexNode::Symbol("|".to_string())),
            "Vert" => Ok(TexNode::Symbol("‖".to_string())),
            // Sized delimiters: `\big(`, `\Big[`, `\bigg\{`, `\Bigg|`,
            // and the l/r/m variants, graded by size; `\big.` is empty.
            "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "bigm"
            | "Bigl" | "Bigr" | "Bigm" | "biggl" | "biggr" | "biggm"
            | "Biggl" | "Biggr" | "Biggm" | "middle" => {
                let scale = match name {
                    "big" | "bigl" | "bigr" | "bigm" => 1.2,
                    "Big" | "Bigl" | "Bigr" | "Bigm" => 1.6,
                    "bigg" | "biggl" | "biggr" | "biggm" => 2.0,
                    "Bigg" | "Biggl" | "Biggr" | "Biggm" => 2.4,
                    _ => 1.4, // \middle
                };
                match self.parse_delimiter()? {
                    Some(c) => Ok(TexNode::Sized {
                        inner: Box::new(TexNode::Symbol(c.to_string())),
                        scale,
                    }),
                    None => Ok(TexNode::Group(Vec::new())),
                }
            }
            _ => self.unknown_command_placeholder(name),
        }
    }

    #[inline(never)]
    fn dispatch_color_ref(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            "operatorname" => {
                // `\operatorname*{argmax}` takes limits underneath;
                // the star is accepted (limits still ride as scripts).
                self.eat_star();
                let name = self.parse_raw_braced()?;
                Ok(TexNode::OperatorName(name))
            }
            // `\displaystyle` / `\textstyle` apply to the next argument.
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" => {
                let inner = self.parse_arg()?;
                let styled = TexNode::DisplayStyle {
                    inner: Box::new(inner),
                    display: name == "displaystyle",
                };
                Ok(match name {
                    "scriptstyle" => TexNode::Sized {
                        inner: Box::new(styled),
                        scale: 0.7,
                    },
                    "scriptscriptstyle" => TexNode::Sized {
                        inner: Box::new(styled),
                        scale: 0.5,
                    },
                    _ => styled,
                })
            }
            // `\color{red}{...}` / `\color{#rrggbb}{...}` and the xcolor
            // model forms `\color{rgb}{r,g,b}{...}` (r,g,b in 0..1),
            // `\color{RGB}{R,G,B}{...}` (0..255), `\color{gray}{g}{...}`,
            // `\color{cmyk}{c,m,y,k}{...}`, `\color{HTML}{RRGGBB}{...}`;
            // `\textcolor` is the same. Model forms are normalised to
            // `#rrggbb` here so every renderer sees one shape. The final
            // argument is optional: a bare `\color{red}` with nothing
            // following it is a no-op rather than an error.
            "color" | "textcolor" => {
                // Standard xcolor forms: `\textcolor[rgb]{1,0,0}{x}`,
                // `\textcolor{red}{x}`, plus the legacy model-as-name
                // form `\color{rgb}{1,0,0}{x}`.
                let color = self.parse_color_arg_full()?;
                self.skip_ws();
                let inner = match self.peek() {
                    None | Some('}') => TexNode::Group(Vec::new()),
                    _ => self.parse_arg()?,
                };
                Ok(TexNode::Color {
                    color,
                    inner: Box::new(inner),
                })
            }
            // `\label{...}` is invisible in every renderer.
            "label" => {
                let name = self.parse_raw_braced()?;
                Ok(TexNode::Label(name))
            }
            // Cross-references resolve against the document label
            // map when known; an unknown label stays visible by name
            // (`\eqref` parenthesised, as in print) instead of
            // rejecting the formula.
            "ref" | "pageref" => {
                let name = self.parse_raw_braced()?;
                let shown = self
                    .labels
                    .get(name.trim())
                    .cloned()
                    .unwrap_or(name);
                Ok(TexNode::Text(shown))
            }
            "eqref" | "autoref" | "cref" | "Cref" | "labelcref" => {
                let name = self.parse_raw_braced()?;
                let shown = self
                    .labels
                    .get(name.trim())
                    .cloned()
                    .unwrap_or(name);
                Ok(TexNode::Text(format!("({})", shown)))
            }
            // `\tag{*}` / `\tag*{custom}`: equation tag. Renderers
            // right-align it in the number column inside row
            // environments; standalone it follows the formula.
            "tag" => {
                let starred = self.eat_star();
                let tag = self.parse_raw_braced()?;
                let shown = if starred { tag } else { format!("({})", tag) };
                Ok(TexNode::Tag(shown))
            }
            "notag" | "nonumber" => Ok(TexNode::NoTag),
            // Equation-number control: `\setcounter{equation}{4}`
            // makes the next numbered row (5). Other counters are
            // accepted and ignored.
            "setcounter" | "addtocounter" => {
                let counter = self.parse_raw_braced()?;
                let value = self.parse_raw_braced()?;
                if counter.trim() == "equation" {
                    if let Ok(n) = value.trim().parse::<i64>() {
                        if name == "setcounter" {
                            *self.eq_counter = n.max(0) as usize;
                        } else {
                            *self.eq_counter =
                                (*self.eq_counter as i64 + n).max(0) as usize;
                        }
                    }
                }
                Ok(TexNode::Group(Vec::new()))
            }
            "stepcounter" => {
                let counter = self.parse_raw_braced()?;
                if counter.trim() == "equation" {
                    *self.eq_counter += 1;
                }
                Ok(TexNode::Group(Vec::new()))
            }
            // mhchem: `\ce{H2SO4}`, `\pu{123 kJ/mol}`.
            "ce" | "ch" => {
                let raw = self.parse_raw_braced()?;
                Ok(TexNode::Group(chem_nodes(&raw)))
            }
            "pu" => {
                let raw = self.parse_raw_braced()?;
                Ok(TexNode::Group(pu_nodes(&raw)))
            }
            // `\boxed{...}` / `\fbox{...}`.
            "boxed" | "fbox" => {
                let inner = self.parse_arg()?;
                Ok(TexNode::Boxed { inner: Box::new(inner) })
            }
            // `\colorbox{bg}{...}` / `\fcolorbox{frame}{bg}{...}`
            // (each with an optional `[model]`, which in xcolor
            // applies to both colours of `\fcolorbox`).
            "colorbox" => {
                let bg = self.parse_color_arg()?;
                let inner = self.parse_arg()?;
                Ok(TexNode::ColorBox {
                    bg,
                    frame: None,
                    inner: Box::new(inner),
                })
            }
            "fcolorbox" => {
                // Peek the optional [model] so it can convert the
                // background spec too, not just the frame.
                self.skip_ws();
                let model = if self.peek() == Some('[') {
                    let save = self.pos;
                    self.pos += 1;
                    let mut model = String::new();
                    while let Some(c) = self.peek() {
                        if c == ']' {
                            break;
                        }
                        model.push(c);
                        self.pos += 1;
                    }
                    if self.peek() == Some(']') {
                        self.pos += 1;
                        Some(model.trim().to_string())
                    } else {
                        self.pos = save;
                        None
                    }
                } else {
                    None
                };
                let convert = |spec: String| match &model {
                    Some(model) => color_model_to_hex(model, &spec)
                        .unwrap_or_else(|_| "#000000".to_string()),
                    None => spec,
                };
                let frame = convert(self.parse_raw_braced()?);
                let bg = convert(self.parse_raw_braced()?);
                let inner = self.parse_arg()?;
                Ok(TexNode::ColorBox {
                    bg,
                    frame: Some(frame),
                    inner: Box::new(inner),
                })
            }
            // Colour declarations: consumed, no visual effect.
            "definecolor" => {
                let _name = self.parse_raw_braced()?;
                let _model = self.parse_raw_braced()?;
                let _spec = self.parse_raw_braced()?;
                Ok(TexNode::Group(Vec::new()))
            }
            "colorlet" => {
                let _name = self.parse_raw_braced()?;
                let _spec = self.parse_raw_braced()?;
                Ok(TexNode::Group(Vec::new()))
            }
            "pagecolor" => {
                let _color = self.parse_color_arg()?;
                Ok(TexNode::Group(Vec::new()))
            }
            // `\over` & friends are handled infix by `parse_sequence`;
            // reaching here means one appeared where no numerator exists.
            "over" | "atop" | "choose" | "brace" | "brack" => {
                Err(format!("unexpected '\\{}' with no numerator", name))
            }
            _ => self.unknown_command_placeholder(name),
        }
    }

    #[inline(never)]
    fn dispatch_style_accent(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            "verb" => {
                // \verb|...| / \verb*|...|: literal until the
                // delimiter repeats (comment stripping already
                // preserves the contents verbatim).
                if self.peek() == Some('*') {
                    self.bump();
                }
                let delim = self.bump().ok_or("\\verb needs a delimiter")?;
                let mut text = String::new();
                loop {
                    match self.bump() {
                        Some(c) if c == delim => break,
                        Some(c) => text.push(c),
                        None => return Err("unterminated \\verb".to_string()),
                    }
                }
                Ok(TexNode::Style {
                    style: TextStyle::Tt,
                    inner: Box::new(TexNode::Text(text)),
                })
            }
            "text" => {
                let inner = self.parse_text_arg()?;
                Ok(TexNode::Style { style: TextStyle::Text, inner: Box::new(inner) })
            }
            "mathrm" | "mathbf" | "mathit" | "mathbb" | "mathcal" | "mathfrak"
            | "mathscr" | "mathsf" | "mathtt" | "boldsymbol" | "bm" | "pmb"
            | "mathbfit" | "mathbfsf" | "mathnormal" | "mathbold" => {
                let style = match name {
                    "mathrm" => TextStyle::Rm,
                    "mathbf" | "boldsymbol" | "bm" | "pmb" | "mathbold" => TextStyle::Bf,
                    "mathit" | "mathnormal" => TextStyle::It,
                    "mathbb" => TextStyle::Bb,
                    "mathcal" => TextStyle::Cal,
                    "mathfrak" => TextStyle::Frak,
                    "mathscr" => TextStyle::Scr,
                    "mathsf" => TextStyle::Sf,
                    "mathtt" => TextStyle::Tt,
                    "mathbfit" => TextStyle::BfIt,
                    _ => TextStyle::BfSf,
                };
                let inner = self.parse_arg()?;
                Ok(TexNode::Style { style, inner: Box::new(inner) })
            }
            // Text-mode font commands take literal text (spaces kept).
            "textbf" | "textit" | "textrm" | "textsf" | "texttt" | "textsc"
            | "textsl" | "textmd" | "textup" | "textnormal" | "emph" | "mbox"
            | "intertext" | "shortintertext" => {
                let style = match name {
                    "textbf" => TextStyle::Bf,
                    "textit" | "textsl" | "emph" => TextStyle::It,
                    "textrm" | "textup" => TextStyle::Rm,
                    "textsf" => TextStyle::Sf,
                    "texttt" => TextStyle::Tt,
                    "textsc" => TextStyle::Sc,
                    "mbox" | "intertext" | "shortintertext" => TextStyle::Text,
                    _ => TextStyle::Normal,
                };
                let inner = self.parse_text_arg()?;
                Ok(TexNode::Style { style, inner: Box::new(inner) })
            }
            // Accents (over and under).
            "overline" | "hat" | "vec" | "tilde" | "bar" | "dot" | "ddot"
            | "dddot" | "ddddot" | "check" | "acute" | "grave" | "breve"
            | "mathring" | "widehat" | "widetilde" | "underline" | "overbrace"
            | "underbrace" | "overbracket" | "underbracket" | "overleftarrow"
            | "overrightarrow" | "overleftrightarrow" | "underleftarrow"
            | "underrightarrow" | "underleftrightarrow" => {
                let accent = match name {
                    "overline" => AccentKind::Overline,
                    "hat" => AccentKind::Hat,
                    "vec" => AccentKind::Vec,
                    "tilde" => AccentKind::Tilde,
                    "bar" => AccentKind::Bar,
                    "dot" => AccentKind::Dot,
                    "ddot" => AccentKind::Ddot,
                    "dddot" | "ddddot" => AccentKind::Dddot,
                    "check" => AccentKind::Check,
                    "acute" => AccentKind::Acute,
                    "grave" => AccentKind::Grave,
                    "breve" => AccentKind::Breve,
                    "mathring" => AccentKind::Mathring,
                    "widehat" => AccentKind::Widehat,
                    "widetilde" => AccentKind::Widetilde,
                    "underline" => AccentKind::Underline,
                    "overbrace" => AccentKind::Overbrace,
                    "underbrace" => AccentKind::Underbrace,
                    "overbracket" => AccentKind::Overbracket,
                    "underbracket" => AccentKind::Underbracket,
                    "overleftarrow" => AccentKind::Overleftarrow,
                    "overrightarrow" => AccentKind::Overrightarrow,
                    "overleftrightarrow" => AccentKind::Overleftrightarrow,
                    "underleftarrow" => AccentKind::Underleftarrow,
                    "underrightarrow" => AccentKind::Underrightarrow,
                    _ => AccentKind::Underleftrightarrow,
                };
                let base = self.parse_arg()?;
                Ok(TexNode::Accent { accent, base: Box::new(base) })
            }
            _ => self.unknown_command_placeholder(name),
        }
    }

    #[inline(never)]
    fn dispatch_spacing(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            "quad" => Ok(TexNode::Space(1.0)),
            "qquad" => Ok(TexNode::Space(2.0)),
            "thinspace" => Ok(TexNode::Space(1.0 / 6.0)),
            "medspace" => Ok(TexNode::Space(2.0 / 9.0)),
            "thickspace" => Ok(TexNode::Space(5.0 / 18.0)),
            "enspace" => Ok(TexNode::Space(0.5)),
            "nobreakspace" => Ok(TexNode::Space(0.25)),
            "negthinspace" => Ok(TexNode::Space(-1.0 / 6.0)),
            "negmedspace" => Ok(TexNode::Space(-2.0 / 9.0)),
            "negthickspace" => Ok(TexNode::Space(-5.0 / 18.0)),
            "hfill" | "hfil" => Ok(TexNode::Space(1.0)),
            "vfill" | "vfil" => Ok(TexNode::Space(0.0)),
            // Dimension spacing: `\hspace{1em}`, `\hspace*{2cm}`,
            // `\kern-1pt`, `\mkern 3mu`, `\mskip`, `\hskip`, `\vskip`,
            // `\vspace{...}`, `\mspace{...}`.
            "hspace" | "vspace" => {
                self.eat_star();
                Ok(TexNode::Space(self.parse_dimension()?))
            }
            "kern" | "mkern" | "mskip" | "hskip" | "vskip" | "mspace" => {
                Ok(TexNode::Space(self.parse_dimension()?))
            }
            // `\pmod{...}` -> "(mod ...)".
            "pmod" => {
                self.skip_ws();
                let has_arg = matches!(self.peek(), Some('{'))
                    || matches!(self.peek(), Some(c) if c.is_alphanumeric())
                    || self.peek() == Some('\\');
                let mut parts: Vec<TexNode> = vec![
                    TexNode::Symbol("(".to_string()),
                    TexNode::Text("mod".to_string()),
                ];
                if has_arg {
                    parts.push(TexNode::Space(1.0 / 3.0));
                    match self.parse_arg()? {
                        TexNode::Group(nodes) => parts.extend(nodes),
                        node => parts.push(node),
                    }
                }
                parts.push(TexNode::Symbol(")".to_string()));
                Ok(TexNode::Group(parts))
            }
            // Delimiter names usable as standalone symbols.
            "mod" => Ok(TexNode::Group(vec![
                TexNode::Space(1.0 / 3.0),
                TexNode::Text("mod".to_string()),
            ])),
            "bmod" => Ok(TexNode::Group(vec![
                TexNode::Space(1.0 / 3.0),
                TexNode::Text("mod".to_string()),
                TexNode::Space(1.0 / 3.0),
            ])),
            "pod" => {
                let inner = self.parse_arg()?;
                Ok(TexNode::Group(vec![
                    TexNode::Space(1.0 / 3.0),
                    TexNode::Symbol("(".to_string()),
                    inner,
                    TexNode::Symbol(")".to_string()),
                ]))
            }
            // Limit-placement modifiers outside the script loop
            // (there they are skipped): no-ops.
            _ => self.unknown_command_placeholder(name),
        }
    }

    #[inline(never)]
    fn dispatch_misc(&mut self, name: &str) -> Result<TexNode, String> {
        match name {
            // Stacked material: `\overset{a}{b}`, `\underset{a}{b}`,
            // `\stackrel{a}{b}`.
            "overset" | "stackrel" => {
                let top = self.parse_arg()?;
                let base = self.parse_arg()?;
                Ok(TexNode::Stack {
                    top: Some(Box::new(top)),
                    base: Box::new(base),
                    bottom: None,
                })
            }
            "underset" => {
                let bottom = self.parse_arg()?;
                let base = self.parse_arg()?;
                Ok(TexNode::Stack {
                    top: None,
                    base: Box::new(base),
                    bottom: Some(Box::new(bottom)),
                })
            }
            // Extensible arrows: `\xrightarrow[below]{above}` & family.
            "xrightarrow" | "xleftarrow" | "xRightarrow" | "xLeftarrow"
            | "xleftrightarrow" | "xLeftrightarrow" | "xmapsto"
            | "xhookrightarrow" | "xhookleftarrow" | "xlongequal" => {
                let arrow = match name {
                    "xrightarrow" => "→",
                    "xleftarrow" => "←",
                    "xRightarrow" => "⇒",
                    "xLeftarrow" => "⇐",
                    "xleftrightarrow" => "↔",
                    "xLeftrightarrow" => "⇔",
                    "xmapsto" => "↦",
                    "xhookrightarrow" => "↪",
                    "xhookleftarrow" => "↩",
                    _ => "=",
                };
                let bottom = self.parse_optional_bracket_arg()?;
                let top = self.parse_arg()?;
                Ok(TexNode::Stack {
                    top: Some(Box::new(top)),
                    base: Box::new(TexNode::Symbol(arrow.to_string())),
                    bottom: bottom.map(Box::new),
                })
            }
            // `\substack{... \\ ...}`.
            "substack" => self.parse_substack(),
            // Atom-class wrappers and friends: content passes through.
            // Cancellation strikes, drawn as diagonal lines.
            "cancel" | "bcancel" | "xcancel" | "sout" => {
                let kind = match name {
                    "bcancel" => CancelKind::Down,
                    "xcancel" => CancelKind::Cross,
                    "sout" => CancelKind::Strike,
                    _ => CancelKind::Up,
                };
                let inner = self.parse_arg()?;
                Ok(TexNode::Cancel { inner: Box::new(inner), kind })
            }
            "cancelto" => {
                let value = self.parse_arg()?;
                let inner = self.parse_arg()?;
                Ok(TexNode::Stack {
                    top: Some(Box::new(value)),
                    base: Box::new(TexNode::Cancel {
                        inner: Box::new(inner),
                        kind: CancelKind::Up,
                    }),
                    bottom: None,
                })
            }
            "mathbin" | "mathrel" | "mathord" | "mathopen" | "mathclose"
            | "mathpunct" | "mathinner" | "mathop" | "mathalpha"
            | "ensuremath" | "smash" | "reflectbox" => {
                if name == "smash" {
                    self.eat_optional_bracket_raw();
                }
                self.parse_arg()
            }
            // `\mathchoice{display}{text}{script}{scriptscript}`:
            // the text variant is the closest single choice.
            "mathchoice" => {
                let _display = self.parse_arg()?;
                let text = self.parse_arg()?;
                let _script = self.parse_arg()?;
                let _scriptscript = self.parse_arg()?;
                Ok(text)
            }
            // Phantoms reserve (approximate) space, show nothing.
            "phantom" | "hphantom" => {
                let inner = self.parse_arg()?;
                let width = node_to_plain(&inner).chars().count() as f32 * 0.5;
                Ok(TexNode::Space(width.min(10.0)))
            }
            "vphantom" => {
                let _inner = self.parse_arg()?;
                Ok(TexNode::Space(0.0))
            }
            "mathstrut" | "strut" => Ok(TexNode::Group(Vec::new())),
            // Boxes with ignored geometry: content passes through.
            "framebox" | "makebox" => {
                self.eat_optional_bracket_raw();
                self.eat_optional_bracket_raw();
                let inner = self.parse_arg()?;
                Ok(TexNode::Boxed { inner: Box::new(inner) })
            }
            "parbox" => {
                self.eat_optional_bracket_raw();
                let _width = self.parse_raw_braced()?;
                self.parse_arg()
            }
            "raisebox" => {
                let _lift = self.parse_raw_braced()?;
                self.eat_optional_bracket_raw();
                self.eat_optional_bracket_raw();
                self.parse_arg()
            }
            "rotatebox" => {
                self.eat_optional_bracket_raw();
                let _angle = self.parse_raw_braced()?;
                self.parse_arg()
            }
            "scalebox" => {
                let _sx = self.parse_raw_braced()?;
                self.eat_optional_bracket_raw();
                self.parse_arg()
            }
            "resizebox" => {
                self.eat_star();
                let _w = self.parse_raw_braced()?;
                let _h = self.parse_raw_braced()?;
                self.parse_arg()
            }
            // `\rule[lift]{width}{height}`: a filled block.
            "rule" => {
                self.eat_optional_bracket_raw();
                let _w = self.parse_raw_braced()?;
                let _h = self.parse_raw_braced()?;
                Ok(TexNode::Symbol("■".to_string()))
            }
            // Links: show the link text; `\url` shows the URL itself.
            "href" => {
                let _url = self.parse_raw_braced()?;
                self.parse_arg()
            }
            "hyperref" => {
                self.eat_optional_bracket_raw();
                self.parse_arg()
            }
            "url" | "nolinkurl" => {
                let url = self.parse_raw_braced()?;
                Ok(TexNode::Text(url))
            }
            // MathJax-isms seen in the wild: `\require{...}` is a
            // no-op, `\class{name}{...}` / `\cssId` / `\style` pass
            // their content through, `\enclose{notation}{...}` boxes.
            "require" => {
                let _pkg = self.parse_raw_braced()?;
                Ok(TexNode::Group(Vec::new()))
            }
            "class" | "cssId" | "style" => {
                let _spec = self.parse_raw_braced()?;
                self.parse_arg()
            }
            "enclose" => {
                let _notation = self.parse_raw_braced()?;
                let inner = self.parse_arg()?;
                Ok(TexNode::Boxed { inner: Box::new(inner) })
            }
            // `\not` overlays a slash on the next atom: `\not=`,
            // `\not\in` (the precomposed `\notin` also exists).
            "not" => {
                self.skip_ws();
                match self.peek() {
                    None | Some('}') => Ok(TexNode::Symbol("¬".to_string())),
                    _ => {
                        let arg = self.parse_arg()?;
                        Ok(apply_combining(arg, '\u{0338}'))
                    }
                }
            }
            // `\mod`, `\bmod`, `\pod{...}` (`\pmod` is above).
            "limits" | "nolimits" | "displaylimits" => Ok(TexNode::Group(Vec::new())),
            // Font / size switches: no-ops (following content renders
            // in the ambient style).
            "bfseries" | "itshape" | "rmfamily" | "sffamily" | "ttfamily"
            | "scshape" | "slshape" | "mdseries" | "upshape" | "normalfont"
            | "em" | "bf" | "it" | "rm" | "sf" | "tt" | "cal" | "mit"
            | "tiny" | "scriptsize" | "footnotesize" | "small" | "normalsize"
            | "large" | "Large" | "LARGE" | "huge" | "Huge" | "centering"
            | "raggedright" | "raggedleft" | "noindent" | "par" | "newline"
            | "linebreak" | "pagebreak" | "clearpage" | "newpage"
            | "smallskip" | "medskip" | "bigskip" | "vss" | "hss" => {
                Ok(TexNode::Group(Vec::new()))
            }
            _ => self.unknown_command_placeholder(name),
        }
    }

    /// Parse one delimiter after `\left` / `\right`: `(`, `[`, `{`, `|`,
    /// `.` (empty), `\langle`, `\rangle`, `\{`, `\}`, `\|`, ...
    fn parse_delimiter(&mut self) -> Result<Option<char>, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("missing delimiter after \\left / \\right".to_string()),
            Some('.') => {
                self.pos += 1;
                Ok(None)
            }
            Some(c) if "()[]{}|/<>".contains(c) => {
                self.pos += 1;
                Ok(Some(c))
            }
            Some('\\') => {
                self.pos += 1;
                match self.peek() {
                    Some(c) if c.is_ascii_alphabetic() => {
                        let mut name = String::new();
                        while let Some(c) = self.peek() {
                            if c.is_ascii_alphabetic() {
                                name.push(c);
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        match name.as_str() {
                            "langle" => Ok(Some('⟨')),
                            "rangle" => Ok(Some('⟩')),
                            "lbrace" => Ok(Some('{')),
                            "rbrace" => Ok(Some('}')),
                            "lbrack" => Ok(Some('[')),
                            "rbrack" => Ok(Some(']')),
                            "lfloor" => Ok(Some('⌊')),
                            "rfloor" => Ok(Some('⌋')),
                            "lceil" => Ok(Some('⌈')),
                            "rceil" => Ok(Some('⌉')),
                            "vert" | "lvert" | "rvert" => Ok(Some('|')),
                            "Vert" | "lVert" | "rVert" => Ok(Some('‖')),
                            "ulcorner" => Ok(Some('⌜')),
                            "urcorner" => Ok(Some('⌝')),
                            "llcorner" => Ok(Some('⌞')),
                            "lrcorner" => Ok(Some('⌟')),
                            "lgroup" => Ok(Some('⟮')),
                            "rgroup" => Ok(Some('⟯')),
                            "llbracket" | "lBrack" => Ok(Some('⟦')),
                            "rrbracket" | "rBrack" => Ok(Some('⟧')),
                            "uparrow" => Ok(Some('↑')),
                            "downarrow" => Ok(Some('↓')),
                            "updownarrow" => Ok(Some('↕')),
                            "Uparrow" => Ok(Some('⇑')),
                            "Downarrow" => Ok(Some('⇓')),
                            "Updownarrow" => Ok(Some('⇕')),
                            "backslash" => Ok(Some('\\')),
                            _ => Err(format!("invalid delimiter: \\{}", name)),
                        }
                    }
                    Some('{') => {
                        self.pos += 1;
                        Ok(Some('{'))
                    }
                    Some('}') => {
                        self.pos += 1;
                        Ok(Some('}'))
                    }
                    Some('|') => {
                        self.pos += 1;
                        Ok(Some('‖'))
                    }
                    Some(c) => Err(format!("invalid delimiter: \\{}", c)),
                    None => Err("missing delimiter after \\left / \\right".to_string()),
                }
            }
            Some(c) => Err(format!("invalid delimiter: '{}'", c)),
        }
    }

    fn parse_begin_env(&mut self) -> Result<TexNode, String> {
        self.skip_ws();
        self.expect_char('{', "the environment name after \\begin")?;
        let mut env = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() || c == '*' {
                env.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_char('}', "closing the environment name after \\begin")?;
        match env.as_str() {
            "matrix" | "pmatrix" | "bmatrix" | "vmatrix" | "smallmatrix" => {
                let kind = match env.as_str() {
                    "pmatrix" => MatrixKind::Paren,
                    "bmatrix" => MatrixKind::Bracket,
                    "vmatrix" => MatrixKind::VBar,
                    _ => MatrixKind::Plain,
                };
                let rows = self.parse_env_rows(&env)?;
                Ok(TexNode::Matrix { rows, kind })
            }
            // `Bmatrix` / `Vmatrix` have no MatrixKind; wrap a plain
            // matrix in the corresponding delimiters.
            "Bmatrix" | "Vmatrix" => {
                let (left, right) = if env == "Bmatrix" {
                    (Some('{'), Some('}'))
                } else {
                    (Some('‖'), Some('‖'))
                };
                let rows = self.parse_env_rows(&env)?;
                Ok(TexNode::Delimited {
                    left,
                    inner: Box::new(TexNode::Matrix { rows, kind: MatrixKind::Plain }),
                    right,
                })
            }
            "align" | "align*" | "aligned" | "split" | "flalign" | "flalign*"
            | "eqnarray" | "eqnarray*" | "alignat" | "alignat*" | "alignedat"
            | "xalignat" | "xalignat*" | "xxalignat" => {
                let numbered = matches!(env.as_str(), "align" | "flalign" | "eqnarray" | "alignat" | "xalignat");
                // `alignat{2}` / `alignedat{2}` take a column count;
                // `aligned[t]` / `split` may take a placement.
                if env.contains("alignat") || env == "alignedat" {
                    let _cols = self.parse_raw_braced().unwrap_or_default();
                } else {
                    self.eat_optional_bracket_raw();
                }
                let rows = self.parse_env_rows(&env)?;
                // Document-level numbering: continue from the shared
                // counter, register row labels, advance past the
                // numbered rows (tagged / \notag rows consume none).
                let start = *self.eq_counter + 1;
                let labels = align_row_labels(&rows, numbered, start);
                for (row, label) in rows.iter().zip(labels.iter()) {
                    if let Some(label) = label {
                        let num = label.trim_start_matches('(').trim_end_matches(')');
                        let mut names = Vec::new();
                        for cell in row {
                            collect_labels(cell, &mut names);
                        }
                        for name in names {
                            self.labels.insert(name, num.to_string());
                        }
                    }
                }
                if numbered {
                    *self.eq_counter += rows
                        .iter()
                        .filter(|row| {
                            let (tag, notag) = row_tag_info(row);
                            tag.is_none() && !notag
                        })
                        .count();
                }
                Ok(TexNode::Align { rows, numbered, start })
            }
            "array" | "darray" => {
                // `\begin{array}[t]{c|c||p{3cm}...}`: optional
                // placement, then the column spec (`|` rules and
                // `p{width}` fixed widths included).
                self.eat_optional_bracket_raw();
                let spec = self.parse_raw_braced().unwrap_or_default();
                let (aligns, rules, widths) = parse_array_spec(&spec);
                let rows = self.parse_env_rows(&env)?;
                Ok(TexNode::Array { rows, aligns, rules, widths })
            }
            "cases" | "dcases" | "drcases" => {
                let rows = self.parse_env_rows(&env)?;
                if env == "drcases" {
                    // Right-brace cases.
                    Ok(TexNode::Delimited {
                        left: None,
                        inner: Box::new(TexNode::Align { rows, numbered: false, start: 1 }),
                        right: Some('}'),
                    })
                } else {
                    Ok(TexNode::Cases { rows })
                }
            }
            "rcases" => {
                let rows = self.parse_env_rows(&env)?;
                Ok(TexNode::Delimited {
                    left: None,
                    inner: Box::new(TexNode::Align { rows, numbered: false, start: 1 }),
                    right: Some('}'),
                })
            }
            "gathered" | "gathered*" | "gather" | "gather*" | "subarray" => {
                // Optional vertical-alignment argument `[t]`/`[b]`/`[c]`
                // (accepted and ignored); `subarray{c}` takes a column
                // spec instead.
                if env == "subarray" {
                    let _spec = self.parse_raw_braced().unwrap_or_default();
                } else {
                    self.eat_optional_bracket_raw();
                }
                let mut rows = self.parse_env_rows(&env)?;
                if env == "gather" {
                    // Numbered like align: one number per row.
                    self.number_rows(&mut rows, true);
                }
                Ok(TexNode::Gathered { rows })
            }
            "multline" | "multline*" => {
                let mut rows = self.parse_env_rows(&env)?;
                if env == "multline" {
                    // One number for the whole equation (last row).
                    self.number_rows(&mut rows, false);
                }
                Ok(TexNode::Multline { rows })
            }
            // Display wrappers: the content is ordinary math rows.
            // `equation` (unstarred) is numbered, like `gather`.
            "equation" | "equation*" | "displaymath" | "math" | "subequations" => {
                self.eat_optional_bracket_raw();
                let mut rows = self.parse_env_rows(&env)?;
                if env == "equation" {
                    self.number_rows(&mut rows, false);
                }
                Ok(TexNode::Gathered { rows })
            }
            // Unknown environment: degrade to centred rows with the
            // content still parsed, instead of rejecting the whole
            // formula. An optional `[...]` argument is consumed.
            _ => {
                self.eat_optional_bracket_raw();
                let rows = self.parse_env_rows(&env)?;
                Ok(TexNode::Gathered { rows })
            }
        }
    }

    /// Append an automatic `(n)` tag to numbered rows (`gather`:
    /// every row; `equation` / `multline`: the last row only),
    /// respecting an explicit `\tag` / `\notag`, registering row
    /// labels and advancing the document equation counter.
    fn number_rows(&mut self, rows: &mut [Vec<TexNode>], every_row: bool) {
        let n = rows.len();
        for (i, row) in rows.iter_mut().enumerate() {
            if !every_row && i + 1 != n {
                continue;
            }
            let (tag, notag) = row_tag_info(row);
            let shown = if let Some(t) = tag {
                Some(t)
            } else if notag {
                None
            } else {
                *self.eq_counter += 1;
                let t = format!("({})", *self.eq_counter);
                row.push(TexNode::Tag(t.clone()));
                Some(t)
            };
            if let Some(shown) = shown {
                let num = shown.trim_start_matches('(').trim_end_matches(')');
                let mut names = Vec::new();
                for cell in row.iter() {
                    collect_labels(cell, &mut names);
                }
                for name in names {
                    self.labels.insert(name, num.to_string());
                }
            }
        }
    }

    /// Parse the rows of an environment (`&`-separated cells, `\\`- or
    /// `\end`-terminated rows) and consume the matching `\end{env}`.
    /// Returns the rows; a trailing `\\` before `\end` does not create an
    /// extra empty row.
    fn parse_env_rows(&mut self, env: &str) -> Result<Vec<Vec<TexNode>>, String> {
        let mut rows: Vec<Vec<TexNode>> = Vec::new();
        loop {
            // Parse one row: cells separated by `&`, ended by `\\` or `\end`.
            let mut row: Vec<TexNode> = Vec::new();
            let ended_by_end;
            loop {
                let cell_nodes = self.parse_sequence(Stop {
                    amp: true,
                    double_backslash: true,
                    end: true,
                    ..Stop::default()
                })?;
                let cell = match cell_nodes.len() {
                    0 => TexNode::Group(Vec::new()),
                    1 => cell_nodes.into_iter().next().unwrap(),
                    _ => TexNode::Group(cell_nodes),
                };
                row.push(cell);
                self.skip_ws();
                if self.peek() == Some('&') {
                    self.pos += 1;
                    continue;
                }
                if self.is_double_backslash() {
                    self.pos += 2;
                    // `\\*` (no page break here) — the star is not
                    // a literal `*` in the next row.
                    self.eat_star();
                    // Optional row-spacing argument `\\[4pt]`: accepted
                    // and ignored (as in TeX, a `[` right after `\\`
                    // is the spacing argument, not a new row's `[`).
                    let save = self.pos;
                    if self.peek() == Some('[') {
                        let mut closed = false;
                        while let Some(c) = self.bump() {
                            if c == ']' {
                                closed = true;
                                break;
                            }
                        }
                        if !closed {
                            self.pos = save;
                        }
                    } else {
                        self.pos = save;
                    }
                    ended_by_end = false;
                    break;
                }
                if self.peek_command_name().as_deref() == Some("end") {
                    ended_by_end = true;
                    break;
                }
                if self.peek().is_none() {
                    return Err(format!("unterminated \\begin{{{}}} environment", env));
                }
                return Err("unexpected input inside environment".to_string());
            }
            // A trailing `\\` before `\end` does not create an empty row.
            let row_is_empty =
                row.len() == 1 && matches!(&row[0], TexNode::Group(v) if v.is_empty());
            if !(ended_by_end && row_is_empty) {
                rows.push(row);
            }
            if ended_by_end {
                break;
            }
        }

        // Consume `\end{...}` and check the name matches.
        self.skip_ws();
        match self.peek_command_name().as_deref() {
            Some("end") => {}
            _ => return Err(format!("\\begin{{{}}} without a matching \\end", env)),
        }
        self.pos += 1; // '\'
        for _ in 0.."end".len() {
            self.pos += 1;
        }
        self.skip_ws();
        self.expect_char('{', "the environment name after \\end")?;
        let mut end_env = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() || c == '*' {
                end_env.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_char('}', "closing the environment name after \\end")?;
        if end_env != env {
            return Err(format!(
                "\\begin{{{}}} closed by \\end{{{}}}",
                env, end_env
            ));
        }
        Ok(rows)
    }
}

// ---------------------------------------------------------------------------
// Array column spec + mhchem (\ce / \pu)
// ---------------------------------------------------------------------------

/// Parse an `array` column spec into (aligns, rules, widths):
/// `l`/`c`/`r`, `p{3cm}`/`m{..}`/`b{..}` fixed-width columns
/// (left-aligned, width in em), `|` rules, `*{n}{spec}` repeats,
/// and `@{..}` / `!{..}` / `>{..}` / `<{..}` declarations (accepted
/// and ignored). `S` (siunitx) centres, `X` (tabularx) is left.
fn parse_array_spec(spec: &str) -> (Vec<char>, Vec<u8>, Vec<Option<f32>>) {
    fn parse_into(
        chars: &[char],
        aligns: &mut Vec<char>,
        rules: &mut Vec<u8>,
        widths: &mut Vec<Option<f32>>,
        depth: usize,
    ) {
        let mut i = 0usize;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            match c {
                'l' | 'c' | 'r' => {
                    aligns.push(c);
                    widths.push(None);
                    rules.push(0);
                }
                'S' => {
                    aligns.push('c');
                    widths.push(None);
                    rules.push(0);
                    // Optional [options] after S.
                    if let Some((_, end)) = read_bracket(chars, i) {
                        i = end;
                    }
                }
                'X' => {
                    aligns.push('l');
                    widths.push(None);
                    rules.push(0);
                }
                'p' | 'm' | 'b' => {
                    let width = match read_braced(chars, i) {
                        Some((dim, end)) => {
                            i = end;
                            Some(dimension_to_em(&dim))
                        }
                        None => None,
                    };
                    aligns.push('l');
                    widths.push(width);
                    rules.push(0);
                }
                '|' => {
                    if let Some(last) = rules.last_mut() {
                        *last = last.saturating_add(1);
                    }
                }
                '*' if depth < 4 => {
                    // *{n}{spec}: repeat the sub-spec n times.
                    if let Some((n_raw, end)) = read_braced(chars, i) {
                        if let Some((sub, end2)) = read_braced(chars, end) {
                            let n = n_raw.trim().parse::<usize>().unwrap_or(0).min(64);
                            let sub_chars: Vec<char> = sub.chars().collect();
                            for _ in 0..n {
                                parse_into(&sub_chars, aligns, rules, widths, depth + 1);
                            }
                            i = end2;
                        }
                    }
                }
                '@' | '!' | '>' | '<' => {
                    if let Some((_, end)) = read_braced(chars, i) {
                        i = end;
                    }
                }
                'D' => {
                    // dcolumn D{in}{out}{places}: centred decimal column.
                    for _ in 0..3 {
                        if let Some((_, end)) = read_braced(chars, i) {
                            i = end;
                        }
                    }
                    aligns.push('c');
                    widths.push(None);
                    rules.push(0);
                }
                _ => {}
            }
        }
    }
    let chars: Vec<char> = spec.chars().collect();
    let (mut aligns, mut widths) = (Vec::new(), Vec::new());
    let mut rules: Vec<u8> = vec![0];
    parse_into(&chars, &mut aligns, &mut rules, &mut widths, 0);
    (aligns, rules, widths)
}

/// Upright text node (element symbols, unit names).
fn chem_text(s: &str) -> TexNode {
    TexNode::Style {
        style: TextStyle::Rm,
        inner: Box::new(TexNode::Text(s.to_string())),
    }
}

/// Attach a sub/superscript to the previous node (or an empty base
/// for isotope pre-scripts like `\ce{^{227}_{90}Th}`).
fn chem_script(nodes: &mut Vec<TexNode>, is_sup: bool, arg: TexNode) {
    // Merge `^{227}_{90}` / `_{90}^{227}` on an empty base.
    if let Some(last) = nodes.last_mut() {
        let merged = match (&*last, is_sup) {
            (TexNode::Sup { base, sup }, false)
                if matches!(&**base, TexNode::Group(v) if v.is_empty()) =>
            {
                Some(TexNode::SupSub {
                    base: Box::new(TexNode::Group(Vec::new())),
                    sup: sup.clone(),
                    sub: Box::new(arg.clone()),
                })
            }
            (TexNode::Sub { base, sub }, true)
                if matches!(&**base, TexNode::Group(v) if v.is_empty()) =>
            {
                Some(TexNode::SupSub {
                    base: Box::new(TexNode::Group(Vec::new())),
                    sup: Box::new(arg.clone()),
                    sub: sub.clone(),
                })
            }
            _ => None,
        };
        if let Some(m) = merged {
            *last = m;
            return;
        }
    }
    let base = nodes.pop().unwrap_or(TexNode::Group(Vec::new()));
    nodes.push(if is_sup {
        TexNode::Sup { base: Box::new(base), sup: Box::new(arg) }
    } else {
        TexNode::Sub { base: Box::new(base), sub: Box::new(arg) }
    });
}

/// mhchem `\ce{...}` (basic support): element symbols upright,
/// stoichiometric subscripts (`H2SO4`), charges (`Fe^3+`, `Na+`,
/// `SO4^2-`), coefficients (`2H2`), arrows (`->`, `<=>`, `->[a][b]`),
/// states (`H2O(l)`), hydrates (`CuSO4.5H2O`), isotopes
/// (`^{227}_{90}Th`), bonds (`-`, `=`, `#`), `\frac{1}{2}` and
/// `$...$` math islands.
fn chem_nodes(src: &str) -> Vec<TexNode> {
    let chars: Vec<char> = src.chars().collect();
    let mut nodes: Vec<TexNode> = Vec::new();
    let mut i = 0usize;
    // True when the previous token can take a stoichiometric
    // subscript (element, closing bracket, existing script).
    let can_sub = |nodes: &[TexNode]| match nodes.last() {
        Some(TexNode::Style { .. }) => true,
        Some(TexNode::Symbol(s)) => matches!(s.as_str(), ")" | "]" | "}"),
        Some(TexNode::Sup { .. } | TexNode::Sub { .. } | TexNode::SupSub { .. }) => true,
        _ => false,
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' => {
                // Collapse runs of whitespace to one small space,
                // never leading / after an operator space.
                if !nodes.is_empty()
                    && !matches!(nodes.last(), Some(TexNode::Space(_)))
                {
                    nodes.push(TexNode::Space(0.3));
                }
                i += 1;
            }
            '$' => {
                // Math island: $...$ parsed as ordinary TeX.
                let start = i + 1;
                let mut j = start;
                while j < chars.len() && chars[j] != '$' {
                    j += 1;
                }
                let inner: String = chars[start..j].iter().collect();
                if let Ok(doc) = parse_tex(&inner) {
                    nodes.extend(doc.nodes);
                } else {
                    nodes.push(TexNode::Text(inner));
                }
                i = if j < chars.len() { j + 1 } else { j };
            }
            '\\' => {
                if let Some((name, after)) = read_command(&chars, i) {
                    match name.as_str() {
                        "frac" | "dfrac" | "tfrac" => {
                            let (num, e1) = read_braced(&chars, after)
                                .unwrap_or_default();
                            let (den, e2) = read_braced(&chars, e1)
                                .unwrap_or_default();
                            nodes.push(TexNode::Frac {
                                num: Box::new(TexNode::Group(chem_nodes(&num))),
                                den: Box::new(TexNode::Group(chem_nodes(&den))),
                                display: name == "dfrac",
                            });
                            i = e2;
                        }
                        "text" => {
                            let (t, e) = read_braced(&chars, after).unwrap_or_default();
                            nodes.push(chem_text(&t));
                            i = e;
                        }
                        _ => {
                            let sym = greek_symbol(&name)
                                .or_else(|| named_symbol(&name))
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| format!("\\{}", name));
                            nodes.push(TexNode::Symbol(sym));
                            i = after;
                        }
                    }
                } else {
                    i += 1;
                }
            }
            '{' => {
                if let Some((inner, end)) = read_braced(&chars, i) {
                    nodes.push(TexNode::Group(chem_nodes(&inner)));
                    i = end;
                } else {
                    i += 1;
                }
            }
            '^' | '_' => {
                let is_sup = c == '^';
                i += 1;
                let arg = if let Some((inner, end)) = read_braced(&chars, i) {
                    i = end;
                    TexNode::Group(chem_nodes(&inner))
                } else {
                    // Bare run: digits with an optional trailing
                    // charge sign (Fe^3+, SO4^2-), or a lone sign.
                    let mut run = String::new();
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        run.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() && matches!(chars[i], '+' | '-') {
                        run.push(chars[i]);
                        i += 1;
                    }
                    if run.is_empty() && i < chars.len() {
                        run.push(chars[i]);
                        i += 1;
                    }
                    TexNode::Text(run)
                };
                chem_script(&mut nodes, is_sup, arg);
            }
            '+' | '-' if !is_chem_arrow(&chars, i) => {
                // Charge without a caret: `Na+`, `Cl-` (sign right
                // after an element, followed by space / end / `)`).
                let next = chars.get(i + 1);
                let charge = matches!(nodes.last(), Some(TexNode::Style { .. }))
                    && matches!(next, None | Some(' ' | '\t' | ')' | ']'));
                if charge {
                    chem_script(&mut nodes, true, TexNode::Text(c.to_string()));
                    i += 1;
                } else {
                    nodes.push(TexNode::Symbol(c.to_string()));
                    i += 1;
                }
            }
            '<' | '=' | '-' if is_chem_arrow(&chars, i) => {
                let (arrow, len) = chem_arrow(&chars, i);
                i += len;
                // Optional [above][below] labels.
                let mut top = None;
                let mut bottom = None;
                if let Some((above, end)) = read_bracket(&chars, i) {
                    top = Some(Box::new(TexNode::Group(chem_nodes(&above))));
                    i = end;
                    if let Some((below, end)) = read_bracket(&chars, i) {
                        bottom = Some(Box::new(TexNode::Group(chem_nodes(&below))));
                        i = end;
                    }
                }
                let node = if top.is_some() || bottom.is_some() {
                    TexNode::Stack {
                        top,
                        base: Box::new(TexNode::Symbol(arrow.to_string())),
                        bottom,
                    }
                } else {
                    TexNode::Symbol(arrow.to_string())
                };
                if !matches!(nodes.last(), Some(TexNode::Space(_)) | None) {
                    nodes.push(TexNode::Space(0.3));
                }
                nodes.push(node);
                nodes.push(TexNode::Space(0.3));
            }
            '#' => {
                nodes.push(TexNode::Symbol("≡".to_string()));
                i += 1;
            }
            '.' => {
                // Hydrate dot: CuSO4.5H2O.
                nodes.push(TexNode::Symbol("·".to_string()));
                i += 1;
            }
            '(' | ')' | '[' | ']' | '/' | ',' | ';' | ':' | '*' => {
                nodes.push(TexNode::Symbol(c.to_string()));
                i += 1;
            }
            _ if c.is_ascii_digit() => {
                let mut run = String::new();
                while i < chars.len() && chars[i].is_ascii_digit() {
                    run.push(chars[i]);
                    i += 1;
                }
                if can_sub(&nodes) {
                    chem_script(&mut nodes, false, TexNode::Text(run));
                } else {
                    // Coefficient: keep a decimal part (1.5 O2 is
                    // written 1.5O2 in mhchem too, but only when the
                    // dot is between digits and no subscript applies).
                    if chars.get(i) == Some(&'.')
                        && chars.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false)
                    {
                        run.push('.');
                        i += 1;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            run.push(chars[i]);
                            i += 1;
                        }
                    }
                    nodes.push(TexNode::Text(run));
                }
            }
            _ if c.is_alphabetic() => {
                let mut run = String::new();
                while i < chars.len() && chars[i].is_alphabetic() {
                    run.push(chars[i]);
                    i += 1;
                }
                nodes.push(chem_text(&run));
            }
            _ => {
                nodes.push(TexNode::Symbol(c.to_string()));
                i += 1;
            }
        }
    }
    // Trim a trailing separator space.
    if matches!(nodes.last(), Some(TexNode::Space(_))) {
        nodes.pop();
    }
    nodes
}

fn is_chem_arrow(chars: &[char], i: usize) -> bool {
    let rest: String = chars[i..].iter().take(4).collect();
    ["->", "<->", "<=>", "<-", "=>", "-->", "<--"].iter().any(|a| rest.starts_with(a))
}

fn chem_arrow(chars: &[char], i: usize) -> (&'static str, usize) {
    let rest: String = chars[i..].iter().take(4).collect();
    for (pat, glyph) in [
        ("<=>", "⇌"),
        ("<->", "↔"),
        ("-->", "⟶"),
        ("<--", "⟵"),
        ("->", "→"),
        ("<-", "←"),
        ("=>", "⇒"),
    ] {
        if rest.starts_with(pat) {
            return (glyph, pat.len());
        }
    }
    ("→", 1)
}

/// mhchem `\pu{...}` (basic support): a number (with `e` exponent)
/// and upright units, `kJ/mol`, `mol-1` / `m^2` exponents, `.`
/// between units as a middle dot.
fn pu_nodes(src: &str) -> Vec<TexNode> {
    let chars: Vec<char> = src.chars().collect();
    let mut nodes: Vec<TexNode> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => {
                if !nodes.is_empty() && !matches!(nodes.last(), Some(TexNode::Space(_))) {
                    nodes.push(TexNode::Space(0.3));
                }
                i += 1;
            }
            '\\' => {
                if let Some((name, after)) = read_command(&chars, i) {
                    let sym = greek_symbol(&name)
                        .or_else(|| named_symbol(&name))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("\\{}", name));
                    nodes.push(chem_text(&sym));
                    i = after;
                } else {
                    i += 1;
                }
            }
            '^' => {
                i += 1;
                let arg = if let Some((inner, end)) = read_braced(&chars, i) {
                    i = end;
                    TexNode::Group(pu_nodes(&inner))
                } else {
                    let mut run = String::new();
                    if chars.get(i) == Some(&'-') {
                        run.push('-');
                        i += 1;
                    }
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        run.push(chars[i]);
                        i += 1;
                    }
                    TexNode::Text(run)
                };
                chem_script(&mut nodes, true, arg);
            }
            '/' => {
                nodes.push(TexNode::Symbol("/".to_string()));
                i += 1;
            }
            '.' => {
                // Between units: kJ.mol-1. After a number it was
                // consumed as a decimal point below.
                nodes.push(TexNode::Symbol("·".to_string()));
                i += 1;
            }
            '%' => {
                nodes.push(TexNode::Symbol("%".to_string()));
                i += 1;
            }
            _ if c.is_ascii_digit() => {
                // Exponent directly after a unit: mol-1 handled by
                // the '-' arm; m2 here.
                let after_unit = matches!(nodes.last(), Some(TexNode::Style { .. }));
                let mut run = String::new();
                while i < chars.len() && chars[i].is_ascii_digit() {
                    run.push(chars[i]);
                    i += 1;
                }
                if after_unit {
                    chem_script(&mut nodes, true, TexNode::Text(run));
                } else {
                    if chars.get(i) == Some(&'.')
                        && chars.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false)
                    {
                        run.push('.');
                        i += 1;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            run.push(chars[i]);
                            i += 1;
                        }
                    }
                    nodes.push(TexNode::Text(run));
                    // Scientific notation: 1.5e3 / 123e-4.
                    if matches!(chars.get(i), Some('e' | 'E')) {
                        let mut j = i + 1;
                        let mut exp = String::new();
                        if chars.get(j) == Some(&'-') {
                            exp.push('-');
                            j += 1;
                        }
                        let digits_start = j;
                        while j < chars.len() && chars[j].is_ascii_digit() {
                            exp.push(chars[j]);
                            j += 1;
                        }
                        if j > digits_start {
                            nodes.push(TexNode::Symbol("×".to_string()));
                            nodes.push(TexNode::Text("10".to_string()));
                            chem_script(&mut nodes, true, TexNode::Text(exp));
                            i = j;
                        }
                    }
                }
            }
            '-' => {
                // Negative exponent after a unit: mol-1.
                if matches!(nodes.last(), Some(TexNode::Style { .. }))
                    && chars.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false)
                {
                    let mut run = "-".to_string();
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        run.push(chars[i]);
                        i += 1;
                    }
                    chem_script(&mut nodes, true, TexNode::Text(run));
                } else {
                    nodes.push(TexNode::Symbol("-".to_string()));
                    i += 1;
                }
            }
            _ if c.is_alphabetic() => {
                let mut run = String::new();
                while i < chars.len() && chars[i].is_alphabetic() {
                    run.push(chars[i]);
                    i += 1;
                }
                nodes.push(chem_text(&run));
            }
            _ => {
                nodes.push(TexNode::Symbol(c.to_string()));
                i += 1;
            }
        }
    }
    if matches!(nodes.last(), Some(TexNode::Space(_))) {
        nodes.pop();
    }
    nodes
}

fn sum_op_for_name(name: &str) -> SumOp {
    match name {
        "sum" => SumOp::Sum,
        "int" => SumOp::Int,
        "prod" => SumOp::Prod,
        "lim" => SumOp::Lim,
        "coprod" => SumOp::Coprod,
        "bigcup" => SumOp::BigCup,
        "bigcap" => SumOp::BigCap,
        "bigvee" => SumOp::BigVee,
        "bigwedge" => SumOp::BigWedge,
        "bigoplus" => SumOp::BigOplus,
        "bigotimes" => SumOp::BigOtimes,
        "bigodot" => SumOp::BigOdot,
        "biguplus" => SumOp::BigUplus,
        "bigsqcup" => SumOp::BigSqCup,
        "oint" => SumOp::Oint,
        "iint" => SumOp::Iint,
        "iiint" => SumOp::Iiint,
        "oiint" => SumOp::Oiint,
        "limsup" => SumOp::LimSup,
        "liminf" => SumOp::LimInf,
        "injlim" => SumOp::InjLim,
        "projlim" => SumOp::ProjLim,
        "sup" => SumOp::Sup,
        "inf" => SumOp::Inf,
        "det" => SumOp::Det,
        "gcd" => SumOp::Gcd,
        _ => SumOp::Pr,
    }
}

/// Attach a script to `node`. A second script of the same kind
/// (`x^2^3`, which TeX rejects) nests instead of erroring, so the
/// formula still renders; the script-chain cap in
/// `parse_atom_with_scripts` bounds the resulting tree depth.
fn combine_script(node: TexNode, is_sup: bool, arg: TexNode) -> Result<TexNode, String> {
    match node {
        TexNode::SumLike { op, lower, upper } => {
            if is_sup && upper.is_none() {
                Ok(TexNode::SumLike { op, lower, upper: Some(Box::new(arg)) })
            } else if !is_sup && lower.is_none() {
                Ok(TexNode::SumLike { op, lower: Some(Box::new(arg)), upper })
            } else {
                // Both limits already taken: nest as an ordinary script.
                let base = TexNode::SumLike { op, lower, upper };
                if is_sup {
                    Ok(TexNode::Sup { base: Box::new(base), sup: Box::new(arg) })
                } else {
                    Ok(TexNode::Sub { base: Box::new(base), sub: Box::new(arg) })
                }
            }
        }
        TexNode::Sup { base, sup } => {
            if is_sup {
                let inner = TexNode::Sup { base, sup };
                Ok(TexNode::Sup { base: Box::new(inner), sup: Box::new(arg) })
            } else {
                Ok(TexNode::SupSub { base, sup, sub: Box::new(arg) })
            }
        }
        TexNode::Sub { base, sub } => {
            if is_sup {
                Ok(TexNode::SupSub { base, sup: Box::new(arg), sub })
            } else {
                let inner = TexNode::Sub { base, sub };
                Ok(TexNode::Sub { base: Box::new(inner), sub: Box::new(arg) })
            }
        }
        other => {
            if is_sup {
                Ok(TexNode::Sup { base: Box::new(other), sup: Box::new(arg) })
            } else {
                Ok(TexNode::Sub { base: Box::new(other), sub: Box::new(arg) })
            }
        }
    }
}

/// Append a combining mark to a node (`\not=`, `\'e`, `\c{c}`):
/// directly onto a single text/symbol node when possible, otherwise
/// as a following symbol (approximate overlay).
fn apply_combining(node: TexNode, combining: char) -> TexNode {
    match node {
        TexNode::Text(mut s) | TexNode::Symbol(mut s) => {
            s.push(combining);
            TexNode::Text(s)
        }
        TexNode::Group(mut nodes) if nodes.len() == 1 => {
            apply_combining(nodes.remove(0), combining)
        }
        other => TexNode::Group(vec![other, TexNode::Symbol(combining.to_string())]),
    }
}

/// Convert a TeX dimension string (`1em`, `-2.5pt`, `3mu`, `0.5cm`,
/// `1fil`, ...) to em units. Unparseable input degrades to 0, and
/// the result is clamped to ±100 em: a dimension is spacing inside
/// a formula, so anything larger is either a typo or an attack on
/// the layout engines — `\hspace{100000000em}` used to produce a
/// ~1e9 px box that hung PNG export (and an over-long digit string
/// parses to infinity). 100 em is already far wider than any page.
fn dimension_to_em(raw: &str) -> f32 {
    let raw = raw.trim();
    let split = raw
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(raw.len());
    let (num, unit) = raw.split_at(split);
    let value: f32 = num.trim().parse().unwrap_or(0.0);
    // Factors relative to 1em at a 10pt base size.
    let factor = match unit.trim() {
        "em" => 1.0,
        "ex" => 0.43,
        "pt" => 0.1,
        "pc" => 1.2,
        "in" => 7.227,
        "cm" => 2.845,
        "mm" => 0.2845,
        "bp" => 0.1003,
        "dd" => 0.107,
        "cc" => 1.284,
        "sp" => 0.1 / 65536.0,
        "mu" => 1.0 / 18.0,
        "px" => 0.075,
        "fil" | "fill" | "filll" => 1.0,
        _ => 0.0,
    };
    let em = value * factor;
    // Infinity (huge digit string) clamps to the bound; NaN only
    // arises as inf * 0 for an unknown unit and degrades to 0.
    if em.is_nan() {
        0.0
    } else {
        em.clamp(-100.0, 100.0)
    }
}

// ---------------------------------------------------------------------------
// Symbol tables
// ---------------------------------------------------------------------------

fn greek_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ϵ",
        "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "varpi" => "ϖ",
        "rho" => "ρ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "ϕ",
        "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Alpha" => "Α",
        "Beta" => "Β",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Epsilon" => "Ε",
        "Zeta" => "Ζ",
        "Eta" => "Η",
        "Theta" => "Θ",
        "Iota" => "Ι",
        "Kappa" => "Κ",
        "Lambda" => "Λ",
        "Mu" => "Μ",
        "Nu" => "Ν",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Rho" => "Ρ",
        "Sigma" => "Σ",
        "Tau" => "Τ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Chi" => "Χ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "omicron" => "ο",
        "Omicron" => "Ο",
        "varrho" => "ϱ",
        "varkappa" => "ϰ",
        "digamma" => "ϝ",
        "varGamma" => "Γ",
        "varDelta" => "Δ",
        "varTheta" => "Θ",
        "varLambda" => "Λ",
        "varXi" => "Ξ",
        "varPi" => "Π",
        "varSigma" => "Σ",
        "varUpsilon" => "Υ",
        "varPhi" => "Φ",
        "varPsi" => "Ψ",
        "varOmega" => "Ω",
        "imath" => "ı",
        "jmath" => "ȷ",
        _ => return None,
    })
}

fn named_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "times" => "×",
        "div" => "÷",
        "pm" => "±",
        "mp" => "∓",
        "cdot" => "⋅",
        "cdots" => "⋯",
        "ldots" => "…",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "leq" => "≤",
        "le" => "≤",
        "geq" => "≥",
        "ge" => "≥",
        "neq" => "≠",
        "ne" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "supset" => "⊃",
        "subseteq" => "⊆",
        "supseteq" => "⊇",
        "rightarrow" => "→",
        "leftarrow" => "←",
        "to" => "→",
        "gets" => "←",
        "Rightarrow" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔",
        "leftrightarrow" => "↔",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "hbar" => "ħ",
        "ell" => "ℓ",
        "emptyset" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "cup" => "∪",
        "cap" => "∩",
        "oplus" => "⊕",
        "otimes" => "⊗",
        "perp" => "⊥",
        "angle" => "∠",
        "prime" => "′",
        // Relations.
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "asymp" => "≍",
        "doteq" => "≐",
        "doteqdot" => "≑",
        "circeq" => "≗",
        "triangleq" => "≜",
        "approxeq" => "≊",
        "thicksim" => "∼",
        "thickapprox" => "≈",
        "backsim" => "∽",
        "backsimeq" => "⋍",
        "propto" => "∝",
        "varpropto" => "∝",
        "ll" => "≪",
        "gg" => "≫",
        "lll" => "⋘",
        "ggg" => "⋙",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "⪯",
        "succeq" => "⪰",
        "precneqq" => "⪵",
        "succneqq" => "⪶",
        "lesssim" => "≲",
        "gtrsim" => "≳",
        "lessgtr" => "≶",
        "gtrless" => "≷",
        "lesseqgtr" => "⋚",
        "gtreqless" => "⋛",
        "leqslant" => "≤",
        "geqslant" => "≥",
        "eqslantless" => "⪕",
        "eqslantgtr" => "⪖",
        "bumpeq" => "≏",
        "Bumpeq" => "≎",
        "risingdotseq" => "≓",
        "fallingdotseq" => "≒",
        "models" => "⊨",
        "vdash" => "⊢",
        "dashv" => "⊣",
        "Vdash" => "⊩",
        "vDash" => "⊨",
        "nvdash" => "⊬",
        "nvDash" => "⊭",
        "parallel" => "∥",
        "nparallel" => "∦",
        "mid" => "∣",
        "nmid" => "∤",
        "shortmid" => "∣",
        "shortparallel" => "∥",
        "smile" => "⌣",
        "frown" => "⌢",
        "smallsmile" => "⌣",
        "smallfrown" => "⌢",
        "bowtie" => "⋈",
        "Join" => "⋈",
        "ltimes" => "⋉",
        "rtimes" => "⋊",
        "therefore" => "∴",
        "because" => "∵",
        // Sets.
        "ni" => "∋",
        "owns" => "∋",
        "subsetneq" => "⊊",
        "supsetneq" => "⊋",
        "subseteqq" => "⫅",
        "supseteqq" => "⫆",
        "nsubset" => "⊄",
        "nsupset" => "⊅",
        "nsubseteq" => "⊈",
        "nsupseteq" => "⊉",
        "sqsubset" => "⊏",
        "sqsupset" => "⊐",
        "sqsubseteq" => "⊑",
        "sqsupseteq" => "⊒",
        "setminus" => "∖",
        "smallsetminus" => "∖",
        "complement" => "∁",
        "varnothing" => "∅",
        // Logic.
        "nexists" => "∄",
        "neg" => "¬",
        "lnot" => "¬",
        "land" => "∧",
        "lor" => "∨",
        "wedge" => "∧",
        "vee" => "∨",
        "top" => "⊤",
        "bot" => "⊥",
        // Arrows.
        "mapsto" => "↦",
        "longmapsto" => "⟼",
        "implies" => "⟹",
        "impliedby" => "⟸",
        "iff" => "⟺",
        "hookrightarrow" => "↪",
        "hookleftarrow" => "↩",
        "twoheadrightarrow" => "↠",
        "twoheadleftarrow" => "↞",
        "rightarrowtail" => "↣",
        "leftarrowtail" => "↢",
        "leftrightharpoons" => "⇋",
        "rightleftharpoons" => "⇌",
        "rightharpoonup" => "⇀",
        "rightharpoondown" => "⇁",
        "leftharpoonup" => "↼",
        "leftharpoondown" => "↽",
        "updownarrow" => "↕",
        "Updownarrow" => "⇕",
        "Uparrow" => "⇑",
        "Downarrow" => "⇓",
        "nearrow" => "↗",
        "searrow" => "↘",
        "swarrow" => "↙",
        "nwarrow" => "↖",
        "longrightarrow" => "⟶",
        "longleftarrow" => "⟵",
        "Longrightarrow" => "⟹",
        "Longleftarrow" => "⟸",
        "Longleftrightarrow" => "⟺",
        "longleftrightarrow" => "⟷",
        "leadsto" => "⇝",
        "rightsquigarrow" => "⇝",
        "leftrightsquigarrow" => "↭",
        "looparrowright" => "↬",
        "looparrowleft" => "↫",
        "circlearrowright" => "↻",
        "circlearrowleft" => "↺",
        "curvearrowright" => "↷",
        "curvearrowleft" => "↶",
        "Rrightarrow" => "⇛",
        "Lleftarrow" => "⇚",
        "dashrightarrow" => "⇢",
        "dashleftarrow" => "⇠",
        "nrightarrow" => "↛",
        "nleftarrow" => "↚",
        "nRightarrow" => "⇏",
        "nLeftarrow" => "⇍",
        "nleftrightarrow" => "↮",
        "nLeftrightarrow" => "⇎",
        "multimap" => "⊸",
        "rightleftarrows" => "⇄",
        "leftrightarrows" => "⇆",
        "upuparrows" => "⇈",
        "downdownarrows" => "⇊",
        "rightrightarrows" => "⇉",
        "leftleftarrows" => "⇇",
        "Lsh" => "↰",
        "Rsh" => "↱",
        // Binary operators.
        "ast" => "∗",
        "star" => "⋆",
        "bigstar" => "★",
        "circ" => "∘",
        "bullet" => "•",
        "amalg" => "⨿",
        "wr" => "≀",
        "odot" => "⊙",
        "ominus" => "⊖",
        "oslash" => "⊘",
        "boxplus" => "⊞",
        "boxtimes" => "⊠",
        "boxminus" => "⊟",
        "boxdot" => "⊡",
        "uplus" => "⊎",
        "sqcup" => "⊔",
        "sqcap" => "⊓",
        "barwedge" => "⊼",
        "veebar" => "⊻",
        "curlywedge" => "⋏",
        "curlyvee" => "⋎",
        "divideontimes" => "⋇",
        "intercal" => "⊺",
        "dagger" => "†",
        "ddagger" => "‡",
        "triangle" => "△",
        "bigtriangleup" => "△",
        "bigtriangledown" => "▽",
        "triangleleft" => "◁",
        "triangleright" => "▷",
        "vartriangleleft" => "⊲",
        "vartriangleright" => "⊳",
        "square" => "□",
        "blacksquare" => "■",
        "diamond" => "⋄",
        "lozenge" => "◊",
        "blacklozenge" => "◆",
        "blacktriangle" => "▲",
        "blacktriangledown" => "▼",
        // Miscellaneous symbols.
        "aleph" => "ℵ",
        "beth" => "ℶ",
        "gimel" => "ℷ",
        "daleth" => "ℸ",
        "wp" => "℘",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "hslash" => "ℏ",
        "Finv" => "Ⅎ",
        "Game" => "⅁",
        "eth" => "ð",
        "mho" => "℧",
        "measuredangle" => "∡",
        "sphericalangle" => "∢",
        "varangle" => "∢",
        "surd" => "√",
        "checkmark" => "✓",
        "maltese" => "✠",
        "clubsuit" => "♣",
        "diamondsuit" => "♦",
        "heartsuit" => "♥",
        "spadesuit" => "♠",
        "flat" => "♭",
        "natural" => "♮",
        "sharp" => "♯",
        "degree" => "°",
        "celsius" => "℃",
        "AA" => "Å",
        "aa" => "å",
        "ae" => "æ",
        "AE" => "Æ",
        "oe" => "œ",
        "OE" => "Œ",
        "o" => "ø",
        "O" => "Ø",
        "l" => "ł",
        "L" => "Ł",
        "ss" => "ß",
        "i" => "ı",
        "j" => "ȷ",
        "S" => "§",
        "P" => "¶",
        "copyright" => "©",
        "pounds" => "£",
        "euro" => "€",
        "yen" => "¥",
        "cent" => "¢",
        "backslash" => "\\",
        // Delimiters usable standalone.
        "lbrack" => "[",
        "rbrack" => "]",
        "lvert" => "|",
        "rvert" => "|",
        "lVert" => "‖",
        "rVert" => "‖",
        "ulcorner" => "⌜",
        "urcorner" => "⌝",
        "llcorner" => "⌞",
        "lrcorner" => "⌟",
        "lgroup" => "⟮",
        "rgroup" => "⟯",
        "llbracket" => "⟦",
        "rrbracket" => "⟧",
        _ => return None,
    })
}

/// Multi-letter operator names rendered upright (`\sin`, `\log`, ...).
fn operator_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "cot" => "cot",
        "sec" => "sec",
        "csc" => "csc",
        "arcsin" => "arcsin",
        "arccos" => "arccos",
        "arctan" => "arctan",
        "sinh" => "sinh",
        "cosh" => "cosh",
        "tanh" => "tanh",
        "log" => "log",
        "ln" => "ln",
        "exp" => "exp",
        "min" => "min",
        "max" => "max",
        "deg" => "deg",
        "lim" => "lim",
        "coth" => "coth",
        "sech" => "sech",
        "csch" => "csch",
        "arcsec" => "arcsec",
        "arccsc" => "arccsc",
        "arccot" => "arccot",
        "ker" => "ker",
        "dim" => "dim",
        "arg" => "arg",
        "hom" => "hom",
        "lcm" => "lcm",
        "sgn" => "sgn",
        "tr" => "tr",
        "rank" => "rank",
        "diag" => "diag",
        "adj" => "adj",
        "coker" => "coker",
        "Aut" => "Aut",
        "Gal" => "Gal",
        "Hom" => "Hom",
        "Ext" => "Ext",
        "Tor" => "Tor",
        "Spec" => "Spec",
        "argmax" => "argmax",
        "argmin" => "argmin",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// MathML rendering
// ---------------------------------------------------------------------------

/// Normalise an xcolor model spec to `#rrggbb`:
/// `rgb` = three floats 0..1, `RGB` = three ints 0..255,
/// `gray` = one float 0..1, `cmyk` = four floats 0..1,
/// `HTML` = six hex digits. Out-of-range values are clamped.
fn color_model_to_hex(model: &str, spec: &str) -> Result<String, String> {
    if model == "HTML" {
        let h = spec.trim();
        if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(format!("#{}", h.to_ascii_lowercase()));
        }
        return Err(format!("invalid \\color{{HTML}} spec: {spec}"));
    }
    let nums: Vec<f32> = spec
        .split(',')
        .map(|p| p.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("invalid \\color{{{model}}} spec: {spec}"))?;
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = match (model, nums.as_slice()) {
        ("rgb", [r, g, b]) => (byte(*r), byte(*g), byte(*b)),
        ("RGB", [r, g, b]) => (
            r.clamp(0.0, 255.0).round() as u8,
            g.clamp(0.0, 255.0).round() as u8,
            b.clamp(0.0, 255.0).round() as u8,
        ),
        ("gray", [v]) => {
            let v = byte(*v);
            (v, v, v)
        }
        ("cmyk", [c, m, y, k]) => (
            byte((1.0 - c.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0))),
            byte((1.0 - m.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0))),
            byte((1.0 - y.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0))),
        ),
        _ => return Err(format!("invalid \\color{{{model}}} spec: {spec}")),
    };
    Ok(format!("#{r:02x}{g:02x}{b:02x}"))
}

fn fmt_em(width: f32) -> String {
    let s = format!("{:.4}", width);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0em".to_string()
    } else {
        format!("{}em", s)
    }
}

fn nodes_to_mathml(nodes: &[TexNode]) -> String {
    let mut out = String::new();
    for n in nodes {
        out.push_str(&node_to_mathml(n));
    }
    out
}

/// Relative luminance (0..=1) of a colour spec (name or `#hex`),
/// for picking a contrasting text colour on a `\colorbox`
/// background. `None` for unknown names.
fn color_luminance(spec: &str) -> Option<f32> {
    let s = spec.trim().to_ascii_lowercase();
    let (r, g, b) = if let Some(hex) = s.strip_prefix('#') {
        let parse = |h: &str| u8::from_str_radix(h, 16).ok();
        if hex.len() == 6 {
            (parse(&hex[0..2])?, parse(&hex[2..4])?, parse(&hex[4..6])?)
        } else if hex.len() == 3 {
            let ch: Vec<char> = hex.chars().collect();
            (
                parse(&format!("{}{}", ch[0], ch[0]))?,
                parse(&format!("{}{}", ch[1], ch[1]))?,
                parse(&format!("{}{}", ch[2], ch[2]))?,
            )
        } else {
            return None;
        }
    } else {
        match s.as_str() {
            "black" => (0, 0, 0),
            "white" => (255, 255, 255),
            "red" => (255, 0, 0),
            "green" => (0, 128, 0),
            "blue" => (0, 0, 255),
            "yellow" => (255, 255, 0),
            "orange" => (255, 165, 0),
            "purple" | "violet" => (128, 0, 128),
            "magenta" => (255, 0, 255),
            "cyan" => (0, 255, 255),
            "gray" | "grey" => (128, 128, 128),
            "brown" => (165, 42, 42),
            "pink" => (255, 192, 203),
            "teal" => (0, 128, 128),
            "lime" => (0, 255, 0),
            "olive" => (128, 128, 0),
            "maroon" => (128, 0, 0),
            "navy" => (0, 0, 128),
            "silver" => (192, 192, 192),
            "gold" => (255, 215, 0),
            _ => return None,
        }
    };
    Some((0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0)
}

fn node_to_mathml(node: &TexNode) -> String {
    match node {
        TexNode::Text(s) => {
            let e = escape_xml(s);
            if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
                format!("<mn>{}</mn>", e)
            } else if s.contains(' ') {
                format!("<mtext>{}</mtext>", e)
            } else if !s.is_empty() && s.chars().all(|c| c.is_alphabetic()) {
                format!("<mi>{}</mi>", e)
            } else {
                format!("<mo>{}</mo>", e)
            }
        }
        TexNode::Symbol(s) => {
            let e = escape_xml(s);
            if !s.is_empty() && s.chars().all(|c| c.is_alphabetic()) {
                format!("<mi>{}</mi>", e)
            } else {
                format!("<mo>{}</mo>", e)
            }
        }
        TexNode::Group(nodes) => {
            if nodes.len() == 1 {
                node_to_mathml(&nodes[0])
            } else {
                format!("<mrow>{}</mrow>", nodes_to_mathml(nodes))
            }
        }
        TexNode::Sup { base, sup } => format!(
            "<msup>{}{}</msup>",
            node_to_mathml(base),
            node_to_mathml(sup)
        ),
        TexNode::Sub { base, sub } => format!(
            "<msub>{}{}</msub>",
            node_to_mathml(base),
            node_to_mathml(sub)
        ),
        TexNode::SupSub { base, sup, sub } => format!(
            "<msubsup>{}{}{}</msubsup>",
            node_to_mathml(base),
            node_to_mathml(sub),
            node_to_mathml(sup)
        ),
        TexNode::Frac { num, den, display } => {
            if *display {
                format!(
                    "<mfrac displaystyle=\"true\">{} {}</mfrac>",
                    node_to_mathml(num),
                    node_to_mathml(den)
                )
            } else {
                format!("<mfrac>{}{}</mfrac>", node_to_mathml(num), node_to_mathml(den))
            }
        }
        TexNode::Sqrt { radicand, index } => match index {
            Some(idx) => format!(
                "<mroot>{}{}</mroot>",
                node_to_mathml(radicand),
                node_to_mathml(idx)
            ),
            None => format!("<msqrt>{}</msqrt>", node_to_mathml(radicand)),
        },
        TexNode::SumLike { op, lower, upper } => {
            let op_ml = if op.is_word() {
                format!("<mi>{}</mi>", escape_xml(op.glyph()))
            } else {
                format!("<mo>{}</mo>", escape_xml(op.glyph()))
            };
            let op_is_int = op.is_integral();
            match (lower, upper) {
                (None, None) => op_ml,
                (Some(l), None) => {
                    if op_is_int {
                        format!("<msub>{}{}</msub>", op_ml, node_to_mathml(l))
                    } else {
                        format!("<munder>{}{}</munder>", op_ml, node_to_mathml(l))
                    }
                }
                (None, Some(u)) => {
                    if op_is_int {
                        format!("<msup>{}{}</msup>", op_ml, node_to_mathml(u))
                    } else {
                        format!("<mover>{}{}</mover>", op_ml, node_to_mathml(u))
                    }
                }
                (Some(l), Some(u)) => {
                    if op_is_int {
                        format!(
                            "<msubsup>{}{}{}</msubsup>",
                            op_ml,
                            node_to_mathml(l),
                            node_to_mathml(u)
                        )
                    } else {
                        format!(
                            "<munderover>{}{}{}</munderover>",
                            op_ml,
                            node_to_mathml(l),
                            node_to_mathml(u)
                        )
                    }
                }
            }
        }
        TexNode::Matrix { rows, kind } => {
            let mut table = String::from("<mtable>");
            for row in rows {
                table.push_str("<mtr>");
                for cell in row {
                    table.push_str("<mtd>");
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            match kind {
                MatrixKind::Plain => table,
                MatrixKind::Paren => {
                    format!("<mrow><mo>(</mo>{}<mo>)</mo></mrow>", table)
                }
                MatrixKind::Bracket => {
                    format!("<mrow><mo>[</mo>{}<mo>]</mo></mrow>", table)
                }
                MatrixKind::VBar => {
                    format!("<mrow><mo>|</mo>{}<mo>|</mo></mrow>", table)
                }
            }
        }
        TexNode::Align { rows, numbered, start } => {
            let labels = align_row_labels(rows, *numbered, *start);
            let clean = strip_row_tags(rows);
            let ncols = clean.iter().map(|r| r.len()).max().unwrap_or(0);
            let has_labels = labels.iter().any(|l| l.is_some());
            let mut colalign: Vec<&str> = Vec::new();
            for i in 0..ncols {
                colalign.push(if i % 2 == 0 { "right" } else { "left" });
            }
            if has_labels {
                colalign.push("right");
            }
            let mut table = format!(
                "<mtable columnalign=\"{}\">",
                colalign.join(" ")
            );
            for (row, label) in clean.iter().zip(labels.iter()) {
                table.push_str("<mtr>");
                for cell in row {
                    table.push_str("<mtd>");
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                if has_labels {
                    match label {
                        Some(label) => table.push_str(&format!(
                            "<mtd><mtext>{}</mtext></mtd>",
                            escape_xml(label)
                        )),
                        None => table.push_str("<mtd></mtd>"),
                    }
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            table
        }
        TexNode::Array { rows, aligns, rules, widths } => {
            let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
            let mut colalign: Vec<&str> = Vec::new();
            for i in 0..ncols {
                colalign.push(match aligns.get(i) {
                    Some('l') => "left",
                    Some('r') => "right",
                    _ => "center",
                });
            }
            // Vertical rules: single `|` uses MathML `columnlines` /
            // `frame`. A double rule `||` has no MathML value, so it
            // is drawn with a CSS `border-*:3px double` on the cell
            // (or table) edge — browsers render that as a true
            // double line in MathML.
            let rule = |i: usize| rules.get(i).copied().unwrap_or(0);
            let mut attrs = format!("columnalign=\"{}\"", colalign.join(" "));
            if widths.iter().any(|w| w.is_some()) {
                let columnwidth: Vec<String> = (0..ncols)
                    .map(|i| match widths.get(i).copied().flatten() {
                        Some(w) => fmt_em(w),
                        None => "auto".to_string(),
                    })
                    .collect();
                attrs.push_str(&format!(
                    " columnwidth=\"{}\"",
                    columnwidth.join(" ")
                ));
            }
            if ncols > 1 {
                let lines: Vec<&str> = (1..ncols)
                    .map(|i| if rule(i) == 1 { "solid" } else { "none" })
                    .collect();
                if lines.iter().any(|l| *l == "solid") {
                    attrs.push_str(&format!(" columnlines=\"{}\"", lines.join(" ")));
                }
            }
            if rule(0) == 1 || rule(ncols) == 1 {
                attrs.push_str(" frame=\"solid\"");
            }
            let mut table_style = String::new();
            if rule(0) >= 2 {
                table_style.push_str("border-left:3px double currentColor;");
            }
            if rule(ncols) >= 2 {
                table_style.push_str("border-right:3px double currentColor;");
            }
            if !table_style.is_empty() {
                attrs.push_str(&format!(" style=\"{}\"", table_style));
            }
            let mut table = format!("<mtable {}>", attrs);
            for row in rows {
                table.push_str("<mtr>");
                for (ci, cell) in row.iter().enumerate() {
                    if rule(ci) >= 2 && ci > 0 {
                        table.push_str(
                            "<mtd style=\"border-left:3px double currentColor\">",
                        );
                    } else {
                        table.push_str("<mtd>");
                    }
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            table
        }
        TexNode::Cases { rows } => {
            let mut table = String::from("<mtable>");
            for row in rows {
                table.push_str("<mtr>");
                for cell in row {
                    table.push_str("<mtd>");
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            format!(
                "<mrow><mo stretchy=\"true\" fence=\"true\">{{</mo>{}</mrow>",
                table
            )
        }
        TexNode::Gathered { rows } => {
            // Every row centred; a row `\tag` (incl. the automatic
            // equation/gather number) goes in a right-hand column.
            let labels: Vec<Option<String>> =
                rows.iter().map(|r| row_tag_info(r).0).collect();
            let clean = strip_row_tags(rows);
            let has_labels = labels.iter().any(|l| l.is_some());
            let ncols = clean.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
            let mut colalign = vec!["center"; ncols];
            if has_labels {
                colalign.push("right");
            }
            let mut table = format!(
                "<mtable columnalign=\"{}\">",
                colalign.join(" ")
            );
            for (row, label) in clean.iter().zip(labels.iter()) {
                table.push_str("<mtr>");
                for cell in row {
                    table.push_str("<mtd>");
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                if has_labels {
                    match label {
                        Some(label) => table.push_str(&format!(
                            "<mtd><mtext>{}</mtext></mtd>",
                            escape_xml(label)
                        )),
                        None => table.push_str("<mtd></mtd>"),
                    }
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            table
        }
        TexNode::Multline { rows } => {
            // First row left, last row right, middle rows centred;
            // the equation tag sits in a right-hand column.
            let labels: Vec<Option<String>> =
                rows.iter().map(|r| row_tag_info(r).0).collect();
            let clean = strip_row_tags(rows);
            let has_labels = labels.iter().any(|l| l.is_some());
            let n = clean.len();
            let mut table = String::from("<mtable columnalign=\"center\">");
            for (ri, (row, label)) in clean.iter().zip(labels.iter()).enumerate() {
                let align = if n <= 1 {
                    "center"
                } else if ri == 0 {
                    "left"
                } else if ri + 1 == n {
                    "right"
                } else {
                    "center"
                };
                table.push_str("<mtr>");
                for cell in row {
                    table.push_str(&format!("<mtd columnalign=\"{}\">", align));
                    table.push_str(&node_to_mathml(cell));
                    table.push_str("</mtd>");
                }
                if has_labels {
                    match label {
                        Some(label) => table.push_str(&format!(
                            "<mtd columnalign=\"right\"><mtext>{}</mtext></mtd>",
                            escape_xml(label)
                        )),
                        None => table.push_str("<mtd></mtd>"),
                    }
                }
                table.push_str("</mtr>");
            }
            table.push_str("</mtable>");
            table
        }
        TexNode::OperatorName(name) => {
            format!("<mi mathvariant=\"normal\">{}</mi>", escape_xml(name))
        }
        TexNode::DisplayStyle { inner, display } => {
            format!(
                "<mstyle displaystyle=\"{}\">{}</mstyle>",
                display,
                node_to_mathml(inner)
            )
        }
        TexNode::Color { color, inner } => {
            format!(
                "<mstyle mathcolor=\"{}\">{}</mstyle>",
                escape_xml(color),
                node_to_mathml(inner)
            )
        }
        TexNode::Label(_) => String::new(),
        TexNode::Boxed { inner } => {
            format!("<menclose notation=\"box\">{}</menclose>", node_to_mathml(inner))
        }
        TexNode::ColorBox { bg, frame, inner } => {
            // Background fill with a contrasting text colour
            // (yellow -> black text, dark blue -> white text).
            let fg = if color_luminance(bg).map(|l| l > 0.45).unwrap_or(true) {
                "black"
            } else {
                "white"
            };
            let border = match frame {
                Some(frame) => format!(
                    " style=\"border:1px solid {};padding:0.1em 0.25em\"",
                    escape_xml(frame)
                ),
                None => " style=\"padding:0.1em 0.25em\"".to_string(),
            };
            format!(
                "<mstyle mathbackground=\"{}\" mathcolor=\"{}\"{}>{}</mstyle>",
                escape_xml(bg),
                fg,
                border,
                node_to_mathml(inner)
            )
        }
        TexNode::Binom { left, right } => format!(
            "<mrow><mo>(</mo><mfrac linethickness=\"0\">{}{}</mfrac><mo>)</mo></mrow>",
            node_to_mathml(left),
            node_to_mathml(right)
        ),
        TexNode::Delimited { left, inner, right } => {
            let mut out = String::from("<mrow>");
            if let Some(l) = left {
                out.push_str(&format!(
                    "<mo stretchy=\"true\" fence=\"true\">{}</mo>",
                    escape_xml(&l.to_string())
                ));
            }
            out.push_str(&node_to_mathml(inner));
            if let Some(r) = right {
                out.push_str(&format!(
                    "<mo stretchy=\"true\" fence=\"true\">{}</mo>",
                    escape_xml(&r.to_string())
                ));
            }
            out.push_str("</mrow>");
            out
        }
        TexNode::Space(w) => {
            if *w <= 0.0 {
                "<mspace width=\"0em\"/>".to_string()
            } else {
                format!("<mspace width=\"{}\"/>", fmt_em(*w))
            }
        }
        TexNode::Accent { accent, base } => {
            // Braces / brackets / arrows stretch and take the label
            // as a real over/under script, not a shrunk accent.
            let accent_attr = if accent.is_line() || accent.is_under()
                || matches!(
                    accent,
                    AccentKind::Overleftarrow
                        | AccentKind::Overrightarrow
                        | AccentKind::Overleftrightarrow
                ) {
                "false"
            } else {
                "true"
            };
            if accent.is_under() {
                format!(
                    "<munder accentunder=\"{}\"><mrow>{}</mrow><mo>{}</mo></munder>",
                    accent_attr,
                    node_to_mathml(base),
                    accent.mark()
                )
            } else {
                format!(
                    "<mover accent=\"{}\"><mrow>{}</mrow><mo>{}</mo></mover>",
                    accent_attr,
                    node_to_mathml(base),
                    accent.mark()
                )
            }
        }
        TexNode::Stack { top, base, bottom } => match (top, bottom) {
            (Some(t), Some(b)) => format!(
                "<munderover>{}{}{}</munderover>",
                node_to_mathml(base),
                node_to_mathml(b),
                node_to_mathml(t)
            ),
            (Some(t), None) => format!(
                "<mover>{}{}</mover>",
                node_to_mathml(base),
                node_to_mathml(t)
            ),
            (None, Some(b)) => format!(
                "<munder>{}{}</munder>",
                node_to_mathml(base),
                node_to_mathml(b)
            ),
            (None, None) => node_to_mathml(base),
        },
        TexNode::Sized { inner, scale } => {
            format!(
                "<mstyle mathsize=\"{:.0}%\">{}</mstyle>",
                scale * 100.0,
                node_to_mathml(inner)
            )
        }
        TexNode::Cancel { inner, kind } => {
            let notation = match kind {
                CancelKind::Up => "updiagonalstrike",
                CancelKind::Down => "downdiagonalstrike",
                CancelKind::Cross => "updiagonalstrike downdiagonalstrike",
                CancelKind::Strike => "horizontalstrike",
            };
            format!(
                "<menclose notation=\"{}\">{}</menclose>",
                notation,
                node_to_mathml(inner)
            )
        }
        TexNode::Tag(tag) => {
            format!(
                "<mrow><mspace width=\"2em\"/><mtext>{}</mtext></mrow>",
                escape_xml(tag)
            )
        }
        TexNode::NoTag => String::new(),
        TexNode::Style { style, inner } => {
            if *style == TextStyle::Text {
                format!("<mtext>{}</mtext>", escape_xml(&node_to_plain(inner)))
            } else {
                let variant = match style {
                    TextStyle::Normal | TextStyle::Rm | TextStyle::Sc => "normal",
                    TextStyle::Bf => "bold",
                    TextStyle::It => "italic",
                    TextStyle::Bb => "double-struck",
                    TextStyle::Cal | TextStyle::Scr => "script",
                    TextStyle::Frak => "fraktur",
                    TextStyle::Sf => "sans-serif",
                    TextStyle::Tt => "monospace",
                    TextStyle::BfIt => "bold-italic",
                    TextStyle::BfSf => "bold-sans-serif",
                    TextStyle::Text => unreachable!(),
                };
                format!(
                    "<mstyle mathvariant=\"{}\">{}</mstyle>",
                    variant,
                    node_to_mathml(inner)
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Plain-text rendering
// ---------------------------------------------------------------------------

fn sup_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '-' => '⁻',
        '+' => '⁺',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'n' => 'ⁿ',
        'i' => 'ⁱ',
        'a' => 'ᵃ',
        'b' => 'ᵇ',
        'd' => 'ᵈ',
        'e' => 'ᵉ',
        'g' => 'ᵍ',
        'h' => 'ʰ',
        'k' => 'ᵏ',
        'l' => 'ˡ',
        'm' => 'ᵐ',
        'o' => 'ᵒ',
        'p' => 'ᵖ',
        'r' => 'ʳ',
        's' => 'ˢ',
        't' => 'ᵗ',
        'u' => 'ᵘ',
        'v' => 'ᵛ',
        'x' => 'ˣ',
        '′' => '′',
        _ => return None,
    })
}

fn sub_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '-' => '₋',
        '+' => '₊',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'o' => 'ₒ',
        'x' => 'ₓ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'l' => 'ₗ',
        'm' => 'ₘ',
        'n' => 'ₙ',
        'p' => 'ₚ',
        'r' => 'ᵣ',
        's' => 'ₛ',
        't' => 'ₜ',
        'u' => 'ᵤ',
        'v' => 'ᵥ',
        'h' => 'ₕ',
        'β' => 'ᵦ',
        'γ' => 'ᵧ',
        'ρ' => 'ᵨ',
        'φ' => 'ᵩ',
        'χ' => 'ᵪ',
        _ => return None,
    })
}

fn to_superscript(s: &str) -> Option<String> {
    let mut out = String::new();
    for c in s.chars() {
        out.push(sup_char(c)?);
    }
    Some(out)
}

fn to_subscript(s: &str) -> Option<String> {
    let mut out = String::new();
    for c in s.chars() {
        out.push(sub_char(c)?);
    }
    Some(out)
}

fn nodes_to_plain(nodes: &[TexNode]) -> String {
    let mut out = String::new();
    for n in nodes {
        out.push_str(&node_to_plain(n));
    }
    out
}

fn node_to_plain(node: &TexNode) -> String {
    match node {
        TexNode::Text(s) | TexNode::Symbol(s) => s.clone(),
        TexNode::Group(nodes) => nodes_to_plain(nodes),
        TexNode::Sup { base, sup } => {
            let b = node_to_plain(base);
            let s = node_to_plain(sup);
            match to_superscript(&s) {
                Some(u) => format!("{}{}", b, u),
                None => format!("{}^{{{}}}", b, s),
            }
        }
        TexNode::Sub { base, sub } => {
            let b = node_to_plain(base);
            let s = node_to_plain(sub);
            match to_subscript(&s) {
                Some(u) => format!("{}{}", b, u),
                None => format!("{}_{{{}}}", b, s),
            }
        }
        TexNode::SupSub { base, sup, sub } => {
            let b = node_to_plain(base);
            let s = node_to_plain(sup);
            let t = node_to_plain(sub);
            match (to_superscript(&s), to_subscript(&t)) {
                (Some(u), Some(v)) => format!("{}{}{}", b, u, v),
                _ => format!("{}_{{{}}}^{{{}}}", b, t, s),
            }
        }
        TexNode::Frac { num, den, .. } => {
            format!("({})/({})", node_to_plain(num), node_to_plain(den))
        }
        TexNode::Sqrt { radicand, index } => match index {
            Some(idx) => format!("√[{}]({})", node_to_plain(idx), node_to_plain(radicand)),
            None => format!("√({})", node_to_plain(radicand)),
        },
        TexNode::SumLike { op, lower, upper } => {
            let op_s = op.glyph();
            let mut out = op_s.to_string();
            if let Some(l) = lower {
                out.push_str(&format!("_{{{}}}", node_to_plain(l)));
            }
            if let Some(u) = upper {
                out.push_str(&format!("^{{{}}}", node_to_plain(u)));
            }
            out
        }
        TexNode::Matrix { rows, kind } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(node_to_plain)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            let inner = row_strs.join("; ");
            match kind {
                MatrixKind::Plain | MatrixKind::Bracket => format!("[{}]", inner),
                MatrixKind::Paren => format!("({})", inner),
                MatrixKind::VBar => format!("|{}|", inner),
            }
        }
        TexNode::Align { rows, numbered, start } => {
            let labels = align_row_labels(rows, *numbered, *start);
            let clean = strip_row_tags(rows);
            clean
                .iter()
                .zip(labels.iter())
                .map(|(row, label)| {
                    let mut text = row
                        .iter()
                        .map(node_to_plain)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if let Some(label) = label {
                        while text.ends_with(' ') {
                            text.pop();
                        }
                        text.push(' ');
                        text.push_str(label);
                    }
                    text
                })
                .collect::<Vec<_>>()
                .join("; ")
        }
        TexNode::Array { rows, .. } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(node_to_plain)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            format!("[{}]", row_strs.join("; "))
        }
        TexNode::Cases { rows } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(node_to_plain)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            format!("{{{}}}", row_strs.join("; "))
        }
        // Plain text has no alignment: rows joined like `align`,
        // with any row tag appended.
        TexNode::Gathered { rows } | TexNode::Multline { rows } => {
            let labels: Vec<Option<String>> =
                rows.iter().map(|r| row_tag_info(r).0).collect();
            let clean = strip_row_tags(rows);
            clean
                .iter()
                .zip(labels.iter())
                .map(|(row, label)| {
                    let mut text = row
                        .iter()
                        .map(node_to_plain)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if let Some(label) = label {
                        while text.ends_with(' ') {
                            text.pop();
                        }
                        text.push(' ');
                        text.push_str(label);
                    }
                    text
                })
                .collect::<Vec<_>>()
                .join("; ")
        }
        TexNode::OperatorName(name) => name.clone(),
        TexNode::DisplayStyle { inner, .. } => node_to_plain(inner),
        TexNode::Color { inner, .. } => node_to_plain(inner),
        TexNode::Label(_) => String::new(),
        TexNode::Boxed { inner } => format!("[{}]", node_to_plain(inner)),
        TexNode::ColorBox { inner, .. } => format!("[{}]", node_to_plain(inner)),
        TexNode::Binom { left, right } => {
            format!("({} choose {})", node_to_plain(left), node_to_plain(right))
        }
        TexNode::Delimited { left, inner, right } => {
            let mut out = String::new();
            if let Some(l) = left {
                out.push(*l);
            }
            out.push_str(&node_to_plain(inner));
            if let Some(r) = right {
                out.push(*r);
            }
            out
        }
        TexNode::Space(w) => {
            if *w >= 2.0 {
                "  ".to_string()
            } else if *w > 0.0 {
                " ".to_string()
            } else {
                String::new()
            }
        }
        TexNode::Accent { accent, base } => {
            let b = node_to_plain(base);
            if b.chars().count() == 1 {
                if let Some(combining) = accent.combining() {
                    return format!("{}{}", b, combining);
                }
            }
            format!("{}({})", accent.name(), b)
        }
        TexNode::Stack { top, base, bottom } => {
            let mut out = node_to_plain(base);
            if let Some(b) = bottom {
                out.push_str(&format!("_{{{}}}", node_to_plain(b)));
            }
            if let Some(t) = top {
                out.push_str(&format!("^{{{}}}", node_to_plain(t)));
            }
            out
        }
        TexNode::Style { inner, .. } => node_to_plain(inner),
        TexNode::Sized { inner, .. } => node_to_plain(inner),
        TexNode::Cancel { inner, kind } => {
            let combining = match kind {
                CancelKind::Strike => '\u{0336}',
                _ => '\u{0338}',
            };
            node_to_plain(inner)
                .chars()
                .flat_map(|c| [c, combining])
                .collect()
        }
        TexNode::Tag(tag) => format!(" {}", tag),
        TexNode::NoTag => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(src: &str) -> String {
        tex_to_plain(&parse_tex(src).expect(src))
    }

    fn mathml(src: &str) -> String {
        tex_to_mathml(&parse_tex(src).expect(src))
    }

    #[test]
    fn strip_comments_verb_boundary_and_url_percent() {
        // \verbatim / \verbxxx are not \verb: % still comments.
        assert_eq!(
            strip_tex_comments(r"a \verbatim{x} % comment" ),
            r"a \verbatim{x} "
        );
        assert_eq!(
            strip_tex_comments(r"a \verbxxx|y| % comment"),
            r"a \verbxxx|y| "
        );
        // Real \verb keeps its content.
        assert_eq!(
            strip_tex_comments(r"a \verb|50%| b % comment"),
            r"a \verb|50%| b "
        );
        // % inside \url{...} is percent-encoding, not a comment.
        assert_eq!(
            strip_tex_comments(r"\url{http://x%20y} + 1 % comment"),
            r"\url{http://x%20y} + 1 "
        );
        assert_eq!(
            strip_tex_comments(r"\href{http://x%20y}{link} % comment"),
            r"\href{http://x%20y}{link} "
        );
    }

    #[test]
    fn plain_letters_digits_punctuation() {
        assert_eq!(plain("x + y = 1"), "x+y=1");
        assert_eq!(plain("a,b;c:d!"), "a,b;c:d!");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn fractions() {
        let doc = parse_tex(r"\frac{a}{b}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Frac { display: false, .. }));
        assert_eq!(plain(r"\frac{a}{b}"), "(a)/(b)");
        assert_eq!(plain(r"\frac12"), "(1)/(2)");
        assert!(mathml(r"\frac{a}{b}").contains("<mfrac>"));
        assert!(mathml(r"\frac{a}{b}").contains("<mi>a</mi>"));
        let d = mathml(r"\dfrac{a}{b}");
        assert!(d.contains("displaystyle=\"true\""));
        assert_eq!(plain(r"\tfrac{1}{2}"), "(1)/(2)");
        assert_eq!(plain(r"\frac{x^2}{y+1}"), "(x²)/(y+1)");
    }

    #[test]
    fn square_roots() {
        assert_eq!(plain(r"\sqrt{x}"), "√(x)");
        assert_eq!(plain(r"\sqrt[3]{x}"), "√[3](x)");
        assert_eq!(plain(r"\sqrt{x+1}"), "√(x+1)");
        assert!(mathml(r"\sqrt{x}").contains("<msqrt>"));
        assert!(mathml(r"\sqrt[3]{x}").contains("<mroot>"));
    }

    #[test]
    fn super_and_subscripts() {
        assert_eq!(plain("x^2"), "x²");
        assert_eq!(plain("H_2"), "H₂");
        assert_eq!(plain("x_{10}"), "x₁₀");
        assert_eq!(plain("x^{n+1}"), "xⁿ⁺¹");
        assert_eq!(plain("x_i"), "xᵢ");
        assert_eq!(plain("x^2_3"), "x²₃");
        assert_eq!(plain("x_3^2"), "x²₃");
        assert_eq!(plain("x^{ab}"), "xᵃᵇ");
        // Unmappable superscript characters fall back to ^{...}.
        assert_eq!(plain("x^{\\pi}"), "x^{π}");
        assert!(mathml("x^2").contains("<msup>"));
        assert!(mathml("x_2").contains("<msub>"));
        assert!(mathml("x^2_3").contains("<msubsup>"));
    }

    #[test]
    fn sum_like_operators() {
        assert_eq!(plain(r"\sum_{i=0}^{n} x_i"), "∑_{i=0}^{n}xᵢ");
        assert_eq!(plain(r"\sum"), "∑");
        assert_eq!(plain(r"\prod_{k=1}^{m}"), "∏_{k=1}^{m}");
        assert_eq!(plain(r"\int_a^b f(x)"), "∫_{a}^{b}f(x)");
        assert_eq!(plain(r"\lim_{x \to 0}"), "lim_{x→0}");
        assert!(mathml(r"\sum_{i=0}^{n}").contains("<munderover>"));
        assert!(mathml(r"\sum_{i=0}").contains("<munder>"));
        assert!(mathml(r"\int_a^b").contains("<msubsup>"));
        assert!(mathml(r"\int_a").contains("<msub>"));
        assert!(mathml(r"\lim_{x\to 0}").contains("<munder>"));
    }

    #[test]
    fn matrices() {
        let doc = parse_tex(r"\begin{matrix} a & b \\ c & d \end{matrix}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Matrix { kind: MatrixKind::Plain, .. }));
        assert_eq!(plain(r"\begin{matrix} a & b \\ c & d \end{matrix}"), "[a b; c d]");
        assert_eq!(plain(r"\begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}"), "(1 2; 3 4)");
        assert_eq!(plain(r"\begin{bmatrix} 1 & 2 \\ 3 & 4 \end{bmatrix}"), "[1 2; 3 4]");
        assert_eq!(plain(r"\begin{vmatrix} a & b \\ c & d \end{vmatrix}"), "|a b; c d|");
        let m = mathml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}");
        assert!(m.contains("<mtable>"));
        assert!(m.contains("<mtr>"));
        assert!(m.contains("<mtd>"));
        assert!(m.contains("<mo>(</mo>"));
        // Single cell, trailing row separator, empty matrix.
        assert_eq!(plain(r"\begin{matrix} x \end{matrix}"), "[x]");
        assert_eq!(plain(r"\begin{matrix} a \\ b \\ \end{matrix}"), "[a; b]");
        assert_eq!(plain(r"\begin{matrix}\end{matrix}"), "[]");
    }

    #[test]
    fn binom() {
        assert_eq!(plain(r"\binom{n}{k}"), "(n choose k)");
        assert!(mathml(r"\binom{n}{k}").contains("linethickness=\"0\""));
        assert!(mathml(r"\binom{n}{k}").contains("<mfrac"));
    }

    #[test]
    fn delimiters() {
        assert_eq!(plain(r"\left( x + y \right)"), "(x+y)");
        assert_eq!(plain(r"\left[ a \right]"), "[a]");
        assert_eq!(plain(r"\left\{ x \right\}"), "{x}");
        assert_eq!(plain(r"\left\langle x \right\rangle"), "⟨x⟩");
        assert_eq!(plain(r"\left. x \right|"), "x|");
        assert_eq!(plain(r"\left| x \right."), "|x");
        let m = mathml(r"\left( x \right)");
        assert!(m.contains("stretchy=\"true\""));
        assert!(m.contains("<mo>(</mo>") || m.contains(">(</mo>"));
    }

    #[test]
    fn text_styles() {
        assert_eq!(plain(r"\text{hello world}"), "hello world");
        assert_eq!(plain(r"\mathrm{d}x"), "dx");
        assert_eq!(plain(r"\mathbf{v}"), "v");
        assert_eq!(plain(r"\mathit{x}"), "x");
        assert_eq!(plain(r"\mathbb{R}"), "R");
        assert_eq!(plain(r"\mathcal{L}"), "L");
        assert!(mathml(r"\text{hello}").contains("<mtext>hello</mtext>"));
        assert!(mathml(r"\mathbf{v}").contains("mathvariant=\"bold\""));
        assert!(mathml(r"\mathbb{R}").contains("mathvariant=\"double-struck\""));
        assert!(mathml(r"\mathcal{L}").contains("mathvariant=\"script\""));
        assert!(mathml(r"\mathrm{x}").contains("mathvariant=\"normal\""));
    }

    #[test]
    fn accents() {
        assert!(mathml(r"\overline{AB}").contains("<mover"));
        assert!(mathml(r"\hat{x}").contains("<mover"));
        assert!(mathml(r"\vec{v}").contains("<mover"));
        assert!(mathml(r"\tilde{x}").contains("<mover"));
        assert!(mathml(r"\bar{x}").contains("<mover"));
        assert_eq!(plain(r"\overline{x+y}"), "overline(x+y)");
        // Single-char accents use a combining mark.
        assert_eq!(plain(r"\hat{x}").chars().count(), 2);
        assert!(plain(r"\hat{x}").starts_with('x'));
    }

    #[test]
    fn spacing() {
        assert_eq!(plain(r"a\quad b"), "a b");
        assert_eq!(plain(r"a\qquad b"), "a  b");
        assert_eq!(plain(r"a\,b"), "a b");
        assert_eq!(plain(r"a\;b"), "a b");
        assert_eq!(plain(r"a\:b"), "a b");
        assert_eq!(plain(r"a\ b"), "a b");
        assert!(mathml(r"a\quad b").contains("<mspace width=\"1em\"/>"));
        assert!(mathml(r"a\qquad b").contains("<mspace width=\"2em\"/>"));
    }

    #[test]
    fn dimension_clamped_to_sane_range() {
        // Regression (v14 F4 review B2): an unbounded dimension
        // (`\hspace{100000000em}`, or a digit string long enough
        // to parse as infinity) produced a ~1e9 px / infinite box
        // that hung the raster layout engines.
        assert_eq!(dimension_to_em("1em"), 1.0);
        assert_eq!(dimension_to_em("-2.5pt"), -0.25);
        assert_eq!(dimension_to_em("100000000em"), 100.0);
        assert_eq!(dimension_to_em("-100000000em"), -100.0);
        assert_eq!(dimension_to_em("999999999999999999999999999999em"), 100.0);
        assert_eq!(dimension_to_em("-999999999999999999999999999999em"), -100.0);
        // inf * 0 (unknown unit) is NaN and degrades to 0, and a
        // clamped dimension still parses as a Space node.
        assert_eq!(dimension_to_em("999999999999999999999999999999zz"), 0.0);
        let doc = parse_tex(r"\hspace{100000000em}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Space(w) if w == 100.0));
    }

    #[test]
    fn greek_letters() {
        assert_eq!(plain(r"\alpha \beta \gamma \delta \epsilon \omega"), "αβγδϵω");
        // LaTeX glyph convention: \epsilon is the lunate ϵ and
        // \varepsilon the script ε; \phi is ϕ and \varphi is φ.
        assert_eq!(plain(r"\varepsilon \varphi"), "εφ");
        assert_eq!(plain(r"\pi \theta \lambda \mu \phi \psi"), "πθλμϕψ");
        assert_eq!(plain(r"\Alpha \Gamma \Delta \Omega \Sigma"), "ΑΓΔΩΣ");
        assert!(mathml(r"\alpha").contains("<mi>α</mi>"));
    }

    #[test]
    fn named_symbols() {
        assert_eq!(plain(r"\times \div \pm \mp \cdot"), "×÷±∓⋅");
        assert_eq!(plain(r"\leq \geq \neq \approx"), "≤≥≠≈");
        assert_eq!(plain(r"\infty \partial \nabla"), "∞∂∇");
        assert_eq!(plain(r"\in \notin \subset \supset"), "∈∉⊂⊃");
        assert_eq!(plain(r"\rightarrow \leftarrow \Rightarrow \Leftarrow \Leftrightarrow"), "→←⇒⇐⇔");
        assert_eq!(plain(r"\ldots \cdots \vdots \ddots"), "…⋯⋮⋱");
        assert_eq!(plain(r"\hbar \ell \emptyset \forall \exists"), "ħℓ∅∀∃");
    }

    #[test]
    fn operator_names_and_pmod() {
        assert_eq!(plain(r"\sin x + \cos y"), "sinx+cosy");
        assert_eq!(plain(r"\tan \log \ln \exp \min \max \deg"), "tanloglnexpminmaxdeg");
        assert_eq!(plain(r"a \pmod{n}"), "a(mod n)");
        assert!(mathml(r"\sin x").contains("<mi>sin</mi>"));
    }

    #[test]
    fn mathml_wrapper_and_escaping() {
        let m = mathml("x < y");
        assert!(m.starts_with("<math xmlns=\"http://www.w3.org/1998/Math/MathML\">"));
        assert!(m.ends_with("</math>"));
        assert!(m.contains("&lt;"));
        assert!(mathml("x").contains("<mi>x</mi>"));
        assert!(mathml("5").contains("<mn>5</mn>"));
    }

    #[test]
    fn svg_rendering() {
        // R7 review P1-2: plain-HTML "Use SVG" output.
        let svg = |src: &str| tex_to_svg(&parse_tex(src).expect(src));
        let frac = svg(r"\frac{a}{b}");
        assert!(frac.starts_with("<svg "), "{frac}");
        assert!(frac.contains("<line"), "fraction bar: {frac}");
        assert!(frac.contains(">a</text>") && frac.contains(">b</text>"), "{frac}");
        assert!(!frac.contains("<math"), "no MathML in SVG mode: {frac}");
        let root = svg(r"\sqrt{x^2+1}");
        assert!(root.contains("<polyline"), "radical sign: {root}");
        let matrix = svg(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}");
        assert!(matrix.contains(">a</text>") && matrix.contains(">d</text>"), "{matrix}");
        // Escaping: a literal < never breaks out of the text run.
        assert!(svg("x < y").contains("&lt;"));
        // Wider formula -> wider SVG; scripts stay inside.
        let narrow = svg("x");
        let wide = svg("x + y + z + w");
        let width = |s: &str| -> f32 {
            s.split("width=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap()
        };
        assert!(width(&wide) > width(&narrow), "{narrow} vs {wide}");
        // Fraction stacks: much taller than a single line.
        let height = |s: &str| -> f32 {
            s.split("height=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap()
        };
        assert!(height(&frac) > height(&narrow) * 1.8, "{frac} vs {narrow}");
        assert!(svg("x^2_i").contains(">2</text>"));
    }

    #[test]
    fn nested_and_combined_formula() {
        assert_eq!(
            plain(r"\frac{\sqrt{x^2+1}}{\sum_{i=1}^n i}"),
            "(√(x²+1))/(∑_{i=1}^{n}i)"
        );
        assert_eq!(plain(r"e^{i\pi} + 1 = 0"), "e^{iπ}+1=0");
        assert_eq!(plain(r"\left(\frac{a}{b}\right)^2"), "((a)/(b))²");
    }

    #[test]
    fn unknown_command_degrades_to_placeholder() {
        // One unknown command must not reject the whole formula: it
        // renders as a visible `\name` placeholder and its braced
        // arguments (and the rest of the formula) still parse.
        assert_eq!(plain(r"\frobnicate{x} + y"), r"\frobnicatex+y");
        assert_eq!(plain(r"\unknowncmd"), r"\unknowncmd");
        assert_eq!(plain(r"\q"), r"\q");
        assert_eq!(plain(r"a + \foo[opt]{b}{c} = d"), r"a+\foooptbc=d");
        assert_eq!(plain(r"\foo*{x}"), r"\foo*x");
        assert_eq!(plain(r"\foo^2"), r"\foo²");
        let m = mathml(r"\frobnicate{x}");
        assert!(m.contains(r"\frobnicate"), "{m}");
        assert!(m.contains("<mi>x</mi>"), "{m}");
    }

    #[test]
    fn errors_unmatched_braces() {
        assert!(parse_tex(r"\frac{a}{b").is_err());
        assert!(parse_tex("x}").is_err());
        assert!(parse_tex("{x").is_err());
        assert!(parse_tex(r"\sqrt{x").is_err());
        assert!(parse_tex(r"\text{abc").is_err());
    }

    #[test]
    fn errors_delimiters_and_matrices() {
        assert!(parse_tex(r"\left( x").is_err());
        assert!(parse_tex(r"x \right)").is_err());
        assert!(parse_tex(r"\begin{matrix} a & b \end{pmatrix}").is_err());
        assert!(parse_tex(r"\begin{matrix} a & b").is_err());
        // Unknown environments degrade to centred rows.
        assert_eq!(plain(r"\begin{unknown} a \end{unknown}"), "a");
        assert!(parse_tex(r"\frac{a}").is_err());
        assert!(parse_tex(r"\frac").is_err());
        assert!(parse_tex(r"x^").is_err());
        assert!(parse_tex(r"\sqrt").is_err());
    }

    #[test]
    fn align_array_cases() {
        let doc = parse_tex(r"\begin{align} x &= 1 \\ y &= 2 \end{align}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Align { numbered: true, .. }));
        assert_eq!(plain(r"\begin{align} x &= 1 \\ y &= 2 \end{align}"), "x =1 (1); y =2 (2)");
        let m = mathml(r"\begin{align} x &= 1 \\ y &= 2 \end{align}");
        assert!(m.contains("<mtable"));
        assert!(m.contains("columnalign=\"right left right\""));
        assert!(m.contains("<mtext>(1)</mtext>"));
        assert!(m.contains("<mtext>(2)</mtext>"));
        // align* is unnumbered.
        let doc = parse_tex(r"\begin{align*} a &= b \end{align*}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Align { numbered: false, .. }));
        assert!(!mathml(r"\begin{align*} a &= b \end{align*}").contains("(1)"));
        // aligned behaves like align*.
        assert!(parse_tex(r"\begin{aligned} a &= b \end{aligned}").is_ok());
        // array with a column spec.
        let doc = parse_tex(r"\begin{array}{cc} 1 & 2 \\ 3 & 4 \end{array}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Array { .. }));
        assert_eq!(plain(r"\begin{array}{cc} 1 & 2 \\ 3 & 4 \end{array}"), "[1 2; 3 4]");
        let m = mathml(r"\begin{array}{lr} a & b \\ c & d \end{array}");
        assert!(m.contains("columnalign=\"left right\""));
        // cases.
        let doc = parse_tex(r"\begin{cases} 1 & x > 0 \\ 0 & x = 0 \end{cases}").unwrap();
        assert!(matches!(doc.nodes[0], TexNode::Cases { .. }));
        assert_eq!(plain(r"\begin{cases} 1 & x > 0 \\ 0 & x = 0 \end{cases}"), "{1 x>0; 0 x=0}");
        let m = mathml(r"\begin{cases} 1 & x > 0 \end{cases}");
        assert!(m.contains("<mtable>"));
        assert!(m.contains("{</mo>"));
        // Mismatched environment names still error.
        assert!(parse_tex(r"\begin{align} x \end{align*}").is_err());
        assert!(parse_tex(r"\begin{array}{cc} a & b").is_err());
    }

    #[test]
    fn gathered_and_multline() {
        // gathered: centred rows, usually one cell per row.
        let doc = parse_tex(r"\begin{gathered} a + b \\ c + d \\ e \end{gathered}").unwrap();
        match &doc.nodes[0] {
            TexNode::Gathered { rows } => {
                assert_eq!(rows.len(), 3);
                assert!(rows.iter().all(|r| r.len() == 1));
            }
            other => panic!("expected Gathered, got {other:?}"),
        }
        assert_eq!(
            plain(r"\begin{gathered} a + b \\ c + d \end{gathered}"),
            "a+b; c+d"
        );
        let m = mathml(r"\begin{gathered} a + b \\ c \end{gathered}");
        assert!(m.contains("<mtable columnalign=\"center\">"), "{m}");
        assert_eq!(m.matches("<mtr>").count(), 2);
        // gathered* and the optional [t] argument; `&` cells and
        // `\\[4pt]` row spacing are accepted too.
        let doc = parse_tex(r"\begin{gathered*}[t] a & b \\[4pt] c & d \end{gathered*}").unwrap();
        match &doc.nodes[0] {
            TexNode::Gathered { rows } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].len(), 2);
            }
            other => panic!("expected Gathered, got {other:?}"),
        }
        assert!(mathml(r"\begin{gathered} a & b \\ c & d \end{gathered}")
            .contains("columnalign=\"center center\""));
        // Nested inside delimiters.
        assert_eq!(
            plain(r"\left( \begin{gathered} x \\ y \end{gathered} \right)"),
            "(x; y)"
        );

        // multline: first row left, middle centred, last right.
        let doc = parse_tex(
            r"\begin{multline} a + b + c \\ + d + e \\ + f = g \end{multline}",
        )
        .unwrap();
        match &doc.nodes[0] {
            TexNode::Multline { rows } => assert_eq!(rows.len(), 3),
            other => panic!("expected Multline, got {other:?}"),
        }
        assert_eq!(
            plain(r"\begin{multline} a + b \\ + c = d \end{multline}"),
            "a+b; +c=d (1)"
        );
        let m = mathml(r"\begin{multline} a \\ b \\ c \end{multline}");
        let left = m.find("columnalign=\"left\"").expect(&m);
        let center = m[left..].find("<mtd columnalign=\"center\"").expect(&m) + left;
        let right = m.find("columnalign=\"right\"").expect(&m);
        assert!(left < center && center < right, "{m}");
        // multline* with `&` cells; a single row is centred.
        assert!(matches!(
            parse_tex(r"\begin{multline*} a &= b \\ c &= d \end{multline*}")
                .unwrap()
                .nodes[0],
            TexNode::Multline { .. }
        ));
        let m = mathml(r"\begin{multline} a + b \end{multline}");
        assert!(m.contains("<mtd columnalign=\"center\">"), "{m}");
        assert!(!m.contains("columnalign=\"left\""), "{m}");
        // Mismatched / unterminated environments still error.
        assert!(parse_tex(r"\begin{gathered} a \end{multline}").is_err());
        assert!(parse_tex(r"\begin{multline} a \\ b").is_err());
    }

    #[test]
    fn operatorname_displaystyle_over_color_label_boxed() {
        assert_eq!(plain(r"\operatorname{lcm}(a, b)"), "lcm(a,b)");
        assert!(mathml(r"\operatorname{lcm}").contains("mathvariant=\"normal\""));
        assert!(mathml(r"\operatorname{lcm}").contains("lcm"));
        assert_eq!(plain(r"\displaystyle\frac{1}{2}"), "(1)/(2)");
        assert!(mathml(r"\displaystyle\frac{1}{2}").contains("displaystyle=\"true\""));
        assert!(mathml(r"\textstyle\frac{1}{2}").contains("displaystyle=\"false\""));
        assert_eq!(plain(r"a \over b"), "(a)/(b)");
        assert_eq!(plain(r"{x + 1 \over y}"), "(x+1)/(y)");
        assert!(mathml(r"a \over b").contains("<mfrac>"));
        assert_eq!(plain(r"\color{red}{x + y}"), "x+y");
        assert!(mathml(r"\color{red}{x}").contains("mathcolor=\"red\""));
        assert!(mathml(r"\color{#00ff00}{x}").contains("mathcolor=\"#00ff00\""));
        assert_eq!(plain(r"x \label{eq:1} + y"), "x+y");
        assert_eq!(mathml(r"x \label{eq:1}"), mathml("x"));
        assert_eq!(plain(r"\boxed{E = mc^2}"), "[E=mc²]");
        assert!(mathml(r"\boxed{x}").contains("<menclose notation=\"box\">"));
        // Unknown environments degrade to rows; a bare \over still
        // errors (caller falls back to showing the source).
        assert_eq!(plain(r"\begin{foo} a \end{foo}"), "a");
        assert!(parse_tex(r"\over").is_err());
        assert!(parse_tex(r"\operatorname").is_err());
        assert!(parse_tex(r"\color{red").is_err());
    }

    #[test]
    fn array_rules_and_color_models() {
        // `|` runs in the column spec become vertical rules.
        let doc = parse_tex(r"\begin{array}{|c|c||r|} a & b & c \end{array}").unwrap();
        match &doc.nodes[0] {
            TexNode::Array { aligns, rules, .. } => {
                assert_eq!(aligns, &vec!['c', 'c', 'r']);
                assert_eq!(rules, &vec![1, 1, 2, 1]);
            }
            other => panic!("expected Array, got {other:?}"),
        }
        let m = mathml(r"\begin{array}{|c|c|c|} a & b & c \end{array}");
        assert!(m.contains("columnlines=\"solid solid\""), "{m}");
        assert!(m.contains("frame=\"solid\""), "{m}");
        // Double rule `||`: CSS double border, not a single line.
        let m = mathml(r"\begin{array}{c||c} a & b \end{array}");
        assert!(
            m.contains("<mtd style=\"border-left:3px double currentColor\">"),
            "{m}"
        );
        assert!(!m.contains("columnlines"), "{m}");
        let m = mathml(r"\begin{array}{||c|c||} a & b \end{array}");
        assert!(m.contains("border-left:3px double"), "{m}");
        assert!(m.contains("border-right:3px double"), "{m}");
        assert!(m.contains("columnlines=\"solid\""), "{m}");
        let m = mathml(r"\begin{array}{cc} a & b \end{array}");
        assert!(!m.contains("columnlines"), "{m}");
        assert!(!m.contains("frame="), "{m}");
        // xcolor model forms normalise to #rrggbb.
        assert!(mathml(r"\color{rgb}{1,0,0}{x}").contains("mathcolor=\"#ff0000\""));
        assert!(mathml(r"\color{rgb}{0.5,0.25,0}{x}").contains("mathcolor=\"#804000\""));
        assert!(mathml(r"\color{RGB}{0,128,255}{x}").contains("mathcolor=\"#0080ff\""));
        assert!(mathml(r"\color{gray}{0.5}{x}").contains("mathcolor=\"#808080\""));
        assert!(mathml(r"\color{cmyk}{0,1,1,0}{x}").contains("mathcolor=\"#ff0000\""));
        assert!(mathml(r"\color{HTML}{00FF7F}{x}").contains("mathcolor=\"#00ff7f\""));
        assert!(mathml(r"\textcolor{rgb}{0,0,1}{x}").contains("mathcolor=\"#0000ff\""));
        // `\color{gray}{x}` is the colour name, not the model.
        assert!(mathml(r"\color{gray}{x}").contains("mathcolor=\"gray\""));
        assert_eq!(plain(r"\color{rgb}{1,0,0}{x+y}"), "x+y");
        // Bad model specs degrade to black, not a whole-formula error.
        assert!(mathml(r"\color{rgb}{1,0}{x}").contains("mathcolor=\"#000000\""));
        assert!(mathml(r"\color{rgb}{a,b,c}{x}").contains("mathcolor=\"#000000\""));
        assert!(mathml(r"\color{HTML}{xyz}{x}").contains("mathcolor=\"#000000\""));
    }


    #[test]
    fn common_commands_all_parse() {
        // The everyday-hit list: every one of these must parse and
        // render (MathML + plain), never fall back to source.
        let cases: &[&str] = &[
            r"a \sim b",
            r"\sup_{x} f \inf_{x} f \det A \ker T \dim V \gcd(a,b) \arg z",
            r"f \mapsto x",
            r"P \implies Q \iff R",
            r"\bigcup_{i} A_i \bigcap_{i} A_i \oint_C f \iint_D g",
            r"\limsup_{n} a_n \liminf_{n} a_n",
            r"\dot{x} \ddot{x} \underline{x} \widehat{xyz} \overbrace{a+b}^{n}",
            r"\overset{!}{=} \underset{x \to 0}{\lim} \xrightarrow{f} \xleftarrow[g]{h}",
            r"\big( x \Big[ y \bigg\{ z \Bigg| w \big) \Big] \bigg\} \Bigg.",
            r"\mathfrak{g} \mathscr{L} \boldsymbol{\alpha} \mathsf{x} \mathtt{code}",
            r"\cfrac{1}{1+\cfrac{1}{2}} \dbinom{n}{k} \tbinom{n}{k}",
            r"\colorbox{yellow}{x} \fcolorbox{red}{yellow}{x}",
            r"\ref{eq:1} \eqref{eq:1} x = 1 \tag{*} y = 2 \tag*{custom}",
            r"a \hspace{1em} b \hspace*{2cm} c \kern-1pt d \mkern 3mu e",
            // Same-family staples.
            r"a \approx b \ne c \le d \ge e \subset f \subseteq g \supset h",
            r"\forall x \exists y \infty \partial \nabla \cdot \times \div \pm \mp",
            r"\langle x \rangle \lfloor x \rfloor \lceil x \rceil \hat{x}",
            r"\coprod_i X_i \bigvee_i P_i \bigwedge_i P_i \bigoplus_i V_i",
            r"\iiint_V f \oiint_S g \injlim G_i \projlim H_i \Pr(X)",
            r"\check{x} \acute{x} \grave{x} \breve{x} \mathring{x} \widetilde{xyz}",
            r"\underbrace{a+b}_{n} \overleftarrow{AB} \overrightarrow{AB}",
            r"\mathbfit{v} \mathbfsf{v} \textbf{bold text} \textit{it} \emph{em}",
            r"a \bmod b \pod{n} x \not= y \not\in S",
            r"\sum\limits_{i=0}^n i \int\nolimits_a^b f",
            r"f'(x) + f''(x)",
            r"\begin{equation} E = mc^2 \end{equation}",
            r"\begin{split} a &= b \\ c &= d \end{split}",
            r"\begin{smallmatrix} a & b \\ c & d \end{smallmatrix}",
            r"\begin{Bmatrix} a & b \\ c & d \end{Bmatrix}",
            r"\begin{Vmatrix} a & b \\ c & d \end{Vmatrix}",
            r"\begin{rcases} a & x>0 \\ b & x<0 \end{rcases}",
            r"\substack{a \\ b} \operatorname*{argmax}_x f(x)",
            r"{n \choose k} {a \atop b}",
            r"\phantom{xyz} \hphantom{x} \vphantom{x} \smash{y}",
            r"\href{https://example.com}{link} \url{https://example.com}",
            r"\genfrac{(}{)}{0pt}{}{n}{k}",
            r"\begin{alignat}{2} a &= b & c &= d \end{alignat}",
            r"\left\langle x \right\rangle \big. \colorbox[rgb]{1,0,0}{x}",
            r"a \hspace{-1em} b \unknown{\frac{1}{2}} x^2^3 y_1_2",
        ];
        for src in cases {
            let doc = parse_tex(src).unwrap_or_else(|e| panic!("{src}: {e}"));
            let m = tex_to_mathml(&doc);
            assert!(m.starts_with("<math"), "{src}: {m}");
            assert!(!tex_to_plain(&doc).is_empty(), "{src}");
        }
        // Spot-check rendered content, not just parseability.
        assert_eq!(plain(r"a \sim b"), "a∼b");
        assert_eq!(plain(r"\bigcup_{i}"), "⋃_{i}");
        assert_eq!(plain(r"\oint_C"), "∮_{C}");
        assert_eq!(plain(r"\limsup_{n}"), "lim sup_{n}");
        assert_eq!(plain(r"\sup_x"), "sup_{x}");
        assert_eq!(plain(r"\det A"), "detA");
        assert_eq!(plain(r"f \mapsto x"), "f↦x");
        assert_eq!(plain(r"P \implies Q"), "P⟹Q");
        assert_eq!(plain(r"\big( x \big)"), "(x)");
        assert!(mathml(r"\mathfrak{g}").contains("mathvariant=\"fraktur\""));
        assert!(mathml(r"\mathscr{L}").contains("mathvariant=\"script\""));
        assert!(mathml(r"\mathsf{x}").contains("mathvariant=\"sans-serif\""));
        assert!(mathml(r"\mathtt{x}").contains("mathvariant=\"monospace\""));
        assert!(mathml(r"\boldsymbol{\alpha}").contains("mathvariant=\"bold\""));
        assert!(mathml(r"\overset{a}{b}").contains("<mover>"));
        assert!(mathml(r"\underset{a}{b}").contains("<munder>"));
        assert!(mathml(r"\xrightarrow{f}").contains("<mover>"));
        assert!(mathml(r"\underline{x}").contains("<munder"));
        assert!(mathml(r"\bigcup_i").contains("<munder>"));
        assert!(mathml(r"\oint_C").contains("<msub>"));
        assert_eq!(plain(r"\eqref{eq:1}"), "(eq:1)");
        assert_eq!(plain(r"x \tag{*}"), "x (*)");
        assert_eq!(plain(r"f'(x)"), "f′(x)");
    }

    #[test]
    fn deep_nesting_errors_instead_of_aborting() {
        // 10k brace groups, 5k nested fractions / roots, deep
        // environments, \left..\right and script chains: all must
        // return a clean Err (caller shows source), never abort.
        let braces = "{".repeat(10_000) + "x" + &"}".repeat(10_000);
        let err = parse_tex(&braces).unwrap_err();
        assert!(err.contains("too deep"), "{err}");

        let mut frac = "x".to_string();
        for _ in 0..5_000 {
            frac = format!(r"\frac{{{frac}}}{{2}}");
        }
        assert!(parse_tex(&frac).unwrap_err().contains("too deep"));

        let sqrt = r"\sqrt".repeat(5_000) + "x";
        assert!(parse_tex(&sqrt).unwrap_err().contains("too deep"));

        let left = r"\left(".repeat(5_000) + "x" + &r"\right)".repeat(5_000);
        assert!(parse_tex(&left).unwrap_err().contains("too deep"));

        let env = r"\begin{matrix}".repeat(2_000)
            + "x"
            + &r"\end{matrix}".repeat(2_000);
        assert!(parse_tex(&env).unwrap_err().contains("too deep"));

        let scripts = "x".to_string() + &"^a".repeat(10_000);
        assert!(parse_tex(&scripts).unwrap_err().contains("too deep"));

        let primes = "f".to_string() + &"'".repeat(10_000);
        assert!(parse_tex(&primes).unwrap_err().contains("too deep"));

        let accents = r"\hat".repeat(5_000) + "x";
        assert!(parse_tex(&accents).unwrap_err().contains("too deep"));

        // Reasonable nesting still parses, renders and drops fine.
        let mut ok = "x".to_string();
        for _ in 0..60 {
            ok = format!(r"\frac{{{ok}}}{{2}}");
        }
        let doc = parse_tex(&ok).unwrap();
        assert!(tex_to_mathml(&doc).contains("<mfrac>"));
        assert!(!tex_to_plain(&doc).is_empty());
        drop(doc);

        let braces_ok = "{".repeat(90) + "x" + &"}".repeat(90);
        assert_eq!(plain(&braces_ok), "x");
    }

    #[test]
    fn no_panic_on_weird_input() {
        for src in ["", "\\", "\\\\", "^^", "__", "{}", "{{{", "\\left", "\\begin", "\\sqrt[", "\\frac{}{}", "$", "&"] {
            // Either a result or a clean Err — never a panic.
            let _ = parse_tex(src);
        }
    }
    #[test]
    fn colorbox_mathml_background_and_contrast() {
        // Yellow background, black text (not yellow text in a box).
        let m = mathml(r"\colorbox{yellow}{x}");
        assert!(m.contains("mathbackground=\"yellow\""), "{m}");
        assert!(m.contains("mathcolor=\"black\""), "{m}");
        // Dark background gets white text.
        let m = mathml(r"\colorbox{blue}{x}");
        assert!(m.contains("mathbackground=\"blue\""), "{m}");
        assert!(m.contains("mathcolor=\"white\""), "{m}");
        // fcolorbox keeps both frame and background.
        let m = mathml(r"\fcolorbox{red}{yellow}{x}");
        assert!(m.contains("mathbackground=\"yellow\""), "{m}");
        assert!(m.contains("border:1px solid red"), "{m}");
        assert!(m.contains("mathcolor=\"black\""), "{m}");
        // Colour model applies to both fcolorbox colours.
        let m = mathml(r"\fcolorbox[rgb]{1,0,0}{1,1,0}{x}");
        assert!(m.contains("mathbackground=\"#ffff00\""), "{m}");
        assert!(m.contains("border:1px solid #ff0000"), "{m}");
        assert_eq!(plain(r"\colorbox{yellow}{x}"), "[x]");
    }


    #[test]
    fn macros_newcommand_def_and_recursion_cap() {
        assert_eq!(plain(r"\newcommand{\R}{\mathbb{R}} x \in \R"), "x∈R");
        assert_eq!(plain(r"\def\R{\mathbb{R}} x \in \R"), "x∈R");
        assert_eq!(
            plain(r"\newcommand{\vect}[1]{\mathbf{#1}} \vect{v} + \vect{w}"),
            "v+w"
        );
        assert_eq!(plain(r"\def\pair#1#2{(#1,#2)} \pair{a}{b}"), "(a,b)");
        // Optional-argument default.
        assert_eq!(
            plain(r"\newcommand{\pow}[2][2]{x^{#1}_{#2}} \pow{1} \pow[3]{2}"),
            "x²₁x³₂"
        );
        // Redefinition wins; providecommand does not override.
        assert_eq!(
            plain(r"\newcommand{\a}{1} \renewcommand{\a}{2} \a"),
            "2"
        );
        assert_eq!(
            plain(r"\newcommand{\a}{1} \providecommand{\a}{2} \a"),
            "1"
        );
        // Cross-block scope through a shared context.
        let mut ctx = TexContext::new();
        let d1 = parse_tex_with_context(r"\newcommand{\R}{\mathbb{R}}", &mut ctx).unwrap();
        assert_eq!(tex_to_plain(&d1), "");
        let d2 = parse_tex_with_context(r"x \in \R", &mut ctx).unwrap();
        assert_eq!(tex_to_plain(&d2), "x∈R");
        // Recursive and explosive macros degrade to a placeholder,
        // never hang or overflow.
        assert!(plain(r"\def\a{\a} \a").contains(r"\a"));
        assert!(plain(r"\def\a{\a\a} \a").len() < 100_000);
        // Macros do not expand inside \text / \label raw arguments.
        assert_eq!(
            plain(r"\newcommand{\R}{X} \text{\R}"),
            r"\R"
        );
    }

    #[test]
    fn chem_and_units() {
        assert_eq!(plain(r"\ce{H2SO4}"), "H₂SO₄");
        assert_eq!(plain(r"\ce{2H2 + O2 -> 2H2O}"), "2H₂ + O₂ → 2H₂O");
        assert_eq!(plain(r"\ce{Fe^3+}"), "Fe³⁺");
        assert_eq!(plain(r"\ce{SO4^2-}"), "SO₄²⁻");
        assert_eq!(plain(r"\ce{Na+}"), "Na⁺");
        assert_eq!(plain(r"\ce{Ca(OH)2}"), "Ca(OH)₂");
        assert_eq!(plain(r"\ce{H2O(l)}"), "H₂O(l)");
        assert_eq!(plain(r"\ce{CuSO4.5H2O}"), "CuSO₄·5H₂O");
        assert!(plain(r"\ce{A <=> B}").contains('⇌'));
        assert!(plain(r"\ce{^{227}_{90}Th}").contains("Th"));
        assert!(!plain(r"\ce{H2O}").contains(r"\ce"));
        assert_eq!(plain(r"\pu{123 kJ/mol}"), "123 kJ/mol");
        assert_eq!(plain(r"\pu{9.8 m/s^2}"), "9.8 m/s²");
        assert!(plain(r"\pu{1.5e3 Pa}").contains("1.5×10³"));
        assert!(plain(r"\pu{2 mol-1}").contains("mol⁻¹"));
    }

    #[test]
    fn numbering_labels_refs_and_tags() {
        // align numbering continues across blocks via the context.
        let mut ctx = TexContext::new();
        let d = parse_tex_with_context(
            r"\begin{align} a &= 1 \label{eq:a} \\ b &= 2 \end{align}",
            &mut ctx,
        )
        .unwrap();
        assert!(tex_to_mathml(&d).contains("<mtext>(1)</mtext>"));
        assert!(tex_to_mathml(&d).contains("<mtext>(2)</mtext>"));
        let d = parse_tex_with_context(
            r"\begin{align} c &= 3 \end{align} \eqref{eq:a} \ref{eq:a}",
            &mut ctx,
        )
        .unwrap();
        let m = tex_to_mathml(&d);
        assert!(m.contains("<mtext>(3)</mtext>"), "{m}");
        assert_eq!(tex_to_plain(&d), "c =3 (3)(1)1");
        // Forward reference inside one formula.
        assert_eq!(
            plain(r"\eqref{eq:x} \begin{equation} y=1 \label{eq:x} \end{equation}"),
            "(1)y=1 (1)"
        );
        // \setcounter resets the next number.
        let mut ctx = TexContext::new();
        let d = parse_tex_with_context(
            r"\setcounter{equation}{4}\begin{align} a &= 1 \end{align}",
            &mut ctx,
        )
        .unwrap();
        assert!(tex_to_mathml(&d).contains("<mtext>(5)</mtext>"));
        // \tag replaces the number and consumes none; \notag suppresses.
        let m = mathml(
            r"\begin{align} a &= 1 \tag{*} \\ b &= 2 \notag \\ c &= 3 \end{align}",
        );
        assert!(m.contains("<mtext>(*)</mtext>"), "{m}");
        assert!(m.contains("<mtext>(1)</mtext>"), "{m}");
        assert!(!m.contains("<mtext>(2)</mtext>"), "{m}");
        // Tag is in the right-hand column (columnalign ends right).
        assert!(m.contains("columnalign=\"right left right\""), "{m}");
        // equation is numbered, equation* is not.
        assert!(mathml(r"\begin{equation} E=mc^2 \end{equation}")
            .contains("<mtext>(1)</mtext>"));
        assert!(!mathml(r"\begin{equation*} E=mc^2 \end{equation*}")
            .contains("(1)"));
        // Unknown labels stay visible by name.
        assert_eq!(plain(r"\eqref{nope}"), "(nope)");
    }

    #[test]
    fn sized_delims_cancel_array_widths_and_color_forms() {
        // \big..\Bigg grade by mathsize.
        assert!(mathml(r"\big( x \big)").contains("mathsize=\"120%\""));
        assert!(mathml(r"\Big( x \Big)").contains("mathsize=\"160%\""));
        assert!(mathml(r"\bigg( x \bigg)").contains("mathsize=\"200%\""));
        assert!(mathml(r"\Bigg( x \Bigg)").contains("mathsize=\"240%\""));
        assert_eq!(plain(r"\big( x \Bigg)"), "(x)");
        // \cancel draws a strike (MathML menclose + plain overlay).
        assert!(mathml(r"\cancel{x}").contains("updiagonalstrike"));
        assert!(mathml(r"\bcancel{x}").contains("downdiagonalstrike"));
        assert!(mathml(r"\xcancel{x}").contains("downdiagonalstrike"));
        assert!(plain(r"\cancel{x}").contains('\u{0338}'));
        // array p{width} column: width recorded + MathML columnwidth.
        let doc = parse_tex(r"\begin{array}{p{3cm}c} a & b \end{array}").unwrap();
        match &doc.nodes[0] {
            TexNode::Array { aligns, widths, .. } => {
                assert_eq!(aligns, &vec!['l', 'c']);
                assert!(widths[0].map(|w| w > 8.0 && w < 9.0).unwrap_or(false));
                assert_eq!(widths[1], None);
            }
            other => panic!("expected Array, got {other:?}"),
        }
        let m = mathml(r"\begin{array}{p{3cm}c} a & b \end{array}");
        assert!(m.contains("columnwidth="), "{m}");
        assert!(m.contains("auto"), "{m}");
        // *{n}{spec} repeat and @{} declarations.
        let doc = parse_tex(r"\begin{array}{@{}*{2}{c|}r} a & b & c \end{array}").unwrap();
        match &doc.nodes[0] {
            TexNode::Array { aligns, .. } => assert_eq!(aligns, &vec!['c', 'c', 'r']),
            other => panic!("expected Array, got {other:?}"),
        }
        // Standard \textcolor[rgb]{...} form (was whole-formula fallback).
        assert!(mathml(r"\textcolor[rgb]{1,0,0}{x}")
            .contains("mathcolor=\"#ff0000\""));
        assert!(mathml(r"\color[rgb]{0,0,1}{x}")
            .contains("mathcolor=\"#0000ff\""));
        assert!(mathml(r"\textcolor[HTML]{00FF7F}{x}")
            .contains("mathcolor=\"#00ff7f\""));
        assert_eq!(plain(r"\textcolor[rgb]{1,0,0}{x+y}"), "x+y");
    }


    #[test]
    fn macro_argument_repetition_is_capped() {
        // One expansion repeating a large argument must not produce
        // unbounded output: substituted bytes count against the cap.
        let arg = "x".repeat(50_000);
        let body = "#1".repeat(100);
        let src = format!(r"\newcommand{{\f}}[1]{{{body}}}\f{{{arg}}}");
        let mut macros = std::collections::HashMap::new();
        let out = expand_tex_macros(&src, &mut macros);
        assert!(out.len() <= 200_000, "output {} bytes", out.len());
        assert!(out.contains(r"\f"), "placeholder expected: {:.80}", out);
        // Many medium expansions are capped in total, too.
        let arg = "y".repeat(1_000);
        let src = format!(
            r"\newcommand{{\g}}[1]{{#1#1#1#1#1#1#1#1#1#1}}{}",
            format!(r"\g{{{arg}}}").repeat(100)
        );
        let mut macros = std::collections::HashMap::new();
        let out = expand_tex_macros(&src, &mut macros);
        assert!(out.len() <= 210_000, "output {} bytes y={} placeholders={}", out.len(), out.matches('y').count(), out.matches(r"\g").count());
        // Ordinary macros still expand fully.
        let mut macros = std::collections::HashMap::new();
        assert_eq!(
            expand_tex_macros(r"\newcommand{\vect}[1]{\mathbf{#1}}\vect{v}", &mut macros),
            r"\mathbf{v}"
        );
    }

    #[test]
    fn probe_switch_commands_scope_to_group_end() {
        // \color colours the rest of the group, not one atom.
        let m = mathml(r"\color{red} x+y");
        let red_at = m.find("red").expect(&m);
        for needle in ["<mi>x</mi>", "<mi>y</mi>"] {
            assert!(m.find(needle).unwrap() > red_at, "{needle} inside red: {m}");
        }
        assert_eq!(m.matches("red").count(), 1, "one colour scope: {m}");
        // Group ends the scope.
        let m = mathml(r"{\color{red} x}+y");
        let y_at = m.find("<mi>y</mi>").unwrap();
        let close = m[..y_at].rfind("</mstyle>").expect(&m);
        assert!(close < y_at, "y outside the red scope: {m}");
        // \displaystyle applies to the whole rest.
        let m = mathml(r"\displaystyle \frac{1}{2}+x");
        assert!(m.contains("displaystyle=\"true\""), "{m}");
        let ds = m.find("displaystyle").unwrap();
        assert!(m.find("<mi>x</mi>").unwrap() > ds, "{m}");
        // Font switch scopes likewise.
        let m = mathml(r"\bfseries x+y");
        assert!(m.contains("bold"), "{m}");
        // Argument form still works.
        let m = mathml(r"\textcolor{blue}{x}+y");
        assert!(m.contains("blue"), "{m}");
    }

    #[test]
    fn probe_percent_comments_and_row_break_star() {
        assert_eq!(plain("x % hidden comment\n+y"), "x+y");
        assert_eq!(plain(r"x \% y"), "x%y");
        assert_eq!(plain(r"\verb|a%b|"), "a%b");
        // \\* in align: no literal star, rows still split.
        let doc = parse_tex("\\begin{align} a &= b \\\\* c &= d \\end{align}")
            .expect("align with \\\\*");
        let text = tex_to_plain(&doc);
        assert!(!text.contains('*'), "{text}");
        assert!(text.contains('a') && text.contains('d'), "{text}");
    }


    #[test]
    fn v17_scriptstyle_shrinks_and_switch_over_grouping() {
        // scriptstyle carries a real size reduction in MathML.
        let m = mathml(r"\scriptstyle x");
        assert!(m.contains("mathsize") || m.contains("scriptlevel"), "{m}");
        let m2 = mathml(r"{\scriptscriptstyle x}");
        assert!(m2.contains("mathsize") || m2.contains("scriptlevel"), "{m2}");
        // `a \small b \over c`: the fraction splits the group,
        // it is not `a + small(b/c)`.
        let doc = parse_tex(r"a \small b \over c").expect("parse");
        fn has_frac(nodes: &[TexNode]) -> bool {
            nodes.iter().any(|n| match n {
                TexNode::Frac { .. } => true,
                TexNode::Group(g) => has_frac(g),
                TexNode::Sized { inner, .. } => has_frac(std::slice::from_ref(inner.as_ref())),
                _ => false,
            })
        }
        assert!(has_frac(&doc.nodes), "{:?}", doc.nodes);
        assert!(
            matches!(doc.nodes.first(), Some(TexNode::Frac { .. })),
            "frac at group level: {:?}",
            doc.nodes
        );
        assert_eq!(plain(r"a \small b \over c"), "(ab)/(c)");
        // v19: the denominator inherits a declaration switch cut
        // short by `\over` (`a \small b \over c`: b and c small,
        // a normal; `\color{red} a \over b`: both red).
        let doc = parse_tex(r"a \small b \over c").expect("parse");
        let Some(TexNode::Frac { num, den, .. }) = doc.nodes.first() else {
            panic!("frac expected: {:?}", doc.nodes);
        };
        assert!(
            matches!(den.as_ref(), TexNode::Sized { scale, .. } if (*scale - 0.9).abs() < 0.01),
            "denominator small: {den:?}"
        );
        assert!(
            matches!(num.as_ref(), TexNode::Group(g) if matches!(g.first(), Some(TexNode::Text(_)))),
            "a stays normal size: {num:?}"
        );
        let doc = parse_tex(r"\color{red} a \over b").expect("parse");
        let Some(TexNode::Frac { den, .. }) = doc.nodes.first() else {
            panic!("frac expected: {:?}", doc.nodes);
        };
        assert!(
            matches!(den.as_ref(), TexNode::Color { .. }),
            "denominator red: {den:?}"
        );
        // A switch inside braces does not leak to the denominator.
        let doc = parse_tex(r"{\small a} \over b").expect("parse");
        let Some(TexNode::Frac { den, .. }) = doc.nodes.first() else {
            panic!("frac expected: {:?}", doc.nodes);
        };
        assert!(
            matches!(den.as_ref(), TexNode::Group(_)),
            "braced switch stays local: {den:?}"
        );
    }
}
