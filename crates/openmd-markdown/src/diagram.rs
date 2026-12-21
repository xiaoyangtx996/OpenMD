//! Diagram parsing, layout and SVG export for OpenMD.
//!
//! Covers the diagram code blocks Typora supports, implemented from
//! scratch with only `std` (no JS engine, no external crates):
//! Mermaid `flowchart` / `sequenceDiagram`, flowchart.js and js-sequence.
//! Diagrams are behind the `diagrams` extension switch and default to off
//! (see `Extensions` in `lib.rs`); this module only parses, lays out and
//! renders to SVG — the egui drawing layer consumes `FlowLayout` /
//! `SeqLayout`.
//!
//! Layout coordinates are in px, with a 15px baseline font size. The
//! `measure` closure given to the layout functions returns the pixel width
//! of a piece of text at 15px.
//!
//! Conventions used throughout (also the contract the app relies on):
//! * Flowchart node width = `measure(label) + 32`, minimum 70px;
//!   height 44px, 64px for diamonds. Layer gap 70px, same-layer gap 40px.
//!   Output `width`/`height` are the bounding box plus a 20px margin on
//!   every side (nodes start at x = 20, y = 20).
//! * Sequence participant `x` is the *centre* of the participant box /
//!   lifeline. Pitch is uniform: `max(120, max_label_width + 80)`.
//!   Messages are 36px rows, notes 44px, loop/alt title rows 28px.
//!   `SeqRow::Activate` rows are interval records collected after the
//!   main rows (sorted by `y_start`); they do not themselves take a row.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::escape_xml;

// ---------------------------------------------------------------------------
// Public model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagramKind {
    Flowchart,
    Sequence,
    Gantt,
    Pie,
    Class,
    State,
    GitGraph,
    Mindmap,
    Journey,
    Radar,
    Treemap,
    Er,
    Quadrant,
    XyChart,
    Sankey,
    Timeline,
    C4,
    Block,
    Packet,
    Architecture,
    Kanban,
    Requirement,
    Venn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowShape {
    Rect,
    Round,
    Diamond,
    Circle,
    Subroutine,
    Parallelogram,
    Cylinder,
    Stadium,
    Hexagon,
    Trapezoid,
    Flag,
    DoubleCircle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowDir {
    LR,
    RL,
    TD,
    TB,
    BT,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeStyle {
    Solid,
    Dashed,
    Thick,
    /// `A ~~~ B`: participates in layout, drawn as nothing.
    Invisible,
}

/// Endpoint marker of a flowchart edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeEnd {
    None,
    Arrow,
    Circle,
    Cross,
}

/// Colours from `classDef` / `class` / `style` / `linkStyle`
/// directives. Values are CSS colour specs as written (`#f9f`,
/// `red`, `rgb(...)`); renderers resolve what they can.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeStyle {
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub color: Option<String>,
    pub stroke_width: Option<f32>,
    pub stroke_dasharray: Option<String>,
}

impl NodeStyle {
    /// Overlay `other` on `self` (later directives win per field).
    pub fn merge(&mut self, other: &NodeStyle) {
        if other.fill.is_some() {
            self.fill = other.fill.clone();
        }
        if other.stroke.is_some() {
            self.stroke = other.stroke.clone();
        }
        if other.color.is_some() {
            self.color = other.color.clone();
        }
        if other.stroke_width.is_some() {
            self.stroke_width = other.stroke_width;
        }
        if other.stroke_dasharray.is_some() {
            self.stroke_dasharray = other.stroke_dasharray.clone();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fill.is_none()
            && self.stroke.is_none()
            && self.color.is_none()
            && self.stroke_width.is_none()
            && self.stroke_dasharray.is_none()
    }
}

/// Parse a Mermaid style spec: `fill:#f9f,stroke:#333,stroke-width:4px,color:#000`.
pub fn parse_style_spec(spec: &str) -> NodeStyle {
    let mut out = NodeStyle::default();
    for part in spec.split(',') {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_end_matches(';').trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "fill" => out.fill = Some(value),
            "stroke" => out.stroke = Some(value),
            "color" => out.color = Some(value),
            "stroke-width" => {
                out.stroke_width = value
                    .trim_end_matches("px")
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .map(|w| w.clamp(0.0, 24.0));
            }
            "stroke-dasharray" => out.stroke_dasharray = Some(value),
            _ => {}
        }
    }
    out
}

/// Collect one `classDef` / `cssClass` / `class` / `style`
/// directive (class/state diagrams) into defs/assignments/styles.
fn collect_style_directive(
    line: &str,
    defs: &mut HashMap<String, NodeStyle>,
    assignments: &mut Vec<(String, String)>,
    styles: &mut Vec<(String, NodeStyle)>,
) {
    let line = line.trim();
    let first = line.split_whitespace().next().unwrap_or("");
    let rest = line[first.len()..].trim();
    match first {
        "classDef" => {
            if let Some((name, spec)) = rest.split_once(char::is_whitespace) {
                defs.entry(name.trim().to_string())
                    .or_default()
                    .merge(&parse_style_spec(spec.trim()));
            }
        }
        "cssClass" => {
            // `cssClass "A,B" styleName`
            if let Some((ids, class)) = rest.rsplit_once(char::is_whitespace) {
                for id in clean_label(ids).split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        assignments.push((id.to_string(), class.trim().to_string()));
                    }
                }
            }
        }
        "class" => {
            if let Some((ids, class)) = rest.rsplit_once(char::is_whitespace) {
                for id in ids.split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        assignments.push((id.to_string(), class.trim().to_string()));
                    }
                }
            }
        }
        "style" => {
            if let Some((ids, spec)) = rest.split_once(char::is_whitespace) {
                let style = parse_style_spec(spec.trim());
                for id in ids.split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        styles.push((id.to_string(), style.clone()));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Apply collected directives to `(id, style)` pairs in place.
fn apply_style_directives<'a>(
    nodes: impl Iterator<Item = (&'a str, &'a mut NodeStyle)>,
    defs: &HashMap<String, NodeStyle>,
    assignments: &[(String, String)],
    styles: &[(String, NodeStyle)],
) {
    for (id, style) in nodes {
        if let Some(default) = defs.get("default") {
            let mut merged = default.clone();
            merged.merge(style);
            *style = merged;
        }
        for (aid, class) in assignments {
            if aid == id {
                if let Some(def) = defs.get(class) {
                    style.merge(def);
                }
            }
        }
        for (sid, direct) in styles {
            if sid == id {
                style.merge(direct);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowNode {
    pub id: String,
    pub label: String,
    pub shape: FlowShape,
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub style: EdgeStyle,
    pub start_end: EdgeEnd,
    pub end_end: EdgeEnd,
    /// `linkStyle` colours for this edge.
    pub link_style: NodeStyle,
}

/// A flowchart `subgraph id [Title] ... end` container.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowSubgraph {
    pub id: String,
    pub title: String,
    /// Member node ids (including nested subgraphs' members).
    pub members: Vec<String>,
    pub depth: usize,
    /// `direction TB` inside the subgraph, when given (may differ
    /// from the graph direction).
    pub direction: Option<FlowDir>,
    /// `style <subgraphId> fill:...` when given.
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowDiagram {
    pub direction: FlowDir,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    /// Frontmatter `title:` (drawn in a band above the diagram).
    pub title: Option<String>,
    /// Frontmatter `config.theme` (e.g. `dark`), when given.
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub subgraphs: Vec<FlowSubgraph>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParticipantKind {
    Participant,
    Actor,
    Database,
    Queue,
    Collections,
    Boundary,
    Control,
    Entity,
}

/// A `box [color] Label ... end` participant grouping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqBox {
    pub label: String,
    pub color: Option<String>,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqParticipant {
    pub id: String,
    pub label: String,
    pub kind: ParticipantKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeqMessageKind {
    Solid,
    Dashed,
    SolidArrow,
    DashedArrow,
    Cross,
    OpenArrow,
    /// `A<<->>B` / `A<<-->>B`: arrowheads at both ends.
    BidirectionalSolid,
    BidirectionalDashed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqMessage {
    pub from: String,
    pub to: String,
    pub text: String,
    pub kind: SeqMessageKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeqItem {
    Message(SeqMessage),
    Note { over: Vec<String>, text: String },
    Activate(String),
    Deactivate(String),
    Create(String),
    Destroy(String),
    /// Single-branch frame: `loop` / `opt` / `break` / `rect`.
    /// `fill` is the `rect rgb(...)` background, if any.
    Loop {
        kind: String,
        label: String,
        fill: Option<String>,
        items: Vec<SeqItem>,
    },
    /// Multi-branch frame: `alt` (else) / `par` (and) /
    /// `critical` (option).
    Alt {
        kind: String,
        branches: Vec<(String, Vec<SeqItem>)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqDiagram {
    pub participants: Vec<SeqParticipant>,
    pub items: Vec<SeqItem>,
    pub autonumber: bool,
    pub autonumber_start: i64,
    pub autonumber_step: i64,
    /// js-sequence `Title: ...` or frontmatter `title:`.
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub boxes: Vec<SeqBox>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Diagram {
    Flow(FlowDiagram),
    Seq(SeqDiagram),
    Gantt(GanttDiagram),
    Pie(PieDiagram),
    Class(ClassDiagram),
    State(StateDiagram),
    /// gitGraph / mindmap / journey / radar-beta / treemap-beta,
    /// laid out at parse time into the shared [`SceneDiagram`] model.
    Scene(SceneDiagram),
}

impl Diagram {
    /// The diagram kind, when it is recoverable from the parsed model.
    /// `Scene` diagrams (gitGraph, mindmap, journey, radar, treemap)
    /// share one model that does not record which of the five it was,
    /// so they return `None` here; use [`diagram_kind`] on the source
    /// when the specific kind matters.
    pub fn kind(&self) -> Option<DiagramKind> {
        match self {
            Diagram::Flow(_) => Some(DiagramKind::Flowchart),
            Diagram::Seq(_) => Some(DiagramKind::Sequence),
            Diagram::Gantt(_) => Some(DiagramKind::Gantt),
            Diagram::Pie(_) => Some(DiagramKind::Pie),
            Diagram::Class(_) => Some(DiagramKind::Class),
            Diagram::State(_) => Some(DiagramKind::State),
            Diagram::Scene(_) => None,
        }
    }
}

/// Detect the diagram kind from the first meaningful line of `src`
/// (a Mermaid header such as `gitGraph`, `radar-beta`, `gantt`, …).
/// Returns `None` when no known header is present.
pub fn diagram_kind(src: &str) -> Option<DiagramKind> {
    let (_, _, _, body) = split_frontmatter(src);
    let first = first_meaningful_line(&body)?;
    if let Some(kind) = scene_kind_of_header(&first) {
        return Some(kind);
    }
    if starts_with_word(&first, "erDiagram") {
        Some(DiagramKind::Er)
    } else if starts_with_word(&first, "gantt") {
        Some(DiagramKind::Gantt)
    } else if starts_with_word(&first, "pie") {
        Some(DiagramKind::Pie)
    } else if starts_with_word(&first, "classDiagram") {
        Some(DiagramKind::Class)
    } else if is_state_header(&first) {
        Some(DiagramKind::State)
    } else if starts_with_word(&first, "sequenceDiagram") {
        Some(DiagramKind::Sequence)
    } else if starts_with_word(&first, "graph") || starts_with_word(&first, "flowchart") {
        Some(DiagramKind::Flowchart)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Scene diagrams (gitGraph / mindmap / journey / radar / treemap)
//
// These five Mermaid types are laid out during parsing into a flat
// list of drawing primitives in px coordinates (20px margin on every
// side, 15px baseline font). Colours are `#rrggbb` or `"none"`.
// `title` is *not* part of `prims`: when it is present the layout
// reserves a 34px band at the top and the renderer draws the title
// centred at (`width / 2`, 36) in 16px bold (see `scene_to_svg`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneAnchor {
    Start,
    Middle,
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScenePrim {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: String,
        stroke: String,
        rx: f32,
        stroke_width: f32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke: String,
        width: f32,
        dashed: bool,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        fill: String,
        stroke: String,
        stroke_width: f32,
    },
    Polygon {
        points: Vec<(f32, f32)>,
        fill: String,
        stroke: String,
        stroke_width: f32,
    },
    Polyline {
        points: Vec<(f32, f32)>,
        stroke: String,
        width: f32,
        dashed: bool,
    },
    /// `y` is the text baseline (SVG convention).
    Text {
        x: f32,
        y: f32,
        text: String,
        size: f32,
        fill: String,
        anchor: SceneAnchor,
        bold: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneDiagram {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub width: f32,
    pub height: f32,
    pub prims: Vec<ScenePrim>,
}


// ---------------------------------------------------------------------------
// Scene helpers + parsers (gitGraph / mindmap / journey / radar / treemap)
//
// Layout is estimated without a font engine: at 15px an ASCII glyph is
// ~7.5px and a wide (CJK / fullwidth) glyph ~15px, scaled linearly for
// other sizes. 20px margin on every side; light fills with darker
// strokes from the pie palette. Every parser returns `Err` (never
// panics) on input it cannot make sense of.
// ---------------------------------------------------------------------------

const SCENE_LIGHT: [&str; 10] = [
    "#dbe7f3", "#fdebd7", "#f9dedd", "#e0f0ef", "#e2f0dc", "#fbf3d5", "#efe3f0", "#ffe6ea",
    "#ece2d9", "#e8e8e6",
];

fn scene_dark(i: usize) -> &'static str {
    PIE_COLORS[i % PIE_COLORS.len()]
}

fn scene_light(i: usize) -> &'static str {
    SCENE_LIGHT[i % SCENE_LIGHT.len()]
}

/// Estimated text width at `size` px (ASCII 7.5px / wide 15px at 15px).
fn scene_measure(text: &str, size: f32) -> f32 {
    let unit = size / 15.0;
    text.chars()
        .map(|c| {
            let cp = c as u32;
            if cp >= 0x2E80 || (0xFF00..=0xFF60).contains(&cp) {
                15.0 * unit
            } else {
                7.5 * unit
            }
        })
        .sum()
}

fn scene_text(x: f32, y: f32, text: &str, size: f32, anchor: SceneAnchor, bold: bool) -> ScenePrim {
    ScenePrim::Text {
        x,
        y,
        text: text.to_string(),
        size,
        fill: "#111111".to_string(),
        anchor,
        bold,
    }
}

fn scene_rect(x: f32, y: f32, w: f32, h: f32, fill: &str, stroke: &str, rx: f32) -> ScenePrim {
    scene_rect_w(x, y, w, h, fill, stroke, rx, 1.5)
}

#[allow(clippy::too_many_arguments)]
fn scene_rect_w(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: &str,
    stroke: &str,
    rx: f32,
    stroke_width: f32,
) -> ScenePrim {
    ScenePrim::Rect {
        x,
        y,
        w,
        h,
        fill: fill.to_string(),
        stroke: stroke.to_string(),
        rx,
        stroke_width,
    }
}

fn scene_circle(cx: f32, cy: f32, r: f32, fill: &str, stroke: &str) -> ScenePrim {
    ScenePrim::Circle {
        cx,
        cy,
        r,
        fill: fill.to_string(),
        stroke: stroke.to_string(),
        stroke_width: 1.5,
    }
}

fn scene_polygon(points: Vec<(f32, f32)>, fill: &str, stroke: &str) -> ScenePrim {
    ScenePrim::Polygon {
        points,
        fill: fill.to_string(),
        stroke: stroke.to_string(),
        stroke_width: 1.5,
    }
}

fn scene_polygon_w(
    points: Vec<(f32, f32)>,
    fill: &str,
    stroke: &str,
    stroke_width: f32,
) -> ScenePrim {
    ScenePrim::Polygon {
        points,
        fill: fill.to_string(),
        stroke: stroke.to_string(),
        stroke_width,
    }
}

fn scene_line(x1: f32, y1: f32, x2: f32, y2: f32, stroke: &str, width: f32, dashed: bool) -> ScenePrim {
    ScenePrim::Line {
        x1,
        y1,
        x2,
        y2,
        stroke: stroke.to_string(),
        width,
        dashed,
    }
}

/// Dark-theme version of a scene colour: pale fills become dark
/// tints, near-black text/strokes become light, saturated palette
/// colours pass through. Idempotent (dark outputs are not keys),
/// so it can run both at parse time (GUI/PDF prims) and in
/// `scene_to_svg` (manually built scenes).
fn scene_dark_color(spec: &str) -> String {
    let mapped = match spec.to_ascii_lowercase().as_str() {
        "#ffffff" => "#26262b",
        "#f7f7f7" | "#f4f4f5" => "#2a2a2e",
        "#111111" => "#eeeeee",
        "#555555" => "#cccccc",
        "#888888" => "#aaaaaa",
        "#bbbbbb" | "#dddddd" => "#555555",
        "#dbe7f3" => "#2c3e50",
        "#fdebd7" => "#4a3826",
        "#f9dedd" => "#4a2c2e",
        "#e0f0ef" => "#27403e",
        "#e2f0dc" => "#2f4429",
        "#fbf3d5" => "#4a4226",
        "#efe3f0" => "#3d2f45",
        "#ffe6ea" => "#4a2f36",
        "#ece2d9" => "#40382f",
        "#e8e8e6" => "#333333",
        "#fff8dc" | "#fffde7" => "#3a3520",
        _ => return spec.to_string(),
    };
    mapped.to_string()
}

/// Remap every prim colour of a scene for a dark background, so
/// text that sat on pale fills (or directly on the background)
/// stays readable.
fn scene_apply_dark(prims: &mut [ScenePrim]) {
    for prim in prims {
        match prim {
            ScenePrim::Rect { fill, stroke, .. }
            | ScenePrim::Circle { fill, stroke, .. }
            | ScenePrim::Polygon { fill, stroke, .. } => {
                *fill = scene_dark_color(fill);
                *stroke = scene_dark_color(stroke);
            }
            ScenePrim::Line { stroke, .. } | ScenePrim::Polyline { stroke, .. } => {
                *stroke = scene_dark_color(stroke);
            }
            ScenePrim::Text { fill, .. } => {
                *fill = scene_dark_color(fill);
            }
        }
    }
}

/// Remap the default scene palette through `themeVariables`:
/// text, lines, borders and pale fills follow the variables.
/// Idempotent for the mapped defaults (a second pass finds no
/// default colours left unless a variable equals a default).
fn scene_apply_theme_vars(prims: &mut [ScenePrim], vars: &[(String, String)]) {
    let text = theme_var(vars, &["primaryTextColor", "textColor", "nodeTextColor"]);
    let line = theme_var(vars, &["lineColor"]);
    let border = theme_var(vars, &["primaryBorderColor", "nodeBorder"]);
    let primary = theme_var(vars, &["primaryColor", "mainBkg"]);
    let secondary = theme_var(vars, &["secondaryColor", "clusterBkg"]);
    let tertiary = theme_var(vars, &["tertiaryColor"]);
    let map_fill = |c: &mut String| {
        let lower = c.to_ascii_lowercase();
        let new = match lower.as_str() {
            "#111111" | "#333333" => text,
            "#ffffff" => primary,
            "#f7f7f7" | "#f4f4f5" | "#eeeeee" => secondary,
            "#fff8dc" | "#fffde7" => tertiary,
            _ => None,
        };
        if let Some(v) = new {
            *c = v.to_string();
        }
    };
    let map_stroke = |c: &mut String| {
        let lower = c.to_ascii_lowercase();
        let new = match lower.as_str() {
            "#555555" => line,
            "#888888" | "#bbbbbb" => border,
            _ => None,
        };
        if let Some(v) = new {
            *c = v.to_string();
        }
    };
    for p in prims {
        match p {
            ScenePrim::Rect { fill, stroke, .. }
            | ScenePrim::Circle { fill, stroke, .. }
            | ScenePrim::Polygon { fill, stroke, .. } => {
                map_fill(fill);
                map_stroke(stroke);
            }
            ScenePrim::Line { stroke, .. } | ScenePrim::Polyline { stroke, .. } => {
                map_stroke(stroke);
            }
            ScenePrim::Text { fill, .. } => {
                if let Some(v) = text {
                    if fill.eq_ignore_ascii_case("#111111")
                        || fill.eq_ignore_ascii_case("#333333")
                    {
                        *fill = v.to_string();
                    }
                }
            }
        }
    }
}

/// Header token of a line: `gitGraph LR:` -> `gitGraph`,
/// `radar-beta` -> `radar-beta`.
fn scene_header_token(line: &str) -> &str {
    let t = line.trim_start();
    let end = t
        .find(|c: char| c.is_whitespace() || c == ':')
        .unwrap_or(t.len());
    &t[..end]
}

fn scene_kind_of_header(line: &str) -> Option<DiagramKind> {
    match scene_header_token(line) {
        "gitGraph" => Some(DiagramKind::GitGraph),
        "mindmap" => Some(DiagramKind::Mindmap),
        "journey" => Some(DiagramKind::Journey),
        "radar-beta" | "radar" => Some(DiagramKind::Radar),
        "treemap-beta" | "treemap" => Some(DiagramKind::Treemap),
        "quadrantChart" => Some(DiagramKind::Quadrant),
        "xychart-beta" | "xychart" => Some(DiagramKind::XyChart),
        "sankey-beta" | "sankey" => Some(DiagramKind::Sankey),
        "timeline" => Some(DiagramKind::Timeline),
        "C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment" => {
            Some(DiagramKind::C4)
        }
        "block-beta" | "block" => Some(DiagramKind::Block),
        "packet-beta" | "packet" => Some(DiagramKind::Packet),
        "architecture-beta" | "architecture" => Some(DiagramKind::Architecture),
        "kanban" => Some(DiagramKind::Kanban),
        "requirementDiagram" => Some(DiagramKind::Requirement),
        "venn-beta" | "venn" => Some(DiagramKind::Venn),
        _ => None,
    }
}

/// Fallback scan used when the first meaningful line is not a header
/// (e.g. an `%%{init}%%` directive or frontmatter came first): any
/// line that is exactly a scene header (plus optional options).
fn scene_kind_in_source(src: &str) -> Option<DiagramKind> {
    for line in src.lines() {
        let t = strip_comment(line).trim();
        if t.is_empty() {
            continue;
        }
        if let Some(kind) = scene_kind_of_header(t) {
            return Some(kind);
        }
    }
    None
}

struct SceneLine {
    indent: usize,
    text: String,
}

/// Split scene source into (title, body lines): frontmatter
/// (`---` / `title: X` / `---`), the header line, `title X` lines and
/// accessibility directives are consumed here; comments are stripped.
/// Indentation is preserved (tab = 4 columns) for mindmap / treemap.
fn scene_input(src: &str, kind: DiagramKind) -> (Option<String>, Vec<SceneLine>, String) {
    let mut title: Option<String> = None;
    let mut lines: Vec<SceneLine> = Vec::new();
    let mut raw_lines: Vec<&str> = src.lines().collect();
    // Frontmatter block at the very top.
    let first_nonempty = raw_lines.iter().position(|l| !l.trim().is_empty());
    if let Some(start) = first_nonempty {
        if raw_lines[start].trim() == "---" {
            if let Some(end_rel) = raw_lines[start + 1..]
                .iter()
                .position(|l| l.trim() == "---")
            {
                for l in &raw_lines[start + 1..start + 1 + end_rel] {
                    if let Some(t) = l.trim().strip_prefix("title:") {
                        let t = clean_label(t);
                        if !t.is_empty() {
                            title = Some(t);
                        }
                    }
                }
                raw_lines = raw_lines[start + 1 + end_rel + 1..].to_vec();
            }
        }
    }
    let mut skipped_header = false;
    let mut header = String::new();
    for raw in raw_lines {
        let no_comment = strip_comment(raw);
        let text = no_comment.trim();
        if text.is_empty() {
            continue;
        }
        if !skipped_header && scene_kind_of_header(text) == Some(kind) {
            skipped_header = true;
            header = text.to_string();
            continue;
        }
        if text.starts_with("accTitle") || text.starts_with("accDescr") {
            continue;
        }
        if let Some(t) = text
            .strip_prefix("title ")
            .or_else(|| text.strip_prefix("title:"))
        {
            let t = clean_label(t);
            if !t.is_empty() {
                title = Some(t);
            }
            continue;
        }
        let mut indent = 0usize;
        for c in no_comment.chars() {
            match c {
                ' ' => indent += 1,
                '\t' => indent += 4 - (indent % 4),
                _ => break,
            }
        }
        lines.push(SceneLine {
            indent,
            text: text.to_string(),
        });
    }
    (title, lines, header)
}

/// Assemble a scene, reserving the 34px title band at the top when a
/// title is present (prims shift down; the renderer draws the title
/// centred at (`width / 2`, 36) in 16px bold).
fn finish_scene(
    title: Option<String>,
    width: f32,
    height: f32,
    mut prims: Vec<ScenePrim>,
) -> SceneDiagram {
    if title.is_some() {
        for p in &mut prims {
            match p {
                ScenePrim::Rect { y, .. } => *y += 34.0,
                ScenePrim::Line { y1, y2, .. } => {
                    *y1 += 34.0;
                    *y2 += 34.0;
                }
                ScenePrim::Circle { cy, .. } => *cy += 34.0,
                ScenePrim::Polygon { points, .. } | ScenePrim::Polyline { points, .. } => {
                    for pt in points.iter_mut() {
                        pt.1 += 34.0;
                    }
                }
                ScenePrim::Text { y, .. } => *y += 34.0,
            }
        }
        SceneDiagram {
            title,
            theme: None,
            theme_vars: Vec::new(),
            width,
            height: height + 34.0,
            prims,
        }
    } else {
        SceneDiagram {
            title,
            theme: None,
            theme_vars: Vec::new(),
            width,
            height,
            prims,
        }
    }
}

fn parse_scene(kind: DiagramKind, src: &str) -> Result<SceneDiagram, String> {
    let (title, lines, header) = scene_input(src, kind);
    match kind {
        DiagramKind::GitGraph => parse_git_graph(title, &lines, &header),
        DiagramKind::Mindmap => parse_mindmap(title, &lines),
        DiagramKind::Journey => parse_journey(title, &lines),
        DiagramKind::Radar => parse_radar(title, &lines),
        DiagramKind::Treemap => parse_treemap(title, &lines),
        DiagramKind::Quadrant => parse_quadrant(title, &lines),
        DiagramKind::XyChart => parse_xychart(title, &lines, &header),
        DiagramKind::Sankey => parse_sankey(title, &lines),
        DiagramKind::Timeline => parse_timeline(title, &lines),
        DiagramKind::C4 => parse_c4(title, &lines),
        DiagramKind::Block => parse_block_diagram(title, &lines),
        DiagramKind::Packet => parse_packet(title, &lines),
        DiagramKind::Architecture => parse_architecture(title, &lines),
        DiagramKind::Kanban => parse_kanban(title, &lines),
        DiagramKind::Requirement => parse_requirement(title, &lines),
        DiagramKind::Venn => parse_venn(title, &lines),
        _ => Err("not a scene diagram kind".to_string()),
    }
}

/// `id["Label"]` / `id[Label]` / `id` -> (id, label).
fn parse_id_label(s: &str) -> (String, String) {
    let s = s.trim();
    if let Some(open) = s.find('[') {
        if let Some(close) = s.rfind(']') {
            if close > open {
                let id = s[..open].trim().to_string();
                let label = clean_label(&s[open + 1..close]);
                if !label.is_empty() {
                    return (id, label);
                }
                return (id.clone(), id);
            }
        }
    }
    (s.to_string(), clean_label(s))
}

/// Split on `sep` at top level (not inside quotes or brackets).
fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.push(c);
            }
            '[' | '{' | '(' if !in_quote => {
                depth += 1;
                cur.push(c);
            }
            ']' | '}' | ')' if !in_quote => {
                depth -= 1;
                cur.push(c);
            }
            _ if c == sep && !in_quote && depth <= 0 => {
                parts.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts.into_iter().filter(|p| !p.is_empty()).collect()
}

// --- Indented tree shared by mindmap / treemap ------------------------------

struct IndentNode {
    label: String,
    value: Option<f64>,
    children: Vec<usize>,
}

/// Build an arena tree from (indent, label, value) items. A node's
/// parent is the nearest previous item with a smaller indent; extra
/// root-level items attach under the first root.
fn build_indent_arena(items: &[(usize, String, Option<f64>)]) -> Vec<IndentNode> {
    let mut arena: Vec<IndentNode> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new(); // (indent, arena idx)
    for (indent, label, value) in items {
        while let Some(&(top_indent, _)) = stack.last() {
            if top_indent >= *indent {
                stack.pop();
            } else {
                break;
            }
        }
        let idx = arena.len();
        arena.push(IndentNode {
            label: label.clone(),
            value: *value,
            children: Vec::new(),
        });
        let parent = match stack.last() {
            Some(&(_, p)) => Some(p),
            None if idx > 0 => Some(0),
            None => None,
        };
        if let Some(p) = parent {
            arena[p].children.push(idx);
        }
        stack.push((*indent, idx));
    }
    arena
}

// --- gitGraph ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum GitCommitKind {
    Normal,
    Highlight,
    Reverse,
}

struct GitCommit {
    branch: usize,
    id: Option<String>,
    tag: Option<String>,
    kind: GitCommitKind,
    parents: Vec<usize>,
    /// Cherry-pick source commit (drawn dashed).
    cherry_from: Option<usize>,
    /// `cherry-pick … parent: "X"`: the parent of a merge-commit
    /// source the pick is taken against (drawn dotted + labelled).
    cherry_parent: Option<usize>,
}

struct GitBranch {
    name: String,
    head: Option<usize>,
    /// `branch name order: N` lane position, when given.
    order: Option<i64>,
}

/// `id: "Alpha"` / `type: HIGHLIGHT` attribute value from a git line.
fn git_attr(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}:");
    let at = line.find(&needle)? + needle.len();
    let rest = line[at..].trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"').unwrap_or(quoted.len());
        Some(quoted[..end].to_string())
    } else {
        let token: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != ',')
            .collect();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }
}

fn git_commit_kind(line: &str) -> GitCommitKind {
    match git_attr(line, "type").as_deref() {
        Some("HIGHLIGHT") => GitCommitKind::Highlight,
        Some("REVERSE") => GitCommitKind::Reverse,
        _ => GitCommitKind::Normal,
    }
}

fn parse_git_graph(title: Option<String>, lines: &[SceneLine], header: &str) -> Result<SceneDiagram, String> {
    let mut branches: Vec<GitBranch> = vec![GitBranch {
        name: "main".to_string(),
        head: None,
        order: None,
    }];
    let mut current = 0usize;
    let mut commits: Vec<GitCommit> = Vec::new();
    let branch_index = |branches: &[GitBranch], name: &str| {
        branches.iter().position(|b| b.name == name)
    };
    for line in lines {
        let text = line.text.as_str();
        let cmd = scene_header_token(text);
        let rest = text[cmd.len()..].trim();
        match cmd {
            "commit" => {
                let parent = branches[current].head;
                commits.push(GitCommit {
                    branch: current,
                    id: git_attr(text, "id"),
                    tag: git_attr(text, "tag"),
                    kind: git_commit_kind(text),
                    parents: parent.into_iter().collect(),
                    cherry_from: None,
                    cherry_parent: None,
                });
                branches[current].head = Some(commits.len() - 1);
            }
            "branch" => {
                let name = clean_label(rest.split_whitespace().next().unwrap_or(""));
                if name.is_empty() {
                    return Err("gitGraph branch without a name".to_string());
                }
                let order = git_attr(text, "order").and_then(|v| v.parse::<i64>().ok());
                match branch_index(&branches, &name) {
                    Some(i) => {
                        if order.is_some() {
                            branches[i].order = order;
                        }
                        current = i;
                    }
                    None => {
                        branches.push(GitBranch {
                            name,
                            head: branches[current].head,
                            order,
                        });
                        current = branches.len() - 1;
                    }
                }
            }
            "checkout" | "switch" => {
                let name = clean_label(rest.split_whitespace().next().unwrap_or(""));
                match branch_index(&branches, &name) {
                    Some(i) => current = i,
                    None => return Err(format!("gitGraph checkout of unknown branch '{name}'")),
                }
            }
            "merge" => {
                let name = clean_label(rest.split_whitespace().next().unwrap_or(""));
                let other = match branch_index(&branches, &name) {
                    Some(i) => i,
                    None => return Err(format!("gitGraph merge of unknown branch '{name}'")),
                };
                let other_head = branches[other]
                    .head
                    .ok_or_else(|| format!("gitGraph merge of empty branch '{name}'"))?;
                let mut parents: Vec<usize> = branches[current].head.into_iter().collect();
                if !parents.contains(&other_head) {
                    parents.push(other_head);
                }
                commits.push(GitCommit {
                    branch: current,
                    id: git_attr(text, "id").or_else(|| Some(format!("merge {name}"))),
                    tag: git_attr(text, "tag"),
                    kind: git_commit_kind(text),
                    parents,
                    cherry_from: None,
                    cherry_parent: None,
                });
                branches[current].head = Some(commits.len() - 1);
            }
            "cherry-pick" => {
                let id = git_attr(text, "id")
                    .ok_or_else(|| "gitGraph cherry-pick without id".to_string())?;
                let source = commits
                    .iter()
                    .position(|c| c.id.as_deref() == Some(id.as_str()))
                    .ok_or_else(|| format!("gitGraph cherry-pick of unknown commit '{id}'"))?;
                // Unknown parent degrades to a plain cherry-pick
                // (no parent link drawn) instead of failing the
                // whole diagram, matching the tolerant口径 of the
                // other new diagram types.
                let cherry_parent = git_attr(text, "parent").and_then(|pid| {
                    commits
                        .iter()
                        .position(|c| c.id.as_deref() == Some(pid.as_str()))
                });
                let parent = branches[current].head;
                commits.push(GitCommit {
                    branch: current,
                    id: Some(format!("cherry-pick {id}")),
                    tag: git_attr(text, "tag"),
                    kind: git_commit_kind(text),
                    parents: parent.into_iter().collect(),
                    cherry_from: Some(source),
                    cherry_parent,
                });
                branches[current].head = Some(commits.len() - 1);
            }
            _ => return Err(format!("unsupported gitGraph command '{cmd}'")),
        }
    }
    if commits.is_empty() {
        return Err("gitGraph contains no commits".to_string());
    }
    // Layout: one lane per branch (lane position from `order:` when
    // given, else creation order), commits in creation order along
    // the direction from the header (`gitGraph LR:` default, `TB`
    // top-to-bottom, `BT` bottom-to-top).
    let dir = header
        .split(|c: char| c.is_whitespace() || c == ':')
        .nth(1)
        .unwrap_or("")
        .to_ascii_uppercase();
    let vertical = dir == "TB" || dir == "BT";
    let reverse = dir == "BT";
    let mut lane_of_branch: Vec<usize> = vec![0; branches.len()];
    {
        let mut order_idx: Vec<usize> = (0..branches.len()).collect();
        order_idx.sort_by_key(|&i| match branches[i].order {
            Some(o) => o * 2 - 1,
            None => i as i64 * 2,
        });
        for (lane, &b) in order_idx.iter().enumerate() {
            lane_of_branch[b] = lane;
        }
    }
    let label_of = |i: usize| -> String {
        commits[i]
            .id
            .clone()
            .unwrap_or_else(|| format!("c{}", i + 1))
    };
    let branch_label_w = branches
        .iter()
        .map(|b| scene_measure(&b.name, 13.0))
        .fold(0.0f32, f32::max)
        + 16.0;
    let label_w = commits
        .iter()
        .enumerate()
        .map(|(i, _)| scene_measure(&label_of(i), 12.0))
        .fold(0.0f32, f32::max);
    // `along` = coordinate in commit order, `lane_pos` = lane offset.
    let step = if vertical {
        58.0
    } else {
        (label_w + 28.0).clamp(76.0, 200.0)
    };
    let lane_step = if vertical {
        (branch_label_w.max(label_w + 40.0)).clamp(110.0, 260.0)
    } else {
        58.0
    };
    let along0 = if vertical {
        64.0
    } else {
        MARGIN + branch_label_w + 10.0
    };
    let along = |i: usize| along0 + i as f32 * step + step / 2.0;
    let along_total = along0 + commits.len() as f32 * step + MARGIN;
    let lane_pos = |branch: usize| {
        if vertical {
            MARGIN + lane_step / 2.0 + lane_of_branch[branch] as f32 * lane_step
        } else {
            48.0 + lane_of_branch[branch] as f32 * lane_step
        }
    };
    let pos = |i: usize, branch: usize| -> (f32, f32) {
        let a = if reverse {
            along_total - along(i)
        } else {
            along(i)
        };
        if vertical {
            (lane_pos(branch), a)
        } else {
            (a, lane_pos(branch))
        }
    };
    let (width, height) = if vertical {
        (
            MARGIN * 2.0 + branches.len() as f32 * lane_step,
            along_total + 20.0,
        )
    } else {
        (
            along_total,
            48.0 + (branches.len() - 1) as f32 * lane_step + 46.0,
        )
    };
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Lane lines + branch names.
    for (bi, branch) in branches.iter().enumerate() {
        let own: Vec<usize> = commits
            .iter()
            .enumerate()
            .filter(|(_, c)| c.branch == bi)
            .map(|(i, _)| i)
            .collect();
        let (start_i, end_i) = match (own.first(), branch.head) {
            (Some(&first), Some(head)) => {
                let fork = commits[first].parents.first().copied().unwrap_or(first);
                (fork.min(first), head)
            }
            (None, Some(head)) => (head, head),
            _ => (0, 0),
        };
        let (x1, y1) = pos(start_i, bi);
        let (x2, y2) = pos(end_i, bi);
        let (x2, y2) = if own.is_empty() {
            if vertical {
                (x2, y2 + step / 2.0)
            } else {
                (x2 + step / 2.0, y2)
            }
        } else {
            (x2, y2)
        };
        prims.push(scene_line(x1, y1, x2, y2, scene_dark(bi), 3.0, false));
        let mut name = if vertical {
            scene_text(
                lane_pos(bi),
                36.0,
                &branch.name,
                13.0,
                SceneAnchor::Middle,
                true,
            )
        } else {
            scene_text(
                MARGIN,
                lane_pos(bi) + 5.0,
                &branch.name,
                13.0,
                SceneAnchor::Start,
                true,
            )
        };
        if let ScenePrim::Text { fill, .. } = &mut name {
            *fill = scene_dark(bi).to_string();
        }
        prims.push(name);
    }
    // Parent edges.
    for (i, c) in commits.iter().enumerate() {
        let (x, y) = pos(i, c.branch);
        for &p in &c.parents {
            let (px, py) = pos(p, commits[p].branch);
            prims.push(scene_line(px, py, x, y, scene_dark(c.branch), 2.0, false));
        }
        if let Some(src) = c.cherry_from {
            let (sx, sy) = pos(src, commits[src].branch);
            prims.push(scene_line(sx, sy, x, y, "#888888", 1.5, true));
        }
        if let Some(parent) = c.cherry_parent {
            let (px, py) = pos(parent, commits[parent].branch);
            prims.push(scene_line(px, py, x, y, "#bbbbbb", 1.5, true));
            let plabel = format!("parent: {}", label_of(parent));
            let mut t = scene_text(
                (px + x) / 2.0,
                (py + y) / 2.0 - 6.0,
                &plabel,
                11.0,
                SceneAnchor::Middle,
                false,
            );
            if let ScenePrim::Text { fill, .. } = &mut t {
                *fill = "#555555".to_string();
            }
            prims.push(t);
        }
    }
    // Commit dots, labels, tags.
    for (i, c) in commits.iter().enumerate() {
        let (x, y) = pos(i, c.branch);
        let (r, fill, stroke) = match c.kind {
            GitCommitKind::Normal => (8.0, scene_light(c.branch), scene_dark(c.branch)),
            GitCommitKind::Highlight => (10.0, "#f9dedd", "#e15759"),
            GitCommitKind::Reverse => (8.0, "#ffffff", scene_dark(c.branch)),
        };
        prims.push(ScenePrim::Circle {
            cx: x,
            cy: y,
            r,
            fill: fill.to_string(),
            stroke: stroke.to_string(),
            stroke_width: if c.kind == GitCommitKind::Highlight {
                2.5
            } else {
                1.5
            },
        });
        if c.kind == GitCommitKind::Reverse {
            prims.push(scene_line(x - 5.0, y - 5.0, x + 5.0, y + 5.0, stroke, 2.0, false));
            prims.push(scene_line(x - 5.0, y + 5.0, x + 5.0, y - 5.0, stroke, 2.0, false));
        }
        if vertical {
            prims.push(scene_text(
                x + 16.0,
                y + 4.0,
                &label_of(i),
                12.0,
                SceneAnchor::Start,
                false,
            ));
        } else {
            prims.push(scene_text(
                x,
                y + 26.0,
                &label_of(i),
                12.0,
                SceneAnchor::Middle,
                false,
            ));
        }
        if let Some(tag) = &c.tag {
            let mut t = if vertical {
                scene_text(x - 16.0, y + 4.0, tag, 11.0, SceneAnchor::End, true)
            } else {
                scene_text(x, y - 16.0, tag, 11.0, SceneAnchor::Middle, true)
            };
            if let ScenePrim::Text { fill, .. } = &mut t {
                *fill = "#555555".to_string();
            }
            prims.push(t);
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

// --- mindmap ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MindShape {
    Default,
    Square,
    Rounded,
    Circle,
    Bang,
    Cloud,
    Hexagon,
}

/// Parse a mindmap node line into (label, shape, icon).
/// Shapes: `id[Square]`, `id(Rounded)`, `id((Circle))`, `id))Bang((`,
/// `id)Cloud(`, `id{{Hexagon}}`, or plain text. `:::class` suffixes
/// are stripped; `::icon(fa fa-book)` (inline or, handled by the
/// caller, on its own line) is recorded as the icon and never
/// replaces the label.
fn mindmap_parse(raw: &str) -> (String, MindShape, Option<String>) {
    let mut s = raw.trim().to_string();
    let mut icon: Option<String> = None;
    if let Some(at) = s.find("::icon") {
        let rest = &s[at + "::icon".len()..];
        if let Some(open) = rest.find('(') {
            if let Some(close) = rest.rfind(')') {
                if close > open {
                    let name = rest[open + 1..close].trim().to_string();
                    if !name.is_empty() {
                        icon = Some(name);
                    }
                }
            }
        }
        s = s[..at].trim().to_string();
    }
    let s = s.split(":::").next().unwrap_or("").trim().to_string();
    // Bang `id))Label((` must be checked before Circle `id((Label))`,
    // but only when the `))` really comes first.
    let bang = match (s.find("))"), s.rfind("((")) {
        (Some(o), Some(c)) if c > o + 2 => Some(s[o + 2..c].to_string()),
        _ => None,
    };
    let (text, shape) = if let Some(label) = bang {
        (label, MindShape::Bang)
    } else if let (Some(o), Some(c)) = (s.find("(("), s.rfind("))")) {
        if c > o + 2 {
            (s[o + 2..c].to_string(), MindShape::Circle)
        } else {
            (s.clone(), MindShape::Default)
        }
    } else if let (Some(o), Some(c)) = (s.find("{{"), s.rfind("}}")) {
        if c > o + 2 {
            (s[o + 2..c].to_string(), MindShape::Hexagon)
        } else {
            (s.clone(), MindShape::Default)
        }
    } else if let (Some(o), Some(c)) = (s.find('['), s.rfind(']')) {
        if c > o + 1 {
            (s[o + 1..c].to_string(), MindShape::Square)
        } else {
            (s.clone(), MindShape::Default)
        }
    } else if s.ends_with('(') {
        match (s.find(')'), s.rfind('(')) {
            (Some(o), Some(c)) if c > o + 1 => {
                (s[o + 1..c].to_string(), MindShape::Cloud)
            }
            _ => (s.clone(), MindShape::Default),
        }
    } else if let (Some(o), Some(c)) = (s.find('('), s.rfind(')')) {
        if c > o + 1 {
            (s[o + 1..c].to_string(), MindShape::Rounded)
        } else {
            (s.clone(), MindShape::Default)
        }
    } else {
        (s.clone(), MindShape::Default)
    };
    let label = clean_label(&text)
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace('\n', " ");
    (label, shape, icon)
}

/// Map common FontAwesome / architecture icon names to a text
/// glyph that ordinary fonts carry (v19). `None` keeps the
/// honest small-name rendering.
fn icon_glyph(icon: &str) -> Option<&'static str> {
    let name = icon
        .split_whitespace()
        .last()
        .unwrap_or(icon)
        .trim()
        .trim_start_matches("fa-")
        .trim_start_matches("fa_")
        .to_ascii_lowercase();
    Some(match name.as_str() {
        "book" | "book-open" => "▤",
        "star" => "★",
        "heart" => "♥",
        "flag" => "⚑",
        "cog" | "gear" | "gears" | "settings" => "⚙",
        "envelope" | "mail" => "✉",
        "phone" => "☎",
        "warning" | "exclamation-triangle" | "triangle-exclamation" => "⚠",
        "check" | "check-circle" | "circle-check" => "✓",
        "times" | "xmark" | "circle-xmark" => "✗",
        "music" => "♪",
        "sun" => "☀",
        "cloud" => "☁",
        "bolt" | "lightning" => "⚡",
        "plane" => "✈",
        "home" | "house" => "⌂",
        "lock" => "⚿",
        "user" | "person" => "☺",
        "users" | "people" => "☺☺",
        "database" | "db" => "⛁",
        "server" => "▦",
        "disk" | "hdd" | "hard-drive" => "▭",
        "internet" | "globe" | "web" => "◎",
        "calendar" => "▦",
        "clock" | "time" => "◷",
        "search" | "magnifying-glass" => "⌕",
        "lightbulb" | "idea" => "☼",
        "rocket" => "➤",
        "code" => "</>",
        "file" | "document" => "▢",
        "folder" => "▭",
        "image" | "photo" => "▣",
        "chart" | "chart-line" | "chart-bar" => "↗",
        "money" | "dollar" | "coins" => "$",
        _ => return None,
    })
}

fn parse_mindmap(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut items: Vec<(usize, String, Option<f64>)> = Vec::new();
    let mut shapes: Vec<MindShape> = Vec::new();
    let mut icons: Vec<Option<String>> = Vec::new();
    for line in lines {
        let text = line.text.trim();
        // Standalone icon line: attaches to the previous node.
        if let Some(rest) = text.strip_prefix("::icon") {
            if let (Some(open), Some(close)) = (rest.find('('), rest.rfind(')')) {
                if close > open {
                    if let Some(last) = icons.last_mut() {
                        *last = Some(rest[open + 1..close].trim().to_string());
                    }
                }
            }
            continue;
        }
        let (label, shape, icon) = mindmap_parse(text);
        if label.is_empty() {
            continue;
        }
        items.push((line.indent, label, None));
        shapes.push(shape);
        icons.push(icon);
    }
    if items.is_empty() {
        return Err("mindmap contains no nodes".to_string());
    }
    let arena = build_indent_arena(&items);
    // Depth of every node (root = 0).
    let mut depth = vec![0usize; arena.len()];
    let mut order: Vec<usize> = vec![0];
    let mut cursor = 0;
    while cursor < order.len() {
        let idx = order[cursor];
        cursor += 1;
        for &child in &arena[idx].children {
            depth[child] = depth[idx] + 1;
            order.push(child);
        }
    }
    let max_depth = depth.iter().copied().max().unwrap_or(0);
    let node_w = |idx: usize| {
        let extra = match shapes[idx] {
            MindShape::Circle | MindShape::Hexagon | MindShape::Bang => 44.0,
            _ => 28.0,
        };
        let icon_extra = if icons[idx].as_deref().and_then(icon_glyph).is_some() {
            22.0
        } else {
            0.0
        };
        (scene_measure(&arena[idx].label, 14.0) + extra + icon_extra).clamp(64.0, 340.0)
    };
    let mut col_w = vec![0.0f32; max_depth + 1];
    for idx in 0..arena.len() {
        col_w[depth[idx]] = col_w[depth[idx]].max(node_w(idx));
    }
    let mut col_x = vec![0.0f32; max_depth + 1];
    let mut x = MARGIN;
    for d in 0..=max_depth {
        col_x[d] = x;
        x += col_w[d] + 52.0;
    }
    let width = x - 52.0 + MARGIN;
    // Leaf rows; internal nodes centre on their children.
    fn place(
        arena: &[IndentNode],
        idx: usize,
        next_leaf: &mut f32,
        centres: &mut [f32],
    ) -> f32 {
        if arena[idx].children.is_empty() {
            let y = *next_leaf;
            *next_leaf += 54.0;
            centres[idx] = y;
            y
        } else {
            let mut first = f32::MAX;
            let mut last = f32::MIN;
            for &child in &arena[idx].children {
                let y = place(arena, child, next_leaf, centres);
                first = first.min(y);
                last = last.max(y);
            }
            let y = (first + last) / 2.0;
            centres[idx] = y;
            y
        }
    }
    let mut centres = vec![0.0f32; arena.len()];
    let mut next_leaf = MARGIN + 27.0;
    place(&arena, 0, &mut next_leaf, &mut centres);
    let height = next_leaf - 54.0 + 27.0 + MARGIN;
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Edges first, then boxes.
    for idx in 0..arena.len() {
        for &child in &arena[idx].children {
            let x1 = col_x[depth[idx]] + node_w(idx);
            let x2 = col_x[depth[child]];
            let mid = (x1 + x2) / 2.0;
            prims.push(ScenePrim::Polyline {
                points: vec![
                    (x1, centres[idx]),
                    (mid, centres[idx]),
                    (mid, centres[child]),
                    (x2, centres[child]),
                ],
                stroke: "#888888".to_string(),
                width: 1.5,
                dashed: false,
            });
        }
    }
    for idx in 0..arena.len() {
        let w = node_w(idx);
        let bx = col_x[depth[idx]];
        let cy = centres[idx];
        let by = cy - 19.0;
        let fill = scene_light(depth[idx]);
        let stroke = scene_dark(depth[idx]);
        match shapes[idx] {
            MindShape::Square => {
                prims.push(scene_rect_w(bx, by, w, 38.0, fill, stroke, 0.0, 2.0));
            }
            MindShape::Rounded => {
                prims.push(scene_rect(bx, by, w, 38.0, fill, stroke, 19.0));
            }
            MindShape::Circle => {
                // Ellipse as a polygon (Scene has no ellipse prim).
                let pts: Vec<(f32, f32)> = (0..28)
                    .map(|i| {
                        let a = i as f32 * std::f32::consts::TAU / 28.0;
                        (bx + w / 2.0 + (w / 2.0) * a.cos(), cy + 23.0 * a.sin())
                    })
                    .collect();
                prims.push(scene_polygon_w(pts, fill, stroke, 2.0));
            }
            MindShape::Hexagon => {
                let inset = 16.0f32.min(w / 4.0);
                let pts = vec![
                    (bx + inset, by),
                    (bx + w - inset, by),
                    (bx + w, cy),
                    (bx + w - inset, by + 38.0),
                    (bx + inset, by + 38.0),
                    (bx, cy),
                ];
                prims.push(scene_polygon_w(pts, fill, stroke, 2.0));
            }
            MindShape::Bang => {
                // Starburst around the label box.
                let mut pts = Vec::new();
                let spikes = 12;
                for i in 0..spikes * 2 {
                    let a = i as f32 * std::f32::consts::TAU / (spikes * 2) as f32;
                    let f = if i % 2 == 0 { 1.0 } else { 0.82 };
                    pts.push((
                        bx + w / 2.0 + (w / 2.0 + 6.0) * f * a.cos(),
                        cy + 25.0 * f * a.sin(),
                    ));
                }
                prims.push(scene_polygon_w(pts, fill, stroke, 2.0));
            }
            MindShape::Cloud => {
                // Overlapping filled bumps over a body rect; the
                // bump strokes use the fill colour so no interior
                // arcs show.
                prims.push(scene_rect(bx, by + 6.0, w, 30.0, fill, stroke, 15.0));
                let bumps = ((w / 34.0).ceil() as usize).clamp(2, 6);
                for i in 0..bumps {
                    let cx = bx + w * (i as f32 + 0.5) / bumps as f32;
                    prims.push(ScenePrim::Circle {
                        cx,
                        cy: by + 10.0,
                        r: 13.0,
                        fill: fill.to_string(),
                        stroke: fill.to_string(),
                        stroke_width: 1.5,
                    });
                }
            }
            MindShape::Default => {
                prims.push(scene_rect(bx, by, w, 38.0, fill, stroke, 10.0));
            }
        }
        let glyph = icons[idx].as_deref().and_then(icon_glyph);
        prims.push(scene_text(
            bx + w / 2.0 + if glyph.is_some() { 11.0 } else { 0.0 },
            cy + 5.0,
            &arena[idx].label,
            14.0,
            SceneAnchor::Middle,
            depth[idx] == 0,
        ));
        if let Some(icon) = &icons[idx] {
            if let Some(g) = glyph {
                // Known icon: a real glyph inside the node, left
                // of the label (v19; was small name text above).
                let mut t = scene_text(bx + 17.0, cy + 6.0, g, 16.0, SceneAnchor::Middle, false);
                if let ScenePrim::Text { fill, .. } = &mut t {
                    *fill = stroke.to_string();
                }
                prims.push(t);
            } else {
                // Unknown icon name: small text above the node's
                // right edge (no icon font is bundled, so the
                // name itself is the honest rendering).
                let mut t = scene_text(
                    bx + w,
                    by - 4.0,
                    icon,
                    10.0,
                    SceneAnchor::End,
                    false,
                );
                if let ScenePrim::Text { fill, .. } = &mut t {
                    *fill = stroke.to_string();
                }
                prims.push(t);
            }
        }
    }
    Ok(finish_scene(title, width, height.max(78.0), prims))
}

// --- journey ----------------------------------------------------------------

fn parse_journey(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    // (section name, tasks) with task = (name, raw score, roles).
    // The score is kept unclamped so an out-of-range value can be
    // shown as written (with a warning) instead of silently clamped.
    let mut sections: Vec<(String, Vec<(String, f32, Vec<String>)>)> = Vec::new();
    for line in lines {
        let text = line.text.as_str();
        if let Some(name) = text.strip_prefix("section ") {
            sections.push((name.trim().to_string(), Vec::new()));
            continue;
        }
        // `Task: name with colon: 4: Role A, Role B` — the score is
        // the numeric colon-segment; the name is everything before
        // it, the roles everything after. Prefer the first numeric
        // segment in the valid 0..=5 range (so `Phase 10: review: 4`
        // still finds 4), else the first numeric segment at all
        // (an out-of-range score like 7 or -1).
        let parts: Vec<&str> = text.split(':').collect();
        let numeric = |seg: &str| -> Option<f32> {
            let t = seg.trim();
            // Canonical number only (`00` from a `10:00` time in the
            // name is not a score).
            let body = t.strip_prefix('-').unwrap_or(t);
            if body.len() > 1 && body.starts_with('0') && !body.starts_with("0.") {
                return None;
            }
            if t.is_empty()
                || !t
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
            {
                return None;
            }
            // A several-hundred-digit score parses to inf: clamp
            // to a large finite value so geometry/labels stay sane
            // (still shown out-of-range in red, like 7 or -1).
            t.parse::<f32>()
                .ok()
                .map(|v| if v.is_finite() { v } else if v > 0.0 { 1e6 } else { -1e6 })
        };
        let mut score_at: Option<usize> = None;
        for (i, seg) in parts.iter().enumerate().skip(1) {
            if let Some(v) = numeric(seg) {
                if (0.0..=5.0).contains(&v) {
                    score_at = Some(i);
                    break;
                }
                if score_at.is_none() {
                    score_at = Some(i);
                }
            }
        }
        let Some(score_at) = score_at else {
            return Err(format!("journey task has no numeric score: '{text}'"));
        };
        let name = clean_label(&parts[..score_at].join(":"));
        if name.is_empty() {
            return Err("journey task without a name".to_string());
        }
        let score = numeric(parts[score_at]).unwrap_or(0.0);
        let roles: Vec<String> = if score_at + 1 < parts.len() {
            parts[score_at + 1..]
                .join(":")
                .split(',')
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        if sections.is_empty() {
            sections.push((String::new(), Vec::new()));
        }
        sections.last_mut().unwrap().1.push((name, score, roles));
    }
    let tasks: Vec<&(String, f32, Vec<String>)> =
        sections.iter().flat_map(|(_, ts)| ts.iter()).collect();
    if tasks.is_empty() {
        return Err("journey contains no tasks".to_string());
    }
    // One colour per role, by first appearance.
    let mut role_color: Vec<String> = Vec::new();
    for (_, _, roles) in &tasks {
        for r in roles {
            if !role_color.contains(r) {
                role_color.push(r.clone());
            }
        }
    }
    let role_idx = |r: &str| role_color.iter().position(|x| x == r).unwrap_or(0);
    let roles_w = |roles: &[String]| -> f32 {
        roles
            .iter()
            .map(|r| scene_measure(r, 12.0) + 18.0)
            .sum::<f32>()
            .max(0.0)
    };
    let step = (tasks
        .iter()
        .map(|(name, _, roles)| scene_measure(name, 13.0).max(roles_w(roles)))
        .fold(0.0f32, f32::max)
        + 24.0)
        .clamp(118.0, 280.0);
    let plot_x0 = MARGIN + 34.0;
    let width = plot_x0 + tasks.len() as f32 * step + MARGIN;
    let band_y = MARGIN;
    let plot_top = band_y + 48.0; // score 5 line
    let score_y = |score: f32| plot_top + (5.0 - score.clamp(0.0, 5.0)) * 34.0;
    let label_y = score_y(0.0) + 26.0;
    // Legend row for roles, when any.
    let legend_h = if role_color.is_empty() { 0.0 } else { 26.0 };
    let height = label_y + 38.0 + legend_h;
    let task_x = |i: usize| plot_x0 + i as f32 * step + step / 2.0;
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Section bands.
    let mut start = 0usize;
    for (si, (name, ts)) in sections.iter().enumerate() {
        if !ts.is_empty() && !name.is_empty() {
            let bx = plot_x0 + start as f32 * step + 4.0;
            let bw = ts.len() as f32 * step - 8.0;
            prims.push(scene_rect(bx, band_y, bw, 30.0, scene_light(si), scene_dark(si), 6.0));
            prims.push(scene_text(
                bx + bw / 2.0,
                band_y + 20.0,
                name,
                13.0,
                SceneAnchor::Middle,
                true,
            ));
        }
        start += ts.len();
    }
    // Score gridlines 1..=5.
    for score in 1..=5 {
        let y = score_y(score as f32);
        prims.push(scene_line(plot_x0, y, width - MARGIN, y, "#dddddd", 1.0, false));
        let mut t = scene_text(
            plot_x0 - 8.0,
            y + 4.0,
            &score.to_string(),
            12.0,
            SceneAnchor::End,
            false,
        );
        if let ScenePrim::Text { fill, .. } = &mut t {
            *fill = "#555555".to_string();
        }
        prims.push(t);
    }
    // Score polyline + points.
    let points: Vec<(f32, f32)> = tasks
        .iter()
        .enumerate()
        .map(|(i, (_, score, _))| (task_x(i), score_y(*score)))
        .collect();
    if points.len() > 1 {
        prims.push(ScenePrim::Polyline {
            points: points.clone(),
            stroke: scene_dark(0).to_string(),
            width: 2.5,
            dashed: false,
        });
    }
    for (i, (name, score, roles)) in tasks.iter().enumerate() {
        let (x, y) = points[i];
        let out_of_range = !(0.0..=5.0).contains(score);
        // Point colour: first role's colour when the task has roles.
        let ci = roles.first().map(|r| role_idx(r)).unwrap_or(0);
        prims.push(ScenePrim::Circle {
            cx: x,
            cy: y,
            r: 7.0,
            fill: scene_light(ci).to_string(),
            stroke: if out_of_range {
                "#d1242f".to_string()
            } else {
                scene_dark(ci).to_string()
            },
            stroke_width: if out_of_range { 2.5 } else { 1.5 },
        });
        let score_text = if (score.fract()).abs() < 0.01 {
            format!("{}", *score as i64)
        } else {
            format!("{score:.1}")
        };
        let mut st = scene_text(x, y - 14.0, &score_text, 12.0, SceneAnchor::Middle, true);
        if out_of_range {
            if let ScenePrim::Text { fill, .. } = &mut st {
                *fill = "#d1242f".to_string();
            }
        }
        prims.push(st);
        if out_of_range {
            let mut warn = scene_text(
                x,
                y + 22.0,
                "(score out of 0-5 range)",
                10.0,
                SceneAnchor::Middle,
                false,
            );
            if let ScenePrim::Text { fill, .. } = &mut warn {
                *fill = "#d1242f".to_string();
            }
            prims.push(warn);
        }
        prims.push(scene_text(x, label_y, name, 13.0, SceneAnchor::Middle, false));
        // Role chips: coloured dot + name, centred as a row.
        if !roles.is_empty() {
            let total = roles_w(roles);
            let mut rx = x - total / 2.0;
            for role in roles {
                let ri = role_idx(role);
                prims.push(scene_circle(
                    rx + 5.0,
                    label_y + 14.0,
                    5.0,
                    scene_light(ri),
                    scene_dark(ri),
                ));
                let mut t = scene_text(
                    rx + 14.0,
                    label_y + 18.0,
                    role,
                    12.0,
                    SceneAnchor::Start,
                    false,
                );
                if let ScenePrim::Text { fill, .. } = &mut t {
                    *fill = scene_dark(ri).to_string();
                }
                prims.push(t);
                rx += scene_measure(role, 12.0) + 18.0;
            }
        }
    }
    // Role legend.
    if !role_color.is_empty() {
        let ly = label_y + 44.0;
        let mut lx = plot_x0;
        for (ri, role) in role_color.iter().enumerate() {
            prims.push(scene_circle(lx + 5.0, ly - 4.0, 5.0, scene_light(ri), scene_dark(ri)));
            let mut t = scene_text(lx + 14.0, ly, role, 12.0, SceneAnchor::Start, false);
            if let ScenePrim::Text { fill, .. } = &mut t {
                *fill = scene_dark(ri).to_string();
            }
            prims.push(t);
            lx += scene_measure(role, 12.0) + 30.0;
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

// --- radar-beta -------------------------------------------------------------

fn parse_radar(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut axes: Vec<(String, String)> = Vec::new();
    let mut curves: Vec<(String, Vec<f32>)> = Vec::new();
    let mut max_v: Option<f32> = None;
    let mut min_v: f32 = 0.0;
    let mut ticks: usize = 4;
    let mut graticule_circle = false;
    let mut show_legend = true;
    for line in lines {
        let text = line.text.as_str();
        if let Some(rest) = text.strip_prefix("axis ") {
            for entry in split_top_level(rest, ',') {
                axes.push(parse_id_label(&entry));
            }
        } else if let Some(rest) = text.strip_prefix("curve ") {
            let open = rest
                .find('{')
                .ok_or_else(|| format!("radar curve without values: '{text}'"))?;
            let close = rest
                .rfind('}')
                .ok_or_else(|| format!("radar curve without values: '{text}'"))?;
            if close <= open {
                return Err(format!("radar curve without values: '{text}'"));
            }
            let (_, label) = parse_id_label(&rest[..open]);
            let mut values: Vec<f32> = Vec::new();
            for v in rest[open + 1..close].split(',') {
                let v = v.trim().trim_end_matches('%');
                if v.is_empty() {
                    continue;
                }
                values.push(
                    v.parse::<f32>()
                        .map_err(|_| format!("radar curve value '{v}' is not a number"))?,
                );
            }
            curves.push((label, values));
        } else if let Some(rest) = text.strip_prefix("max ") {
            max_v = rest.trim().parse::<f32>().ok();
        } else if let Some(rest) = text.strip_prefix("min ") {
            min_v = rest.trim().parse::<f32>().unwrap_or(0.0);
        } else if let Some(rest) = text.strip_prefix("ticks ") {
            ticks = rest.trim().parse::<usize>().unwrap_or(4).clamp(1, 10);
        } else if let Some(rest) = text.strip_prefix("graticule ") {
            graticule_circle = rest.trim().eq_ignore_ascii_case("circle");
        } else if let Some(rest) = text.strip_prefix("showLegend ") {
            show_legend = !rest.trim().eq_ignore_ascii_case("false");
        }
        // Unknown option lines are ignored.
    }
    if axes.len() < 3 {
        return Err("radar chart needs at least 3 axes".to_string());
    }
    if curves.is_empty() {
        return Err("radar chart contains no curves".to_string());
    }
    for (label, values) in &curves {
        if values.len() != axes.len() {
            return Err(format!(
                "radar curve '{label}' has {} values for {} axes",
                values.len(),
                axes.len()
            ));
        }
    }
    let data_max = curves
        .iter()
        .flat_map(|(_, vs)| vs.iter().copied())
        .fold(f32::MIN, f32::max);
    let max_v = max_v.unwrap_or_else(|| data_max.max(min_v + 1.0));
    if max_v <= min_v {
        return Err("radar max must be greater than min".to_string());
    }
    let r = 150.0f32;
    let pad = 92.0f32;
    let cx = MARGIN + pad + r;
    let cy = MARGIN + 48.0 + r;
    let legend_w = if show_legend {
        curves
            .iter()
            .map(|(label, _)| scene_measure(label, 13.0))
            .fold(0.0f32, f32::max)
            + 30.0
    } else {
        0.0
    };
    let width = cx + r + pad + if show_legend { legend_w + 10.0 } else { 0.0 } + MARGIN;
    let height = cy + r + 48.0 + MARGIN;
    let n = axes.len();
    let angle = |i: usize| {
        -std::f32::consts::FRAC_PI_2 + i as f32 * 2.0 * std::f32::consts::PI / n as f32
    };
    let point = |i: usize, frac: f32| {
        let a = angle(i);
        (cx + r * frac * a.cos(), cy + r * frac * a.sin())
    };
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Graticule rings.
    for t in 1..=ticks {
        let frac = t as f32 / ticks as f32;
        if graticule_circle {
            prims.push(ScenePrim::Circle {
                cx,
                cy,
                r: r * frac,
                fill: "none".to_string(),
                stroke: "#dddddd".to_string(),
                stroke_width: 1.5,
            });
        } else {
            prims.push(ScenePrim::Polygon {
                points: (0..n).map(|i| point(i, frac)).collect(),
                fill: "none".to_string(),
                stroke: "#dddddd".to_string(),
                stroke_width: 1.5,
            });
        }
    }
    // Axis spokes + labels.
    for (i, (_, label)) in axes.iter().enumerate() {
        let (x, y) = point(i, 1.0);
        prims.push(scene_line(cx, cy, x, y, "#bbbbbb", 1.0, false));
        let a = angle(i);
        let lx = cx + (r + 14.0) * a.cos();
        let ly = cy + (r + 14.0) * a.sin() + 5.0;
        let anchor = if a.cos() > 0.3 {
            SceneAnchor::Start
        } else if a.cos() < -0.3 {
            SceneAnchor::End
        } else {
            SceneAnchor::Middle
        };
        prims.push(scene_text(lx, ly, label, 13.0, anchor, false));
    }
    // Curves.
    for (ci, (_, values)) in curves.iter().enumerate() {
        let pts: Vec<(f32, f32)> = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let frac = ((v - min_v) / (max_v - min_v)).clamp(0.0, 1.0);
                point(i, frac)
            })
            .collect();
        prims.push(ScenePrim::Polygon {
            points: pts.clone(),
            fill: scene_light(ci).to_string(),
            stroke: scene_dark(ci).to_string(),
            stroke_width: 1.5,
        });
        for (x, y) in pts {
            prims.push(ScenePrim::Circle {
                cx: x,
                cy: y,
                r: 4.0,
                fill: scene_dark(ci).to_string(),
                stroke: scene_dark(ci).to_string(),
                stroke_width: 1.5,
            });
        }
    }
    // Legend.
    if show_legend {
        let lx = cx + r + pad + 10.0;
        for (ci, (label, _)) in curves.iter().enumerate() {
            let ly = MARGIN + 48.0 + ci as f32 * 26.0;
            prims.push(scene_rect(lx, ly, 14.0, 14.0, scene_light(ci), scene_dark(ci), 3.0));
            prims.push(scene_text(lx + 22.0, ly + 12.0, label, 13.0, SceneAnchor::Start, false));
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

// --- treemap-beta -----------------------------------------------------------

/// Squarified treemap layout: place `items` (index, area) inside
/// `(x, y, w, h)` keeping aspect ratios as close to 1 as possible
/// (Bruls/Huizing/van Wijk). Areas are scaled to the rect.
fn squarify(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    items: &[(usize, f64)],
) -> Vec<(usize, f32, f32, f32, f32)> {
    let total: f64 = items.iter().map(|(_, a)| *a).sum();
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let scale = (w as f64 * h as f64) / total;
    let mut rest: Vec<(usize, f64)> =
        items.iter().map(|(i, a)| (*i, a * scale)).collect();
    rest.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(usize, f32, f32, f32, f32)> = Vec::new();
    let (mut rx, mut ry, mut rw, mut rh) = (x as f64, y as f64, w as f64, h as f64);
    fn worst(row: &[(usize, f64)], side: f64) -> f64 {
        if row.is_empty() || side <= 0.0 {
            return f64::MAX;
        }
        let sum: f64 = row.iter().map(|(_, a)| *a).sum();
        let max = row.iter().map(|(_, a)| *a).fold(0.0f64, f64::max);
        let min = row.iter().map(|(_, a)| *a).fold(f64::MAX, f64::min);
        let s2 = side * side;
        (s2 * max / (sum * sum)).max((sum * sum) / (s2 * min))
    }
    while !rest.is_empty() {
        let side = rw.min(rh);
        let mut row: Vec<(usize, f64)> = vec![rest[0]];
        let mut i = 1;
        while i < rest.len() {
            let mut trial = row.clone();
            trial.push(rest[i]);
            if worst(&trial, side) <= worst(&row, side) {
                row = trial;
                i += 1;
            } else {
                break;
            }
        }
        let row_area: f64 = row.iter().map(|(_, a)| *a).sum();
        if rw >= rh {
            // Vertical strip on the left, items stacked top-down.
            let strip_w = row_area / rh;
            let mut cy = ry;
            for (idx, area) in &row {
                let ih = area / strip_w;
                out.push((*idx, rx as f32, cy as f32, strip_w as f32, ih as f32));
                cy += ih;
            }
            rx += strip_w;
            rw -= strip_w;
        } else {
            // Horizontal strip on top, items left-to-right.
            let strip_h = row_area / rw;
            let mut cx = rx;
            for (idx, area) in &row {
                let iw = area / strip_h;
                out.push((*idx, cx as f32, ry as f32, iw as f32, strip_h as f32));
                cx += iw;
            }
            ry += strip_h;
            rh -= strip_h;
        }
        rest.drain(..row.len());
        if rw < 0.5 || rh < 0.5 {
            break;
        }
    }
    out
}

fn parse_treemap(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut items: Vec<(usize, String, Option<f64>)> = Vec::new();
    for line in lines {
        let text = line.text.split(":::").next().unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let (name, value) = if let Some(quoted) = text.strip_prefix('"') {
            match quoted.find('"') {
                Some(end) => {
                    let name = quoted[..end].to_string();
                    let rest = quoted[end + 1..].trim().trim_start_matches(':').trim();
                    let value = if rest.is_empty() {
                        None
                    } else {
                        Some(
                            rest.parse::<f64>()
                                .map_err(|_| format!("treemap value '{rest}' is not a number"))?,
                        )
                    };
                    (name, value)
                }
                None => (clean_label(text), None),
            }
        } else if let Some((name, v)) = text.rsplit_once(':') {
            match v.trim().parse::<f64>() {
                Ok(value) => (clean_label(name), Some(value)),
                Err(_) => (clean_label(text), None),
            }
        } else {
            (clean_label(text), None)
        };
        if name.is_empty() {
            continue;
        }
        // Zero / negative values no longer reject the whole chart:
        // they get no area and are listed in a footnote instead.
        items.push((line.indent, name, value));
    }
    if items.is_empty() {
        return Err("treemap contains no nodes".to_string());
    }
    let arena = build_indent_arena(&items);
    fn total(arena: &[IndentNode], idx: usize, totals: &mut [f64]) -> f64 {
        let t = if arena[idx].children.is_empty() {
            arena[idx].value.unwrap_or(0.0).max(0.0)
        } else {
            arena[idx]
                .children
                .iter()
                .map(|&c| total(arena, c, totals))
                .sum()
        };
        totals[idx] = t;
        t
    }
    let mut totals = vec![0.0f64; arena.len()];
    let grand = total(&arena, 0, &mut totals);
    // Leaves (or subtrees) with no positive area, for the footnote.
    // Parent map first: scanning every node's children per node
    // made this O(n^2) on large treemaps.
    let mut parent_of = vec![usize::MAX; arena.len()];
    for (pi, node) in arena.iter().enumerate() {
        for &c in &node.children {
            parent_of[c] = pi;
        }
    }
    let mut excluded: Vec<String> = Vec::new();
    for (idx, node) in arena.iter().enumerate() {
        if idx != 0 && totals[idx] <= 0.0 {
            // Only report the topmost excluded node of a subtree.
            let pi = parent_of[idx];
            let parent_excluded = pi != usize::MAX && pi != 0 && totals[pi] <= 0.0;
            if !parent_excluded {
                match node.value {
                    Some(v) => excluded.push(format!("{} ({})", node.label, fmt_value(v))),
                    None => excluded.push(node.label.clone()),
                }
            }
        }
    }
    let width = 720.0f32;
    let footnote_h = if excluded.is_empty() { 0.0 } else { 30.0 };
    let height = 480.0f32 + footnote_h;
    let mut prims: Vec<ScenePrim> = Vec::new();
    #[allow(clippy::too_many_arguments)]
    fn draw(
        arena: &[IndentNode],
        totals: &[f64],
        idx: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        depth: usize,
        sibling: usize,
        prims: &mut Vec<ScenePrim>,
    ) {
        let color = depth + sibling;
        prims.push(scene_rect(x, y, w, h, scene_light(color), scene_dark(color), 0.0));
        let node = &arena[idx];
        if node.children.is_empty() {
            // Leaf: name (+ value) centred when it fits.
            if w > scene_measure(&node.label, 13.0) + 10.0 && h > 24.0 {
                let cy = y + h / 2.0;
                if h > 46.0 {
                    prims.push(scene_text(x + w / 2.0, cy - 2.0, &node.label, 13.0, SceneAnchor::Middle, false));
                    let mut t = scene_text(
                        x + w / 2.0,
                        cy + 16.0,
                        &fmt_value(totals[idx]),
                        12.0,
                        SceneAnchor::Middle,
                        false,
                    );
                    if let ScenePrim::Text { fill, .. } = &mut t {
                        *fill = "#555555".to_string();
                    }
                    prims.push(t);
                } else {
                    prims.push(scene_text(x + w / 2.0, cy + 5.0, &node.label, 13.0, SceneAnchor::Middle, false));
                }
            }
            return;
        }
        // Internal node: header strip with the name, children below.
        let header = if h > 64.0 && w > 70.0 { 26.0 } else { 0.0 };
        if header > 0.0 {
            prims.push(scene_text(x + 8.0, y + 18.0, &node.label, 13.0, SceneAnchor::Start, true));
        }
        let (ax, ay, aw, ah) = (x + 2.0, y + header + 2.0, w - 4.0, h - header - 4.0);
        if aw <= 4.0 || ah <= 4.0 {
            return;
        }
        let positive: Vec<(usize, f64)> = node
            .children
            .iter()
            .enumerate()
            .filter(|(_, &c)| totals[c] > 0.0)
            .map(|(i, &c)| (i, totals[c]))
            .collect();
        if positive.is_empty() {
            return;
        }
        // Squarified layout (near-square cells even for extreme
        // value ratios), areas proportional to values.
        for (sib, cx, cy, cw, ch) in squarify(ax, ay, aw, ah, &positive) {
            let child = node.children[sib];
            if cw > 2.0 && ch > 2.0 {
                draw(
                    arena,
                    totals,
                    child,
                    cx + 1.0,
                    cy + 1.0,
                    (cw - 2.0).max(1.0),
                    (ch - 2.0).max(1.0),
                    depth + 1,
                    sib,
                    prims,
                );
            }
        }
    }
    if grand > 0.0 {
        draw(
            &arena,
            &totals,
            0,
            MARGIN,
            MARGIN,
            width - MARGIN * 2.0,
            480.0 - MARGIN * 2.0,
            0,
            0,
            &mut prims,
        );
    } else {
        // Nothing has positive area: still render the structure as
        // a labelled list instead of falling back to source.
        prims.push(scene_rect(
            MARGIN,
            MARGIN,
            width - MARGIN * 2.0,
            480.0 - MARGIN * 2.0,
            scene_light(0),
            scene_dark(0),
            0.0,
        ));
        let mut y = MARGIN + 30.0;
        for node in &arena {
            let label = match node.value {
                Some(v) => format!("{}: {}", node.label, fmt_value(v)),
                None => node.label.clone(),
            };
            prims.push(scene_text(MARGIN + 16.0, y, &label, 14.0, SceneAnchor::Start, false));
            y += 24.0;
            if y > 460.0 {
                break;
            }
        }
    }
    if !excluded.is_empty() {
        let mut t = scene_text(
            MARGIN,
            height - 12.0,
            &format!("Excluded (zero or negative): {}", excluded.join(", ")),
            12.0,
            SceneAnchor::Start,
            false,
        );
        if let ScenePrim::Text { fill, .. } = &mut t {
            *fill = "#d1242f".to_string();
        }
        prims.push(t);
    }
    Ok(finish_scene(title, width, height, prims))
}

// --- quadrantChart / xychart / sankey / timeline / C4 / block / packet /
// --- architecture / kanban / requirement / venn (Scene pipeline) ----------

fn scene_text_color(
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    anchor: SceneAnchor,
    bold: bool,
    color: &str,
) -> ScenePrim {
    let mut t = scene_text(x, y, text, size, anchor, bold);
    if let ScenePrim::Text { fill, .. } = &mut t {
        *fill = color.to_string();
    }
    t
}

/// Split a CSV record respecting double quotes (`"a,b",c,1`).
fn split_csv_quoted(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quote && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => in_quote = !in_quote,
            ',' if !in_quote => {
                out.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

/// `Name(arg1, "arg 2", ...)` -> (name, args), args unquoted.
fn parse_call(s: &str) -> Option<(String, Vec<String>)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    if close <= open {
        return None;
    }
    let name = s[..open].trim().to_string();
    if name.is_empty() {
        return None;
    }
    let inner = &s[open + 1..close];
    let args = if inner.trim().is_empty() {
        Vec::new()
    } else {
        split_top_level(inner, ',')
            .iter()
            .map(|a| clean_label(a))
            .collect()
    };
    Some((name, args))
}

struct SceneBox {
    id: String,
    label: String,
    sub: String,
    color: usize,
}

/// Grid layout shared by C4 / requirement / architecture fallbacks:
/// boxes in declaration order, edges as centre-to-centre lines with
/// midpoint labels (drawn under the boxes, labels over them).
fn layout_scene_boxes(
    title: Option<String>,
    boxes: &[SceneBox],
    edges: &[(String, String, String, bool)],
) -> SceneDiagram {
    layout_scene_boxes_bounded(title, boxes, edges, &[])
}

/// As above, plus boundary containers (label, member ids, depth)
/// drawn as dashed frames around their member boxes (C4, v19;
/// previously a text note under the diagram).
fn layout_scene_boxes_bounded(
    title: Option<String>,
    boxes: &[SceneBox],
    edges: &[(String, String, String, bool)],
    boundaries: &[(String, Vec<String>, usize)],
) -> SceneDiagram {
    let n = boxes.len().max(1);
    let cols = ((n as f32).sqrt().ceil() as usize).clamp(1, 4);
    let rows = n.div_ceil(cols);
    let bw = boxes
        .iter()
        .map(|b| scene_measure(&b.label, 14.0).max(scene_measure(&b.sub, 11.0)))
        .fold(120.0f32, f32::max)
        + 36.0;
    let bw = bw.clamp(140.0, 300.0);
    let bh = 64.0f32;
    let gap_x = 70.0f32;
    let gap_y = 56.0f32;
    let width = MARGIN * 2.0 + cols as f32 * bw + (cols - 1) as f32 * gap_x;
    let height = MARGIN * 2.0 + rows as f32 * bh + (rows - 1) as f32 * gap_y;
    let centre = |i: usize| -> (f32, f32) {
        let (col, row) = (i % cols, i / cols);
        (
            MARGIN + col as f32 * (bw + gap_x) + bw / 2.0,
            MARGIN + row as f32 * (bh + gap_y) + bh / 2.0,
        )
    };
    let index_of = |id: &str| boxes.iter().position(|b| b.id == id);
    let mut prims: Vec<ScenePrim> = Vec::new();
    let mut labels: Vec<ScenePrim> = Vec::new();
    // Boundary containers first (under edges and boxes), outermost
    // first so inner frames paint over outer fills.
    let mut sorted_boundaries: Vec<&(String, Vec<String>, usize)> = boundaries.iter().collect();
    sorted_boundaries.sort_by_key(|(_, _, depth)| *depth);
    for (label, members, depth) in sorted_boundaries {
        let pts: Vec<(f32, f32)> = members
            .iter()
            .filter_map(|id| index_of(id))
            .map(|i| centre(i))
            .collect();
        if pts.is_empty() {
            continue;
        }
        let pad = 12.0 + (2usize.saturating_sub(*depth)) as f32 * 8.0;
        let x0 = (pts.iter().map(|p| p.0).fold(f32::MAX, f32::min) - bw / 2.0 - pad).max(2.0);
        let y0 = (pts.iter().map(|p| p.1).fold(f32::MAX, f32::min) - bh / 2.0 - pad).max(2.0);
        let x1 = (pts.iter().map(|p| p.0).fold(f32::MIN, f32::max) + bw / 2.0 + pad).min(width - 2.0);
        let y1 = (pts.iter().map(|p| p.1).fold(f32::MIN, f32::max) + bh / 2.0 + pad).min(height - 2.0);
        prims.push(scene_rect(x0, y0, x1 - x0, y1 - y0, "#fafafa", "#fafafa", 10.0));
        for (lx1, ly1, lx2, ly2) in [
            (x0, y0, x1, y0),
            (x1, y0, x1, y1),
            (x1, y1, x0, y1),
            (x0, y1, x0, y0),
        ] {
            prims.push(scene_line(lx1, ly1, lx2, ly2, "#888888", 1.5, true));
        }
        if !label.is_empty() {
            labels.push(scene_text_color(
                x0 + 8.0,
                y0 + 13.0,
                label,
                11.0,
                SceneAnchor::Start,
                true,
                "#555555",
            ));
        }
    }
    for (from, to, label, dashed) in edges {
        if let (Some(fi), Some(ti)) = (index_of(from), index_of(to)) {
            let (x1, y1) = centre(fi);
            let (x2, y2) = centre(ti);
            if fi == ti {
                // Self-loop above the box.
                prims.push(ScenePrim::Polyline {
                    points: vec![
                        (x1 + bw / 4.0, y1 - bh / 2.0),
                        (x1 + bw / 4.0, y1 - bh / 2.0 - 22.0),
                        (x1 - bw / 4.0, y1 - bh / 2.0 - 22.0),
                        (x1 - bw / 4.0, y1 - bh / 2.0),
                    ],
                    stroke: "#555555".to_string(),
                    width: 1.5,
                    dashed: *dashed,
                });
            } else {
                prims.push(scene_line(x1, y1, x2, y2, "#555555", 1.5, *dashed));
                // Arrowhead at the target end.
                let (dx, dy) = (x2 - x1, y2 - y1);
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let (ux, uy) = (dx / len, dy / len);
                let tip = (x2 - ux * (bw / 2.0).min(len / 3.0), y2 - uy * (bh / 2.0).min(len / 3.0));
                let (px, py) = (-uy, ux);
                prims.push(scene_polygon(
                    vec![
                        tip,
                        (tip.0 - ux * 10.0 + px * 4.5, tip.1 - uy * 10.0 + py * 4.5),
                        (tip.0 - ux * 10.0 - px * 4.5, tip.1 - uy * 10.0 - py * 4.5),
                    ],
                    "#555555",
                    "#555555",
                ));
            }
            if !label.is_empty() {
                labels.push(scene_text_color(
                    (x1 + x2) / 2.0,
                    (y1 + y2) / 2.0 - 6.0,
                    label,
                    11.0,
                    SceneAnchor::Middle,
                    false,
                    "#555555",
                ));
            }
        }
    }
    for (i, b) in boxes.iter().enumerate() {
        let (cx, cy) = centre(i);
        prims.push(scene_rect(
            cx - bw / 2.0,
            cy - bh / 2.0,
            bw,
            bh,
            scene_light(b.color),
            scene_dark(b.color),
            8.0,
        ));
        let ly = if b.sub.is_empty() { cy + 5.0 } else { cy - 2.0 };
        prims.push(scene_text(cx, ly, &b.label, 14.0, SceneAnchor::Middle, true));
        if !b.sub.is_empty() {
            prims.push(scene_text_color(
                cx,
                cy + 16.0,
                &b.sub,
                11.0,
                SceneAnchor::Middle,
                false,
                "#555555",
            ));
        }
    }
    prims.extend(labels);
    finish_scene(title, width, height, prims)
}

fn parse_quadrant(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut x_axis: Option<(String, String)> = None;
    let mut y_axis: Option<(String, String)> = None;
    let mut quadrants: [Option<String>; 4] = [None, None, None, None];
    // (label, x, y, radius, fill, stroke, stroke_width)
    let mut points: Vec<(String, f32, f32, f32, Option<String>, Option<String>, f32)> =
        Vec::new();
    for line in lines {
        let text = line.text.as_str();
        if let Some(rest) = text.strip_prefix("x-axis ") {
            let mut it = rest.splitn(2, "-->");
            let lo = clean_label(it.next().unwrap_or(""));
            let hi = clean_label(it.next().unwrap_or(""));
            x_axis = Some((lo, hi));
            continue;
        }
        if let Some(rest) = text.strip_prefix("y-axis ") {
            let mut it = rest.splitn(2, "-->");
            let lo = clean_label(it.next().unwrap_or(""));
            let hi = clean_label(it.next().unwrap_or(""));
            y_axis = Some((lo, hi));
            continue;
        }
        if let Some(rest) = text.strip_prefix("quadrant-") {
            let mut it = rest.splitn(2, char::is_whitespace);
            if let Ok(n) = it.next().unwrap_or("").trim().parse::<usize>() {
                if (1..=4).contains(&n) {
                    quadrants[n - 1] = Some(clean_label(it.next().unwrap_or("")));
                    continue;
                }
            }
            return Err(format!("bad quadrant line '{text}'"));
        }
        // Point: `Label: [x, y]` plus optional
        // `radius: r, color: #hex, stroke-color: #hex, stroke-width: w`.
        let Some(open) = text.find('[') else {
            return Err(format!("unrecognized quadrantChart line '{text}'"));
        };
        let Some(close) = text[open..].find(']').map(|i| open + i) else {
            return Err(format!("unrecognized quadrantChart line '{text}'"));
        };
        let label = clean_label(
            text[..open]
                .trim()
                .trim_end_matches(':')
                .split(":::")
                .next()
                .unwrap_or(""),
        );
        let coords: Vec<f32> = text[open + 1..close]
            .split(',')
            .filter_map(|v| v.trim().parse::<f32>().ok())
            .collect();
        // NaN/inf (incl. overflow like 1e999) must not reach the
        // SVG as cx="NaN": clamp finite values, drop the point's
        // non-finite axis to the centre like other tolerant types.
        if label.is_empty() || coords.len() != 2 {
            return Err(format!("bad quadrantChart point '{text}'"));
        }
        let coords: Vec<f32> = coords
            .iter()
            .map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else if *v > 0.0 { 1.0 } else if *v < 0.0 { 0.0 } else { 0.5 })
            .collect();
        let mut radius = 7.0f32;
        let mut fill: Option<String> = None;
        let mut stroke: Option<String> = None;
        let mut stroke_width = 1.5f32;
        for part in text[close + 1..].split(',') {
            let part = part.trim();
            if let Some(v) = part.strip_prefix("radius:") {
                radius = v
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(radius)
                    .clamp(2.0, 40.0);
            } else if let Some(v) = part.strip_prefix("color:") {
                fill = Some(v.trim().to_string());
            } else if let Some(v) = part.strip_prefix("stroke-color:") {
                stroke = Some(v.trim().to_string());
            } else if let Some(v) = part.strip_prefix("stroke-width:") {
                stroke_width = v
                    .trim()
                    .trim_end_matches("px")
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(stroke_width)
                    .clamp(0.5, 12.0);
            }
        }
        points.push((
            label,
            coords[0].clamp(0.0, 1.0),
            coords[1].clamp(0.0, 1.0),
            radius,
            fill,
            stroke,
            stroke_width,
        ));
    }
    if points.is_empty() && quadrants.iter().all(|q| q.is_none()) {
        return Err("quadrantChart contains no points or quadrants".to_string());
    }
    let size = 520.0f32;
    let x0 = MARGIN + 90.0;
    let y0 = MARGIN + 10.0;
    let width = x0 + size + 90.0;
    let height = y0 + size + 56.0;
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Quadrant backgrounds: 1 = top-right, 2 = top-left,
    // 3 = bottom-left, 4 = bottom-right (Mermaid numbering).
    let cells = [
        (x0 + size / 2.0, y0),
        (x0, y0),
        (x0, y0 + size / 2.0),
        (x0 + size / 2.0, y0 + size / 2.0),
    ];
    for (i, (cx, cy)) in cells.iter().enumerate() {
        prims.push(scene_rect(
            *cx,
            *cy,
            size / 2.0,
            size / 2.0,
            scene_light(i),
            scene_dark(i),
            0.0,
        ));
        if let Some(label) = &quadrants[i] {
            if !label.is_empty() {
                prims.push(scene_text(
                    cx + size / 4.0,
                    cy + 24.0,
                    label,
                    13.0,
                    SceneAnchor::Middle,
                    true,
                ));
            }
        }
    }
    // Axis labels.
    if let Some((lo, hi)) = &x_axis {
        prims.push(scene_text(x0, y0 + size + 24.0, lo, 12.0, SceneAnchor::Start, false));
        prims.push(scene_text(
            x0 + size,
            y0 + size + 24.0,
            hi,
            12.0,
            SceneAnchor::End,
            false,
        ));
    }
    if let Some((lo, hi)) = &y_axis {
        prims.push(scene_text(x0 - 10.0, y0 + size, lo, 12.0, SceneAnchor::End, false));
        prims.push(scene_text(x0 - 10.0, y0 + 14.0, hi, 12.0, SceneAnchor::End, false));
    }
    for (i, (label, x, y, r, fill, stroke, sw)) in points.iter().enumerate() {
        let px = x0 + x * size;
        let py = y0 + (1.0 - y) * size;
        prims.push(ScenePrim::Circle {
            cx: px,
            cy: py,
            r: *r,
            fill: fill.clone().unwrap_or_else(|| scene_dark(i).to_string()),
            stroke: stroke.clone().unwrap_or_else(|| "#ffffff".to_string()),
            stroke_width: *sw,
        });
        prims.push(scene_text(
            px,
            py - r - 6.0,
            label,
            12.0,
            SceneAnchor::Middle,
            false,
        ));
    }
    Ok(finish_scene(title, width, height, prims))
}

fn parse_xychart(
    title: Option<String>,
    lines: &[SceneLine],
    header: &str,
) -> Result<SceneDiagram, String> {
    let horizontal = header.to_ascii_lowercase().contains("horizontal");
    let mut categories: Vec<String> = Vec::new();
    let mut x_range: Option<(f32, f32)> = None;
    let mut x_title = String::new();
    let mut y_title = String::new();
    let mut y_range: Option<(f32, f32)> = None;
    let mut series: Vec<(bool, Vec<f32>)> = Vec::new(); // (is_bar, values)
    let parse_values = |s: &str| -> Vec<f32> {
        s.trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            // Non-finite values (NaN, 1e999 -> inf) are clamped to a
            // large finite magnitude so scales/ticks stay finite
            // instead of poisoning the whole chart with NaN.
            .filter_map(|v| v.trim().parse::<f32>().ok())
            .map(|v| {
                if v.is_nan() {
                    0.0
                } else {
                    v.clamp(-1e12, 1e12)
                }
            })
            .collect()
    };
    for line in lines {
        let text = line.text.as_str();
        if let Some(rest) = text.strip_prefix("x-axis ") {
            let rest = rest.trim();
            if let Some(open) = rest.find('[') {
                x_title = clean_label(&rest[..open]);
                categories = split_top_level(
                    rest[open..].trim().trim_start_matches('[').trim_end_matches(']'),
                    ',',
                )
                .iter()
                .map(|c| clean_label(c))
                .collect();
            } else if let Some((before, hi)) = rest.split_once("-->") {
                // Numeric axis: `x-axis "Title" 0 --> 100` or
                // `x-axis 0 --> 100`. Points are evenly spaced, so
                // category labels become the axis value at each
                // point (generated once the point count is known).
                let mut parts = before.trim_end().rsplitn(2, char::is_whitespace);
                let lo = parts.next().unwrap_or("").trim();
                if let (Ok(lo_v), Ok(hi_v)) = (
                    lo.parse::<f32>(),
                    hi.trim().split_whitespace().next().unwrap_or("").parse::<f32>(),
                ) {
                    let clamp_finite = |v: f32| {
                        if v.is_nan() { 0.0 } else { v.clamp(-1e12, 1e12) }
                    };
                    x_range = Some((clamp_finite(lo_v), clamp_finite(hi_v)));
                    x_title = clean_label(parts.next().unwrap_or(""));
                } else {
                    x_title = clean_label(rest);
                }
            } else {
                x_title = clean_label(rest);
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("y-axis ") {
            let rest = rest.trim();
            if let Some((before, hi)) = rest.split_once("-->") {
                // `y-axis "Title" 0 --> 100` or `y-axis 0 --> 100`.
                let mut parts = before.trim_end().rsplitn(2, char::is_whitespace);
                let lo = parts.next().unwrap_or("").trim();
                if let (Ok(lo_v), Ok(hi_v)) = (
                    lo.parse::<f32>(),
                    hi.trim().split_whitespace().next().unwrap_or("").parse::<f32>(),
                ) {
                    let clamp_finite = |v: f32| {
                        if v.is_nan() { 0.0 } else { v.clamp(-1e12, 1e12) }
                    };
                    y_range = Some((clamp_finite(lo_v), clamp_finite(hi_v)));
                    y_title = clean_label(parts.next().unwrap_or(""));
                } else {
                    y_title = clean_label(rest);
                }
            } else {
                y_title = clean_label(rest);
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("bar ") {
            series.push((true, parse_values(rest)));
            continue;
        }
        if let Some(rest) = text.strip_prefix("line ") {
            series.push((false, parse_values(rest)));
            continue;
        }
        return Err(format!("unrecognized xychart line '{text}'"));
    }
    if series.is_empty() || series.iter().all(|(_, v)| v.is_empty()) {
        return Err("xychart contains no data series".to_string());
    }
    let n = series.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
    if categories.is_empty() {
        if let Some((lo, hi)) = x_range {
            // Numeric axis labels: value at each evenly spaced
            // point, endpoints included.
            categories = (0..n)
                .map(|i| {
                    let v = if n > 1 {
                        lo + (hi - lo) * i as f32 / (n - 1) as f32
                    } else {
                        lo
                    };
                    fmt_value(v as f64)
                })
                .collect();
        }
    }
    if categories.len() < n {
        for i in categories.len()..n {
            categories.push(format!("{}", i + 1));
        }
    }
    let data_min = series
        .iter()
        .flat_map(|(_, v)| v.iter().copied())
        .fold(f32::MAX, f32::min);
    let data_max = series
        .iter()
        .flat_map(|(_, v)| v.iter().copied())
        .fold(f32::MIN, f32::max);
    let (lo, mut hi) = y_range.unwrap_or((data_min.min(0.0), data_max));
    if hi <= lo {
        hi = lo + 1.0;
    }
    // Plot area; horizontal swaps the category/value axes.
    let plot_w = 640.0f32;
    let plot_h = (n as f32 * 44.0).clamp(320.0, 640.0);
    let (pw, ph) = if horizontal {
        (plot_w, plot_h)
    } else {
        (plot_w, 380.0)
    };
    let x0 = MARGIN + 84.0;
    let y0 = MARGIN + 16.0;
    let width = x0 + pw + MARGIN + 30.0;
    let height = y0 + ph + 64.0;
    let frac = |v: f32| ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    let mut prims: Vec<ScenePrim> = Vec::new();
    prims.push(scene_rect(x0, y0, pw, ph, "#ffffff", "#bbbbbb", 0.0));
    // Value gridlines + tick labels (5 ticks).
    for t in 0..=4 {
        let v = lo + (hi - lo) * t as f32 / 4.0;
        let label = fmt_value(v as f64);
        if horizontal {
            let gx = x0 + frac(v) * pw;
            prims.push(scene_line(gx, y0, gx, y0 + ph, "#dddddd", 1.0, false));
            prims.push(scene_text_color(
                gx,
                y0 + ph + 20.0,
                &label,
                11.0,
                SceneAnchor::Middle,
                false,
                "#555555",
            ));
        } else {
            let gy = y0 + ph - frac(v) * ph;
            prims.push(scene_line(x0, gy, x0 + pw, gy, "#dddddd", 1.0, false));
            prims.push(scene_text_color(
                x0 - 8.0,
                gy + 4.0,
                &label,
                11.0,
                SceneAnchor::End,
                false,
                "#555555",
            ));
        }
    }
    // Zero line when the range spans it.
    if lo < 0.0 && hi > 0.0 {
        if horizontal {
            let gx = x0 + frac(0.0) * pw;
            prims.push(scene_line(gx, y0, gx, y0 + ph, "#888888", 1.5, false));
        } else {
            let gy = y0 + ph - frac(0.0) * ph;
            prims.push(scene_line(x0, gy, x0 + pw, gy, "#888888", 1.5, false));
        }
    }
    let slot = if horizontal { ph / n as f32 } else { pw / n as f32 };
    let bar_series = series.iter().filter(|(b, _)| *b).count().max(1);
    let mut bar_idx = 0usize;
    for (si, (is_bar, values)) in series.iter().enumerate() {
        if *is_bar {
            let bw = (slot * 0.62 / bar_series as f32).max(3.0);
            for (i, v) in values.iter().enumerate() {
                let f0 = frac(0.0f32.clamp(lo, hi));
                let f1 = frac(*v);
                if horizontal {
                    let cy = y0 + i as f32 * slot + slot / 2.0;
                    let bx = x0 + f0.min(f1) * pw;
                    let bw_px = ((f1 - f0).abs() * pw).max(1.0);
                    prims.push(scene_rect(
                        bx,
                        cy - slot * 0.31 + bar_idx as f32 * bw,
                        bw_px,
                        bw,
                        scene_light(si),
                        scene_dark(si),
                        0.0,
                    ));
                } else {
                    let cx = x0 + i as f32 * slot + slot / 2.0;
                    let by = y0 + ph - f0.max(f1) * ph;
                    let bh = ((f1 - f0).abs() * ph).max(1.0);
                    prims.push(scene_rect(
                        cx - slot * 0.31 + bar_idx as f32 * bw,
                        by,
                        bw,
                        bh,
                        scene_light(si),
                        scene_dark(si),
                        0.0,
                    ));
                }
            }
            bar_idx += 1;
        } else {
            let pts: Vec<(f32, f32)> = values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    if horizontal {
                        (
                            x0 + frac(*v) * pw,
                            y0 + i as f32 * slot + slot / 2.0,
                        )
                    } else {
                        (
                            x0 + i as f32 * slot + slot / 2.0,
                            y0 + ph - frac(*v) * ph,
                        )
                    }
                })
                .collect();
            if pts.len() > 1 {
                prims.push(ScenePrim::Polyline {
                    points: pts.clone(),
                    stroke: scene_dark(si).to_string(),
                    width: 2.5,
                    dashed: false,
                });
            }
            for (px, py) in pts {
                prims.push(scene_circle(px, py, 4.0, scene_light(si), scene_dark(si)));
            }
        }
    }
    // Category labels.
    for (i, cat) in categories.iter().take(n).enumerate() {
        if horizontal {
            prims.push(scene_text(
                x0 - 8.0,
                y0 + i as f32 * slot + slot / 2.0 + 4.0,
                cat,
                12.0,
                SceneAnchor::End,
                false,
            ));
        } else {
            prims.push(scene_text(
                x0 + i as f32 * slot + slot / 2.0,
                y0 + ph + 20.0,
                cat,
                12.0,
                SceneAnchor::Middle,
                false,
            ));
        }
    }
    let (cat_title, val_title) = if horizontal {
        (&y_title, &x_title)
    } else {
        (&x_title, &y_title)
    };
    if !cat_title.is_empty() {
        prims.push(scene_text(
            x0 + pw / 2.0,
            height - 14.0,
            cat_title,
            12.0,
            SceneAnchor::Middle,
            true,
        ));
    }
    if !val_title.is_empty() {
        prims.push(scene_text(
            MARGIN,
            y0 + ph / 2.0,
            val_title,
            12.0,
            SceneAnchor::Start,
            true,
        ));
    }
    Ok(finish_scene(title, width, height, prims))
}

fn parse_sankey(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut names: Vec<String> = Vec::new();
    // Hash lookup: linear position() made large sankeys quadratic.
    let mut name_ids: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut flows: Vec<(usize, usize, f64)> = Vec::new();
    let mut node_id = |names: &mut Vec<String>, name: &str| -> usize {
        if let Some(&i) = name_ids.get(name) {
            return i;
        }
        let i = names.len();
        names.push(name.to_string());
        name_ids.insert(name.to_string(), i);
        i
    };
    for line in lines {
        let fields = split_csv_quoted(&line.text);
        if fields.len() != 3 {
            return Err(format!(
                "sankey line must be 'source,target,value': '{}'",
                line.text
            ));
        }
        let value: f64 = fields[2]
            .parse()
            .map_err(|_| format!("sankey value '{}' is not a number", fields[2]))?;
        // Tolerant like treemap (zero/negative excluded there):
        // negative, zero and non-finite flows are dropped, not a
        // whole-diagram failure; inf must not reach labels/geometry.
        if !value.is_finite() || value <= 0.0 {
            continue;
        }
        let value = value.min(1e15);
        if fields[0].is_empty() || fields[1].is_empty() {
            return Err(format!("sankey line has an empty node: '{}'", line.text));
        }
        let from = node_id(&mut names, &fields[0]);
        let to = node_id(&mut names, &fields[1]);
        flows.push((from, to, value));
    }
    if flows.is_empty() {
        return Err("sankey contains no positive flows".to_string());
    }
    let n = names.len();
    // Column = longest path from a source. Kahn topological pass
    // is O(n + flows); the old relaxation was O(n * flows) and
    // dominated large sankeys. Nodes left in cycles keep the
    // column the acyclic part assigned (bounded by n), matching
    // the old cycle-safe behaviour closely enough for layout.
    let mut col = vec![0usize; n];
    {
        let mut indeg = vec![0usize; n];
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (from, to, _) in &flows {
            if *from != *to {
                adj[*from].push(*to);
                indeg[*to] += 1;
            }
        }
        let mut queue: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        let mut head = 0;
        while head < queue.len() {
            let u = queue[head];
            head += 1;
            for &v in &adj[u] {
                if col[v] < col[u] + 1 && col[u] < n {
                    col[v] = col[u] + 1;
                }
                indeg[v] -= 1;
                if indeg[v] == 0 {
                    queue.push(v);
                }
            }
        }
        // Cycle members never reached indeg 0 (B3, v17 fix2):
        // they all kept column 0, so a pure cycle (A->B->C->A)
        // stacked every node in one column with backward bands.
        // Assign columns by DFS depth over the remaining
        // subgraph (the back-edge into a node on the current
        // stack is ignored, so the ring spreads 0,1,2,… and
        // only the closing edge wraps), seeded from any column
        // the acyclic part already gave a cycle entry node.
        let cycle: Vec<usize> = (0..n).filter(|&i| indeg[i] > 0).collect();
        if !cycle.is_empty() {
            fn dfs_depth(
                u: usize,
                depth: usize,
                adj: &[Vec<usize>],
                indeg: &[usize],
                col: &mut [usize],
                assigned: &mut [bool],
                on_stack: &mut [bool],
            ) {
                col[u] = depth;
                assigned[u] = true;
                on_stack[u] = true;
                for &v in &adj[u] {
                    if indeg[v] == 0 || on_stack[v] {
                        continue;
                    }
                    if !assigned[v] || col[v] < depth + 1 {
                        dfs_depth(v, depth + 1, adj, indeg, col, assigned, on_stack);
                    }
                }
                on_stack[u] = false;
            }
            let mut assigned = vec![false; n];
            let mut on_stack = vec![false; n];
            // Entries the acyclic part already placed first, so
            // their column seeds the ring; then any remaining
            // (pure-cycle) components in declaration order.
            let mut order = cycle.clone();
            order.sort_by_key(|&i| std::cmp::Reverse(col[i]));
            for u in order {
                if !assigned[u] {
                    let seed = col[u];
                    dfs_depth(
                        u,
                        seed,
                        &adj,
                        &indeg,
                        &mut col,
                        &mut assigned,
                        &mut on_stack,
                    );
                }
            }
            // Acyclic downstream nodes order after the cycle.
            for &u in &cycle {
                for &v in &adj[u] {
                    if indeg[v] == 0 && col[v] < col[u] + 1 && col[u] < n {
                        col[v] = col[u] + 1;
                    }
                }
            }
        }
    }
    let cols = col.iter().max().copied().unwrap_or(0) + 1;
    let mut inflow = vec![0.0f64; n];
    let mut outflow = vec![0.0f64; n];
    for (from, to, v) in &flows {
        outflow[*from] += v;
        inflow[*to] += v;
    }
    let node_value: Vec<f64> = (0..n).map(|i| inflow[i].max(outflow[i])).collect();
    let col_total: Vec<f64> = (0..cols)
        .map(|c| {
            (0..n)
                .filter(|&i| col[i] == c)
                .map(|i| node_value[i])
                .sum::<f64>()
        })
        .collect();
    let max_total = col_total.iter().copied().fold(0.0f64, f64::max);
    if max_total <= 0.0 {
        return Err("sankey values sum to zero".to_string());
    }
    let plot_h = 460.0f32;
    let col_w = 150.0f32;
    let node_w = 18.0f32;
    // Room for the last column's labels.
    let label_w = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            scene_measure(&format!("{} ({})", name, fmt_value(node_value[i])), 12.0)
        })
        .fold(0.0f32, f32::max);
    let width = MARGIN * 2.0 + cols as f32 * col_w + (label_w - 110.0).max(0.0);
    let height = MARGIN * 2.0 + plot_h + 10.0;
    let scale = plot_h as f64 / max_total;
    // Node rects: (x, y, h), stacked per column in declaration order.
    let mut rects: Vec<(f32, f32, f32)> = vec![(0.0, 0.0, 0.0); n];
    for c in 0..cols {
        let members: Vec<usize> = (0..n).filter(|&i| col[i] == c).collect();
        let gaps = (members.len().saturating_sub(1)) as f32 * 14.0;
        let total_h = (col_total[c] * scale) as f32;
        let mut y = MARGIN + (plot_h - total_h - gaps).max(0.0) / 2.0;
        for i in members {
            let h = ((node_value[i] * scale) as f32).max(3.0);
            rects[i] = (MARGIN + c as f32 * col_w, y, h);
            y += h + 14.0;
        }
    }
    // Flow bands, consuming node height from the top on both ends.
    let mut out_used = vec![0.0f32; n];
    let mut in_used = vec![0.0f32; n];
    let mut prims: Vec<ScenePrim> = Vec::new();
    for (fi, (from, to, v)) in flows.iter().enumerate() {
        let fh = ((*v * scale) as f32).max(1.0);
        let (fx, fy, _) = rects[*from];
        let (tx, ty, _) = rects[*to];
        let y1 = fy + out_used[*from];
        let y2 = ty + in_used[*to];
        out_used[*from] += fh;
        in_used[*to] += fh;
        let x1 = fx + node_w;
        let x2 = tx;
        // Cubic-bezier band approximated as a polygon strip.
        let mut pts: Vec<(f32, f32)> = Vec::new();
        let steps = 16;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let s = t * t * (3.0 - 2.0 * t);
            pts.push((x1 + (x2 - x1) * t, y1 + (y2 - y1) * s));
        }
        for i in (0..=steps).rev() {
            let t = i as f32 / steps as f32;
            let s = t * t * (3.0 - 2.0 * t);
            pts.push((x1 + (x2 - x1) * t, y1 + fh + (y2 - y1) * s));
        }
        prims.push(scene_polygon(pts, scene_light(fi), scene_dark(fi)));
    }
    for (i, name) in names.iter().enumerate() {
        let (x, y, h) = rects[i];
        prims.push(scene_rect_w(
            x,
            y,
            node_w,
            h,
            scene_dark(i),
            scene_dark(i),
            0.0,
            1.5,
        ));
        let label = format!("{} ({})", name, fmt_value(node_value[i]));
        if col[i] + 1 == cols {
            prims.push(scene_text(
                x + node_w + 8.0,
                y + h / 2.0 + 4.0,
                &label,
                12.0,
                SceneAnchor::Start,
                false,
            ));
        } else {
            prims.push(scene_text(
                x + node_w + 8.0,
                y + h / 2.0 + 4.0,
                &label,
                12.0,
                SceneAnchor::Start,
                false,
            ));
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

fn parse_timeline(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    // (section, period, events)
    let mut entries: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut section = String::new();
    for line in lines {
        let text = line.text.as_str();
        if let Some(name) = text.strip_prefix("section ") {
            section = name.trim().to_string();
            continue;
        }
        let parts: Vec<&str> = text.split(':').collect();
        let period = clean_label(parts[0]);
        if period.is_empty() {
            return Err(format!("unrecognized timeline line '{text}'"));
        }
        let events: Vec<String> = parts[1..]
            .iter()
            .map(|e| clean_label(e))
            .filter(|e| !e.is_empty())
            .collect();
        // A deeper-indented line with no colon continues the
        // previous period's events.
        if events.is_empty() && line.indent > 0 {
            if let Some(last) = entries.last_mut() {
                last.2.push(period);
                continue;
            }
        }
        entries.push((section.clone(), period, events));
    }
    if entries.is_empty() {
        return Err("timeline contains no entries".to_string());
    }
    let period_w = entries
        .iter()
        .map(|(_, p, _)| scene_measure(p, 13.0))
        .fold(60.0f32, f32::max)
        + 24.0;
    let event_w = entries
        .iter()
        .flat_map(|(_, _, evs)| evs.iter().map(|e| scene_measure(e, 13.0)))
        .fold(160.0f32, f32::max)
        + 36.0;
    let axis_x = MARGIN + period_w + 18.0;
    let width = axis_x + 36.0 + event_w + MARGIN;
    let mut prims: Vec<ScenePrim> = Vec::new();
    let mut y = MARGIN + 10.0;
    let mut last_section = String::new();
    let mut colour = 0usize;
    let top_y = y;
    for (sec, period, events) in &entries {
        if sec != &last_section {
            if !sec.is_empty() {
                prims.push(scene_rect(
                    MARGIN,
                    y,
                    width - MARGIN * 2.0,
                    28.0,
                    scene_light(colour),
                    scene_dark(colour),
                    6.0,
                ));
                prims.push(scene_text(
                    MARGIN + 12.0,
                    y + 19.0,
                    sec,
                    13.0,
                    SceneAnchor::Start,
                    true,
                ));
                y += 40.0;
                colour += 1;
            }
            last_section = sec.clone();
        }
        let rows = events.len().max(1);
        let block_h = rows as f32 * 30.0 + 12.0;
        let cy = y + block_h / 2.0;
        prims.push(scene_text(
            axis_x - 16.0,
            cy + 5.0,
            period,
            13.0,
            SceneAnchor::End,
            true,
        ));
        prims.push(scene_circle(
            axis_x,
            cy,
            7.0,
            scene_light(colour),
            scene_dark(colour),
        ));
        if events.is_empty() {
            prims.push(scene_rect(
                axis_x + 24.0,
                y + 6.0,
                event_w,
                30.0,
                scene_light(colour),
                scene_dark(colour),
                6.0,
            ));
        }
        for (i, event) in events.iter().enumerate() {
            let ey = y + 6.0 + i as f32 * 30.0;
            prims.push(scene_rect(
                axis_x + 24.0,
                ey,
                event_w,
                26.0,
                scene_light(colour),
                scene_dark(colour),
                6.0,
            ));
            prims.push(scene_text(
                axis_x + 36.0,
                ey + 18.0,
                event,
                13.0,
                SceneAnchor::Start,
                false,
            ));
        }
        y += block_h + 14.0;
    }
    let height = y + MARGIN;
    // Axis behind the dots (insert at the front).
    prims.insert(
        0,
        scene_line(axis_x, top_y, axis_x, y - 14.0, "#888888", 2.5, false),
    );
    Ok(finish_scene(title, width, height, prims))
}

fn parse_c4(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    let mut boxes: Vec<SceneBox> = Vec::new();
    let mut edges: Vec<(String, String, String, bool)> = Vec::new();
    // Boundary stack: (label, member ids, depth) — drawn as dashed
    // containers around member boxes in the shared grid (v19).
    let mut boundaries: Vec<(String, Vec<String>, usize)> = Vec::new();
    let mut closed_boundaries: Vec<(String, Vec<String>, usize)> = Vec::new();
    for line in lines {
        let text = line.text.trim();
        if text == "}" {
            if let Some(b) = boundaries.pop() {
                if !b.1.is_empty() {
                    closed_boundaries.push(b);
                }
            }
            continue;
        }
        let Some((name, args)) = parse_call(text.trim_end_matches('{').trim()) else {
            return Err(format!("unrecognized C4 line '{text}'"));
        };
        let is_boundary = name.ends_with("Boundary") || name == "Boundary";
        if is_boundary {
            let label = args.get(1).cloned().unwrap_or_else(|| args.first().cloned().unwrap_or_default());
            let depth = boundaries.len();
            boundaries.push((label, Vec::new(), depth));
            continue;
        }
        if name.starts_with("Rel") || name.starts_with("BiRel") {
            if args.len() < 2 {
                return Err(format!("C4 relation needs two ends: '{text}'"));
            }
            let label = args.get(2).cloned().unwrap_or_default();
            let tech = args.get(3).cloned().unwrap_or_default();
            let label = if tech.is_empty() {
                label
            } else if label.is_empty() {
                format!("[{tech}]")
            } else {
                format!("{label} [{tech}]")
            };
            edges.push((args[0].clone(), args[1].clone(), label, false));
            if name.starts_with("BiRel") {
                edges.push((args[1].clone(), args[0].clone(), String::new(), false));
            }
            continue;
        }
        if name.starts_with("Update") || name == "LAYOUT" || name.starts_with("Add") {
            continue; // styling/layout directives
        }
        // Element: Person/System/Container/Component/... (id, label, ...)
        if args.is_empty() {
            return Err(format!("C4 element without an id: '{text}'"));
        }
        let id = args[0].clone();
        let label = args.get(1).cloned().unwrap_or_else(|| id.clone());
        let kind = name.replace('_', " ");
        let desc = args.get(2).cloned().unwrap_or_default();
        let sub = if desc.is_empty() {
            format!("«{kind}»")
        } else {
            format!("«{kind}» {desc}")
        };
        let color = boxes.len();
        if !boxes.iter().any(|b| b.id == id) {
            boxes.push(SceneBox { id: id.clone(), label, sub, color });
        }
        for (_, members, _) in boundaries.iter_mut() {
            members.push(id.clone());
        }
    }
    while let Some(b) = boundaries.pop() {
        if !b.1.is_empty() {
            closed_boundaries.push(b);
        }
    }
    if boxes.is_empty() {
        return Err("C4 diagram contains no elements".to_string());
    }
    // Unknown relation ends become placeholder boxes rather than
    // dropping the relation silently.
    for (from, to, _, _) in &edges.clone() {
        for id in [from, to] {
            if !boxes.iter().any(|b| &b.id == id) {
                let color = boxes.len();
                boxes.push(SceneBox {
                    id: id.clone(),
                    label: id.clone(),
                    sub: String::new(),
                    color,
                });
            }
        }
    }
    Ok(layout_scene_boxes_bounded(
        title,
        &boxes,
        &edges,
        &closed_boundaries,
    ))
}

fn parse_block_diagram(
    title: Option<String>,
    lines: &[SceneLine],
) -> Result<SceneDiagram, String> {
    // (id, label, shape, span)
    let mut blocks: Vec<(String, String, MindShape, usize)> = Vec::new();
    let mut edges: Vec<(String, String, String)> = Vec::new();
    let mut columns: Option<usize> = None;
    let mut groups: Vec<String> = Vec::new();
    let mut in_group: Vec<String> = Vec::new();
    let add_block = |blocks: &mut Vec<(String, String, MindShape, usize)>,
                     token: &str|
     -> Option<String> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        if let Some(rest) = token.strip_prefix("space") {
            let span = rest
                .trim()
                .strip_prefix(':')
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 12);
            let id = format!("__space{}", blocks.len());
            blocks.push((id.clone(), String::new(), MindShape::Default, span));
            return Some(id);
        }
        // `id:span` suffix (block width in columns).
        let (token, span) = match token.rsplit_once(':') {
            Some((head, tail)) if tail.trim().parse::<usize>().is_ok() && !head.contains('[') => {
                (head.trim(), tail.trim().parse::<usize>().unwrap_or(1).clamp(1, 12))
            }
            _ => (token, 1),
        };
        let (label, shape, _) = mindmap_parse(token);
        let id_len = scan_flow_id(token);
        let id = if id_len > 0 {
            token[..id_len].to_string()
        } else {
            label.clone()
        };
        if id.is_empty() {
            return None;
        }
        if !blocks.iter().any(|(b, _, _, _)| b == &id) {
            blocks.push((id.clone(), label, shape, span));
        }
        Some(id)
    };
    for line in lines {
        let text = line.text.trim();
        if let Some(rest) = text.strip_prefix("columns ") {
            columns = rest.trim().parse::<usize>().ok().filter(|c| *c > 0);
            continue;
        }
        if text == "end" {
            in_group.pop();
            continue;
        }
        if let Some(rest) = text.strip_prefix("block:") {
            // `block:groupId` / `block:groupId:span` opens a group;
            // its members follow until `end`. The group itself is a
            // spanning labelled block in the grid.
            let mut parts = rest.split(':');
            let gid = parts.next().unwrap_or("").trim().to_string();
            let span = parts
                .next()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 12);
            if gid.is_empty() {
                return Err(format!("bad block group '{text}'"));
            }
            groups.push(gid.clone());
            in_group.push(gid.clone());
            if !blocks.iter().any(|(b, _, _, _)| b == &gid) {
                blocks.push((gid, format!("▣ {}", in_group.last().unwrap()), MindShape::Square, span));
            }
            continue;
        }
        // Edge line: contains an arrow operator between block ids.
        let arrow = ["-->", "---", "-.->", "==>", "--x", "--o"]
            .iter()
            .find(|op| text.contains(**op));
        if let Some(op) = arrow {
            let mut sides = text.splitn(2, op);
            let from_tok = sides.next().unwrap_or("").trim();
            let to_part = sides.next().unwrap_or("").trim();
            // Optional `|label|` before the target.
            let (label, to_tok) = if let Some(rest) = to_part.strip_prefix('|') {
                match rest.find('|') {
                    Some(end) => (rest[..end].trim().to_string(), rest[end + 1..].trim()),
                    None => (String::new(), to_part),
                }
            } else {
                (String::new(), to_part)
            };
            let from = add_block(&mut blocks, from_tok);
            let to = add_block(&mut blocks, to_tok.split_whitespace().next().unwrap_or(""));
            if let (Some(f), Some(t)) = (from, to) {
                edges.push((f, t, label));
                continue;
            }
            return Err(format!("bad block edge '{text}'"));
        }
        // Block declarations, space-separated (labels may contain
        // spaces inside brackets/quotes).
        let mut rest = text;
        let mut any = false;
        while !rest.trim().is_empty() {
            rest = rest.trim_start();
            // One token: id plus optional shape label.
            let id_len = scan_flow_id(rest);
            if id_len == 0 {
                break;
            }
            let mut end = id_len;
            let tail = &rest[end..];
            for (open, close) in [
                ("((", "))"),
                ("))", "(("),
                ("{{", "}}"),
                ("[", "]"),
                ("(", ")"),
                ("{", "}"),
            ] {
                if tail.starts_with(open) {
                    if let Some(c) = tail[open.len()..].find(close) {
                        end += open.len() + c + close.len();
                    }
                    break;
                }
            }
            // Optional `:span`.
            if rest[end..].starts_with(':') {
                let digits: usize = rest[end + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .map(|c| c.len_utf8())
                    .sum();
                if digits > 0 {
                    end += 1 + digits;
                }
            }
            if add_block(&mut blocks, &rest[..end]).is_some() {
                any = true;
            }
            rest = &rest[end..];
        }
        if !any {
            return Err(format!("unrecognized block-beta line '{text}'"));
        }
    }
    let visible: Vec<&(String, String, MindShape, usize)> =
        blocks.iter().filter(|(_, l, _, _)| !l.is_empty()).collect();
    if visible.is_empty() {
        return Err("block diagram contains no blocks".to_string());
    }
    let cols = columns
        .unwrap_or_else(|| (blocks.len() as f32).sqrt().ceil() as usize)
        .clamp(1, 12);
    let cell_w = blocks
        .iter()
        .map(|(_, l, _, _)| scene_measure(l, 14.0))
        .fold(110.0f32, f32::max)
        + 32.0;
    let cell_w = cell_w.clamp(130.0, 280.0);
    let cell_h = 56.0f32;
    let gap = 18.0f32;
    // Place blocks row-wise honouring spans.
    let mut placed: Vec<(String, f32, f32, f32)> = Vec::new(); // id,x,y,w
    let (mut col, mut row) = (0usize, 0usize);
    for (id, _, _, span) in &blocks {
        let span = (*span).min(cols);
        if col + span > cols {
            col = 0;
            row += 1;
        }
        let x = MARGIN + col as f32 * (cell_w + gap);
        let y = MARGIN + row as f32 * (cell_h + gap);
        let w = span as f32 * cell_w + (span - 1) as f32 * gap;
        placed.push((id.clone(), x, y, w));
        col += span;
        if col >= cols {
            col = 0;
            row += 1;
        }
    }
    let rows = row + 1;
    let width = MARGIN * 2.0 + cols as f32 * cell_w + (cols - 1) as f32 * gap;
    let height = MARGIN * 2.0 + rows as f32 * cell_h + (rows - 1) as f32 * gap + 8.0;
    let centre_of = |id: &str| -> Option<(f32, f32)> {
        placed
            .iter()
            .find(|(p, _, _, _)| p == id)
            .map(|(_, x, y, w)| (x + w / 2.0, y + cell_h / 2.0))
    };
    let mut prims: Vec<ScenePrim> = Vec::new();
    let mut labels: Vec<ScenePrim> = Vec::new();
    for (from, to, label) in &edges {
        if let (Some((x1, y1)), Some((x2, y2))) = (centre_of(from), centre_of(to)) {
            prims.push(scene_line(x1, y1, x2, y2, "#555555", 1.5, false));
            if !label.is_empty() {
                labels.push(scene_text_color(
                    (x1 + x2) / 2.0,
                    (y1 + y2) / 2.0 - 6.0,
                    label,
                    11.0,
                    SceneAnchor::Middle,
                    false,
                    "#555555",
                ));
            }
        }
    }
    for (i, (id, label, shape, _)) in blocks.iter().enumerate() {
        if label.is_empty() {
            continue; // space
        }
        let (_, x, y, w) = &placed[i];
        let (x, y, w) = (*x, *y, *w);
        match shape {
            MindShape::Circle => {
                let pts: Vec<(f32, f32)> = (0..28)
                    .map(|k| {
                        let a = k as f32 * std::f32::consts::TAU / 28.0;
                        (x + w / 2.0 + (w / 2.0) * a.cos(), y + cell_h / 2.0 + (cell_h / 2.0) * a.sin())
                    })
                    .collect();
                prims.push(scene_polygon_w(pts, scene_light(i), scene_dark(i), 2.0));
            }
            MindShape::Hexagon => {
                let inset = 16.0f32.min(w / 4.0);
                prims.push(scene_polygon_w(
                    vec![
                        (x + inset, y),
                        (x + w - inset, y),
                        (x + w, y + cell_h / 2.0),
                        (x + w - inset, y + cell_h),
                        (x + inset, y + cell_h),
                        (x, y + cell_h / 2.0),
                    ],
                    scene_light(i),
                    scene_dark(i),
                    2.0,
                ));
            }
            MindShape::Rounded => {
                prims.push(scene_rect(x, y, w, cell_h, scene_light(i), scene_dark(i), cell_h / 2.0));
            }
            MindShape::Square => {
                prims.push(scene_rect_w(x, y, w, cell_h, scene_light(i), scene_dark(i), 0.0, 2.0));
            }
            _ => {
                prims.push(scene_rect(x, y, w, cell_h, scene_light(i), scene_dark(i), 8.0));
            }
        }
        let _ = id;
        prims.push(scene_text(
            x + w / 2.0,
            y + cell_h / 2.0 + 5.0,
            label,
            14.0,
            SceneAnchor::Middle,
            false,
        ));
    }
    prims.extend(labels);
    let _ = groups;
    Ok(finish_scene(title, width, height, prims))
}

/// Packet diagram caps: a few dozen input bytes (`0-99999999: "x"`)
/// must not amplify into gigabytes of SVG rows.
const MAX_PACKET_BITS: u64 = 8192; // 256 rows of 32 bits
const MAX_PACKET_SEGMENTS: u64 = 16384;

fn parse_packet(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    // (start_bit, end_bit_inclusive, label)
    let mut fields: Vec<(u64, u64, String)> = Vec::new();
    let mut next_bit: u64 = 0;
    let mut segments: u64 = 0;
    for line in lines {
        let text = line.text.trim();
        let Some((range, label)) = text.split_once(':') else {
            return Err(format!("unrecognized packet line '{text}'"));
        };
        let range = range.trim();
        let label = clean_label(label);
        let (start, end) = if let Some(count) = range.strip_prefix('+') {
            // `+16: "Field"` — next 16 bits.
            let count: u64 = count
                .trim()
                .parse()
                .map_err(|_| format!("bad packet field width '{text}'"))?;
            if count == 0 {
                return Err(format!("packet field width is zero: '{text}'"));
            }
            let end = next_bit
                .checked_add(count - 1)
                .ok_or_else(|| format!("packet field width too large: '{text}'"))?;
            (next_bit, end)
        } else if let Some((a, b)) = range.split_once('-') {
            let a: u64 = a
                .trim()
                .parse()
                .map_err(|_| format!("bad packet bit range '{text}'"))?;
            let b: u64 = b
                .trim()
                .parse()
                .map_err(|_| format!("bad packet bit range '{text}'"))?;
            if b < a {
                return Err(format!("packet bit range ends before it starts: '{text}'"));
            }
            (a, b)
        } else {
            let a: u64 = range
                .parse()
                .map_err(|_| format!("bad packet bit range '{text}'"))?;
            (a, a)
        };
        if end >= MAX_PACKET_BITS {
            return Err(format!(
                "packet bit range exceeds {MAX_PACKET_BITS} bits: '{text}'"
            ));
        }
        // Rows this field spans (segment prims), capped in total so
        // many overlapping wide fields cannot amplify either.
        segments = segments.saturating_add(end / 32 - start / 32 + 1);
        if segments > MAX_PACKET_SEGMENTS {
            return Err("packet diagram has too many field segments".to_string());
        }
        next_bit = end.checked_add(1).ok_or_else(|| {
            format!("packet bit range too large: '{text}'")
        })?;
        fields.push((start, end, label));
    }
    if fields.is_empty() {
        return Err("packet diagram contains no fields".to_string());
    }
    let max_bit = fields.iter().map(|(_, e, _)| *e).max().unwrap_or(0);
    let rows = (max_bit / 32 + 1) as usize;
    let bit_w = 22.0f32;
    let row_h = 52.0f32;
    let width = MARGIN * 2.0 + 32.0 * bit_w;
    let height = MARGIN * 2.0 + rows as f32 * (row_h + 16.0);
    let mut prims: Vec<ScenePrim> = Vec::new();
    // Bit numbers along the top of each row (every 8 bits + row start).
    for row in 0..rows {
        let y = MARGIN + row as f32 * (row_h + 16.0);
        for bit in (0..32).step_by(8) {
            prims.push(scene_text_color(
                MARGIN + bit as f32 * bit_w,
                y + 12.0,
                &format!("{}", row * 32 + bit),
                10.0,
                SceneAnchor::Start,
                false,
                "#555555",
            ));
        }
    }
    for (i, (start, end, label)) in fields.iter().enumerate() {
        let mut bit = *start;
        let mut first_segment = true;
        while bit <= *end {
            let row = (bit / 32) as usize;
            let col = (bit % 32) as f32;
            let seg_end = (*end).min(
                (row as u64)
                    .checked_add(1)
                    .and_then(|r| r.checked_mul(32))
                    .map(|v| v - 1)
                    .unwrap_or(u64::MAX),
            );
            let seg_bits = (seg_end - bit + 1) as f32;
            let x = MARGIN + col * bit_w;
            let y = MARGIN + row as f32 * (row_h + 16.0) + 16.0;
            let w = seg_bits * bit_w;
            prims.push(scene_rect(x, y, w, row_h - 8.0, scene_light(i), scene_dark(i), 0.0));
            if first_segment && w > scene_measure(label, 12.0) + 8.0 {
                prims.push(scene_text(
                    x + w / 2.0,
                    y + (row_h - 8.0) / 2.0 + 4.0,
                    label,
                    12.0,
                    SceneAnchor::Middle,
                    false,
                ));
            } else if first_segment && w > 30.0 {
                // Too narrow for the full label at 12px: still show
                // it (smaller) rather than dropping the field name.
                prims.push(scene_text(
                    x + w / 2.0,
                    y + (row_h - 8.0) / 2.0 + 4.0,
                    label,
                    9.0,
                    SceneAnchor::Middle,
                    false,
                ));
            }
            first_segment = false;
            match seg_end.checked_add(1) {
                Some(next) => bit = next,
                None => break,
            }
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

fn parse_architecture(
    title: Option<String>,
    lines: &[SceneLine],
) -> Result<SceneDiagram, String> {
    // (id, label, icon, group)
    let mut services: Vec<(String, String, String, Option<String>)> = Vec::new();
    // (id, label, parent group id) — nested groups supported (v19).
    let mut groups: Vec<(String, String, Option<String>)> = Vec::new();
    let mut edges: Vec<(String, String, String, bool)> = Vec::new();
    let parse_member = |rest: &str| -> Option<(String, String, String, Option<String>)> {
        // `id(icon)[Label] in group` / `id[Label]` / `id`
        let rest = rest.trim();
        let id_len = scan_flow_id(rest);
        if id_len == 0 {
            return None;
        }
        let id = rest[..id_len].to_string();
        let mut tail = rest[id_len..].trim();
        let mut icon = String::new();
        if let Some(stripped) = tail.strip_prefix('(') {
            if let Some(close) = stripped.find(')') {
                icon = stripped[..close].trim().to_string();
                tail = stripped[close + 1..].trim();
            }
        }
        let mut label = id.clone();
        if let Some(stripped) = tail.strip_prefix('[') {
            if let Some(close) = stripped.rfind(']') {
                label = clean_label(&stripped[..close]);
                tail = stripped[close + 1..].trim();
            }
        }
        let group = tail
            .strip_prefix("in ")
            .map(|g| g.trim().split_whitespace().next().unwrap_or("").to_string())
            .filter(|g| !g.is_empty());
        Some((id, label, icon, group))
    };
    for line in lines {
        let text = line.text.trim();
        if let Some(rest) = text.strip_prefix("group ") {
            let Some((id, label, _, parent)) = parse_member(rest) else {
                return Err(format!("bad architecture group '{text}'"));
            };
            groups.push((id, label, parent));
            continue;
        }
        if let Some(rest) = text.strip_prefix("service ") {
            let Some(member) = parse_member(rest) else {
                return Err(format!("bad architecture service '{text}'"));
            };
            services.push(member);
            continue;
        }
        if let Some(rest) = text.strip_prefix("junction ") {
            let Some((id, _, _, group)) = parse_member(rest) else {
                return Err(format!("bad architecture junction '{text}'"));
            };
            services.push((id.clone(), "●".to_string(), "junction".to_string(), group));
            continue;
        }
        // Edge: `a:L -- R:b`, `a:T --> B:b`, `a{group}:B -- T:b{group}`
        let arrow = ["<-->", "-->", "<--", "--"]
            .iter()
            .find(|op| text.contains(**op));
        if let Some(op) = arrow {
            let mut sides = text.splitn(2, op);
            let clean_end = |s: &str| -> String {
                let s = s.trim();
                // Drop `{group}` and `:L/R/T/B` side markers.
                let s = s.split('{').next().unwrap_or(s);
                let s = s.split(':').next().unwrap_or(s);
                s.trim().to_string()
            };
            let from = clean_end(sides.next().unwrap_or(""));
            let to_raw = sides.next().unwrap_or("").trim();
            // Target may start with a side marker `R:b`.
            let to_part = match to_raw.split_once(':') {
                Some((side, rest))
                    if side.trim().len() == 1
                        && "LRTB".contains(side.trim()) =>
                {
                    rest
                }
                _ => to_raw,
            };
            let to = clean_end(to_part);
            if from.is_empty() || to.is_empty() {
                return Err(format!("bad architecture edge '{text}'"));
            }
            edges.push((from, to, String::new(), false));
            continue;
        }
        return Err(format!("unrecognized architecture line '{text}'"));
    }
    if services.is_empty() {
        return Err("architecture diagram contains no services".to_string());
    }
    // Degrade malformed group nesting instead of silently
    // dropping services (v19 review B-7): a group cycle
    // (`group a in b` + `group b in a`), a self-parent, or a
    // parent that does not exist used to make every group
    // non-top-level, so no column was drawn for them and their
    // services vanished (edges pointed at the origin). Groups
    // nested deeper than the draw recursion (8) lost their
    // services the same way. Reparent such groups to the top
    // level: everything stays visible, just flatter.
    {
        let known: std::collections::HashSet<&str> =
            groups.iter().map(|(id, _, _)| id.as_str()).collect();
        let parent_of: std::collections::HashMap<&str, Option<&str>> = groups
            .iter()
            .map(|(id, _, parent)| (id.as_str(), parent.as_deref()))
            .collect();
        // Depth of each group following parent links; `None`
        // when the chain cycles or leaves the known groups.
        let depth_of = |start: &str| -> Option<usize> {
            let mut depth = 0usize;
            let mut cur = start;
            let mut seen = std::collections::HashSet::new();
            loop {
                if !seen.insert(cur) {
                    return None; // cycle
                }
                match parent_of.get(cur) {
                    Some(Some(parent)) if known.contains(parent) => {
                        depth += 1;
                        cur = parent;
                    }
                    Some(Some(_)) => return None, // unknown parent
                    Some(None) => return Some(depth),
                    None => return None,
                }
            }
        };
        let depths: Vec<Option<usize>> =
            groups.iter().map(|(id, _, _)| depth_of(id)).collect();
        for (group, depth) in groups.iter_mut().zip(depths.iter()) {
            if depth.is_none_or(|d| d > 8) {
                group.2 = None;
            }
        }
    }
    // Layout: one column per top-level group (plus an ungrouped
    // column); nested groups render as containers inside their
    // parent column (v19). Edges draw over containers but under
    // service boxes, so they no longer cross the boxes.
    let box_w = services
        .iter()
        .map(|(_, l, icon, _)| scene_measure(l, 14.0).max(scene_measure(icon, 11.0)))
        .fold(120.0f32, f32::max)
        + 36.0;
    let box_w = box_w.clamp(140.0, 280.0);
    let box_h = 58.0f32;
    let col_gap = 64.0f32;
    let group_ids: Vec<&str> = groups.iter().map(|(id, _, _)| id.as_str()).collect();
    let is_top = |parent: &Option<String>| match parent {
        None => true,
        Some(p) => !group_ids.contains(&p.as_str()),
    };
    // Columns: (group id or None for ungrouped, label)
    let mut columns: Vec<(Option<String>, String)> = groups
        .iter()
        .filter(|(_, _, parent)| is_top(parent))
        .map(|(id, label, _)| (Some(id.clone()), label.clone()))
        .collect();
    columns.push((None, String::new()));
    // Drop empty columns (no direct/nested services).
    let group_has_services = |gid: &str, groups: &[(String, String, Option<String>)]| -> bool {
        let mut stack = vec![gid.to_string()];
        let mut seen = std::collections::HashSet::new();
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if services.iter().any(|(_, _, _, g)| g.as_deref() == Some(cur.as_str())) {
                return true;
            }
            for (id, _, parent) in groups {
                if parent.as_deref() == Some(cur.as_str()) {
                    stack.push(id.clone());
                }
            }
        }
        false
    };
    columns.retain(|(gid, _)| match gid {
        Some(g) => group_has_services(g, &groups),
        None => services.iter().any(|(_, _, _, g)| {
            g.as_ref().is_none_or(|g| !group_ids.contains(&g.as_str()))
        }),
    });
    if columns.is_empty() {
        columns.push((None, String::new()));
    }
    fn arch_group_height(
        gid: &str,
        groups: &[(String, String, Option<String>)],
        services: &[(String, String, String, Option<String>)],
        box_h: f32,
        depth: usize,
    ) -> f32 {
        if depth > 8 {
            return 40.0;
        }
        let direct = services
            .iter()
            .filter(|(_, _, _, g)| g.as_deref() == Some(gid))
            .count();
        let mut h = 40.0 + direct as f32 * (box_h + 30.0);
        for (id, _, parent) in groups {
            if parent.as_deref() == Some(gid) {
                h += arch_group_height(id, groups, services, box_h, depth + 1) + 16.0;
            }
        }
        h
    }
    fn arch_group_depth(
        gid: &str,
        groups: &[(String, String, Option<String>)],
        depth: usize,
    ) -> usize {
        if depth > 8 {
            return depth;
        }
        let mut best = depth;
        for (id, _, parent) in groups {
            if parent.as_deref() == Some(gid) {
                best = best.max(arch_group_depth(id, groups, depth + 1));
            }
        }
        best
    }
    #[allow(clippy::too_many_arguments)]
    fn arch_draw_group(
        gid: &str,
        label: &str,
        x: f32,
        y: f32,
        w: f32,
        groups: &[(String, String, Option<String>)],
        services: &[(String, String, String, Option<String>)],
        box_w: f32,
        box_h: f32,
        centres: &mut [(f32, f32)],
        containers: &mut Vec<ScenePrim>,
        boxes: &mut Vec<ScenePrim>,
        depth: usize,
    ) -> f32 {
        let h = arch_group_height(gid, groups, services, box_h, 0);
        containers.push(scene_rect(x, y, w, h, "#f7f7f7", "#888888", 10.0));
        containers.push(scene_text(
            x + w / 2.0,
            y + 24.0,
            label,
            13.0,
            SceneAnchor::Middle,
            true,
        ));
        let mut cy = y + 40.0;
        for (si, (_, slabel, icon, group)) in services.iter().enumerate() {
            if group.as_deref() != Some(gid) {
                continue;
            }
            let bx = x + (w - box_w) / 2.0;
            centres[si] = (bx + box_w / 2.0, cy + box_h / 2.0);
            boxes.push(scene_rect(bx, cy, box_w, box_h, scene_light(si), scene_dark(si), 8.0));
            let ly = if icon.is_empty() {
                cy + box_h / 2.0 + 5.0
            } else {
                cy + box_h / 2.0 - 2.0
            };
            boxes.push(scene_text(bx + box_w / 2.0, ly, slabel, 14.0, SceneAnchor::Middle, true));
            if !icon.is_empty() {
                let shown = match icon_glyph(icon) {
                    Some(g) => format!("{g} ({icon})"),
                    None => format!("({icon})"),
                };
                boxes.push(scene_text_color(
                    bx + box_w / 2.0,
                    cy + box_h / 2.0 + 16.0,
                    &shown,
                    11.0,
                    SceneAnchor::Middle,
                    false,
                    "#555555",
                ));
            }
            cy += box_h + 30.0;
        }
        if depth <= 8 {
            for (id, clabel, parent) in groups {
                if parent.as_deref() == Some(gid) {
                    let child_h = arch_draw_group(
                        id,
                        clabel,
                        x + 10.0,
                        cy,
                        w - 20.0,
                        groups,
                        services,
                        box_w,
                        box_h,
                        centres,
                        containers,
                        boxes,
                        depth + 1,
                    );
                    cy += child_h + 16.0;
                }
            }
        }
        h
    }
    let col_widths: Vec<f32> = columns
        .iter()
        .map(|(gid, _)| match gid {
            Some(g) => box_w + 28.0 + arch_group_depth(g, &groups, 0) as f32 * 20.0,
            None => box_w + 28.0,
        })
        .collect();
    let width = MARGIN * 2.0
        + col_widths.iter().sum::<f32>()
        + (columns.len().saturating_sub(1)) as f32 * col_gap;
    let mut centres: Vec<(f32, f32)> = vec![(0.0, 0.0); services.len()];
    let mut containers: Vec<ScenePrim> = Vec::new();
    let mut boxes: Vec<ScenePrim> = Vec::new();
    let mut max_h = 0.0f32;
    let mut gx = MARGIN;
    for (ci, (gid, glabel)) in columns.iter().enumerate() {
        let cw = col_widths[ci];
        match gid {
            Some(g) => {
                let h = arch_draw_group(
                    g,
                    glabel,
                    gx,
                    MARGIN,
                    cw,
                    &groups,
                    &services,
                    box_w,
                    box_h,
                    &mut centres,
                    &mut containers,
                    &mut boxes,
                    0,
                );
                max_h = max_h.max(h);
            }
            None => {
                let mut cy = MARGIN + 40.0;
                for (si, (_, label, icon, group)) in services.iter().enumerate() {
                    let ungrouped = group
                        .as_ref()
                        .is_none_or(|g| !group_ids.contains(&g.as_str()));
                    if !ungrouped {
                        continue;
                    }
                    let x = gx + 14.0;
                    centres[si] = (x + box_w / 2.0, cy + box_h / 2.0);
                    boxes.push(scene_rect(x, cy, box_w, box_h, scene_light(si), scene_dark(si), 8.0));
                    let ly = if icon.is_empty() {
                        cy + box_h / 2.0 + 5.0
                    } else {
                        cy + box_h / 2.0 - 2.0
                    };
                    boxes.push(scene_text(x + box_w / 2.0, ly, label, 14.0, SceneAnchor::Middle, true));
                    if !icon.is_empty() {
                        let shown = match icon_glyph(icon) {
                            Some(g) => format!("{g} ({icon})"),
                            None => format!("({icon})"),
                        };
                        boxes.push(scene_text_color(
                            x + box_w / 2.0,
                            cy + box_h / 2.0 + 16.0,
                            &shown,
                            11.0,
                            SceneAnchor::Middle,
                            false,
                            "#555555",
                        ));
                    }
                    cy += box_h + 30.0;
                }
                max_h = max_h.max(cy - MARGIN);
            }
        }
        gx += cw + col_gap;
    }
    let height = MARGIN * 2.0 + max_h;
    let mut prims: Vec<ScenePrim> = containers;
    for (from, to, _, _) in &edges {
        let fi = services.iter().position(|(id, _, _, _)| id == from);
        let ti = services.iter().position(|(id, _, _, _)| id == to);
        if let (Some(fi), Some(ti)) = (fi, ti) {
            let (x1, y1) = centres[fi];
            let (x2, y2) = centres[ti];
            prims.push(scene_line(x1, y1, x2, y2, "#555555", 1.5, false));
        }
    }
    prims.extend(boxes);
    Ok(finish_scene(title, width, height, prims))
}

fn parse_kanban(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    // (column name, cards) card = (label, meta)
    let mut columns: Vec<(String, Vec<(String, String)>)> = Vec::new();
    if lines.is_empty() {
        return Err("kanban contains no columns".to_string());
    }
    let base_indent = lines.iter().map(|l| l.indent).min().unwrap_or(0);
    for line in lines {
        let text = line.text.trim();
        if line.indent <= base_indent {
            // Column header: `Todo` or `id[Todo]`.
            let (_, label) = parse_id_label(text);
            columns.push((label, Vec::new()));
            continue;
        }
        if columns.is_empty() {
            return Err("kanban card before any column".to_string());
        }
        // Card: `[Task]`, `id[Task]`, optionally `@{ ticket: X, ... }`.
        let (card_part, meta) = match text.split_once("@{") {
            Some((head, tail)) => {
                let meta = tail.trim().trim_end_matches('}').trim();
                let mut bits: Vec<String> = Vec::new();
                for part in split_top_level(meta, ',') {
                    if let Some((k, v)) = part.split_once(':') {
                        bits.push(format!("{}: {}", k.trim(), clean_label(v)));
                    }
                }
                (head.trim(), bits.join(" · "))
            }
            None => (text, String::new()),
        };
        let (_, label) = parse_id_label(card_part);
        if label.is_empty() {
            return Err(format!("kanban card without a label: '{text}'"));
        }
        columns.last_mut().unwrap().1.push((label, meta));
    }
    if columns.is_empty() {
        return Err("kanban contains no columns".to_string());
    }
    let col_w = columns
        .iter()
        .flat_map(|(name, cards)| {
            std::iter::once(scene_measure(name, 14.0)).chain(
                cards
                    .iter()
                    .map(|(l, m)| scene_measure(l, 13.0).max(scene_measure(m, 11.0))),
            )
        })
        .fold(150.0f32, f32::max)
        + 32.0;
    let col_w = col_w.clamp(180.0, 340.0);
    let max_cards = columns.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
    let card_h = 52.0f32;
    let width = MARGIN * 2.0 + columns.len() as f32 * col_w + (columns.len() - 1) as f32 * 18.0;
    let height = MARGIN * 2.0 + 44.0 + max_cards as f32 * (card_h + 12.0) + 12.0;
    let mut prims: Vec<ScenePrim> = Vec::new();
    for (ci, (name, cards)) in columns.iter().enumerate() {
        let x = MARGIN + ci as f32 * (col_w + 18.0);
        prims.push(scene_rect(
            x,
            MARGIN,
            col_w,
            height - MARGIN * 2.0,
            "#f7f7f7",
            scene_dark(ci),
            10.0,
        ));
        prims.push(scene_rect(x, MARGIN, col_w, 38.0, scene_light(ci), scene_dark(ci), 10.0));
        prims.push(scene_text(
            x + col_w / 2.0,
            MARGIN + 25.0,
            &format!("{} ({})", name, cards.len()),
            14.0,
            SceneAnchor::Middle,
            true,
        ));
        for (ri, (label, meta)) in cards.iter().enumerate() {
            let y = MARGIN + 50.0 + ri as f32 * (card_h + 12.0);
            prims.push(scene_rect(
                x + 10.0,
                y,
                col_w - 20.0,
                card_h,
                "#ffffff",
                scene_dark(ci),
                6.0,
            ));
            let ly = if meta.is_empty() {
                y + card_h / 2.0 + 5.0
            } else {
                y + 22.0
            };
            prims.push(scene_text(x + 22.0, ly, label, 13.0, SceneAnchor::Start, false));
            if !meta.is_empty() {
                prims.push(scene_text_color(
                    x + 22.0,
                    y + 40.0,
                    meta,
                    11.0,
                    SceneAnchor::Start,
                    false,
                    "#555555",
                ));
            }
        }
    }
    Ok(finish_scene(title, width, height, prims))
}

fn parse_requirement(
    title: Option<String>,
    lines: &[SceneLine],
) -> Result<SceneDiagram, String> {
    let mut boxes: Vec<SceneBox> = Vec::new();
    let mut edges: Vec<(String, String, String, bool)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in lines {
        let text = line.text.trim();
        if text == "}" {
            current = None;
            continue;
        }
        if let Some(idx) = current {
            // Property inside a requirement/element block.
            if let Some((key, value)) = text.split_once(':') {
                let bit = format!("{}: {}", key.trim(), value.trim());
                if boxes[idx].sub.is_empty() {
                    boxes[idx].sub = bit;
                } else {
                    boxes[idx].sub = format!("{} · {}", boxes[idx].sub, bit);
                }
                continue;
            }
            continue;
        }
        // Relation: `a - satisfies -> b` / `a <- satisfies - b`.
        let rel = ["contains", "copies", "derives", "satisfies", "verifies", "refines", "traces"]
            .iter()
            .find(|r| text.contains(&format!(" {r} ")));
        if let Some(kind) = rel {
            let cleaned = text.replace('-', " ").replace('>', " ").replace('<', " ");
            let words: Vec<&str> = cleaned.split_whitespace().collect();
            // words: [from, kind, to] after removing dashes/arrows.
            if words.len() >= 3 {
                let reverse = text.contains("<-");
                let (from, to) = if reverse {
                    (words[2].to_string(), words[0].to_string())
                } else {
                    (words[0].to_string(), words[2].to_string())
                };
                edges.push((from, to, format!("«{kind}»"), false));
                continue;
            }
            return Err(format!("bad requirement relation '{text}'"));
        }
        // Declaration: `requirement id {`, `element id {`, also
        // functionalRequirement / interfaceRequirement / etc.
        let mut parts = text.split_whitespace();
        let kind = parts.next().unwrap_or("");
        let id = parts.next().unwrap_or("").trim_end_matches('{');
        if kind.is_empty() || id.is_empty() {
            return Err(format!("unrecognized requirementDiagram line '{text}'"));
        }
        let color = boxes.len();
        boxes.push(SceneBox {
            id: id.to_string(),
            label: id.to_string(),
            sub: format!("«{kind}»"),
            color,
        });
        if text.contains('{') && !text.contains('}') {
            current = Some(boxes.len() - 1);
        }
    }
    if boxes.is_empty() {
        return Err("requirementDiagram contains no requirements".to_string());
    }
    for (from, to, _, _) in &edges.clone() {
        for id in [from, to] {
            if !boxes.iter().any(|b| &b.id == id) {
                let color = boxes.len();
                boxes.push(SceneBox {
                    id: id.clone(),
                    label: id.clone(),
                    sub: String::new(),
                    color,
                });
            }
        }
    }
    Ok(layout_scene_boxes(title, &boxes, &edges))
}

fn parse_venn(title: Option<String>, lines: &[SceneLine]) -> Result<SceneDiagram, String> {
    // (id, label, size)
    let mut sets: Vec<(String, String, Option<f64>)> = Vec::new();
    // (member ids, label, size)
    let mut unions: Vec<(Vec<String>, String, Option<f64>)> = Vec::new();
    for line in lines {
        let text = line.text.trim();
        let (head, size) = match text.rsplit_once(':') {
            Some((h, v)) if v.trim().parse::<f64>().is_ok() => {
                // `inf`/`NaN` parse as f64 but are not sizes:
                // inf/inf made the radius NaN and the whole
                // diagram silently blank (v19 review B-7).
                // Treat a non-finite size as unsized.
                (
                    h.trim(),
                    v.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
                )
            }
            _ => (text, None),
        };
        if let Some(rest) = head.strip_prefix("set ") {
            let (id, label) = parse_id_label(rest.trim());
            if id.is_empty() {
                return Err(format!("bad venn set '{text}'"));
            }
            sets.push((id, label, size));
            continue;
        }
        if let Some(rest) = head.strip_prefix("union ") {
            // `union A,B["Both"]` or `union A,B`
            let (ids_part, label) = match rest.find('[') {
                Some(open) => {
                    let close = rest.rfind(']').unwrap_or(rest.len());
                    (
                        rest[..open].trim().to_string(),
                        clean_label(&rest[open + 1..close]),
                    )
                }
                None => (rest.trim().to_string(), String::new()),
            };
            let ids: Vec<String> = ids_part
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if ids.len() < 2 {
                return Err(format!("venn union needs at least two sets: '{text}'"));
            }
            unions.push((ids, label, size));
            continue;
        }
        return Err(format!("unrecognized venn line '{text}'"));
    }
    if sets.is_empty() {
        return Err("venn diagram contains no sets".to_string());
    }
    // Radius scales with sqrt(size) so circle *area* tracks the
    // declared size (v19; was a fixed radius for every set).
    // Unsized sets take the median radius; with no sizes at all
    // every set keeps the old 150.
    let max_size = sets.iter().filter_map(|(_, _, v)| *v).fold(0.0f64, f64::max);
    let radii: Vec<f32> = sets
        .iter()
        .map(|(_, _, size)| match size {
            Some(v) if max_size > 0.0 && *v > 0.0 => {
                (150.0 * (*v / max_size).sqrt() as f32).clamp(55.0, 150.0)
            }
            _ if max_size > 0.0 => 105.0,
            _ => 150.0,
        })
        .collect();
    let r = 150.0f32;
    let rad = |i: usize| radii.get(i).copied().unwrap_or(r);
    let centres: Vec<(f32, f32)> = match sets.len() {
        1 => vec![(MARGIN + rad(0) + 40.0, MARGIN + rad(0) + 20.0)],
        2 => vec![
            (MARGIN + rad(0) + 30.0, MARGIN + r + 20.0),
            (
                MARGIN + rad(0) + 30.0 + (rad(0) + rad(1)) * 0.575,
                MARGIN + r + 20.0,
            ),
        ],
        3 => vec![
            (MARGIN + rad(0) + 30.0, MARGIN + r),
            (
                MARGIN + rad(0) + 30.0 + (rad(0) + rad(1)) * 0.575,
                MARGIN + r,
            ),
            (
                MARGIN + rad(0) + 30.0 + (rad(0) + rad(1)) * 0.2875,
                MARGIN + r + (rad(2) + (rad(0) + rad(1)) / 2.0) * 0.55,
            ),
        ],
        n => (0..n)
            .map(|i| {
                (
                    MARGIN + r + 30.0 + (i % 3) as f32 * r * 1.15,
                    MARGIN + r + 20.0 + (i / 3) as f32 * r * 1.15,
                )
            })
            .collect(),
    };
    let width = centres
        .iter()
        .enumerate()
        .map(|(i, (x, _))| x + rad(i))
        .fold(0.0f32, f32::max)
        + MARGIN
        + 30.0;
    let height = centres
        .iter()
        .enumerate()
        .map(|(i, (_, y))| y + rad(i))
        .fold(0.0f32, f32::max)
        + MARGIN
        + 30.0;
    let mut prims: Vec<ScenePrim> = Vec::new();
    for (i, (_, label, size)) in sets.iter().enumerate() {
        let (cx, cy) = centres[i];
        prims.push(ScenePrim::Circle {
            cx,
            cy,
            r: rad(i),
            fill: scene_light(i).to_string(),
            stroke: scene_dark(i).to_string(),
            stroke_width: 2.0,
        });
        // Set label near the top of its circle, away from overlaps.
        let shown = match size {
            Some(v) => format!("{label} ({})", fmt_value(*v)),
            None => label.clone(),
        };
        prims.push(scene_text(cx, cy - rad(i) + 28.0, &shown, 14.0, SceneAnchor::Middle, true));
    }
    for (ids, label, size) in &unions {
        let pts: Vec<(f32, f32)> = ids
            .iter()
            .filter_map(|id| sets.iter().position(|(s, _, _)| s == id))
            .map(|i| centres[i])
            .collect();
        if pts.is_empty() {
            continue;
        }
        let cx = pts.iter().map(|p| p.0).sum::<f32>() / pts.len() as f32;
        let cy = pts.iter().map(|p| p.1).sum::<f32>() / pts.len() as f32;
        let shown = match (label.is_empty(), size) {
            (false, Some(v)) => format!("{label} ({})", fmt_value(*v)),
            (false, None) => label.clone(),
            (true, Some(v)) => fmt_value(*v),
            (true, None) => ids.join(" ∩ "),
        };
        prims.push(scene_text(cx, cy + 5.0, &shown, 13.0, SceneAnchor::Middle, true));
    }
    Ok(finish_scene(title, width, height, prims))
}

// --- Scene SVG --------------------------------------------------------------

/// Render a [`SceneDiagram`] to standalone SVG using only
/// rect/line/circle/polygon/path(M/L/Z)/text. Polylines become paths;
/// dashed strokes are emitted as short line segments (no
/// `stroke-dasharray`, matching the other diagram exporters). The
/// title, when present, is drawn centred at (`width / 2`, 36) in
/// 16px bold.
pub fn scene_to_svg(scene: &SceneDiagram) -> String {
    // Dark theme: remap prim colours (idempotent; parse-time
    // frontmatter handling already did this for parsed scenes).
    let dark_prims;
    let prims: &[ScenePrim] =
        if scene.theme.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("dark")) {
            dark_prims = {
                let mut p = scene.prims.clone();
                scene_apply_dark(&mut p);
                p
            };
            &dark_prims
        } else {
            &scene.prims
        };
    // Background / title colours are chosen directly (B6,
    // v17 fix2): the old post-hoc `replacen("#ffffff", …)`
    // rewrote the first literal occurrence anywhere in the
    // SVG, including a user label that happens to read
    // `#ffffff`. Dark wins over variables, matching the
    // prim baking order in apply_frontmatter.
    let theme_lc = scene.theme.as_deref().map(|t| t.to_ascii_lowercase());
    let bg_fill: &str = match theme_lc.as_deref() {
        Some("dark") => "#1e1e1e",
        _ => theme_var(&scene.theme_vars, &["background"]).unwrap_or(
            match theme_lc.as_deref() {
                Some("forest") => "#f0f7ee",
                Some("neutral") => "#f5f5f5",
                _ => "#ffffff",
            },
        ),
    };
    let title_fill: &str = match theme_lc.as_deref() {
        Some("dark") => "#eeeeee",
        _ => theme_var(&scene.theme_vars, &["titleColor"]).unwrap_or("#111111"),
    };
    let mut svg = svg_open(scene.width, scene.height);
    svg.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"{bg_fill}\"/>"
    ));
    if let Some(title) = &scene.title {
        if !title.is_empty() {
            svg.push_str(&format!(
                "<text x=\"{}\" y=\"36\" text-anchor=\"middle\" font-size=\"16\" font-weight=\"bold\" fill=\"{title_fill}\">{}</text>",
                fmt_num(scene.width / 2.0),
                escape_xml(title)
            ));
        }
    }
    for prim in prims {
        match prim {
            ScenePrim::Rect { x, y, w, h, fill, stroke, rx, stroke_width } => {
                svg.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    fmt_num(*x),
                    fmt_num(*y),
                    fmt_num(*w),
                    fmt_num(*h),
                    fmt_num(*rx),
                    fill,
                    stroke,
                    fmt_num(*stroke_width)
                ));
            }
            ScenePrim::Line { x1, y1, x2, y2, stroke, width, dashed } => {
                if *dashed {
                    svg_dashed_line(&mut svg, *x1, *y1, *x2, *y2, stroke, *width);
                } else {
                    svg_line(&mut svg, *x1, *y1, *x2, *y2, stroke, *width);
                }
            }
            ScenePrim::Circle { cx, cy, r, fill, stroke, stroke_width } => {
                svg.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    fmt_num(*cx),
                    fmt_num(*cy),
                    fmt_num(*r),
                    fill,
                    stroke,
                    fmt_num(*stroke_width)
                ));
            }
            ScenePrim::Polygon { points, fill, stroke, stroke_width } => {
                if points.len() >= 3 {
                    let pts: Vec<String> = points
                        .iter()
                        .map(|(x, y)| format!("{},{}", fmt_num(*x), fmt_num(*y)))
                        .collect();
                    svg.push_str(&format!(
                        "<polygon points=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
                        pts.join(" "),
                        fill,
                        stroke,
                        fmt_num(*stroke_width)
                    ));
                }
            }
            ScenePrim::Polyline { points, stroke, width, dashed } => {
                if points.len() >= 2 {
                    if *dashed {
                        svg_segments(&mut svg, points, stroke, *width, true);
                    } else {
                        let mut d = format!("M {} {}", fmt_num(points[0].0), fmt_num(points[0].1));
                        for (x, y) in &points[1..] {
                            d.push_str(&format!(" L {} {}", fmt_num(*x), fmt_num(*y)));
                        }
                        svg.push_str(&format!(
                            "<path d=\"{d}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\"/>",
                            fmt_num(*width)
                        ));
                    }
                }
            }
            ScenePrim::Text { x, y, text, size, fill, anchor, bold } => {
                let anchor = match anchor {
                    SceneAnchor::Start => "start",
                    SceneAnchor::Middle => "middle",
                    SceneAnchor::End => "end",
                };
                let weight = if *bold { " font-weight=\"bold\"" } else { "" };
                svg.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-size=\"{}\"{weight} fill=\"{}\">{}</text>",
                    fmt_num(*x),
                    fmt_num(*y),
                    anchor,
                    fmt_num(*size),
                    fill,
                    escape_xml(text)
                ));
            }
        }
    }
    svg.push_str("</svg>");
    svg
}

// ---------------------------------------------------------------------------
// Gantt
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GanttStatus {
    Normal,
    Active,
    Done,
    Crit,
    Milestone,
    /// `vert` tag: vertical marker line at the task date.
    Vert,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GanttTask {
    pub name: String,
    pub id: Option<String>,
    pub start_day: i64,
    pub end_day: i64,
    /// Sub-day offsets (0.0..1.0 of a day) from `24h` / `30m`
    /// durations and `after` chains carrying them.
    pub start_frac: f64,
    pub end_frac: f64,
    pub status: GanttStatus,
    pub section: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GanttDiagram {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub tasks: Vec<GanttTask>,
    /// `excludes weekends`: weekend days do not count towards a
    /// duration and are shaded in the layout.
    pub excludes_weekends: bool,
    /// First weekend day, 0 = Sunday .. 6 = Saturday (default 6;
    /// `weekday monday` makes the weekend Monday+Tuesday, etc.).
    pub weekend_start: u8,
    /// `excludes 2026-12-25, ...`: individual excluded days
    /// (days since epoch).
    pub excluded_dates: Vec<i64>,
    /// `todayMarker` (on by default in Mermaid; `todayMarker off`
    /// hides the line).
    pub today_marker: bool,
    /// Stroke colour from `todayMarker stroke:#0f0`, if given.
    pub today_color: Option<String>,
    /// `axisFormat %Y-%m-%d` (d3 time format) for axis tick labels;
    /// `None` keeps the default `MM-DD`.
    pub axis_format: Option<String>,
    /// `tickInterval 1week` etc., in days; overrides the auto step.
    pub tick_interval_days: Option<i64>,
    /// `inclusiveEndDates`: explicit end dates include that day.
    pub inclusive_end_dates: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GanttRow {
    Section { label: String, y: f32 },
    Task {
        label: String,
        x: f32,
        y: f32,
        w: f32,
        status: GanttStatus,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct GanttLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub rows: Vec<GanttRow>,
    /// (x, label) axis ticks.
    pub ticks: Vec<(f32, String)>,
    /// Shaded excluded ranges as (x, width) in chart coordinates.
    pub excluded_bands: Vec<(f32, f32)>,
    /// X of the today marker line, when enabled and in range.
    pub today_x: Option<f32>,
    /// `vert` markers as (x, label).
    pub verts: Vec<(f32, String)>,
    pub today_color: Option<String>,
    pub label_w: f32,
    pub axis_y: f32,
    pub width: f32,
    pub height: f32,
}

// ---------------------------------------------------------------------------
// Pie
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct PieSlice {
    pub label: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PieDiagram {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub show_data: bool,
    pub slices: Vec<PieSlice>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PiePlacedSlice {
    pub label: String,
    pub value: f64,
    pub fraction: f64,
    /// Angles in radians, measured clockwise from 12 o'clock.
    pub start: f32,
    pub end: f32,
    pub color: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PieLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub show_data: bool,
    pub slices: Vec<PiePlacedSlice>,
    pub cx: f32,
    pub cy: f32,
    pub r: f32,
    pub width: f32,
    pub height: f32,
}

// ---------------------------------------------------------------------------
// Class diagram
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMember {
    /// Visibility character (`+`, `-`, `#`, `~`) or `' '` when unspecified.
    pub visibility: char,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassNode {
    pub name: String,
    /// Generic parameter from `class List~T~` (rendered `List<T>`).
    pub generic: Option<String>,
    /// Enclosing `namespace Name { ... }`, if any.
    pub namespace: Option<String>,
    /// URL from a `click` / `link` directive, if any.
    pub link: Option<String>,
    pub members: Vec<ClassMember>,
    pub is_interface: bool,
    pub is_abstract: bool,
    /// Display label from `class A["Label"]`, if given.
    pub label: Option<String>,
    /// `<<...>>` annotations in declaration order.
    pub annotations: Vec<String>,
    /// `classDef`/`cssClass`/`style` colours.
    pub style: NodeStyle,
}

impl ClassNode {
    /// Display name including the generic parameter: `List<T>`.
    pub fn display_name(&self) -> String {
        if let Some(l) = &self.label {
            return l.clone();
        }
        match &self.generic {
            Some(g) => format!("{}<{}>", self.name, g),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassRelKind {
    Inheritance,
    Realization,
    Composition,
    Aggregation,
    Association,
    Dependency,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassRelation {
    pub from: String,
    pub to: String,
    pub kind: ClassRelKind,
    pub label: Option<String>,
    /// Quoted cardinality at the `from` / `to` end (`"1"`, `"*"`).
    pub from_card: Option<String>,
    pub to_card: Option<String>,
    /// Lollipop interface circle `()` at that end.
    pub from_lollipop: bool,
    pub to_lollipop: bool,
}

/// A class-diagram `note` / `note for X "..."`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassNote {
    pub class: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassDiagram {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub classes: Vec<ClassNode>,
    pub relations: Vec<ClassRelation>,
    /// Namespace names in declaration order.
    pub namespaces: Vec<String>,
    /// Parent namespace per entry in `namespaces` (nesting).
    pub namespace_parents: Vec<Option<String>>,
    /// Display title per entry in `namespaces`.
    pub namespace_labels: Vec<String>,
    pub notes: Vec<ClassNote>,
    pub direction: FlowDir,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassPlacedNode {
    pub name: String,
    /// Display name with generic parameter (`List<T>`).
    pub display_name: String,
    pub link: Option<String>,
    pub members: Vec<ClassMember>,
    pub is_interface: bool,
    pub is_abstract: bool,
    pub annotations: Vec<String>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub style: NodeStyle,
}

/// A `namespace` group box in a class layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassPlacedNamespace {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassPlacedEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub kind: ClassRelKind,
    pub points: Vec<(f32, f32)>,
    pub from_card: Option<String>,
    pub to_card: Option<String>,
    pub from_lollipop: bool,
    pub to_lollipop: bool,
}

/// A placed class-diagram note box.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassPlacedNote {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Connector endpoint on the noted class, if any.
    pub anchor: Option<(f32, f32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub nodes: Vec<ClassPlacedNode>,
    pub edges: Vec<ClassPlacedEdge>,
    pub namespaces: Vec<ClassPlacedNamespace>,
    pub notes: Vec<ClassPlacedNote>,
    pub width: f32,
    pub height: f32,
}

// ---------------------------------------------------------------------------
// State diagram
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateKind {
    Normal,
    Fork,
    Join,
    Choice,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateNode {
    pub id: String,
    pub label: String,
    pub is_start: bool,
    pub is_end: bool,
    pub kind: StateKind,
    /// `classDef`/`class`/`style` colours.
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteSide {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateNote {
    pub state: String,
    pub side: NoteSide,
    pub text: String,
}

/// A composite state `state X { ... }`: its member states are laid
/// out inside a group box, in the composite's own `direction`
/// (a `direction` line inside the braces; default top-down).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateComposite {
    pub id: String,
    pub label: String,
    pub direction: FlowDir,
    pub members: Vec<String>,
    /// Concurrent regions separated by `--` (1 = no separator).
    pub regions: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateDiagram {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub states: Vec<StateNode>,
    pub transitions: Vec<StateTransition>,
    /// `direction LR` etc. (default top-down).
    pub direction: FlowDir,
    pub notes: Vec<StateNote>,
    pub composites: Vec<StateComposite>,
}

/// A placed composite-state group box in a state layout.
#[derive(Debug, Clone, PartialEq)]
pub struct StatePlacedGroup {
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Y coordinates of concurrent-region separator lines (`--`).
    pub separators: Vec<f32>,
}

/// A placed `note left/right of X` box in a state layout.
#[derive(Debug, Clone, PartialEq)]
pub struct StatePlacedNote {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Connector endpoint on the state box.
    pub anchor: (f32, f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatePlacedNode {
    pub id: String,
    pub label: String,
    pub is_start: bool,
    pub is_end: bool,
    pub kind: StateKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatePlacedEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub points: Vec<(f32, f32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub nodes: Vec<StatePlacedNode>,
    pub edges: Vec<StatePlacedEdge>,
    pub notes: Vec<StatePlacedNote>,
    pub groups: Vec<StatePlacedGroup>,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedNode {
    pub id: String,
    pub label: String,
    pub shape: FlowShape,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub style: EdgeStyle,
    pub points: Vec<(f32, f32)>,
    pub start_end: EdgeEnd,
    pub end_end: EdgeEnd,
    pub link_style: NodeStyle,
}

/// A placed flowchart subgraph container box.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowPlacedGroup {
    pub title: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub style: NodeStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub nodes: Vec<PlacedNode>,
    pub edges: Vec<PlacedEdge>,
    pub groups: Vec<FlowPlacedGroup>,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeqPlacedParticipant {
    pub id: String,
    pub label: String,
    pub kind: ParticipantKind,
    pub x: f32,
    /// Top of the participant box (below the title band, if any).
    pub y: f32,
    /// Actor box size (Mermaid defaults ~150x65, wider for
    /// long labels). The same box repeats at `SeqLayout::bottom_y`.
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeqRow {
    Message {
        from: usize,
        to: usize,
        y: f32,
        text: String,
        kind: SeqMessageKind,
    },
    Note {
        from: usize,
        to: usize,
        y: f32,
        h: f32,
        text: String,
    },
    LoopStart {
        y: f32,
        kind: String,
        label: String,
        fill: Option<String>,
    },
    LoopEnd { y: f32 },
    AltStart { y: f32, kind: String, label: String },
    AltElse { y: f32, label: String },
    AltEnd { y: f32 },
    Activate {
        participant: usize,
        y_start: f32,
        y_end: f32,
    },
    Create { participant: usize, y: f32 },
    Destroy { participant: usize, y: f32 },
}

/// A placed participant grouping box (full-height background).
#[derive(Debug, Clone, PartialEq)]
pub struct SeqPlacedBox {
    pub label: String,
    pub color: Option<String>,
    pub x: f32,
    pub w: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeqLayout {
    pub title: Option<String>,
    pub theme: Option<String>,
    /// Mermaid `themeVariables` (name, CSS colour), when given.
    pub theme_vars: Vec<(String, String)>,
    pub participants: Vec<SeqPlacedParticipant>,
    pub rows: Vec<SeqRow>,
    pub boxes: Vec<SeqPlacedBox>,
    /// Top of the repeated actor boxes at the foot of the
    /// lifelines (Mermaid draws the actor again at the bottom).
    pub bottom_y: f32,
    pub width: f32,
    pub height: f32,
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn strip_comment(line: &str) -> &str {
    // `%%` starts a comment running to end of line (Mermaid).
    match line.find("%%") {
        Some(i) => &line[..i],
        None => line,
    }
}

fn clean_label(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip one layer of surrounding quotes: "Label" or 'Label'.
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"'))
            || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s = s[1..s.len() - 1].to_string();
    }
    // Mermaid line breaks inside labels.
    s = s.replace("<br/>", "\n").replace("<br>", "\n").replace("<br />", "\n");
    s.trim().to_string()
}

fn is_id_char(c: char) -> bool {
    // NOTE: `-` is deliberately excluded: `A-->B` must tokenise as the
    // node `A`, the edge `-->`, then the node `B` — not as the id `A--`.
    // Unicode alphanumeric so Chinese node ids work
    // (`开始[中文] --> 结束{判断}`, mixed `node_开始`).
    c.is_alphanumeric() || c == '_'
}

/// First non-empty, non-comment line of `src`, if any.
fn first_meaningful_line(src: &str) -> Option<String> {
    for line in src.lines() {
        let t = strip_comment(line).trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    None
}

fn starts_with_word(line: &str, word: &str) -> bool {
    let t = line.trim_start();
    if !t.starts_with(word) {
        return false;
    }
    // Callers sometimes pass the word with its trailing space already
    // included (e.g. "loop "); in that case the prefix match is enough.
    if word.ends_with(char::is_whitespace) {
        return true;
    }
    match t[word.len()..].chars().next() {
        None => true,
        Some(c) => c.is_whitespace(),
    }
}

/// `stateDiagram` or `stateDiagram-v2` header (the `-v2` suffix is not a
/// word boundary, so `starts_with_word` alone does not match it).
fn is_state_header(line: &str) -> bool {
    let t = line.trim_start();
    if !t.starts_with("stateDiagram") {
        return false;
    }
    match t["stateDiagram".len()..].chars().next() {
        None => true,
        Some(c) => c.is_whitespace() || c == '-',
    }
}

fn parse_flow_dir(token: &str) -> Option<FlowDir> {
    match token.trim().to_ascii_uppercase().as_str() {
        "LR" => Some(FlowDir::LR),
        "RL" => Some(FlowDir::RL),
        "TD" => Some(FlowDir::TD),
        "TB" => Some(FlowDir::TB),
        "BT" => Some(FlowDir::BT),
        _ => None,
    }
}


/// Decode the HTML entities Mermaid allows in labels (`&amp;`,
/// `&lt;`, `&#35;`, `#35;`, ...). Unknown entities are left as-is.
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        if semi > 10 {
            out.push('&');
            rest = &tail[1..];
            continue;
        }
        let ent = &tail[1..semi];
        let decoded: Option<String> = match ent {
            "amp" => Some("&".into()),
            "lt" => Some("<".into()),
            "gt" => Some(">".into()),
            "quot" => Some("\"".into()),
            "apos" => Some("'".into()),
            "nbsp" => Some(" ".into()),
            _ => {
                let num = ent.strip_prefix('#');
                match num {
                    Some(n) => {
                        let v = if let Some(hex) = n.strip_prefix(['x', 'X']) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            n.parse::<u32>().ok()
                        };
                        v.and_then(char::from_u32).map(|c| c.to_string())
                    }
                    None => None,
                }
            }
        };
        match decoded {
            Some(d) => {
                out.push_str(&d);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Strip inline Markdown from a Mermaid markdown-string label
/// (`` `**bold** and `code`` ``): emphasis/code markers are removed,
/// links keep their text. The text itself is preserved verbatim.
fn strip_markdown_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // [text](url) -> text
        if c == '[' {
            if let Some(close) = chars[i..].iter().position(|&x| x == ']') {
                if chars.get(i + close + 1) == Some(&'(') {
                    if let Some(end) = chars[i + close..].iter().position(|&x| x == ')') {
                        out.extend(&chars[i + 1..i + close]);
                        i += close + end + 1;
                        continue;
                    }
                }
            }
        }
        if c == '*' || c == '`' {
            // Drop runs of emphasis/code markers.
            while i < chars.len() && chars[i] == c {
                i += 1;
            }
            continue;
        }
        if c == '_' {
            // `_italic_` / `__bold__` at word boundaries only, so
            // identifiers like `snake_case` survive.
            let prev_ok = out.chars().last().map(|p| !p.is_alphanumeric()).unwrap_or(true);
            let mut j = i;
            while j < chars.len() && chars[j] == '_' {
                j += 1;
            }
            let next_ok = chars.get(j).map(|n| !n.is_whitespace()).unwrap_or(false);
            if prev_ok && next_ok {
                i = j;
                continue;
            }
            out.extend(&chars[i..j]);
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Clean a flowchart label: quotes, `<br/>`, HTML entities and
/// markdown-string formatting.
fn clean_flow_label(raw: &str) -> String {
    let mut s = clean_label(raw);
    // Markdown string: "`...`" (quotes already stripped by clean_label
    // when the whole label was quoted).
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('`') && t.ends_with('`') {
        s = strip_markdown_label(&t[1..t.len() - 1]);
    } else if s.contains("**") || s.contains('`') {
        s = strip_markdown_label(&s);
    }
    decode_entities(&s).trim().to_string()
}

/// Split a line into `;`-separated statements, respecting double
/// quotes and bracket nesting (so `A["x &amp; y"]` and
/// `A["a;b"] --> B` stay whole). Empty statements are dropped.
fn split_semicolons(line: &str) -> Vec<String> {
    split_top_level(line, ';')
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Split on `;` respecting only double quotes: inside class /
/// state / ER brace blocks `;` is a statement separator too.
fn split_semicolons_quoted(line: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    for c in line.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.push(c);
            }
            ';' if !in_quote => {
                parts.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur.trim().to_string());
    parts.into_iter().filter(|p| !p.is_empty()).collect()
}

/// A Mermaid identifier token: alphanumerics, `_`, and interior `-`
/// (`node-2`), not starting/ending with `-` and without `--`.
fn is_valid_id_token(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        // Unicode alphanumeric so Chinese ids work in every diagram
        // type (`participant 甲`, `class 动物`, `静止 --> 移动`,
        // `客户 ||--o{ 订单`), as they already did in flowcharts.
        && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

// ---------------------------------------------------------------------------
// Entry point: dispatch by language
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Mermaid frontmatter (--- title: … / config: theme: … ---)
// ---------------------------------------------------------------------------

/// A CSS colour safe to splice into generated SVG: hex, a plain
/// colour keyword, or rgb()/rgba()/hsl()/hsla() with numeric
/// arguments. Anything else (quotes, angle brackets, url(...))
/// is rejected so themeVariables cannot inject markup.
fn valid_css_color(v: &str) -> bool {
    let v = v.trim();
    if let Some(hex) = v.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8)
            && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphabetic()) {
        return true; // named colour / transparent / none
    }
    for f in ["rgb(", "rgba(", "hsl(", "hsla("] {
        if let Some(rest) = v.strip_prefix(f).and_then(|r| r.strip_suffix(')')) {
            return rest
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | ' ' | '/' | '-'));
        }
    }
    false
}

/// Parse `themeVariables` entries out of a config fragment: the
/// init-directive object form (`'primaryColor': '#ff0000', …`) and
/// the frontmatter YAML form (nested `primaryColor: '#ff0000'`
/// lines, or inline `{primaryColor: '#ff0000'}`). Only known
/// variable names with valid colours are kept.
fn parse_theme_variables(fragment: &str) -> Vec<(String, String)> {
    const KNOWN: &[&str] = &[
        "primaryColor", "primaryTextColor", "primaryBorderColor",
        "secondaryColor", "secondaryTextColor", "secondaryBorderColor",
        "tertiaryColor", "tertiaryTextColor", "tertiaryBorderColor",
        "lineColor", "textColor", "mainBkg", "nodeBorder",
        "clusterBkg", "clusterBorder", "titleColor", "background",
        "edgeLabelBackground", "nodeTextColor",
    ];
    let mut out: Vec<(String, String)> = Vec::new();
    for name in KNOWN {
        // Find `name` as a key: optional quotes, then `:`.
        let mut search = fragment;
        while let Some(at) = search.find(name) {
            let after = &search[at + name.len()..];
            let after = after.trim_start_matches(['\'', '"']);
            if let Some(rest) = after.trim_start().strip_prefix(':') {
                let raw = rest.trim().trim_start_matches(['\'', '"']);
                // Functional colours contain commas
                // (`rgb(255, 0, 0)`): take through the closing
                // paren instead of truncating at the first comma
                // (B6, v17 fix2 — the truncated `rgb(255` failed
                // validation and the variable silently vanished).
                let value: String =
                    if ["rgb(", "rgba(", "hsl(", "hsla("]
                        .iter()
                        .any(|f| raw.to_ascii_lowercase().starts_with(f))
                    {
                        match raw.find(')') {
                            Some(end) => raw[..=end].to_string(),
                            None => String::new(),
                        }
                    } else {
                        raw.chars()
                            .take_while(|c| {
                                !matches!(c, '\'' | '"' | ',' | '}' | '\n')
                            })
                            .collect()
                    };
                let value = value.trim().to_string();
                if valid_css_color(&value) {
                    if let Some(slot) = out.iter_mut().find(|(n, _)| n == name) {
                        slot.1 = value;
                    } else {
                        out.push((name.to_string(), value));
                    }
                }
                break;
            }
            search = &search[at + name.len()..];
        }
    }
    out
}

fn theme_var<'a>(vars: &'a [(String, String)], names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|n| {
        vars.iter()
            .find(|(name, _)| name == n)
            .map(|(_, v)| v.as_str())
    })
}

/// Split official Mermaid frontmatter off the top of `src`:
/// returns (title, theme, body). Handles `title: X`, a nested
/// `config:` block with `theme: dark`, and inline
/// `config: {theme: 'dark'}`. Without a closing `---` there is no
/// frontmatter and the source is returned unchanged.
fn split_frontmatter(
    src: &str,
) -> (Option<String>, Option<String>, Vec<(String, String)>, String) {
    let lines: Vec<&str> = src.lines().collect();
    let Some(start) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return (None, None, Vec::new(), src.to_string());
    };
    if lines[start].trim() != "---" {
        return (None, None, Vec::new(), src.to_string());
    }
    let Some(end_rel) = lines[start + 1..]
        .iter()
        .position(|l| matches!(l.trim(), "---" | "..."))
    else {
        return (None, None, Vec::new(), src.to_string());
    };
    let fm = &lines[start + 1..start + 1 + end_rel];
    let mut title: Option<String> = None;
    let mut theme: Option<String> = None;
    for line in fm {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("title:") {
            let v = clean_label(v);
            if !v.is_empty() {
                title = Some(v);
            }
        }
        // `theme: dark` (nested under config:) or inline
        // `config: {theme: 'dark', …}`.
        if let Some(idx) = t.find("theme") {
            let rest = &t[idx + "theme".len()..];
            if let Some(rest) = rest.trim_start().strip_prefix(':') {
                let value: String = rest
                    .trim()
                    .trim_start_matches(['\'', '"'])
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if !value.is_empty() {
                    theme = Some(value);
                }
            }
        }
    }
    // `config.themeVariables` (nested lines or inline object).
    let fm_text = fm.join("\n");
    let vars = match fm_text.find("themeVariables") {
        Some(at) => parse_theme_variables(&fm_text[at..]),
        None => Vec::new(),
    };
    let body = lines[start + 1 + end_rel + 1..].join("\n");
    (title, theme, vars, body)
}

/// Attach frontmatter title/theme to a parsed diagram. An explicit
/// in-diagram title (gantt/pie `title` line, scene title) wins over
/// the frontmatter one.
fn apply_frontmatter(
    mut diagram: Diagram,
    title: Option<String>,
    theme: Option<String>,
    vars: Vec<(String, String)>,
) -> Diagram {
    match &mut diagram {
        Diagram::Flow(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::Seq(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::Gantt(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::Pie(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::Class(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::State(d) => {
            if d.title.is_none() {
                d.title = title;
            }
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
        }
        Diagram::Scene(d) => {
            if d.theme.is_none() {
                d.theme = theme;
            }
            if d.theme_vars.is_empty() {
                d.theme_vars = vars.clone();
            }
            // Bake themeVariables into the prims (like the dark
            // palette below) so GUI, PDF and SVG agree.
            if !d.theme_vars.is_empty() {
                scene_apply_theme_vars(&mut d.prims, &d.theme_vars);
            }
            // Bake the dark palette into the prims so GUI, PDF and
            // SVG all draw the same readable scene (the SVG layer
            // re-applies the idempotent mapping for scenes built
            // by hand).
            if d.theme.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("dark")) {
                scene_apply_dark(&mut d.prims);
            }
            if d.title.is_none() {
                if let Some(t) = title {
                    let prims = std::mem::take(&mut d.prims);
                    let theme = d.theme.clone();
                    let vars = d.theme_vars.clone();
                    *d = finish_scene(Some(t), d.width, d.height, prims);
                    d.theme = theme;
                    d.theme_vars = vars;
                }
            }
        }
    }
    diagram
}

/// Draw a diagram title centred in the reserved 34px band.
fn svg_title(svg: &mut String, width: f32, title: &Option<String>) {
    if let Some(title) = title {
        if !title.is_empty() {
            svg.push_str(&format!(
                "<text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"16\" font-weight=\"bold\" fill=\"#111111\">{}</text>",
                fmt_num(width / 2.0),
                escape_xml(title)
            ));
        }
    }
}

/// Apply a frontmatter `config.theme` to finished SVG: `dark`
/// inverts the light palette, `forest` / `neutral` tint the
/// background. Unknown themes leave the SVG unchanged (the diagram
/// still renders — never a fallback to source).
fn apply_svg_theme(
    svg: String,
    theme: &Option<String>,
    vars: &[(String, String)],
) -> String {
    let svg = if vars.is_empty() {
        svg
    } else {
        apply_svg_theme_vars(svg, vars)
    };
    let Some(theme) = theme else {
        return svg;
    };
    match theme.to_ascii_lowercase().as_str() {
        "dark" => {
            let mut svg = svg;
            for (from, to) in [
                ("#ffffff", "#1e1e1e"),
                ("#111111", "#eeeeee"),
                ("#888888", "#aaaaaa"),
                ("#555555", "#cccccc"),
                ("#f7f7f7", "#2a2a2a"),
                ("#bbbbbb", "#666666"),
            ] {
                svg = svg_replace_attr_color(&svg, from, to, false);
            }
            svg
        }
        "forest" => svg_replace_attr_color(&svg, "#ffffff", "#f0f7ee", true),
        "neutral" => svg_replace_attr_color(&svg, "#ffffff", "#f5f5f5", true),
        _ => svg,
    }
}

/// Replace a palette colour only where it appears as a
/// `fill="…"` / `stroke="…"` attribute value (B6, v17 fix2).
/// A whole-string replace also rewrote user label text that
/// literally reads e.g. `#111111`. `first_only` replaces the
/// first attribute occurrence (background rect / title).
fn svg_replace_attr_color(svg: &str, from: &str, to: &str, first_only: bool) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    let mut done = false;
    loop {
        // Earliest fill=/stroke= attribute carrying `from`.
        let mut best: Option<(usize, usize)> = None; // (attr start, value start)
        for attr in ["fill=\"", "stroke=\""] {
            let needle = format!("{attr}{from}\"");
            if let Some(at) = rest.find(&needle) {
                let cand = (at, at + attr.len());
                if best.is_none_or(|(b, _)| at < b) {
                    best = Some(cand);
                }
            }
        }
        let Some((at, vstart)) = best else {
            out.push_str(rest);
            break;
        };
        if first_only && done {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..vstart]);
        out.push_str(to);
        rest = &rest[vstart + from.len()..];
        done = true;
        let _ = at;
    }
    out
}

/// Apply `themeVariables` to finished SVG by remapping the
/// default palette (background rect first, then node fills,
/// text, borders, lines). Runs before the named-theme remap, so
/// an explicit `dark` theme still wins over variables, matching
/// Mermaid's layering closely enough for export.
fn apply_svg_theme_vars(svg: String, vars: &[(String, String)]) -> String {
    let mut svg = svg;
    if let Some(bg) = theme_var(vars, &["background"]) {
        svg = svg_replace_attr_color(&svg, "#ffffff", bg, true);
    }
    if let Some(v) = theme_var(vars, &["primaryColor", "mainBkg"]) {
        svg = svg_replace_attr_color(&svg, "#ffffff", v, false);
    }
    if let Some(v) = theme_var(vars, &["secondaryColor", "clusterBkg"]) {
        svg = svg_replace_attr_color(&svg, "#f7f7f7", v, false);
        svg = svg_replace_attr_color(&svg, "#f4f4f5", v, false);
    }
    if let Some(v) = theme_var(vars, &["tertiaryColor"]) {
        svg = svg_replace_attr_color(&svg, "#fff8dc", v, false);
        svg = svg_replace_attr_color(&svg, "#fffde7", v, false);
    }
    if let Some(v) = theme_var(vars, &["primaryTextColor", "textColor", "nodeTextColor"]) {
        svg = svg_replace_attr_color(&svg, "#111111", v, false);
    }
    if let Some(v) = theme_var(vars, &["titleColor"]) {
        // Title text is the first #111111 attribute when no text
        // colour variable already claimed it.
        svg = svg_replace_attr_color(&svg, "#111111", v, true);
    }
    if let Some(v) = theme_var(vars, &["primaryBorderColor", "nodeBorder"]) {
        svg = svg_replace_attr_color(&svg, "#888888", v, false);
    }
    if let Some(v) = theme_var(vars, &["lineColor"]) {
        svg = svg_replace_attr_color(&svg, "#555555", v, false);
    }
    svg
}

/// Parse a diagram code block.
///
/// `lang` is the fence info string (`mermaid`, `flowchart`, `sequence`,
/// …); `src` is the block body. Returns `Err` with a readable message
/// for empty input, an unsupported language, or input that is not a
/// recognisable diagram of the claimed kind. Never panics on input.
/// Extract a `%%{init: {...}}%%` directive: returns its `theme`
/// value (when present) and the source with the directive removed.
/// Other init options are accepted and ignored.
fn extract_init_directive(
    src: &str,
) -> (Option<String>, Vec<(String, String)>, String) {
    let Some(start) = src.find("%%{") else {
        return (None, Vec::new(), src.to_string());
    };
    let Some(end_rel) = src[start..].find("}%%") else {
        return (None, Vec::new(), src.to_string());
    };
    let directive = &src[start..start + end_rel + 3];
    let mut theme = None;
    if let Some(at) = directive.find("theme") {
        let rest = &directive[at + "theme".len()..];
        if let Some(rest) = rest.trim_start_matches(['\'', '"']).trim_start().strip_prefix(':') {
            let value: String = rest
                .trim()
                .trim_start_matches(['\'', '"'])
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !value.is_empty() {
                theme = Some(value);
            }
        }
    }
    let vars = match directive.find("themeVariables") {
        Some(at) => parse_theme_variables(&directive[at..]),
        None => Vec::new(),
    };
    let mut body = String::with_capacity(src.len());
    body.push_str(&src[..start]);
    body.push_str(&src[start + end_rel + 3..]);
    // A second directive (rare) is handled by recursion.
    let (theme2, vars2, body) = extract_init_directive(&body);
    let vars = if vars.is_empty() { vars2 } else { vars };
    (theme.or(theme2), vars, body)
}

pub fn parse_diagram(lang: &str, src: &str) -> Result<Diagram, String> {
    if src.trim().is_empty() {
        return Err("diagram source is empty".to_string());
    }
    // Official frontmatter (title/config) is stripped for every
    // diagram type and re-attached to the parsed model, so it never
    // sends a non-scene diagram back to source display.
    let (title, theme, vars, body) = split_frontmatter(src);
    // `%%{init: {'theme': 'dark'}}%%` directive: strip it and use
    // its theme when frontmatter did not set one.
    let (init_theme, init_vars, body) = extract_init_directive(&body);
    let theme = theme.or(init_theme);
    let vars = if vars.is_empty() { init_vars } else { vars };
    parse_diagram_inner(lang, &body).map(|d| apply_frontmatter(d, title, theme, vars))
}

fn parse_diagram_inner(lang: &str, src: &str) -> Result<Diagram, String> {
    if src.trim().is_empty() {
        return Err("diagram source is empty".to_string());
    }
    let lang_norm = lang.trim().to_ascii_lowercase();
    let first = first_meaningful_line(src).unwrap_or_default();
    let is_seq_header = starts_with_word(&first, "sequenceDiagram");
    let is_graph_header =
        starts_with_word(&first, "graph") || starts_with_word(&first, "flowchart");

    if lang_norm.contains("mermaid") {
        // Scene kinds first: `gitGraph` must not fall through to the
        // `graph` flowchart fallback below.
        if let Some(kind) = scene_kind_of_header(&first) {
            return parse_scene(kind, src).map(Diagram::Scene);
        }
        if starts_with_word(&first, "erDiagram") {
            return parse_er(src).map(Diagram::Scene);
        }
        if starts_with_word(&first, "erDiagram") || src.contains("erDiagram") {
            return parse_er(src).map(Diagram::Scene);
        }
        if starts_with_word(&first, "gantt") {
            return parse_gantt(src).map(Diagram::Gantt);
        }
        if starts_with_word(&first, "pie") {
            return parse_pie(src).map(Diagram::Pie);
        }
        if starts_with_word(&first, "classDiagram") {
            return parse_class(src).map(Diagram::Class);
        }
        if is_state_header(&first) {
            return parse_state(src).map(Diagram::State);
        }
        if is_seq_header {
            return parse_sequence_mermaid(src).map(Diagram::Seq);
        }
        if is_graph_header {
            return parse_flowchart_mermaid(src).map(Diagram::Flow);
        }
        if src.contains("erDiagram") {
            return parse_er(src).map(Diagram::Scene);
        }
        if src.contains("sequenceDiagram") {
            return parse_sequence_mermaid(src).map(Diagram::Seq);
        }
        if src.contains("graph") {
            return parse_flowchart_mermaid(src).map(Diagram::Flow);
        }
        if src.contains("gantt") {
            return parse_gantt(src).map(Diagram::Gantt);
        }
        if src.contains("pie") {
            return parse_pie(src).map(Diagram::Pie);
        }
        if src.contains("classDiagram") {
            return parse_class(src).map(Diagram::Class);
        }
        if src.contains("stateDiagram") {
            return parse_state(src).map(Diagram::State);
        }
        if let Some(kind) = scene_kind_in_source(src) {
            return parse_scene(kind, src).map(Diagram::Scene);
        }
        return Err(
            "unrecognized mermaid diagram: expected 'graph <dir>', 'sequenceDiagram', 'gantt', 'pie', 'classDiagram', 'stateDiagram', 'erDiagram', 'gitGraph', 'mindmap', 'journey', 'radar-beta' or 'treemap-beta'"
                .to_string(),
        );
    }
    if lang_norm.contains("flowchart") || lang_norm == "flow" {
        if is_graph_header {
            return parse_flowchart_mermaid(src).map(Diagram::Flow);
        }
        // flowchart.js (`st=>start: Start` …) — no header line.
        return parse_flowchart_js(src).map(Diagram::Flow);
    }
    if lang_norm.contains("sequence") {
        if is_seq_header {
            return parse_sequence_mermaid(src).map(Diagram::Seq);
        }
        return parse_sequence_js(src).map(Diagram::Seq);
    }
    if lang_norm.is_empty() {
        // No language given: detect from content.
        if let Some(kind) = scene_kind_of_header(&first) {
            return parse_scene(kind, src).map(Diagram::Scene);
        }
        if is_state_header(&first) || src.contains("stateDiagram") {
            return parse_state(src).map(Diagram::State);
        }
        if starts_with_word(&first, "erDiagram") || src.contains("erDiagram") {
            return parse_er(src).map(Diagram::Scene);
        }
        if starts_with_word(&first, "gantt") {
            return parse_gantt(src).map(Diagram::Gantt);
        }
        if starts_with_word(&first, "pie") {
            return parse_pie(src).map(Diagram::Pie);
        }
        if starts_with_word(&first, "classDiagram") {
            return parse_class(src).map(Diagram::Class);
        }
        if is_seq_header || src.contains("sequenceDiagram") {
            return parse_sequence_mermaid(src).map(Diagram::Seq);
        }
        if is_graph_header {
            return parse_flowchart_mermaid(src).map(Diagram::Flow);
        }
        if src.contains("=>") {
            return parse_flowchart_js(src).map(Diagram::Flow);
        }
        if src.contains("->") {
            return parse_sequence_js(src).map(Diagram::Seq);
        }
        return Err("cannot detect diagram kind: no language and no recognised header".to_string());
    }
    Err(format!("unsupported diagram language: '{}'", lang.trim()))
}

// ---------------------------------------------------------------------------
// Mermaid flowchart
// ---------------------------------------------------------------------------

struct FlowBuilder {
    nodes: Vec<FlowNode>,
    index: HashMap<String, usize>,
    edges: Vec<FlowEdge>,
    subgraphs: Vec<FlowSubgraph>,
    class_defs: HashMap<String, NodeStyle>,
    /// (node id, class name) from `class A,B name` and `A:::name`.
    class_assignments: Vec<(String, String)>,
    /// (node/subgraph id, style) from `style id ...`.
    style_assignments: Vec<(String, NodeStyle)>,
    /// (edge indices or None for default, style) from `linkStyle`.
    link_styles: Vec<(Option<Vec<usize>>, NodeStyle)>,
}

impl FlowBuilder {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            index: HashMap::new(),
            edges: Vec::new(),
            subgraphs: Vec::new(),
            class_defs: HashMap::new(),
            class_assignments: Vec::new(),
            style_assignments: Vec::new(),
            link_styles: Vec::new(),
        }
    }

    /// Ensure a node exists; a later explicit definition upgrades a bare
    /// reference (label == id, shape Rect) with its real label/shape.
    fn ensure(&mut self, id: &str, label: Option<&str>, shape: Option<FlowShape>) {
        if id.is_empty() {
            return;
        }
        match self.index.get(id) {
            Some(&i) => {
                if let Some(l) = label {
                    if self.nodes[i].label == self.nodes[i].id || !l.is_empty() {
                        self.nodes[i].label = l.to_string();
                    }
                }
                if let Some(s) = shape {
                    if self.nodes[i].shape == FlowShape::Rect || s != FlowShape::Rect {
                        self.nodes[i].shape = s;
                    }
                }
            }
            None => {
                let node = FlowNode {
                    id: id.to_string(),
                    label: label.unwrap_or(id).to_string(),
                    shape: shape.unwrap_or(FlowShape::Rect),
                    style: NodeStyle::default(),
                };
                self.index.insert(id.to_string(), self.nodes.len());
                self.nodes.push(node);
            }
        }
    }

    fn is_subgraph(&self, id: &str) -> bool {
        self.subgraphs.iter().any(|g| g.id == id)
    }

    fn add_edge_full(
        &mut self,
        from: &str,
        to: &str,
        label: Option<String>,
        style: EdgeStyle,
        start_end: EdgeEnd,
        end_end: EdgeEnd,
    ) {
        if from.is_empty() || to.is_empty() {
            return;
        }
        // Endpoints naming a subgraph connect to the container, not
        // to a fabricated node.
        if !self.is_subgraph(from) {
            self.ensure(from, None, None);
        }
        if !self.is_subgraph(to) {
            self.ensure(to, None, None);
        }
        self.edges.push(FlowEdge {
            from: from.to_string(),
            to: to.to_string(),
            label,
            style,
            start_end,
            end_end,
            link_style: NodeStyle::default(),
        });
    }

}

/// Scan a node id at the start of `s`: alphanumerics / `_`, plus
/// interior `-` followed by an alphanumeric (`node-2`), so `A-->B`
/// still tokenises as `A`, `-->`, `B`.
fn scan_flow_id(s: &str) -> usize {
    // Char-aware: ids may contain CJK (`is_id_char` is Unicode
    // alphanumeric), so byte scanning would split multi-byte chars.
    let mut i = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((pos, c)) = chars.next() {
        if is_id_char(c) {
            i = pos + c.len_utf8();
        } else if c == '-'
            && i > 0
            && chars
                .peek()
                .is_some_and(|(_, next)| next.is_ascii_alphanumeric())
        {
            i = pos + 1;
        } else {
            break;
        }
    }
    i
}

/// Find the closing delimiter for a shape label, respecting double
/// quotes inside the label (`A["x ] y"]`).
fn find_shape_close(s: &str, close: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut in_quote = false;
    while i < b.len() {
        match b[i] {
            b'"' => in_quote = !in_quote,
            b'\\' if in_quote => {
                i += 1;
            }
            _ => {}
        }
        if !in_quote && b[i..].starts_with(close.as_bytes()) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Map a new-syntax `@{ shape: X }` name to a shape. `None` for
/// shapes we do not draw (caller falls back to source).
fn flow_shape_by_name(name: &str) -> Option<FlowShape> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "rect" | "rectangle" | "proc" | "process" => FlowShape::Rect,
        "rounded" | "event" => FlowShape::Round,
        "stadium" | "terminal" | "pill" => FlowShape::Stadium,
        "diamond" | "diam" | "decision" | "question" => FlowShape::Diamond,
        "circle" | "circ" => FlowShape::Circle,
        "double-circle" | "doublecircle" | "fr-circ" | "framed-circle" => {
            FlowShape::DoubleCircle
        }
        "cylinder" | "cyl" | "database" | "db" => FlowShape::Cylinder,
        "hexagon" | "hex" | "prepare" => FlowShape::Hexagon,
        "subroutine" | "subproc" | "fr-rect" | "framed-rectangle" => FlowShape::Subroutine,
        "parallelogram" | "lean-r" | "lean-right" | "in-out" => FlowShape::Parallelogram,
        "trapezoid" | "trap-t" | "trapezoid-top" | "priority" => FlowShape::Trapezoid,
        "flag" | "paper-tape" => FlowShape::Flag,
        _ => return None,
    })
}

/// Parse `@{ shape: rect, label: "Start" }` after a node id.
/// Returns `(label, shape, bytes_consumed)`. Any property other
/// than shape/label (icon, img, form, ...) is unsupported: `None`
/// makes the whole diagram fall back rather than drop it silently.
fn parse_flow_at_shape(s: &str) -> Option<(Option<String>, Option<FlowShape>, usize)> {
    let inner_start = 2; // "@{"
    let mut depth = 0i32;
    let mut in_quote = false;
    let mut end = None;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            '{' if !in_quote => depth += 1,
            '}' if !in_quote => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let inner = &s[inner_start..end];
    let mut label = None;
    let mut shape = None;
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, value) = part.split_once(':')?;
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "shape" => shape = Some(flow_shape_by_name(clean_label(value).as_str())?),
            "label" => label = Some(clean_flow_label(value)),
            _ => return None,
        }
    }
    Some((label, shape, end + 1))
}

/// Parse one node token at the start of `s`.
/// Returns `(id, label, shape, bytes_consumed)` or `None`.
/// Handles the classic shapes, `@{...}` new syntax and a trailing
/// `:::class` style suffix (style itself is not drawn).
fn parse_flow_node_token(
    s: &str,
) -> Option<(String, Option<String>, Option<FlowShape>, usize, Vec<String>)> {
    let i = scan_flow_id(s);
    if i == 0 {
        return None;
    }
    let id = s[..i].to_string();
    let rest = &s[i..];
    let (mut label, mut shape, mut used) = (None, None, i);
    if rest.starts_with("@{") {
        let (l, sh, u) = parse_flow_at_shape(rest)?;
        label = l;
        shape = sh;
        used += u;
    } else {
        // Longest / most specific shapes first.
        let shapes: &[(&str, &str, FlowShape)] = &[
            ("(((", ")))", FlowShape::DoubleCircle),
            ("[[", "]]", FlowShape::Subroutine),
            ("((", "))", FlowShape::Circle),
            ("{{", "}}", FlowShape::Hexagon),
            ("[(", ")]", FlowShape::Cylinder),
            ("([", "])", FlowShape::Stadium),
            ("[/", "/]", FlowShape::Parallelogram),
            ("[\\", "\\]", FlowShape::Parallelogram),
            ("[/", "\\]", FlowShape::Trapezoid),
            ("[\\", "/]", FlowShape::Trapezoid),
            (">", "]", FlowShape::Flag),
            ("[", "]", FlowShape::Rect),
            ("{", "}", FlowShape::Diamond),
            ("(", ")", FlowShape::Round),
        ];
        // First matching open (most specific first); among closes
        // for that open (parallelogram vs trapezoid share `[/`),
        // the earliest close wins.
        if let Some((open, _, _)) = shapes.iter().find(|(o, _, _)| rest.starts_with(o)) {
            let after = &rest[open.len()..];
            let mut best: Option<(usize, &str, FlowShape)> = None;
            for (o, close, sh) in shapes.iter().filter(|(o, _, _)| o == open) {
                if let Some(end) = find_shape_close(after, close) {
                    if best.map(|(b, _, _)| end < b).unwrap_or(true) {
                        best = Some((end, close, *sh));
                    }
                }
                let _ = o;
            }
            match best {
                Some((end, close, sh)) => {
                    label = Some(clean_flow_label(&after[..end]));
                    shape = Some(sh);
                    used += open.len() + end + close.len();
                }
                None => return None,
            }
        }
    }
    // Trailing `:::className` (possibly several): recorded so the
    // matching `classDef` colours apply to this node.
    let mut classes: Vec<String> = Vec::new();
    loop {
        let tail = &s[used..];
        if let Some(after) = tail.strip_prefix(":::") {
            let n = scan_flow_id(after);
            if n == 0 {
                return None;
            }
            classes.push(after[..n].to_string());
            used += 3 + n;
        } else {
            break;
        }
    }
    Some((id, label, shape, used, classes))
}

struct FlowEdgeOp {
    label: Option<String>,
    style: EdgeStyle,
    start_end: EdgeEnd,
    end_end: EdgeEnd,
    used: usize,
}

/// Optional `|label|` directly after an edge operator.
fn flow_edge_pipe_label(s: &str) -> Option<(Option<String>, usize)> {
    if let Some(tail) = s.strip_prefix('|') {
        let end = tail.find('|')?;
        return Some((Some(clean_flow_label(&tail[..end])), end + 2));
    }
    Some((None, 0))
}

/// Parse one edge operator at the start of `s`, including endpoint
/// markers (`o--o`, `x--x`, `--o`, `--x`, `<-->`), invisible links
/// (`~~~`), length variants (`---->`, `-..->`, `====>`) and an
/// optional leading edge id (`e1@-->`).
fn parse_edge_operator(s: &str) -> Option<FlowEdgeOp> {
    let mut rest = s;
    let mut prefix = 0usize;
    // Edge id: `e1@-->` — the id only names the edge for styling.
    let id_len = scan_flow_id(rest);
    if id_len > 0 && rest[id_len..].starts_with('@') && !rest[id_len..].starts_with("@{") {
        prefix = id_len + 1;
        rest = &rest[prefix..];
    }
    let mk = |label: Option<String>,
              style: EdgeStyle,
              start_end: EdgeEnd,
              end_end: EdgeEnd,
              used: usize| FlowEdgeOp {
        label,
        style,
        start_end,
        end_end,
        used: prefix + used,
    };
    // Invisible link.
    if rest.starts_with("~~~") {
        let n = rest.chars().take_while(|&c| c == '~').count();
        let (label, lu) = flow_edge_pipe_label(&rest[n..])?;
        return Some(mk(label, EdgeStyle::Invisible, EdgeEnd::None, EdgeEnd::None, n + lu));
    }
    // Bidirectional arrows.
    for (op, style) in [
        ("<-->", EdgeStyle::Solid),
        ("<-.->", EdgeStyle::Dashed),
        ("<==>", EdgeStyle::Thick),
        ("<--->", EdgeStyle::Solid),
    ] {
        if let Some(after) = rest.strip_prefix(op) {
            let (label, lu) = flow_edge_pipe_label(after)?;
            return Some(mk(label, style, EdgeEnd::Arrow, EdgeEnd::Arrow, op.len() + lu));
        }
    }
    // Circle / cross endpoints: `o--o`, `x--x`, `o-->`, `--o`, ...
    // The marker letter must be directly attached to the dashes.
    let (start_end, after_start) = if rest.starts_with("o--") || rest.starts_with("o-.") {
        (EdgeEnd::Circle, &rest[1..])
    } else if rest.starts_with("x--") || rest.starts_with("x-.") {
        (EdgeEnd::Cross, &rest[1..])
    } else {
        (EdgeEnd::None, rest)
    };
    let start_used = rest.len() - after_start.len();
    // Labelled long forms first: `-- text -->`, `-. text .->`,
    // `== text ==>` (the bare `--`/`==` core operators below would
    // otherwise swallow the label as a node).
    for (open, close, style) in [
        ("--", "-->", EdgeStyle::Solid),
        ("--", "---", EdgeStyle::Solid),
        ("-.", ".->", EdgeStyle::Dashed),
        ("==", "==>", EdgeStyle::Thick),
    ] {
        if let Some(after) = after_start.strip_prefix(open) {
            if !after.starts_with(char::is_whitespace) {
                continue;
            }
            if let Some(pos) = after.find(close) {
                let label = clean_flow_label(&after[..pos]);
                if label.is_empty() || label.contains(['|', '&']) {
                    continue;
                }
                let end_end = if close.ends_with('>') {
                    EdgeEnd::Arrow
                } else {
                    EdgeEnd::None
                };
                return Some(mk(
                    Some(label),
                    style,
                    start_end,
                    end_end,
                    start_used + open.len() + pos + close.len(),
                ));
            }
        }
    }
    // Long edges of any length: `------>`, `=====>`, `-....->`,
    // `------`, `======` (length = rank spacing in Mermaid; the
    // style/arrowhead are what we draw).
    {
        let bytes = after_start.as_bytes();
        let run = |ch: u8, from: usize| -> usize {
            bytes[from..].iter().take_while(|&&c| c == ch).count()
        };
        let long: Option<(EdgeStyle, usize)> = if bytes.first() == Some(&b'-')
            && bytes.get(1) == Some(&b'.')
        {
            // Dashed: `-.` + dots + optional `-`.
            let dots = run(b'.', 1);
            let mut used = 1 + dots;
            if bytes.get(used) == Some(&b'-') {
                used += 1;
            }
            if dots >= 2 {
                Some((EdgeStyle::Dashed, used))
            } else {
                None
            }
        } else if bytes.first() == Some(&b'-') && run(b'-', 0) >= 5 {
            Some((EdgeStyle::Solid, run(b'-', 0)))
        } else if bytes.first() == Some(&b'=') && run(b'=', 0) >= 5 {
            Some((EdgeStyle::Thick, run(b'=', 0)))
        } else {
            None
        };
        if let Some((style, mut used)) = long {
            let mut end_end = EdgeEnd::None;
            if bytes.get(used) == Some(&b'>') {
                end_end = EdgeEnd::Arrow;
                used += 1;
            }
            let tail = &after_start[used..];
            // Trailing circle/cross marker on a plain long line.
            let mut tail = tail;
            if end_end == EdgeEnd::None {
                for (m, e) in [('o', EdgeEnd::Circle), ('x', EdgeEnd::Cross)] {
                    if tail.starts_with(m)
                        && tail[1..]
                            .chars()
                            .next()
                            .map(|c| c.is_whitespace() || c == '|' || c == '&')
                            .unwrap_or(true)
                    {
                        end_end = e;
                        used += 1;
                        tail = &tail[1..];
                    }
                }
            }
            let (label, lu) = flow_edge_pipe_label(tail)?;
            return Some(mk(label, style, start_end, end_end, start_used + used + lu));
        }
    }
    // Core line: dashes / dots / equals, optional arrowhead.
    let core_ops: &[(&str, EdgeStyle, EdgeEnd)] = &[
        ("-.->", EdgeStyle::Dashed, EdgeEnd::Arrow),
        ("-..->", EdgeStyle::Dashed, EdgeEnd::Arrow),
        ("-...->", EdgeStyle::Dashed, EdgeEnd::Arrow),
        ("-->", EdgeStyle::Solid, EdgeEnd::Arrow),
        ("--->", EdgeStyle::Solid, EdgeEnd::Arrow),
        ("---->", EdgeStyle::Solid, EdgeEnd::Arrow),
        ("==>", EdgeStyle::Thick, EdgeEnd::Arrow),
        ("===>", EdgeStyle::Thick, EdgeEnd::Arrow),
        ("====>", EdgeStyle::Thick, EdgeEnd::Arrow),
        ("-.-", EdgeStyle::Dashed, EdgeEnd::None),
        ("-..-", EdgeStyle::Dashed, EdgeEnd::None),
        ("---", EdgeStyle::Solid, EdgeEnd::None),
        ("----", EdgeStyle::Solid, EdgeEnd::None),
        ("===", EdgeStyle::Thick, EdgeEnd::None),
        ("====", EdgeStyle::Thick, EdgeEnd::None),
        ("--", EdgeStyle::Solid, EdgeEnd::None),
        ("==", EdgeStyle::Thick, EdgeEnd::None),
        ("->", EdgeStyle::Solid, EdgeEnd::Arrow),
    ];
    for (op, style, end_end0) in core_ops {
        let mut end_end = *end_end0;
        if let Some(after) = after_start.strip_prefix(op) {
            let mut used = start_used + op.len();
            let mut tail = after;
            // Trailing circle/cross marker attached to a plain line:
            // `--o`, `--x`, `---o` (but not the start of a node id:
            // the marker must be followed by space/edge/end).
            if end_end == EdgeEnd::None {
                for (m, e) in [('o', EdgeEnd::Circle), ('x', EdgeEnd::Cross)] {
                    if tail.starts_with(m) {
                        let next = tail[m.len_utf8()..].chars().next();
                        if next.map(|c| c.is_whitespace() || c == '|' || c == '&').unwrap_or(true)
                        {
                            end_end = e;
                            used += 1;
                            tail = &tail[1..];
                        }
                    }
                }
            }
            let (label, lu) = flow_edge_pipe_label(tail)?;
            return Some(mk(label, *style, start_end, end_end, used + lu));
        }
    }
    // Labelled long forms: `-- text -->`, `-. text .->`, `== text ==>`.
    for (open, close, style) in [
        ("--", "-->", EdgeStyle::Solid),
        ("--", "---", EdgeStyle::Solid),
        ("-.", ".->", EdgeStyle::Dashed),
        ("==", "==>", EdgeStyle::Thick),
    ] {
        if let Some(after) = after_start.strip_prefix(open) {
            if after.starts_with(['-', '=', '.', '>']) {
                continue;
            }
            if let Some(pos) = after.find(close) {
                let label = clean_flow_label(&after[..pos]);
                if label.is_empty() {
                    continue;
                }
                let end_end = if close.ends_with('>') {
                    EdgeEnd::Arrow
                } else {
                    EdgeEnd::None
                };
                return Some(mk(
                    Some(label),
                    style,
                    start_end,
                    end_end,
                    start_used + open.len() + pos + close.len(),
                ));
            }
        }
    }
    None
}

/// Parse a node group: `A & B[Label] & C` (the `&` multi-node form).
/// Returns the node ids and bytes consumed.
fn parse_flow_node_group(
    s: &str,
    b: &mut FlowBuilder,
    members: &mut Vec<String>,
) -> Option<(Vec<String>, usize)> {
    let mut ids = Vec::new();
    let mut pos = 0usize;
    loop {
        while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let (id, label, shape, used, classes) = parse_flow_node_token(&s[pos..])?;
        for class in classes {
            b.class_assignments.push((id.clone(), class));
        }
        if !b.is_subgraph(&id) {
            b.ensure(&id, label.as_deref(), shape);
            if !members.contains(&id) {
                members.push(id.clone());
            }
        }
        ids.push(id);
        pos += used;
        let mut p = pos;
        while p < s.len() && s.as_bytes()[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < s.len() && s.as_bytes()[p] == b'&' {
            // `&` must be a standalone separator (entity `&amp;` in a
            // label is inside brackets and never reaches here).
            pos = p + 1;
            continue;
        }
        return Some((ids, pos));
    }
}

/// Parse one flowchart statement such as
/// `A[Start] & B -->|yes| C{Decide} --> D[End]`.
/// Returns `false` when the statement is not fully understood —
/// the caller then fails the whole diagram (source fallback)
/// instead of drawing a silently truncated graph.
fn parse_flow_statement(
    stmt: &str,
    b: &mut FlowBuilder,
    members: &mut Vec<String>,
) -> bool {
    let s = stmt.trim();
    if s.is_empty() {
        return true;
    }
    let (mut current, mut pos) = match parse_flow_node_group(s, b, members) {
        Some(v) => v,
        None => return false,
    };
    loop {
        while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= s.len() {
            return true;
        }
        let op = match parse_edge_operator(&s[pos..]) {
            Some(v) => v,
            None => return false,
        };
        pos += op.used;
        let (next, used) = match parse_flow_node_group(&s[pos..], b, members) {
            Some(v) => v,
            None => return false,
        };
        pos += used;
        for from in &current {
            for to in &next {
                b.add_edge_full(
                    from,
                    to,
                    op.label.clone(),
                    op.style,
                    op.start_end,
                    op.end_end,
                );
            }
        }
        current = next;
    }
}

/// Join physical lines into logical ones while a double-quoted
/// label is still open (multi-line markdown-string labels).
fn flow_logical_lines(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur: Option<String> = None;
    for raw in src.lines() {
        match &mut cur {
            None => cur = Some(raw.to_string()),
            Some(c) => {
                c.push('\n');
                c.push_str(raw);
            }
        }
        let text = cur.as_ref().unwrap();
        let quotes = text.chars().filter(|&c| c == '"').count();
        if quotes % 2 == 0 {
            out.push(cur.take().unwrap());
        }
    }
    if let Some(c) = cur {
        out.push(c);
    }
    out
}

/// `e1@{ animate: true, animation: fast }` — metadata for a named
/// edge, on its own line.
fn is_edge_metadata_line(line: &str) -> bool {
    let t = line.trim();
    let id_len = scan_flow_id(t);
    // Must be animation metadata, not a node shape declaration
    // (`A@{ shape: rect } --> B@{ shape: cyl }` ends with `}` too).
    id_len > 0
        && t[id_len..].starts_with("@{")
        && t.trim_end().ends_with('}')
        && (t.contains("animate") || t.contains("animation"))
}

/// Handle a flowchart style directive (`classDef`, `class`,
/// `style`, `linkStyle`, `click`). Returns true when the statement
/// was a directive (recorded for application once every node/edge
/// exists, so directives may precede or follow their targets).
fn handle_flow_directive(stmt: &str, b: &mut FlowBuilder) -> bool {
    let stmt = stmt.trim();
    let first = stmt.split_whitespace().next().unwrap_or("");
    match first {
        "classDef" => {
            // `classDef name fill:#f9f,stroke:#333` (name may be
            // `default`, applying to every node).
            let rest = stmt[first.len()..].trim();
            if let Some((name, spec)) = rest.split_once(char::is_whitespace) {
                let style = parse_style_spec(spec.trim());
                b.class_defs
                    .entry(name.trim().to_string())
                    .or_default()
                    .merge(&style);
            }
            true
        }
        "class" => {
            // `class A,B className`
            let rest = stmt[first.len()..].trim();
            if let Some((ids, class)) = rest.rsplit_once(char::is_whitespace) {
                for id in ids.split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        b.class_assignments
                            .push((id.to_string(), class.trim().to_string()));
                    }
                }
            }
            true
        }
        "style" => {
            // `style A fill:#f9f` (A may be a subgraph id, or a
            // comma list of ids).
            let rest = stmt[first.len()..].trim();
            if let Some((ids, spec)) = rest.split_once(char::is_whitespace) {
                let style = parse_style_spec(spec.trim());
                for id in ids.split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        b.style_assignments.push((id.to_string(), style.clone()));
                    }
                }
            }
            true
        }
        "linkStyle" => {
            // `linkStyle default stroke:#f00` /
            // `linkStyle 0,2 stroke:#f00,stroke-width:4px`
            let rest = stmt[first.len()..].trim();
            if let Some((target, spec)) = rest.split_once(char::is_whitespace) {
                let style = parse_style_spec(spec.trim());
                if target == "default" {
                    b.link_styles.push((None, style));
                } else {
                    let mut indices: Vec<usize> = Vec::new();
                    for part in target.split(',') {
                        let part = part.trim();
                        if let Some((a, z)) = part.split_once('-') {
                            if let (Ok(a), Ok(z)) =
                                (a.trim().parse::<usize>(), z.trim().parse::<usize>())
                            {
                                indices.extend(a..=z.min(a + 10_000));
                            }
                        } else if let Ok(i) = part.parse::<usize>() {
                            indices.push(i);
                        }
                    }
                    if !indices.is_empty() {
                        b.link_styles.push((Some(indices), style));
                    }
                }
            }
            true
        }
        "click" => true, // interaction only, nothing to draw
        _ => false,
    }
}

/// Apply recorded style directives to the built graph: `classDef
/// default` first, then `class`/`:::` assignments, then direct
/// `style` (wins), then `linkStyle` (default, then indexed).
fn apply_flow_styles(b: &mut FlowBuilder) {
    if let Some(default) = b.class_defs.get("default").cloned() {
        for node in &mut b.nodes {
            let mut merged = default.clone();
            merged.merge(&node.style);
            node.style = merged;
        }
    }
    let assignments = std::mem::take(&mut b.class_assignments);
    for (id, class) in &assignments {
        if let Some(style) = b.class_defs.get(class).cloned() {
            if let Some(&i) = b.index.get(id) {
                b.nodes[i].style.merge(&style);
            } else if let Some(g) = b.subgraphs.iter_mut().find(|g| &g.id == id) {
                g.style.merge(&style);
            }
        }
    }
    let styles = std::mem::take(&mut b.style_assignments);
    for (id, style) in &styles {
        if let Some(&i) = b.index.get(id) {
            b.nodes[i].style.merge(style);
        } else if let Some(g) = b.subgraphs.iter_mut().find(|g| &g.id == id) {
            g.style.merge(style);
        }
    }
    let link_styles = std::mem::take(&mut b.link_styles);
    // `linkStyle default` first, indexed styles override it
    // regardless of declaration order.
    let ordered = link_styles
        .iter()
        .filter(|(t, _)| t.is_none())
        .chain(link_styles.iter().filter(|(t, _)| t.is_some()));
    for (target, style) in ordered {
        match target {
            None => {
                for edge in &mut b.edges {
                    edge.link_style.merge(style);
                }
            }
            Some(indices) => {
                for &i in indices {
                    if let Some(edge) = b.edges.get_mut(i) {
                        edge.link_style.merge(style);
                    }
                }
            }
        }
    }
}

fn parse_flowchart_mermaid(src: &str) -> Result<FlowDiagram, String> {
    let mut direction = FlowDir::TD;
    let mut seen_graph = false;
    // Stack of open subgraph indices into `b.subgraphs`.
    let mut subgraph_stack: Vec<usize> = Vec::new();
    // Members collected per open subgraph (parallel to the stack).
    let mut member_stack: Vec<Vec<String>> = Vec::new();
    let mut b = FlowBuilder::new();
    let mut in_acc_descr_block = false;

    let err = |line: &str| -> String {
        format!("unsupported flowchart syntax, falling back to source: '{}'", line.trim())
    };

    for raw_line in flow_logical_lines(src) {
        let line = strip_comment(&raw_line).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if in_acc_descr_block {
            if line == "}" {
                in_acc_descr_block = false;
            }
            continue;
        }
        if line.starts_with("accTitle") || line.starts_with("accDescr") {
            if line.contains('{') && !line.contains('}') {
                in_acc_descr_block = true;
            }
            continue;
        }
        if starts_with_word(&line, "graph") || starts_with_word(&line, "flowchart") {
            if seen_graph {
                return Err(err(&line));
            }
            seen_graph = true;
            let kw_len = if line.starts_with("graph") { 5 } else { 9 };
            let rest = line[kw_len..].trim();
            let mut parts = rest.splitn(2, |c: char| c.is_whitespace() || c == ';');
            if let Some(tok) = parts.next() {
                if !tok.is_empty() {
                    match parse_flow_dir(tok) {
                        Some(d) => direction = d,
                        None => return Err(err(&line)),
                    }
                }
            }
            let after_dir = rest
                .splitn(2, |c: char| c.is_whitespace() || c == ';')
                .nth(1)
                .unwrap_or("")
                .trim()
                .strip_prefix(';')
                .unwrap_or(rest.splitn(2, |c: char| c.is_whitespace() || c == ';').nth(1).unwrap_or(""))
                .trim()
                .to_string();
            if !after_dir.is_empty() {
                for stmt in split_semicolons(&after_dir) {
                    let mut members = Vec::new();
                    if !parse_flow_statement(&stmt, &mut b, &mut members) {
                        return Err(err(&stmt));
                    }
                }
            }
            continue;
        }
        if !seen_graph {
            return Err("mermaid flowchart must start with 'graph <direction>'".to_string());
        }
        if starts_with_word(&line, "subgraph") {
            let segments = split_semicolons(&line);
            let header = segments.first().cloned().unwrap_or_default();
            let rest_owned = header["subgraph".len()..].trim().to_string();
            let rest = rest_owned.as_str();
            // `subgraph id [Title]`, `subgraph id["Title"]`,
            // `subgraph Title`, `subgraph "Title"`.
            let (id, title) = if rest.starts_with('"') {
                let t = clean_flow_label(rest);
                (t.clone(), t)
            } else {
                let id_len = scan_flow_id(rest);
                if id_len == 0 {
                    return Err(err(&line));
                }
                let id = rest[..id_len].to_string();
                let tail = rest[id_len..].trim();
                if tail.is_empty() {
                    (id.clone(), id)
                } else if tail.starts_with('[') && tail.ends_with(']') {
                    (id, clean_flow_label(&tail[1..tail.len() - 1]))
                } else if tail.starts_with('[') {
                    // Title then `; statement` on the same line is
                    // handled below via split; anything else is bad.
                    return Err(err(&line));
                } else {
                    // `subgraph My Title` — the whole rest is the title.
                    let t = clean_flow_label(rest);
                    (t.clone(), t)
                }
            };
            if b.is_subgraph(&id) {
                return Err(err(&line));
            }
            let depth = subgraph_stack.len();
            b.subgraphs.push(FlowSubgraph {
                id,
                title,
                members: Vec::new(),
                depth,
                direction: None,
                style: NodeStyle::default(),
            });
            subgraph_stack.push(b.subgraphs.len() - 1);
            member_stack.push(Vec::new());
            for stmt in segments.iter().skip(1) {
                let mut members = Vec::new();
                if !parse_flow_statement(stmt, &mut b, &mut members) {
                    return Err(err(stmt));
                }
                if let Some(top) = member_stack.last_mut() {
                    for m in members {
                        if !top.contains(&m) {
                            top.push(m);
                        }
                    }
                }
            }
            continue;
        }
        if line == "end" || line.starts_with("end;") || line.starts_with("end ") {
            if subgraph_stack.is_empty() {
                return Err(err(&line));
            }
            let idx = subgraph_stack.pop().unwrap();
            let members = member_stack.pop().unwrap_or_default();
            b.subgraphs[idx].members = members.clone();
            // Nested members also belong to the enclosing subgraph.
            if let Some(parent) = member_stack.last_mut() {
                for m in members {
                    if !parent.contains(&m) {
                        parent.push(m);
                    }
                }
            }
            let tail = line[3..].trim().strip_prefix(';').unwrap_or("").trim().to_string();
            if !tail.is_empty() {
                for stmt in split_semicolons(&tail) {
                    let mut m = Vec::new();
                    if !parse_flow_statement(&stmt, &mut b, &mut m) {
                        return Err(err(&stmt));
                    }
                }
            }
            continue;
        }
        // Style directives (classDef/class/style/linkStyle) are
        // recorded and applied to nodes/edges/subgraphs; click
        // handlers have nothing to draw.
        let first_word = line.split_whitespace().next().unwrap_or("");
        if matches!(
            first_word,
            "classDef" | "linkStyle" | "click" | "style" | "class"
        ) {
            for stmt in split_semicolons(&line) {
                handle_flow_directive(&stmt, &mut b);
            }
            continue;
        }
        if first_word == "direction" {
            // Inside a subgraph this sets the subgraph's own layout
            // direction (which may differ from the graph's); at top
            // level it must agree with the graph direction.
            let tok = line.split_whitespace().nth(1).unwrap_or("");
            match (parse_flow_dir(tok), subgraph_stack.last()) {
                (Some(d), Some(&idx)) => {
                    b.subgraphs[idx].direction = Some(d);
                    continue;
                }
                (Some(d), None) if d == direction => continue,
                _ => return Err(err(&line)),
            }
        }
        // Edge animation/style metadata: `e1@{ animate: true }`
        // (the edge itself is declared with `A e1@--> B`). The
        // animation is not drawn; the graph is exact.
        if is_edge_metadata_line(&line) {
            continue;
        }
        for stmt in split_semicolons(&line) {
            // A statement may itself be a directive after `;`.
            if handle_flow_directive(&stmt, &mut b) || is_edge_metadata_line(&stmt) {
                continue;
            }
            let mut members = Vec::new();
            if !parse_flow_statement(&stmt, &mut b, &mut members) {
                return Err(err(&stmt));
            }
            if let Some(top) = member_stack.last_mut() {
                for m in members {
                    if !top.contains(&m) {
                        top.push(m);
                    }
                }
            }
        }
    }
    if in_acc_descr_block || !subgraph_stack.is_empty() {
        return Err("mermaid flowchart has an unclosed subgraph or accDescr block".to_string());
    }
    if !seen_graph {
        return Err("mermaid flowchart must start with 'graph <direction>'".to_string());
    }
    if b.nodes.is_empty() {
        return Err("mermaid flowchart contains no nodes".to_string());
    }
    apply_flow_styles(&mut b);
    // Drop subgraph containers that ended up empty (nothing to draw);
    // edges to them would dangle, so that is a fallback instead.
    if b.subgraphs.iter().any(|g| g.members.is_empty()) {
        let empty_ids: Vec<&str> = b
            .subgraphs
            .iter()
            .filter(|g| g.members.is_empty())
            .map(|g| g.id.as_str())
            .collect();
        if b.edges
            .iter()
            .any(|e| empty_ids.contains(&e.from.as_str()) || empty_ids.contains(&e.to.as_str()))
        {
            return Err("flowchart edge connects to an empty subgraph".to_string());
        }
        b.subgraphs.retain(|g| !g.members.is_empty());
    }
    Ok(FlowDiagram {
        direction,
        nodes: b.nodes,
        edges: b.edges,
        title: None,
        theme: None,
        theme_vars: Vec::new(),
        subgraphs: b.subgraphs,
    })
}


// ---------------------------------------------------------------------------
// flowchart.js
// ---------------------------------------------------------------------------

fn parse_flowchart_js(src: &str) -> Result<FlowDiagram, String> {
    let mut b = FlowBuilder::new();
    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with("%%") {
            continue;
        }
        if line.contains("=>") {
            // `id=>type: Label` (label may carry `:>url` or `|style`).
            let mut parts = line.splitn(2, "=>");
            let id = parts.next().unwrap_or("").trim();
            let rhs = parts.next().unwrap_or("").trim();
            if !is_valid_id_token(id) || rhs.is_empty() {
                return Err(format!("unsupported flowchart.js syntax: '{}'", line));
            }
            let mut type_label = rhs.splitn(2, ':');
            let ty = type_label.next().unwrap_or("").trim().to_ascii_lowercase();
            let mut label = type_label.next().unwrap_or("").trim().to_string();
            // Strip a `:>url` suffix and a `|past|future|…` style suffix.
            if let Some(i) = label.find(":>") {
                label.truncate(i);
            }
            if let Some(i) = label.find('|') {
                label.truncate(i);
            }
            let label = label.trim().to_string();
            let shape = match ty.as_str() {
                "start" | "end" => FlowShape::Round,
                "operation" => FlowShape::Rect,
                "condition" => FlowShape::Diamond,
                "subroutine" => FlowShape::Subroutine,
                "inputoutput" => FlowShape::Parallelogram,
                "parallel" => FlowShape::Rect,
                _ => {
                    return Err(format!(
                        "unsupported flowchart.js node type: '{}'",
                        ty
                    ))
                }
            };
            let label = if label.is_empty() { id } else { label.as_str() };
            b.ensure(id, Some(label), Some(shape));
            continue;
        }
        if line.contains("->") {
            // `st->op->cond` / `cond(yes)->e` / `cond(no)->op`.
            let segs: Vec<&str> = line.split("->").collect();
            if segs.len() < 2 {
                return Err(format!("unsupported flowchart.js syntax: '{}'", line));
            }
            let mut parsed: Vec<(String, Option<String>)> = Vec::new();
            let mut ok = true;
            for seg in &segs {
                let seg = seg.trim();
                if seg.is_empty() {
                    ok = false;
                    break;
                }
                if let Some(open) = seg.find('(') {
                    let id = seg[..open].trim().to_string();
                    let close = seg.rfind(')').unwrap_or(seg.len());
                    let lab = if close > open + 1 {
                        // flowchart.js branch spec: `cond(yes, right)`
                        // / `parallel(path1, bottom)` — the trailing
                        // direction (top/bottom/left/right) is layout,
                        // not label text.
                        let raw = clean_label(&seg[open + 1..close]);
                        let mut parts: Vec<&str> =
                            raw.split(',').map(|p| p.trim()).collect();
                        if parts.len() > 1
                            && matches!(
                                parts.last().unwrap().to_ascii_lowercase().as_str(),
                                "top" | "bottom" | "left" | "right"
                            )
                        {
                            parts.pop();
                        }
                        let joined = parts.join(", ");
                        if joined.is_empty() {
                            None
                        } else {
                            Some(joined)
                        }
                    } else {
                        None
                    };
                    if !is_valid_id_token(&id) {
                        ok = false;
                        break;
                    }
                    parsed.push((id, lab));
                } else {
                    if !is_valid_id_token(seg) {
                        ok = false;
                        break;
                    }
                    parsed.push((seg.to_string(), None));
                }
            }
            if !ok || parsed.len() < 2 {
                return Err(format!("unsupported flowchart.js syntax: '{}'", line));
            }
            for w in parsed.windows(2) {
                let (from, from_label) = &w[0];
                let (to, _) = &w[1];
                b.ensure(from, None, None);
                b.ensure(to, None, None);
                b.edges.push(FlowEdge {
                    from: from.clone(),
                    to: to.clone(),
                    label: from_label.clone(),
                    style: EdgeStyle::Solid,
                    start_end: EdgeEnd::None,
                    end_end: EdgeEnd::Arrow,
                    link_style: NodeStyle::default(),
                });
            }
            continue;
        }
        return Err(format!("unsupported flowchart.js syntax: '{}'", line));
    }
    if b.nodes.is_empty() {
        return Err("flowchart.js diagram contains no node definitions".to_string());
    }
    Ok(FlowDiagram {
        direction: FlowDir::TD,
        nodes: b.nodes,
        edges: b.edges,
        title: None,
        theme: None,
        theme_vars: Vec::new(),
        subgraphs: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// Sequence diagrams (Mermaid + js-sequence)
// ---------------------------------------------------------------------------

struct SeqBuilder {
    participants: Vec<SeqParticipant>,
    index: HashMap<String, usize>,
    autonumber: bool,
    autonumber_start: i64,
    autonumber_step: i64,
    title: Option<String>,
    boxes: Vec<SeqBox>,
}

impl SeqBuilder {
    fn new() -> Self {
        Self {
            participants: Vec::new(),
            index: HashMap::new(),
            autonumber: false,
            autonumber_start: 1,
            autonumber_step: 1,
            title: None,
            boxes: Vec::new(),
        }
    }

    fn ensure(&mut self, id: &str, label: Option<&str>, kind: Option<ParticipantKind>) {
        let id = id.trim();
        if id.is_empty() {
            return;
        }
        match self.index.get(id) {
            Some(&i) => {
                if let Some(l) = label {
                    if !l.is_empty() {
                        self.participants[i].label = l.to_string();
                    }
                }
                if let Some(k) = kind {
                    self.participants[i].kind = k;
                }
            }
            None => {
                let p = SeqParticipant {
                    id: id.to_string(),
                    label: label.unwrap_or(id).to_string(),
                    kind: kind.unwrap_or(ParticipantKind::Participant),
                };
                self.index.insert(id.to_string(), self.participants.len());
                self.participants.push(p);
            }
        }
    }
}

/// Arrow operators, longest first. Returns `(operator, kind_for_mermaid,
/// kind_for_js_sequence)`. In js-sequence `->` / `-->` are arrows;
/// in Mermaid they are plain lines.
fn find_seq_arrow(left: &str) -> Option<(usize, usize, SeqMessageKind, SeqMessageKind)> {
    const OPS: &[(&str, SeqMessageKind, SeqMessageKind)] = &[
        ("<<-->>", SeqMessageKind::BidirectionalDashed, SeqMessageKind::BidirectionalDashed),
        ("<<->>", SeqMessageKind::BidirectionalSolid, SeqMessageKind::BidirectionalSolid),
        ("-->>", SeqMessageKind::DashedArrow, SeqMessageKind::DashedArrow),
        ("->>", SeqMessageKind::SolidArrow, SeqMessageKind::SolidArrow),
        ("--x", SeqMessageKind::Cross, SeqMessageKind::Cross),
        ("-x", SeqMessageKind::Cross, SeqMessageKind::Cross),
        ("--)", SeqMessageKind::OpenArrow, SeqMessageKind::OpenArrow),
        ("-)", SeqMessageKind::OpenArrow, SeqMessageKind::OpenArrow),
        ("-->", SeqMessageKind::Dashed, SeqMessageKind::DashedArrow),
        ("->", SeqMessageKind::Solid, SeqMessageKind::SolidArrow),
        ("--", SeqMessageKind::Dashed, SeqMessageKind::DashedArrow),
    ];
    // Earliest match wins; ties broken by longest operator. (The old
    // longest-first scan misread `A->B-->>C` style lines and, worse,
    // found `--` inside other operators.)
    let mut best: Option<(usize, usize, SeqMessageKind, SeqMessageKind)> = None;
    for (op, mermaid_kind, js_kind) in OPS {
        if let Some(pos) = left.find(op) {
            let better = match &best {
                None => true,
                Some((bp, bl, _, _)) => pos < *bp || (pos == *bp && op.len() > *bl),
            };
            if better {
                best = Some((pos, op.len(), *mermaid_kind, *js_kind));
            }
        }
    }
    best
}

enum SeqActivation {
    None,
    ActivateTarget,
    DeactivateSender,
}

/// Parse one message line `A->>B: text` (colon optional), including
/// the activation shorthand `A->>+B` / `B-->>-A`.
/// Returns `None` if the line is not a well-formed message.
fn parse_seq_message(line: &str, js_sequence: bool) -> Option<(SeqMessage, SeqActivation)> {
    let (left, text) = match line.find(':') {
        Some(i) => (&line[..i], line[i + 1..].trim().to_string()),
        None => (line, String::new()),
    };
    let (pos, len, mermaid_kind, js_kind) = find_seq_arrow(left)?;
    let from = left[..pos].trim();
    let mut to = left[pos + len..].trim();
    let mut activation = SeqActivation::None;
    if let Some(t) = to.strip_prefix('+') {
        activation = SeqActivation::ActivateTarget;
        to = t.trim();
    } else if let Some(t) = to.strip_prefix('-') {
        activation = SeqActivation::DeactivateSender;
        to = t.trim();
    }
    if !is_valid_id_token(from) || !is_valid_id_token(to) {
        return None;
    }
    Some((
        SeqMessage {
            from: from.to_string(),
            to: to.to_string(),
            text: decode_entities(&text),
            kind: if js_sequence { js_kind } else { mermaid_kind },
        },
        activation,
    ))
}

/// Parse the `@{ "type": "database", "alias": "DB" }` participant
/// form. Only `participant` / `actor` types are drawn; other types
/// (database, queue, ...) return `None` so the diagram falls back
/// instead of showing a plain box for a database.
fn parse_seq_at_participant(rest: &str) -> Option<(String, Option<String>, ParticipantKind)> {
    let at = rest.find("@{")?;
    let id = rest[..at].trim();
    if !is_valid_id_token(id) {
        return None;
    }
    let inner = rest[at + 2..].strip_suffix('}')?;
    let mut alias = None;
    let mut kind = ParticipantKind::Participant;
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, value) = part.split_once(':')?;
        let key = clean_label(key).to_ascii_lowercase();
        let value = clean_label(value);
        match key.as_str() {
            "alias" => alias = Some(value),
            "type" => {
                kind = match value.to_ascii_lowercase().as_str() {
                    "participant" => ParticipantKind::Participant,
                    "actor" => ParticipantKind::Actor,
                    "database" => ParticipantKind::Database,
                    "queue" => ParticipantKind::Queue,
                    "collections" => ParticipantKind::Collections,
                    "boundary" => ParticipantKind::Boundary,
                    "control" => ParticipantKind::Control,
                    "entity" => ParticipantKind::Entity,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some((id.to_string(), alias, kind))
}

/// Parse `participant A as Label` / `actor A as Label` / bare
/// `participant A` / `participant A@{...}`.
/// Returns `None` when the line is not a declaration, `Some(false)`
/// when it looks like one but is malformed/unsupported.
fn parse_seq_participant_decl(line: &str, b: &mut SeqBuilder) -> Option<bool> {
    let (kw, kind) = if starts_with_word(line, "participant") {
        ("participant", ParticipantKind::Participant)
    } else if starts_with_word(line, "actor") {
        ("actor", ParticipantKind::Actor)
    } else if starts_with_word(line, "database") {
        ("database", ParticipantKind::Database)
    } else if starts_with_word(line, "queue") {
        ("queue", ParticipantKind::Queue)
    } else if starts_with_word(line, "collections") {
        ("collections", ParticipantKind::Collections)
    } else if starts_with_word(line, "boundary") {
        ("boundary", ParticipantKind::Boundary)
    } else if starts_with_word(line, "control") {
        ("control", ParticipantKind::Control)
    } else if starts_with_word(line, "entity") {
        ("entity", ParticipantKind::Entity)
    } else {
        return None;
    };
    let rest = line[kw.len()..].trim();
    if rest.is_empty() {
        return Some(false);
    }
    if rest.contains("@{") {
        return Some(match parse_seq_at_participant(rest) {
            Some((id, alias, k)) => {
                b.ensure(&id, alias.as_deref(), Some(k));
                true
            }
            None => false,
        });
    }
    // `A as Label`
    if let Some(i) = rest.find(" as ") {
        let id = rest[..i].trim();
        let label = rest[i + 4..].trim();
        if !is_valid_id_token(id) || label.is_empty() {
            return Some(false);
        }
        b.ensure(id, Some(label), Some(kind));
        return Some(true);
    }
    if !is_valid_id_token(rest) {
        return Some(false);
    }
    b.ensure(rest, None, Some(kind));
    Some(true)
}

/// Parse a `Note ...: text` line (case-insensitive keyword and
/// `left of` / `right of` / `over`). Returns the item or `None`.
fn parse_seq_note(line: &str, b: &mut SeqBuilder) -> Option<SeqItem> {
    let lower = line.to_ascii_lowercase();
    if !starts_with_word(&lower, "note") {
        return None;
    }
    let rest = line["note".len()..].trim();
    let rest_lower = rest.to_ascii_lowercase();
    let (over_part, text) = match rest.find(':') {
        Some(i) => (&rest[..i], rest[i + 1..].trim().to_string()),
        None => (rest, String::new()),
    };
    let over_lower = over_part.trim().to_ascii_lowercase();
    let mut over: Vec<String> = Vec::new();
    let ids_part: &str = if let Some(ids) = over_lower.strip_prefix("over ") {
        &over_part.trim()[over_part.trim().len() - ids.len()..]
    } else if let Some(id) = over_lower.strip_prefix("left of ") {
        &over_part.trim()[over_part.trim().len() - id.len()..]
    } else if let Some(id) = over_lower.strip_prefix("right of ") {
        &over_part.trim()[over_part.trim().len() - id.len()..]
    } else {
        let _ = rest_lower;
        return None;
    };
    for id in ids_part.split(',') {
        let id = id.trim();
        if !is_valid_id_token(id) {
            return None;
        }
        b.ensure(id, None, None);
        over.push(id.to_string());
    }
    if over.is_empty() {
        return None;
    }
    Some(SeqItem::Note {
        over,
        text: decode_entities(&text),
    })
}

enum BlockEnd {
    End,
    Branch(String),
    Eof,
}

/// Recursive-descent parser over cleaned sequence lines. Every line
/// must be understood; anything else is an error so the caller
/// falls back to source instead of silently dropping content.
/// `box` header tail: `[color] [label]`. A leading colour token
/// (name, `#hex`, `rgb(...)`) is the box colour when a label
/// follows it; otherwise the whole tail is the label.
fn parse_seq_box_header(rest: &str) -> (Option<String>, String) {
    let rest = rest.trim();
    if rest.is_empty() {
        return (None, String::new());
    }
    // rgb()/rgba() colour with spaces inside.
    if (rest.starts_with("rgb(") || rest.starts_with("rgba(")) && rest.contains(')') {
        let close = rest.find(')').unwrap();
        let label = rest[close + 1..].trim();
        if !label.is_empty() {
            return (
                parse_seq_rect_fill(&rest[..close + 1]),
                clean_label(label),
            );
        }
    }
    let mut parts = rest.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let tail = parts.next().unwrap_or("").trim();
    let is_color = first.starts_with('#')
        || matches!(
            first.to_ascii_lowercase().as_str(),
            "red" | "green" | "blue" | "yellow" | "orange" | "purple" | "pink"
                | "brown" | "gray" | "grey" | "black" | "white" | "aqua" | "teal"
                | "navy" | "maroon" | "olive" | "lime" | "cyan" | "magenta"
                | "silver" | "gold" | "beige" | "ivory" | "coral" | "salmon"
                | "khaki" | "lavender" | "violet" | "indigo" | "turquoise"
        );
    if is_color && !tail.is_empty() {
        let color = if first.starts_with('#') {
            parse_seq_rect_fill(first)
        } else {
            Some(first.to_ascii_lowercase())
        };
        (color, clean_label(tail))
    } else {
        (None, clean_label(rest))
    }
}

/// Participant id named by a declaration line (`participant A as X`,
/// `actor B@{...}`), for box membership.
fn seq_decl_id(line: &str) -> Option<String> {
    let rest = line.splitn(2, char::is_whitespace).nth(1)?.trim();
    let id: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '@')
        .collect();
    if is_valid_id_token(&id) {
        Some(id)
    } else {
        None
    }
}

struct SeqParser<'a> {
    lines: &'a [String],
    pos: usize,
    builder: SeqBuilder,
    js_sequence: bool,
}

impl<'a> SeqParser<'a> {
    /// Parse one `box [color] [label] ... end` grouping (the header
    /// line is already consumed): participant declarations, possibly
    /// with nested boxes. Members of nested boxes also belong to
    /// the enclosing box.
    fn parse_seq_box(&mut self, header_rest: &str) -> Result<Vec<String>, String> {
        let (color, label) = parse_seq_box_header(header_rest);
        let mut members: Vec<String> = Vec::new();
        loop {
            if self.pos >= self.lines.len() {
                return Err(
                    "sequenceDiagram 'box' block is not closed with 'end'".to_string()
                );
            }
            let inner = self.lines[self.pos].clone();
            self.pos += 1;
            if inner == "end" {
                break;
            }
            if inner == "box" || starts_with_word(&inner, "box ") {
                let rest = inner["box".len()..].trim().to_string();
                for id in self.parse_seq_box(&rest)? {
                    if !members.contains(&id) {
                        members.push(id);
                    }
                }
                continue;
            }
            match parse_seq_participant_decl(&inner, &mut self.builder) {
                Some(true) => {
                    if let Some(id) = seq_decl_id(&inner) {
                        if !members.contains(&id) {
                            members.push(id);
                        }
                    }
                }
                _ => {
                    return Err(format!(
                        "unsupported sequenceDiagram syntax: '{}'",
                        inner
                    ))
                }
            }
        }
        self.builder.boxes.push(SeqBox {
            label,
            color,
            members: members.clone(),
        });
        Ok(members)
    }

    /// Parse a block until `end`, a branch keyword in `branch_kws`
    /// (e.g. `else` for alt, `and` for par, `option` for critical),
    /// or EOF.
    fn parse_block(
        &mut self,
        branch_kws: &[&str],
    ) -> Result<(Vec<SeqItem>, BlockEnd), String> {
        let mut items: Vec<SeqItem> = Vec::new();
        while self.pos < self.lines.len() {
            let line = self.lines[self.pos].clone();
            self.pos += 1;
            let line = line.as_str();
            if line == "end" {
                return Ok((items, BlockEnd::End));
            }
            for kw in branch_kws {
                if line == *kw || starts_with_word(line, &format!("{} ", kw)) {
                    let label = line[kw.len()..].trim().to_string();
                    let label = if label.is_empty() {
                        kw.to_string()
                    } else {
                        label
                    };
                    return Ok((items, BlockEnd::Branch(label)));
                }
            }
            if !self.js_sequence {
                // Multi-branch frames.
                for (kw, branch_kw) in [("alt", "else"), ("par", "and"), ("critical", "option")] {
                    if line == kw || starts_with_word(line, &format!("{} ", kw)) {
                        let label = line[kw.len()..].trim().to_string();
                        let mut branches: Vec<(String, Vec<SeqItem>)> = Vec::new();
                        let mut cur_label = label;
                        loop {
                            let (branch_items, end) = self.parse_block(&[branch_kw])?;
                            branches.push((cur_label, branch_items));
                            match end {
                                BlockEnd::Branch(l) => cur_label = l,
                                BlockEnd::End => break,
                                BlockEnd::Eof => {
                                    return Err(format!(
                                        "sequenceDiagram '{}' block is not closed with 'end'",
                                        kw
                                    ))
                                }
                            }
                        }
                        items.push(SeqItem::Alt {
                            kind: kw.to_string(),
                            branches,
                        });
                        break;
                    }
                }
                if matches!(items.last(), Some(SeqItem::Alt { .. }))
                    && (line == "alt"
                        || line == "par"
                        || line == "critical"
                        || starts_with_word(line, "alt ")
                        || starts_with_word(line, "par ")
                        || starts_with_word(line, "critical "))
                {
                    continue;
                }
                // Single-branch frames.
                let mut handled_frame = false;
                for kw in ["loop", "opt", "break"] {
                    if line == kw || starts_with_word(line, &format!("{} ", kw)) {
                        let label = line[kw.len()..].trim().to_string();
                        let (inner, end) = self.parse_block(&[])?;
                        if !matches!(end, BlockEnd::End) {
                            return Err(format!(
                                "sequenceDiagram '{}' block is not closed with 'end'",
                                kw
                            ));
                        }
                        items.push(SeqItem::Loop {
                            kind: kw.to_string(),
                            label,
                            fill: None,
                            items: inner,
                        });
                        handled_frame = true;
                        break;
                    }
                }
                if handled_frame {
                    continue;
                }
                if line == "rect" || starts_with_word(line, "rect ") {
                    let spec = line["rect".len()..].trim();
                    let fill = parse_seq_rect_fill(spec).ok_or_else(|| {
                        format!("unsupported sequenceDiagram rect colour: '{}'", line)
                    })?;
                    let (inner, end) = self.parse_block(&[])?;
                    if !matches!(end, BlockEnd::End) {
                        return Err(
                            "sequenceDiagram 'rect' block is not closed with 'end'".to_string()
                        );
                    }
                    items.push(SeqItem::Loop {
                        kind: "rect".to_string(),
                        label: String::new(),
                        fill: Some(fill),
                        items: inner,
                    });
                    continue;
                }
                if line == "box" || starts_with_word(line, "box ") {
                    let rest = line["box".len()..].trim().to_string();
                    self.parse_seq_box(&rest)?;
                    continue;
                }
                if starts_with_word(line, "activate ") || starts_with_word(line, "deactivate ") {
                    let activate = line.starts_with("activate");
                    let kw = if activate { "activate" } else { "deactivate" };
                    let id = line[kw.len()..].trim();
                    if !is_valid_id_token(id) {
                        return Err(format!("unsupported sequenceDiagram syntax: '{}'", line));
                    }
                    self.builder.ensure(id, None, None);
                    items.push(if activate {
                        SeqItem::Activate(id.to_string())
                    } else {
                        SeqItem::Deactivate(id.to_string())
                    });
                    continue;
                }
                if starts_with_word(line, "autonumber") {
                    let rest = line["autonumber".len()..].trim();
                    if rest.is_empty() {
                        self.builder.autonumber = true;
                    } else if rest.eq_ignore_ascii_case("off") {
                        self.builder.autonumber = false;
                    } else {
                        let nums: Vec<&str> = rest.split_whitespace().collect();
                        let parse = |s: &str| s.parse::<i64>().ok();
                        match nums.as_slice() {
                            [a] => {
                                self.builder.autonumber_start = parse(a).ok_or_else(|| {
                                    format!("unsupported autonumber syntax: '{}'", line)
                                })?;
                                self.builder.autonumber = true;
                            }
                            [a, b] => {
                                self.builder.autonumber_start = parse(a).ok_or_else(|| {
                                    format!("unsupported autonumber syntax: '{}'", line)
                                })?;
                                self.builder.autonumber_step = parse(b).ok_or_else(|| {
                                    format!("unsupported autonumber syntax: '{}'", line)
                                })?;
                                self.builder.autonumber = true;
                            }
                            _ => {
                                return Err(format!(
                                    "unsupported autonumber syntax: '{}'",
                                    line
                                ))
                            }
                        }
                    }
                    continue;
                }
                if starts_with_word(line, "create ") {
                    let rest = line["create".len()..].trim();
                    let rest = rest
                        .strip_prefix("participant ")
                        .or_else(|| rest.strip_prefix("actor "))
                        .unwrap_or(rest);
                    // Reuse the declaration parser for id/alias/@{}.
                    let decl = format!("participant {}", rest);
                    match parse_seq_participant_decl(&decl, &mut self.builder) {
                        Some(true) => {
                            let id = rest
                                .split(|c: char| c.is_whitespace() || c == '@')
                                .next()
                                .unwrap_or("")
                                .to_string();
                            items.push(SeqItem::Create(id));
                            continue;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported sequenceDiagram syntax: '{}'",
                                line
                            ))
                        }
                    }
                }
                if starts_with_word(line, "destroy ") {
                    let id = line["destroy".len()..].trim();
                    if !is_valid_id_token(id) {
                        return Err(format!("unsupported sequenceDiagram syntax: '{}'", line));
                    }
                    self.builder.ensure(id, None, None);
                    items.push(SeqItem::Destroy(id.to_string()));
                    continue;
                }
                if line.starts_with("accTitle") || line.starts_with("accDescr") {
                    continue;
                }
                // Interactive link directives: no visual content.
                if starts_with_word(line, "link ") || starts_with_word(line, "links ") {
                    continue;
                }
            } else {
                // js-sequence Title.
                if let Some(t) = line
                    .strip_prefix("Title:")
                    .or_else(|| line.strip_prefix("title:"))
                {
                    self.builder.title = Some(t.trim().to_string());
                    continue;
                }
            }
            match parse_seq_participant_decl(line, &mut self.builder) {
                Some(true) => continue,
                Some(false) => {
                    return Err(format!("unsupported sequenceDiagram syntax: '{}'", line))
                }
                None => {}
            }
            if let Some(note) = parse_seq_note(line, &mut self.builder) {
                items.push(note);
                continue;
            }
            if let Some((msg, activation)) = parse_seq_message(line, self.js_sequence) {
                self.builder.ensure(&msg.from, None, None);
                self.builder.ensure(&msg.to, None, None);
                let (from, to) = (msg.from.clone(), msg.to.clone());
                items.push(SeqItem::Message(msg));
                match activation {
                    SeqActivation::ActivateTarget => items.push(SeqItem::Activate(to)),
                    SeqActivation::DeactivateSender => {
                        items.push(SeqItem::Deactivate(from))
                    }
                    SeqActivation::None => {}
                }
                continue;
            }
            return Err(format!(
                "unsupported {} syntax, falling back to source: '{}'",
                if self.js_sequence {
                    "js-sequence"
                } else {
                    "sequenceDiagram"
                },
                line
            ));
        }
        Ok((items, BlockEnd::Eof))
    }
}

/// `rect rgb(255, 0, 0)` / `rgba(0,0,0,.1)` / `rect #ff0000`
/// -> `#rrggbb` fill.
fn parse_seq_rect_fill(spec: &str) -> Option<String> {
    let spec = spec.trim();
    if let Some(hex) = spec.strip_prefix('#') {
        if (hex.len() == 3 || hex.len() == 6) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("#{}", hex.to_ascii_lowercase()));
        }
        return None;
    }
    let inner = spec
        .strip_prefix("rgb(")
        .or_else(|| spec.strip_prefix("rgba("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
    if parts.len() < 3 {
        return None;
    }
    let mut rgb = [0u8; 3];
    for (i, p) in parts.iter().take(3).enumerate() {
        rgb[i] = p.parse::<u8>().ok()?;
    }
    Some(format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]))
}

fn clean_seq_lines(src: &str, skip_header: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut skipped_header = false;
    for raw in src.lines() {
        let line = strip_comment(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if skip_header && !skipped_header && starts_with_word(&line, "sequenceDiagram") {
            skipped_header = true;
            // Statements after `;` on the header line still count.
            for stmt in split_semicolons(&line).into_iter().skip(1) {
                out.push(stmt);
            }
            continue;
        }
        // `;` separates statements (message text cannot contain a
        // bare `;` in Mermaid either — it is the separator).
        for stmt in split_semicolons(&line) {
            out.push(stmt);
        }
    }
    out
}

fn parse_sequence_mermaid(src: &str) -> Result<SeqDiagram, String> {
    let first = first_meaningful_line(src).unwrap_or_default();
    if !starts_with_word(&first, "sequenceDiagram") {
        return Err("mermaid sequence diagram must start with 'sequenceDiagram'".to_string());
    }
    let lines = clean_seq_lines(src, true);
    let mut parser = SeqParser {
        lines: &lines,
        pos: 0,
        builder: SeqBuilder::new(),
        js_sequence: false,
    };
    let (items, end) = parser.parse_block(&[])?;
    if matches!(end, BlockEnd::End) {
        return Err("sequenceDiagram has an unmatched 'end'".to_string());
    }
    if parser.builder.participants.is_empty() && items.is_empty() {
        return Err("sequenceDiagram contains no participants or messages".to_string());
    }
    Ok(SeqDiagram {
        participants: parser.builder.participants,
        items,
        autonumber: parser.builder.autonumber,
        autonumber_start: parser.builder.autonumber_start,
        autonumber_step: parser.builder.autonumber_step,
        title: parser.builder.title,
        theme: None,
        theme_vars: Vec::new(),
        boxes: parser.builder.boxes,
    })
}

fn parse_sequence_js(src: &str) -> Result<SeqDiagram, String> {
    let lines = clean_seq_lines(src, false);
    let mut parser = SeqParser {
        lines: &lines,
        pos: 0,
        builder: SeqBuilder::new(),
        js_sequence: true,
    };
    let (items, end) = parser.parse_block(&[])?;
    if matches!(end, BlockEnd::End) {
        return Err("js-sequence diagram has an unmatched 'end'".to_string());
    }
    if parser.builder.participants.is_empty() && items.is_empty() {
        return Err("js-sequence diagram contains no participants or messages".to_string());
    }
    Ok(SeqDiagram {
        participants: parser.builder.participants,
        items,
        autonumber: parser.builder.autonumber,
        autonumber_start: parser.builder.autonumber_start,
        autonumber_step: parser.builder.autonumber_step,
        title: parser.builder.title,
        theme: None,
        theme_vars: Vec::new(),
        boxes: parser.builder.boxes,
    })
}


// ---------------------------------------------------------------------------
// Dates (Gantt) — Howard Hinnant's civil <-> days algorithms, std only.
// ---------------------------------------------------------------------------

/// Days since 1970-01-01 for a civil date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Civil date for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD` -> days since epoch.
fn parse_iso_date(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.trim().split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !valid_civil_date(y, m, d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// `YYYY-MM-DD HH:MM[:SS]` (or `T` separator) -> minutes since epoch.
fn parse_iso_datetime(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = s.split_once([' ', 'T'])?;
    let day = parse_iso_date(date)?;
    let parts: Vec<&str> = time.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let h: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let sec: i64 = if parts.len() == 3 { parts[2].parse().ok()? } else { 0 };
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&sec) {
        return None;
    }
    Some(day * 1440 + h * 60 + m)
}

fn valid_civil_date(y: i64, m: i64, d: i64) -> bool {
    if !(1..=12).contains(&m) || d < 1 {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if leap {
                29
            } else {
                28
            }
        }
    };
    d <= dim
}

/// Day of week for days-since-epoch: 0 = Sunday .. 6 = Saturday
/// (1970-01-01 was a Thursday).
fn weekday_of(day: i64) -> u8 {
    (day + 4).rem_euclid(7) as u8
}

/// Today as days since epoch in the *local* timezone (the
/// `todayMarker` line must sit on the user's calendar day, not
/// UTC's). Unix uses libc `localtime_r` directly (no extra crate);
/// other platforms fall back to UTC.
pub fn today_day() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    local_day_from_unix(secs)
}

/// Local calendar day (days since epoch) containing Unix time `secs`.
#[cfg(unix)]
pub fn local_day_from_unix(secs: i64) -> i64 {
    // struct tm starts with nine `int`s (sec, min, hour, mday, mon,
    // year, wday, yday, isdst) on glibc and musl alike; allocate a
    // generous zeroed buffer and read only mday/mon/year.
    #[repr(C)]
    struct Tm {
        fields: [i32; 9],
        _rest: [i64; 4],
    }
    extern "C" {
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        fn tzset();
    }
    // Pick up TZ changes (glibc caches the zone after first use).
    unsafe { tzset() };
    let mut tm = Tm {
        fields: [0; 9],
        _rest: [0; 4],
    };
    let ok = unsafe { !localtime_r(&secs, &mut tm).is_null() };
    if ok {
        let (mday, mon, year) = (tm.fields[3] as i64, tm.fields[4] as i64 + 1, tm.fields[5] as i64 + 1900);
        if (1..=12).contains(&mon) && (1..=31).contains(&mday) {
            return days_from_civil(year, mon, mday);
        }
    }
    secs.div_euclid(86_400)
}

#[cfg(not(unix))]
pub fn local_day_from_unix(secs: i64) -> i64 {
    secs.div_euclid(86_400)
}

const MONTH_NAMES: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Parse a date with a Mermaid `dateFormat` string. Supported tokens:
/// `YYYY`, `YY`, `MM`, `M`, `DD`, `D`, `MMM` / `MMMM` (month name,
/// e.g. `Jan` / `January`); every other format character must match
/// literally. So `DD/MM/YYYY`, `MM-DD-YYYY`, `YYYY.MM.DD`,
/// `DD MMM YYYY` all work, as does the default `YYYY-MM-DD`.
/// `HH:mm[:ss]` time tokens are supported; the result is minutes
/// since the epoch (midnight for date-only formats).
fn parse_date_with_format(s: &str, fmt: &str) -> Option<i64> {
    let s = s.trim();
    let sc: Vec<char> = s.chars().collect();
    let fc: Vec<char> = fmt.chars().collect();
    let (mut si, mut fi) = (0usize, 0usize);
    let (mut year, mut month, mut day) = (None, None, None);
    let (mut hour, mut minute, mut second) = (0i64, 0i64, 0i64);
    let take_digits = |sc: &[char], si: &mut usize, max: usize| -> Option<i64> {
        let start = *si;
        while *si < sc.len() && sc[*si].is_ascii_digit() && *si - start < max {
            *si += 1;
        }
        if *si == start {
            return None;
        }
        sc[start..*si].iter().collect::<String>().parse().ok()
    };
    while fi < fc.len() {
        let rest: String = fc[fi..].iter().collect();
        if rest.starts_with("YYYY") {
            year = Some(take_digits(&sc, &mut si, 4)?);
            fi += 4;
        } else if rest.starts_with("YY") {
            let y = take_digits(&sc, &mut si, 2)?;
            year = Some(if y < 70 { 2000 + y } else { 1900 + y });
            fi += 2;
        } else if rest.starts_with("MMMM") || rest.starts_with("MMM") {
            let name: String = sc[si..]
                .iter()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            if name.len() < 3 {
                return None;
            }
            let m = MONTH_NAMES
                .iter()
                .position(|n| *n == name[..3].to_ascii_lowercase())?;
            month = Some(m as i64 + 1);
            si += name.len();
            fi += if rest.starts_with("MMMM") { 4 } else { 3 };
        } else if rest.starts_with("MM") {
            month = Some(take_digits(&sc, &mut si, 2)?);
            fi += 2;
        } else if rest.starts_with('M') {
            month = Some(take_digits(&sc, &mut si, 2)?);
            fi += 1;
        } else if rest.starts_with("DD") {
            day = Some(take_digits(&sc, &mut si, 2)?);
            fi += 2;
        } else if rest.starts_with('D') {
            day = Some(take_digits(&sc, &mut si, 2)?);
            fi += 1;
        } else if rest.starts_with("HH") || rest.starts_with('H') {
            hour = take_digits(&sc, &mut si, 2)?;
            fi += if rest.starts_with("HH") { 2 } else { 1 };
        } else if rest.starts_with("mm") {
            minute = take_digits(&sc, &mut si, 2)?;
            fi += 2;
        } else if rest.starts_with("ss") {
            second = take_digits(&sc, &mut si, 2)?;
            fi += 2;
        } else {
            // Literal separator must match (whitespace matches any run).
            if fc[fi].is_whitespace() {
                while si < sc.len() && sc[si].is_whitespace() {
                    si += 1;
                }
                fi += 1;
            } else {
                if si >= sc.len() || sc[si] != fc[fi] {
                    return None;
                }
                si += 1;
                fi += 1;
            }
        }
    }
    if si != sc.len() {
        return None;
    }
    let (y, m, d) = (year?, month?, day?);
    if !valid_civil_date(y, m, d)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    // Minutes since epoch; date-only formats land at midnight.
    Some(days_from_civil(y, m, d) * 1440 + hour * 60 + minute)
}

/// Is `day` excluded by the gantt `excludes` settings?
fn gantt_day_excluded(
    day: i64,
    excludes_weekends: bool,
    weekend_start: u8,
    excluded_dates: &[i64],
) -> bool {
    if excluded_dates.contains(&day) {
        return true;
    }
    if excludes_weekends {
        let dow = weekday_of(day);
        if dow == weekend_start % 7 || dow == (weekend_start + 1) % 7 {
            return true;
        }
    }
    false
}

/// End day for a task starting at `start` with a duration of `n` days,
/// skipping excluded days: the smallest end such that the number of
/// non-excluded days in `[start, end)` is `n`.
fn gantt_add_duration(
    start: i64,
    n: i64,
    excludes_weekends: bool,
    weekend_start: u8,
    excluded_dates: &[i64],
) -> i64 {
    if n <= 0 {
        return start;
    }
    if !excludes_weekends && excluded_dates.is_empty() {
        return start + n;
    }
    let mut end = start;
    let mut counted = 0i64;
    // Bounded: even excluding 2 of every 7 days, n working days fit in
    // well under n*3 calendar days; the cap only guards pathological
    // excluded-date lists.
    while counted < n && end - start < n * 3 + 370 {
        if !gantt_day_excluded(end, excludes_weekends, weekend_start, excluded_dates) {
            counted += 1;
        }
        end += 1;
    }
    end
}

/// First non-excluded day at or after `day`: a task whose start
/// falls on an excluded day is postponed to the next working day.
fn gantt_shift_start(
    day: i64,
    excludes_weekends: bool,
    weekend_start: u8,
    excluded_dates: &[i64],
) -> i64 {
    if !excludes_weekends && excluded_dates.is_empty() {
        return day;
    }
    let mut d = day;
    // Bounded for pathological excluded-date lists; weekends repeat
    // weekly and explicit dates are finite, so this always ends.
    while gantt_day_excluded(d, excludes_weekends, weekend_start, excluded_dates)
        && d - day < 3660
    {
        d += 1;
    }
    d
}

/// Duration -> minutes: `30m`, `24h`, `7d`, `1w`, `90s`, decimals
/// allowed (`1.5d`). Negative durations are rejected.
fn parse_duration_minutes(s: &str) -> Option<i64> {
    let s = s.trim();
    let (num, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 0.0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1.0 / 60.0)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 60.0)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 1440.0)
    } else if let Some(n) = s.strip_suffix('w') {
        (n, 10080.0)
    } else {
        return None;
    };
    let v: f64 = num.trim().parse().ok()?;
    if v < 0.0 || !v.is_finite() {
        return None;
    }
    Some((v * mult).round() as i64)
}


// ---------------------------------------------------------------------------
// Mermaid Gantt
// ---------------------------------------------------------------------------

enum GanttBound {
    /// Minutes since epoch (day * 1440 + minute of day).
    Date(i64),
    /// Start after all of these tasks end (`after a b`).
    After(Vec<String>),
    /// End when the earliest of these tasks starts (`until a b`).
    Until(Vec<String>),
    /// Duration in minutes.
    Duration(i64),
    /// Implicit start: after the previous task ends (single-field
    /// `Task :24d` form).
    AfterPrevious,
}

struct GanttRawTask {
    name: String,
    id: Option<String>,
    start: GanttBound,
    end: GanttBound,
    status: GanttStatus,
    section: String,
    order: usize,
}

fn parse_gantt_bound(s: &str, date_format: &str) -> Option<GanttBound> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("after ") {
        let ids: Vec<String> = rest.split_whitespace().map(|x| x.to_string()).collect();
        if !ids.is_empty() && ids.iter().all(|id| is_valid_id_token(id)) {
            return Some(GanttBound::After(ids));
        }
        return None;
    }
    if let Some(rest) = s.strip_prefix("until ") {
        let ids: Vec<String> = rest.split_whitespace().map(|x| x.to_string()).collect();
        if !ids.is_empty() && ids.iter().all(|id| is_valid_id_token(id)) {
            return Some(GanttBound::Until(ids));
        }
        return None;
    }
    if let Some(mins) = parse_date_with_format(s, date_format)
        .or_else(|| parse_iso_datetime(s))
        .or_else(|| parse_iso_date(s).map(|d| d * 1440))
    {
        return Some(GanttBound::Date(mins));
    }
    parse_duration_minutes(s).map(GanttBound::Duration)
}

/// Parse one Gantt task line, `Name : [tags,] [id,] start, end`.
/// The name may itself contain colons: the separator is the last
/// colon whose remainder parses as a task specification.
/// Returns `None` for lines that are not well-formed task lines.
fn parse_gantt_task_line(
    line: &str,
    section: &str,
    date_format: &str,
    order: usize,
) -> Option<GanttRawTask> {
    // Try colon positions from last to first (longest name wins).
    let colons: Vec<usize> = line.match_indices(':').map(|(i, _)| i).collect();
    for &ci in colons.iter().rev() {
        let name = clean_label(&line[..ci]);
        if name.is_empty() {
            continue;
        }
        let rest = &line[ci + 1..];
        let mut fields: Vec<String> = rest
            .split(',')
            .map(|f| f.trim().to_string())
            .collect();
        if fields.iter().any(|f| f.is_empty()) {
            continue;
        }
        // Leading status tags (`crit`, `active`, `done`,
        // `milestone`, `vert`); combinations keep the most
        // specific marker (vert/milestone > crit > active > done).
        let mut status = GanttStatus::Normal;
        let rank = |s: GanttStatus| match s {
            GanttStatus::Normal => 0,
            GanttStatus::Done => 1,
            GanttStatus::Active => 2,
            GanttStatus::Crit => 3,
            GanttStatus::Milestone => 4,
            GanttStatus::Vert => 5,
        };
        while let Some(f) = fields.first() {
            let matched = match f.to_ascii_lowercase().as_str() {
                "active" => Some(GanttStatus::Active),
                "done" => Some(GanttStatus::Done),
                "crit" => Some(GanttStatus::Crit),
                "milestone" => Some(GanttStatus::Milestone),
                "vert" => Some(GanttStatus::Vert),
                _ => None,
            };
            match matched {
                Some(s) => {
                    if rank(s) > rank(status) {
                        status = s;
                    }
                    fields.remove(0);
                }
                None => break,
            }
        }
        let (id, start, end) = match fields.len() {
            3 => {
                if !is_valid_id_token(&fields[0]) {
                    continue;
                }
                let start = match parse_gantt_bound(&fields[1], date_format) {
                    Some(v) => v,
                    None => continue,
                };
                let end = match parse_gantt_bound(&fields[2], date_format) {
                    Some(v) => v,
                    None => continue,
                };
                (Some(fields[0].clone()), start, end)
            }
            2 => {
                let start = match parse_gantt_bound(&fields[0], date_format) {
                    Some(v) => v,
                    None => continue,
                };
                let end = match parse_gantt_bound(&fields[1], date_format) {
                    Some(v) => v,
                    None => continue,
                };
                (None, start, end)
            }
            1 => {
                // `Task :24d` — duration only, starts after the
                // previous task.
                match parse_duration_minutes(&fields[0]) {
                    Some(mins) => (None, GanttBound::AfterPrevious, GanttBound::Duration(mins)),
                    None => continue,
                }
            }
            _ => continue,
        };
        // A duration cannot be a start; `until` cannot be a start.
        if matches!(start, GanttBound::Duration(_) | GanttBound::Until(_)) {
            continue;
        }
        return Some(GanttRawTask {
            name,
            id,
            start,
            end,
            status,
            section: section.to_string(),
            order,
        });
    }
    None
}

/// Add a duration in minutes to a start in minutes, skipping
/// excluded days for the whole-day part.
fn gantt_add_minutes(
    start_min: i64,
    dur_min: i64,
    excludes_weekends: bool,
    weekend_start: u8,
    excluded_dates: &[i64],
) -> i64 {
    if dur_min <= 0 {
        return start_min;
    }
    let start_day = start_min.div_euclid(1440);
    let minute_of_day = start_min.rem_euclid(1440);
    let whole_days = dur_min / 1440;
    let rem = dur_min % 1440;
    let end_day = gantt_add_duration(
        start_day,
        whole_days,
        excludes_weekends,
        weekend_start,
        excluded_dates,
    );
    end_day * 1440 + minute_of_day + rem
}

fn parse_gantt(src: &str) -> Result<GanttDiagram, String> {
    let first = first_meaningful_line(src).unwrap_or_default();
    if !starts_with_word(&first, "gantt") {
        return Err("mermaid gantt chart must start with 'gantt'".to_string());
    }
    let mut title: Option<String> = None;
    let mut section = String::new();
    let mut raw: Vec<GanttRawTask> = Vec::new();
    let mut skipped_header = false;
    let mut date_format = "YYYY-MM-DD".to_string();
    let mut excludes_weekends = false;
    let mut weekend_start: u8 = 6; // Saturday
    let mut excluded_dates: Vec<i64> = Vec::new();
    let mut today_marker = true;
    let mut today_color: Option<String> = None;
    let mut axis_format: Option<String> = None;
    let mut tick_interval_days: Option<i64> = None;
    let mut inclusive_end_dates = false;
    let mut order = 0usize;
    for raw_line in src.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        for stmt in split_semicolons(line) {
            let line = stmt.as_str();
            if !skipped_header && starts_with_word(line, "gantt") {
                skipped_header = true;
                continue;
            }
            if line.starts_with("accTitle") || line.starts_with("accDescr") {
                continue;
            }
            if let Some(t) = line.strip_prefix("title ") {
                title = Some(t.trim().to_string());
                continue;
            }
            if let Some(f) = line.strip_prefix("dateFormat") {
                let f = f.trim();
                if f.is_empty() {
                    return Err("gantt dateFormat without a format".to_string());
                }
                date_format = f.to_string();
                continue;
            }
            if let Some(f) = line.strip_prefix("axisFormat") {
                let f = f.trim();
                if !f.is_empty() {
                    axis_format = Some(f.to_string());
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("tickInterval") {
                // `tickInterval 1week` / `2day` / `1month`.
                let rest = rest.trim().to_ascii_lowercase();
                let (num, unit) = rest.split_at(
                    rest.find(|c: char| c.is_ascii_alphabetic())
                        .unwrap_or(rest.len()),
                );
                let n: i64 = num.trim().parse().map_err(|_| {
                    format!("unsupported gantt tickInterval: '{}'", line)
                })?;
                tick_interval_days = Some(match unit.trim() {
                    "day" | "days" => n,
                    "week" | "weeks" => n * 7,
                    "month" | "months" => n * 30,
                    _ => {
                        return Err(format!(
                            "unsupported gantt tickInterval: '{}'",
                            line
                        ))
                    }
                });
                continue;
            }
            if line == "inclusiveEndDates" {
                inclusive_end_dates = true;
                continue;
            }
            if line == "topAxis" {
                // Our axis is already at the top.
                continue;
            }
            if let Some(rest) = line.strip_prefix("todayMarker") {
                let rest = rest.trim();
                if rest.eq_ignore_ascii_case("off") {
                    today_marker = false;
                } else {
                    today_marker = true;
                    for part in rest.split(',') {
                        if let Some(c) = part.trim().strip_prefix("stroke:") {
                            let c = c.trim();
                            if !c.is_empty() {
                                today_color = Some(c.to_string());
                            }
                        }
                    }
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("excludes") {
                for part in rest.split(',') {
                    let part = part.trim();
                    if part.eq_ignore_ascii_case("weekends") {
                        excludes_weekends = true;
                    } else if let Some(d) = parse_date_with_format(part, &date_format)
                        .map(|mins| mins.div_euclid(1440))
                        .or_else(|| parse_iso_date(part))
                    {
                        excluded_dates.push(d);
                    } else if !part.is_empty() {
                        return Err(format!(
                            "unsupported gantt excludes entry: '{}'",
                            part
                        ));
                    }
                }
                continue;
            }
            if let Some(rest) = line
                .strip_prefix("weekday")
                .or_else(|| line.strip_prefix("weekend"))
            {
                let name = rest.trim().to_ascii_lowercase();
                weekend_start = match name.as_str() {
                    "sunday" => 0,
                    "monday" => 1,
                    "tuesday" => 2,
                    "wednesday" => 3,
                    "thursday" => 4,
                    "friday" => 5,
                    "saturday" => 6,
                    _ => {
                        return Err(format!(
                            "unsupported gantt weekday: '{}'",
                            line
                        ))
                    }
                };
                continue;
            }
            if let Some(s) = line.strip_prefix("section ") {
                section = s.trim().to_string();
                continue;
            }
            if starts_with_word(line, "click ") {
                // Interactive link only; no visual content.
                continue;
            }
            match parse_gantt_task_line(line, &section, &date_format, order) {
                Some(t) => {
                    order += 1;
                    raw.push(t);
                }
                None => {
                    return Err(format!(
                        "unsupported gantt syntax, falling back to source: '{}'",
                        line
                    ))
                }
            }
        }
    }
    if raw.is_empty() {
        return Err("gantt chart contains no tasks".to_string());
    }
    // Duplicate ids would make after/until ambiguous.
    {
        let mut seen: HashSet<&str> = HashSet::new();
        for t in &raw {
            if let Some(id) = &t.id {
                if !seen.insert(id.as_str()) {
                    return Err(format!("gantt chart has duplicate task id '{}'", id));
                }
            }
        }
    }
    // Resolve bounds in minutes. `after`/`until` may reference tasks
    // defined later, so resolve in passes until fixpoint.
    let mut resolved: HashMap<String, (i64, i64)> = HashMap::new();
    let mut resolved_by_order: HashMap<usize, (i64, i64)> = HashMap::new();
    let mut tasks: Vec<(usize, GanttTask)> = Vec::new();
    let mut pending: Vec<GanttRawTask> = raw;
    loop {
        let mut progress = false;
        let mut still_pending: Vec<GanttRawTask> = Vec::new();
        for t in pending {
            let start = match &t.start {
                GanttBound::Date(m) => Some(*m),
                GanttBound::AfterPrevious => {
                    if t.order == 0 {
                        return Err(
                            "gantt task with only a duration has no previous task"
                                .to_string(),
                        );
                    }
                    resolved_by_order.get(&(t.order - 1)).map(|(_, e)| *e)
                }
                GanttBound::After(ids) => {
                    let mut acc: Option<i64> = None;
                    let mut ready = true;
                    for id in ids {
                        match resolved.get(id) {
                            Some((_, e)) => acc = Some(acc.map(|a| a.max(*e)).unwrap_or(*e)),
                            None => ready = false,
                        }
                    }
                    if ready { acc } else { None }
                }
                _ => None,
            };
            let raw_start = match start {
                Some(s) => s,
                None => {
                    still_pending.push(t);
                    continue;
                }
            };
            // A start on an excluded day moves to the next working
            // day (keeping its minute of day).
            let start_day = raw_start.div_euclid(1440);
            let shifted_day = gantt_shift_start(
                start_day,
                excludes_weekends,
                weekend_start,
                &excluded_dates,
            );
            let start = raw_start + (shifted_day - start_day) * 1440;
            let end = match &t.end {
                // Explicit end date: its span from the written start
                // is the duration, counted in working days.
                GanttBound::Date(m) => {
                    let mut span = *m - raw_start;
                    if inclusive_end_dates {
                        span += 1440;
                    }
                    if span < 0 {
                        return Err(format!(
                            "gantt task '{}' ends before it starts",
                            t.name
                        ));
                    }
                    Some(gantt_add_minutes(
                        start,
                        span,
                        excludes_weekends,
                        weekend_start,
                        &excluded_dates,
                    ))
                }
                GanttBound::Duration(mins) => Some(gantt_add_minutes(
                    start,
                    *mins,
                    excludes_weekends,
                    weekend_start,
                    &excluded_dates,
                )),
                GanttBound::Until(ids) => {
                    let mut acc: Option<i64> = None;
                    let mut ready = true;
                    for id in ids {
                        match resolved.get(id) {
                            Some((s, _)) => acc = Some(acc.map(|a| a.min(*s)).unwrap_or(*s)),
                            None => ready = false,
                        }
                    }
                    if ready { acc } else { None }
                }
                GanttBound::After(ids) => {
                    let mut acc: Option<i64> = None;
                    let mut ready = true;
                    for id in ids {
                        match resolved.get(id) {
                            Some((_, e)) => acc = Some(acc.map(|a| a.max(*e)).unwrap_or(*e)),
                            None => ready = false,
                        }
                    }
                    if ready { acc } else { None }
                }
                GanttBound::AfterPrevious => None,
            };
            let end = match end {
                Some(e) => e,
                None => {
                    still_pending.push(t);
                    continue;
                }
            };
            if end < start {
                return Err(format!("gantt task '{}' ends before it starts", t.name));
            }
            if let Some(id) = &t.id {
                resolved.insert(id.clone(), (start, end));
            }
            resolved_by_order.insert(t.order, (start, end));
            tasks.push((
                t.order,
                GanttTask {
                    name: t.name,
                    id: t.id,
                    start_day: start.div_euclid(1440),
                    end_day: end.div_euclid(1440),
                    start_frac: start.rem_euclid(1440) as f64 / 1440.0,
                    end_frac: end.rem_euclid(1440) as f64 / 1440.0,
                    status: t.status,
                    section: t.section,
                },
            ));
            progress = true;
        }
        pending = still_pending;
        if pending.is_empty() {
            break;
        }
        if !progress {
            return Err(
                "gantt chart has an unresolvable 'after'/'until' reference".to_string(),
            );
        }
    }
    tasks.sort_by_key(|(o, _)| *o);
    Ok(GanttDiagram {
        title,
        theme: None,
        theme_vars: Vec::new(),
        tasks: tasks.into_iter().map(|(_, t)| t).collect(),
        excludes_weekends,
        weekend_start,
        excluded_dates,
        today_marker,
        today_color,
        axis_format,
        tick_interval_days,
        inclusive_end_dates,
    })
}


// ---------------------------------------------------------------------------
// Mermaid pie
// ---------------------------------------------------------------------------

fn parse_pie(src: &str) -> Result<PieDiagram, String> {
    let first = first_meaningful_line(src).unwrap_or_default();
    if !starts_with_word(&first, "pie") {
        return Err("mermaid pie chart must start with 'pie'".to_string());
    }
    let show_data = first.contains("showData");
    // Inline header title: `pie title Pets`, `pie showData title Pets`.
    let mut title: Option<String> = None;
    {
        let rest = first[3..].trim();
        let rest = rest.strip_prefix("showData").map(|r| r.trim()).unwrap_or(rest);
        if let Some(t) = rest.strip_prefix("title ") {
            let t = clean_label(t);
            if !t.is_empty() {
                title = Some(t);
            }
        }
    }
    let mut slices: Vec<PieSlice> = Vec::new();
    let mut skipped_header = false;
    for raw_line in src.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !skipped_header && starts_with_word(line, "pie") {
            skipped_header = true;
            continue;
        }
        if let Some(t) = line
            .strip_prefix("title ")
            .or_else(|| line.strip_prefix("title:"))
        {
            title = Some(clean_label(t));
            continue;
        }
        // `"A: B" : 1` — a quoted label may contain colons; the
        // separator is the colon after the closing quote (for
        // unquoted labels, the last colon before the number).
        let split = if let Some(rest) = line.strip_prefix('"') {
            rest.find('"').and_then(|end| {
                let after = rest[end + 1..].trim_start();
                after
                    .strip_prefix(':')
                    .map(|v| (&line[..end + 2], v))
            })
        } else {
            line.rsplit_once(':')
        };
        if let Some((label, value)) = split {
            let label = clean_label(label);
            let value: f64 = match value.trim().parse() {
                Ok(v) => v,
                Err(_) => continue,
            };
            if label.is_empty() || !value.is_finite() {
                continue;
            }
            // Zero and negative slices are kept: they appear in the
            // legend (0% / annotated as excluded) instead of
            // silently disappearing.
            slices.push(PieSlice { label, value });
        }
    }
    if slices.is_empty() {
        return Err("pie chart contains no slices".to_string());
    }
    let total: f64 = slices.iter().map(|s| s.value.max(0.0)).sum();
    if total <= 0.0 {
        return Err(
            "pie chart has no positive slices (zero/negative values cannot be drawn)"
                .to_string(),
        );
    }
    Ok(PieDiagram {
        title,
        theme: None,
        theme_vars: Vec::new(),
        show_data,
        slices,
    })
}

// ---------------------------------------------------------------------------
// Mermaid class diagram
// ---------------------------------------------------------------------------

/// `List~T~` -> (`List`, Some(`T`)); plain names pass through.
fn split_generic(token: &str) -> (&str, Option<&str>) {
    if let Some(start) = token.find('~') {
        if let Some(end) = token[start + 1..].find('~') {
            let generic = &token[start + 1..start + 1 + end];
            if !generic.is_empty() {
                return (&token[..start], Some(generic));
            }
        }
    }
    (token, None)
}

/// Member text generics: `List~T~ items` -> `List<T> items`.
fn convert_generics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '~' {
            let mut inner = String::new();
            let mut closed = false;
            for c2 in chars.by_ref() {
                if c2 == '~' {
                    closed = true;
                    break;
                }
                inner.push(c2);
            }
            if closed && !inner.trim().is_empty() && inner.len() <= 80 {
                out.push('<');
                out.push_str(&inner);
                out.push('>');
            } else {
                out.push('~');
                out.push_str(&inner);
                if closed {
                    out.push('~');
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

struct ClassBuilder {
    classes: Vec<ClassNode>,
    index: HashMap<String, usize>,
    relations: Vec<ClassRelation>,
}

impl ClassBuilder {
    fn new() -> Self {
        Self {
            classes: Vec::new(),
            index: HashMap::new(),
            relations: Vec::new(),
        }
    }

    fn ensure(&mut self, name: &str) -> usize {
        self.ensure_in(name, None)
    }

    fn ensure_in(&mut self, name: &str, namespace: Option<&str>) -> usize {
        let (name, generic) = split_generic(name.trim());
        match self.index.get(name) {
            Some(&i) => {
                if self.classes[i].generic.is_none() {
                    self.classes[i].generic = generic.map(|g| g.to_string());
                }
                if self.classes[i].namespace.is_none() {
                    self.classes[i].namespace = namespace.map(|n| n.to_string());
                }
                i
            }
            None => {
                let i = self.classes.len();
                self.classes.push(ClassNode {
                    name: name.to_string(),
                    generic: generic.map(|g| g.to_string()),
                    namespace: namespace.map(|n| n.to_string()),
                    link: None,
                    members: Vec::new(),
                    is_interface: false,
                    is_abstract: false,
                    label: None,
                    annotations: Vec::new(),
                    style: NodeStyle::default(),
                });
                self.index.insert(name.to_string(), i);
                i
            }
        }
    }

    fn add_member(&mut self, class: &str, visibility: char, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let i = self.ensure(class);
        self.classes[i].members.push(ClassMember {
            visibility,
            text: convert_generics(text),
        });
    }

    fn add_annotation(&mut self, class: &str, annotation: &str) {
        let i = self.ensure(class);
        let a = annotation.trim().to_string();
        if a.eq_ignore_ascii_case("interface") {
            self.classes[i].is_interface = true;
        }
        if a.eq_ignore_ascii_case("abstract") {
            self.classes[i].is_abstract = true;
        }
        if !self.classes[i].annotations.contains(&a) {
            self.classes[i].annotations.push(a);
        }
    }
}

/// A valid class endpoint token: identifier with optional `~Generic~`.
fn is_valid_class_token(s: &str) -> bool {
    // `Map~K, V~`: whitespace is allowed *inside* the generic
    // brackets, just not in the class name itself.
    let (name, generic) = split_generic(s);
    is_valid_id_token(name)
        && generic
            .map(|g| {
                !g.trim().is_empty()
                    && g.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ',' | ' ' | '~' | '.'))
            })
            .unwrap_or(true)
        && (generic.is_some() || !s.contains(char::is_whitespace))
}

/// Split class/state source into statements: `;` separators and
/// `{` / `}` block delimiters become their own statements (outside
/// quotes), so `class A { +int x; +foo() }` works on one line.
fn split_brace_statements(src: &str, skip_header: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut skipped = false;
    for raw in src.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if !skipped && skip_header(line) {
            skipped = true;
            for stmt in split_semicolons_quoted(line).into_iter().skip(1) {
                push_brace_statements(&stmt, &mut out);
            }
            continue;
        }
        for stmt in split_semicolons_quoted(line) {
            push_brace_statements(&stmt, &mut out);
        }
    }
    out
}

fn push_brace_statements(stmt: &str, out: &mut Vec<String>) {
    let mut cur = String::new();
    let mut in_quote = false;
    let chars: Vec<char> = stmt.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        let c = *c;
        // erDiagram cardinality braces (`o{`, `|{`, `}o`, `}|`) are
        // part of the relation operator, not block delimiters.
        let er_brace = (c == '{'
            && i > 0
            && matches!(chars[i - 1], 'o' | '|'))
            || (c == '}'
                && chars
                    .get(i + 1)
                    .map(|n| matches!(n, 'o' | '|'))
                    .unwrap_or(false));
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.push(c);
            }
            '{' | '}' if !in_quote && !er_brace => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur = String::new();
                out.push(c.to_string());
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
}

struct ClassOp {
    pos: usize,
    len: usize,
    kind: ClassRelKind,
    from_lollipop: bool,
    to_lollipop: bool,
}

/// Find a relation operator: optional left marker (`<|`, `*`, `o`,
/// `()`, `<`), line (`--` solid / `..` dashed), optional right
/// marker (`|>`, `*`, `o`, `()`, `>`).
fn find_class_operator(line: &str) -> Option<ClassOp> {
    // Search outside quotes (cardinality labels may contain dashes).
    let bytes = line.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if in_quote {
            i += 1;
            continue;
        }
        let two = line.get(i..i + 2).unwrap_or("");
        if two == "--" || two == ".." {
            let dashed = two == "..";
            // Extend over extra dashes/dots (`---`).
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] == bytes[i] {
                j += 1;
            }
            // Left marker immediately before the line.
            let left = &line[..i];
            let (from_lollipop, left_marker) = if left.ends_with("()") {
                (true, "lollipop")
            } else if left.ends_with("<|") {
                (false, "triangle")
            } else if left.ends_with('*') {
                (false, "composition")
            } else if left.ends_with('o') && !left[..left.len() - 1].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                (false, "aggregation")
            } else if left.ends_with('<') {
                (false, "arrow")
            } else {
                (false, "")
            };
            let op_start = i
                - match left_marker {
                    "lollipop" | "triangle" => 2,
                    "composition" | "aggregation" | "arrow" => 1,
                    _ => 0,
                };
            // Right marker immediately after the line.
            let right = &line[j..];
            let (to_lollipop, right_marker, right_len) = if right.starts_with("()") {
                (true, "lollipop", 2)
            } else if right.starts_with("|>") {
                (false, "triangle", 2)
            } else if right.starts_with('*') {
                (false, "composition", 1)
            } else if right.starts_with('o')
                && right[1..]
                    .chars()
                    .next()
                    .map(|c| c.is_whitespace() || c == '"' || c == ':')
                    .unwrap_or(true)
            {
                (false, "aggregation", 1)
            } else if right.starts_with('>') {
                (false, "arrow", 1)
            } else {
                (false, "", 0)
            };
            let kind = if left_marker == "triangle" || right_marker == "triangle" {
                if dashed {
                    ClassRelKind::Realization
                } else {
                    ClassRelKind::Inheritance
                }
            } else if left_marker == "composition" || right_marker == "composition" {
                ClassRelKind::Composition
            } else if left_marker == "aggregation" || right_marker == "aggregation" {
                ClassRelKind::Aggregation
            } else if left_marker == "arrow" || right_marker == "arrow" {
                if dashed {
                    ClassRelKind::Dependency
                } else {
                    ClassRelKind::Association
                }
            } else if dashed {
                ClassRelKind::Dependency
            } else {
                ClassRelKind::Link
            };
            return Some(ClassOp {
                pos: op_start,
                len: (j + right_len) - op_start,
                kind,
                from_lollipop,
                to_lollipop,
            });
        }
        i += 1;
    }
    None
}

/// Parse a relation endpoint: `Name`, `Name "card"`, `"card" Name`.
/// Returns `(name, cardinality)`.
fn parse_class_endpoint(s: &str) -> Option<(String, Option<String>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Split into quoted and unquoted tokens.
    let mut name: Option<String> = None;
    let mut card: Option<String> = None;
    let mut rest = s;
    while !rest.trim().is_empty() {
        let rest_t = rest.trim_start();
        if let Some(after) = rest_t.strip_prefix('"') {
            let end = after.find('"')?;
            if card.is_some() {
                return None;
            }
            card = Some(after[..end].to_string());
            rest = &after[end + 1..];
        } else {
            // A generic may contain spaces: `Map~K, V~` is one token
            // up to the closing `~`.
            let tok_end = if rest_t.contains('~') {
                let first = rest_t.find('~').unwrap();
                match rest_t[first + 1..].find('~') {
                    Some(rel) => first + 1 + rel + 1,
                    None => rest_t.len(),
                }
            } else {
                rest_t.find(char::is_whitespace).unwrap_or(rest_t.len())
            };
            let tok = &rest_t[..tok_end];
            if name.is_some() || !is_valid_class_token(tok) {
                return None;
            }
            name = Some(tok.to_string());
            rest = &rest_t[tok_end..];
        }
    }
    Some((name?, card))
}

fn parse_class(src: &str) -> Result<ClassDiagram, String> {
    let mut style_defs: HashMap<String, NodeStyle> = HashMap::new();
    let mut style_assignments: Vec<(String, String)> = Vec::new();
    let mut direct_styles: Vec<(String, NodeStyle)> = Vec::new();
    let first = first_meaningful_line(src).unwrap_or_default();
    if !starts_with_word(&first, "classDiagram") {
        return Err("mermaid class diagram must start with 'classDiagram'".to_string());
    }
    let statements = split_brace_statements(src, &|l| starts_with_word(l, "classDiagram"));
    let mut b = ClassBuilder::new();
    let mut in_class: Option<String> = None;
    // A `class X` / `namespace N` statement awaiting its `{`.
    let mut pending_open: Option<PendingOpen> = None;
    let mut namespaces: Vec<String> = Vec::new();
    let mut namespace_parents: Vec<Option<String>> = Vec::new();
    let mut namespace_labels: Vec<String> = Vec::new();
    let mut ns_stack: Vec<String> = Vec::new();
    let mut notes: Vec<ClassNote> = Vec::new();
    let mut direction = FlowDir::TD;

    enum PendingOpen {
        Class(String),
        Namespace(String),
    }

    let err = |line: &str| -> String {
        format!(
            "unsupported classDiagram syntax, falling back to source: '{}'",
            line
        )
    };

    for stmt in &statements {
        let line = stmt.as_str();
        if line == "{" {
            match pending_open.take() {
                Some(PendingOpen::Class(name)) => in_class = Some(name),
                Some(PendingOpen::Namespace(name)) => ns_stack.push(name),
                None => return Err(err(line)),
            }
            continue;
        }
        // Any other statement cancels a pending opener (the class /
        // namespace was declared without a body).
        if let Some(PendingOpen::Namespace(name)) = pending_open.take() {
            // `namespace Name` without a `{ ... }` body is invalid.
            if line != "}" {
                return Err(err(&format!("namespace {}", name)));
            }
        }
        if line == "}" {
            if in_class.is_some() {
                in_class = None;
            } else if ns_stack.pop().is_none() {
                return Err(err(line));
            }
            continue;
        }
        // Inside a `class X { ... }` body.
        if let Some(class_name) = in_class.clone() {
            if line.starts_with("<<") && line.ends_with(">>") && line.len() > 4 {
                b.add_annotation(&class_name, &line[2..line.len() - 2]);
                continue;
            }
            if starts_with_word(line, "note ") || line == "note" {
                // Notes inside a class body attach to that class.
                let text = clean_label(line["note".len()..].trim());
                if text.is_empty() {
                    return Err(err(line));
                }
                notes.push(ClassNote {
                    class: Some(class_name),
                    text,
                });
                continue;
            }
            let (vis, text) = match line.chars().next().unwrap() {
                '+' | '-' | '#' | '~' => (line.chars().next().unwrap(), &line[1..]),
                _ => (' ', line),
            };
            if text.trim().is_empty() {
                return Err(err(line));
            }
            b.add_member(&class_name, vis, text);
            continue;
        }
        if starts_with_word(line, "namespace ") {
            // `namespace Name`, `namespace Name["Label"]`
            let rest = line["namespace".len()..].trim();
            let (name, label) = if let Some(open) = rest.find('[') {
                if !rest.ends_with(']') {
                    return Err(err(line));
                }
                (
                    rest[..open].trim().to_string(),
                    clean_flow_label(&rest[open + 1..rest.len() - 1]),
                )
            } else {
                if !is_valid_id_token(rest) {
                    return Err(err(line));
                }
                (rest.to_string(), rest.to_string())
            };
            if !is_valid_id_token(&name) {
                return Err(err(line));
            }
            if !namespaces.iter().any(|n| n == &name) {
                namespaces.push(name.clone());
                namespace_parents.push(ns_stack.last().cloned());
                namespace_labels.push(label);
            }
            pending_open = Some(PendingOpen::Namespace(name));
            continue;
        }
        if starts_with_word(line, "click ") || starts_with_word(line, "link ") {
            let rest = line.splitn(2, char::is_whitespace).nth(1).unwrap_or("");
            let mut parts = rest.splitn(2, char::is_whitespace);
            let target = parts.next().unwrap_or("").trim();
            let tail = parts.next().unwrap_or("");
            let url = tail
                .split('"')
                .nth(1)
                .filter(|u| u.contains("://") || u.starts_with('/') || u.starts_with('#'));
            if is_valid_class_token(target) {
                if let Some(url) = url {
                    let i = b.ensure_in(target, ns_stack.last().map(|n| n.as_str()));
                    b.classes[i].link = Some(url.to_string());
                }
            }
            continue;
        }
        if starts_with_word(line, "class ") {
            // `class Name`, `class Name["Label"]`, `class Name:::style`,
            // `class Name <<annotation>>`
            let mut rest = line["class".len()..].trim().to_string();
            let mut annotation: Option<String> = None;
            if let Some(i) = rest.find("<<") {
                if !rest.ends_with(">>") {
                    return Err(err(line));
                }
                annotation = Some(rest[i + 2..rest.len() - 2].trim().to_string());
                rest = rest[..i].trim().to_string();
            }
            if let Some(i) = rest.find(":::") {
                rest = rest[..i].trim().to_string();
            }
            let (name, label) = if let Some(open) = rest.find('[') {
                if !rest.ends_with(']') {
                    return Err(err(line));
                }
                (
                    rest[..open].trim().to_string(),
                    Some(clean_flow_label(&rest[open + 1..rest.len() - 1])),
                )
            } else {
                (rest.clone(), None)
            };
            if !is_valid_class_token(&name) {
                return Err(err(line));
            }
            let i = b.ensure_in(&name, ns_stack.last().map(|n| n.as_str()));
            if let Some(l) = label {
                b.classes[i].label = Some(l);
            }
            let class_name = b.classes[i].name.clone();
            if let Some(a) = annotation {
                b.add_annotation(&class_name, &a);
            }
            pending_open = Some(PendingOpen::Class(class_name));
            continue;
        }
        if line.starts_with("<<") {
            // `<<interface>> Shape`
            if let Some(end) = line.find(">>") {
                let annotation = line[2..end].trim().to_string();
                let name = line[end + 2..].trim();
                if !annotation.is_empty() && is_valid_class_token(name) {
                    let i = b.ensure_in(name, ns_stack.last().map(|n| n.as_str()));
                    let class_name = b.classes[i].name.clone();
                    b.add_annotation(&class_name, &annotation);
                    continue;
                }
            }
            return Err(err(line));
        }
        if starts_with_word(line, "note ") || line == "note" {
            // `note "text"`, `note for ClassName "text"`,
            // `note for ClassName text`
            let rest = line["note".len()..].trim();
            if let Some(after_for) = rest.strip_prefix("for ") {
                let after_for = after_for.trim_start();
                let name_end = after_for
                    .find(char::is_whitespace)
                    .unwrap_or(after_for.len());
                let name = &after_for[..name_end];
                let text = clean_label(after_for[name_end..].trim());
                if !is_valid_class_token(name) || text.is_empty() {
                    return Err(err(line));
                }
                let i = b.ensure_in(name, ns_stack.last().map(|n| n.as_str()));
                let class_name = b.classes[i].name.clone();
                notes.push(ClassNote {
                    class: Some(class_name),
                    text,
                });
            } else {
                let text = clean_label(rest);
                if text.is_empty() {
                    return Err(err(line));
                }
                notes.push(ClassNote { class: None, text });
            }
            continue;
        }
        if starts_with_word(line, "direction") {
            let tok = line.split_whitespace().nth(1).unwrap_or("");
            match parse_flow_dir(tok) {
                Some(d) => direction = d,
                None => return Err(err(line)),
            }
            continue;
        }
        if line.starts_with("accTitle") || line.starts_with("accDescr") {
            continue;
        }
        let first_word = line.split_whitespace().next().unwrap_or("");
        if matches!(first_word, "classDef" | "cssClass" | "style") {
            collect_style_directive(
                line,
                &mut style_defs,
                &mut style_assignments,
                &mut direct_styles,
            );
            continue;
        }
        if let Some(op) = find_class_operator(line) {
            let left = &line[..op.pos];
            let right_raw = line[op.pos + op.len..].trim();
            let (right, label): (&str, Option<String>) = match right_raw.split_once(':') {
                Some((r, l)) => {
                    let l = l.trim();
                    (
                        r.trim(),
                        if l.is_empty() {
                            None
                        } else {
                            Some(decode_entities(l))
                        },
                    )
                }
                None => (right_raw, None),
            };
            let (from_tok, from_card) =
                parse_class_endpoint(left).ok_or_else(|| err(line))?;
            let (to_tok, to_card) =
                parse_class_endpoint(right).ok_or_else(|| err(line))?;
            let from_i = b.ensure_in(&from_tok, ns_stack.last().map(|n| n.as_str()));
            let to_i = b.ensure_in(&to_tok, ns_stack.last().map(|n| n.as_str()));
            let from = b.classes[from_i].name.clone();
            let to = b.classes[to_i].name.clone();
            b.relations.push(ClassRelation {
                from,
                to,
                kind: op.kind,
                label,
                from_card,
                to_card,
                from_lollipop: op.from_lollipop,
                to_lollipop: op.to_lollipop,
            });
            continue;
        }
        // `ClassName : member` — adds a member to an existing class.
        if let Some((left, right)) = line.split_once(':') {
            let left = left.trim();
            let right = right.trim();
            if is_valid_class_token(left) && !right.is_empty() {
                if right.starts_with("<<") && right.ends_with(">>") {
                    b.add_annotation(left, &right[2..right.len() - 2]);
                    continue;
                }
                let (vis, text) = match right.chars().next().unwrap() {
                    '+' | '-' | '#' | '~' => (right.chars().next().unwrap(), &right[1..]),
                    _ => (' ', right),
                };
                b.add_member(left, vis, text);
                continue;
            }
        }
        return Err(err(line));
    }
    if in_class.is_some() || !ns_stack.is_empty() {
        return Err("classDiagram has an unclosed class or namespace block".to_string());
    }
    if b.classes.is_empty() && b.relations.is_empty() {
        return Err("classDiagram contains no classes or relations".to_string());
    }
    apply_style_directives(
        b.classes.iter_mut().map(|c| (c.name.as_str(), &mut c.style)),
        &style_defs,
        &style_assignments,
        &direct_styles,
    );
    Ok(ClassDiagram {
        title: None,
        theme: None,
        theme_vars: Vec::new(),
        classes: b.classes,
        relations: b.relations,
        namespaces,
        namespace_parents,
        namespace_labels,
        notes,
        direction,
    })
}


// ---------------------------------------------------------------------------
// Mermaid state diagram
// ---------------------------------------------------------------------------

struct StateBuilder {
    states: Vec<StateNode>,
    index: HashMap<String, usize>,
    transitions: Vec<StateTransition>,
}

impl StateBuilder {
    fn new() -> Self {
        Self {
            states: Vec::new(),
            index: HashMap::new(),
            transitions: Vec::new(),
        }
    }

    fn ensure(&mut self, id: &str, label: Option<&str>) -> usize {
        let id = id.trim();
        match self.index.get(id) {
            Some(&i) => {
                if let Some(l) = label {
                    if !l.is_empty() {
                        self.states[i].label = l.to_string();
                    }
                }
                i
            }
            None => {
                let (is_start, is_end) = if id == "__start__" || id.starts_with("__start__@") {
                    (true, false)
                } else if id == "__end__" || id.starts_with("__end__@") {
                    (false, true)
                } else {
                    (false, false)
                };
                let i = self.states.len();
                self.states.push(StateNode {
                    id: id.to_string(),
                    label: label.unwrap_or(id).to_string(),
                    is_start,
                    is_end,
                    kind: StateKind::Normal,
                    style: NodeStyle::default(),
                });
                self.index.insert(id.to_string(), i);
                i
            }
        }
    }

    fn set_kind(&mut self, id: &str, kind: StateKind) {
        let i = self.ensure(id, None);
        self.states[i].kind = kind;
    }

    /// Append a description line to a state's label.
    fn add_description(&mut self, id: &str, description: &str) {
        let i = self.ensure(id, None);
        if self.states[i].label == self.states[i].id {
            self.states[i].label = description.to_string();
        } else if !self.states[i].label.contains(description) {
            self.states[i].label = format!("{}\n{}", self.states[i].label, description);
        }
    }
}

/// Parse `state "Long name" as Alias` / `state Alias` after the
/// keyword, plus an optional `<<fork>>` / `<<join>>` / `<<choice>>`
/// stereotype. Returns `(id, label, kind)`.
fn parse_state_decl(rest: &str) -> Option<(String, String, StateKind)> {
    let rest = rest.trim();
    let (rest, kind) = match rest.find("<<") {
        Some(i) => {
            let stereo = rest[i..].trim();
            if !stereo.ends_with(">>") {
                return None;
            }
            let kind = match stereo[2..stereo.len() - 2].trim().to_ascii_lowercase().as_str() {
                "fork" => StateKind::Fork,
                "join" => StateKind::Join,
                "choice" => StateKind::Choice,
                _ => return None,
            };
            (rest[..i].trim(), kind)
        }
        None => (rest, StateKind::Normal),
    };
    // `"Label" as Alias`
    if rest.starts_with('"') {
        let end = rest[1..].find('"')?;
        let label = rest[1..1 + end].to_string();
        let after = rest[1 + end + 1..].trim();
        if after.is_empty() {
            if is_valid_id_token(&label) {
                return Some((label.clone(), label, kind));
            }
            return None;
        }
        let alias = after.strip_prefix("as ")?.trim();
        if !is_valid_id_token(alias) {
            return None;
        }
        return Some((alias.to_string(), label, kind));
    }
    if !is_valid_id_token(rest) {
        return None;
    }
    Some((rest.to_string(), rest.to_string(), kind))
}

/// Record `id` as a member of the innermost enclosing composite
/// (unless it *is* that composite).
fn note_state_member(
    composites: &mut [StateComposite],
    stack: &[String],
    id: &str,
) {
    if let Some(parent) = stack.last() {
        if parent != id {
            if let Some(c) = composites.iter_mut().find(|c| &c.id == parent) {
                if !c.members.iter().any(|m| m == id) {
                    c.members.push(id.to_string());
                }
            }
        }
    }
}

fn parse_state(src: &str) -> Result<StateDiagram, String> {
    let mut style_defs: HashMap<String, NodeStyle> = HashMap::new();
    let mut style_assignments: Vec<(String, String)> = Vec::new();
    let mut direct_styles: Vec<(String, NodeStyle)> = Vec::new();
    let first = first_meaningful_line(src).unwrap_or_default();
    if !is_state_header(&first) {
        return Err("mermaid state diagram must start with 'stateDiagram'".to_string());
    }
    // Multi-line notes need raw lines; everything else goes through
    // the statement splitter. Handle notes by pre-joining them into
    // a single statement with \n inside the text.
    let mut joined: Vec<String> = Vec::new();
    let mut note_block: Option<String> = None;
    for raw in src.lines() {
        let line = strip_comment(raw).trim();
        if let Some(buf) = &mut note_block {
            if line == "end note" {
                joined.push(note_block.take().unwrap());
            } else if !line.is_empty() {
                buf.push('\u{1}');
                buf.push_str(line);
            }
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if (lower.starts_with("note left of ") || lower.starts_with("note right of "))
            && !line.contains(':')
        {
            note_block = Some(line.to_string());
            continue;
        }
        joined.push(raw.to_string());
    }
    if let Some(buf) = note_block.take() {
        // Unterminated note block: still a note if it has text.
        joined.push(buf);
    }
    let joined_src = joined.join("\n");
    let statements = split_brace_statements(&joined_src, &|l| is_state_header(l));

    let mut b = StateBuilder::new();
    let mut composite_stack: Vec<String> = Vec::new();
    let mut composites: Vec<StateComposite> = Vec::new();
    let mut direction = FlowDir::TD;
    let mut notes: Vec<StateNote> = Vec::new();
    // A `state X` statement awaiting its `{`.
    let mut pending_composite: Option<(String, String)> = None;

    let err = |line: &str| -> String {
        format!(
            "unsupported stateDiagram syntax, falling back to source: '{}'",
            line
        )
    };

    for stmt in &statements {
        let line = stmt.as_str();
        if line == "{" {
            match pending_composite.take() {
                Some((id, label)) => {
                    if !composites.iter().any(|c| c.id == id) {
                        composites.push(StateComposite {
                            id: id.clone(),
                            label,
                            direction: FlowDir::TD,
                            members: Vec::new(),
                            regions: 1,
                        });
                    }
                    composite_stack.push(id);
                }
                None => return Err(err(line)),
            }
            continue;
        }
        pending_composite = None;
        if line == "}" {
            if composite_stack.pop().is_none() {
                return Err(err(line));
            }
            continue;
        }
        if line == "--" {
            // Concurrent regions inside a composite: members after
            // the separator stay in the composite, and the layout
            // draws a dashed separator line between regions.
            match composite_stack.last() {
                Some(parent) => {
                    if let Some(c) = composites.iter_mut().find(|c| &c.id == parent) {
                        c.regions += 1;
                    }
                    continue;
                }
                None => return Err(err(line)),
            }
        }
        if starts_with_word(line, "direction") {
            let tok = line.split_whitespace().nth(1).unwrap_or("");
            let d = parse_flow_dir(tok).ok_or_else(|| err(line))?;
            match composite_stack.last() {
                Some(parent) => {
                    if let Some(c) = composites.iter_mut().find(|c| &c.id == parent) {
                        c.direction = d;
                    }
                }
                None => direction = d,
            }
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("note left of ") || lower.starts_with("note right of ") {
            let side = if lower.starts_with("note left of ") {
                NoteSide::Left
            } else {
                NoteSide::Right
            };
            let kw_len = if side == NoteSide::Left {
                "note left of ".len()
            } else {
                "note right of ".len()
            };
            let rest = &line[kw_len..];
            // `X: text`, `X\ntext lines` (pre-joined block), or `X`.
            let (state, text) = if let Some((s, t)) = rest.split_once(':') {
                (s.trim().to_string(), t.trim().to_string())
            } else if let Some((s, t)) = rest.split_once('\u{1}') {
                (
                    s.trim().to_string(),
                    t.trim().replace('\u{1}', "\n"),
                )
            } else {
                (rest.trim().to_string(), String::new())
            };
            if !is_valid_id_token(&state) || text.is_empty() {
                return Err(err(line));
            }
            b.ensure(&state, None);
            note_state_member(&mut composites, &composite_stack, &state);
            notes.push(StateNote { state, side, text });
            continue;
        }
        if line.starts_with("accTitle") || line.starts_with("accDescr") {
            continue;
        }
        let first_word = line.split_whitespace().next().unwrap_or("");
        if matches!(first_word, "classDef" | "class" | "style") {
            collect_style_directive(
                line,
                &mut style_defs,
                &mut style_assignments,
                &mut direct_styles,
            );
            continue;
        }
        if starts_with_word(line, "state ") {
            let rest = line["state".len()..].trim();
            // `state X : description`
            let (decl, description) = match rest.split_once(':') {
                Some((d, desc)) if !d.contains('"') => {
                    (d.trim(), Some(desc.trim().to_string()))
                }
                _ => (rest, None),
            };
            let (id, label, kind) = parse_state_decl(decl).ok_or_else(|| err(line))?;
            b.ensure(&id, Some(&label));
            if kind != StateKind::Normal {
                b.set_kind(&id, kind);
            }
            if let Some(desc) = description {
                if !desc.is_empty() {
                    b.add_description(&id, &desc);
                }
            }
            note_state_member(&mut composites, &composite_stack, &id);
            pending_composite = Some((id, label));
            continue;
        }
        // Transition: `A --> B : label` (label optional).
        if let Some(pos) = line.find("-->") {
            let from_raw = line[..pos].trim();
            let right_raw = line[pos + 3..].trim();
            let (right, label): (&str, Option<String>) = match right_raw.split_once(':') {
                Some((r, l)) => {
                    let l = l.trim();
                    (
                        r.trim(),
                        if l.is_empty() {
                            None
                        } else {
                            Some(decode_entities(l))
                        },
                    )
                }
                None => (right_raw, None),
            };
            let valid_endpoint =
                |s: &str| s == "[*]" || is_valid_id_token(s);
            if !valid_endpoint(from_raw) || !valid_endpoint(right) {
                return Err(err(line));
            }
            let scope = composite_stack
                .last()
                .map(|p| format!("@{}", p))
                .unwrap_or_default();
            let from = if from_raw == "[*]" {
                format!("__start__{}", scope)
            } else {
                from_raw.to_string()
            };
            let to = if right == "[*]" {
                format!("__end__{}", scope)
            } else {
                right.to_string()
            };
            b.ensure(&from, None);
            b.ensure(&to, None);
            note_state_member(&mut composites, &composite_stack, &from);
            note_state_member(&mut composites, &composite_stack, &to);
            b.transitions.push(StateTransition { from, to, label });
            continue;
        }
        // Description: `s1 : This is a state description`.
        if let Some((left, right)) = line.split_once(':') {
            let left = left.trim();
            let right = right.trim();
            if is_valid_id_token(left) && !right.is_empty() {
                b.add_description(left, right);
                note_state_member(&mut composites, &composite_stack, left);
                continue;
            }
        }
        // A lone state id declares the state.
        if is_valid_id_token(line) {
            b.ensure(line, None);
            note_state_member(&mut composites, &composite_stack, line);
            continue;
        }
        return Err(err(line));
    }
    if !composite_stack.is_empty() {
        return Err("stateDiagram has an unclosed composite state".to_string());
    }
    if b.states.is_empty() && b.transitions.is_empty() {
        return Err("stateDiagram contains no states or transitions".to_string());
    }
    apply_style_directives(
        b.states.iter_mut().map(|st| (st.id.as_str(), &mut st.style)),
        &style_defs,
        &style_assignments,
        &direct_styles,
    );
    Ok(StateDiagram {
        title: None,
        theme: None,
        theme_vars: Vec::new(),
        states: b.states,
        transitions: b.transitions,
        direction,
        notes,
        composites,
    })
}


// ---------------------------------------------------------------------------
// Mermaid erDiagram (Scene pipeline: GUI / HTML SVG / PDF share it)
// ---------------------------------------------------------------------------

struct ErAttribute {
    ty: String,
    name: String,
    keys: String,
    comment: Option<String>,
}

struct ErEntity {
    id: String,
    label: String,
    attributes: Vec<ErAttribute>,
}

struct ErRelation {
    from: String,
    to: String,
    /// Cardinality text at each end (`1`, `0..1`, `0..*`, `1..*`).
    from_card: &'static str,
    to_card: &'static str,
    identifying: bool,
    label: String,
}

/// Cardinality token at the left of a relation operator.
fn er_left_card(s: &str) -> Option<&'static str> {
    Some(match s {
        "|o" => "0..1",
        "||" => "1",
        "}o" => "0..*",
        "}|" => "1..*",
        _ => return None,
    })
}

/// Cardinality token at the right of a relation operator.
fn er_right_card(s: &str) -> Option<&'static str> {
    Some(match s {
        "o|" => "0..1",
        "||" => "1",
        "o{" => "0..*",
        "|{" => "1..*",
        _ => return None,
    })
}

/// Parse `CUSTOMER`, `CUSTOMER["Customer"]`, `p[Person]`.
fn parse_er_entity_token(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if let Some(open) = s.find('[') {
        if !s.ends_with(']') {
            return None;
        }
        let id = s[..open].trim();
        if !is_valid_id_token(id) {
            return None;
        }
        let label = clean_flow_label(&s[open + 1..s.len() - 1]);
        if label.is_empty() {
            return None;
        }
        return Some((id.to_string(), label));
    }
    if is_valid_id_token(s) {
        Some((s.to_string(), s.to_string()))
    } else {
        None
    }
}

/// Parse one attribute line: `string name PK "comment"`,
/// `int id PK, FK`, `string(100) title`.
fn parse_er_attribute(line: &str) -> Option<ErAttribute> {
    let mut rest = line.trim();
    let mut comment = None;
    if let Some(q) = rest.find('"') {
        let after = &rest[q + 1..];
        let end = after.find('"')?;
        if !after[end + 1..].trim().is_empty() {
            return None;
        }
        comment = Some(after[..end].to_string());
        rest = rest[..q].trim();
    }
    // Tokens, keeping `PK, FK` together as key tokens.
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let ty = tokens[0];
    let name = tokens[1];
    if !ty
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')' | '[' | ']' | '.'))
        || !is_valid_id_token(name)
    {
        return None;
    }
    let mut keys: Vec<String> = Vec::new();
    for tok in &tokens[2..] {
        for key in tok.split(',') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            match key.to_ascii_uppercase().as_str() {
                "PK" | "FK" | "UK" => keys.push(key.to_ascii_uppercase()),
                _ => return None,
            }
        }
    }
    Some(ErAttribute {
        ty: ty.to_string(),
        name: name.to_string(),
        keys: keys.join(", "),
        comment,
    })
}


/// Orthogonal route between two entity boxes that does not cross
/// any other box: Dijkstra over the grid formed by box edges
/// offset into the gutters, with a bend penalty. Endpoints are
/// side midpoints of the two boxes. Falls back to a straight
/// centre line if no route is found (should not happen: the
/// gutter grid always connects).
fn er_route(
    boxes: &[(f32, f32, f32, f32)],
    fi: usize,
    ti: usize,
) -> Vec<(f32, f32)> {
    let mut xs: Vec<f32> = Vec::new();
    let mut ys: Vec<f32> = Vec::new();
    for &(x, y, w, h) in boxes {
        xs.extend([x - 18.0, x + w / 2.0, x + w + 18.0]);
        ys.extend([y - 18.0, y + h / 2.0, y + h + 18.0]);
    }
    let dedup = |v: &mut Vec<f32>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    };
    dedup(&mut xs);
    dedup(&mut ys);
    let side_points = |i: usize| -> Vec<(f32, f32)> {
        let (x, y, w, h) = boxes[i];
        vec![
            (x, y + h / 2.0),
            (x + w, y + h / 2.0),
            (x + w / 2.0, y),
            (x + w / 2.0, y + h),
        ]
    };
    // Node list: grid intersections, then start sides, then end sides.
    let mut nodes: Vec<(f32, f32)> = Vec::new();
    for &y in &ys {
        for &x in &xs {
            nodes.push((x, y));
        }
    }
    let grid_n = nodes.len();
    let starts: Vec<usize> = (0..4).map(|k| grid_n + k).collect();
    nodes.extend(side_points(fi));
    let goals: Vec<usize> = (0..4).map(|k| grid_n + 4 + k).collect();
    nodes.extend(side_points(ti));
    let seg_blocked = |a: (f32, f32), b: (f32, f32)| -> bool {
        for (i, &(x, y, w, h)) in boxes.iter().enumerate() {
            // Endpoint boxes: only their strict interior blocks
            // (boundary contact is the connection itself).
            let pad = if i == fi || i == ti { -0.5 } else { 3.0 };
            let (x0, y0, x1, y1) = (x - pad, y - pad, x + w + pad, y + h + pad);
            if (a.1 - b.1).abs() < 0.01 {
                // Horizontal.
                let (lo, hi) = (a.0.min(b.0), a.0.max(b.0));
                if a.1 > y0 && a.1 < y1 && hi > x0 && lo < x1 {
                    return true;
                }
            } else if (a.0 - b.0).abs() < 0.01 {
                let (lo, hi) = (a.1.min(b.1), a.1.max(b.1));
                if a.0 > x0 && a.0 < x1 && hi > y0 && lo < y1 {
                    return true;
                }
            } else {
                return true; // routes are orthogonal only
            }
        }
        false
    };
    // Adjacency: grid neighbours + endpoint spokes to same-row/col
    // grid nodes.
    let nx = xs.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let link = |adj: &mut Vec<Vec<usize>>, a: usize, b: usize| {
        if a != b && !seg_blocked(nodes[a], nodes[b]) {
            adj[a].push(b);
            adj[b].push(a);
        }
    };
    for row in 0..ys.len() {
        for col in 0..nx {
            let id = row * nx + col;
            if col + 1 < nx {
                link(&mut adj, id, id + 1);
            }
            if row + 1 < ys.len() {
                link(&mut adj, id, id + nx);
            }
        }
    }
    for &ep in starts.iter().chain(goals.iter()) {
        let (ex, ey) = nodes[ep];
        for g in 0..grid_n {
            let (gx, gy) = nodes[g];
            if (gx - ex).abs() < 0.01 || (gy - ey).abs() < 0.01 {
                link(&mut adj, ep, g);
            }
        }
    }
    // Direct side-to-side when aligned and clear (adjacent boxes).
    for &a in &starts {
        for &b in &goals {
            link(&mut adj, a, b);
        }
    }
    // Dijkstra with direction state for the bend penalty.
    use std::collections::BinaryHeap;
    #[derive(PartialEq)]
    struct Q(f32, usize, u8);
    impl Eq for Q {}
    impl PartialOrd for Q {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            other.0.partial_cmp(&self.0)
        }
    }
    impl Ord for Q {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.partial_cmp(other).unwrap_or(std::cmp::Ordering::Equal)
        }
    }
    let dir_of = |a: (f32, f32), b: (f32, f32)| -> u8 {
        if (a.1 - b.1).abs() < 0.01 {
            if b.0 > a.0 { 0 } else { 1 }
        } else if b.1 > a.1 {
            2
        } else {
            3
        }
    };
    let mut dist: HashMap<(usize, u8), f32> = HashMap::new();
    let mut prev: HashMap<(usize, u8), (usize, u8)> = HashMap::new();
    let mut heap = BinaryHeap::new();
    for &st in &starts {
        dist.insert((st, 4), 0.0);
        heap.push(Q(0.0, st, 4));
    }
    let mut goal_state: Option<(usize, u8)> = None;
    while let Some(Q(cost, node, dir)) = heap.pop() {
        if dist.get(&(node, dir)).is_some_and(|&d| cost > d + 0.01) {
            continue;
        }
        if goals.contains(&node) {
            goal_state = Some((node, dir));
            break;
        }
        for &next in &adj[node] {
            let nd = dir_of(nodes[node], nodes[next]);
            let step = (nodes[node].0 - nodes[next].0).abs()
                + (nodes[node].1 - nodes[next].1).abs();
            let bend = if dir != 4 && dir != nd { 24.0 } else { 0.0 };
            let nc = cost + step + bend;
            if nc < *dist.get(&(next, nd)).unwrap_or(&f32::MAX) {
                dist.insert((next, nd), nc);
                prev.insert((next, nd), (node, dir));
                heap.push(Q(nc, next, nd));
            }
        }
    }
    let Some(mut state) = goal_state else {
        let (fx, fy, fw, fh) = boxes[fi];
        let (tx, ty, tw, th) = boxes[ti];
        return vec![(fx + fw / 2.0, fy + fh / 2.0), (tx + tw / 2.0, ty + th / 2.0)];
    };
    let mut points = vec![nodes[state.0]];
    while let Some(&p) = prev.get(&state) {
        points.push(nodes[p.0]);
        state = p;
    }
    points.reverse();
    // Simplify collinear runs.
    let mut out: Vec<(f32, f32)> = Vec::new();
    for pt in points {
        if out.last().is_some_and(|&l| (l.0 - pt.0).abs() < 0.01 && (l.1 - pt.1).abs() < 0.01) {
            continue;
        }
        out.push(pt);
        while out.len() >= 3 {
            let (a, b, c) = (out[out.len() - 3], out[out.len() - 2], out[out.len() - 1]);
            let collinear = ((a.0 - b.0).abs() < 0.01 && (b.0 - c.0).abs() < 0.01)
                || ((a.1 - b.1).abs() < 0.01 && (b.1 - c.1).abs() < 0.01);
            if collinear {
                out.remove(out.len() - 2);
            } else {
                break;
            }
        }
    }
    out
}

fn parse_er(src: &str) -> Result<SceneDiagram, String> {
    let (title, lines, _) = scene_input(src, DiagramKind::Er);
    // scene_input only skips a header it recognises as a scene kind;
    // erDiagram is not one, so drop the header line here. It also
    // consumes frontmatter/title/accTitle for us.
    let mut stmts: Vec<String> = Vec::new();
    for l in &lines {
        let t = l.text.trim();
        if starts_with_word(t, "erDiagram") {
            for stmt in split_semicolons(t).into_iter().skip(1) {
                push_brace_statements(&stmt, &mut stmts);
            }
            continue;
        }
        for stmt in split_semicolons(t) {
            push_brace_statements(&stmt, &mut stmts);
        }
    }
    if stmts.is_empty() && title.is_none() {
        // Header may have been consumed as title-less empty input.
        let first = first_meaningful_line(src).unwrap_or_default();
        if !starts_with_word(&first, "erDiagram") && !src.contains("erDiagram") {
            return Err("mermaid erDiagram must start with 'erDiagram'".to_string());
        }
    }

    let mut entities: Vec<ErEntity> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut relations: Vec<ErRelation> = Vec::new();
    let mut in_entity: Option<String> = None;
    let mut pending_entity: Option<String> = None;
    let mut direction: Option<FlowDir> = None;

    let ensure = |entities: &mut Vec<ErEntity>,
                      index: &mut HashMap<String, usize>,
                      id: &str,
                      label: &str|
     -> usize {
        match index.get(id) {
            Some(&i) => {
                if entities[i].label == entities[i].id && label != id {
                    entities[i].label = label.to_string();
                }
                i
            }
            None => {
                let i = entities.len();
                entities.push(ErEntity {
                    id: id.to_string(),
                    label: label.to_string(),
                    attributes: Vec::new(),
                });
                index.insert(id.to_string(), i);
                i
            }
        }
    };

    let err = |line: &str| -> String {
        format!(
            "unsupported erDiagram syntax, falling back to source: '{}'",
            line
        )
    };

    for stmt in &stmts {
        let line = stmt.as_str();
        if line == "{" {
            match pending_entity.take() {
                Some(id) => in_entity = Some(id),
                None => return Err(err(line)),
            }
            continue;
        }
        pending_entity = None;
        if line == "}" {
            if in_entity.take().is_none() {
                return Err(err(line));
            }
            continue;
        }
        if let Some(entity_id) = in_entity.clone() {
            let attr = parse_er_attribute(line).ok_or_else(|| err(line))?;
            let i = index[&entity_id];
            entities[i].attributes.push(attr);
            continue;
        }
        if starts_with_word(line, "direction") {
            let tok = line.split_whitespace().nth(1).unwrap_or("");
            match parse_flow_dir(tok) {
                Some(d) => direction = Some(d),
                None => return Err(err(line)),
            }
            continue;
        }
        // Relationship: `A ||--o{ B : label` / `A }|..|{ B : "label"`.
        // The operator is card + (`--`|`..`) + card, attached.
        let mut parsed_relation = false;
        for op in ["--", ".."] {
            if let Some(pos) = line.find(op) {
                if pos < 2
                    || pos + 4 > line.len()
                    || !line.is_char_boundary(pos - 2)
                    || !line.is_char_boundary(pos + 4)
                {
                    continue;
                }
                let left_card_tok = &line[pos - 2..pos];
                let right_card_tok = &line[pos + 2..pos + 4];
                if let (Some(from_card), Some(to_card)) = (
                    er_left_card(left_card_tok),
                    er_right_card(right_card_tok),
                ) {
                    let left = line[..pos - 2].trim();
                    let right = line[pos + 4..].trim();
                    let (right, label) = match right.split_once(':') {
                        Some((r, l)) => (r.trim(), clean_label(l)),
                        None => (right, String::new()),
                    };
                    let (from_id, from_label) =
                        parse_er_entity_token(left).ok_or_else(|| err(line))?;
                    let (to_id, to_label) =
                        parse_er_entity_token(right).ok_or_else(|| err(line))?;
                    ensure(&mut entities, &mut index, &from_id, &from_label);
                    ensure(&mut entities, &mut index, &to_id, &to_label);
                    relations.push(ErRelation {
                        from: from_id,
                        to: to_id,
                        from_card,
                        to_card,
                        identifying: op == "--",
                        label: decode_entities(&label),
                    });
                    parsed_relation = true;
                    break;
                }
            }
        }
        if parsed_relation {
            continue;
        }
        // Entity declaration, optionally opening an attribute block.
        match parse_er_entity_token(line) {
            Some((id, label)) => {
                ensure(&mut entities, &mut index, &id, &label);
                pending_entity = Some(id);
            }
            None => return Err(err(line)),
        }
    }
    if in_entity.is_some() {
        return Err("erDiagram has an unclosed entity attribute block".to_string());
    }
    if entities.is_empty() {
        return Err("erDiagram contains no entities".to_string());
    }

    // ---- Layout: grid of entity boxes, relations routed around. ----
    let cols = match direction {
        Some(FlowDir::LR) | Some(FlowDir::RL) => entities.len(),
        Some(FlowDir::TD) | Some(FlowDir::TB) | Some(FlowDir::BT) => 1,
        None => (entities.len() as f64).sqrt().ceil().max(1.0) as usize,
    };
    let header_h = 30.0f32;
    let row_h = 20.0f32;
    let mut sizes: Vec<(f32, f32)> = Vec::new();
    for e in &entities {
        let mut w = scene_measure(&e.label, 15.0) + 28.0;
        for a in &e.attributes {
            let text = format!(
                "{} {}{}{}",
                a.ty,
                a.name,
                if a.keys.is_empty() {
                    String::new()
                } else {
                    format!(" {}", a.keys)
                },
                a.comment
                    .as_ref()
                    .map(|c| format!("  {}", c))
                    .unwrap_or_default()
            );
            w = w.max(scene_measure(&text, 13.0) + 24.0);
        }
        let h = header_h + e.attributes.len() as f32 * row_h + 8.0;
        sizes.push((w.max(120.0), h));
    }
    let gap_x = 70.0f32;
    let gap_y = 50.0f32;
    let rows = entities.len().div_ceil(cols);
    let mut col_w = vec![0.0f32; cols];
    let mut row_hs = vec![0.0f32; rows];
    for (i, (w, h)) in sizes.iter().enumerate() {
        col_w[i % cols] = col_w[i % cols].max(*w);
        row_hs[i / cols] = row_hs[i / cols].max(*h);
    }
    let total_w: f32 = col_w.iter().sum::<f32>() + gap_x * (cols - 1) as f32;
    let total_h: f32 = row_hs.iter().sum::<f32>() + gap_y * (rows - 1) as f32;
    // Self-relations loop above their box: reserve headroom for the
    // tallest stack of loops on one entity, plus label width.
    let mut self_counts: HashMap<usize, usize> = HashMap::new();
    for r in &relations {
        if r.from == r.to {
            if let Some(&i) = index.get(&r.from) {
                *self_counts.entry(i).or_insert(0) += 1;
            }
        }
    }
    let max_self = self_counts.values().copied().max().unwrap_or(0);
    let top_extra = if max_self > 0 {
        34.0 + (max_self - 1) as f32 * 20.0
    } else {
        0.0
    };
    let mut boxes: Vec<(f32, f32, f32, f32)> = Vec::new();
    for i in 0..entities.len() {
        let (col, row) = (i % cols, i / cols);
        let x = MARGIN
            + col_w[..col].iter().sum::<f32>()
            + gap_x * col as f32
            + (col_w[col] - sizes[i].0) / 2.0;
        let y = MARGIN + top_extra + row_hs[..row].iter().sum::<f32>() + gap_y * row as f32;
        boxes.push((x, y, sizes[i].0, sizes[i].1));
    }
    // Canvas must also fit self-relation labels centred over boxes.
    let mut extra_right = 0.0f32;
    for r in &relations {
        if r.from == r.to {
            if let Some(&i) = index.get(&r.from) {
                let label = format!("{} {} {}", r.from_card, r.label, r.to_card);
                let need = boxes[i].0 + boxes[i].2 / 2.0 + scene_measure(&label, 13.0) / 2.0
                    + MARGIN
                    - (total_w + MARGIN * 2.0);
                extra_right = extra_right.max(need.max(0.0));
            }
        }
    }

    let mut prims: Vec<ScenePrim> = Vec::new();
    // Relations first (boxes draw over the line ends).
    let mut self_seen: HashMap<usize, usize> = HashMap::new();
    for r in &relations {
        let (Some(&fi), Some(&ti)) = (index.get(&r.from), index.get(&r.to)) else {
            continue;
        };
        let (fx, fy, fw, _fh) = boxes[fi];
        if fi == ti {
            // Self-relation: a loop above the box (stacked when an
            // entity has several), label centred over the loop.
            let k = *self_seen.entry(fi).or_insert(0);
            self_seen.insert(fi, k + 1);
            let lift = 26.0 + k as f32 * 20.0;
            let cx = fx + fw / 2.0;
            prims.push(ScenePrim::Polyline {
                points: vec![
                    (cx - 22.0, fy),
                    (cx - 22.0, fy - lift),
                    (cx + 22.0, fy - lift),
                    (cx + 22.0, fy),
                ],
                stroke: "#555555".to_string(),
                width: 1.5,
                dashed: !r.identifying,
            });
            prims.push(scene_text(
                cx,
                fy - lift - 6.0,
                &format!("{} {} {}", r.from_card, r.label, r.to_card),
                13.0,
                SceneAnchor::Middle,
                false,
            ));
            continue;
        }
        let points = er_route(&boxes, fi, ti);
        prims.push(ScenePrim::Polyline {
            points: points.clone(),
            stroke: "#555555".to_string(),
            width: 1.5,
            dashed: !r.identifying,
        });
        // Cardinality labels beside each endpoint, offset
        // perpendicular to the first/last segment.
        let label_at = |a: (f32, f32), b: (f32, f32)| -> (f32, f32) {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt().max(1.0);
            let along = 16.0_f32.min(len / 2.0);
            (
                a.0 + dx / len * along - dy / len * 10.0,
                a.1 + dy / len * along + dx / len * 10.0 + 4.0,
            )
        };
        if points.len() >= 2 {
            let (ax, ay) = label_at(points[0], points[1]);
            let n = points.len();
            let (bx, by) = label_at(points[n - 1], points[n - 2]);
            prims.push(scene_text(ax, ay, r.from_card, 13.0, SceneAnchor::Middle, true));
            prims.push(scene_text(bx, by, r.to_card, 13.0, SceneAnchor::Middle, true));
            if !r.label.is_empty() {
                // Label at the midpoint of the longest segment.
                let mut best = (points[0], points[1], 0.0f32);
                for w in points.windows(2) {
                    let l = (w[0].0 - w[1].0).abs() + (w[0].1 - w[1].1).abs();
                    if l > best.2 {
                        best = (w[0], w[1], l);
                    }
                }
                let (mx, my) = ((best.0.0 + best.1.0) / 2.0, (best.0.1 + best.1.1) / 2.0);
                let vertical = (best.0.0 - best.1.0).abs() < 0.01;
                prims.push(scene_text(
                    if vertical { mx + 8.0 } else { mx },
                    if vertical { my + 4.0 } else { my - 6.0 },
                    &r.label,
                    13.0,
                    if vertical {
                        SceneAnchor::Start
                    } else {
                        SceneAnchor::Middle
                    },
                    false,
                ));
            }
        }
    }
    // Entity boxes.
    for (i, e) in entities.iter().enumerate() {
        let (x, y, w, h) = boxes[i];
        prims.push(scene_rect(x, y, w, h, "#ffffff", "#888888", 2.0));
        prims.push(scene_rect(
            x,
            y,
            w,
            header_h,
            scene_light(i),
            scene_dark(i),
            2.0,
        ));
        prims.push(scene_text(
            x + w / 2.0,
            y + 20.0,
            &e.label,
            15.0,
            SceneAnchor::Middle,
            true,
        ));
        for (j, a) in e.attributes.iter().enumerate() {
            let ay = y + header_h + 15.0 + j as f32 * row_h;
            let mut text = format!("{} {}", a.ty, a.name);
            if !a.keys.is_empty() {
                text.push_str(&format!("  {}", a.keys));
            }
            if let Some(c) = &a.comment {
                text.push_str(&format!("  {}", c));
            }
            prims.push(scene_text(x + 12.0, ay, &text, 13.0, SceneAnchor::Start, false));
        }
    }
    Ok(finish_scene(
        title,
        total_w + MARGIN * 2.0 + extra_right,
        total_h + MARGIN * 2.0 + top_extra,
        prims,
    ))
}


// ---------------------------------------------------------------------------
// Flowchart layout
// ---------------------------------------------------------------------------

// Node geometry sampled against Mermaid's rendering (as shown
// by Typora): rect nodes ~99x54 for short labels, decision
// diamonds roughly square (~100x105), layer pitch ~185px and
// same-layer pitch ~102px at the 15px label font.
const FLOW_NODE_H: f32 = 54.0;
const LAYER_GAP: f32 = 68.0;
// R4 D-46: stacked flowchart nodes sit 50px apart in
// Typora (fill height 155 vs our 149 at 44).
const NODE_GAP: f32 = 50.0;
const MARGIN: f32 = 20.0;

fn flow_node_size(node: &FlowNode, measure: &dyn Fn(&str) -> f32) -> (f32, f32) {
    let lines: Vec<&str> = node.label.split('\n').collect();
    let text_w = lines.iter().map(|l| measure(l)).fold(0.0f32, f32::max);
    if node.shape == FlowShape::Diamond {
        // Mermaid diamonds are about as tall as wide; the label
        // sits in the middle band, so width grows faster than
        // the text.
        let w = (text_w + 52.0).max(100.0);
        let h = (w * 1.05).max(lines.len() as f32 * 36.0 + 40.0);
        return (w, h);
    }
    let extra = match node.shape {
        FlowShape::Hexagon | FlowShape::Parallelogram
        | FlowShape::Trapezoid | FlowShape::Flag => 28.0,
        FlowShape::Circle | FlowShape::DoubleCircle | FlowShape::Cylinder => 36.0,
        _ => 0.0,
    };
    let w = (text_w + 60.0 + extra).max(96.0);
    let h = FLOW_NODE_H.max(lines.len() as f32 * 18.0 + 28.0);
    (w, h)
}

/// Predecessor map for longest-path layering with cycle back
/// edges removed. A depth-first walk following edge direction
/// (nodes in declaration order, edges in source order) marks
/// every edge that points back to a node still on the DFS stack
/// as a back edge; those edges do not constrain layering.
///
/// This matters for the canonical decision loop
/// `A --> B{Ready?}; B -->|Yes| C; B -->|No| D; D --> B`:
/// layering over all predecessors puts D *before* B (B's layer
/// is pushed past D by the D --> B edge), inverting the Yes/No
/// branches. Removing the back edge D --> B layers A, B, then
/// C and D side by side, as Mermaid does.
fn dag_preds<'a>(
    order: impl Iterator<Item = &'a str>,
    edges: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<String, Vec<String>> {
    let order: Vec<&str> = order.collect();
    let edges: Vec<(&str, &str)> = edges.collect();
    let mut succ: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (from, _)) in edges.iter().enumerate() {
        succ.entry(from).or_default().push(i);
    }
    // 0 = unvisited, 1 = on DFS stack, 2 = done.
    let mut state: HashMap<&str, u8> = HashMap::new();
    let mut back: HashSet<usize> = HashSet::new();
    fn dfs<'a>(
        id: &'a str,
        edges: &[(&'a str, &'a str)],
        succ: &HashMap<&'a str, Vec<usize>>,
        state: &mut HashMap<&'a str, u8>,
        back: &mut HashSet<usize>,
    ) {
        state.insert(id, 1);
        if let Some(idxs) = succ.get(id) {
            for &i in idxs {
                let to = edges[i].1;
                match state.get(to).copied().unwrap_or(0) {
                    1 => {
                        back.insert(i);
                    }
                    0 => dfs(to, edges, succ, state, back),
                    _ => {}
                }
            }
        }
        state.insert(id, 2);
    }
    for id in &order {
        if state.get(id).copied().unwrap_or(0) == 0 {
            dfs(id, &edges, &succ, &mut state, &mut back);
        }
    }
    // Nodes only reachable as edge endpoints (subgraph ids etc.)
    // still need a DFS root so their cycles break the same way.
    for (from, to) in &edges {
        for id in [from, to] {
            if state.get(id).copied().unwrap_or(0) == 0 {
                dfs(id, &edges, &succ, &mut state, &mut back);
            }
        }
    }
    let mut preds: HashMap<String, Vec<String>> = HashMap::new();
    for id in &order {
        preds.entry(id.to_string()).or_default();
    }
    for (i, (from, to)) in edges.iter().enumerate() {
        preds.entry(from.to_string()).or_default();
        let entry = preds.entry(to.to_string()).or_default();
        if !back.contains(&i) {
            entry.push(from.to_string());
        }
    }
    preds
}

/// Longest-path layer of `id` (0 = source layer) over the DAG
/// predecessor map from `dag_preds`.
fn layer_of(
    id: &str,
    preds: &HashMap<String, Vec<String>>,
    memo: &mut HashMap<String, usize>,
    visiting: &mut HashSet<String>,
) -> usize {
    if let Some(&l) = memo.get(id) {
        return l;
    }
    if visiting.contains(id) {
        return 0;
    }
    visiting.insert(id.to_string());
    let mut best = 0usize;
    if let Some(ps) = preds.get(id) {
        for p in ps {
            if p == id {
                continue;
            }
            let l = layer_of(p, preds, memo, visiting);
            best = best.max(l + 1);
        }
    }
    visiting.remove(id);
    memo.insert(id.to_string(), best);
    best
}

fn flow_edge_points(
    from: &PlacedNode,
    to: &PlacedNode,
    dir: FlowDir,
) -> Vec<(f32, f32)> {
    // Self-loop: a small loop below the node, starting at its right edge
    // and ending at its bottom edge.
    if from.id == to.id {
        let rx = from.x + from.w;
        let cy = from.y + from.h / 2.0;
        let bx = from.x + from.w / 2.0;
        let by = from.y + from.h;
        return vec![
            (rx, cy),
            (rx + 24.0, cy),
            (rx + 24.0, by + 24.0),
            (bx, by + 24.0),
            (bx, by),
        ];
    }
    // Back edge (cycle return, e.g. Fix --> Ready?): the target
    // sits in an earlier layer, so the normal forward routing
    // would fold back across both nodes. Route around the
    // outside instead — under the nodes for LR/RL, beside them
    // for TD/BT — ending at the target's outer vertex, the way
    // Mermaid draws the return arrow.
    let from_cx = from.x + from.w / 2.0;
    let to_cx = to.x + to.w / 2.0;
    let from_cy = from.y + from.h / 2.0;
    let to_cy = to.y + to.h / 2.0;
    match dir {
        FlowDir::LR if to_cx <= from_cx => {
            // Diagonal return under the nodes, ending at the
            // target's lower-right border (R3 D-46).
            let below = (from.y + from.h).max(to.y + to.h) + 16.0;
            return vec![
                (from.x, from_cy + from.h * 0.25),
                ((from.x + to_cx) / 2.0, below),
                (to.x + to.w * 0.78, to.y + to.h * 0.82),
            ];
        }
        FlowDir::RL if to_cx >= from_cx => {
            let below = (from.y + from.h).max(to.y + to.h) + 16.0;
            return vec![
                (from.x + from.w, from_cy + from.h * 0.25),
                ((from.x + from.w + to_cx) / 2.0, below),
                (to.x + to.w * 0.22, to.y + to.h * 0.82),
            ];
        }
        FlowDir::TD | FlowDir::TB if to_cy <= from_cy => {
            let side = (from.x + from.w).max(to.x + to.w) + 24.0;
            return vec![
                (from.x + from.w, from_cy),
                (side, from_cy),
                (side, to_cy),
                (to.x + to.w, to_cy),
            ];
        }
        FlowDir::BT if to_cy >= from_cy => {
            let side = (from.x + from.w).max(to.x + to.w) + 24.0;
            return vec![
                (from.x + from.w, from_cy),
                (side, from_cy),
                (side, to_cy),
                (to.x + to.w, to_cy),
            ];
        }
        _ => {}
    }
    let (start, end): ((f32, f32), (f32, f32)) = match dir {
        FlowDir::TD | FlowDir::TB => (
            (from.x + from.w / 2.0, from.y + from.h),
            (to.x + to.w / 2.0, to.y),
        ),
        FlowDir::BT => (
            (from.x + from.w / 2.0, from.y),
            (to.x + to.w / 2.0, to.y + to.h),
        ),
        FlowDir::LR => (
            (from.x + from.w, from.y + from.h / 2.0),
            (to.x, to.y + to.h / 2.0),
        ),
        FlowDir::RL => (
            (from.x, from.y + from.h / 2.0),
            (to.x + to.w, to.y + to.h / 2.0),
        ),
    };
    // Mermaid draws forward edges as (near-)straight
    // diagonals between node borders, not orthogonal
    // elbows (R3 D-46).
    let _ = dir;
    vec![start, end]
}

pub fn layout_flowchart(d: &FlowDiagram, measure: &dyn Fn(&str) -> f32) -> FlowLayout {
    if d.nodes.is_empty() {
        return FlowLayout {
            title: d.title.clone(),
            theme: d.theme.clone(),
            theme_vars: d.theme_vars.clone(),
            nodes: Vec::new(),
            edges: Vec::new(),
            groups: Vec::new(),
            width: MARGIN * 2.0,
            height: MARGIN * 2.0 + if d.title.is_some() { 34.0 } else { 0.0 },
        };
    }
    // Sizes.
    let mut sizes: HashMap<String, (f32, f32)> = HashMap::new();
    for n in &d.nodes {
        sizes.insert(n.id.clone(), flow_node_size(n, measure));
    }
    // Predecessors for longest-path layering (back edges of
    // cycles removed, so decision loops keep their semantics).
    let preds = dag_preds(
        d.nodes.iter().map(|n| n.id.as_str()),
        d.edges.iter().map(|e| (e.from.as_str(), e.to.as_str())),
    );
    let mut memo: HashMap<String, usize> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut layers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut max_layer = 0usize;
    for (i, n) in d.nodes.iter().enumerate() {
        let l = layer_of(&n.id, &preds, &mut memo, &mut visiting);
        max_layer = max_layer.max(l);
        layers.entry(l).or_default().push(i);
    }
    let num_layers = max_layer + 1;
    let vertical = matches!(d.direction, FlowDir::TD | FlowDir::TB | FlowDir::BT);

    // Position map id -> (x, y, w, h).
    let mut placed: HashMap<String, (f32, f32, f32, f32)> = HashMap::new();
    let (total_w, total_h): (f32, f32);
    if vertical {
        // Row sizes.
        let mut row_h: Vec<f32> = Vec::new();
        let mut row_w: Vec<f32> = Vec::new();
        for l in 0..num_layers {
            let idxs = layers.get(&l).cloned().unwrap_or_default();
            let h = idxs
                .iter()
                .map(|&i| sizes[&d.nodes[i].id].1)
                .fold(0.0f32, f32::max);
            let w: f32 = idxs.iter().map(|&i| sizes[&d.nodes[i].id].0).sum::<f32>()
                + NODE_GAP * (idxs.len().saturating_sub(1) as f32);
            row_h.push(h);
            row_w.push(w);
        }
        let tw = row_w.iter().fold(0.0f32, |a, &b| a.max(b));
        let th: f32 = row_h.iter().sum::<f32>() + LAYER_GAP * (num_layers.saturating_sub(1) as f32);
        total_w = tw;
        total_h = th;
        // TD y per layer.
        let mut y_td: Vec<f32> = Vec::new();
        let mut y = MARGIN;
        for l in 0..num_layers {
            y_td.push(y);
            y += row_h[l] + LAYER_GAP;
        }
        for l in 0..num_layers {
            let idxs = layers.get(&l).cloned().unwrap_or_default();
            let row_y = if d.direction == FlowDir::BT {
                // Mirror: layer 0 ends up at the bottom.
                MARGIN + (total_h - (y_td[l] - MARGIN) - row_h[l])
            } else {
                y_td[l]
            };
            let x_start = MARGIN + (total_w - row_w[l]) / 2.0;
            let mut x = x_start;
            for &i in &idxs {
                let (w, h) = sizes[&d.nodes[i].id];
                placed.insert(d.nodes[i].id.clone(), (x, row_y, w, h));
                x += w + NODE_GAP;
            }
        }
    } else {
        // Columns (LR / RL).
        let mut col_w: Vec<f32> = Vec::new();
        let mut col_h: Vec<f32> = Vec::new();
        for l in 0..num_layers {
            let idxs = layers.get(&l).cloned().unwrap_or_default();
            let w = idxs
                .iter()
                .map(|&i| sizes[&d.nodes[i].id].0)
                .fold(0.0f32, f32::max);
            let h: f32 = idxs.iter().map(|&i| sizes[&d.nodes[i].id].1).sum::<f32>()
                + NODE_GAP * (idxs.len().saturating_sub(1) as f32);
            col_w.push(w);
            col_h.push(h);
        }
        let tw: f32 = col_w.iter().sum::<f32>() + LAYER_GAP * (num_layers.saturating_sub(1) as f32);
        let th = col_h.iter().fold(0.0f32, |a, &b| a.max(b));
        total_w = tw;
        total_h = th;
        let mut x_td: Vec<f32> = Vec::new();
        let mut x = MARGIN;
        for l in 0..num_layers {
            x_td.push(x);
            x += col_w[l] + LAYER_GAP;
        }
        for l in 0..num_layers {
            let idxs = layers.get(&l).cloned().unwrap_or_default();
            let col_x = if d.direction == FlowDir::RL {
                MARGIN + (total_w - (x_td[l] - MARGIN) - col_w[l])
            } else {
                x_td[l]
            };
            let y_start = MARGIN + (total_h - col_h[l]) / 2.0;
            let mut y = y_start;
            for &i in &idxs {
                let (w, h) = sizes[&d.nodes[i].id];
                placed.insert(d.nodes[i].id.clone(), (col_x, y, w, h));
                y += h + NODE_GAP;
            }
        }
    }

    // Subgraphs with their own direction: re-lay their members in
    // a line along that direction (ordered by layer), centred on
    // the members' bounding box. Innermost first; a subgraph whose
    // members were already re-laid by an inner one is left alone.
    {
        let mut moved: HashSet<String> = HashSet::new();
        let mut ordered: Vec<&FlowSubgraph> = d.subgraphs.iter().collect();
        ordered.sort_by_key(|g| std::cmp::Reverse(g.depth));
        for g in ordered {
            let Some(gdir) = g.direction else { continue };
            if gdir == d.direction {
                continue;
            }
            let mut members: Vec<String> = g
                .members
                .iter()
                .filter(|m| placed.contains_key(*m) && !moved.contains(*m))
                .cloned()
                .collect();
            if members.len() < 2 || members.len() != g.members.iter().filter(|m| placed.contains_key(*m)).count() {
                continue;
            }
            members.sort_by_key(|m| memo.get(m).copied().unwrap_or(0));
            if matches!(gdir, FlowDir::RL | FlowDir::BT) {
                members.reverse();
            }
            let boxes: Vec<(f32, f32, f32, f32)> =
                members.iter().map(|m| placed[m]).collect();
            let cx = (boxes.iter().map(|b| b.0).fold(f32::MAX, f32::min)
                + boxes.iter().map(|b| b.0 + b.2).fold(f32::MIN, f32::max))
                / 2.0;
            let cy = (boxes.iter().map(|b| b.1).fold(f32::MAX, f32::min)
                + boxes.iter().map(|b| b.1 + b.3).fold(f32::MIN, f32::max))
                / 2.0;
            let horizontal = matches!(gdir, FlowDir::LR | FlowDir::RL);
            let total: f32 = members
                .iter()
                .map(|m| if horizontal { sizes[m].0 } else { sizes[m].1 })
                .sum::<f32>()
                + NODE_GAP * (members.len() - 1) as f32;
            let mut cursor = if horizontal { cx - total / 2.0 } else { cy - total / 2.0 };
            for m in &members {
                let (w, h) = sizes[m];
                let pos = if horizontal {
                    let p = (cursor, cy - h / 2.0, w, h);
                    cursor += w + NODE_GAP;
                    p
                } else {
                    let p = (cx - w / 2.0, cursor, w, h);
                    cursor += h + NODE_GAP;
                    p
                };
                placed.insert(m.clone(), pos);
                moved.insert(m.clone());
            }
        }
        // Keep everything on-canvas after re-laying.
        let min_x = placed.values().map(|v| v.0).fold(f32::MAX, f32::min);
        let min_y = placed.values().map(|v| v.1).fold(f32::MAX, f32::min);
        let dx = (MARGIN - min_x).max(0.0);
        let dy = (MARGIN - min_y).max(0.0);
        if dx > 0.0 || dy > 0.0 {
            for v in placed.values_mut() {
                v.0 += dx;
                v.1 += dy;
            }
        }
    }

    // Subgraph containers: shift the whole graph to make room for
    // group padding/title strips, then box each group's members.
    let (mut total_w, mut total_h) = (total_w, total_h);
    let mut groups: Vec<FlowPlacedGroup> = Vec::new();
    let mut group_rects: HashMap<String, (f32, f32, f32, f32)> = HashMap::new();
    if !d.subgraphs.is_empty() {
        let max_depth = d.subgraphs.iter().map(|g| g.depth).max().unwrap_or(0) as f32;
        let shift_x = 16.0 + max_depth * 12.0;
        let shift_y = 38.0 + max_depth * 12.0;
        for v in placed.values_mut() {
            v.0 += shift_x;
            v.1 += shift_y;
        }
        total_w += shift_x + 16.0 + max_depth * 12.0;
        total_h += shift_y + 16.0 + max_depth * 12.0;
        // Outer groups first so they draw behind inner ones.
        let mut ordered: Vec<&FlowSubgraph> = d.subgraphs.iter().collect();
        ordered.sort_by_key(|g| g.depth);
        for g in ordered {
            let members: Vec<(f32, f32, f32, f32)> = g
                .members
                .iter()
                .filter_map(|m| placed.get(m).copied())
                .collect();
            if members.is_empty() {
                continue;
            }
            let pad = 12.0 + (max_depth - g.depth as f32) * 12.0;
            let min_x = members.iter().map(|m| m.0).fold(f32::MAX, f32::min) - pad;
            let min_y = members.iter().map(|m| m.1).fold(f32::MAX, f32::min) - pad - 24.0;
            let max_x = members.iter().map(|m| m.0 + m.2).fold(f32::MIN, f32::max) + pad;
            let max_y = members.iter().map(|m| m.1 + m.3).fold(f32::MIN, f32::max) + pad;
            let rect = (min_x, min_y, max_x - min_x, max_y - min_y);
            group_rects.insert(g.id.clone(), rect);
            groups.push(FlowPlacedGroup {
                title: g.title.clone(),
                x: rect.0,
                y: rect.1,
                w: rect.2,
                h: rect.3,
                style: g.style.clone(),
            });
            total_w = total_w.max(rect.0 + rect.2 + MARGIN);
            total_h = total_h.max(rect.1 + rect.3 + MARGIN);
        }
    }
    let nodes: Vec<PlacedNode> = d
        .nodes
        .iter()
        .map(|n| {
            let (x, y, w, h) = placed.get(&n.id).copied().unwrap_or((MARGIN, MARGIN, 70.0, 44.0));
            PlacedNode {
                id: n.id.clone(),
                label: n.label.clone(),
                shape: n.shape,
                x,
                y,
                w,
                h,
                style: n.style.clone(),
            }
        })
        .collect();
    let by_id: HashMap<&str, &PlacedNode> =
        nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let endpoint = |id: &str| -> Option<PlacedNode> {
        if let Some(n) = by_id.get(id) {
            return Some((*n).clone());
        }
        group_rects.get(id).map(|&(x, y, w, h)| PlacedNode {
            id: id.to_string(),
            label: String::new(),
            shape: FlowShape::Rect,
            x,
            y,
            w,
            h,
            style: NodeStyle::default(),
        })
    };
    let edges: Vec<PlacedEdge> = d
        .edges
        .iter()
        .filter_map(|e| {
            let from = endpoint(&e.from)?;
            let to = endpoint(&e.to)?;
            Some(PlacedEdge {
                from: e.from.clone(),
                to: e.to.clone(),
                label: e.label.clone(),
                style: e.style,
                points: flow_edge_points(&from, &to, d.direction),
                start_end: e.start_end,
                end_end: e.end_end,
                link_style: e.link_style.clone(),
            })
        })
        .collect();
    let mut layout = FlowLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        nodes,
        edges,
        groups,
        width: total_w + MARGIN * 2.0,
        height: total_h + MARGIN * 2.0,
    };
    // Back-edge routes run outside the node bounding box; grow
    // the canvas so the return arrow is never clipped.
    for e in &layout.edges {
        for pt in &e.points {
            layout.width = layout.width.max(pt.0 + 12.0);
            layout.height = layout.height.max(pt.1 + 12.0);
        }
    }
    if layout.title.is_some() {
        for n in &mut layout.nodes {
            n.y += 34.0;
        }
        for e in &mut layout.edges {
            for pt in &mut e.points {
                pt.1 += 34.0;
            }
        }
        layout.height += 34.0;
    }
    layout
}

// ---------------------------------------------------------------------------
// Sequence layout
// ---------------------------------------------------------------------------

fn seq_flatten(
    items: &[SeqItem],
    idx_of: &HashMap<String, usize>,
    rows: &mut Vec<SeqRow>,
    y: &mut f32,
    pending: &mut HashMap<String, f32>,
    activations: &mut Vec<(usize, f32, f32)>,
    counter: &mut Option<(i64, i64)>,
) {
    for item in items {
        match item {
            SeqItem::Message(m) => {
                let from = idx_of.get(&m.from).copied().unwrap_or(0);
                let to = idx_of.get(&m.to).copied().unwrap_or(0);
                let text = match counter {
                    Some((n, step)) => {
                        let t = if m.text.is_empty() {
                            format!("{}", n)
                        } else {
                            format!("{}. {}", n, m.text)
                        };
                        *n += *step;
                        t
                    }
                    None => m.text.clone(),
                };
                rows.push(SeqRow::Message {
                    from,
                    to,
                    y: *y,
                    text,
                    kind: m.kind,
                });
                // Message pitch 56px (label above arrow, R4).
                *y += 56.0;
            }
            SeqItem::Note { over, text } => {
                if over.is_empty() {
                    continue;
                }
                let from = idx_of.get(&over[0]).copied().unwrap_or(0);
                let to = idx_of
                    .get(over.last().unwrap())
                    .copied()
                    .unwrap_or(from);
                rows.push(SeqRow::Note {
                    from,
                    to,
                    y: *y - 22.0,
                    h: 44.0,
                    text: text.clone(),
                });
                *y += 60.0;
            }
            SeqItem::Activate(id) => {
                if !pending.contains_key(id) {
                    pending.insert(id.clone(), *y);
                }
            }
            SeqItem::Deactivate(id) => {
                if let Some(start) = pending.remove(id) {
                    if let Some(&p) = idx_of.get(id) {
                        activations.push((p, start, *y));
                    }
                }
            }
            SeqItem::Create(id) => {
                if let Some(&p) = idx_of.get(id) {
                    rows.push(SeqRow::Create {
                        participant: p,
                        y: *y,
                    });
                }
                *y += 24.0;
            }
            SeqItem::Destroy(id) => {
                if let Some(&p) = idx_of.get(id) {
                    rows.push(SeqRow::Destroy {
                        participant: p,
                        y: *y,
                    });
                }
                *y += 24.0;
            }
            SeqItem::Loop {
                kind,
                label,
                fill,
                items: inner,
            } => {
                rows.push(SeqRow::LoopStart {
                    y: *y,
                    kind: kind.clone(),
                    label: label.clone(),
                    fill: fill.clone(),
                });
                *y += 44.0;
                seq_flatten(inner, idx_of, rows, y, pending, activations, counter);
                rows.push(SeqRow::LoopEnd { y: *y });
                *y += 28.0;
            }
            SeqItem::Alt { kind, branches } => {
                if branches.is_empty() {
                    continue;
                }
                rows.push(SeqRow::AltStart {
                    y: *y,
                    kind: kind.clone(),
                    label: branches[0].0.clone(),
                });
                *y += 44.0;
                seq_flatten(
                    &branches[0].1,
                    idx_of,
                    rows,
                    y,
                    pending,
                    activations,
                    counter,
                );
                for (label, branch_items) in branches.iter().skip(1) {
                    rows.push(SeqRow::AltElse {
                        y: *y,
                        label: label.clone(),
                    });
                    *y += 44.0;
                    seq_flatten(
                        branch_items,
                        idx_of,
                        rows,
                        y,
                        pending,
                        activations,
                        counter,
                    );
                }
                rows.push(SeqRow::AltEnd { y: *y });
                *y += 28.0;
            }
        }
    }
}

pub fn layout_sequence(d: &SeqDiagram, measure: &dyn Fn(&str) -> f32) -> SeqLayout {
    let n = d.participants.len();
    if n == 0 {
        return SeqLayout {
            title: d.title.clone(),
            theme: d.theme.clone(),
            theme_vars: d.theme_vars.clone(),
            participants: Vec::new(),
            rows: Vec::new(),
            boxes: Vec::new(),
            bottom_y: MARGIN,
            width: MARGIN * 2.0,
            height: MARGIN * 2.0 + 65.0 + if d.title.is_some() { 34.0 } else { 0.0 },
        };
    }
    // Mermaid actor geometry: 150x65 boxes on a 200px pitch
    // (50px between boxes), growing for long labels.
    let box_ws: Vec<f32> = d
        .participants
        .iter()
        .map(|p| (measure(&p.label) + 108.0).max(150.0))
        .collect();
    let max_box_w = box_ws.iter().copied().fold(0.0f32, f32::max);
    let pitch = (max_box_w + 50.0).max(200.0);
    let box_h = 65.0;
    // Grouping boxes reserve a label band above the participants.
    let box_band = if d.boxes.is_empty() { 0.0 } else { 26.0 };
    // R5 D-46: sequence ink sat 2px below Typora's
    // (fill top 485 vs 483) under the shared margin.
    let part_y = MARGIN - 2.0 + if d.title.is_some() { 34.0 } else { 0.0 } + box_band;
    let participants: Vec<SeqPlacedParticipant> = d
        .participants
        .iter()
        .enumerate()
        .map(|(i, p)| SeqPlacedParticipant {
            id: p.id.clone(),
            label: p.label.clone(),
            kind: p.kind,
            x: MARGIN + pitch / 2.0 + i as f32 * pitch,
            y: part_y,
            w: box_ws[i],
            h: box_h,
        })
        .collect();
    let idx_of: HashMap<String, usize> = d
        .participants
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.clone(), i))
        .collect();

    // First message arrow sits ~37px below the actor boxes
    // (its label rides above the arrow, R4 D-46).
    let mut y = part_y + box_h + 37.0;
    let mut rows: Vec<SeqRow> = Vec::new();
    let mut pending: HashMap<String, f32> = HashMap::new();
    let mut activations: Vec<(usize, f32, f32)> = Vec::new();
    let mut counter = if d.autonumber {
        Some((d.autonumber_start, d.autonumber_step))
    } else {
        None
    };
    seq_flatten(
        &d.items,
        &idx_of,
        &mut rows,
        &mut y,
        &mut pending,
        &mut activations,
        &mut counter,
    );
    // Activations never deactivated run to the end of the content.
    for (id, start) in pending.into_iter() {
        if let Some(&p) = idx_of.get(&id) {
            activations.push((p, start, y));
        }
    }
    activations.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    for (p, y_start, y_end) in activations {
        rows.push(SeqRow::Activate {
            participant: p,
            y_start,
            y_end,
        });
    }
    let boxes: Vec<SeqPlacedBox> = d
        .boxes
        .iter()
        .filter_map(|b| {
            let xs: Vec<f32> = b
                .members
                .iter()
                .filter_map(|m| idx_of.get(m).map(|&i| participants[i].x))
                .collect();
            if xs.is_empty() {
                return None;
            }
            let lo = xs.iter().fold(f32::MAX, |a, &v| a.min(v));
            let hi = xs.iter().fold(f32::MIN, |a, &v| a.max(v));
            Some(SeqPlacedBox {
                label: b.label.clone(),
                color: b.color.clone(),
                x: lo - pitch / 2.0 + 6.0,
                w: hi - lo + pitch - 12.0,
            })
        })
        .collect();
    // Actor boxes repeat at the foot of the lifelines. `y` is
    // one message pitch past the last row, so the bottom boxes
    // start a little above it (~30px below the last arrow).
    let bottom_y = (y - 20.0).max(part_y + box_h + 40.0);
    SeqLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        participants,
        rows,
        boxes,
        bottom_y,
        width: MARGIN * 2.0 + n as f32 * pitch,
        height: bottom_y + box_h + MARGIN,
    }
}

// ---------------------------------------------------------------------------
// Generic top-down layered box layout (used by class / state diagrams)
// ---------------------------------------------------------------------------

/// Lay out boxes in top-down layers with longest-path layering (the same
/// scheme as the flowchart layout). `sizes` is `(id, w, h)`; `edges` is
/// `(from, to)`. Returns positions plus the total size (margins included).

/// Layered box layout in a direction: TD/TB stack layers top-down,
/// BT bottom-up, LR places layers as columns left-to-right, RL
/// right-to-left.
fn layout_boxes_dir(
    sizes: &[(String, f32, f32)],
    edges: &[(String, String)],
    dir: FlowDir,
) -> (HashMap<String, (f32, f32, f32, f32)>, f32, f32) {
    let preds = dag_preds(
        sizes.iter().map(|(id, _, _)| id.as_str()),
        edges.iter().map(|(f, t)| (f.as_str(), t.as_str())),
    );
    let mut memo: HashMap<String, usize> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut layers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut max_layer = 0usize;
    for (i, (id, _, _)) in sizes.iter().enumerate() {
        let l = layer_of(id, &preds, &mut memo, &mut visiting);
        max_layer = max_layer.max(l);
        layers.entry(l).or_default().push(i);
    }
    let num_layers = max_layer + 1;
    let horizontal = matches!(dir, FlowDir::LR | FlowDir::RL);
    // Per layer: extent along the layer axis and across it.
    let mut layer_main: Vec<f32> = Vec::new(); // thickness of the layer band
    let mut layer_cross: Vec<f32> = Vec::new(); // length of the layer row/column
    for l in 0..num_layers {
        let idxs = layers.get(&l).cloned().unwrap_or_default();
        if horizontal {
            layer_main.push(
                idxs.iter().map(|&i| sizes[i].1).fold(0.0f32, f32::max),
            );
            layer_cross.push(
                idxs.iter().map(|&i| sizes[i].2).sum::<f32>()
                    + NODE_GAP * (idxs.len().saturating_sub(1) as f32),
            );
        } else {
            layer_main.push(
                idxs.iter().map(|&i| sizes[i].2).fold(0.0f32, f32::max),
            );
            layer_cross.push(
                idxs.iter().map(|&i| sizes[i].1).sum::<f32>()
                    + NODE_GAP * (idxs.len().saturating_sub(1) as f32),
            );
        }
    }
    let cross_total = layer_cross.iter().fold(0.0f32, |a, &b| a.max(b));
    let main_total: f32 = layer_main.iter().sum::<f32>()
        + LAYER_GAP * (num_layers.saturating_sub(1) as f32);
    let mut placed: HashMap<String, (f32, f32, f32, f32)> = HashMap::new();
    let mut main_pos = MARGIN;
    for l in 0..num_layers {
        let idxs = layers.get(&l).cloned().unwrap_or_default();
        let mut cross_pos = MARGIN + (cross_total - layer_cross[l]) / 2.0;
        for &i in &idxs {
            let (w, h) = (sizes[i].1, sizes[i].2);
            let (x, y) = if horizontal {
                // Centre the node in its column band.
                (main_pos + (layer_main[l] - w) / 2.0, cross_pos)
            } else {
                (cross_pos, main_pos)
            };
            placed.insert(sizes[i].0.clone(), (x, y, w, h));
            cross_pos += if horizontal { h } else { w } + NODE_GAP;
        }
        main_pos += layer_main[l] + LAYER_GAP;
    }
    let (total_w, total_h) = if horizontal {
        (main_total, cross_total)
    } else {
        (cross_total, main_total)
    };
    // BT / RL flip the main axis.
    if matches!(dir, FlowDir::BT) {
        for v in placed.values_mut() {
            v.1 = MARGIN + (total_h - (v.1 - MARGIN) - v.3);
        }
    }
    if matches!(dir, FlowDir::RL) {
        for v in placed.values_mut() {
            v.0 = MARGIN + (total_w - (v.0 - MARGIN) - v.2);
        }
    }
    (placed, total_w + MARGIN * 2.0, total_h + MARGIN * 2.0)
}

/// Elbow edge points between two boxes for a layout direction.
fn box_edge_points_dir(
    from: (f32, f32, f32, f32),
    to: (f32, f32, f32, f32),
    dir: FlowDir,
) -> Vec<(f32, f32)> {
    if from.0 == to.0 && from.1 == to.1 {
        return box_edge_points(from, to);
    }
    match dir {
        FlowDir::TD | FlowDir::TB => box_edge_points(from, to),
        FlowDir::BT => {
            let start = (from.0 + from.2 / 2.0, from.1);
            let end = (to.0 + to.2 / 2.0, to.1 + to.3);
            if (start.0 - end.0).abs() < 0.01 {
                vec![start, end]
            } else {
                let mid_y = (start.1 + end.1) / 2.0;
                vec![start, (start.0, mid_y), (end.0, mid_y), end]
            }
        }
        FlowDir::LR => {
            let start = (from.0 + from.2, from.1 + from.3 / 2.0);
            let end = (to.0, to.1 + to.3 / 2.0);
            if (start.1 - end.1).abs() < 0.01 {
                vec![start, end]
            } else {
                let mid_x = (start.0 + end.0) / 2.0;
                vec![start, (mid_x, start.1), (mid_x, end.1), end]
            }
        }
        FlowDir::RL => {
            let start = (from.0, from.1 + from.3 / 2.0);
            let end = (to.0 + to.2, to.1 + to.3 / 2.0);
            if (start.1 - end.1).abs() < 0.01 {
                vec![start, end]
            } else {
                let mid_x = (start.0 + end.0) / 2.0;
                vec![start, (mid_x, start.1), (mid_x, end.1), end]
            }
        }
    }
}

/// Elbow edge points between two top-down boxes: bottom-centre of `from`
/// to top-centre of `to`.
fn box_edge_points(from: (f32, f32, f32, f32), to: (f32, f32, f32, f32)) -> Vec<(f32, f32)> {
    if from.0 == to.0 && from.1 == to.1 {
        // Self-loop: a small loop to the right of the box.
        let rx = from.0 + from.2;
        let cy = from.1 + from.3 / 2.0;
        let bx = from.0 + from.2 / 2.0;
        let by = from.1 + from.3;
        return vec![
            (rx, cy),
            (rx + 24.0, cy),
            (rx + 24.0, by + 24.0),
            (bx, by + 24.0),
            (bx, by),
        ];
    }
    let start = (from.0 + from.2 / 2.0, from.1 + from.3);
    let end = (to.0 + to.2 / 2.0, to.1);
    if (start.0 - end.0).abs() < 0.01 {
        vec![start, end]
    } else {
        let mid_y = (start.1 + end.1) / 2.0;
        vec![start, (start.0, mid_y), (end.0, mid_y), end]
    }
}

// ---------------------------------------------------------------------------
// Gantt layout
// ---------------------------------------------------------------------------

const GANTT_PX_PER_DAY: f32 = 12.0;
const GANTT_ROW_H: f32 = 30.0;
const GANTT_BAR_H: f32 = 16.0;

/// Pick an axis tick step (days) so there are at most ~10 ticks and
/// labels (about 40 px wide at 12 px/day) do not overlap.
fn gantt_tick_step(span: i64) -> i64 {
    for s in [1, 2, 5, 7, 14, 30, 60, 90, 180, 365] {
        if span / s <= 10 && (span <= 4 || s as f32 * GANTT_PX_PER_DAY >= 44.0) {
            return s;
        }
    }
    365
}

fn fmt_day(day: i64) -> String {
    let (_, m, d) = civil_from_days(day);
    format!("{:02}-{:02}", m, d)
}

const MONTH_NAMES_FULL: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August",
    "September", "October", "November", "December",
];
const WEEKDAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAY_NAMES_FULL: [&str; 7] = [
    "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
];

/// Format a day with a Mermaid `axisFormat` (d3 time format):
/// `%Y %y %m %-m %d %-d %e %b %B %a %A %%`; unknown specifiers are
/// kept literally so a typo is visible rather than silently dropped.
pub fn fmt_day_axis(day: i64, fmt: &str) -> String {
    let (y, m, d) = civil_from_days(day);
    let wd = weekday_of(day) as usize;
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let no_pad = if chars.peek() == Some(&'-') {
            chars.next();
            true
        } else {
            false
        };
        match chars.next() {
            Some('Y') => out.push_str(&format!("{:04}", y)),
            Some('y') => out.push_str(&format!("{:02}", y.rem_euclid(100))),
            Some('m') => out.push_str(&if no_pad { m.to_string() } else { format!("{:02}", m) }),
            Some('d') => out.push_str(&if no_pad { d.to_string() } else { format!("{:02}", d) }),
            Some('e') => out.push_str(&format!("{:2}", d)),
            Some('b') | Some('h') => {
                let n = MONTH_NAMES[(m - 1) as usize];
                out.push_str(&format!("{}{}", n[..1].to_ascii_uppercase(), &n[1..]));
            }
            Some('B') => out.push_str(MONTH_NAMES_FULL[(m - 1) as usize]),
            Some('a') => out.push_str(WEEKDAY_NAMES[wd]),
            Some('A') => out.push_str(WEEKDAY_NAMES_FULL[wd]),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                if no_pad {
                    out.push('-');
                }
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

pub fn layout_gantt(d: &GanttDiagram, measure: &dyn Fn(&str) -> f32) -> GanttLayout {
    layout_gantt_with_today(d, measure, Some(today_day()))
}

/// `layout_gantt` with an explicit "today" (days since epoch), for
/// deterministic tests and exporters that pin the date.
pub fn layout_gantt_with_today(
    d: &GanttDiagram,
    measure: &dyn Fn(&str) -> f32,
    today: Option<i64>,
) -> GanttLayout {
    if d.tasks.is_empty() {
        return GanttLayout {
            title: d.title.clone(),
            theme: d.theme.clone(),
            theme_vars: d.theme_vars.clone(),
            rows: Vec::new(),
            ticks: Vec::new(),
            excluded_bands: Vec::new(),
            today_x: None,
            verts: Vec::new(),
            today_color: d.today_color.clone(),
            label_w: 120.0,
            axis_y: MARGIN,
            width: MARGIN * 2.0,
            height: MARGIN * 2.0,
        };
    }
    let min_day = d.tasks.iter().map(|t| t.start_day).min().unwrap();
    let max_day = d
        .tasks
        .iter()
        .map(|t| t.end_day + if t.end_frac > 0.0 { 1 } else { 0 })
        .max()
        .unwrap();
    let span = (max_day - min_day).max(1);
    // Cap the timeline width: a multi-decade span at 12px/day would
    // produce a gigantic canvas/SVG. Scale down instead (ticks thin
    // out via the label-overlap pass below).
    let px_per_day = GANTT_PX_PER_DAY.min(3600.0 / span as f32);
    let timeline_w = span as f32 * px_per_day + 40.0;
    let label_w = (d
        .tasks
        .iter()
        .map(|t| measure(&t.name))
        .chain(d.tasks.iter().map(|t| measure(&t.section)))
        .fold(0.0f32, f32::max)
        + 24.0)
        .clamp(120.0, 280.0);
    let title_h = if d.title.is_some() { 30.0 } else { 0.0 };
    let axis_h = 24.0;
    let axis_y = MARGIN + title_h;
    let mut rows: Vec<GanttRow> = Vec::new();
    let mut verts: Vec<(f32, String)> = Vec::new();
    let mut y = axis_y + axis_h;
    let mut current_section = String::from("\u{0}");
    for task in &d.tasks {
        if task.section != current_section {
            current_section = task.section.clone();
            if !task.section.is_empty() {
                rows.push(GanttRow::Section {
                    label: task.section.clone(),
                    y,
                });
                y += 24.0;
            }
        }
        let start_pos = (task.start_day - min_day) as f64 + task.start_frac;
        let end_pos = (task.end_day - min_day) as f64 + task.end_frac;
        let x = MARGIN + label_w + start_pos as f32 * px_per_day;
        let w = if matches!(task.status, GanttStatus::Milestone | GanttStatus::Vert) {
            0.0
        } else {
            (((end_pos - start_pos).max(0.0)) as f32 * px_per_day).max(6.0)
        };
        if task.status == GanttStatus::Vert {
            verts.push((x, task.name.clone()));
        }
        rows.push(GanttRow::Task {
            label: task.name.clone(),
            x,
            y,
            w,
            status: task.status,
        });
        y += GANTT_ROW_H;
    }
    let step = d
        .tick_interval_days
        .filter(|&v| v > 0)
        .unwrap_or_else(|| gantt_tick_step(span))
        .max(span / 400 + 1);
    let mut ticks: Vec<(f32, String)> = Vec::new();
    let mut day = min_day;
    // Thin ticks whose labels would overlap (long axisFormat
    // strings on a short span): keep a tick only when its label
    // starts clear of the previous kept label.
    let mut last_label_right = f32::NEG_INFINITY;
    while day <= max_day {
        let x = MARGIN + label_w + (day - min_day) as f32 * px_per_day;
        let label = match &d.axis_format {
            Some(f) => fmt_day_axis(day, f),
            None => fmt_day(day),
        };
        let half_w = label.chars().count() as f32 * 3.3;
        if x - half_w >= last_label_right {
            last_label_right = x + half_w + 6.0;
            ticks.push((x, label));
        }
        day += step;
    }
    // Excluded ranges (weekends / holidays), merged into bands.
    let mut excluded_bands: Vec<(f32, f32)> = Vec::new();
    if d.excludes_weekends || !d.excluded_dates.is_empty() {
        let mut band_start: Option<i64> = None;
        // Cap the scan so a multi-decade chart cannot loop forever.
        let scan_end = max_day.min(min_day + 36_500);
        for day in min_day..=scan_end + 1 {
            let excluded = day <= scan_end
                && gantt_day_excluded(
                    day,
                    d.excludes_weekends,
                    d.weekend_start,
                    &d.excluded_dates,
                );
            match (band_start, excluded) {
                (None, true) => band_start = Some(day),
                (Some(start), false) => {
                    let x = MARGIN + label_w + (start - min_day) as f32 * px_per_day;
                    let w = (day - start) as f32 * px_per_day;
                    excluded_bands.push((x, w));
                    band_start = None;
                }
                _ => {}
            }
        }
    }
    let today_x = match today {
        Some(t) if d.today_marker && t >= min_day && t <= max_day => {
            Some(MARGIN + label_w + (t - min_day) as f32 * px_per_day)
        }
        _ => None,
    };
    GanttLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        rows,
        ticks,
        excluded_bands,
        today_x,
        verts,
        today_color: d.today_color.clone(),
        label_w,
        axis_y,
        width: MARGIN + label_w + timeline_w + MARGIN,
        height: y + MARGIN,
    }
}

// ---------------------------------------------------------------------------
// Pie layout
// ---------------------------------------------------------------------------

pub const PIE_COLORS: [&str; 10] = [
    "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7",
    "#9c755f", "#bab0ac",
];

pub const PIE_RADIUS: f32 = 110.0;

pub fn layout_pie(d: &PieDiagram, measure: &dyn Fn(&str) -> f32) -> PieLayout {
    let total: f64 = d.slices.iter().map(|s| s.value.max(0.0)).sum();
    let title_h = if d.title.is_some() { 30.0 } else { 0.0 };
    let cx = MARGIN + PIE_RADIUS;
    let cy = MARGIN + title_h + PIE_RADIUS;
    let mut slices: Vec<PiePlacedSlice> = Vec::new();
    let mut angle = -std::f32::consts::FRAC_PI_2; // 12 o'clock
    for (i, s) in d.slices.iter().enumerate() {
        let v = s.value.max(0.0);
        let fraction = if total > 0.0 { v / total } else { 0.0 };
        let sweep = (fraction * 2.0 * std::f64::consts::PI) as f32;
        // Zero slices get a 0% legend entry; negative slices are
        // annotated in the legend and excluded from the angles —
        // neither silently disappears.
        let label = if s.value < 0.0 {
            format!("{}（负值 {}，不计入）", s.label, fmt_value(s.value))
        } else {
            s.label.clone()
        };
        slices.push(PiePlacedSlice {
            label,
            value: s.value,
            fraction,
            start: angle,
            end: angle + sweep,
            color: PIE_COLORS[i % PIE_COLORS.len()],
        });
        angle += sweep;
    }
    let legend_w = slices
        .iter()
        .map(|s| {
            let pct = s.fraction * 100.0;
            let text = if d.show_data {
                format!("{}: {} ({:.0}%)", s.label, fmt_value(s.value), pct)
            } else {
                format!("{} ({:.0}%)", s.label, pct)
            };
            measure(&text)
        })
        .fold(0.0f32, f32::max)
        + 28.0;
    let legend_x = cx + PIE_RADIUS + 30.0;
    // Height covers the legend too (many / zero slices included).
    let legend_h = slices.len() as f32 * 22.0;
    let height = (cy + PIE_RADIUS + MARGIN)
        .max(MARGIN + title_h + legend_h + MARGIN);
    PieLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        show_data: d.show_data,
        slices,
        cx,
        cy,
        r: PIE_RADIUS,
        width: legend_x + legend_w.max(80.0) + MARGIN,
        height,
    }
}

/// Format a pie value without a decimal point when it is integral.
fn fmt_value(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{:.1}", v)
    }
}

// ---------------------------------------------------------------------------
// Class layout
// ---------------------------------------------------------------------------

pub fn layout_class(d: &ClassDiagram, measure: &dyn Fn(&str) -> f32) -> ClassLayout {
    // Order classes by namespace (stable) so same-namespace classes
    // tend to sit together within a layer.
    let mut ordered: Vec<&ClassNode> = d.classes.iter().collect();
    ordered.sort_by_key(|c| {
        c.namespace
            .as_ref()
            .and_then(|n| d.namespaces.iter().position(|x| x == n))
            .unwrap_or(usize::MAX)
    });
    let mut sizes: Vec<(String, f32, f32)> = Vec::new();
    for c in &ordered {
        let name_w = measure(&c.display_name());
        let member_w = c
            .members
            .iter()
            .map(|m| measure(&format!("{} {}", m.visibility, m.text)))
            .fold(0.0f32, f32::max);
        let anno_w = c
            .annotations
            .iter()
            .map(|a| measure(&format!("<<{}>>", a)))
            .fold(0.0f32, f32::max);
        let w = name_w.max(member_w).max(anno_w) + 24.0;
        let w = w.max(110.0);
        let mut h = 28.0 + c.members.len() as f32 * 19.0 + 10.0;
        if !c.annotations.is_empty() {
            h += c.annotations.len() as f32 * 19.0;
        }
        sizes.push((c.name.clone(), w, h));
    }
    let edge_pairs: Vec<(String, String)> = d
        .relations
        .iter()
        .map(|r| (r.from.clone(), r.to.clone()))
        .collect();
    let (mut placed, mut width, mut height) =
        layout_boxes_dir(&sizes, &edge_pairs, d.direction);
    // Namespace group boxes: bounding box of member classes
    // (including nested namespaces' classes) plus padding and a
    // title strip; outer namespaces get more padding so nesting
    // reads as containment.
    let ns_depth = |ns: &str| -> usize {
        let mut depth = 0;
        let mut cur = ns.to_string();
        for _ in 0..16 {
            match d
                .namespaces
                .iter()
                .position(|n| n == &cur)
                .and_then(|i| d.namespace_parents.get(i).cloned().flatten())
            {
                Some(parent) => {
                    depth += 1;
                    cur = parent;
                }
                None => break,
            }
        }
        depth
    };
    let in_namespace = |class_ns: Option<&str>, ns: &str| -> bool {
        let mut cur = class_ns.map(|s| s.to_string());
        for _ in 0..16 {
            match cur {
                Some(ref c) if c == ns => return true,
                Some(c) => {
                    cur = d
                        .namespaces
                        .iter()
                        .position(|n| n == &c)
                        .and_then(|i| d.namespace_parents.get(i).cloned().flatten());
                }
                None => return false,
            }
        }
        false
    };
    let max_ns_depth = d.namespaces.iter().map(|n| ns_depth(n)).max().unwrap_or(0);
    let mut ns_boxes: Vec<ClassPlacedNamespace> = Vec::new();
    // Outer first so they draw behind inner boxes.
    let mut ns_order: Vec<usize> = (0..d.namespaces.len()).collect();
    ns_order.sort_by_key(|&i| ns_depth(&d.namespaces[i]));
    for &i in &ns_order {
        let ns = &d.namespaces[i];
        let members: Vec<(f32, f32, f32, f32)> = d
            .classes
            .iter()
            .filter(|c| in_namespace(c.namespace.as_deref(), ns))
            .filter_map(|c| placed.get(&c.name).copied())
            .collect();
        if members.is_empty() {
            continue;
        }
        let pad = 14.0 + (max_ns_depth - ns_depth(ns)) as f32 * 12.0;
        let title_h = 24.0;
        let min_x = members.iter().map(|m| m.0).fold(f32::MAX, f32::min);
        let min_y = members.iter().map(|m| m.1).fold(f32::MAX, f32::min);
        let max_x = members.iter().map(|m| m.0 + m.2).fold(f32::MIN, f32::max);
        let max_y = members.iter().map(|m| m.1 + m.3).fold(f32::MIN, f32::max);
        ns_boxes.push(ClassPlacedNamespace {
            name: d
                .namespace_labels
                .get(i)
                .cloned()
                .unwrap_or_else(|| ns.clone()),
            x: min_x - pad,
            y: min_y - pad - title_h,
            w: (max_x - min_x) + pad * 2.0,
            h: (max_y - min_y) + pad * 2.0 + title_h,
        });
    }
    if !ns_boxes.is_empty() {
        let shift_x = (MARGIN - ns_boxes.iter().map(|b| b.x).fold(f32::MAX, f32::min)).max(0.0);
        let shift_y = (MARGIN - ns_boxes.iter().map(|b| b.y).fold(f32::MAX, f32::min)).max(0.0);
        if shift_x > 0.0 || shift_y > 0.0 {
            for v in placed.values_mut() {
                v.0 += shift_x;
                v.1 += shift_y;
            }
            for b in &mut ns_boxes {
                b.x += shift_x;
                b.y += shift_y;
            }
            width += shift_x;
            height += shift_y;
        }
        for b in &ns_boxes {
            width = width.max(b.x + b.w + MARGIN);
            height = height.max(b.y + b.h + MARGIN);
        }
    }
    // Notes sit in a row below the classes.
    let mut notes: Vec<ClassPlacedNote> = Vec::new();
    if !d.notes.is_empty() {
        let mut nx = MARGIN;
        let ny = height - MARGIN + 24.0;
        let mut max_note_h = 0.0f32;
        for note in &d.notes {
            let lines: Vec<&str> = note.text.split('\n').collect();
            let w = (lines
                .iter()
                .map(|l| measure(l))
                .fold(0.0f32, f32::max)
                + 24.0)
                .clamp(110.0, 320.0);
            let h = lines.len() as f32 * 18.0 + 18.0;
            max_note_h = max_note_h.max(h);
            let anchor = note.class.as_ref().and_then(|c| {
                placed
                    .get(c)
                    .map(|&(x, y, w2, h2)| (x + w2 / 2.0, y + h2))
            });
            notes.push(ClassPlacedNote {
                text: note.text.clone(),
                x: nx,
                y: ny,
                w,
                h,
                anchor,
            });
            nx += w + 24.0;
        }
        width = width.max(nx - 24.0 + MARGIN);
        height = ny + max_note_h + MARGIN;
    }
    let nodes: Vec<ClassPlacedNode> = d
        .classes
        .iter()
        .map(|c| {
            let (x, y, w, h) = placed
                .get(&c.name)
                .copied()
                .unwrap_or((MARGIN, MARGIN, 110.0, 40.0));
            ClassPlacedNode {
                name: c.name.clone(),
                display_name: c.display_name(),
                link: c.link.clone(),
                members: c.members.clone(),
                is_interface: c.is_interface,
                is_abstract: c.is_abstract,
                annotations: c.annotations.clone(),
                x,
                y,
                w,
                h,
                style: c.style.clone(),
            }
        })
        .collect();
    let by_id: HashMap<&str, (f32, f32, f32, f32)> = placed
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let edges: Vec<ClassPlacedEdge> = d
        .relations
        .iter()
        .filter_map(|r| {
            let from = by_id.get(r.from.as_str())?;
            let to = by_id.get(r.to.as_str())?;
            Some(ClassPlacedEdge {
                from: r.from.clone(),
                to: r.to.clone(),
                label: r.label.clone(),
                kind: r.kind,
                points: box_edge_points_dir(*from, *to, d.direction),
                from_card: r.from_card.clone(),
                to_card: r.to_card.clone(),
                from_lollipop: r.from_lollipop,
                to_lollipop: r.to_lollipop,
            })
        })
        .collect();
    let mut layout = ClassLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        nodes,
        edges,
        namespaces: ns_boxes,
        notes,
        width,
        height,
    };
    if layout.title.is_some() {
        for n in &mut layout.nodes {
            n.y += 34.0;
        }
        for ns in &mut layout.namespaces {
            ns.y += 34.0;
        }
        for e in &mut layout.edges {
            for pt in &mut e.points {
                pt.1 += 34.0;
            }
        }
        layout.height += 34.0;
    }
    layout
}


// ---------------------------------------------------------------------------
// State layout
// ---------------------------------------------------------------------------

/// Lay out one level of a state diagram: the states whose parent
/// composite is `parent` (`None` = top level), in `dir`. Composite
/// states recurse with their own direction and become group boxes.
/// Returns placed boxes for every descendant state, the group boxes,
/// and the level's total size (including the usual MARGIN padding).
#[allow(clippy::too_many_arguments)]
fn layout_state_level(
    d: &StateDiagram,
    parent: Option<&str>,
    dir: FlowDir,
    parent_of: &HashMap<String, String>,
    base_sizes: &HashMap<String, (f32, f32)>,
    measure: &dyn Fn(&str) -> f32,
    depth: usize,
) -> (HashMap<String, (f32, f32, f32, f32)>, Vec<StatePlacedGroup>, f32, f32) {
    let items: Vec<&StateNode> = d
        .states
        .iter()
        .filter(|st| parent_of.get(&st.id).map(|p| p.as_str()) == parent)
        .collect();
    // Recurse into composites first so their box size is known.
    // inner: id -> (placed, groups, w, h)
    let mut inner: HashMap<
        String,
        (HashMap<String, (f32, f32, f32, f32)>, Vec<StatePlacedGroup>, f32, f32),
    > = HashMap::new();
    let mut sizes: Vec<(String, f32, f32)> = Vec::new();
    for st in &items {
        if depth < 8 {
            if let Some(comp) = d.composites.iter().find(|c| c.id == st.id) {
                let (placed, groups, w, h) = layout_state_level(
                    d,
                    Some(&comp.id),
                    comp.direction,
                    parent_of,
                    base_sizes,
                    measure,
                    depth + 1,
                );
                // Group box: inner content (minus its MARGIN padding)
                // plus side padding and a label header.
                let gw = (w - MARGIN * 2.0 + 32.0).max(measure(&comp.label) + 32.0);
                let gh = h - MARGIN * 2.0 + 30.0 + 14.0;
                sizes.push((st.id.clone(), gw, gh));
                inner.insert(st.id.clone(), (placed, groups, w, h));
                continue;
            }
        }
        let (w, h) = base_sizes.get(&st.id).copied().unwrap_or((70.0, 40.0));
        sizes.push((st.id.clone(), w, h));
    }
    let item_ids: std::collections::HashSet<&str> =
        items.iter().map(|st| st.id.as_str()).collect();
    let edge_pairs: Vec<(String, String)> = d
        .transitions
        .iter()
        .filter(|t| item_ids.contains(t.from.as_str()) && item_ids.contains(t.to.as_str()))
        .map(|t| (t.from.clone(), t.to.clone()))
        .collect();
    let (placed_level, width, height) = layout_boxes_dir(&sizes, &edge_pairs, dir);
    let mut placed: HashMap<String, (f32, f32, f32, f32)> = HashMap::new();
    let mut groups: Vec<StatePlacedGroup> = Vec::new();
    for st in &items {
        let Some(&(x, y, w, h)) = placed_level.get(&st.id) else {
            continue;
        };
        if let Some((inner_placed, inner_groups, _, _)) = inner.remove(&st.id) {
            let comp = d.composites.iter().find(|c| c.id == st.id).unwrap();
            let separators = if comp.regions > 1 {
                (1..comp.regions)
                    .map(|r| y + 30.0 + (h - 44.0) * r as f32 / comp.regions as f32)
                    .collect()
            } else {
                Vec::new()
            };
            groups.push(StatePlacedGroup {
                label: comp.label.clone(),
                x,
                y,
                w,
                h,
                separators,
            });
            // Inner coords start at MARGIN; shift into the group box
            // below its label header.
            let dx = x + 16.0 - MARGIN;
            let dy = y + 30.0 - MARGIN;
            for (id, (ix, iy, iw, ih)) in inner_placed {
                placed.insert(id, (ix + dx, iy + dy, iw, ih));
            }
            for g in inner_groups {
                groups.push(StatePlacedGroup {
                    x: g.x + dx,
                    y: g.y + dy,
                    separators: g.separators.iter().map(|sy| sy + dy).collect(),
                    ..g
                });
            }
            // The composite itself keeps a box (for edges to/from it)
            // but is drawn as the group, not a plain node.
            placed.insert(st.id.clone(), (x, y, w, h));
        } else {
            placed.insert(st.id.clone(), (x, y, w, h));
        }
    }
    (placed, groups, width, height)
}

pub fn layout_state(d: &StateDiagram, measure: &dyn Fn(&str) -> f32) -> StateLayout {
    let mut sizes: Vec<(String, f32, f32)> = Vec::new();
    for s in &d.states {
        if s.is_start {
            sizes.push((s.id.clone(), 18.0, 18.0));
        } else if s.is_end {
            sizes.push((s.id.clone(), 22.0, 22.0));
        } else if matches!(s.kind, StateKind::Fork | StateKind::Join) {
            sizes.push((s.id.clone(), 110.0, 14.0));
        } else if s.kind == StateKind::Choice {
            sizes.push((s.id.clone(), 44.0, 44.0));
        } else {
            let lines: Vec<&str> = s.label.split('\n').collect();
            let w = (lines
                .iter()
                .map(|l| measure(l))
                .fold(0.0f32, f32::max)
                + 32.0)
                .max(70.0);
            let h = (lines.len() as f32 * 18.0 + 22.0).max(40.0);
            sizes.push((s.id.clone(), w, h));
        }
    }
    let base_sizes: HashMap<String, (f32, f32)> =
        sizes.iter().map(|(id, w, h)| (id.clone(), (*w, *h))).collect();
    // Parent composite of each member state (first claim wins).
    let mut parent_of: HashMap<String, String> = HashMap::new();
    for comp in &d.composites {
        for m in &comp.members {
            parent_of.entry(m.clone()).or_insert_with(|| comp.id.clone());
        }
    }
    let (mut placed, mut groups, mut width, mut height) = layout_state_level(
        d,
        None,
        d.direction,
        &parent_of,
        &base_sizes,
        measure,
        0,
    );
    // Notes sit beside their state; shift the whole diagram right/down
    // if a left/top note would fall off the canvas, and grow the
    // canvas for right/bottom notes.
    let mut notes: Vec<StatePlacedNote> = Vec::new();
    for note in &d.notes {
        let Some(&(sx, sy, sw, sh)) = placed.get(&note.state) else {
            continue;
        };
        let lines: Vec<&str> = note.text.split('\n').collect();
        let w = (lines
            .iter()
            .map(|l| measure(l))
            .fold(0.0f32, f32::max)
            + 20.0)
            .clamp(80.0, 260.0);
        let h = lines.len() as f32 * 18.0 + 16.0;
        let cx = sx + sw / 2.0;
        let cy = sy + sh / 2.0;
        // `left` / `right` are relative to the flow direction (the
        // composite's own direction for member states): facing along
        // the flow, left is one hand and right the other. TD keeps
        // left=west/right=east; LR turns them to up/down, RL flips
        // that, and BT mirrors left/right.
        let dir = match parent_of.get(&note.state) {
            Some(parent) => d
                .composites
                .iter()
                .find(|c| &c.id == parent)
                .map(|c| c.direction)
                .unwrap_or(d.direction),
            None => d.direction,
        };
        #[derive(Clone, Copy)]
        enum NotePlace {
            West,
            East,
            North,
            South,
        }
        let place = match (dir, note.side) {
            (FlowDir::TD | FlowDir::TB, NoteSide::Left) => NotePlace::West,
            (FlowDir::TD | FlowDir::TB, NoteSide::Right) => NotePlace::East,
            (FlowDir::BT, NoteSide::Left) => NotePlace::East,
            (FlowDir::BT, NoteSide::Right) => NotePlace::West,
            (FlowDir::LR, NoteSide::Left) => NotePlace::North,
            (FlowDir::LR, NoteSide::Right) => NotePlace::South,
            (FlowDir::RL, NoteSide::Left) => NotePlace::South,
            (FlowDir::RL, NoteSide::Right) => NotePlace::North,
        };
        let (x, y, anchor) = match place {
            NotePlace::East => (sx + sw + 18.0, cy - h / 2.0, (sx + sw, cy)),
            NotePlace::West => (sx - 18.0 - w, cy - h / 2.0, (sx, cy)),
            NotePlace::North => (cx - w / 2.0, sy - 18.0 - h, (cx, sy)),
            NotePlace::South => (cx - w / 2.0, sy + sh + 18.0, (cx, sy + sh)),
        };
        notes.push(StatePlacedNote {
            text: note.text.clone(),
            x,
            y,
            w,
            h,
            anchor,
        });
    }
    // Collision pass: a note beside its state can land on a neighbour
    // box (dense/cyclic graphs) or on an earlier note; slide it down
    // below whatever it hits. The dashed anchor line still connects it.
    {
        let boxes: Vec<(f32, f32, f32, f32)> = placed.values().copied().collect();
        for i in 0..notes.len() {
            for _ in 0..64 {
                let (nx, ny, nw, nh) = (notes[i].x, notes[i].y, notes[i].w, notes[i].h);
                let hit = boxes
                    .iter()
                    .copied()
                    .chain(notes[..i].iter().map(|n| (n.x, n.y, n.w, n.h)))
                    .find(|&(bx, by, bw, bh)| {
                        nx < bx + bw + 2.0
                            && bx < nx + nw + 2.0
                            && ny < by + bh + 2.0
                            && by < ny + nh + 2.0
                    });
                match hit {
                    Some((_, by, _, bh)) => notes[i].y = by + bh + 6.0,
                    None => break,
                }
            }
        }
    }
    if !notes.is_empty() {
        let shift_x = (MARGIN - notes.iter().map(|n| n.x).fold(f32::MAX, f32::min)).max(0.0);
        let shift_y = (MARGIN - notes.iter().map(|n| n.y).fold(f32::MAX, f32::min)).max(0.0);
        if shift_x > 0.0 || shift_y > 0.0 {
            for v in placed.values_mut() {
                v.0 += shift_x;
                v.1 += shift_y;
            }
            for g in &mut groups {
                g.x += shift_x;
                g.y += shift_y;
                for sy in &mut g.separators {
                    *sy += shift_y;
                }
            }
            for n in &mut notes {
                n.x += shift_x;
                n.y += shift_y;
                n.anchor.0 += shift_x;
                n.anchor.1 += shift_y;
            }
            width += shift_x;
            height += shift_y;
        }
        for n in &notes {
            width = width.max(n.x + n.w + MARGIN);
            height = height.max(n.y + n.h + MARGIN);
        }
    }
    let composite_ids: std::collections::HashSet<&str> =
        d.composites.iter().map(|c| c.id.as_str()).collect();
    let nodes: Vec<StatePlacedNode> = d
        .states
        .iter()
        .filter(|s| !composite_ids.contains(s.id.as_str()))
        .map(|s| {
            let (x, y, w, h) = placed
                .get(&s.id)
                .copied()
                .unwrap_or((MARGIN, MARGIN, 70.0, 40.0));
            StatePlacedNode {
                id: s.id.clone(),
                label: s.label.clone(),
                is_start: s.is_start,
                is_end: s.is_end,
                kind: s.kind,
                x,
                y,
                w,
                h,
                style: s.style.clone(),
            }
        })
        .collect();
    let by_id: HashMap<&str, (f32, f32, f32, f32)> = placed
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    // Back edges (against the flow direction, e.g. the closing edge
    // of a cycle) and repeated edges route around the side with a
    // per-edge offset, so their polylines — and the labels drawn at
    // the middle segment — do not sit on top of the forward edge.
    let mut routed = 0usize;
    let mut seen_pairs: HashMap<(String, String), usize> = HashMap::new();
    let edges: Vec<StatePlacedEdge> = d
        .transitions
        .iter()
        .filter_map(|t| {
            let from = by_id.get(t.from.as_str())?;
            let to = by_id.get(t.to.as_str())?;
            // Edges inside one composite follow its direction;
            // everything else follows the top-level direction.
            let dir = match (parent_of.get(&t.from), parent_of.get(&t.to)) {
                (Some(a), Some(b)) if a == b => d
                    .composites
                    .iter()
                    .find(|c| &c.id == a)
                    .map(|c| c.direction)
                    .unwrap_or(d.direction),
                _ => d.direction,
            };
            let pair_count = {
                let e = seen_pairs
                    .entry((t.from.clone(), t.to.clone()))
                    .or_insert(0);
                let c = *e;
                *e += 1;
                c
            };
            let self_loop = t.from == t.to;
            let (fcx, fcy) = (from.0 + from.2 / 2.0, from.1 + from.3 / 2.0);
            let (tcx, tcy) = (to.0 + to.2 / 2.0, to.1 + to.3 / 2.0);
            let is_back = !self_loop
                && match dir {
                    FlowDir::TD | FlowDir::TB => tcy < fcy - 1.0,
                    FlowDir::BT => tcy > fcy + 1.0,
                    FlowDir::LR => tcx < fcx - 1.0,
                    FlowDir::RL => tcx > fcx + 1.0,
                };
            let points = if !self_loop && (is_back || pair_count > 0) {
                let offset = 44.0 + routed as f32 * 26.0;
                routed += 1;
                match dir {
                    FlowDir::TD | FlowDir::TB | FlowDir::BT => {
                        // Around the right side.
                        let rx = (from.0 + from.2).max(to.0 + to.2) + offset;
                        vec![
                            (from.0 + from.2, fcy),
                            (rx, fcy),
                            (rx, tcy),
                            (to.0 + to.2, tcy),
                        ]
                    }
                    FlowDir::LR | FlowDir::RL => {
                        // Around the bottom.
                        let by = (from.1 + from.3).max(to.1 + to.3) + offset;
                        vec![
                            (fcx, from.1 + from.3),
                            (fcx, by),
                            (tcx, by),
                            (tcx, to.1 + to.3),
                        ]
                    }
                }
            } else {
                box_edge_points_dir(*from, *to, dir)
            };
            Some(StatePlacedEdge {
                from: t.from.clone(),
                to: t.to.clone(),
                label: t.label.clone(),
                points,
            })
        })
        .collect();
    // Side-routed edges (and self-loops) can leave the box canvas;
    // grow it so routes and their labels stay inside.
    for e in &edges {
        for &(px, py) in &e.points {
            width = width.max(px + MARGIN);
            height = height.max(py + MARGIN);
        }
    }
    let mut layout = StateLayout {
        title: d.title.clone(),
        theme: d.theme.clone(),
        theme_vars: d.theme_vars.clone(),
        nodes,
        edges,
        notes,
        groups,
        width,
        height,
    };
    if layout.title.is_some() {
        for n in &mut layout.nodes {
            n.y += 34.0;
        }
        for g in &mut layout.groups {
            g.y += 34.0;
            for sy in &mut g.separators {
                *sy += 34.0;
            }
        }
        for note in &mut layout.notes {
            note.y += 34.0;
            note.anchor.1 += 34.0;
        }
        for e in &mut layout.edges {
            for pt in &mut e.points {
                pt.1 += 34.0;
            }
        }
        layout.height += 34.0;
    }
    layout
}

// ---------------------------------------------------------------------------
// SVG export (light palette: white background, grey strokes, black text)
// ---------------------------------------------------------------------------

fn fmt_num(v: f32) -> String {
    // One decimal is plenty for layout coordinates and keeps output stable.
    format!("{:.1}", v)
}

/// Split a label into display lines (`\n` or `<br/>`).
fn label_lines(label: &str) -> Vec<String> {
    label
        .replace("<br/>", "\n")
        .replace("<br>", "\n")
        .replace("<br />", "\n")
        .split('\n')
        .map(|l| l.trim().to_string())
        .collect()
}

/// `<text>` elements centred at (`cx`, `cy`) — `cy` is the vertical centre
/// of the whole (possibly multi-line) label.
fn centred_text(svg: &mut String, cx: f32, cy: f32, label: &str) {
    centred_text_color(svg, cx, cy, label, "#111111");
}

fn centred_text_color(svg: &mut String, cx: f32, cy: f32, label: &str, color: &str) {
    let lines = label_lines(label);
    let n = lines.len() as f32;
    for (i, line) in lines.iter().enumerate() {
        let ly = cy + (i as f32 - (n - 1.0) / 2.0) * 18.0 + 5.0;
        svg.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"15\" fill=\"{}\">{}</text>",
            fmt_num(cx),
            fmt_num(ly),
            escape_xml(color),
            escape_xml(line)
        ));
    }
}

fn svg_arrow_defs() -> &'static str {
    "<defs><marker id=\"arrow\" markerWidth=\"10\" markerHeight=\"10\" refX=\"9\" refY=\"5\" orient=\"auto-start-reverse\" markerUnits=\"strokeWidth\"><path d=\"M0,0 L10,5 L0,10 z\" fill=\"#555555\"/></marker><marker id=\"arrow-open\" markerWidth=\"10\" markerHeight=\"10\" refX=\"9\" refY=\"5\" orient=\"auto-start-reverse\" markerUnits=\"strokeWidth\"><path d=\"M0,0 L10,5 L0,10\" fill=\"none\" stroke=\"#555555\" stroke-width=\"1.5\"/></marker></defs>"
}

pub fn flowchart_to_svg(layout: &FlowLayout) -> String {
    let mut svg = String::new();
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">",
        fmt_num(layout.width),
        fmt_num(layout.height),
        fmt_num(layout.width),
        fmt_num(layout.height)
    ));
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    svg_title(&mut svg, layout.width, &layout.title);
    svg.push_str(svg_arrow_defs());
    // Subgraph containers behind everything.
    for g in &layout.groups {
        svg.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
            fmt_num(g.x),
            fmt_num(g.y),
            fmt_num(g.w),
            fmt_num(g.h),
            escape_xml(g.style.fill.as_deref().unwrap_or("#f7f7f7")),
            escape_xml(g.style.stroke.as_deref().unwrap_or("#bbbbbb")),
            fmt_num(g.style.stroke_width.unwrap_or(1.5))
        ));
        svg.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"14\" fill=\"#111111\">{}</text>",
            fmt_num(g.x + 10.0),
            fmt_num(g.y + 18.0),
            escape_xml(&g.title)
        ));
    }
    // Edges first so nodes draw over them.
    for e in &layout.edges {
        if e.points.len() < 2 || e.style == EdgeStyle::Invisible {
            continue;
        }
        let points: Vec<String> = e
            .points
            .iter()
            .map(|(x, y)| format!("{},{}", fmt_num(*x), fmt_num(*y)))
            .collect();
        let (default_w, default_dash) = match e.style {
            EdgeStyle::Solid | EdgeStyle::Invisible => (1.5f32, ""),
            EdgeStyle::Dashed => (1.5, " stroke-dasharray=\"6 4\""),
            EdgeStyle::Thick => (3.0, ""),
        };
        let stroke_w = fmt_num(e.link_style.stroke_width.unwrap_or(default_w));
        let dash_owned;
        let dash: &str = match &e.link_style.stroke_dasharray {
            Some(d) => {
                dash_owned = format!(" stroke-dasharray=\"{}\"", escape_xml(d));
                &dash_owned
            }
            None => default_dash,
        };
        let edge_stroke = e.link_style.stroke.as_deref().unwrap_or("#555555");
        let marker_end = if e.end_end == EdgeEnd::Arrow {
            " marker-end=\"url(#arrow)\""
        } else {
            ""
        };
        svg.push_str(&format!(
            "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"{}{}/>",
            points.join(" "),
            escape_xml(edge_stroke),
            stroke_w,
            dash,
            marker_end
        ));
        // Endpoint markers drawn explicitly (PDF subset has no
        // marker-start): arrow / circle / cross at either end.
        let draw_end = |svg: &mut String, end: EdgeEnd, tip: (f32, f32), dir: (f32, f32)| {
            match end {
                EdgeEnd::None | EdgeEnd::Arrow => {
                    if end == EdgeEnd::Arrow && dir != (0.0, 0.0) {
                        // Only the start arrow needs explicit drawing;
                        // the end arrow uses the marker above. The
                        // caller passes dir=(0,0) for the end.
                        let (dx, dy) = dir;
                        let len = (dx * dx + dy * dy).sqrt();
                        if len > 0.01 {
                            let (ux, uy) = (dx / len, dy / len);
                            let (nx, ny) = (-uy, ux);
                            let bx = tip.0 - ux * 10.0;
                            let by = tip.1 - uy * 10.0;
                            svg.push_str(&format!(
                                "<polygon points=\"{},{} {},{} {},{}\" fill=\"#555555\" stroke=\"#555555\" stroke-width=\"1\"/>",
                                fmt_num(tip.0),
                                fmt_num(tip.1),
                                fmt_num(bx + nx * 4.5),
                                fmt_num(by + ny * 4.5),
                                fmt_num(bx - nx * 4.5),
                                fmt_num(by - ny * 4.5)
                            ));
                        }
                    }
                }
                EdgeEnd::Circle => {
                    svg.push_str(&format!(
                        "<circle cx=\"{}\" cy=\"{}\" r=\"5\" fill=\"#ffffff\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                        fmt_num(tip.0),
                        fmt_num(tip.1)
                    ));
                }
                EdgeEnd::Cross => {
                    svg.push_str(&format!(
                        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#555555\" stroke-width=\"1.5\"/><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                        fmt_num(tip.0 - 5.0),
                        fmt_num(tip.1 - 5.0),
                        fmt_num(tip.0 + 5.0),
                        fmt_num(tip.1 + 5.0),
                        fmt_num(tip.0 - 5.0),
                        fmt_num(tip.1 + 5.0),
                        fmt_num(tip.0 + 5.0),
                        fmt_num(tip.1 - 5.0)
                    ));
                }
            }
        };
        let first = e.points[0];
        let second = e.points[1];
        draw_end(
            &mut svg,
            e.start_end,
            first,
            (first.0 - second.0, first.1 - second.1),
        );
        let last = *e.points.last().unwrap();
        if e.end_end != EdgeEnd::Arrow {
            draw_end(&mut svg, e.end_end, last, (0.0, 0.0));
        }
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let (lx, ly) = if e.points.len() == 4 {
                    (
                        (e.points[1].0 + e.points[2].0) / 2.0,
                        (e.points[1].1 + e.points[2].1) / 2.0,
                    )
                } else {
                    (
                        (e.points[0].0 + e.points[e.points.len() - 1].0) / 2.0,
                        (e.points[0].1 + e.points[e.points.len() - 1].1) / 2.0,
                    )
                };
                svg.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"15\" fill=\"#111111\" paint-order=\"stroke\" stroke=\"#ffffff\" stroke-width=\"3\">{}</text>",
                    fmt_num(lx),
                    fmt_num(ly - 6.0),
                    escape_xml(label)
                ));
            }
        }
    }
    // Nodes.
    for n in &layout.nodes {
        let cx = n.x + n.w / 2.0;
        let cy = n.y + n.h / 2.0;
        let node_fill = n.style.fill.as_deref().unwrap_or("#ffffff");
        let node_stroke = n.style.stroke.as_deref().unwrap_or("#888888");
        let node_sw = fmt_num(n.style.stroke_width.unwrap_or(1.5));
        let node_dash = match &n.style.stroke_dasharray {
            Some(d) => format!(" stroke-dasharray=\"{}\"", escape_xml(d)),
            None => String::new(),
        };
        let rect = |svg: &mut String, rx: f32| {
            svg.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/>",
                fmt_num(n.x),
                fmt_num(n.y),
                fmt_num(n.w),
                fmt_num(n.h),
                fmt_num(rx),
                escape_xml(node_fill),
                escape_xml(node_stroke),
                node_sw,
                node_dash
            ));
        };
        let polygon = |svg: &mut String, pts: &[(f32, f32)]| {
            let points: Vec<String> = pts
                .iter()
                .map(|(x, y)| format!("{},{}", fmt_num(*x), fmt_num(*y)))
                .collect();
            svg.push_str(&format!(
                "<polygon points=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/>",
                points.join(" "),
                escape_xml(node_fill),
                escape_xml(node_stroke),
                node_sw,
                node_dash
            ));
        };
        match n.shape {
            FlowShape::Rect => rect(&mut svg, 0.0),
            FlowShape::Round => rect(&mut svg, 10.0),
            FlowShape::Stadium => rect(&mut svg, n.h / 2.0),
            FlowShape::Diamond => polygon(
                &mut svg,
                &[
                    (cx, n.y),
                    (n.x + n.w, cy),
                    (cx, n.y + n.h),
                    (n.x, cy),
                ],
            ),
            FlowShape::Circle | FlowShape::DoubleCircle => {
                svg.push_str(&format!(
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    fmt_num(cx),
                    fmt_num(cy),
                    fmt_num(n.w / 2.0),
                    fmt_num(n.h / 2.0),
                    escape_xml(node_fill),
                    escape_xml(node_stroke),
                    node_sw
                ));
                if n.shape == FlowShape::DoubleCircle {
                    svg.push_str(&format!(
                        "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/>",
                        fmt_num(cx),
                        fmt_num(cy),
                        fmt_num((n.w / 2.0 - 5.0).max(1.0)),
                        fmt_num((n.h / 2.0 - 5.0).max(1.0)),
                        escape_xml(node_stroke),
                        node_sw
                    ));
                }
            }
            FlowShape::Subroutine => {
                rect(&mut svg, 0.0);
                svg.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    fmt_num(n.x + 6.0),
                    fmt_num(n.y),
                    fmt_num(n.w - 12.0),
                    fmt_num(n.h),
                    escape_xml(node_stroke),
                    node_sw
                ));
            }
            FlowShape::Parallelogram => {
                let k = 12.0f32.min(n.w / 3.0);
                polygon(
                    &mut svg,
                    &[
                        (n.x + k, n.y),
                        (n.x + n.w, n.y),
                        (n.x + n.w - k, n.y + n.h),
                        (n.x, n.y + n.h),
                    ],
                );
            }
            FlowShape::Trapezoid => {
                let k = 14.0f32.min(n.w / 3.0);
                polygon(
                    &mut svg,
                    &[
                        (n.x + k, n.y),
                        (n.x + n.w - k, n.y),
                        (n.x + n.w, n.y + n.h),
                        (n.x, n.y + n.h),
                    ],
                );
            }
            FlowShape::Hexagon => {
                let k = 16.0f32.min(n.w / 3.0);
                polygon(
                    &mut svg,
                    &[
                        (n.x + k, n.y),
                        (n.x + n.w - k, n.y),
                        (n.x + n.w, cy),
                        (n.x + n.w - k, n.y + n.h),
                        (n.x + k, n.y + n.h),
                        (n.x, cy),
                    ],
                );
            }
            FlowShape::Flag => {
                let k = 12.0f32.min(n.w / 3.0);
                polygon(
                    &mut svg,
                    &[
                        (n.x, n.y),
                        (n.x + n.w, n.y),
                        (n.x + n.w - k, cy),
                        (n.x + n.w, n.y + n.h),
                        (n.x, n.y + n.h),
                    ],
                );
            }
            FlowShape::Cylinder => {
                rect(&mut svg, 0.0);
                svg.push_str(&format!(
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
                    fmt_num(cx),
                    fmt_num(n.y + 8.0),
                    fmt_num(n.w / 2.0),
                    escape_xml(node_fill),
                    escape_xml(node_stroke),
                    node_sw
                ));
            }
        }
        centred_text_color(
            &mut svg,
            cx,
            cy,
            &n.label,
            n.style.color.as_deref().unwrap_or("#111111"),
        );
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}


pub fn sequence_to_svg(layout: &SeqLayout) -> String {
    let mut svg = String::new();
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">",
        fmt_num(layout.width),
        fmt_num(layout.height),
        fmt_num(layout.width),
        fmt_num(layout.height)
    ));
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    svg_title(&mut svg, layout.width, &layout.title);
    svg.push_str(svg_arrow_defs());

    let px = |i: usize| -> f32 {
        layout.participants.get(i).map(|p| p.x).unwrap_or(MARGIN)
    };
    let part_y = layout.participants.first().map(|p| p.y).unwrap_or(MARGIN);
    let part_h = layout.participants.first().map(|p| p.h).unwrap_or(65.0);
    let lifeline_top = part_y + part_h;
    let lifeline_bottom = layout.bottom_y.max(lifeline_top);

    // Participant grouping boxes behind everything else.
    for b in &layout.boxes {
        let fill = b.color.as_deref().unwrap_or("#f4f4f5");
        svg.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
            fmt_num(b.x),
            fmt_num(part_y - 24.0),
            fmt_num(b.w),
            fmt_num(lifeline_bottom - part_y + 24.0),
            escape_xml(fill)
        ));
        if !b.label.is_empty() {
            svg.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"14\" fill=\"#111111\">{}</text>",
                fmt_num(b.x + b.w / 2.0),
                fmt_num(part_y - 8.0),
                escape_xml(&b.label)
            ));
        }
    }

    // Loop / alt frames (paired from the flat rows).
    struct Frame {
        y0: f32,
        y1: f32,
        label: String,
        kind: String,
        fill: Option<String>,
        else_ys: Vec<(f32, String)>,
    }
    let mut frames: Vec<Frame> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    for row in &layout.rows {
        match row {
            SeqRow::LoopStart {
                y,
                kind,
                label,
                fill,
            } => stack.push(Frame {
                y0: *y,
                y1: *y,
                label: label.clone(),
                kind: kind.clone(),
                fill: fill.clone(),
                else_ys: Vec::new(),
            }),
            SeqRow::LoopEnd { y } => {
                if let Some(mut f) = stack.pop() {
                    f.y1 = *y;
                    frames.push(f);
                }
            }
            SeqRow::AltStart { y, kind, label } => stack.push(Frame {
                y0: *y,
                y1: *y,
                label: label.clone(),
                kind: kind.clone(),
                fill: None,
                else_ys: Vec::new(),
            }),
            SeqRow::AltElse { y, label } => {
                if let Some(f) = stack.last_mut() {
                    f.else_ys.push((*y, label.clone()));
                }
            }
            SeqRow::AltEnd { y } => {
                if let Some(mut f) = stack.pop() {
                    f.y1 = *y;
                    frames.push(f);
                }
            }
            _ => {}
        }
    }
    // Unclosed frames run to the bottom.
    for mut f in stack {
        f.y1 = lifeline_bottom;
        frames.push(f);
    }
    for f in &frames {
        let top = f.y0 - 4.0;
        let bottom = f.y1 + 8.0;
        // Lighten the rect colour towards white (the PDF SVG
        // subset ignores fill-opacity, so bake the tint in).
        let fill_owned;
        let fill = match f.fill.as_deref() {
            Some(hex) if hex.len() == 7 => {
                let parse = |i: usize| {
                    u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255) as f32
                };
                let tint = |v: f32| (v + (255.0 - v) * 0.65) as u8;
                fill_owned = format!(
                    "#{:02x}{:02x}{:02x}",
                    tint(parse(1)),
                    tint(parse(3)),
                    tint(parse(5))
                );
                fill_owned.as_str()
            }
            other => other.unwrap_or("none"),
        };
        svg.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
            fmt_num(8.0),
            fmt_num(top),
            fmt_num(layout.width - 16.0),
            fmt_num((bottom - top).max(10.0)),
            fill
        ));
        if f.kind != "rect" {
            svg.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"15\" fill=\"#111111\">{} {}</text>",
                fmt_num(16.0),
                fmt_num(top + 18.0),
                escape_xml(&f.kind),
                escape_xml(&f.label)
            ));
        }
        for (ey, elabel) in &f.else_ys {
            let branch_word = match f.kind.as_str() {
                "par" => "and",
                "critical" => "option",
                _ => "else",
            };
            svg.push_str(&format!(
                "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#888888\" stroke-width=\"1\" stroke-dasharray=\"4 3\"/><text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"15\" fill=\"#111111\">{} {}</text>",
                fmt_num(8.0),
                fmt_num(*ey),
                fmt_num(layout.width - 8.0),
                fmt_num(*ey),
                fmt_num(16.0),
                fmt_num(*ey - 6.0),
                branch_word,
                escape_xml(elabel)
            ));
        }
    }

    // Lifelines.
    for p in &layout.participants {
        svg.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#aaaaaa\" stroke-width=\"1\"/>",
            fmt_num(p.x),
            fmt_num(lifeline_top),
            fmt_num(p.x),
            fmt_num(lifeline_bottom)
        ));
    }
    // Activation bars.
    for row in &layout.rows {
        if let SeqRow::Activate {
            participant,
            y_start,
            y_end,
        } = row
        {
            let x = px(*participant);
            if y_end > y_start {
                svg.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"{}\" fill=\"#e5e7eb\" stroke=\"#9ca3af\" stroke-width=\"1\"/>",
                    fmt_num(x - 5.0),
                    fmt_num(*y_start),
                    fmt_num(y_end - y_start)
                ));
            }
        }
    }
    // Messages and notes.
    for row in &layout.rows {
        match row {
            SeqRow::Message {
                from,
                to,
                y,
                text,
                kind,
            } => {
                let fx = px(*from);
                let tx = px(*to);
                let dashed = matches!(
                    kind,
                    SeqMessageKind::Dashed
                        | SeqMessageKind::DashedArrow
                        | SeqMessageKind::BidirectionalDashed
                );
                let dash = if dashed { " stroke-dasharray=\"6 4\"" } else { "" };
                if from == to {
                    // Self-message: small loop to the right.
                    svg.push_str(&format!(
                        "<polyline points=\"{},{} {},{} {},{} {},{}\" fill=\"none\" stroke=\"#555555\" stroke-width=\"1.5\"{} marker-end=\"url(#arrow)\"/>",
                        fmt_num(fx), fmt_num(*y),
                        fmt_num(fx + 40.0), fmt_num(*y),
                        fmt_num(fx + 40.0), fmt_num(*y + 18.0),
                        fmt_num(fx), fmt_num(*y + 18.0),
                        dash
                    ));
                    if !text.is_empty() {
                        svg.push_str(&format!(
                            "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"15\" fill=\"#111111\">{}</text>",
                            fmt_num(fx + 46.0),
                            fmt_num(*y + 12.0),
                            escape_xml(text)
                        ));
                    }
                } else {
                    let marker = match kind {
                        SeqMessageKind::Solid | SeqMessageKind::Dashed => "",
                        SeqMessageKind::SolidArrow
                        | SeqMessageKind::DashedArrow
                        | SeqMessageKind::BidirectionalSolid
                        | SeqMessageKind::BidirectionalDashed => {
                            " marker-end=\"url(#arrow)\""
                        }
                        SeqMessageKind::Cross => "",
                        SeqMessageKind::OpenArrow => " marker-end=\"url(#arrow-open)\"",
                    };
                    svg.push_str(&format!(
                        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#555555\" stroke-width=\"1.5\"{}{}/>",
                        fmt_num(fx),
                        fmt_num(*y),
                        fmt_num(tx),
                        fmt_num(*y),
                        dash,
                        marker
                    ));
                    if matches!(kind, SeqMessageKind::Cross) {
                        // An X at the arrow end.
                        svg.push_str(&format!(
                            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#555555\" stroke-width=\"1.5\"/><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                            fmt_num(tx - 5.0), fmt_num(*y - 5.0),
                            fmt_num(tx + 5.0), fmt_num(*y + 5.0),
                            fmt_num(tx - 5.0), fmt_num(*y + 5.0),
                            fmt_num(tx + 5.0), fmt_num(*y - 5.0)
                        ));
                    }
                    if !text.is_empty() {
                        svg.push_str(&format!(
                            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"15\" fill=\"#111111\" paint-order=\"stroke\" stroke=\"#ffffff\" stroke-width=\"3\">{}</text>",
                            fmt_num((fx + tx) / 2.0),
                            fmt_num(*y - 6.0),
                            escape_xml(text)
                        ));
                    }
                }
            }
            SeqRow::Note {
                from,
                to,
                y,
                h,
                text,
            } => {
                let (nx, nw) = if from == to {
                    let w = (text.chars().count() as f32 * 8.0 + 20.0).max(80.0);
                    (px(*from) - w / 2.0, w)
                } else {
                    let a = px(*from);
                    let b = px(*to);
                    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                    (lo - 20.0, hi - lo + 40.0)
                };
                svg.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fffde7\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
                    fmt_num(nx),
                    fmt_num(*y),
                    fmt_num(nw),
                    fmt_num(*h)
                ));
                centred_text(&mut svg, nx + nw / 2.0, *y + *h / 2.0, text);
            }
            _ => {}
        }
    }
    // Bidirectional start arrowheads and create/destroy marks.
    for row in &layout.rows {
        match row {
            SeqRow::Message {
                from,
                to,
                y,
                kind,
                ..
            } if matches!(
                kind,
                SeqMessageKind::BidirectionalSolid | SeqMessageKind::BidirectionalDashed
            ) && from != to =>
            {
                let fx = px(*from);
                let tx = px(*to);
                let d = if tx > fx { 1.0 } else { -1.0 };
                svg.push_str(&format!(
                    "<polygon points=\"{},{} {},{} {},{}\" fill=\"#555555\" stroke=\"#555555\" stroke-width=\"1\"/>",
                    fmt_num(fx),
                    fmt_num(*y),
                    fmt_num(fx + 10.0 * d),
                    fmt_num(*y - 4.5),
                    fmt_num(fx + 10.0 * d),
                    fmt_num(*y + 4.5)
                ));
            }
            SeqRow::Destroy { participant, y } => {
                let x = px(*participant);
                svg.push_str(&format!(
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#c0392b\" stroke-width=\"2\"/><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#c0392b\" stroke-width=\"2\"/>",
                    fmt_num(x - 7.0),
                    fmt_num(*y - 7.0),
                    fmt_num(x + 7.0),
                    fmt_num(*y + 7.0),
                    fmt_num(x - 7.0),
                    fmt_num(*y + 7.0),
                    fmt_num(x + 7.0),
                    fmt_num(*y - 7.0)
                ));
            }
            SeqRow::Create { participant, y } => {
                let x = px(*participant);
                svg.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"5\" fill=\"#ffffff\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                    fmt_num(x),
                    fmt_num(*y)
                ));
            }
            _ => {}
        }
    }
    // Participant boxes on top, repeated at the bottom of the
    // lifelines (database = cylinder, queue = box with side
    // rails, actor = plain box).
    for p in &layout.participants {
        for top_y in [p.y, layout.bottom_y] {
            let w = p.w;
            match p.kind {
                ParticipantKind::Database => {
                    svg.push_str(&format!(
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#ffffff\" stroke=\"#888888\" stroke-width=\"1.5\"/><ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"6\" fill=\"#ffffff\" stroke=\"#888888\" stroke-width=\"1.5\"/><ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"6\" fill=\"none\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
                        fmt_num(p.x - w / 2.0), fmt_num(top_y + 6.0), fmt_num(w), fmt_num(p.h - 12.0),
                        fmt_num(p.x), fmt_num(top_y + 6.0), fmt_num(w / 2.0),
                        fmt_num(p.x), fmt_num(top_y + p.h - 6.0), fmt_num(w / 2.0)
                    ));
                }
                ParticipantKind::Queue => {
                    svg.push_str(&format!(
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#ffffff\" stroke=\"#888888\" stroke-width=\"1.5\"/><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#888888\" stroke-width=\"1.5\"/><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
                        fmt_num(p.x - w / 2.0), fmt_num(top_y), fmt_num(w), fmt_num(p.h),
                        fmt_num(p.x - w / 2.0 + 8.0), fmt_num(top_y), fmt_num(p.x - w / 2.0 + 8.0), fmt_num(top_y + p.h),
                        fmt_num(p.x + w / 2.0 - 8.0), fmt_num(top_y), fmt_num(p.x + w / 2.0 - 8.0), fmt_num(top_y + p.h)
                    ));
                }
                _ => {
                    svg.push_str(&format!(
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#ffffff\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
                        fmt_num(p.x - w / 2.0),
                        fmt_num(top_y),
                        fmt_num(w),
                        fmt_num(p.h)
                    ));
                }
            }
            centred_text(&mut svg, p.x, top_y + p.h / 2.0, &p.label);
        }
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}

// ---------------------------------------------------------------------------
// SVG export for gantt / pie / class / state.
//
// Contract (shared with the PDF exporter): only these elements are used —
// `<rect>`, `<line>`, `<circle>`, `<ellipse>`, `<path>` (M/L/Q/H/V),
// `<polygon>`, `<text>` — with plain geometric attributes plus
// fill/stroke/stroke-width/font-size/text-anchor. No `<defs>`, `<marker>`,
// `<polyline>`, CSS classes, `<style>`, or `stroke-dasharray` (dashed
// lines are emitted as repeated short `<line>` segments).
// ---------------------------------------------------------------------------

fn svg_open(width: f32, height: f32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">",
        fmt_num(width),
        fmt_num(height),
        fmt_num(width),
        fmt_num(height)
    )
}

fn svg_text(svg: &mut String, x: f32, y: f32, anchor: &str, size: f32, text: &str) {
    svg.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-size=\"{}\" fill=\"#111111\">{}</text>",
        fmt_num(x),
        fmt_num(y),
        anchor,
        fmt_num(size),
        escape_xml(text)
    ));
}

fn svg_rect(
    svg: &mut String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: &str,
    stroke: &str,
    stroke_w: f32,
) {
    svg.push_str(&format!(
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
        fmt_num(x),
        fmt_num(y),
        fmt_num(w),
        fmt_num(h),
        fill,
        stroke,
        fmt_num(stroke_w)
    ));
}

fn svg_line(svg: &mut String, x1: f32, y1: f32, x2: f32, y2: f32, stroke: &str, width: f32) {
    svg.push_str(&format!(
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
        fmt_num(x1),
        fmt_num(y1),
        fmt_num(x2),
        fmt_num(y2),
        stroke,
        fmt_num(width)
    ));
}

/// A dashed line drawn as repeated short `<line>` segments (dash 6, gap 4).
fn svg_dashed_line(svg: &mut String, x1: f32, y1: f32, x2: f32, y2: f32, stroke: &str, width: f32) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 {
        return;
    }
    let mut t = 0.0f32;
    while t < len {
        let e = (t + 6.0).min(len);
        svg_line(
            svg,
            x1 + dx * t / len,
            y1 + dy * t / len,
            x1 + dx * e / len,
            y1 + dy * e / len,
            stroke,
            width,
        );
        t = e + 4.0;
    }
}

/// Consecutive segments of a polyline, dashed when asked.
fn svg_segments(svg: &mut String, points: &[(f32, f32)], stroke: &str, width: f32, dashed: bool) {
    for w in points.windows(2) {
        if dashed {
            svg_dashed_line(svg, w[0].0, w[0].1, w[1].0, w[1].1, stroke, width);
        } else {
            svg_line(svg, w[0].0, w[0].1, w[1].0, w[1].1, stroke, width);
        }
    }
}

/// A filled/stroked triangle whose tip is `tip` and which points along
/// unit direction `dir`.
fn svg_triangle(
    svg: &mut String,
    tip: (f32, f32),
    dir: (f32, f32),
    len: f32,
    half_w: f32,
    fill: &str,
    stroke: &str,
) {
    let (dx, dy) = dir;
    let (px, py) = (-dy, dx);
    let bx = tip.0 - dx * len;
    let by = tip.1 - dy * len;
    svg.push_str(&format!(
        "<polygon points=\"{},{} {},{} {},{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.5\"/>",
        fmt_num(tip.0),
        fmt_num(tip.1),
        fmt_num(bx + px * half_w),
        fmt_num(by + py * half_w),
        fmt_num(bx - px * half_w),
        fmt_num(by - py * half_w),
        fill,
        stroke
    ));
}

/// A diamond whose leading tip is `tip` and which extends along `dir`.
fn svg_diamond(
    svg: &mut String,
    tip: (f32, f32),
    dir: (f32, f32),
    len: f32,
    half_w: f32,
    fill: &str,
    stroke: &str,
) {
    let (dx, dy) = dir;
    let (px, py) = (-dy, dx);
    let mx = tip.0 - dx * len / 2.0;
    let my = tip.1 - dy * len / 2.0;
    let bx = tip.0 - dx * len;
    let by = tip.1 - dy * len;
    svg.push_str(&format!(
        "<polygon points=\"{},{} {},{} {},{} {},{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.5\"/>",
        fmt_num(tip.0),
        fmt_num(tip.1),
        fmt_num(mx + px * half_w),
        fmt_num(my + py * half_w),
        fmt_num(bx),
        fmt_num(by),
        fmt_num(mx - px * half_w),
        fmt_num(my - py * half_w),
        fill,
        stroke
    ));
}

/// Unit direction of the last segment of `points` (from previous point to
/// the last point), or `None` when the polyline is degenerate.
fn end_dir(points: &[(f32, f32)]) -> Option<(f32, f32)> {
    let n = points.len();
    if n < 2 {
        return None;
    }
    let (x1, y1) = points[n - 2];
    let (x2, y2) = points[n - 1];
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.01 {
        return None;
    }
    Some((dx / len, dy / len))
}

/// Unit direction of the first segment, pointing *out of* the polyline
/// (from the second point back to the first).
fn start_dir(points: &[(f32, f32)]) -> Option<(f32, f32)> {
    if points.len() < 2 {
        return None;
    }
    let (x1, y1) = points[0];
    let (x2, y2) = points[1];
    let (dx, dy) = (x1 - x2, y1 - y2);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.01 {
        return None;
    }
    Some((dx / len, dy / len))
}

fn gantt_bar_colors(status: GanttStatus) -> (&'static str, &'static str) {
    match status {
        GanttStatus::Normal => ("#8fb8dd", "#4e79a7"),
        GanttStatus::Active => ("#7fb3d5", "#2e86c1"),
        GanttStatus::Done => ("#a9dfbf", "#229954"),
        GanttStatus::Crit => ("#f5b7b1", "#c0392b"),
        GanttStatus::Milestone => ("#f5b7b1", "#c0392b"),
        GanttStatus::Vert => ("#f5b7b1", "#c0392b"),
    }
}

pub fn gantt_to_svg(layout: &GanttLayout) -> String {
    let mut svg = svg_open(layout.width, layout.height);
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    if let Some(title) = &layout.title {
        if !title.is_empty() {
            svg_text(&mut svg, layout.width / 2.0, 24.0, "middle", 16.0, title);
        }
    }
    let axis_bottom = layout.axis_y + 24.0;
    let content_bottom = layout.height - MARGIN;
    // Axis line and gridlines.
    svg_line(
        &mut svg,
        MARGIN + layout.label_w,
        axis_bottom,
        layout.width - MARGIN,
        axis_bottom,
        "#888888",
        1.0,
    );
    for (x, label) in &layout.ticks {
        svg_line(
            &mut svg,
            *x,
            axis_bottom,
            *x,
            content_bottom,
            "#eeeeee",
            1.0,
        );
        svg_text(&mut svg, *x, layout.axis_y + 16.0, "middle", 12.0, label);
    }
    // Excluded bands shade the chart area behind the bars.
    for (x, w) in &layout.excluded_bands {
        svg.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#f0f0f0\"/>",
            fmt_num(*x),
            fmt_num(axis_bottom),
            fmt_num(*w),
            fmt_num(content_bottom - axis_bottom)
        ));
    }
    for row in &layout.rows {
        match row {
            GanttRow::Section { label, y } => {
                svg_text(&mut svg, MARGIN, *y + 17.0, "start", 14.0, label);
                svg_line(
                    &mut svg,
                    MARGIN,
                    *y + 22.0,
                    layout.width - MARGIN,
                    *y + 22.0,
                    "#dddddd",
                    1.0,
                );
            }
            GanttRow::Task {
                label,
                x,
                y,
                w,
                status,
            } => {
                svg_text(&mut svg, MARGIN, *y + 20.0, "start", 13.0, label);
                let (fill, stroke) = gantt_bar_colors(*status);
                if *status == GanttStatus::Milestone {
                    let cx = *x;
                    let cy = *y + GANTT_ROW_H / 2.0;
                    svg.push_str(&format!(
                        "<polygon points=\"{},{} {},{} {},{} {},{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.5\"/>",
                        fmt_num(cx), fmt_num(cy - 8.0),
                        fmt_num(cx + 8.0), fmt_num(cy),
                        fmt_num(cx), fmt_num(cy + 8.0),
                        fmt_num(cx - 8.0), fmt_num(cy),
                        fill, stroke
                    ));
                } else {
                    svg_rect(
                        &mut svg,
                        *x,
                        *y + (GANTT_ROW_H - GANTT_BAR_H) / 2.0,
                        *w,
                        GANTT_BAR_H,
                        fill,
                        stroke,
                        1.5,
                    );
                }
            }
        }
    }
    for (x, label) in &layout.verts {
        svg_line(&mut svg, *x, axis_bottom, *x, content_bottom, "#c0392b", 2.0);
        svg_text(&mut svg, *x + 4.0, axis_bottom + 14.0, "start", 12.0, label);
    }
    if let Some(x) = layout.today_x {
        let color = layout.today_color.as_deref().unwrap_or("#e15759");
        svg_line(&mut svg, x, axis_bottom, x, content_bottom, color, 2.0);
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}

pub fn pie_to_svg(layout: &PieLayout) -> String {
    let mut svg = svg_open(layout.width, layout.height);
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    if let Some(title) = &layout.title {
        if !title.is_empty() {
            svg_text(&mut svg, layout.width / 2.0, 24.0, "middle", 16.0, title);
        }
    }
    // Slices as polygons: centre + points along the arc. Angles are
    // measured clockwise from 12 o'clock.
    for s in &layout.slices {
        let sweep = s.end - s.start;
        let steps = ((sweep.to_degrees() / 4.0).ceil() as usize).max(2);
        let mut pts: Vec<String> = vec![format!(
            "{},{}",
            fmt_num(layout.cx),
            fmt_num(layout.cy)
        )];
        for i in 0..=steps {
            let a = s.start + sweep * (i as f32) / (steps as f32);
            pts.push(format!(
                "{},{}",
                fmt_num(layout.cx + layout.r * a.sin()),
                fmt_num(layout.cy - layout.r * a.cos())
            ));
        }
        svg.push_str(&format!(
            "<polygon points=\"{}\" fill=\"{}\" stroke=\"#ffffff\" stroke-width=\"1\"/>",
            pts.join(" "),
            s.color
        ));
    }
    // Legend.
    let legend_x = layout.cx + layout.r + 30.0;
    let mut ly = layout.cy - layout.r + 6.0;
    for s in &layout.slices {
        let pct = s.fraction * 100.0;
        let text = if layout.show_data {
            format!("{}: {} ({:.0}%)", s.label, fmt_value(s.value), pct)
        } else {
            format!("{} ({:.0}%)", s.label, pct)
        };
        svg_rect(&mut svg, legend_x, ly, 12.0, 12.0, s.color, "#888888", 1.0);
        svg_text(&mut svg, legend_x + 18.0, ly + 11.0, "start", 13.0, &text);
        ly += 22.0;
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}

pub fn class_to_svg(layout: &ClassLayout) -> String {
    let mut svg = svg_open(layout.width, layout.height);
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    svg_title(&mut svg, layout.width, &layout.title);
    // Namespace group boxes behind everything.
    for ns in &layout.namespaces {
        svg_rect(&mut svg, ns.x, ns.y, ns.w, ns.h, "#f7f7f7", "#bbbbbb", 1.0);
        svg_text(&mut svg, ns.x + 10.0, ns.y + 17.0, "start", 13.0, &ns.name);
    }
    // Edges first so boxes draw over them.
    for e in &layout.edges {
        if e.points.len() < 2 {
            continue;
        }
        let dashed = matches!(
            e.kind,
            ClassRelKind::Realization | ClassRelKind::Dependency
        );
        svg_segments(&mut svg, &e.points, "#555555", 1.5, dashed);
        // Markers: inheritance / realisation triangles and composition /
        // aggregation diamonds sit at the `from` end; arrows at the `to` end.
        match e.kind {
            ClassRelKind::Inheritance | ClassRelKind::Realization => {
                if let Some(d) = start_dir(&e.points) {
                    svg_triangle(
                        &mut svg,
                        e.points[0],
                        d,
                        14.0,
                        7.0,
                        "#ffffff",
                        "#555555",
                    );
                }
            }
            ClassRelKind::Composition => {
                if let Some(d) = start_dir(&e.points) {
                    svg_diamond(&mut svg, e.points[0], d, 14.0, 5.0, "#555555", "#555555");
                }
            }
            ClassRelKind::Aggregation => {
                if let Some(d) = start_dir(&e.points) {
                    svg_diamond(&mut svg, e.points[0], d, 14.0, 5.0, "#ffffff", "#555555");
                }
            }
            ClassRelKind::Association | ClassRelKind::Dependency => {
                if let Some(d) = end_dir(&e.points) {
                    let last = *e.points.last().unwrap();
                    svg_triangle(&mut svg, last, d, 10.0, 5.0, "#555555", "#555555");
                }
            }
            ClassRelKind::Link => {}
        }
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let (lx, ly) = if e.points.len() == 4 {
                    (
                        (e.points[1].0 + e.points[2].0) / 2.0,
                        (e.points[1].1 + e.points[2].1) / 2.0,
                    )
                } else {
                    (
                        (e.points[0].0 + e.points[e.points.len() - 1].0) / 2.0,
                        (e.points[0].1 + e.points[e.points.len() - 1].1) / 2.0,
                    )
                };
                svg_text(&mut svg, lx, ly - 6.0, "middle", 13.0, label);
            }
        }
        // Cardinality labels near each end + lollipop circles.
        if e.points.len() >= 2 {
            let first = e.points[0];
            let second = e.points[1];
            let last = *e.points.last().unwrap();
            let prev = e.points[e.points.len() - 2];
            let near = |a: (f32, f32), b: (f32, f32)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                (a.0 + dx / len * 18.0, a.1 + dy / len * 18.0 - 6.0)
            };
            if let Some(card) = &e.from_card {
                let (x, y) = near(first, second);
                svg_text(&mut svg, x, y, "middle", 13.0, card);
            }
            if let Some(card) = &e.to_card {
                let (x, y) = near(last, prev);
                svg_text(&mut svg, x, y, "middle", 13.0, card);
            }
            if e.from_lollipop {
                let (x, y) = near(first, second);
                svg.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"7\" fill=\"#ffffff\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                    fmt_num(x),
                    fmt_num(y + 6.0)
                ));
            }
            if e.to_lollipop {
                let (x, y) = near(last, prev);
                svg.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"7\" fill=\"#ffffff\" stroke=\"#555555\" stroke-width=\"1.5\"/>",
                    fmt_num(x),
                    fmt_num(y + 6.0)
                ));
            }
        }
    }
    for n in &layout.nodes {
        svg_rect(
            &mut svg,
            n.x,
            n.y,
            n.w,
            n.h,
            n.style.fill.as_deref().unwrap_or("#ffffff"),
            n.style.stroke.as_deref().unwrap_or("#888888"),
            n.style.stroke_width.unwrap_or(1.5),
        );
        let stereos: Vec<String> = if !n.annotations.is_empty() {
            n.annotations.iter().map(|a| format!("<<{}>>", a)).collect()
        } else if n.is_interface {
            vec!["<<interface>>".to_string()]
        } else if n.is_abstract {
            vec!["<<abstract>>".to_string()]
        } else {
            Vec::new()
        };
        let name_y = n.y + 19.0 + stereos.len() as f32 * 19.0;
        for (i, s) in stereos.iter().enumerate() {
            svg_text(
                &mut svg,
                n.x + n.w / 2.0,
                n.y + 15.0 + i as f32 * 19.0,
                "middle",
                12.0,
                s,
            );
        }
        svg_text(&mut svg, n.x + n.w / 2.0, name_y, "middle", 14.0, &n.display_name);
        if n.link.is_some() {
            // `click`/`link` target: underline the class name.
            let uw = (n.display_name.chars().count() as f32 * 8.0).min(n.w - 16.0);
            svg_line(
                &mut svg,
                n.x + n.w / 2.0 - uw / 2.0,
                name_y + 4.0,
                n.x + n.w / 2.0 + uw / 2.0,
                name_y + 4.0,
                "#4e79a7",
                1.5,
            );
        }
        let name_h = 28.0 + stereos.len() as f32 * 19.0;
        svg_line(
            &mut svg,
            n.x,
            n.y + name_h,
            n.x + n.w,
            n.y + name_h,
            "#888888",
            1.0,
        );
        for (i, m) in n.members.iter().enumerate() {
            let text = format!("{} {}", m.visibility, m.text);
            svg_text(
                &mut svg,
                n.x + 12.0,
                n.y + name_h + 13.0 + i as f32 * 19.0,
                "start",
                13.0,
                &text,
            );
        }
    }
    for note in &layout.notes {
        if let Some((ax, ay)) = note.anchor {
            svg_segments(
                &mut svg,
                &[(note.x + note.w / 2.0, note.y), (ax, ay)],
                "#999999",
                1.0,
                true,
            );
        }
        svg_rect(&mut svg, note.x, note.y, note.w, note.h, "#fff8dc", "#bbbbbb", 1.0);
        for (i, line) in note.text.split('\n').enumerate() {
            svg_text(
                &mut svg,
                note.x + note.w / 2.0,
                note.y + 20.0 + i as f32 * 18.0,
                "middle",
                13.0,
                line,
            );
        }
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}

pub fn state_to_svg(layout: &StateLayout) -> String {
    let mut svg = svg_open(layout.width, layout.height);
    svg.push_str("<rect x=\"0\" y=\"0\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    svg_title(&mut svg, layout.width, &layout.title);
    for g in &layout.groups {
        svg_rect(&mut svg, g.x, g.y, g.w, g.h, "#f4f4f5", "#888888", 1.5);
        svg_text(&mut svg, g.x + 12.0, g.y + 20.0, "start", 14.0, &g.label);
        for sy in &g.separators {
            svg_segments(&mut svg, &[(g.x, *sy), (g.x + g.w, *sy)], "#888888", 1.0, true);
        }
    }
    for e in &layout.edges {
        if e.points.len() < 2 {
            continue;
        }
        svg_segments(&mut svg, &e.points, "#555555", 1.5, false);
        if let Some(d) = end_dir(&e.points) {
            let last = *e.points.last().unwrap();
            svg_triangle(&mut svg, last, d, 10.0, 5.0, "#555555", "#555555");
        }
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let (lx, ly) = if e.points.len() == 4 {
                    (
                        (e.points[1].0 + e.points[2].0) / 2.0,
                        (e.points[1].1 + e.points[2].1) / 2.0,
                    )
                } else {
                    (
                        (e.points[0].0 + e.points[e.points.len() - 1].0) / 2.0,
                        (e.points[0].1 + e.points[e.points.len() - 1].1) / 2.0,
                    )
                };
                svg_text(&mut svg, lx, ly - 6.0, "middle", 13.0, label);
            }
        }
    }
    for n in &layout.nodes {
        let cx = n.x + n.w / 2.0;
        let cy = n.y + n.h / 2.0;
        if n.is_start {
            svg.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"8\" fill=\"#333333\" stroke=\"#333333\" stroke-width=\"1\"/>",
                fmt_num(cx),
                fmt_num(cy)
            ));
        } else if n.is_end {
            svg.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"11\" fill=\"#ffffff\" stroke=\"#333333\" stroke-width=\"1.5\"/>",
                fmt_num(cx),
                fmt_num(cy)
            ));
            svg.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"5\" fill=\"#333333\" stroke=\"#333333\" stroke-width=\"1\"/>",
                fmt_num(cx),
                fmt_num(cy)
            ));
        } else if matches!(n.kind, StateKind::Fork | StateKind::Join) {
            svg_rect(&mut svg, n.x, n.y, n.w, n.h, "#333333", "#333333", 1.5);
            if n.label != n.id {
                svg_text(&mut svg, cx, n.y - 6.0, "middle", 13.0, &n.label);
            }
        } else if n.kind == StateKind::Choice {
            svg.push_str(&format!(
                "<polygon points=\"{},{} {},{} {},{} {},{}\" fill=\"#ffffff\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
                fmt_num(cx),
                fmt_num(n.y),
                fmt_num(n.x + n.w),
                fmt_num(cy),
                fmt_num(cx),
                fmt_num(n.y + n.h),
                fmt_num(n.x),
                fmt_num(cy)
            ));
            if n.label != n.id {
                svg_text(&mut svg, cx, n.y - 6.0, "middle", 13.0, &n.label);
            }
        } else {
            svg_rect(
                &mut svg,
                n.x,
                n.y,
                n.w,
                n.h,
                n.style.fill.as_deref().unwrap_or("#ffffff"),
                n.style.stroke.as_deref().unwrap_or("#888888"),
                n.style.stroke_width.unwrap_or(1.5),
            );
            let lines: Vec<&str> = n.label.split('\n').collect();
            for (i, line) in lines.iter().enumerate() {
                svg_text(
                    &mut svg,
                    cx,
                    cy + 5.0 + (i as f32 - (lines.len() - 1) as f32 / 2.0) * 18.0,
                    "middle",
                    14.0,
                    line,
                );
            }
        }
    }
    for note in &layout.notes {
        // Dashed connector from the note to its state.
        // Connector from the nearest point on the note box (notes
        // can sit on any side once direction rotation applies).
        let from = (
            note.anchor.0.clamp(note.x, note.x + note.w),
            note.anchor.1.clamp(note.y, note.y + note.h),
        );
        svg_segments(&mut svg, &[from, note.anchor], "#999999", 1.0, true);
        svg_rect(&mut svg, note.x, note.y, note.w, note.h, "#fff8dc", "#bbbbbb", 1.0);
        for (i, line) in note.text.split('\n').enumerate() {
            svg_text(
                &mut svg,
                note.x + note.w / 2.0,
                note.y + 21.0 + i as f32 * 18.0,
                "middle",
                13.0,
                line,
            );
        }
    }
    svg.push_str("</svg>");
    apply_svg_theme(svg, &layout.theme, &layout.theme_vars)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------


/// Render a diagram block (fence language + body source) to a
/// standalone SVG, or `None` when it does not parse. Shared by the
/// HTML/PDF/Pandoc exporters so every diagram kind renders the same
/// everywhere. Text is measured with a rough per-character model at
/// the SVG font size (15 px): CJK ~15 px, Latin ~8 px.
pub fn diagram_to_svg(lang: &str, src: &str) -> Option<String> {
    let body: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n");
    let d = parse_diagram(lang, &body).ok()?;
    let measure = |t: &str| {
        t.chars()
            .map(|c| if (c as u32) >= 0x2E80 { 15.0 } else { 8.0 })
            .sum::<f32>()
    };
    Some(match d {
        Diagram::Flow(f) => flowchart_to_svg(&layout_flowchart(&f, &measure)),
        Diagram::Seq(s) => sequence_to_svg(&layout_sequence(&s, &measure)),
        Diagram::Gantt(g) => gantt_to_svg(&layout_gantt(&g, &measure)),
        Diagram::Pie(p) => pie_to_svg(&layout_pie(&p, &measure)),
        Diagram::Class(c) => class_to_svg(&layout_class(&c, &measure)),
        Diagram::State(s) => state_to_svg(&layout_state(&s, &measure)),
        Diagram::Scene(s) => scene_to_svg(&s),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that mutate process environment
    /// variables (TZ): env is process-global, so parallel test
    /// threads would observe each other's values.
    static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn measure(s: &str) -> f32 {
        s.chars().count() as f32 * 8.0
    }

    fn flow(src: &str) -> FlowDiagram {
        match parse_diagram("mermaid", src).expect("flowchart should parse") {
            Diagram::Flow(d) => d,
            _ => panic!("expected Flow diagram"),
        }
    }

    fn seq(src: &str, lang: &str) -> SeqDiagram {
        match parse_diagram(lang, src).expect("sequence should parse") {
            Diagram::Seq(d) => d,
            _ => panic!("expected Seq diagram"),
        }
    }

    fn rects_overlap(a: &PlacedNode, b: &PlacedNode) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn mermaid_flowchart_full_example() {
        let d = flow(
            "graph TD\n\
             A[Start] --> B{Decide?}\n\
             B -->|yes| C[Do it]\n\
             B -->|no| D[Stop]\n\
             C --> D\n",
        );
        assert_eq!(d.direction, FlowDir::TD);
        assert_eq!(d.nodes.len(), 4);
        assert_eq!(d.edges.len(), 4);
        let by_id: HashMap<&str, &FlowNode> =
            d.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert_eq!(by_id["A"].label, "Start");
        assert_eq!(by_id["A"].shape, FlowShape::Rect);
        assert_eq!(by_id["B"].shape, FlowShape::Diamond);
        assert_eq!(by_id["B"].label, "Decide?");
        let yes = d.edges.iter().find(|e| e.label.as_deref() == Some("yes")).unwrap();
        assert_eq!((yes.from.as_str(), yes.to.as_str()), ("B", "C"));
    }

    #[test]
    fn mermaid_flowchart_shapes_and_styles() {
        let d = flow(
            "graph LR\n\
             A( Round ) -.-> B((Circle))\n\
             B ==> C[[Sub]]\n\
             C --- D[/Parallelogram/]\n\
             D --> E[\\Backslash\\]\n\
             E --> F{{Hex}}\n",
        );
        assert_eq!(d.direction, FlowDir::LR);
        assert_eq!(d.nodes.len(), 6);
        let shape = |id: &str| {
            d.nodes.iter().find(|n| n.id == id).unwrap().shape
        };
        assert_eq!(shape("A"), FlowShape::Round);
        assert_eq!(shape("B"), FlowShape::Circle);
        assert_eq!(shape("C"), FlowShape::Subroutine);
        assert_eq!(shape("D"), FlowShape::Parallelogram);
        assert_eq!(shape("E"), FlowShape::Parallelogram);
        let styles: Vec<EdgeStyle> = d.edges.iter().map(|e| e.style).collect();
        assert!(styles.contains(&EdgeStyle::Dashed));
        assert!(styles.contains(&EdgeStyle::Thick));
        assert!(styles.contains(&EdgeStyle::Solid));
    }

    #[test]
    fn mermaid_flowchart_chain_comments_subgraph() {
        let d = flow(
            "graph TD\n\
             %% a comment line\n\
             subgraph inner\n\
             A[One] --> B[Two] --> C[Three] %% trailing comment\n\
             end\n\
             C --> D[Four]\n",
        );
        assert_eq!(d.nodes.len(), 4);
        assert_eq!(d.edges.len(), 3);
        // No container node is created for the subgraph.
        assert!(!d.nodes.iter().any(|n| n.id == "inner"));
    }

    #[test]
    fn mermaid_flowchart_direction_rl_bt() {
        assert_eq!(flow("graph RL\nA-->B\n").direction, FlowDir::RL);
        assert_eq!(flow("graph BT\nA-->B\n").direction, FlowDir::BT);
        assert_eq!(flow("graph TB\nA-->B\n").direction, FlowDir::TB);
    }

    #[test]
    fn mermaid_sequence_full_example() {
        let d = seq(
            "sequenceDiagram\n\
             autonumber\n\
             participant Alice as Alice\n\
             actor Bob as Bob\n\
             Alice->>Bob: Hello\n\
             Bob-->Alice: Hi there\n\
             Note over Alice,Bob: Greeting\n\
             loop Repeat\n\
             Alice->Bob: Ping\n\
             end\n\
             activate Bob\n\
             Alice->>Bob: Again\n\
             deactivate Bob\n",
            "mermaid",
        );
        assert!(d.autonumber);
        assert_eq!(d.participants.len(), 2);
        assert_eq!(d.participants[1].kind, ParticipantKind::Actor);
        assert_eq!(d.participants[1].label, "Bob");
        // Top-level items: 2 messages + note + loop + activate + message
        // + deactivate = 7.
        assert_eq!(d.items.len(), 7);
        let msgs: Vec<&SeqMessage> = d
            .items
            .iter()
            .filter_map(|i| match i {
                SeqItem::Message(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].kind, SeqMessageKind::SolidArrow);
        assert_eq!(msgs[0].text, "Hello");
        assert_eq!(msgs[1].kind, SeqMessageKind::Dashed);
        let loop_items = match &d.items[3] {
            SeqItem::Loop { label, items, .. } => {
                assert_eq!(label, "Repeat");
                items.len()
            }
            _ => panic!("expected Loop at index 3"),
        };
        assert_eq!(loop_items, 1);
    }

    #[test]
    fn mermaid_sequence_alt_note_variants_and_auto_participants() {
        let d = seq(
            "sequenceDiagram\n\
             Alice->Bob: first\n\
             alt Happy\n\
             Bob->>Alice: ok\n\
             else Sad\n\
             Bob-x Alice: fail\n\
             end\n\
             Note left of Alice: aside\n\
             Note right of Bob: other\n\
             Alice-)Bob: open\n\
             Alice--xBob: cross\n",
            "mermaid",
        );
        // Alice and Bob were never declared: auto-added on first use.
        assert_eq!(d.participants.len(), 2);
        assert_eq!(d.participants[0].id, "Alice");
        let alt = d.items.iter().find_map(|i| match i {
            SeqItem::Alt { branches, .. } => Some(branches),
            _ => None,
        }).unwrap();
        assert_eq!(alt.len(), 2);
        assert_eq!(alt[0].0, "Happy");
        assert_eq!(alt[1].0, "Sad");
        assert_eq!(alt[1].1.len(), 1);
        let kinds: Vec<SeqMessageKind> = d
            .items
            .iter()
            .filter_map(|i| match i {
                SeqItem::Message(m) => Some(m.kind),
                SeqItem::Alt { branches, .. } => branches
                    .iter()
                    .flat_map(|(_, items)| items.iter())
                    .find_map(|i| match i {
                        SeqItem::Message(m) => Some(m.kind),
                        _ => None,
                    }),
                SeqItem::Loop { items, .. } => items.iter().find_map(|i| match i {
                    SeqItem::Message(m) => Some(m.kind),
                    _ => None,
                }),
                _ => None,
            })
            .collect();
        assert!(kinds.contains(&SeqMessageKind::Cross));
        assert!(kinds.contains(&SeqMessageKind::OpenArrow));
        assert_eq!(d.items.iter().filter(|i| matches!(i, SeqItem::Note { .. })).count(), 2);
    }

    #[test]
    fn flowchart_js_full_example() {
        let d = match parse_diagram(
            "flowchart",
            "st=>start: Start\n\
             op=>operation: Do work\n\
             cond=>condition: Ok?\n\
             sub=>subroutine: Helper\n\
             io=>inputoutput: Input\n\
             e=>end: End\n\
             st->op->cond\n\
             cond(yes)->io->sub->e\n\
             cond(no)->op\n",
        )
        .expect("flowchart.js should parse")
        {
            Diagram::Flow(d) => d,
            _ => panic!("expected Flow"),
        };
        assert_eq!(d.nodes.len(), 6);
        assert_eq!(d.edges.len(), 6);
        let shape = |id: &str| d.nodes.iter().find(|n| n.id == id).unwrap().shape;
        assert_eq!(shape("st"), FlowShape::Round);
        assert_eq!(shape("e"), FlowShape::Round);
        assert_eq!(shape("cond"), FlowShape::Diamond);
        assert_eq!(shape("sub"), FlowShape::Subroutine);
        assert_eq!(shape("io"), FlowShape::Parallelogram);
        assert_eq!(shape("op"), FlowShape::Rect);
        let yes = d
            .edges
            .iter()
            .find(|e| e.from == "cond" && e.to == "io")
            .unwrap();
        assert_eq!(yes.label.as_deref(), Some("yes"));
        let no = d
            .edges
            .iter()
            .find(|e| e.from == "cond" && e.to == "op")
            .unwrap();
        assert_eq!(no.label.as_deref(), Some("no"));
    }

    #[test]
    fn js_sequence_full_example() {
        let d = seq(
            "Alice->Bob: Hello Bob\n\
             Bob-->Alice: Hi Alice\n\
             Note over Alice,Bob: Chatting\n\
             Note left of Alice: thinking\n",
            "sequence",
        );
        assert_eq!(d.participants.len(), 2);
        assert_eq!(d.participants[0].id, "Alice");
        assert_eq!(d.participants[1].label, "Bob");
        assert_eq!(d.items.len(), 4);
        match &d.items[0] {
            SeqItem::Message(m) => {
                // In js-sequence `->` is a solid *arrow*.
                assert_eq!(m.kind, SeqMessageKind::SolidArrow);
                assert_eq!(m.text, "Hello Bob");
            }
            _ => panic!("expected Message"),
        }
        match &d.items[1] {
            SeqItem::Message(m) => assert_eq!(m.kind, SeqMessageKind::DashedArrow),
            _ => panic!("expected Message"),
        }
    }

    #[test]
    fn flowchart_layout_no_overlap_and_edges_connected() {
        let d = flow(
            "graph TD\n\
             A[Start] --> B{Decide?}\n\
             B -->|yes| C[Do it]\n\
             B -->|no| D[Stop]\n\
             C --> D\n",
        );
        let layout = layout_flowchart(&d, &measure);
        assert_eq!(layout.nodes.len(), 4);
        assert_eq!(layout.edges.len(), 4);
        assert!(layout.width > 0.0 && layout.height > 0.0);
        // No two node boxes overlap; all nodes are inside the canvas.
        for (i, a) in layout.nodes.iter().enumerate() {
            assert!(a.x >= 20.0 && a.y >= 20.0);
            assert!(a.x + a.w <= layout.width - 20.0 + 0.01);
            assert!(a.y + a.h <= layout.height - 20.0 + 0.01);
            assert!(a.w >= 70.0);
            for b in layout.nodes.iter().skip(i + 1) {
                assert!(!rects_overlap(a, b), "nodes {} and {} overlap", a.id, b.id);
            }
        }
        // Diamond is roughly square, taller than a plain node.
        let diamond = layout.nodes.iter().find(|n| n.id == "B").unwrap();
        assert!(diamond.h > 90.0, "diamond h {}", diamond.h);
        // Every edge starts on its source node's boundary and ends on its
        // target node's boundary.
        let by_id: HashMap<&str, &PlacedNode> =
            layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        for e in &layout.edges {
            let from = by_id[e.from.as_str()];
            let to = by_id[e.to.as_str()];
            let first = e.points.first().unwrap();
            let last = e.points.last().unwrap();
            let on_boundary = |p: &(f32, f32), n: &PlacedNode| {
                let (x, y) = *p;
                let on_v = (x - n.x).abs() < 0.01
                    || (x - (n.x + n.w)).abs() < 0.01
                    || (x - (n.x + n.w / 2.0)).abs() < 0.01;
                let on_h = (y - n.y).abs() < 0.01
                    || (y - (n.y + n.h)).abs() < 0.01
                    || (y - (n.y + n.h / 2.0)).abs() < 0.01;
                x >= n.x - 0.01
                    && x <= n.x + n.w + 0.01
                    && y >= n.y - 0.01
                    && y <= n.y + n.h + 0.01
                    && (on_v || on_h)
            };
            assert!(on_boundary(first, from), "edge {}->{} start not on source", e.from, e.to);
            assert!(on_boundary(last, to), "edge {}->{} end not on target", e.from, e.to);
            assert!(e.points.len() >= 2);
        }
        // LR layout also lays out without overlap.
        let lr = flow("graph LR\nA[One] --> B[Two] --> C[Three]\n");
        let lr_layout = layout_flowchart(&lr, &measure);
        for (i, a) in lr_layout.nodes.iter().enumerate() {
            for b in lr_layout.nodes.iter().skip(i + 1) {
                assert!(!rects_overlap(a, b));
            }
        }
        assert!(lr_layout.width > lr_layout.height);
    }

    #[test]
    fn flowchart_decision_loop_keeps_branch_semantics() {
        // The canonical decision loop: Yes -> Ship (upper right),
        // No -> Fix (lower right), Fix loops back to Ready?. The
        // back edge must not pull Fix in front of Ready?.
        let d = flow(
            "flowchart LR\n\
             A[Start] --> B{Ready?}\n\
             B -->|Yes| C[Ship]\n\
             B -->|No| D[Fix]\n\
             D --> B\n",
        );
        let layout = layout_flowchart(&d, &measure);
        let node = |id: &str| layout.nodes.iter().find(|n| n.id == id).unwrap();
        let (a, b, c, dd) = (node("A"), node("B"), node("C"), node("D"));
        assert!(a.x < b.x, "Start before Ready?: {a:?} {b:?}");
        assert!(b.x < c.x && b.x < dd.x, "branches right of Ready?");
        assert!((c.x - dd.x).abs() < 0.01, "Ship/Fix share a layer");
        assert!(c.y < dd.y, "Yes branch above No branch");
        // Back edge routes below the nodes, not across them, and
        // stays inside the canvas.
        let back = layout
            .edges
            .iter()
            .find(|e| e.from == "D" && e.to == "B")
            .unwrap();
        let max_y = back.points.iter().map(|p| p.1).fold(0.0f32, f32::max);
        assert!(max_y > dd.y + dd.h, "return route below Fix");
        assert!(max_y <= layout.height, "return route inside canvas");
        // Edge labels stay attached to their branches.
        let yes = layout.edges.iter().find(|e| e.to == "C").unwrap();
        let no = layout.edges.iter().find(|e| e.to == "D").unwrap();
        assert_eq!(yes.label.as_deref(), Some("Yes"));
        assert_eq!(no.label.as_deref(), Some("No"));
    }

    #[test]
    fn sequence_layout_actor_boxes_top_and_bottom() {
        let d = seq(
            "sequenceDiagram\n\
             participant U as User\n\
             participant E as Editor\n\
             U->>E: Type\n\
             E-->>U: Render\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        assert_eq!(layout.participants.len(), 2);
        for p in &layout.participants {
            assert!(p.w >= 150.0 && p.h >= 65.0, "actor box {p:?}");
        }
        let pitch = layout.participants[1].x - layout.participants[0].x;
        assert!(pitch >= 200.0, "actor pitch {pitch}");
        // Bottom actor boxes below the last message, inside canvas.
        let last_msg_y = layout
            .rows
            .iter()
            .filter_map(|r| match r {
                SeqRow::Message { y, .. } => Some(*y),
                _ => None,
            })
            .fold(0.0f32, f32::max);
        assert!(layout.bottom_y > last_msg_y, "bottom boxes after messages");
        assert!(layout.bottom_y + 65.0 <= layout.height);
        let svg = sequence_to_svg(&layout);
        // User/Editor labels appear twice (top + bottom boxes).
        assert_eq!(svg.matches(">User<").count(), 2);
        assert_eq!(svg.matches(">Editor<").count(), 2);
    }

    #[test]
    fn flowchart_layout_cycle_does_not_hang() {
        let d = flow("graph TD\nA-->B\nB-->C\nC-->A\n");
        let layout = layout_flowchart(&d, &measure);
        assert_eq!(layout.nodes.len(), 3);
        assert_eq!(layout.edges.len(), 3);
    }

    #[test]
    fn sequence_layout_rows_and_activation() {
        let d = seq(
            "sequenceDiagram\n\
             participant A as Alice\n\
             participant B as Bob\n\
             A->>B: Hello\n\
             activate B\n\
             B->>A: Reply\n\
             deactivate B\n\
             Note over A,B: Done\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        assert_eq!(layout.participants.len(), 2);
        assert!(layout.participants[0].x < layout.participants[1].x);
        assert!(layout.participants[1].x - layout.participants[0].x >= 120.0);
        assert!(layout.width > 0.0 && layout.height > 0.0);
        // Rows are in increasing y (ignoring the Activate interval rows,
        // which are appended after the main rows).
        let mut prev_y = 0.0f32;
        let mut saw_message = false;
        for row in &layout.rows {
            let y = match row {
                SeqRow::Message { y, .. } => Some(*y),
                SeqRow::Note { y, .. } => Some(*y),
                SeqRow::LoopStart { y, .. } => Some(*y),
                SeqRow::AltStart { y, .. } => Some(*y),
                _ => None,
            };
            if let Some(y) = y {
                assert!(y >= prev_y, "rows out of order");
                prev_y = y;
                saw_message = true;
            }
        }
        assert!(saw_message);
        let act = layout
            .rows
            .iter()
            .find_map(|r| match r {
                SeqRow::Activate { participant, y_start, y_end } => {
                    Some((*participant, *y_start, *y_end))
                }
                _ => None,
            })
            .expect("activation interval");
        assert_eq!(act.0, 1); // Bob
        assert!(act.1 < act.2);
    }

    #[test]
    fn sequence_layout_loop_rows() {
        let d = seq(
            "sequenceDiagram\n\
             A->B: one\n\
             loop Twice\n\
             A->B: two\n\
             end\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        assert_eq!(layout.participants.len(), 2);
        assert!(layout.rows.iter().any(|r| matches!(r, SeqRow::LoopStart { .. })));
        assert!(layout.rows.iter().any(|r| matches!(r, SeqRow::LoopEnd { .. })));
        assert!(layout.rows.iter().any(|r| matches!(r, SeqRow::Message { .. })));
    }

    #[test]
    fn flowchart_svg_contains_key_elements() {
        let d = flow("graph TD\nA[Start] --> B{Decide?}\nB -->|yes| C[End]\n");
        let layout = layout_flowchart(&d, &measure);
        let svg = flowchart_to_svg(&layout);
        assert!(svg.contains("<svg"));
        assert!(svg.contains("marker"));
        assert!(svg.contains("Start"));
        assert!(svg.contains("Decide?"));
        assert!(svg.contains("End"));
        assert!(svg.contains("yes"));
        assert!(svg.contains("polygon")); // diamond
        assert!(svg.contains("font-family=\"sans-serif\""));
        assert!(svg.contains("font-size=\"15\""));
    }

    #[test]
    fn sequence_svg_contains_key_elements() {
        let d = seq(
            "sequenceDiagram\n\
             participant Alice as Alice\n\
             participant Bob as Bob\n\
             Alice->>Bob: Hello\n\
             Note over Alice,Bob: Note text\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        let svg = sequence_to_svg(&layout);
        assert!(svg.contains("<svg"));
        assert!(svg.contains("marker"));
        assert!(svg.contains("Alice"));
        assert!(svg.contains("Bob"));
        assert!(svg.contains("Hello"));
        assert!(svg.contains("Note text"));
    }

    #[test]
    fn gantt_parse_layout_svg() {
        let d = match parse_diagram(
            "mermaid",
            "gantt\n\
             title Project plan\n\
             dateFormat YYYY-MM-DD\n\
             section Planning\n\
             Research :a1, 2024-01-01, 10d\n\
             Design :crit, a2, after a1, 5d\n\
             section Build\n\
             Implement :a3, 2024-01-16, 2024-02-01\n\
             Release :milestone, 2024-02-01, 0d\n",
        )
        .expect("gantt should parse")
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(d.title.as_deref(), Some("Project plan"));
        assert_eq!(d.tasks.len(), 4);
        assert_eq!(d.tasks[0].name, "Research");
        assert_eq!(d.tasks[0].status, GanttStatus::Normal);
        assert_eq!(d.tasks[1].status, GanttStatus::Crit);
        assert_eq!(d.tasks[1].id.as_deref(), Some("a2"));
        // `after a1` starts when Research ends (2024-01-01 + 10d).
        assert_eq!(d.tasks[1].start_day, d.tasks[0].end_day);
        assert_eq!(d.tasks[1].end_day - d.tasks[1].start_day, 5);
        assert_eq!(d.tasks[3].status, GanttStatus::Milestone);
        assert_eq!(d.tasks[3].start_day, d.tasks[3].end_day);
        // Dates: 2024-01-01 + 10d = 2024-01-11.
        assert_eq!(
            civil_from_days(d.tasks[0].end_day),
            (2024, 1, 11),
            "end of Research"
        );
        let layout = layout_gantt(&d, &measure);
        assert_eq!(layout.rows.len(), 6); // 2 sections + 4 tasks
        assert!(layout.ticks.len() >= 2);
        assert!(layout.width > 0.0 && layout.height > 0.0);
        // Task bars are ordered left-to-right by start day.
        let bars: Vec<&GanttRow> = layout
            .rows
            .iter()
            .filter(|r| matches!(r, GanttRow::Task { .. }))
            .collect();
        assert_eq!(bars.len(), 4);
        for w in bars.windows(2) {
            let x0 = match w[0] {
                GanttRow::Task { x, .. } => *x,
                _ => unreachable!(),
            };
            let x1 = match w[1] {
                GanttRow::Task { x, .. } => *x,
                _ => unreachable!(),
            };
            assert!(x0 <= x1, "bars out of order");
        }
        let svg = gantt_to_svg(&layout);
        assert!(svg.contains("Project plan"));
        assert!(svg.contains("Research"));
        assert!(svg.contains("Release"));
        assert!(svg.contains("Planning"));
        assert!(svg.contains("<rect"));
        assert!(svg.contains("<polygon")); // milestone diamond
        assert!(!svg.contains("<defs"));
        assert!(!svg.contains("marker"));
        assert!(!svg.contains("<polyline"));
        assert!(!svg.contains("stroke-dasharray"));
        assert!(!svg.contains("font-family"));
    }

    #[test]
    fn gantt_errors_and_date_roundtrip() {
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(civil_from_days(days_from_civil(1970, 1, 1)), (1970, 1, 1));
        assert_eq!(days_from_civil(2024, 1, 1) - days_from_civil(2023, 1, 1), 365);
        assert!(parse_diagram("mermaid", "gantt\n").is_err());
        assert!(parse_diagram(
            "mermaid",
            "gantt\nTask :a1, after missing, 5d\n"
        )
        .is_err());
        assert!(parse_diagram(
            "mermaid",
            "gantt\nTask :a1, 30d, 2024-01-01\n"
        )
        .is_err());
        // Weeks work as durations.
        let d = match parse_diagram("mermaid", "gantt\nTask :a1, 2024-01-01, 2w\n").unwrap() {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(d.tasks[0].end_day - d.tasks[0].start_day, 14);
    }

    #[test]
    fn gantt_excludes_today_and_date_formats() {
        // 2024-01-05 is a Friday. 3 working days with weekends
        // excluded: Fri, Mon, Tue -> ends Wed 2024-01-10.
        let d = match parse_diagram(
            "mermaid",
            "gantt\n\
             dateFormat YYYY-MM-DD\n\
             excludes weekends\n\
             Task :a1, 2024-01-05, 3d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert!(d.excludes_weekends);
        assert_eq!(civil_from_days(d.tasks[0].end_day), (2024, 1, 10));
        // Layout shades the weekend and marks today when in range.
        let today = days_from_civil(2024, 1, 8);
        let layout = layout_gantt_with_today(&d, &measure, Some(today));
        assert_eq!(layout.excluded_bands.len(), 1, "one weekend band");
        assert!(layout.today_x.is_some());
        let svg = gantt_to_svg(&layout);
        assert!(svg.contains("#f0f0f0"), "excluded band in svg");
        assert!(svg.contains("#e15759"), "today line in svg");
        // todayMarker off hides the line; a custom stroke is kept.
        let d2 = match parse_diagram(
            "mermaid",
            "gantt\n\
             todayMarker off\n\
             Task :a1, 2024-01-05, 3d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert!(!d2.today_marker);
        assert!(layout_gantt_with_today(&d2, &measure, Some(today)).today_x.is_none());
        let d3 = match parse_diagram(
            "mermaid",
            "gantt\n\
             todayMarker stroke-width:5px,stroke:#0f0,opacity:0.5\n\
             Task :a1, 2024-01-05, 3d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(d3.today_color.as_deref(), Some("#0f0"));
        // Holiday excludes (explicit dates) also extend durations.
        let d4 = match parse_diagram(
            "mermaid",
            "gantt\n\
             excludes 2024-01-08\n\
             Task :a1, 2024-01-05, 4d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        // Fri, Sat, Sun, Tue counted (Mon 8th excluded) -> ends Wed 10th.
        assert_eq!(civil_from_days(d4.tasks[0].end_day), (2024, 1, 10));
        // Other dateFormat strings.
        for (fmt, date) in [
            ("DD/MM/YYYY", "05/01/2024"),
            ("MM-DD-YYYY", "01-05-2024"),
            ("YYYY.MM.DD", "2024.01.05"),
            ("DD MMM YYYY", "05 Jan 2024"),
            ("D MMMM YYYY", "5 January 2024"),
            ("YY-MM-DD", "24-01-05"),
        ] {
            let src = format!("gantt\ndateFormat {fmt}\nTask :a1, {date}, 1d\n");
            let d = match parse_diagram("mermaid", &src).unwrap() {
                Diagram::Gantt(d) => d,
                _ => panic!("expected Gantt"),
            };
            assert_eq!(
                civil_from_days(d.tasks[0].start_day),
                (2024, 1, 5),
                "format {fmt}"
            );
        }
        // weekday monday: weekend = Mon+Tue. Fri 5th + 3d counts
        // Fri, Sat, Sun -> ends Mon 8th.
        let d5 = match parse_diagram(
            "mermaid",
            "gantt\n\
             excludes weekends\n\
             weekday monday\n\
             Task :a1, 2024-01-05, 3d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(civil_from_days(d5.tasks[0].end_day), (2024, 1, 8));
    }

    #[test]
    fn pie_parse_layout_svg() {
        let d = match parse_diagram(
            "mermaid",
            "pie showData\n\
             title Pets\n\
             \"Dogs\" : 386\n\
             Cats : 85\n\
             Rats : 15\n",
        )
        .expect("pie should parse")
        {
            Diagram::Pie(d) => d,
            _ => panic!("expected Pie"),
        };
        assert_eq!(d.title.as_deref(), Some("Pets"));
        assert!(d.show_data);
        assert_eq!(d.slices.len(), 3);
        let layout = layout_pie(&d, &measure);
        assert_eq!(layout.slices.len(), 3);
        let total: f64 = layout.slices.iter().map(|s| s.fraction).sum();
        assert!((total - 1.0).abs() < 1e-6, "fractions sum to 1");
        assert!(layout.slices[0].fraction > 0.7); // Dogs dominate
        assert!(layout.width > 2.0 * layout.r);
        let svg = pie_to_svg(&layout);
        assert!(svg.contains("Pets"));
        assert!(svg.contains("Dogs"));
        assert!(svg.contains("386"));
        assert!(svg.contains("<polygon")); // slices
        assert!(!svg.contains("<defs"));
        assert!(!svg.contains("stroke-dasharray"));
    }

    #[test]
    fn class_parse_layout_svg() {
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\n\
             class Animal {\n\
             +String name\n\
             +int age\n\
             +makeSound()\n\
             }\n\
             class Dog {\n\
             +bark()\n\
             }\n\
             Animal <|-- Dog\n\
             Dog *-- Tail\n\
             Animal --> Food : eats\n",
        )
        .expect("class diagram should parse")
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.classes.len(), 4); // Animal, Dog, Tail, Food
        let animal = d.classes.iter().find(|c| c.name == "Animal").unwrap();
        assert_eq!(animal.members.len(), 3);
        assert_eq!(animal.members[0].visibility, '+');
        assert_eq!(animal.members[0].text, "String name");
        assert_eq!(d.relations.len(), 3);
        assert_eq!(d.relations[0].kind, ClassRelKind::Inheritance);
        assert_eq!(d.relations[1].kind, ClassRelKind::Composition);
        assert_eq!(d.relations[2].label.as_deref(), Some("eats"));
        let layout = layout_class(&d, &measure);
        assert_eq!(layout.nodes.len(), 4);
        assert_eq!(layout.edges.len(), 3);
        assert!(layout.width > 0.0 && layout.height > 0.0);
        // Inheritance edge goes from Animal (layer 0) to Dog (layer 1):
        // Animal is above Dog.
        let by_id: HashMap<&str, &ClassPlacedNode> = layout
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n))
            .collect();
        assert!(by_id["Animal"].y < by_id["Dog"].y);
        let svg = class_to_svg(&layout);
        assert!(svg.contains("Animal"));
        assert!(svg.contains("makeSound()"));
        assert!(svg.contains("eats"));
        assert!(svg.contains("<polygon")); // triangle / diamond markers
        assert!(!svg.contains("stroke-dasharray"));
        assert!(!svg.contains("<defs"));
    }

    #[test]
    fn state_parse_layout_svg() {
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n\
             [*] --> Idle\n\
             Idle --> Running : start\n\
             Running --> Idle : stop\n\
             Running --> [*] : done\n\
             state Running {\n\
             [*] --> Sub\n\
             Sub --> [*]\n\
             }\n",
        )
        .expect("state diagram should parse")
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert!(d.states.iter().any(|s| s.is_start));
        assert!(d.states.iter().any(|s| s.is_end));
        assert!(d.states.iter().any(|s| s.id == "Idle"));
        assert!(d.states.iter().any(|s| s.id == "Sub"));
        assert_eq!(d.transitions.len(), 6);
        let layout = layout_state(&d, &measure);
        // Running is a composite: drawn as a group box, not a node.
        assert_eq!(layout.nodes.len(), d.states.len() - 1);
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(layout.groups[0].label, "Running");
        assert_eq!(layout.edges.len(), 6);
        let svg = state_to_svg(&layout);
        assert!(svg.contains("Idle"));
        assert!(svg.contains("Running"));
        assert!(svg.contains("start"));
        assert!(svg.contains("<circle")); // start / end pseudo-states
        assert!(svg.contains("<polygon")); // arrowheads
        assert!(!svg.contains("stroke-dasharray"));
    }

    #[test]
    fn class_generics_namespace_click() {
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\n\
             namespace Shapes {\n\
             class List~T~ {\n\
             +List~T~ items\n\
             +add(T item)\n\
             }\n\
             class Circle\n\
             }\n\
             List~T~ --> Circle : holds\n\
             click Circle \"https://example.com/circle\" \"docs\"\n\
             link List \"https://example.com/list\"\n",
        )
        .expect("class diagram should parse")
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.namespaces, vec!["Shapes".to_string()]);
        let list = d.classes.iter().find(|c| c.name == "List").unwrap();
        assert_eq!(list.generic.as_deref(), Some("T"));
        assert_eq!(list.display_name(), "List<T>");
        assert_eq!(list.namespace.as_deref(), Some("Shapes"));
        assert_eq!(list.members[0].text, "List<T> items");
        assert_eq!(list.link.as_deref(), Some("https://example.com/list"));
        let circle = d.classes.iter().find(|c| c.name == "Circle").unwrap();
        assert_eq!(circle.namespace.as_deref(), Some("Shapes"));
        assert_eq!(circle.link.as_deref(), Some("https://example.com/circle"));
        assert_eq!(d.relations.len(), 1);
        assert_eq!(d.relations[0].from, "List");
        let layout = layout_class(&d, &measure);
        assert_eq!(layout.namespaces.len(), 1);
        let ns = &layout.namespaces[0];
        // Both classes sit inside the namespace box.
        for n in &layout.nodes {
            assert!(n.x >= ns.x && n.y >= ns.y, "{} inside namespace", n.name);
            assert!(n.x + n.w <= ns.x + ns.w && n.y + n.h <= ns.y + ns.h);
        }
        assert!(layout.width >= ns.x + ns.w);
        let svg = class_to_svg(&layout);
        assert!(svg.contains("Shapes"));
        assert!(svg.contains("List&lt;T&gt;"), "generic in svg: {svg}");
        assert!(svg.contains("#4e79a7"), "link underline in svg");
    }

    #[test]
    fn state_direction_and_notes() {
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n\
             direction LR\n\
             [*] --> Idle\n\
             Idle --> Running : start\n\
             note right of Idle: waiting for work\n\
             note left of Running\n\
             doing the thing\n\
             second line\n\
             end note\n",
        )
        .expect("state diagram should parse")
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert_eq!(d.direction, FlowDir::LR);
        assert_eq!(d.notes.len(), 2);
        assert_eq!(d.notes[0].side, NoteSide::Right);
        assert_eq!(d.notes[0].text, "waiting for work");
        assert_eq!(d.notes[1].side, NoteSide::Left);
        assert_eq!(d.notes[1].text, "doing the thing\nsecond line");
        let layout = layout_state(&d, &measure);
        let by_id: HashMap<&str, &StatePlacedNode> =
            layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        // LR: later states are to the right, not below.
        assert!(by_id["Idle"].x < by_id["Running"].x);
        assert_eq!(layout.notes.len(), 2);
        for n in &layout.notes {
            assert!(n.x >= 0.0 && n.y >= 0.0, "note on canvas");
            assert!(n.x + n.w <= layout.width + 0.01);
            assert!(n.y + n.h <= layout.height + 0.01);
        }
        let svg = state_to_svg(&layout);
        assert!(svg.contains("waiting for work"));
        assert!(svg.contains("doing the thing"));
        assert!(svg.contains("#fff8dc"), "note fill in svg");
        // Default direction stays top-down.
        let d2 = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n[*] --> A\nA --> B\n",
        )
        .unwrap()
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert_eq!(d2.direction, FlowDir::TD);
        let l2 = layout_state(&d2, &measure);
        let by2: HashMap<&str, &StatePlacedNode> =
            l2.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert!(by2["A"].y < by2["B"].y);
    }

    #[test]
    fn new_diagram_dispatch_errors() {
        assert!(parse_diagram("mermaid", "pie\n").is_err());
        assert!(parse_diagram("mermaid", "classDiagram\n").is_err());
        assert!(parse_diagram("mermaid", "stateDiagram-v2\n").is_err());
        assert!(parse_diagram("mermaid", "gantt\nTask :a1, not-a-date, 5d\n").is_err());
        // No-language detection works for the new kinds.
        assert!(matches!(
            parse_diagram("", "gantt\nTask :a1, 2024-01-01, 5d\n"),
            Ok(Diagram::Gantt(_))
        ));
        assert!(matches!(
            parse_diagram("", "pie\nA : 1\nB : 2\n"),
            Ok(Diagram::Pie(_))
        ));
    }

    #[test]
    fn parse_errors() {
        assert!(parse_diagram("mermaid", "").is_err());
        assert!(parse_diagram("mermaid", "   \n  ").is_err());
        assert!(parse_diagram("mermaid", "hello world, this is not a diagram").is_err());
        assert!(parse_diagram("mermaid", "graph TD\n").is_err());
        assert!(parse_diagram("mermaid", "sequenceDiagram\n").is_err());
        assert!(parse_diagram("flowchart", "").is_err());
        assert!(parse_diagram("flowchart", "just some words\nmore words\n").is_err());
        assert!(parse_diagram("sequence", "").is_err());
        assert!(parse_diagram("sequence", "nothing here at all\n").is_err());
        assert!(parse_diagram("unknown-lang", "graph TD\nA-->B\n").is_err());
        // A flowchart.js file with no definitions at all (unknown type,
        // so no node is created). A bare `st->op` connection, by contrast,
        // is valid flowchart.js: it auto-creates both nodes.
        assert!(parse_diagram("flowchart", "st=>unknown: X\n").is_err());
        assert!(parse_diagram("flowchart", "st->op\n").is_ok());
    }

    #[test]
    fn empty_diagram_layouts_do_not_panic() {
        let empty_flow = FlowDiagram {
            direction: FlowDir::TD,
            nodes: Vec::new(),
            edges: Vec::new(),
            title: None,
            theme: None,
            theme_vars: Vec::new(),
            subgraphs: Vec::new(),
        };
        let l = layout_flowchart(&empty_flow, &measure);
        assert!(l.width >= 40.0 && l.height >= 40.0);
        let empty_seq = SeqDiagram {
            participants: Vec::new(),
            items: Vec::new(),
            autonumber: false,
            autonumber_start: 1,
            autonumber_step: 1,
            title: None,
            theme: None,
            theme_vars: Vec::new(),
            boxes: Vec::new(),
        };
        let s = layout_sequence(&empty_seq, &measure);
        assert!(s.width >= 40.0);
    }

    #[test]
    fn gantt_axis_format_applies() {
        let d = match parse_diagram(
            "mermaid",
            "gantt\n\
             axisFormat %Y/%m/%d\n\
             Task :a1, 2024-01-05, 20d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(d.axis_format.as_deref(), Some("%Y/%m/%d"));
        let layout = layout_gantt_with_today(&d, &measure, None);
        assert_eq!(layout.ticks[0].1, "2024/01/05");
        // d3 specifiers: month/weekday names, unpadded numbers.
        let day = days_from_civil(2024, 1, 5); // a Friday
        assert_eq!(fmt_day_axis(day, "%a %b %-d, %Y"), "Fri Jan 5, 2024");
        assert_eq!(fmt_day_axis(day, "%A %B %e"), "Friday January  5");
        assert_eq!(fmt_day_axis(day, "%y-%m-%d %%"), "24-01-05 %");
        // No axisFormat: default MM-DD labels.
        let d2 = match parse_diagram(
            "mermaid",
            "gantt\nTask :a1, 2024-01-05, 20d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        let layout2 = layout_gantt_with_today(&d2, &measure, None);
        assert_eq!(layout2.ticks[0].1, "01-05");
    }

    #[test]
    fn local_day_uses_local_timezone() {
        // 2024-01-05T20:00:00Z is already Jan 6 in UTC+8 and still
        // Jan 5 in UTC-5; local_day_from_unix must follow TZ.
        let _env_guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_tz = std::env::var_os("TZ");
        let secs = days_from_civil(2024, 1, 5) * 86_400 + 20 * 3600;
        std::env::set_var("TZ", "Asia/Shanghai");
        assert_eq!(civil_from_days(local_day_from_unix(secs)), (2024, 1, 6));
        std::env::set_var("TZ", "America/New_York");
        assert_eq!(civil_from_days(local_day_from_unix(secs)), (2024, 1, 5));
        std::env::set_var("TZ", "UTC");
        assert_eq!(civil_from_days(local_day_from_unix(secs)), (2024, 1, 5));
        match saved_tz {
            Some(v) => std::env::set_var("TZ", v),
            None => std::env::remove_var("TZ"),
        }
    }

    #[test]
    fn state_composite_direction_and_group_box() {
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n\
             [*] --> Outer\n\
             state Outer {\n\
             direction LR\n\
             [*] --> A\n\
             A --> B\n\
             B --> [*]\n\
             }\n\
             Outer --> Done\n",
        )
        .unwrap()
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert_eq!(d.composites.len(), 1);
        let comp = &d.composites[0];
        assert_eq!(comp.direction, FlowDir::LR);
        assert!(comp.members.iter().any(|m| m == "A"));
        assert!(comp.members.iter().any(|m| m == "B"));
        // Local [*] inside the composite is distinct from top-level.
        assert!(comp.members.iter().any(|m| m == "__start__@Outer"));
        let layout = layout_state(&d, &measure);
        assert_eq!(layout.groups.len(), 1);
        let g = &layout.groups[0];
        assert_eq!(g.label, "Outer");
        let a = layout.nodes.iter().find(|n| n.id == "A").unwrap();
        let b = layout.nodes.iter().find(|n| n.id == "B").unwrap();
        // LR inside the group: B is to the right of A, both inside.
        assert!(b.x > a.x + a.w, "A {:?} B {:?}", (a.x, a.y), (b.x, b.y));
        for n in [a, b] {
            assert!(n.x >= g.x && n.y >= g.y);
            assert!(n.x + n.w <= g.x + g.w && n.y + n.h <= g.y + g.h);
        }
        // The composite itself is not drawn as a plain node.
        assert!(!layout.nodes.iter().any(|n| n.id == "Outer"));
        let svg = state_to_svg(&layout);
        assert!(svg.contains("Outer"));
        assert!(svg.contains("#f4f4f5"), "group box in svg");
    }

    fn scene(src: &str) -> SceneDiagram {
        match parse_diagram("mermaid", src).expect("scene diagram should parse") {
            Diagram::Scene(d) => d,
            _ => panic!("expected Scene diagram"),
        }
    }

    fn scene_texts(d: &SceneDiagram) -> Vec<&str> {
        d.prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn architecture_cycle_and_deep_nesting_keep_services() {
        // B-7: a group cycle used to drop every service in the
        // cycle silently; degrade to top-level groups instead.
        let d = scene(
            "architecture-beta\ngroup a(cloud)[A] in b\ngroup b(server)[B] in a\nservice db(database)[DB] in a\nservice web(server)[Web] in b\ndb:L -- R:web\n",
        );
        let texts = scene_texts(&d);
        for expected in ["A", "B", "DB", "Web"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        assert!(d.width.is_finite() && d.height.is_finite() && d.width > 0.0);
        // Nesting deeper than the draw recursion keeps the
        // innermost service visible (flattened to top level).
        let mut src = String::from("architecture-beta\n");
        for i in 0..12 {
            if i == 0 {
                src.push_str(&format!("group g{i}(cloud)[G{i}]\n"));
            } else {
                src.push_str(&format!("group g{i}(cloud)[G{i}] in g{}\n", i - 1));
            }
        }
        src.push_str("service deep(server)[Deep] in g11\n");
        let d = scene(&src);
        let texts = scene_texts(&d);
        assert!(texts.contains(&"Deep"), "deep service visible: {texts:?}");
        // Self-parent and unknown parent degrade too.
        let d = scene(
            "architecture-beta\ngroup a(cloud)[A] in a\nservice db(database)[DB] in a\nservice web(server)[Web] in nowhere\n",
        );
        let texts = scene_texts(&d);
        assert!(texts.contains(&"DB") && texts.contains(&"Web"), "{texts:?}");
    }

    #[test]
    fn venn_non_finite_size_is_unsized_not_nan() {
        // B-7: `: inf` used to produce a NaN radius (inf/inf)
        // and a silently blank diagram.
        let d = scene(
            "venn-beta\nset A[\"Big\"]: inf\nset B[\"Small\"]: 25\nunion A,B[\"Both\"]: NaN\n",
        );
        assert!(d.width.is_finite() && d.height.is_finite());
        for prim in &d.prims {
            if let ScenePrim::Circle { cx, cy, r, .. } = prim {
                assert!(
                    cx.is_finite() && cy.is_finite() && r.is_finite() && *r > 0.0,
                    "finite circle: {cx} {cy} {r}"
                );
            }
        }
        let texts = scene_texts(&d);
        assert!(texts.iter().any(|t| t.contains("Big")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("Small")), "{texts:?}");
    }

    #[test]
    fn git_graph_scene_parse_and_svg() {
        let d = scene(
            "gitGraph\n\
             commit\n\
             branch develop\n\
             commit\n\
             checkout main\n\
             commit id: \"Alpha\" tag: \"v1\" type: HIGHLIGHT\n\
             merge develop\n\
             cherry-pick id: \"Alpha\"\n",
        );
        assert_eq!(diagram_kind("gitGraph\ncommit\n"), Some(DiagramKind::GitGraph));
        let texts = scene_texts(&d);
        for expected in ["main", "develop", "Alpha", "v1", "merge develop", "cherry-pick Alpha"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        // Five commits -> five dots on two lanes.
        let circles: Vec<&ScenePrim> = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Circle { .. }))
            .collect();
        assert_eq!(circles.len(), 5);
        let lane_ys: std::collections::HashSet<i64> = circles
            .iter()
            .map(|p| match p {
                ScenePrim::Circle { cy, .. } => *cy as i64,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(lane_ys.len(), 2, "two branch lanes");
        assert!(d.width > 0.0 && d.height > 0.0);
        let svg = scene_to_svg(&d);
        assert!(svg.contains("Alpha") && svg.contains("merge develop"));
        assert!(svg.contains("<circle") && svg.contains("<line"));
        assert!(!svg.contains("<polyline") && !svg.contains("stroke-dasharray"));
        // diagram_to_svg dispatches scene kinds too.
        let svg2 = diagram_to_svg("mermaid", "gitGraph\ncommit\n").unwrap();
        assert!(svg2.contains("<circle"));
        // Errors, not panics.
        assert!(parse_diagram("mermaid", "gitGraph\ncheckout nope\ncommit\n").is_err());
        assert!(parse_diagram("mermaid", "gitGraph\ncommit\ncherry-pick id: \"nope\"\n").is_err());
        assert!(parse_diagram("mermaid", "gitGraph\n").is_err());
    }

    #[test]
    #[test]
    fn v19_diagram_approximations_improved() {
        // Mindmap known icon renders as a glyph, not name text.
        let d = scene("mindmap\n  root((Root))\n    Alpha\n      ::icon(fa fa-book)\n");
        let texts = scene_texts(&d);
        assert!(texts.contains(&"\u{25a4}"), "icon glyph: {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("fa-book")), "{texts:?}");
        // Venn radius tracks sqrt(size): 100 vs 25 -> 2:1 radii.
        let d = scene("venn-beta\nset A[\"Big\"]: 100\nset B[\"Small\"]: 25\nunion A,B[\"Both\"]: 5\n");
        let radii: Vec<f32> = d
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Circle { r, .. } => Some(*r),
                _ => None,
            })
            .collect();
        assert_eq!(radii.len(), 2);
        assert!((radii[0] / radii[1] - 2.0).abs() < 0.05, "radii {radii:?}");
        // Architecture nested group: inner container + services.
        let d = scene(
            "architecture-beta\ngroup outer(cloud)[Outer]\ngroup inner(server)[Inner] in outer\nservice db(database)[DB] in inner\nservice web(server)[Web] in outer\ndb:L -- R:web\n",
        );
        let texts = scene_texts(&d);
        for expected in ["Outer", "Inner", "DB", "Web"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        // Edge line comes before service boxes (under them).
        let line_at = d
            .prims
            .iter()
            .position(|p| matches!(p, ScenePrim::Line { .. }))
            .expect("edge line");
        let db_box_at = d
            .prims
            .iter()
            .rposition(|p| matches!(p, ScenePrim::Rect { .. }))
            .expect("service box");
        assert!(line_at < db_box_at, "edge must draw under boxes");
        // C4 boundary is a dashed container with its label, not a
        // member-list note.
        let d = scene(
            "C4Context\nPerson(user, \"User\")\nSystem_Boundary(b1, \"Our System\") {\nSystem(sys, \"System\")\nContainer(db, \"DB\")\n}\nRel(user, sys, \"Uses\")\n",
        );
        let texts = scene_texts(&d);
        assert!(texts.contains(&"Our System"), "{texts:?}");
        assert!(
            !texts.iter().any(|t| t.contains("sys, db")),
            "no member note: {texts:?}"
        );
        let dashed = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Line { dashed: true, .. }))
            .count();
        assert!(dashed >= 4, "boundary frame dashed lines: {dashed}");
    }

    fn mindmap_scene_parse_and_svg() {
        let d = scene(
            "mindmap\n\
             \x20 root((Root))\n\
             \x20   Alpha[Alpha node]\n\
             \x20   Beta(Beta node)\n\
             \x20     Hex{{Hex node}}\n\
             \x20   Bang))Bang node((\n\
             \x20   Cloud)Cloud node(\n",
        );
        assert_eq!(diagram_kind("mindmap\n  root\n"), Some(DiagramKind::Mindmap));
        let texts = scene_texts(&d);
        for expected in ["Root", "Alpha node", "Beta node", "Hex node", "Bang node", "Cloud node"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        let rects = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Rect { .. }))
            .count();
        // Square + Rounded + Cloud body are rects; Circle/Bang/Hexagon
        // are polygons now (shapes honoured, not all rounded rects).
        assert_eq!(rects, 3, "only square/rounded/cloud nodes are rects");
        let polys = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Polygon { .. }))
            .count();
        assert!(polys >= 3, "circle/bang/hexagon polygons: {polys}");
        // Horizontal tree: root left of its children, Hex deeper still.
        let text_x = |label: &str| {
            d.prims
                .iter()
                .find_map(|p| match p {
                    ScenePrim::Text { x, text, .. } if text == label => Some(*x),
                    _ => None,
                })
                .unwrap()
        };
        assert!(text_x("Root") < text_x("Beta node"));
        assert!(text_x("Beta node") < text_x("Hex node"));
        let svg = scene_to_svg(&d);
        assert!(svg.contains("Root") && svg.contains("Hex node"));
        assert!(svg.contains("<path"), "elbow edges become paths");
        assert!(!svg.contains("<polyline"));
        assert!(parse_diagram("mermaid", "mindmap\n").is_err());
    }

    #[test]
    fn journey_scene_parse_and_svg() {
        let d = scene(
            "journey\n\
             title My working day\n\
             section Go to work\n\
             Make tea: 5: Me\n\
             Go upstairs: 3: Me, Cat\n\
             section Go home\n\
             Sit down: 5: Me\n",
        );
        assert_eq!(diagram_kind("journey\ntitle x\n"), Some(DiagramKind::Journey));
        assert_eq!(d.title.as_deref(), Some("My working day"));
        // Title band: content starts below y=54 (20 margin + 34 band),
        // and the title itself is not a prim.
        assert!(!scene_texts(&d).contains(&"My working day"));
        let min_y = d
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Rect { y, .. } => Some(*y),
                _ => None,
            })
            .fold(f32::MAX, f32::min);
        assert!(min_y >= 54.0, "section band below title band: {min_y}");
        let texts = scene_texts(&d);
        for expected in ["Go to work", "Go home", "Make tea", "Go upstairs", "Sit down", "Me", "Cat"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        let points = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Circle { r, .. } if *r == 7.0))
            .count();
        assert_eq!(points, 3, "one score point per task");
        let svg = scene_to_svg(&d);
        assert!(svg.contains("My working day"));
        assert!(svg.contains("y=\"36\""), "title at the agreed position");
        assert!(svg.contains("<path"), "score polyline becomes a path");
        assert!(!svg.contains("<polyline"));
        assert!(parse_diagram("mermaid", "journey\ntitle only\n").is_err());
        assert!(parse_diagram("mermaid", "journey\nTask: soon: Me\n").is_err());
    }

    #[test]
    fn radar_scene_parse_and_svg() {
        let d = scene(
            "radar-beta\n\
             title Grades\n\
             axis m[\"Math\"], s[\"Science\"], e[\"English\"], h[\"History\"]\n\
             curve a[\"Alice\"]{90, 80, 70, 60}\n\
             curve b[\"Bob\"]{60, 85, 75, 90}\n\
             max 100\n\
             min 0\n\
             ticks 4\n",
        );
        assert_eq!(diagram_kind("radar-beta\n"), Some(DiagramKind::Radar));
        assert_eq!(d.title.as_deref(), Some("Grades"));
        let texts = scene_texts(&d);
        for expected in ["Math", "Science", "English", "History", "Alice", "Bob"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        // 4 graticule polygons + 2 curve polygons; 8 curve points.
        let polygons = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Polygon { .. }))
            .count();
        assert_eq!(polygons, 6);
        let circles = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Circle { .. }))
            .count();
        assert_eq!(circles, 8);
        let svg = scene_to_svg(&d);
        assert!(svg.contains("Grades") && svg.contains("Alice"));
        assert!(svg.contains("<polygon"));
        // Circle graticule + hidden legend variant.
        let d2 = scene(
            "radar-beta\n\
             axis a[\"A\"], b[\"B\"], c[\"C\"]\n\
             curve x[\"X\"]{1, 2, 3}\n\
             graticule circle\n\
             showLegend false\n",
        );
        assert!(d2
            .prims
            .iter()
            .any(|p| matches!(p, ScenePrim::Circle { r, .. } if *r > 100.0)));
        assert!(!scene_texts(&d2).contains(&"X"), "legend hidden");
        // Errors: too few axes, value/axis count mismatch.
        assert!(parse_diagram(
            "mermaid",
            "radar-beta\naxis a[\"A\"], b[\"B\"]\ncurve x{1, 2}\n"
        )
        .is_err());
        assert!(parse_diagram(
            "mermaid",
            "radar-beta\naxis a[\"A\"], b[\"B\"], c[\"C\"]\ncurve x{1, 2}\n"
        )
        .is_err());
    }

    #[test]
    fn treemap_scene_parse_and_svg() {
        let d = scene(
            "treemap-beta\n\
             \"Root\"\n\
             \x20   \"A\": 30\n\
             \x20   \"B\"\n\
             \x20       \"B1\": 10\n\
             \x20       \"B2\": 20\n\
             \x20   \"C\": 40\n",
        );
        assert_eq!(diagram_kind("treemap-beta\n"), Some(DiagramKind::Treemap));
        let texts = scene_texts(&d);
        for expected in ["Root", "A", "B", "B1", "B2", "C", "30", "40"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        // Leaf areas are proportional to values: A (30) vs C (40)
        // share a height, so widths are in a 3:4 ratio.
        let leaf_rect = |label: &str| {
            let (tx, ty) = d
                .prims
                .iter()
                .find_map(|p| match p {
                    ScenePrim::Text { x, y, text, .. } if text == label => Some((*x, *y)),
                    _ => None,
                })
                .unwrap();
            d.prims
                .iter()
                .filter_map(|p| match p {
                    ScenePrim::Rect { x, y, w, h, .. }
                        if tx >= *x && tx <= x + w && ty >= *y && ty <= y + h =>
                    {
                        Some((*w, *h))
                    }
                    _ => None,
                })
                .min_by(|a, b| (a.0 * a.1).partial_cmp(&(b.0 * b.1)).unwrap())
                .unwrap()
        };
        let (aw, ah) = leaf_rect("A");
        let (cw, ch) = leaf_rect("C");
        let ratio = (aw * ah) / (cw * ch);
        assert!((ratio - 0.75).abs() < 0.05, "area ratio A/C = {ratio}");
        let svg = scene_to_svg(&d);
        assert!(svg.contains("Root") && svg.contains("<rect"));
        // Zero/negative values no longer fail the whole chart: the
        // node is excluded from the area layout and footnoted.
        let zero = scene("treemap-beta\n\"Root\"\n  \"A\": 0\n  \"B\": 5\n");
        let ztexts = scene_texts(&zero);
        assert!(
            ztexts.iter().any(|t| t.contains("Excluded") && t.contains("A (0)")),
            "{ztexts:?}"
        );
        assert!(parse_diagram("mermaid", "treemap-beta\n").is_err());
    }

    #[test]
    fn scene_kind_detection_escaping_and_colours() {
        // No-language detection and frontmatter titles.
        assert!(matches!(
            parse_diagram("", "mindmap\n  root\n    child\n"),
            Ok(Diagram::Scene(_))
        ));
        let d = scene("---\ntitle: From frontmatter\n---\njourney\nTask: 4: Me\n");
        assert_eq!(d.title.as_deref(), Some("From frontmatter"));
        // Text is escaped in SVG; colours are #rrggbb or none.
        let d = scene("journey\ntitle A <B> & C\nTask <x>: 4: Me & Cat\n");
        let svg = scene_to_svg(&d);
        assert!(svg.contains("A &lt;B&gt; &amp; C"), "{svg}");
        assert!(svg.contains("Task &lt;x&gt;"));
        for p in &d.prims {
            let colours: Vec<&String> = match p {
                ScenePrim::Rect { fill, stroke, .. }
                | ScenePrim::Circle { fill, stroke, .. }
                | ScenePrim::Polygon { fill, stroke, .. } => vec![fill, stroke],
                ScenePrim::Line { stroke, .. } | ScenePrim::Polyline { stroke, .. } => {
                    vec![stroke]
                }
                ScenePrim::Text { fill, .. } => vec![fill],
            };
            for c in colours {
                assert!(
                    c == "none"
                        || (c.len() == 7
                            && c.starts_with('#')
                            && c[1..].chars().all(|ch| ch.is_ascii_hexdigit())),
                    "bad colour {c}"
                );
            }
        }
    }

    #[test]
    fn scene_prims_stay_on_canvas() {
        for src in [
            "gitGraph\ncommit id: \"初始化\"\nbranch 功能分支\ncommit\ncheckout main\nmerge 功能分支\n",
            "mindmap\n  root((思维导图))\n    第一分支\n      子节点甲\n    第二分支\n",
            "journey\ntitle 用户旅程\nsection 准备\n打开应用: 4: 用户\n完成任务: 5: 用户, 系统\n",
            "radar-beta\naxis a[\"速度\"], b[\"质量\"], c[\"成本\"], d[\"体验\"]\ncurve x[\"方案甲\"]{80, 90, 60, 75}\nmax 100\n",
            "treemap-beta\n\"全部\"\n  \"甲\": 50\n  \"乙\"\n    \"乙一\": 20\n    \"乙二\": 30\n",
        ] {
            let d = scene(src);
            assert!(d.width >= 80.0 && d.height >= 80.0, "{src}");
            for prim in &d.prims {
                let points: Vec<(f32, f32)> = match prim {
                    ScenePrim::Rect { x, y, w, h, .. } => vec![(*x, *y), (x + w, y + h)],
                    ScenePrim::Line { x1, y1, x2, y2, .. } => vec![(*x1, *y1), (*x2, *y2)],
                    ScenePrim::Circle { cx, cy, r, .. } => {
                        vec![(cx - r, cy - r), (cx + r, cy + r)]
                    }
                    ScenePrim::Polygon { points, .. } | ScenePrim::Polyline { points, .. } => {
                        points.clone()
                    }
                    ScenePrim::Text { x, y, .. } => vec![(*x, *y)],
                };
                for (x, y) in points {
                    assert!(
                        x >= -0.01 && x <= d.width + 0.01 && y >= -0.01 && y <= d.height + 0.01,
                        "prim off canvas ({x}, {y}) vs {}x{} in {src:?}",
                        d.width,
                        d.height
                    );
                }
            }
            assert!(scene_to_svg(&d).contains("</svg>"));
        }
    }

    #[test]
    fn gantt_excludes_shift_start_and_explicit_end() {
        // 2024-01-05 Fri, 06 Sat, 07 Sun, 08 Mon, 09 Tue, 10 Wed, 11 Thu.
        // 口径: a start on an excluded day moves to the next working
        // day (also for `after` starts). An explicit end date defines
        // the duration as its span from the written start, counted in
        // working days, so the end is postponed past excluded days
        // exactly like the equivalent `Nd` form.
        let d = match parse_diagram(
            "mermaid",
            "gantt\n\
             excludes weekends\n\
             WeekendStart :a1, 2024-01-06, 2d\n\
             ExplicitEnd :a2, 2024-01-05, 2024-01-08\n\
             ShiftedExplicit :a3, 2024-01-06, 2024-01-09\n\
             First :a4, 2024-01-05, 1d\n\
             AfterWeekend :a5, after a4, 1d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        let task = |name: &str| d.tasks.iter().find(|t| t.name == name).unwrap();
        // Sat start + 2 working days: Mon 8th -> Wed 10th.
        assert_eq!(civil_from_days(task("WeekendStart").start_day), (2024, 1, 8));
        assert_eq!(civil_from_days(task("WeekendStart").end_day), (2024, 1, 10));
        // Fri 5th -> Mon 8th is a 3-day span = 3 working days
        // (Fri, Mon, Tue), ending Wed 10th, like `2024-01-05, 3d`.
        assert_eq!(civil_from_days(task("ExplicitEnd").start_day), (2024, 1, 5));
        assert_eq!(civil_from_days(task("ExplicitEnd").end_day), (2024, 1, 10));
        // Sat 6th -> Tue 9th: start shifts to Mon 8th, 3 working
        // days (Mon, Tue, Wed) end Thu 11th.
        assert_eq!(civil_from_days(task("ShiftedExplicit").start_day), (2024, 1, 8));
        assert_eq!(civil_from_days(task("ShiftedExplicit").end_day), (2024, 1, 11));
        // `after a4`: a4 ends Sat 6th, so the successor starts Mon 8th.
        assert_eq!(civil_from_days(task("First").end_day), (2024, 1, 6));
        assert_eq!(civil_from_days(task("AfterWeekend").start_day), (2024, 1, 8));
        assert_eq!(civil_from_days(task("AfterWeekend").end_day), (2024, 1, 9));
        // Explicit excluded dates shift starts the same way.
        let d2 = match parse_diagram(
            "mermaid",
            "gantt\n\
             excludes 2024-01-08\n\
             Holiday :a1, 2024-01-08, 1d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        };
        assert_eq!(civil_from_days(d2.tasks[0].start_day), (2024, 1, 9));
        assert_eq!(civil_from_days(d2.tasks[0].end_day), (2024, 1, 10));
    }

    #[test]
    fn state_note_direction_rotation() {
        let parse_state = |src: &str| match parse_diagram("mermaid", src).unwrap() {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        // LR: left of a state is above it, right is below it.
        let d = parse_state(
            "stateDiagram-v2\n\
             direction LR\n\
             [*] --> Idle\n\
             Idle --> Running\n\
             note left of Idle: above idle\n\
             note right of Running: below running\n",
        );
        let layout = layout_state(&d, &measure);
        let node = |id: &str| layout.nodes.iter().find(|n| n.id == id).unwrap();
        let note = |text: &str| layout.notes.iter().find(|n| n.text == text).unwrap();
        let above = note("above idle");
        assert!(
            above.y + above.h <= node("Idle").y,
            "LR left note above: note {:?} idle {:?}",
            (above.y, above.h),
            (node("Idle").y, node("Idle").h)
        );
        assert_eq!(above.anchor.1, node("Idle").y);
        let below = note("below running");
        assert!(below.y >= node("Running").y + node("Running").h);
        assert_eq!(below.anchor.1, node("Running").y + node("Running").h);
        // RL flips up/down.
        let d = parse_state(
            "stateDiagram-v2\n\
             direction RL\n\
             A --> B\n\
             note left of A: below a\n\
             note right of B: above b\n",
        );
        let layout = layout_state(&d, &measure);
        let node = |id: &str| layout.nodes.iter().find(|n| n.id == id).unwrap();
        let note = |text: &str| layout.notes.iter().find(|n| n.text == text).unwrap();
        assert!(note("below a").y >= node("A").y + node("A").h);
        assert!(note("above b").y + note("above b").h <= node("B").y);
        // BT mirrors left/right.
        let d = parse_state(
            "stateDiagram-v2\n\
             direction BT\n\
             A --> B\n\
             note left of A: east of a\n\
             note right of B: west of b\n",
        );
        let layout = layout_state(&d, &measure);
        let node = |id: &str| layout.nodes.iter().find(|n| n.id == id).unwrap();
        let note = |text: &str| layout.notes.iter().find(|n| n.text == text).unwrap();
        assert!(note("east of a").x >= node("A").x + node("A").w);
        assert!(note("west of b").x + note("west of b").w <= node("B").x);
        for n in &layout.notes {
            assert!(n.x >= 0.0 && n.y >= 0.0);
            assert!(n.x + n.w <= layout.width + 0.01);
            assert!(n.y + n.h <= layout.height + 0.01);
        }
    }

    #[test]
    fn state_cycle_back_edge_labels_staggered() {
        // Label anchor as state_to_svg computes it: midpoint of the
        // middle segment for 4-point elbows, else of the endpoints.
        let label_anchor = |e: &StatePlacedEdge| {
            if e.points.len() == 4 {
                (
                    (e.points[1].0 + e.points[2].0) / 2.0,
                    (e.points[1].1 + e.points[2].1) / 2.0,
                )
            } else {
                (
                    (e.points[0].0 + e.points[e.points.len() - 1].0) / 2.0,
                    (e.points[0].1 + e.points[e.points.len() - 1].1) / 2.0,
                )
            }
        };
        for src in [
            "stateDiagram-v2\nA --> B : go\nB --> A : back\n",
            "stateDiagram-v2\ndirection LR\nA --> B : go\nB --> A : back\n",
            // Repeated edge in the same direction also staggers.
            "stateDiagram-v2\nA --> B : one\nA --> B : two\n",
        ] {
            let d = match parse_diagram("mermaid", src).unwrap() {
                Diagram::State(d) => d,
                _ => panic!("expected State"),
            };
            let layout = layout_state(&d, &measure);
            assert_eq!(layout.edges.len(), 2, "{src}");
            let (a, b) = (label_anchor(&layout.edges[0]), label_anchor(&layout.edges[1]));
            let dist = ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
            assert!(dist > 30.0, "labels staggered in {src:?}: {a:?} vs {b:?}");
            // Routes stay on canvas.
            for e in &layout.edges {
                for &(px, py) in &e.points {
                    assert!(px <= layout.width && py <= layout.height);
                }
            }
            let svg = state_to_svg(&layout);
            assert!(svg.contains("go") || svg.contains("one"));
        }
    }


    #[test]
    fn flowchart_chinese_node_ids() {
        let d = flow("flowchart TD\n开始[中文] --> 结束{判断}\n结束 -->|是| node_开始\n");
        let ids: Vec<&str> = d.nodes.iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"开始"), "{ids:?}");
        assert!(ids.contains(&"结束"), "{ids:?}");
        assert!(ids.contains(&"node_开始"), "{ids:?}");
        assert_eq!(d.nodes.iter().find(|n| n.id == "开始").unwrap().label, "中文");
        assert_eq!(d.edges.len(), 2);
        let svg = flowchart_to_svg(&layout_flowchart(&d, &measure));
        assert!(svg.contains("中文"), "{svg}");
    }

    #[test]
    fn frontmatter_title_and_theme_all_kinds() {
        // Non-scene kinds used to fall back to source with frontmatter.
        let cases = [
            "---\ntitle: 流程图\nconfig:\n  theme: dark\n---\nflowchart TD\nA --> B\n",
            "---\ntitle: 时序\n---\nsequenceDiagram\nA->>B: hi\n",
            "---\ntitle: 甘特\n---\ngantt\nTask :a1, 2024-01-05, 5d\n",
            "---\ntitle: 饼图\n---\npie\n\"A\" : 1\n\"B\" : 2\n",
            "---\ntitle: 类图\n---\nclassDiagram\nclass Foo\n",
            "---\ntitle: 状态\n---\nstateDiagram-v2\n[*] --> Idle\n",
            // Config-only frontmatter, inline form.
            "---\nconfig: {theme: 'dark'}\n---\nflowchart LR\nA --> B\n",
            // Scene kinds keep working and pick up the theme.
            "---\ntitle: 旅程\nconfig:\n  theme: dark\n---\njourney\nTask: 4: Me\n",
        ];
        for src in cases {
            let svg = diagram_to_svg("mermaid", src)
                .unwrap_or_else(|| panic!("frontmatter diagram should render: {src}"));
            assert!(svg.starts_with("<svg"), "{src}: {svg}");
        }
        // Title is drawn and dark theme inverts the background.
        let svg = diagram_to_svg("mermaid", cases[0]).unwrap();
        assert!(svg.contains("流程图"), "{svg}");
        assert!(svg.contains("#1e1e1e"), "{svg}");
        let svg = diagram_to_svg("mermaid", cases[1]).unwrap();
        assert!(svg.contains("时序"), "{svg}");
        let svg = diagram_to_svg("mermaid", cases[4]).unwrap();
        assert!(svg.contains("类图"), "{svg}");
        let svg = diagram_to_svg("mermaid", cases[5]).unwrap();
        assert!(svg.contains("状态"), "{svg}");
        // Layout reserves the title band.
        let d = flow(cases[0]);
        assert_eq!(d.title.as_deref(), Some("流程图"));
        assert_eq!(d.theme.as_deref(), Some("dark"));
        let layout = layout_flowchart(&d, &measure);
        assert_eq!(layout.title.as_deref(), Some("流程图"));
        assert!(layout.nodes.iter().all(|n| n.y >= 34.0));
        // diagram_kind sees through frontmatter.
        assert_eq!(diagram_kind(cases[0]), Some(DiagramKind::Flowchart));
        assert_eq!(diagram_kind(cases[3]), Some(DiagramKind::Pie));
    }

    #[test]
    fn pie_zero_negative_and_inline_title() {
        let d = match parse_diagram(
            "mermaid",
            "pie title 宠物\n\"狗\" : 10\n\"猫\" : 0\n\"鱼\" : -3\n\"鸟\" : 5\n",
        )
        .expect("pie should parse")
        {
            Diagram::Pie(d) => d,
            _ => panic!("expected Pie"),
        };
        assert_eq!(d.title.as_deref(), Some("宠物"));
        assert_eq!(d.slices.len(), 4);
        let layout = layout_pie(&d, &measure);
        assert_eq!(layout.slices.len(), 4);
        let zero = layout.slices.iter().find(|s| s.value == 0.0).unwrap();
        assert_eq!(zero.fraction, 0.0);
        let neg = layout.slices.iter().find(|s| s.value < 0.0).unwrap();
        assert_eq!(neg.fraction, 0.0);
        assert!(neg.label.contains("负值"), "{}", neg.label);
        let svg = pie_to_svg(&layout);
        assert!(svg.contains("宠物"), "{svg}");
        assert!(svg.contains("猫 (0%)"), "{svg}");
        assert!(svg.contains("负值 -3"), "{svg}");
        // showData + inline title, and title line still works.
        let d = match parse_diagram("mermaid", "pie showData title T\n\"A\" : 1\n").unwrap() {
            Diagram::Pie(d) => d,
            _ => panic!("expected Pie"),
        };
        assert!(d.show_data);
        assert_eq!(d.title.as_deref(), Some("T"));
        // No positive slices: explicit error, not a silent empty pie.
        assert!(parse_diagram("mermaid", "pie\n\"A\" : 0\n\"B\" : -1\n").is_err());
    }
    // ---- v12 track D probes: silent-misdraw forms -------------------
    // Each enumerated form must either parse with the right meaning
    // or fail (Err = whole-diagram source fallback), never draw a
    // silently truncated / fabricated graph.

    fn flow_err(src: &str) -> bool {
        parse_diagram("mermaid", src).is_err()
    }
    fn node_ids(d: &FlowDiagram) -> Vec<&str> {
        d.nodes.iter().map(|n| n.id.as_str()).collect()
    }
    fn node_label<'a>(d: &'a FlowDiagram, id: &str) -> &'a str {
        &d.nodes.iter().find(|n| n.id == id).unwrap().label
    }

    #[test]
    fn probe_flow_class_suffix_and_ampersand() {
        let d = flow("graph TD\nA:::hot --> B\n");
        assert_eq!(node_ids(&d), ["A", "B"]);
        assert_eq!(d.edges.len(), 1);
        let d = flow("graph TD\nA[Start]:::hot --> B:::cold\n");
        assert_eq!(node_label(&d, "A"), "Start");
        assert_eq!(node_ids(&d), ["A", "B"]);
        // `A & B --> C` and the cartesian form.
        let d = flow("graph TD\nA & B --> C\n");
        assert_eq!(node_ids(&d), ["A", "B", "C"]);
        assert_eq!(d.edges.len(), 2);
        let d = flow("graph TD\nA & B --> C & D\n");
        assert_eq!(d.edges.len(), 4);
        let d = flow("graph TD\nA --> B & C\n");
        assert_eq!(d.edges.len(), 2);
    }

    #[test]
    fn probe_flow_bidirectional_and_endpoints() {
        let d = flow("graph TD\nA <--> B\n");
        assert_eq!(node_ids(&d), ["A", "B"]);
        assert_eq!(d.edges[0].start_end, EdgeEnd::Arrow);
        assert_eq!(d.edges[0].end_end, EdgeEnd::Arrow);
        for (src, start, end) in [
            ("graph TD\nA o--o B\n", EdgeEnd::Circle, EdgeEnd::Circle),
            ("graph TD\nA x--x B\n", EdgeEnd::Cross, EdgeEnd::Cross),
            ("graph TD\nA --o B\n", EdgeEnd::None, EdgeEnd::Circle),
            ("graph TD\nA --x B\n", EdgeEnd::None, EdgeEnd::Cross),
            ("graph TD\nA o--> B\n", EdgeEnd::Circle, EdgeEnd::Arrow),
        ] {
            let d = flow(src);
            assert_eq!(node_ids(&d), ["A", "B"], "{src}");
            assert_eq!(d.edges[0].start_end, start, "{src}");
            assert_eq!(d.edges[0].end_end, end, "{src}");
            let svg = flowchart_to_svg(&layout_flowchart(&d, &measure));
            assert!(svg.contains("<circle") || svg.contains("marker"), "{src}");
        }
        // Invisible link: nodes + layout edge, nothing drawn.
        let d = flow("graph TD\nA ~~~ B\nB --> C\n");
        assert_eq!(node_ids(&d), ["A", "B", "C"]);
        assert_eq!(d.edges[0].style, EdgeStyle::Invisible);
        let svg = flowchart_to_svg(&layout_flowchart(&d, &measure));
        assert_eq!(svg.matches("<polyline").count(), 1);
    }

    #[test]
    fn probe_flow_ids_garbage_and_mixed() {
        let d = flow("graph TD\nnode-2 --> node-3\n");
        assert_eq!(node_ids(&d), ["node-2", "node-3"]);
        // Garbage is not a node named `this`.
        assert!(flow_err("graph TD\nthis is garbage\n"));
        assert!(flow_err("graph TD\nA --> B\nsome random words here\n"));
        assert!(flow_err("graph TD\nA -->\n"));
        assert!(flow_err("graph TD\nA --> B extra\n"));
        // Mixed ASCII/CJK id (v12-c Chinese ids) parses whole, never
        // silently truncated to `node_`.
        let d = flow("graph TD\nnode_\u{5f00}\u{59cb} --> B\n");
        assert_eq!(node_ids(&d), ["node_\u{5f00}\u{59cb}", "B"]);
    }

    #[test]
    fn probe_flow_acc_and_subgraph() {
        let d = flow(
            "graph TD\naccTitle: My Title\naccDescr: A description\nA --> B\n",
        );
        assert_eq!(node_ids(&d), ["A", "B"]);
        let d = flow("graph TD\naccDescr {\n  multi line\n}\nA --> B\n");
        assert_eq!(node_ids(&d), ["A", "B"]);
        // Subgraph title kept, id is a container not a node, and an
        // edge to the subgraph connects to the container.
        let d = flow(
            "graph TD\nsubgraph sub1 [My Group]\nA --> B\nend\nC --> sub1\nsub1 --> D\n",
        );
        assert_eq!(node_ids(&d), ["A", "B", "C", "D"]);
        assert_eq!(d.subgraphs.len(), 1);
        assert_eq!(d.subgraphs[0].title, "My Group");
        assert_eq!(d.subgraphs[0].members, ["A", "B"]);
        let layout = layout_flowchart(&d, &measure);
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(layout.groups[0].title, "My Group");
        assert_eq!(layout.edges.len(), 3);
        let svg = flowchart_to_svg(&layout);
        assert!(svg.contains("My Group"));
        // Nested subgraphs.
        let d = flow(
            "graph TD\nsubgraph outer [Outer]\nsubgraph inner [Inner]\nA --> B\nend\nend\n",
        );
        assert_eq!(d.subgraphs.len(), 2);
        let outer = d.subgraphs.iter().find(|g| g.id == "outer").unwrap();
        assert_eq!(outer.members, ["A", "B"]);
        // Direction inside a subgraph may differ from the graph's.
        assert!(!flow_err(
            "graph TD\nsubgraph s1\ndirection LR\nA --> B\nend\n"
        ));
        assert!(!flow_err(
            "graph TD\nsubgraph s1\ndirection TD\nA --> B\nend\n"
        ));
        // Unclosed subgraph / stray end fall back.
        assert!(flow_err("graph TD\nsubgraph s1\nA --> B\n"));
        assert!(flow_err("graph TD\nA --> B\nend\n"));
    }

    #[test]
    fn probe_flow_entities_and_shapes() {
        // Entity in a quoted label: `;` must not split the statement.
        let d = flow("graph TD\nA[\"x &amp; y\"] --> B\n");
        assert_eq!(node_label(&d, "A"), "x & y");
        assert_eq!(node_ids(&d), ["A", "B"]);
        let d = flow("graph TD\nA[\"x & y\"] --> B\n");
        assert_eq!(node_label(&d, "A"), "x & y");
        // Classic shapes incl. trapezoids, cylinder, stadium,
        // double circle, flag, hexagon — labels without brackets,
        // downstream nodes kept.
        let d = flow(
            "graph TD\n\
             A[/Trap\\] --> B[\\Trap2/]\n\
             B --> C[(Cylinder)]\n\
             C --> D([Stadium])\n\
             D --> E(((Double)))\n\
             E --> F>Flag]\n\
             F --> G{{Hex}}\n",
        );
        assert_eq!(node_ids(&d), ["A", "B", "C", "D", "E", "F", "G"]);
        let shape = |id: &str| d.nodes.iter().find(|n| n.id == id).unwrap().shape;
        assert_eq!(shape("A"), FlowShape::Trapezoid);
        assert_eq!(node_label(&d, "A"), "Trap");
        assert_eq!(shape("B"), FlowShape::Trapezoid);
        assert_eq!(node_label(&d, "B"), "Trap2");
        assert_eq!(shape("C"), FlowShape::Cylinder);
        assert_eq!(node_label(&d, "C"), "Cylinder");
        assert_eq!(shape("D"), FlowShape::Stadium);
        assert_eq!(node_label(&d, "D"), "Stadium");
        assert_eq!(shape("E"), FlowShape::DoubleCircle);
        assert_eq!(node_label(&d, "E"), "Double");
        assert_eq!(shape("F"), FlowShape::Flag);
        assert_eq!(node_label(&d, "F"), "Flag");
        assert_eq!(shape("G"), FlowShape::Hexagon);
        assert_eq!(node_label(&d, "G"), "Hex");
        let svg = flowchart_to_svg(&layout_flowchart(&d, &measure));
        for label in ["Trap", "Cylinder", "Stadium", "Double", "Flag", "Hex"] {
            assert!(svg.contains(label), "{label} in svg");
        }
    }

    #[test]
    fn probe_flow_new_syntax() {
        let d = flow("graph TD\nA@{ shape: rect, label: \"Start\" } --> B\n");
        assert_eq!(node_ids(&d), ["A", "B"]);
        assert_eq!(node_label(&d, "A"), "Start");
        let d = flow("graph TD\nA@{ shape: diamond, label: \"Decide?\" } --> B@{ shape: cyl }\n");
        assert_eq!(
            d.nodes.iter().find(|n| n.id == "A").unwrap().shape,
            FlowShape::Diamond
        );
        assert_eq!(
            d.nodes.iter().find(|n| n.id == "B").unwrap().shape,
            FlowShape::Cylinder
        );
        // Unknown shape / extra properties fall back.
        assert!(flow_err("graph TD\nA@{ shape: doc, label: \"X\" } --> B\n"));
        assert!(flow_err(
            "graph TD\nA@{ shape: rect, icon: \"fa:fa-book\" } --> B\n"
        ));
        // Edge id.
        let d = flow("graph TD\nA e1@--> B\nB e2@---|lbl| C\n");
        assert_eq!(node_ids(&d), ["A", "B", "C"]);
        assert_eq!(d.edges.len(), 2);
        assert_eq!(d.edges[1].label.as_deref(), Some("lbl"));
        // Markdown-string labels: formatting stripped, text kept,
        // multi-line preserved with downstream node.
        let d = flow("graph TD\nA[\"`**Bold** and `code`\"] --> B\n");
        assert_eq!(node_label(&d, "A"), "Bold and code");
        assert_eq!(node_ids(&d), ["A", "B"]);
        let d = flow(
            "graph TD\nA[\"`line one\nline two **bold**\nlast line`\"] --> B[End]\n",
        );
        assert_eq!(node_label(&d, "A"), "line one\nline two bold\nlast line");
        assert_eq!(node_ids(&d), ["A", "B"]);
        assert_eq!(node_label(&d, "B"), "End");
    }

    #[test]
    fn probe_seq_activation_and_frames() {
        let d = seq(
            "sequenceDiagram\nA->>+B: hi\nB-->>-A: bye\n",
            "mermaid",
        );
        let ids: Vec<&str> = d.participants.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["A", "B"]);
        assert!(d.items.iter().any(|i| matches!(i, SeqItem::Activate(id) if id == "B")));
        assert!(d.items.iter().any(|i| matches!(i, SeqItem::Deactivate(id) if id == "B")));
        // Frame kinds are preserved, not all `loop`.
        for (kw, branch) in [
            ("opt", None),
            ("par", Some("and")),
            ("critical", Some("option")),
            ("break", None),
            ("loop", None),
        ] {
            let src = match branch {
                Some(b) => format!(
                    "sequenceDiagram\nA->>B: x\n{kw} Title\nA->>B: y\n{b} Other\nB->>A: z\nend\n"
                ),
                None => format!(
                    "sequenceDiagram\nA->>B: x\n{kw} Title\nA->>B: y\nend\n"
                ),
            };
            let d = seq(&src, "mermaid");
            let layout = layout_sequence(&d, &measure);
            let svg = sequence_to_svg(&layout);
            assert!(svg.contains(&format!("{kw} Title")), "{kw}: {svg}");
            if let Some(b) = branch {
                assert!(svg.contains(&format!("{b} Other")), "{kw} branch: {svg}");
            }
        }
        // rect highlight keeps its colour.
        let d = seq(
            "sequenceDiagram\nA->>B: x\nrect rgb(255, 0, 0)\nA->>B: y\nend\n",
            "mermaid",
        );
        let svg = sequence_to_svg(&layout_sequence(&d, &measure));
        assert!(svg.contains("#ffa5a5"), "{svg}");
        // box grouping is supported.
        assert!(parse_diagram(
            "mermaid",
            "sequenceDiagram\nbox Aqua Group\nparticipant A\nend\nA->>B: x\n"
        )
        .is_ok());
    }

    #[test]
    fn probe_seq_autonumber_bidir_participant_at() {
        let d = seq(
            "sequenceDiagram\nautonumber\nA->>B: first\nB->>A: second\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        let texts: Vec<&str> = layout
            .rows
            .iter()
            .filter_map(|r| match r {
                SeqRow::Message { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["1. first", "2. second"]);
        let d = seq(
            "sequenceDiagram\nautonumber 10 5\nA->>B: first\nB->>A: second\n",
            "mermaid",
        );
        let layout = layout_sequence(&d, &measure);
        let svg = sequence_to_svg(&layout);
        assert!(svg.contains("10. first") && svg.contains("15. second"));
        // Bidirectional arrows keep both participants.
        let d = seq("sequenceDiagram\nA<<->>B: both\nA<<-->>B: dashed\n", "mermaid");
        assert_eq!(d.participants.len(), 2);
        let kinds: Vec<SeqMessageKind> = d
            .items
            .iter()
            .filter_map(|i| match i {
                SeqItem::Message(m) => Some(m.kind),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            [
                SeqMessageKind::BidirectionalSolid,
                SeqMessageKind::BidirectionalDashed
            ]
        );
        // participant @{...}: alias and database type honoured.
        let d = seq(
            "sequenceDiagram\nparticipant DB@{ \"type\": \"participant\", \"alias\": \"Database\" }\nA->>DB: q\n",
            "mermaid",
        );
        assert_eq!(d.participants[0].label, "Database");
        assert!(parse_diagram(
            "mermaid",
            "sequenceDiagram\nparticipant DB@{ \"type\": \"database\", \"alias\": \"DB\" }\nA->>DB: q\n"
        )
        .is_ok());
    }

    #[test]
    fn probe_seq_create_destroy_note_case_semicolons() {
        let d = seq(
            "sequenceDiagram\nA->>B: x\ncreate participant C as Carol\nA->>C: hi\ndestroy C\n",
            "mermaid",
        );
        let ids: Vec<&str> = d.participants.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["A", "B", "C"]);
        assert_eq!(d.participants[2].label, "Carol");
        let layout = layout_sequence(&d, &measure);
        assert!(layout.rows.iter().any(|r| matches!(r, SeqRow::Create { .. })));
        assert!(layout.rows.iter().any(|r| matches!(r, SeqRow::Destroy { .. })));
        // Lowercase notes (mermaid + js-sequence).
        let d = seq(
            "sequenceDiagram\nA->>B: x\nnote left of A: aside\nnote right of B: other\nnote over A,B: both\n",
            "mermaid",
        );
        assert_eq!(
            d.items
                .iter()
                .filter(|i| matches!(i, SeqItem::Note { .. }))
                .count(),
            3
        );
        let d = seq("A->B: x\nnote left of A: aside\n", "sequence");
        assert_eq!(
            d.items
                .iter()
                .filter(|i| matches!(i, SeqItem::Note { .. }))
                .count(),
            1
        );
        // Semicolon separators.
        let d = seq("sequenceDiagram\nA->>B: one; B->>A: two\n", "mermaid");
        assert_eq!(
            d.items
                .iter()
                .filter(|i| matches!(i, SeqItem::Message(_)))
                .count(),
            2
        );
        // Unknown lines / unclosed blocks fall back.
        assert!(parse_diagram(
            "mermaid",
            "sequenceDiagram\nA->>B: x\nfrobnicate the thing\n"
        )
        .is_err());
        assert!(parse_diagram(
            "mermaid",
            "sequenceDiagram\nloop Forever\nA->>B: x\n"
        )
        .is_err());
        assert!(parse_diagram("mermaid", "sequenceDiagram\nA->>B: x\nend\n").is_err());
    }

    #[test]
    fn probe_class_notes_annotations_lollipop() {
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\n\
             note \"General note\"\n\
             note for Animal \"Animals are cute\"\n\
             class Animal {\n+String name\n}\n\
             class Shape <<interface>>\n\
             <<abstract>> Vehicle\n\
             class Service {\n<<service>>\n+run()\n}\n\
             Foo --() Bar\n\
             Baz ()-- Qux\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.notes.len(), 2);
        assert_eq!(d.notes[0].text, "General note");
        assert_eq!(d.notes[1].class.as_deref(), Some("Animal"));
        let shape = d.classes.iter().find(|c| c.name == "Shape").unwrap();
        assert!(shape.is_interface);
        assert_eq!(shape.annotations, ["interface"]);
        let vehicle = d.classes.iter().find(|c| c.name == "Vehicle").unwrap();
        assert!(vehicle.is_abstract);
        let service = d.classes.iter().find(|c| c.name == "Service").unwrap();
        assert_eq!(service.annotations, ["service"]);
        // Lollipop: no fabricated `()` class.
        assert!(!d.classes.iter().any(|c| c.name == "()"));
        assert!(d.relations.iter().any(|r| r.to_lollipop));
        assert!(d.relations.iter().any(|r| r.from_lollipop));
        let layout = layout_class(&d, &measure);
        assert_eq!(layout.notes.len(), 2);
        let svg = class_to_svg(&layout);
        assert!(svg.contains("General note"));
        assert!(svg.contains("&lt;&lt;service&gt;&gt;") || svg.contains("<<service>>"));
        assert!(svg.contains("<circle"));
    }

    #[test]
    fn probe_class_namespace_cardinality_semicolons() {
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\n\
             namespace Outer {\n\
             namespace Inner {\n\
             class A\n\
             }\n\
             class B\n\
             }\n\
             Animal \"1\" --> \"*\" Food : eats\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.namespaces, ["Outer", "Inner"]);
        assert_eq!(d.namespace_parents[1].as_deref(), Some("Outer"));
        let rel = &d.relations[0];
        assert_eq!(rel.from_card.as_deref(), Some("1"));
        assert_eq!(rel.to_card.as_deref(), Some("*"));
        let layout = layout_class(&d, &measure);
        assert_eq!(layout.namespaces.len(), 2, "{:?} classes={:?}", layout.namespaces, d.classes.iter().map(|c| (c.name.clone(), c.namespace.clone())).collect::<Vec<_>>());
        // Outer box contains inner box.
        let outer = layout.namespaces.iter().find(|n| n.name == "Outer").unwrap();
        let inner = layout.namespaces.iter().find(|n| n.name == "Inner").unwrap();
        assert!(outer.x <= inner.x && outer.y <= inner.y);
        assert!(outer.x + outer.w >= inner.x + inner.w);
        assert!(outer.y + outer.h >= inner.y + inner.h);
        let svg = class_to_svg(&layout);
        assert!(svg.contains(">1<") || svg.contains("1"));
        assert!(svg.contains("*"));
        // Semicolons + inline class body.
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\nclass A { +int x; +foo() }; A --> B : uses; B --> C\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
assert_eq!(d.classes.len(), 3);
        assert_eq!(d.relations.len(), 2, "{:?}", d);
        assert_eq!(
            d.classes.iter().find(|c| c.name == "A").unwrap().members.len(),
            2
        );
        // Garbage falls back.
        assert!(parse_diagram(
            "mermaid",
            "classDiagram\nclass A\nwhat is this line\n"
        )
        .is_err());
        // direction is honoured.
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\ndirection LR\nA --> B\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.direction, FlowDir::LR);
        let layout = layout_class(&d, &measure);
        let a = layout.nodes.iter().find(|n| n.name == "A").unwrap();
        let b = layout.nodes.iter().find(|n| n.name == "B").unwrap();
        assert!(a.x < b.x);
    }

    #[test]
    fn probe_state_description_fork_join_choice() {
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n\
             [*] --> fork_state\n\
             state fork_state <<fork>>\n\
             fork_state --> A\n\
             fork_state --> B\n\
             A --> join_state\n\
             B --> join_state\n\
             state join_state <<join>>\n\
             join_state --> choice_state\n\
             state choice_state <<choice>>\n\
             choice_state --> C : yes\n\
             choice_state --> D : no\n\
             C : This is state C\n\
             state D : Description of D\n",
        )
        .unwrap()
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        let kind = |id: &str| d.states.iter().find(|s| s.id == id).unwrap().kind;
        assert_eq!(kind("fork_state"), StateKind::Fork);
        assert_eq!(kind("join_state"), StateKind::Join);
        assert_eq!(kind("choice_state"), StateKind::Choice);
        let label = |id: &str| {
            d.states
                .iter()
                .find(|s| s.id == id)
                .unwrap()
                .label
                .clone()
        };
        assert_eq!(label("C"), "This is state C");
        assert_eq!(label("D"), "Description of D");
        let layout = layout_state(&d, &measure);
        let svg = state_to_svg(&layout);
        assert!(svg.contains("This is state C"));
        assert!(svg.contains("<polygon")); // choice diamond
        // Semicolons, garbage, concurrency separator.
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\nA --> B; B --> C : done\n",
        )
        .unwrap()
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert_eq!(d.transitions.len(), 2);
        assert!(parse_diagram(
            "mermaid",
            "stateDiagram-v2\nA --> B\nnonsense here now\n"
        )
        .is_err());
        assert!(parse_diagram(
            "mermaid",
            "stateDiagram-v2\nstate X {\nA --> B\n--\nC --> D\n}\n"
        )
        .is_ok());
    }

    fn gantt(src: &str) -> GanttDiagram {
        match parse_diagram("mermaid", src).unwrap() {
            Diagram::Gantt(d) => d,
            _ => panic!("expected Gantt"),
        }
    }

    #[test]
    fn probe_gantt_until_durations_colon_after_vert() {
        // until: ends when the referenced task starts.
        let d = gantt(
            "gantt\n\
             First :a1, 2024-01-01, 5d\n\
             Second :a2, 2024-01-10, 5d\n\
             Bridge :a3, after a1, until a2\n",
        );
        let bridge = d.tasks.iter().find(|t| t.name == "Bridge").unwrap();
        let second = d.tasks.iter().find(|t| t.name == "Second").unwrap();
        assert_eq!(bridge.end_day, second.start_day);
        // 24h = 1 day, 30m = sub-day fraction, 90m, 2h.
        let d = gantt(
            "gantt\n\
             Day :a1, 2024-01-01, 24h\n\
             Half :a2, after a1, 30m\n\
             Hour :a3, after a2, 2h\n",
        );
        assert_eq!(d.tasks[0].end_day - d.tasks[0].start_day, 1);
        assert_eq!(d.tasks[1].start_day, d.tasks[0].end_day);
        assert!((d.tasks[1].end_frac - 30.0 / 1440.0).abs() < 1e-9);
        assert!((d.tasks[2].start_frac - 30.0 / 1440.0).abs() < 1e-9);
        assert!((d.tasks[2].end_frac - 150.0 / 1440.0).abs() < 1e-9);
        let layout = layout_gantt(&d, &measure);
        assert!(layout.width > 0.0);
        // Task name with a colon.
        let d = gantt("gantt\nReview: phase 1 :a1, 2024-01-01, 3d\n");
        assert_eq!(d.tasks[0].name, "Review: phase 1");
        assert_eq!(d.tasks[0].end_day - d.tasks[0].start_day, 3);
        // after with multiple predecessors: starts at the latest end.
        let d = gantt(
            "gantt\n\
             A :a, 2024-01-01, 5d\n\
             B :b, 2024-01-01, 10d\n\
             C :c, after a b, 2d\n",
        );
        let c = d.tasks.iter().find(|t| t.name == "C").unwrap();
        let b = d.tasks.iter().find(|t| t.name == "B").unwrap();
        assert_eq!(c.start_day, b.end_day);
        // vert marker.
        let d = gantt(
            "gantt\n\
             Work :a1, 2024-01-01, 10d\n\
             Release :vert, v1, 2024-01-06, 0d\n",
        );
        assert_eq!(d.tasks[1].status, GanttStatus::Vert);
        let layout = layout_gantt(&d, &measure);
        assert_eq!(layout.verts.len(), 1);
        assert_eq!(layout.verts[0].1, "Release");
        let svg = gantt_to_svg(&layout);
        assert!(svg.contains("Release"));
        // Semicolons + strict fallback for junk / bad dates / dup ids.
        let d = gantt("gantt\nA :a, 2024-01-01, 2d; B :b, after a, 2d\n");
        assert_eq!(d.tasks.len(), 2);
        assert!(parse_diagram("mermaid", "gantt\nA :a, 2024-01-01, 2d\njunk line\n").is_err());
        assert!(parse_diagram("mermaid", "gantt\nA :a, 2024-02-31, 2d\n").is_err());
        assert!(parse_diagram(
            "mermaid",
            "gantt\nA :a, 2024-01-01, 2d\nB :a, 2024-01-03, 2d\n"
        )
        .is_err());
        assert!(parse_diagram(
            "mermaid",
            "gantt\nA :a, 2024-01-10, 2024-01-01\n"
        )
        .is_err());
        // tickInterval + inclusiveEndDates.
        let d = gantt(
            "gantt\ntickInterval 1week\ninclusiveEndDates\nA :a, 2024-01-01, 2024-01-03\n",
        );
        assert_eq!(d.tick_interval_days, Some(7));
        assert_eq!(d.tasks[0].end_day - d.tasks[0].start_day, 3);
    }

    #[test]
    fn probe_er_diagram() {
        let src = "erDiagram\n\
            CUSTOMER ||--o{ ORDER : places\n\
            ORDER ||--|{ LINE-ITEM : contains\n\
            CUSTOMER {\n\
                string name PK \"full name\"\n\
                string email UK\n\
            }\n\
            ORDER {\n\
                int id PK\n\
                int customer_id FK\n\
            }\n\
            PRODUCT }o..o{ ORDER : \"may appear in\"\n";
        assert_eq!(diagram_kind(src), Some(DiagramKind::Er));
        let d = match parse_diagram("mermaid", src).unwrap() {
            Diagram::Scene(d) => d,
            _ => panic!("expected Scene"),
        };
        assert!(d.width > 0.0 && d.height > 0.0);
        let texts: Vec<&str> = d
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        for want in [
            "CUSTOMER",
            "ORDER",
            "LINE-ITEM",
            "PRODUCT",
            "places",
            "contains",
            "may appear in",
            "1",
            "0..*",
            "1..*",
        ] {
            assert!(texts.contains(&want), "{want} in {texts:?}");
        }
        assert!(texts.iter().any(|t| t.contains("string name")));
        assert!(texts.iter().any(|t| t.contains("PK")));
        assert!(texts.iter().any(|t| t.contains("full name")));
        // Non-identifying relation is dashed.
        assert!(d.prims.iter().any(|p| matches!(
            p,
            ScenePrim::Polyline { dashed: true, .. }
        )));
        // SVG pipeline (HTML/PDF share it).
        let svg = diagram_to_svg("mermaid", src).expect("er svg");
        assert!(svg.contains("CUSTOMER") && svg.contains("places"));
        // Alias label + attribute keys combo.
        let d = match parse_diagram(
            "mermaid",
            "erDiagram\np[Person] {\nint id PK, FK\n}\np ||--|| q[Other] : is\n",
        )
        .unwrap()
        {
            Diagram::Scene(d) => d,
            _ => panic!("expected Scene"),
        };
        let texts: Vec<&str> = d
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"Person") && texts.contains(&"Other"));
        assert!(texts.iter().any(|t| t.contains("PK, FK")));
        // Garbage / bad cardinality / bad attribute fall back.
        assert!(parse_diagram("mermaid", "erDiagram\nCUSTOMER ||--o{ ORDER : x\njunk here\n").is_err());
        assert!(parse_diagram("mermaid", "erDiagram\nA ||--zz B : x\n").is_err());
        assert!(parse_diagram(
            "mermaid",
            "erDiagram\nA {\nstring name XX\n}\n"
        )
        .is_err());
        assert!(parse_diagram("mermaid", "erDiagram\n").is_err());
        // Title via frontmatter/title line through scene_input.
        let d = match parse_diagram(
            "mermaid",
            "erDiagram\ntitle Shop Schema\nA ||--o{ B : has\n",
        )
        .unwrap()
        {
            Diagram::Scene(d) => d,
            _ => panic!("expected Scene"),
        };
        assert_eq!(d.title.as_deref(), Some("Shop Schema"));
    }


    #[test]
    fn probe_official_examples_still_parse() {
        // Flowchart: styles, click, labelled long-form edges, chains.
        let d = flow(
            "flowchart LR\n\
             A[Hard edge] -->|Link text| B(Round edge)\n\
             B --> C{Decision}\n\
             C -->|One| D[Result one]\n\
             C -->|Two| E[Result two]\n\
             classDef fancy fill:#f9f,stroke:#333\n\
             class A fancy\n\
             click A \"https://example.com\" \"tooltip\"\n\
             style B fill:#bbf\n\
             linkStyle 0 stroke:#f00\n",
        );
        assert_eq!(d.nodes.len(), 5);
        let d = flow(
            "graph TD\nA -- text --> B\nB -. dotted .-> C\nC == thick ==> D\nD --- E\nE -.-> F\nF ==> G\n",
        );
        assert_eq!(d.nodes.len(), 7);
        assert_eq!(d.edges[0].label.as_deref(), Some("text"));
        // Sequence official-ish.
        let d = seq(
            "sequenceDiagram\n\
             participant Alice\n\
             participant Bob\n\
             Alice->>John: Hello John, how are you?\n\
             loop Healthcheck\n\
             John->>John: Fight against hypochondria\n\
             end\n\
             Note right of John: Rational thoughts!\n\
             John-->>Alice: Great!\n\
             John->>Bob: How about you?\n\
             Bob-->>John: Jolly good!\n",
            "mermaid",
        );
        assert_eq!(d.participants.len(), 3);
        // Class official-ish.
        let d = match parse_diagram(
            "mermaid",
            "classDiagram\n\
             Animal <|-- Duck\n\
             Animal <|-- Fish\n\
             Animal : +int age\n\
             Animal : +String gender\n\
             Animal: +isMammal()\n\
             Animal: +mate()\n\
             class Duck{\n+String beakColor\n+swim()\n+quack()\n}\n\
             class Fish{\n-int sizeInFeet\n-canEat()\n}\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => d,
            _ => panic!("expected Class"),
        };
        assert_eq!(d.classes.len(), 3);
        assert_eq!(d.relations.len(), 2);
        // State official-ish.
        let d = match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n\
             [*] --> Still\n\
             Still --> [*]\n\
             Still --> Moving\n\
             Moving --> Still\n\
             Moving --> Crash\n\
             Crash --> [*]\n",
        )
        .unwrap()
        {
            Diagram::State(d) => d,
            _ => panic!("expected State"),
        };
        assert_eq!(d.transitions.len(), 6);
        // Gantt official-ish.
        let d = gantt(
            "gantt\n\
             title A Gantt Diagram\n\
             dateFormat YYYY-MM-DD\n\
             section Section\n\
             A task :a1, 2014-01-01, 30d\n\
             Another task :after a1, 20d\n\
             section Another\n\
             Task in Another :2014-01-12, 12d\n\
             another task :24d\n",
        );
        assert_eq!(d.tasks.len(), 4);
        // ER official-ish is covered in probe_er_diagram; empty-lang
        // detection works too.
        assert!(matches!(
            parse_diagram("", "erDiagram\nA ||--o{ B : has\n"),
            Ok(Diagram::Scene(_))
        ));
    }

    #[test]
    fn probe_garbage_never_panics() {
        let inputs = [
            "graph TD\n\u{5f00}\u{59cb} --> \u{7ed3}\u{675f}\n",
            "graph TD\nA[\"unclosed --> B\n",
            "graph TD\nA@{ shape: } --> B\n",
            "graph TD\nA --> \u{1f600}\n",
            "sequenceDiagram\n\u{7532}->>\u{4e59}: hi\n",
            "sequenceDiagram\nA->>B: \u{1f600}; garbage\n",
            "classDiagram\nclass \u{7c7b} {\n+x\n}\n",
            "stateDiagram-v2\n\u{72b6}\u{6001} --> B\n",
            "gantt\nTask :a, 2024-13-01, 2d\n",
            "gantt\nTask :a, after, 2d\n",
            "erDiagram\n\u{5ba2}\u{6237} ||--o{ ORDER : x\n",
            "erDiagram\nA ||--o{ B : \u{1f600}\n",
            "graph TD\nA[/x --> B\n",
            "graph TD\nsubgraph\nA --> B\nend\n",
            "sequenceDiagram\nrect notacolor\nA->>B: x\nend\n",
            "classDiagram\nA \"1\" --> B extra tokens here\n",
        ];
        for src in inputs {
            // Must return (Ok or Err), never panic.
            let _ = parse_diagram("mermaid", src);
            let _ = diagram_to_svg("mermaid", src);
        }
    }



    #[test]
    fn chinese_ids_in_seq_class_state_er() {
        let d = seq(
            "sequenceDiagram\nparticipant 甲 as 客户\n甲->>乙: 请求\n乙-->>甲: 响应\n",
            "mermaid",
        );
        assert_eq!(d.participants.len(), 2);
        assert_eq!(d.participants[0].label, "客户");
        match parse_diagram("mermaid", "classDiagram\nclass 动物\n动物 <|-- 狗\n").unwrap() {
            Diagram::Class(d) => {
                assert!(d.classes.iter().any(|c| c.name == "动物"));
                assert_eq!(d.relations.len(), 1);
            }
            _ => panic!("expected Class"),
        }
        match parse_diagram(
            "mermaid",
            "stateDiagram-v2\n[*] --> 静止\n静止 --> 移动\n",
        )
        .unwrap()
        {
            Diagram::State(d) => {
                assert!(d.states.iter().any(|s| s.id == "静止"));
                assert_eq!(d.transitions.len(), 2);
            }
            _ => panic!("expected State"),
        }
        let svg = diagram_to_svg(
            "mermaid",
            "erDiagram\n客户 ||--o{ 订单 : 下单\n",
        )
        .expect("er with chinese ids");
        assert!(svg.contains("客户") && svg.contains("订单"), "{svg}");
    }

    #[test]
    fn pie_colon_labels_kept() {
        match parse_diagram(
            "mermaid",
            "pie\n\"A: B\" : 1\n\"C\" : 2\nD: E: 3\n",
        )
        .unwrap()
        {
            Diagram::Pie(d) => {
                assert_eq!(d.slices.len(), 3, "{:?}", d.slices);
                assert_eq!(d.slices[0].label, "A: B");
                assert_eq!(d.slices[2].label, "D: E");
            }
            _ => panic!("expected Pie"),
        }
    }

    #[test]
    fn official_syntax_batch() {
        // Subgraph with a different direction.
        let d = flow(
            "graph LR\nsubgraph S\ndirection TB\nA --> B\nend\nC --> A\n",
        );
        assert_eq!(d.subgraphs.len(), 1);
        assert_eq!(d.subgraphs[0].direction, Some(FlowDir::TB));
        let layout = layout_flowchart(&d, &measure);
        let pos: HashMap<&str, &PlacedNode> =
            layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert!(pos["B"].y > pos["A"].y, "TB members stack vertically");
        // Long edges + edge animation metadata.
        let d = flow("graph TD\nA =====> D\nA ------> C\nA e1@--> B\ne1@{ animate: true }\n");
        assert_eq!(d.edges.len(), 3);
        assert!(d.edges.iter().any(|e| e.style == EdgeStyle::Thick));
        // Sequence box grouping + database participant.
        let d = seq(
            "sequenceDiagram\nbox Aqua 前端\nparticipant A\nparticipant B\nend\nparticipant D@{ \"type\": \"database\", \"alias\": \"DB\" }\nA->>D: query\n",
            "mermaid",
        );
        assert_eq!(d.boxes.len(), 1);
        assert_eq!(d.boxes[0].label, "前端");
        assert_eq!(d.boxes[0].members, vec!["A".to_string(), "B".to_string()]);
        assert!(d
            .participants
            .iter()
            .any(|p| p.kind == ParticipantKind::Database && p.label == "DB"));
        let layout = layout_sequence(&d, &measure);
        assert_eq!(layout.boxes.len(), 1);
        let svg = sequence_to_svg(&layout);
        assert!(svg.contains("前端") && svg.contains("<ellipse"), "{svg}");
        // State concurrent regions.
        match parse_diagram(
            "mermaid",
            "stateDiagram-v2\nstate Outer {\n[*] --> A\n--\n[*] --> B\n}\n",
        )
        .unwrap()
        {
            Diagram::State(d) => {
                assert_eq!(d.composites[0].regions, 2);
                let layout = layout_state(&d, &measure);
                assert_eq!(layout.groups[0].separators.len(), 1);
            }
            _ => panic!("expected State"),
        }
        // Class generic with a space.
        match parse_diagram(
            "mermaid",
            "classDiagram\nclass Map~K, V~\nMap~K, V~ --> Entry\n",
        )
        .unwrap()
        {
            Diagram::Class(d) => {
                let map = d.classes.iter().find(|c| c.name == "Map").unwrap();
                assert_eq!(map.generic.as_deref(), Some("K, V"));
                assert_eq!(d.relations.len(), 1);
            }
            _ => panic!("expected Class"),
        }
        // ER direction.
        assert!(diagram_to_svg(
            "mermaid",
            "erDiagram\ndirection LR\nA ||--o{ B : x\nB ||--o{ C : y\n",
        )
        .is_some());
    }

    #[test]
    fn gantt_time_of_day_and_width_cap() {
        match parse_diagram(
            "mermaid",
            "gantt\ndateFormat YYYY-MM-DD HH:mm\nTask :a, 2026-01-01 09:00, 2h\nNext :b, after a, 1h\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => {
                assert!((d.tasks[0].start_frac - 9.0 / 24.0).abs() < 0.01, "{:?}", d.tasks[0]);
                assert!(d.tasks[1].start_frac > d.tasks[0].start_frac);
            }
            _ => panic!("expected Gantt"),
        }
        // ISO datetime even with the default date format.
        assert!(parse_diagram(
            "mermaid",
            "gantt\nTask :a, 2026-01-01 09:00, 2h\n",
        )
        .is_ok());
        // Huge durations do not produce a gigantic canvas.
        match parse_diagram(
            "mermaid",
            "gantt\nTask :a, 2026-01-01, 100000d\n",
        )
        .unwrap()
        {
            Diagram::Gantt(d) => {
                let layout = layout_gantt(&d, &measure);
                assert!(layout.width < 4200.0, "width {}", layout.width);
                assert!(layout.ticks.len() < 500);
            }
            _ => panic!("expected Gantt"),
        }
    }

    #[test]
    fn er_self_relation_and_box_avoidance() {
        // Self-relation draws a loop polyline above the box.
        match parse_diagram(
            "mermaid",
            "erDiagram\nEMPLOYEE ||--o{ EMPLOYEE : manages\n",
        )
        .unwrap()
        {
            Diagram::Scene(d) => {
                assert!(
                    d.prims.iter().any(|p| matches!(p, ScenePrim::Polyline { points, .. } if points.len() == 4)),
                    "{:?}",
                    d.prims
                );
            }
            _ => panic!("expected Scene"),
        }
        // A->C must route around B, not through it: no polyline
        // segment may cross B's box interior.
        match parse_diagram(
            "mermaid",
            "erDiagram\nA ||--o{ B : ab\nB ||--o{ C : bc\nA ||--o{ C : ac\n",
        )
        .unwrap()
        {
            Diagram::Scene(d) => {
                let rects: Vec<(f32, f32, f32, f32)> = d
                    .prims
                    .iter()
                    .filter_map(|p| match p {
                        ScenePrim::Rect { x, y, w, h, fill, .. } if fill == "#ffffff" => {
                            Some((*x, *y, *w, *h))
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(rects.len(), 3);
                for prim in &d.prims {
                    if let ScenePrim::Polyline { points, .. } = prim {
                        for seg in points.windows(2) {
                            let (a, b) = (seg[0], seg[1]);
                            for &(x, y, w, h) in &rects {
                                let crosses = if (a.1 - b.1).abs() < 0.01 {
                                    a.1 > y + 0.5
                                        && a.1 < y + h - 0.5
                                        && a.0.max(b.0) > x + 0.5
                                        && a.0.min(b.0) < x + w - 0.5
                                } else {
                                    a.0 > x + 0.5
                                        && a.0 < x + w - 0.5
                                        && a.1.max(b.1) > y + 0.5
                                        && a.1.min(b.1) < y + h - 0.5
                                };
                                assert!(!crosses, "segment {a:?}->{b:?} crosses box {x},{y},{w},{h}");
                            }
                        }
                    }
                }
            }
            _ => panic!("expected Scene"),
        }
    }

    #[test]
    fn scene_dark_theme_text_readable() {
        let svg = diagram_to_svg(
            "mermaid",
            "---\ntitle: T\nconfig:\n  theme: dark\n---\nerDiagram\nA ||--o{ B : ab\n",
        )
        .expect("dark er");
        // No near-black text/fills left on the dark background, and
        // pale entity headers became dark tints.
        assert!(!svg.contains("#111111"), "{svg}");
        assert!(!svg.contains("#dbe7f3"), "{svg}");
        assert!(svg.contains("#1e1e1e"), "{svg}");
        assert!(svg.contains("#eeeeee"), "{svg}");
        // Parsed prims are remapped too (GUI/PDF path).
        match parse_diagram(
            "mermaid",
            "---\nconfig:\n  theme: dark\n---\ngitGraph\ncommit\n",
        )
        .unwrap()
        {
            Diagram::Scene(d) => {
                assert!(
                    !d.prims.iter().any(|p| matches!(p, ScenePrim::Text { fill, .. } if fill == "#111111")),
                    "{:?}",
                    d.prims
                );
            }
            _ => panic!("expected Scene"),
        }
    }

    // ---- v13 track D probes ----

    #[test]
    fn probe_new_mermaid_kinds_render() {
        let cases: &[(&str, &str)] = &[
            (
                "quadrantChart\ntitle Reach\nx-axis Low --> High\ny-axis Low --> High\nquadrant-1 Expand\nquadrant-2 Promote\nquadrant-3 Re-evaluate\nquadrant-4 Improve\nCampaign A: [0.3, 0.6]\nCampaign B: [0.45, 0.23] radius: 12, color: #ff3300\n",
                "Campaign A",
            ),
            (
                "xychart-beta\ntitle \"Sales\"\nx-axis [jan, feb, mar]\ny-axis \"Revenue\" 0 --> 100\nbar [50, 60, 75]\nline [40, 55, 80]\n",
                "jan",
            ),
            (
                "xychart-beta horizontal\nx-axis [a, b]\nbar [3, 5]\n",
                "a",
            ),
            (
                "sankey-beta\n\"Coal, raw\",Electricity,25\nElectricity,Homes,20\nElectricity,Industry,5\n",
                "Coal, raw",
            ),
            (
                "timeline\ntitle History\nsection 2000s\n2002: LinkedIn\n2004: Facebook: Google\nsection 2010s\n2010: Instagram\n",
                "LinkedIn",
            ),
            (
                "C4Context\ntitle System\nPerson(user, \"User\", \"Uses it\")\nSystem(sys, \"System\", \"Core\")\nSystem_Ext(ext, \"External\")\nRel(user, sys, \"Uses\", \"HTTPS\")\nRel(sys, ext, \"Calls\")\n",
                "User",
            ),
            (
                "block-beta\ncolumns 3\nA[\"Alpha\"] B space C\nD:2 E\nA --> D\n",
                "Alpha",
            ),
            (
                "packet-beta\ntitle Packet\n0-15: \"Source Port\"\n16-31: \"Dest Port\"\n32-47: \"Length\"\n+16: \"Checksum\"\n",
                "Source Port",
            ),
            (
                "architecture-beta\ngroup api(cloud)[API]\nservice db(database)[DB] in api\nservice web(server)[Web] in api\ndb:L -- R:web\n",
                "DB",
            ),
            (
                "kanban\nTodo\n  [Write docs]@{ ticket: MC-1, priority: 'High' }\nDoing\n  [Ship it]\n",
                "Write docs",
            ),
            (
                "requirementDiagram\nrequirement req1 {\nid: 1\ntext: shall work\nrisk: high\nverifymethod: test\n}\nelement e1 {\ntype: simulation\n}\ne1 - satisfies -> req1\n",
                "req1",
            ),
            (
                "venn-beta\nset A[\"Cats\"]: 10\nset B[\"Dogs\"]: 8\nunion A,B[\"Both\"]: 3\n",
                "Cats",
            ),
        ];
        for (src, needle) in cases {
            let d = scene(src);
            let texts = scene_texts(&d);
            assert!(
                texts.iter().any(|t| t.contains(needle)),
                "missing {needle} in {texts:?} for {src:?}"
            );
            assert!(d.width > 0.0 && d.height > 0.0, "{src:?}");
            let svg = scene_to_svg(&d);
            assert!(svg.contains(needle), "svg missing {needle}: {src:?}");
        }
    }

    #[test]
    fn packet_bit_width_capped_no_overflow() {
        for src in [
            "packet-beta\n16-999999: \"huge\"\n",
            "packet-beta\n+1000000: \"huge\"\n",
            "packet-beta\n0-18446744073709551615: \"max\"\n",
            "packet-beta\n+18446744073709551615: \"max\"\n",
        ] {
            assert!(parse_diagram("mermaid", src).is_err(), "{src}");
        }
        // Normal packet still renders; output stays bounded.
        let svg = diagram_to_svg(
            "mermaid",
            "packet-beta\n0-15: \"Source Port\"\n16-31: \"Dest Port\"\n32-63: \"Data\"\n",
        )
        .unwrap();
        assert!(svg.contains("Source Port"), "{svg}");
        assert!(svg.len() < 100_000);
    }

    #[test]
    fn new_diagrams_nonfinite_and_negative_tolerant() {
        // quadrant NaN/inf must not emit cx="NaN".
        let svg = diagram_to_svg(
            "mermaid",
            "quadrantChart\nA: [NaN, 0.5]\nB: [1e999, -1e999]\n",
        )
        .unwrap();
        assert!(!svg.contains("NaN") && !svg.contains("inf"), "{svg}");
        // xychart 1e999: finite scales/ticks.
        let svg = diagram_to_svg(
            "mermaid",
            "xychart-beta\nbar [1, 1e999, 3]\nline [NaN, 2, 3]\n",
        )
        .unwrap();
        assert!(!svg.contains("NaN") && !svg.contains("inf"), "{svg}");
        // sankey: negative/zero/inf flows dropped, rest renders.
        let svg = diagram_to_svg(
            "mermaid",
            "sankey-beta\nA,B,10\nB,C,-5\nB,D,0\nB,E,1e999\n",
        )
        .unwrap();
        assert!(svg.contains("A (10)"), "{svg}");
        assert!(!svg.contains("inf"), "{svg}");
        // journey huge score: clamped finite, still rendered.
        let huge = "9".repeat(400);
        let svg = diagram_to_svg(
            "mermaid",
            &format!("journey\nsection S\nTask: {huge}: Me\n"),
        )
        .unwrap();
        assert!(!svg.contains("inf") && !svg.contains("NaN"), "{svg}");
    }

    #[test]
    fn probe_gitgraph_direction_order_cherry_parent() {
        // TB: commits advance downwards, lanes are columns.
        let tb = scene("gitGraph TB:\ncommit id: \"A\"\ncommit id: \"B\"\n");
        let ys: Vec<f32> = tb
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Circle { cy, .. } => Some(*cy),
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 2);
        assert!(ys[1] > ys[0], "TB commits go down: {ys:?}");
        // BT: first commit below the last.
        let bt = scene("gitGraph BT:\ncommit id: \"A\"\ncommit id: \"B\"\n");
        let ys: Vec<f32> = bt
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Circle { cy, .. } => Some(*cy),
                _ => None,
            })
            .collect();
        assert!(ys[0] > ys[1], "BT first commit lowest: {ys:?}");
        // branch order: explicit order 0 lane sits above main.
        let d = scene(
            "gitGraph\ncommit id: \"A\"\nbranch dev order: 0\ncommit id: \"B\"\ncheckout main\ncommit id: \"C\"\n",
        );
        let lane_y = |label: &str| {
            d.prims
                .iter()
                .find_map(|p| match p {
                    ScenePrim::Text { text, y, .. } if text == label => Some(*y),
                    _ => None,
                })
                .unwrap()
        };
        assert!(lane_y("dev") < lane_y("main"), "order 0 above main");
        // cherry-pick parent is drawn and labelled.
        let d = scene(
            "gitGraph\ncommit id: \"A\"\nbranch dev\ncommit id: \"B\"\ncommit id: \"C\"\ncheckout main\ncherry-pick id: \"C\" parent: \"B\"\n",
        );
        let texts = scene_texts(&d);
        assert!(
            texts.iter().any(|t| t.contains("parent: B")),
            "{texts:?}"
        );
        // Unknown cherry-pick parent degrades to a plain
        // cherry-pick instead of failing the whole diagram.
        let svg = diagram_to_svg(
            "mermaid",
            "gitGraph\ncommit id: \"A\"\ncherry-pick id: \"A\" parent: \"nope\"\n",
        )
        .expect("unknown parent degrades");
        assert!(svg.contains("cherry-pick A"), "{svg}");
    }

    #[test]
    fn probe_mindmap_shapes_and_icon() {
        let d = scene(
            "mindmap\n  root((Root))\n    A[Square]\n    B(Rounded)\n    C{{Hex}}\n    D))Bang((\n    E)Cloud(\n    F::icon(fa fa-book)\n    G\n      ::icon(fa fa-star)\n",
        );
        let texts = scene_texts(&d);
        for expected in ["Root", "Square", "Rounded", "Hex", "Bang", "Cloud", "F", "G"] {
            assert!(texts.contains(&expected), "missing {expected}: {texts:?}");
        }
        // v19: known icons render as glyphs (book/star), not names.
        assert!(
            texts.contains(&"\u{25a4}"),
            "inline icon glyph without eating label: {texts:?}"
        );
        assert!(
            texts.contains(&"\u{2605}"),
            "own-line icon attaches to previous node: {texts:?}"
        );
        let polys = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Polygon { .. }))
            .count();
        assert!(polys >= 3, "circle/hex/bang polygons: {polys}");
        let circles = d
            .prims
            .iter()
            .filter(|p| matches!(p, ScenePrim::Circle { .. }))
            .count();
        assert!(circles >= 2, "cloud bumps are circles: {circles}");
    }

    #[test]
    fn probe_journey_colon_roles_and_score_range() {
        let d = scene(
            "journey\ntitle T\nsection S\nReview: draft: 4: Alice, Bob\nShip: 7: Alice\nLate: -1: Bob\n",
        );
        let texts = scene_texts(&d);
        assert!(texts.contains(&"Review: draft"), "{texts:?}");
        assert!(texts.contains(&"Alice") && texts.contains(&"Bob"), "{texts:?}");
        assert!(texts.contains(&"7"), "raw out-of-range score shown: {texts:?}");
        assert!(
            texts.iter().any(|t| t.contains("out of 0-5")),
            "{texts:?}"
        );
        // Alice and Bob chips use different colours.
        let chip_fill = |name: &str| {
            d.prims.iter().find_map(|p| match p {
                ScenePrim::Text { text, fill, .. } if text == name => Some(fill.clone()),
                _ => None,
            })
        };
        assert_ne!(chip_fill("Alice"), chip_fill("Bob"));
    }

    #[test]
    fn probe_treemap_squarified_and_excluded() {
        // Extreme ratios: squarified keeps cells near-square instead
        // of one 93:1 slice.
        let mut src = String::from("treemap-beta\n\"Root\"\n  \"Big\": 1000\n");
        for i in 0..20 {
            src.push_str(&format!("  \"S{i}\": 10\n"));
        }
        let d = scene(&src);
        for p in &d.prims {
            if let ScenePrim::Rect { w, h, .. } = p {
                if *w > 30.0 && *h > 30.0 {
                    let aspect = (w / h).max(h / w);
                    assert!(aspect < 12.0, "cell aspect {aspect} ({w}x{h})");
                }
            }
        }
        // Zero/negative excluded with a footnote, chart still renders.
        let d = scene("treemap-beta\n\"Root\"\n  \"A\": 10\n  \"Z\": 0\n  \"N\": -3\n");
        let texts = scene_texts(&d);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Excluded") && t.contains("Z (0)") && t.contains("N (-3)")),
            "{texts:?}"
        );
        // All zero still renders.
        let d = scene("treemap-beta\n\"Root\"\n  \"A\": 0\n");
        assert!(scene_texts(&d).iter().any(|t| t.contains("Excluded")));
    }

    #[test]
    fn xychart_numeric_x_axis_labels() {
        let d = scene(
            "xychart-beta\ntitle \"Sales\"\nx-axis \"Month\" 0 --> 100\ny-axis \"Revenue\" 0 --> 100\nbar [50, 60, 75]\n",
        );
        let texts = scene_texts(&d);
        // Point labels are the axis values 0 / 50 / 100.
        assert!(texts.contains(&"0"), "{texts:?}");
        assert!(texts.contains(&"50"), "{texts:?}");
        assert!(texts.contains(&"100"), "{texts:?}");
        assert!(texts.contains(&"Month"), "{texts:?}");
        // No raw range text leaks as a category label.
        assert!(!texts.iter().any(|t| t.contains("-->")), "{texts:?}");
    }

    #[test]
    fn theme_variables_init_and_frontmatter() {
        // Init directive: primary/text/line colours reach the SVG.
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {'theme': 'base', 'themeVariables': {'primaryColor': '#ff0000', 'primaryTextColor': '#00ff00', 'lineColor': '#0000ff'}}}%%\ngraph TD\nA[One] --> B[Two]\n",
        )
        .expect("svg");
        assert!(svg.contains("#ff0000"), "primaryColor in svg");
        assert!(svg.contains("#00ff00"), "primaryTextColor in svg");
        assert!(svg.contains("#0000ff"), "lineColor in svg");
        // Frontmatter nested form.
        let svg = diagram_to_svg(
            "mermaid",
            "---\nconfig:\n  themeVariables:\n    primaryColor: '#123456'\n---\ngraph TD\nA --> B\n",
        )
        .expect("svg");
        assert!(svg.contains("#123456"), "frontmatter primaryColor");
        // Injection attempts are rejected, diagram still renders.
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {'themeVariables': {'primaryColor': 'red\"/><script>alert(1)</script>'}}}%%\ngraph TD\nA --> B\n",
        )
        .expect("svg");
        assert!(!svg.contains("<script>"), "no injection: {svg}");
        // Scene diagrams bake variables into prims.
        let d = scene(
            "%%{init: {'themeVariables': {'primaryTextColor': '#abcdef'}}}%%\nxychart-beta\nx-axis [a, b]\nbar [1, 2]\n",
        );
        assert_eq!(d.theme_vars.len(), 1);
        // B6 (v17 fix2): functional colours contain commas and
        // must not be truncated at the first one.
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {'themeVariables': {'primaryColor': 'rgb(255, 0, 0)', 'lineColor': 'hsl(120, 50%, 50%)', 'primaryTextColor': 'rgba(0, 0, 255, 0.5)'}}}%%\ngraph TD\nA[One] --> B[Two]\n",
        )
        .expect("svg");
        assert!(svg.contains("rgb(255, 0, 0)"), "rgb() kept whole: {svg}");
        assert!(svg.contains("hsl(120, 50%, 50%)"), "hsl() kept whole: {svg}");
        assert!(svg.contains("rgba(0, 0, 255, 0.5)"), "rgba() kept whole: {svg}");
        // B6: palette remapping must not rewrite a user label
        // that literally reads as a palette colour.
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {'themeVariables': {'primaryTextColor': '#00ff00'}}}%%\ngraph TD\nA[#111111] --> B[Two]\n",
        )
        .expect("svg");
        assert!(svg.contains(">#111111<"), "label text untouched: {svg}");
        assert!(svg.contains("fill=\"#00ff00\""), "text colour applied: {svg}");
    }

    #[test]
    fn sankey_cycle_and_treemap_excluded_nested() {
        // Cycle: layout still produced, no hang.
        let d = scene("sankey-beta\nA,B,10\nB,C,5\nC,B,2\nC,D,3\n");
        assert!(!d.prims.is_empty());
        // B3 (v17 fix2): a pure cycle spreads over columns
        // instead of stacking every node at one x.
        let d = scene("sankey-beta\nA,B,10\nB,C,5\nC,A,2\n");
        let xs: Vec<f32> = d
            .prims
            .iter()
            .filter_map(|p| match p {
                ScenePrim::Rect { x, w, .. } if (*w - 18.0).abs() < 0.01 => Some(*x),
                _ => None,
            })
            .collect();
        assert_eq!(xs.len(), 3, "three node rects: {xs:?}");
        assert!(
            xs.iter().any(|x| (x - xs[0]).abs() > 1.0),
            "cycle nodes not all in one column: {xs:?}"
        );
        // Excluded subtree reported once at its topmost node.
        let d = scene(
            "treemap-beta\n\"Root\"\n  \"Keep\": 10\n  \"Drop\"\n    \"DropChild\": 0\n",
        );
        let texts = scene_texts(&d);
        let note = texts
            .iter()
            .find(|t| t.contains("Excluded"))
            .expect("excluded note");
        assert!(note.contains("Drop"), "{note}");
        assert!(!note.contains("DropChild"), "child not repeated: {note}");
    }

    #[test]
    fn probe_scene_stroke_width_variable() {
        let scene = SceneDiagram {
            title: None,
            theme: None,
            theme_vars: Vec::new(),
            width: 200.0,
            height: 120.0,
            prims: vec![
                ScenePrim::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 50.0,
                    h: 30.0,
                    rx: 0.0,
                    fill: "#ffffff".into(),
                    stroke: "#000000".into(),
                    stroke_width: 4.0,
                },
                ScenePrim::Circle {
                    cx: 100.0,
                    cy: 50.0,
                    r: 20.0,
                    fill: "#ffffff".into(),
                    stroke: "#000000".into(),
                    stroke_width: 0.5,
                },
                ScenePrim::Polygon {
                    points: vec![(0.0, 0.0), (10.0, 0.0), (5.0, 10.0)],
                    fill: "#ffffff".into(),
                    stroke: "#000000".into(),
                    stroke_width: 2.5,
                },
            ],
        };
        let svg = scene_to_svg(&scene);
        assert!(svg.contains("stroke-width=\"4.0\""), "{svg}");
        assert!(svg.contains("stroke-width=\"0.5\""), "{svg}");
        assert!(svg.contains("stroke-width=\"2.5\""), "{svg}");
    }

    #[test]
    fn probe_flowchart_style_directives_and_init_theme() {
        let d = flow(
            "flowchart TD\n\
             classDef fancy fill:#f9f,stroke:#333,stroke-width:4px,color:#123456\n\
             classDef default fill:#eeeeee\n\
             A:::fancy --> B\n\
             B --> C\n\
             class C fancy\n\
             style B fill:#00ff00\n\
             linkStyle 0 stroke:#ff0000,stroke-width:3px\n\
             linkStyle default stroke:#0000ff\n",
        );
        let by_id: HashMap<&str, &FlowNode> =
            d.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert_eq!(by_id["A"].style.fill.as_deref(), Some("#f9f"));
        assert_eq!(by_id["A"].style.stroke_width, Some(4.0));
        assert_eq!(by_id["A"].style.color.as_deref(), Some("#123456"));
        assert_eq!(by_id["B"].style.fill.as_deref(), Some("#00ff00"));
        assert_eq!(by_id["C"].style.fill.as_deref(), Some("#f9f"));
        assert_eq!(d.edges[0].link_style.stroke.as_deref(), Some("#ff0000"));
        assert_eq!(d.edges[0].link_style.stroke_width, Some(3.0));
        assert_eq!(d.edges[1].link_style.stroke.as_deref(), Some("#0000ff"));
        let svg = diagram_to_svg(
            "mermaid",
            "flowchart TD\nclassDef fancy fill:#f9f,stroke:#333\nA:::fancy --> B\nlinkStyle 0 stroke:#ff0000\n",
        )
        .unwrap();
        assert!(svg.contains("#f9f"), "{svg}");
        assert!(svg.contains("#ff0000"), "{svg}");
        // init directive theme applies.
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {'theme': 'dark'}}%%\nflowchart TD\nA --> B\n",
        )
        .unwrap();
        assert!(svg.contains("#1e1e1e"), "dark bg from init: {svg}");
        let svg = diagram_to_svg(
            "mermaid",
            "%%{init: {\"theme\": \"dark\"}}%%\ngitGraph\ncommit\n",
        )
        .unwrap();
        assert!(svg.contains("#1e1e1e"), "dark scene bg from init: {svg}");
    }

    #[test]
    fn probe_class_state_style_directives() {
        let svg = diagram_to_svg(
            "mermaid",
            "classDiagram\nclass Animal\nclass Dog\nclassDef fancy fill:#f9f,stroke:#333\ncssClass \"Animal\" fancy\nstyle Dog fill:#00ff00\nAnimal <|-- Dog\n",
        )
        .unwrap();
        assert!(svg.contains("#f9f"), "{svg}");
        assert!(svg.contains("#00ff00"), "{svg}");
        let svg = diagram_to_svg(
            "mermaid",
            "stateDiagram-v2\n[*] --> Idle\nIdle --> Running\nclassDef hot fill:#ffcccc,stroke:#900\nclass Running hot\nstyle Idle fill:#ccffcc\n",
        )
        .unwrap();
        assert!(svg.contains("#ffcccc"), "{svg}");
        assert!(svg.contains("#ccffcc"), "{svg}");
    }

    #[test]
    fn probe_flowchart_js_parallel_label_drops_direction() {
        let d = match parse_diagram(
            "flow",
            "st=>start: Start\np1=>parallel: Split\nop1=>operation: One\nop2=>operation: Two\ne=>end: End\nst->p1\np1(path1, bottom)->op1\np1(path2, right)->op2\nop1->e\nop2->e\n",
        )
        .expect("flowchart.js parallel")
        {
            Diagram::Flow(d) => d,
            _ => panic!("expected Flow"),
        };
        let labels: Vec<&str> = d
            .edges
            .iter()
            .filter_map(|e| e.label.as_deref())
            .collect();
        assert!(labels.contains(&"path1"), "{labels:?}");
        assert!(labels.contains(&"path2"), "{labels:?}");
        assert!(
            !labels.iter().any(|l| l.contains("bottom") || l.contains("right")),
            "{labels:?}"
        );
    }

}
