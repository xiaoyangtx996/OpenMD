//! egui vector drawing for diagrams (Mermaid flowchart / sequence /
//! gantt / pie / class / state, flowchart.js, js-sequence, plus the
//! scene-based gitGraph / mindmap / journey / radar / treemap), on top
//! of openmd-markdown's diagram layout model. Returns `false` from
//! [`draw_diagram`] when the source does not parse, so the caller can
//! fall back to a code block.

use egui::{
    Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2,
};
use openmd_markdown::diagram::{
    layout_class, layout_flowchart, layout_gantt, layout_pie, layout_sequence,
    layout_state, parse_diagram, ClassLayout, ClassRelKind, Diagram, EdgeEnd, FlowLayout,
    FlowShape, GanttLayout, GanttRow, GanttStatus, ParticipantKind, PieLayout, SceneAnchor,
    SceneDiagram, ScenePrim, SeqLayout, SeqMessageKind, SeqRow, StateKind, StateLayout,
};

struct Palette {
    fill: Color32,
    stroke: Color32,
    /// Sequence actor border (much paler than flowchart
    /// node borders in Typora, R4 D-46).
    actor_stroke: Color32,
    text: Color32,
    title: Color32,
    edge: Color32,
    note_fill: Color32,
    activate_fill: Color32,
    background: Option<Color32>,
}

/// Overlay Mermaid `themeVariables` on the GUI palette (B6,
/// v17 fix2): export applied them to the SVG while the GUI
/// preview ignored them for non-scene diagrams, so preview
/// and export disagreed. Mapping mirrors the SVG remap in
/// openmd-markdown (`apply_svg_theme_vars`).
fn palette_with_theme_vars(mut pal: Palette, vars: &[(String, String)]) -> Palette {
    let get = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str()))
            .and_then(scene_color)
    };
    if let Some(c) = get(&["primaryColor", "mainBkg"]) {
        pal.fill = c;
    }
    if let Some(c) = get(&["primaryTextColor", "textColor", "nodeTextColor"]) {
        pal.text = c;
        pal.title = c;
    }
    if let Some(c) = get(&["titleColor"]) {
        pal.title = c;
    }
    if let Some(c) = get(&["primaryBorderColor", "nodeBorder"]) {
        pal.stroke = c;
        pal.actor_stroke = c;
    }
    if let Some(c) = get(&["lineColor"]) {
        pal.edge = c;
    }
    if let Some(c) = get(&["tertiaryColor"]) {
        pal.note_fill = c;
    }
    if let Some(c) = get(&["secondaryColor", "clusterBkg"]) {
        pal.activate_fill = c;
    }
    pal.background = get(&["background"]);
    pal
}

fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            fill: Color32::from_rgb(0x2b, 0x2b, 0x30),
            stroke: Color32::from_rgb(0x8a, 0x8a, 0x95),
            actor_stroke: Color32::from_rgb(0x8a, 0x8a, 0x95),
            text: Color32::from_rgb(0xe8, 0xe8, 0xec),
            edge: Color32::from_rgb(0x9a, 0x9a, 0xa5),
            title: Color32::from_rgb(0xe8, 0xe8, 0xec),
            note_fill: Color32::from_rgb(0x3a, 0x32, 0x1e),
            activate_fill: Color32::from_rgb(0x4a, 0x4a, 0x55),
            background: None,
        }
    } else {
        Palette {
            fill: Color32::from_rgb(0xec, 0xec, 0xff),
            // Node border #C9B7ED in Typora (R4 D-46), not
            // Mermaid's stock #9370DB.
            stroke: Color32::from_rgb(0xc9, 0xb7, 0xed),
            actor_stroke: Color32::from_rgb(0xdd, 0xd6, 0xf7),
            text: Color32::from_rgb(0x11, 0x11, 0x11),
            edge: Color32::from_rgb(0x55, 0x55, 0x55),
            title: Color32::from_rgb(0x11, 0x11, 0x11),
            note_fill: Color32::from_rgb(0xff, 0xf8, 0xdc),
            activate_fill: Color32::from_rgb(0xdd, 0xdd, 0xdd),
            background: None,
        }
    }
}

fn measure(ui: &Ui, text: &str) -> f32 {
    ui.fonts(|f| {
        f.layout_no_wrap(
            text.to_owned(),
            FontId::new(15.0, FontFamily::Proportional),
            Color32::WHITE,
        )
        .size()
        .x
    })
}

enum DrawPlan {
    Flow(FlowLayout),
    Seq(SeqLayout, Vec<f32>),
    Gantt(GanttLayout),
    Pie(PieLayout),
    Class(ClassLayout),
    State(StateLayout),
    Scene(SceneDiagram),
}

/// Layout plan plus the diagram's own frontmatter theme, if any
/// (it overrides the app theme, matching the SVG export).
fn plan(ui: &Ui, lang: &str, src: &str) -> Option<(DrawPlan, Option<String>, Vec<(String, String)>)> {
    let diagram = parse_diagram(lang, src).ok()?;
    let theme = match &diagram {
        Diagram::Flow(d) => d.theme.clone(),
        Diagram::Seq(d) => d.theme.clone(),
        Diagram::Gantt(d) => d.theme.clone(),
        Diagram::Pie(d) => d.theme.clone(),
        Diagram::Class(d) => d.theme.clone(),
        Diagram::State(d) => d.theme.clone(),
        Diagram::Scene(d) => d.theme.clone(),
    };
    let theme_vars = match &diagram {
        Diagram::Flow(d) => d.theme_vars.clone(),
        Diagram::Seq(d) => d.theme_vars.clone(),
        Diagram::Gantt(d) => d.theme_vars.clone(),
        Diagram::Pie(d) => d.theme_vars.clone(),
        Diagram::Class(d) => d.theme_vars.clone(),
        Diagram::State(d) => d.theme_vars.clone(),
        Diagram::Scene(d) => d.theme_vars.clone(),
    };
    let plan = match diagram {
        Diagram::Flow(d) => DrawPlan::Flow(layout_flowchart(&d, &|t| measure(ui, t))),
        Diagram::Seq(d) => {
            let widths: Vec<f32> = d
                .participants
                .iter()
                .map(|p| measure(ui, &p.label) + 24.0)
                .collect();
            DrawPlan::Seq(layout_sequence(&d, &|t| measure(ui, t)), widths)
        }
        Diagram::Gantt(d) => DrawPlan::Gantt(layout_gantt(&d, &|t| measure(ui, t))),
        Diagram::Pie(d) => DrawPlan::Pie(layout_pie(&d, &|t| measure(ui, t))),
        Diagram::Class(d) => DrawPlan::Class(layout_class(&d, &|t| measure(ui, t))),
        Diagram::State(d) => DrawPlan::State(layout_state(&d, &|t| measure(ui, t))),
        // Scene diagrams arrive already laid out in absolute coords.
        Diagram::Scene(d) => DrawPlan::Scene(d),
    };
    Some((plan, theme, theme_vars))
}

// ---------------------------------------------------------------------
// Plan cache (v13): parse + layout used to run on *every frame* for
// every visible diagram — a 3000-node flowchart cost tens of ms per
// frame just re-deriving the same layout, so scrolling/typing next
// to a large diagram stuttered badly. The plan depends only on
// (lang, src) and the fixed 15px label font, so it is cached by
// content hash; drawing then only emits shapes (culled to the
// clip rect in draw_flow / draw_scene). Bounded LRU: at most
// MAX_CACHED_PLANS entries and ~2 MiB of source text, least
// recently used evicted first (the old 8-entry FIFO thrashed on
// diagram-dense pages: scrolling past 8 diagrams re-parsed and
// re-laid-out every diagram on the way back). A single huge
// source is still cached (that is exactly the case that matters).
// ---------------------------------------------------------------------

const MAX_CACHED_PLANS: usize = 64;
const MAX_CACHED_PLAN_SRC_BYTES: usize = 2 << 20;

type CachedPlan = std::rc::Rc<(DrawPlan, Option<String>, Vec<(String, String)>)>;

thread_local! {
    static PLAN_CACHE: std::cell::RefCell<Vec<(u64, String, String, CachedPlan)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn plan_cached(ui: &Ui, lang: &str, src: &str) -> Option<CachedPlan> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    lang.hash(&mut hasher);
    src.hash(&mut hasher);
    let key = hasher.finish();
    if let Some(hit) = PLAN_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let pos = cache
            .iter()
            .position(|(k, l, s, _)| *k == key && l == lang && s == src)?;
        // LRU touch so on-screen diagrams survive eviction.
        let entry = cache.remove(pos);
        let hit = entry.3.clone();
        cache.push(entry);
        Some(hit)
    }) {
        return Some(hit);
    }
    let computed = std::rc::Rc::new(plan(ui, lang, src)?);
    PLAN_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|(k, l, s, _)| !(*k == key && l == lang && s == src));
        cache.push((key, lang.to_string(), src.to_string(), computed.clone()));
        let mut bytes: usize = cache.iter().map(|(_, _, s, _)| s.len()).sum();
        while cache.len() > 1
            && (cache.len() > MAX_CACHED_PLANS || bytes > MAX_CACHED_PLAN_SRC_BYTES)
        {
            bytes -= cache[0].2.len();
            cache.remove(0);
        }
    });
    Some(computed)
}

/// Draw the diagram; returns `(drawn, link_rects)` where link_rects
/// are clickable class-diagram `click`/`link` targets (screen rect +
/// URL, http/https/mailto only). `drawn` is false when the source
/// does not parse.
pub fn draw_diagram(
    ui: &mut Ui,
    lang: &str,
    src: &str,
    dark: bool,
) -> (bool, Vec<(Rect, String)>) {
    let Some(cached) = plan_cached(ui, lang, src) else {
        return (false, Vec::new());
    };
    let (p, theme, theme_vars) = &*cached;
    // A frontmatter `config.theme` wins over the app theme, as in
    // the SVG export: `dark` is dark, any other named theme is a
    // light palette.
    let dark = match theme.as_deref() {
        Some(t) => t.eq_ignore_ascii_case("dark"),
        None => dark,
    };
    let (w, h) = match &p {
        DrawPlan::Flow(l) => (l.width, l.height),
        DrawPlan::Seq(l, _) => (l.width, l.height),
        DrawPlan::Gantt(l) => (l.width, l.height),
        DrawPlan::Pie(l) => (l.width, l.height),
        DrawPlan::Class(l) => (l.width, l.height),
        DrawPlan::State(l) => (l.width, l.height),
        DrawPlan::Scene(l) => (l.width, l.height),
    };
    // Pie charts render larger and centred (Typora ~375px
    // diameter vs the layout's 220px), scaled down to fit a
    // narrow column instead of overflowing it.
    let (pie_scale, _pie_offset_x) = match &p {
        DrawPlan::Pie(l) => {
            let avail = ui.available_width().max(120.0);
            let want = 375.0 / (2.0 * l.r);
            let scale = want.min(avail / l.width).max(0.4);
            let offset = ((avail - l.width * scale) / 2.0).max(0.0);
            (scale, offset)
        }
        _ => (1.0, 0.0),
    };
    let avail_w = ui.available_width();
    let (alloc_rect, _) =
        ui.allocate_exact_size(Vec2::new(avail_w.max(w * pie_scale), h * pie_scale), Sense::hover());
    let centre_dx = ((avail_w - w * pie_scale) / 2.0).max(0.0);
    let rect = egui::Rect::from_min_size(
        alloc_rect.min + Vec2::new(centre_dx, 0.0),
        Vec2::new(w * pie_scale, h * pie_scale),
    );
    let painter = ui.painter();
    let pal = palette_with_theme_vars(palette(dark), theme_vars);
    if let Some(bg) = pal.background {
        if !matches!(p, DrawPlan::Scene(_)) {
            painter.rect_filled(rect, 4.0, bg);
        }
    }
    let mut links = Vec::new();
    match p {
        DrawPlan::Flow(l) => draw_flow(&painter, l, rect.min, &pal),
        DrawPlan::Seq(l, widths) => draw_seq(&painter, l, rect.min, &pal, widths),
        DrawPlan::Gantt(l) => draw_gantt(&painter, l, rect.min, &pal),
        DrawPlan::Pie(l) => draw_pie(
            &painter,
            l,
            rect.min,
            &pal,
            pie_scale,
        ),
        DrawPlan::Class(l) => links = draw_class(&painter, l, rect.min, &pal),
        DrawPlan::State(l) => draw_state(&painter, l, rect.min, &pal),
        DrawPlan::Scene(l) => draw_scene(&painter, l, rect.min, dark),
    }
    (true, links)
}

fn font() -> FontId {
    FontId::new(15.0, FontFamily::Proportional)
}

fn text_centered(painter: &Painter, pos: Pos2, text: &str, color: Color32) {
    painter.text(pos, Align2::CENTER_CENTER, text, font(), color);
}

/// Centre a possibly multi-line label (`\n` separated) in `rect`.
fn label_centered(painter: &Painter, rect: Rect, text: &str, color: Color32) {
    let lines: Vec<&str> = text.split('\n').collect();
    let line_h = 18.0;
    let total = line_h * lines.len() as f32;
    let mut y = rect.center().y - total / 2.0 + line_h / 2.0;
    for line in lines {
        if !line.is_empty() {
            text_centered(painter, Pos2::new(rect.center().x, y), line, color);
        }
        y += line_h;
    }
}

fn arrowhead(painter: &Painter, tip: Pos2, dir: Vec2, color: Color32) {
    if dir.length_sq() < 0.01 {
        return;
    }
    let d = dir.normalized();
    let n = Vec2::new(-d.y, d.x);
    let base = tip - d * 9.0;
    painter.add(Shape::convex_polygon(
        vec![tip, base + n * 4.5, base - n * 4.5],
        color,
        Stroke::NONE,
    ));
}

fn dashed_line(painter: &Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    let total = (b - a).length();
    if total < 1.0 {
        return;
    }
    let dir = (b - a) / total;
    let mut t = 0.0;
    while t < total {
        let end = (t + 6.0).min(total);
        painter.line_segment([a + dir * t, a + dir * end], stroke);
        t = end + 4.0;
    }
}

/// Draw a frontmatter/`title` heading centred in the 34px band the
/// layout reserves at the top (same position as `svg_title` and the
/// gantt/pie titles: 16px, centred, faux-bold second pass).
fn draw_title(painter: &Painter, origin: Pos2, width: f32, title: &Option<String>, pal: &Palette) {
    if let Some(title) = title {
        if !title.is_empty() {
            let pos = origin + Vec2::new(width / 2.0, 22.0);
            text_sized(painter, pos, title, 16.0, pal.title, Align2::CENTER_CENTER);
            text_sized(
                painter,
                pos + Vec2::new(0.6, 0.0),
                title,
                16.0,
                pal.title,
                Align2::CENTER_CENTER,
            );
        }
    }
}

fn draw_flow(painter: &Painter, layout: &FlowLayout, origin: Pos2, pal: &Palette) {
    // Viewport culling (v13): a 3000-node flowchart is far taller
    // than the window; emitting shapes (and text galleys) for
    // off-screen nodes every frame is the remaining per-frame
    // cost after the plan cache. The clip rect is expanded so
    // partially-visible shapes and edge labels still draw.
    let clip = painter.clip_rect().expand(80.0);
    draw_title(painter, origin, layout.width, &layout.title, pal);
    // Subgraph containers behind everything.
    for g in &layout.groups {
        let rect = Rect::from_min_size(origin + Vec2::new(g.x, g.y), Vec2::new(g.w, g.h));
        if !rect.intersects(clip) {
            continue;
        }
        painter.rect_filled(
            rect,
            4.0,
            g.style
                .fill
                .as_deref()
                .and_then(scene_color)
                .unwrap_or(Color32::from_rgba_unmultiplied(0x88, 0x88, 0x88, 0x14)),
        );
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(
                g.style.stroke_width.unwrap_or(1.0),
                g.style
                    .stroke
                    .as_deref()
                    .and_then(scene_color)
                    .unwrap_or(pal.stroke),
            ),
            egui::StrokeKind::Middle,
        );
        text_sized(
            painter,
            Pos2::new(rect.left() + 10.0, rect.top() + 12.0),
            &g.title,
            14.0,
            pal.text,
            Align2::LEFT_CENTER,
        );
    }
    // Edges first so nodes draw over them.
    for e in &layout.edges {
        if e.points.len() < 2
            || e.style == openmd_markdown::diagram::EdgeStyle::Invisible
        {
            continue;
        }
        let pts: Vec<Pos2> = e
            .points
            .iter()
            .map(|(x, y)| origin + Vec2::new(*x, *y))
            .collect();
        let bbox = pts
            .iter()
            .fold(Rect::from_min_max(pts[0], pts[0]), |r, p| {
                r.union(Rect::from_min_max(*p, *p))
            });
        if !bbox.intersects(clip) {
            continue;
        }
        let edge_color = e
            .link_style
            .stroke
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.edge);
        let estroke = Stroke::new(
            e.link_style.stroke_width.unwrap_or(match e.style {
                openmd_markdown::diagram::EdgeStyle::Thick => 3.0,
                _ => 1.5,
            }),
            edge_color,
        );
        for w in pts.windows(2) {
            if matches!(e.style, openmd_markdown::diagram::EdgeStyle::Dashed) {
                dashed_line(painter, w[0], w[1], estroke);
            } else {
                painter.line_segment([w[0], w[1]], estroke);
            }
        }
        let n = pts.len();
        let draw_end = |tip: Pos2, dir: Vec2, end: EdgeEnd| match end {
            EdgeEnd::Arrow => arrowhead(painter, tip, dir, pal.edge),
            EdgeEnd::Circle => {
                painter.circle_filled(tip, 5.0, pal.fill);
                painter.circle_stroke(tip, 5.0, Stroke::new(1.5_f32, pal.edge));
            }
            EdgeEnd::Cross => {
                let s = Stroke::new(1.5_f32, pal.edge);
                painter.line_segment(
                    [tip + Vec2::new(-5.0, -5.0), tip + Vec2::new(5.0, 5.0)],
                    s,
                );
                painter.line_segment(
                    [tip + Vec2::new(-5.0, 5.0), tip + Vec2::new(5.0, -5.0)],
                    s,
                );
            }
            EdgeEnd::None => {}
        };
        draw_end(pts[n - 1], pts[n - 1] - pts[n - 2], e.end_end);
        draw_end(pts[0], pts[0] - pts[1], e.start_end);
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let (mx, my) = if pts.len() == 4 {
                    ((pts[1].x + pts[2].x) / 2.0, (pts[1].y + pts[2].y) / 2.0)
                } else {
                    (
                        (pts[0].x + pts[n - 1].x) / 2.0,
                        (pts[0].y + pts[n - 1].y) / 2.0,
                    )
                };
                // Mermaid edge labels sit on a grey chip
                // (R3 D-46).
                let label_w = painter
                    .layout_no_wrap(
                        label.clone(),
                        egui::FontId::proportional(14.0),
                        pal.text,
                    )
                    .size()
                    .x;
                painter.rect_filled(
                    Rect::from_center_size(
                        Pos2::new(mx, my - 10.0),
                        Vec2::new(label_w + 8.0, 20.0),
                    ),
                    2.0,
                    if pal.text.r() > 128 {
                        Color32::from_rgb(0x2e, 0x30, 0x33)
                    } else {
                        Color32::from_rgb(0xe8, 0xe8, 0xe8)
                    },
                );
                text_centered(painter, Pos2::new(mx, my - 10.0), label, pal.text);
            }
        }
    }
    for node in &layout.nodes {
        let rect = Rect::from_min_size(
            origin + Vec2::new(node.x, node.y),
            Vec2::new(node.w, node.h),
        );
        if !rect.intersects(clip) {
            continue;
        }
        let cx = rect.center().x;
        let cy = rect.center().y;
        let fill_c = node
            .style
            .fill
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.fill);
        // R5 D-46: a 1.5px middle stroke at fractional
        // coords blended #C9B7ED down to #D7C9F2 in
        // screenshots; 2px inside keeps full-coverage
        // border pixels like Typora's SVG stroke.
        let stroke = Stroke::new(
            node.style.stroke_width.unwrap_or(2.0),
            node.style
                .stroke
                .as_deref()
                .and_then(scene_color)
                .unwrap_or(pal.stroke),
        );
        let text_c = node
            .style
            .color
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.text);
        match node.shape {
            FlowShape::Rect => {
                painter.rect_filled(rect, 0.0, fill_c);
                painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
            }
            FlowShape::Round => {
                painter.rect_filled(rect, 8.0, fill_c);
                painter.rect_stroke(rect, 8.0, stroke, egui::StrokeKind::Inside);
            }
            FlowShape::Diamond => {
                let pts = vec![
                    Pos2::new(cx, rect.top()),
                    Pos2::new(rect.right(), cy),
                    Pos2::new(cx, rect.bottom()),
                    Pos2::new(rect.left(), cy),
                ];
                painter.add(Shape::convex_polygon(pts, fill_c, stroke));
            }
            FlowShape::Circle => {
                let r = (node.w / 2.0).min(node.h / 2.0);
                painter.circle_filled(Pos2::new(cx, cy), r, fill_c);
                painter.circle_stroke(Pos2::new(cx, cy), r, stroke);
            }
            FlowShape::Subroutine => {
                painter.rect_filled(rect, 0.0, fill_c);
                painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
                painter.line_segment(
                    [
                        Pos2::new(rect.left() + 8.0, rect.top()),
                        Pos2::new(rect.left() + 8.0, rect.bottom()),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        Pos2::new(rect.right() - 8.0, rect.top()),
                        Pos2::new(rect.right() - 8.0, rect.bottom()),
                    ],
                    stroke,
                );
            }
            FlowShape::Parallelogram => {
                let slant = 10.0;
                let pts = vec![
                    Pos2::new(rect.left() + slant, rect.top()),
                    Pos2::new(rect.right(), rect.top()),
                    Pos2::new(rect.right() - slant, rect.bottom()),
                    Pos2::new(rect.left(), rect.bottom()),
                ];
                painter.add(Shape::convex_polygon(pts, fill_c, stroke));
            }
            FlowShape::Stadium => {
                painter.rect_filled(rect, rect.height() / 2.0, fill_c);
                painter.rect_stroke(
                    rect,
                    rect.height() / 2.0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
            FlowShape::DoubleCircle => {
                let r = (node.w / 2.0).min(node.h / 2.0);
                painter.circle_filled(Pos2::new(cx, cy), r, fill_c);
                painter.circle_stroke(Pos2::new(cx, cy), r, stroke);
                painter.circle_stroke(Pos2::new(cx, cy), (r - 5.0).max(1.0), stroke);
            }
            FlowShape::Cylinder => {
                painter.rect_filled(rect, 0.0, fill_c);
                painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
                // Ellipse top approximated as a polygon (egui has
                // no ellipse shape).
                let pts: Vec<Pos2> = (0..24)
                    .map(|i| {
                        let a = i as f32 / 24.0 * std::f32::consts::TAU;
                        Pos2::new(
                            cx + a.cos() * node.w / 2.0,
                            rect.top() + 8.0 + a.sin() * 8.0,
                        )
                    })
                    .collect();
                painter.add(Shape::convex_polygon(pts, fill_c, stroke));
            }
            FlowShape::Hexagon | FlowShape::Trapezoid | FlowShape::Flag => {
                let k = 14.0f32.min(node.w / 3.0);
                let pts = match node.shape {
                    FlowShape::Hexagon => vec![
                        Pos2::new(rect.left() + k, rect.top()),
                        Pos2::new(rect.right() - k, rect.top()),
                        Pos2::new(rect.right(), cy),
                        Pos2::new(rect.right() - k, rect.bottom()),
                        Pos2::new(rect.left() + k, rect.bottom()),
                        Pos2::new(rect.left(), cy),
                    ],
                    FlowShape::Trapezoid => vec![
                        Pos2::new(rect.left() + k, rect.top()),
                        Pos2::new(rect.right() - k, rect.top()),
                        Pos2::new(rect.right(), rect.bottom()),
                        Pos2::new(rect.left(), rect.bottom()),
                    ],
                    _ => vec![
                        Pos2::new(rect.left(), rect.top()),
                        Pos2::new(rect.right(), rect.top()),
                        Pos2::new(rect.right() - k, cy),
                        Pos2::new(rect.right(), rect.bottom()),
                        Pos2::new(rect.left(), rect.bottom()),
                    ],
                };
                painter.add(Shape::convex_polygon(pts, fill_c, stroke));
            }
        }
        label_centered(painter, rect, &node.label, text_c);
    }
}

fn draw_seq(
    painter: &Painter,
    layout: &SeqLayout,
    origin: Pos2,
    pal: &Palette,
    _part_widths: &[f32],
) {
    draw_title(painter, origin, layout.width, &layout.title, pal);
    let stroke = Stroke::new(1.5_f32, pal.actor_stroke);
    // Participant grouping boxes behind everything.
    if let Some(first) = layout.participants.first() {
        for b in &layout.boxes {
            let rect = Rect::from_min_max(
                origin + Vec2::new(b.x, first.y - 24.0),
                origin + Vec2::new(b.x + b.w, layout.height - 10.0),
            );
            if let Some(c) = b.color.as_deref().and_then(scene_color) {
                painter.rect_filled(
                    rect,
                    4.0,
                    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 0x40),
                );
            }
            painter.rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Middle);
            if !b.label.is_empty() {
                text_sized(
                    painter,
                    Pos2::new(rect.center().x, rect.top() + 13.0),
                    &b.label,
                    14.0,
                    pal.text,
                    Align2::CENTER_CENTER,
                );
            }
        }
    }
    // Participant boxes (top and repeated at the bottom, as
    // Mermaid draws them) and lifelines between them.
    let draw_actor = |p: &openmd_markdown::diagram::SeqPlacedParticipant, top_y: f32| {
        let rect = Rect::from_center_size(
            origin + Vec2::new(p.x, top_y + p.h / 2.0),
            Vec2::new(p.w, p.h),
        );
        painter.rect_filled(rect, 4.0, pal.fill);
        painter.rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Middle);
        match p.kind {
            ParticipantKind::Database => {
                // Cylinder rims.
                for cy in [rect.top() + 6.0, rect.bottom() - 2.0] {
                    let pts: Vec<Pos2> = (0..=24)
                        .map(|k| {
                            let t = k as f32 / 24.0 * std::f32::consts::TAU;
                            Pos2::new(
                                rect.center().x + t.cos() * rect.width() / 2.0,
                                cy + t.sin() * 6.0,
                            )
                        })
                        .collect();
                    for w in pts.windows(2) {
                        painter.line_segment([w[0], w[1]], stroke);
                    }
                }
            }
            ParticipantKind::Queue => {
                for x in [rect.left() + 8.0, rect.right() - 8.0] {
                    painter.line_segment(
                        [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                        stroke,
                    );
                }
            }
            _ => {}
        }
        label_centered(painter, rect, &p.label, pal.text);
    };
    for p in &layout.participants {
        let top = origin + Vec2::new(p.x, p.y + p.h);
        let bottom = origin + Vec2::new(p.x, layout.bottom_y);
        painter.line_segment([top, bottom], Stroke::new(1.0_f32, pal.edge));
        draw_actor(p, p.y);
        draw_actor(p, layout.bottom_y);
    }
    // Loop / alt boxes need matching start/end rows: track a stack.
    let mut stack: Vec<(f32, String, Option<String>)> = Vec::new();
    let full_left = layout
        .participants
        .first()
        .map(|p| p.x - p.w / 2.0 - 10.0)
        .unwrap_or(0.0);
    let full_right = layout
        .participants
        .last()
        .map(|p| p.x + p.w / 2.0 + 10.0)
        .unwrap_or(100.0);
    for row in &layout.rows {
        match row {
            SeqRow::Message {
                from,
                to,
                y,
                text,
                kind,
            } => {
                let x1 = layout.participants[*from].x + origin.x;
                let x2 = layout.participants[*to].x + origin.x;
                let yy = origin.y + *y;
                if from == to {
                    // Self-message: small loop out to the right and back.
                    let a = Pos2::new(x1, yy);
                    let b = Pos2::new(x1 + 28.0, yy);
                    let c = Pos2::new(x1 + 28.0, yy + 16.0);
                    let d = Pos2::new(x1, yy + 16.0);
                    painter.line_segment([a, b], Stroke::new(1.5_f32, pal.edge));
                    painter.line_segment([b, c], Stroke::new(1.5_f32, pal.edge));
                    painter.line_segment([c, d], Stroke::new(1.5_f32, pal.edge));
                    arrowhead(painter, d, Vec2::new(-1.0, 0.0), pal.edge);
                    text_centered(
                        painter,
                        Pos2::new(x1 + 14.0, yy - 10.0),
                        text,
                        pal.text,
                    );
                } else {
                    let a = Pos2::new(x1, yy);
                    let b = Pos2::new(x2, yy);
                    let s = Stroke::new(1.5_f32, pal.edge);
                    match kind {
                        SeqMessageKind::Dashed
                        | SeqMessageKind::DashedArrow
                        | SeqMessageKind::BidirectionalDashed => {
                            dashed_line(painter, a, b, s);
                        }
                        _ => {
                            painter.line_segment([a, b], s);
                        }
                    }
                    match kind {
                        SeqMessageKind::SolidArrow | SeqMessageKind::DashedArrow => {
                            arrowhead(painter, b, b - a, pal.edge);
                        }
                        SeqMessageKind::BidirectionalSolid
                        | SeqMessageKind::BidirectionalDashed => {
                            arrowhead(painter, b, b - a, pal.edge);
                            arrowhead(painter, a, a - b, pal.edge);
                        }
                        SeqMessageKind::Cross => {
                            let d = if x2 > x1 { 1.0 } else { -1.0 };
                            let tip = Pos2::new(x2, yy);
                            painter.line_segment(
                                [tip + Vec2::new(-4.0 * d, -4.0), tip + Vec2::new(4.0 * d, 4.0)],
                                s,
                            );
                            painter.line_segment(
                                [tip + Vec2::new(-4.0 * d, 4.0), tip + Vec2::new(4.0 * d, -4.0)],
                                s,
                            );
                        }
                        SeqMessageKind::OpenArrow => {
                            let d = if x2 > x1 { 1.0 } else { -1.0 };
                            let tip = Pos2::new(x2, yy);
                            painter.line_segment(
                                [tip, tip + Vec2::new(-9.0 * d, -5.0)],
                                s,
                            );
                            painter.line_segment(
                                [tip, tip + Vec2::new(-9.0 * d, 5.0)],
                                s,
                            );
                        }
                        _ => {}
                    }
                    text_centered(
                        painter,
                        Pos2::new((x1 + x2) / 2.0, yy - 10.0),
                        text,
                        pal.text,
                    );
                }
            }
            SeqRow::Note {
                from,
                to,
                y,
                h,
                text,
            } => {
                let x1 = layout.participants[*from].x + origin.x;
                let x2 = layout.participants[*to].x + origin.x;
                let (l, r) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
                let rect = Rect::from_min_max(
                    Pos2::new(l - 30.0, origin.y + *y),
                    Pos2::new(r + 30.0, origin.y + *y + *h),
                );
                painter.rect_filled(rect, 2.0, pal.note_fill);
                painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Middle);
                label_centered(painter, rect, text, pal.text);
            }
            SeqRow::LoopStart {
                y,
                kind,
                label,
                fill,
            } => {
                let text = if kind == "rect" {
                    String::new()
                } else if label.is_empty() {
                    kind.clone()
                } else {
                    format!("{} {}", kind, label)
                };
                stack.push((*y, text, fill.clone()));
            }
            SeqRow::AltStart { y, kind, label } => {
                let text = if label.is_empty() {
                    kind.clone()
                } else {
                    format!("{} {}", kind, label)
                };
                stack.push((*y, text, None));
            }
            SeqRow::LoopEnd { y } | SeqRow::AltEnd { y } => {
                if let Some((y0, label, fill)) = stack.pop() {
                    let rect = Rect::from_min_max(
                        Pos2::new(origin.x + full_left, origin.y + y0),
                        Pos2::new(origin.x + full_right, origin.y + *y),
                    );
                    if let Some(fill) = &fill {
                        let c = hex_color(fill);
                        painter.rect_filled(
                            rect,
                            2.0,
                            Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 0x59),
                        );
                    }
                    painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Middle);
                    if !label.is_empty() {
                        text_sized(
                            painter,
                            Pos2::new(origin.x + full_left + 8.0, origin.y + y0 + 14.0),
                            &label,
                            15.0,
                            pal.text,
                            Align2::LEFT_CENTER,
                        );
                    }
                }
            }
            SeqRow::Create { participant, y } => {
                let x = layout.participants[*participant].x + origin.x;
                painter.circle_filled(Pos2::new(x, origin.y + *y), 5.0, pal.fill);
                painter.circle_stroke(
                    Pos2::new(x, origin.y + *y),
                    5.0,
                    Stroke::new(1.5_f32, pal.edge),
                );
            }
            SeqRow::Destroy { participant, y } => {
                let c = Pos2::new(
                    layout.participants[*participant].x + origin.x,
                    origin.y + *y,
                );
                let s = Stroke::new(2.0_f32, Color32::from_rgb(0xc0, 0x39, 0x2b));
                painter.line_segment([c + Vec2::new(-7.0, -7.0), c + Vec2::new(7.0, 7.0)], s);
                painter.line_segment([c + Vec2::new(-7.0, 7.0), c + Vec2::new(7.0, -7.0)], s);
            }
            SeqRow::AltElse { y, label } => {
                // Divider line across the current alt box.
                painter.line_segment(
                    [
                        Pos2::new(origin.x + full_left, origin.y + *y),
                        Pos2::new(origin.x + full_right, origin.y + *y),
                    ],
                    Stroke::new(1.0_f32, pal.edge),
                );
                text_sized(
                    painter,
                    Pos2::new(origin.x + full_left + 8.0, origin.y + *y + 14.0),
                    label,
                    15.0,
                    pal.text,
                    Align2::LEFT_CENTER,
                );
            }
            SeqRow::Activate {
                participant,
                y_start,
                y_end,
            } => {
                let x = layout.participants[*participant].x + origin.x;
                let rect = Rect::from_min_max(
                    Pos2::new(x - 5.0, origin.y + *y_start),
                    Pos2::new(x + 5.0, origin.y + *y_end),
                );
                painter.rect_filled(rect, 1.0, pal.activate_fill);
                painter.rect_stroke(rect, 1.0, stroke, egui::StrokeKind::Middle);
            }
        }
    }
}

fn text_sized(painter: &Painter, pos: Pos2, text: &str, size: f32, color: Color32, align: Align2) {
    painter.text(
        pos,
        align,
        text,
        FontId::new(size, FontFamily::Proportional),
        color,
    );
}

/// `#rrggbb` -> colour (used for the pie slice palette).
fn hex_color(s: &str) -> Color32 {
    let h = s.strip_prefix('#').unwrap_or(s);
    if h.len() == 3 {
        let p = |a: usize| {
            let c = h.chars().nth(a).unwrap_or('0');
            u8::from_str_radix(&format!("{c}{c}"), 16).unwrap_or(0)
        };
        return Color32::from_rgb(p(0), p(1), p(2));
    }
    if h.len() == 6 {
        let p = |a: usize| u8::from_str_radix(&h[a..a + 2], 16).unwrap_or(0);
        return Color32::from_rgb(p(0), p(2), p(4));
    }
    Color32::GRAY
}

fn gantt_colors(status: GanttStatus) -> (Color32, Color32) {
    match status {
        GanttStatus::Normal => (
            Color32::from_rgb(0x8f, 0xb8, 0xdd),
            Color32::from_rgb(0x4e, 0x79, 0xa7),
        ),
        GanttStatus::Active => (
            Color32::from_rgb(0x7f, 0xb3, 0xd5),
            Color32::from_rgb(0x2e, 0x86, 0xc1),
        ),
        GanttStatus::Done => (
            Color32::from_rgb(0xa9, 0xdf, 0xbf),
            Color32::from_rgb(0x22, 0x99, 0x54),
        ),
        GanttStatus::Crit | GanttStatus::Milestone | GanttStatus::Vert => (
            Color32::from_rgb(0xf5, 0xb7, 0xb1),
            Color32::from_rgb(0xc0, 0x39, 0x2b),
        ),
    }
}

fn draw_gantt(painter: &Painter, layout: &GanttLayout, origin: Pos2, pal: &Palette) {
    if let Some(title) = &layout.title {
        if !title.is_empty() {
            text_sized(
                painter,
                origin + Vec2::new(layout.width / 2.0, 22.0),
                title,
                16.0,
                pal.title,
                Align2::CENTER_CENTER,
            );
        }
    }
    let axis_bottom = origin.y + layout.axis_y + 24.0;
    let content_bottom = origin.y + layout.height - 20.0;
    let grid_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0xdd, 0xdd, 0xdd));
    let axis_stroke = Stroke::new(1.0_f32, pal.edge);
    for (x, label) in &layout.ticks {
        let gx = origin.x + *x;
        painter.line_segment(
            [Pos2::new(gx, axis_bottom), Pos2::new(gx, content_bottom)],
            grid_stroke,
        );
        text_sized(
            painter,
            Pos2::new(gx, origin.y + layout.axis_y + 16.0),
            label,
            12.0,
            pal.text,
            Align2::CENTER_CENTER,
        );
    }
    painter.line_segment(
        [
            Pos2::new(origin.x + 20.0 + layout.label_w, axis_bottom),
            Pos2::new(origin.x + layout.width - 20.0, axis_bottom),
        ],
        axis_stroke,
    );
    // Excluded bands (weekends / holidays) shade behind the bars.
    let band_fill = Color32::from_rgba_unmultiplied(0x88, 0x88, 0x88, 0x22);
    for (x, w) in &layout.excluded_bands {
        let rect = Rect::from_min_size(
            Pos2::new(origin.x + *x, axis_bottom),
            Vec2::new(*w, content_bottom - axis_bottom),
        );
        painter.rect_filled(rect, 0.0, band_fill);
    }
    for row in &layout.rows {
        match row {
            GanttRow::Section { label, y } => {
                text_sized(
                    painter,
                    Pos2::new(origin.x + 20.0, origin.y + *y + 12.0),
                    label,
                    14.0,
                    pal.text,
                    Align2::LEFT_CENTER,
                );
                painter.line_segment(
                    [
                        Pos2::new(origin.x + 20.0, origin.y + *y + 22.0),
                        Pos2::new(origin.x + layout.width - 20.0, origin.y + *y + 22.0),
                    ],
                    grid_stroke,
                );
            }
            GanttRow::Task {
                label,
                x,
                y,
                w,
                status,
            } => {
                text_sized(
                    painter,
                    Pos2::new(origin.x + 20.0, origin.y + *y + 15.0),
                    label,
                    13.0,
                    pal.text,
                    Align2::LEFT_CENTER,
                );
                let (fill, stroke_col) = gantt_colors(*status);
                let stroke = Stroke::new(1.5_f32, stroke_col);
                if *status == GanttStatus::Vert {
                    // Drawn as a full-height line above.
                } else if *status == GanttStatus::Milestone {
                    let cx = origin.x + *x;
                    let cy = origin.y + *y + 15.0;
                    painter.add(Shape::convex_polygon(
                        vec![
                            Pos2::new(cx, cy - 8.0),
                            Pos2::new(cx + 8.0, cy),
                            Pos2::new(cx, cy + 8.0),
                            Pos2::new(cx - 8.0, cy),
                        ],
                        fill,
                        stroke,
                    ));
                } else {
                    let rect = Rect::from_min_size(
                        origin + Vec2::new(*x, *y + 7.0),
                        Vec2::new(*w, 16.0),
                    );
                    painter.rect_filled(rect, 2.0, fill);
                    painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Middle);
                }
            }
        }
    }
    for (x, label) in &layout.verts {
        painter.line_segment(
            [
                Pos2::new(origin.x + x, axis_bottom),
                Pos2::new(origin.x + x, content_bottom),
            ],
            Stroke::new(2.0_f32, Color32::from_rgb(0xc0, 0x39, 0x2b)),
        );
        text_sized(
            painter,
            Pos2::new(origin.x + x + 4.0, axis_bottom + 10.0),
            label,
            12.0,
            pal.text,
            Align2::LEFT_CENTER,
        );
    }
    if let Some(x) = layout.today_x {
        let color = layout
            .today_color
            .as_deref()
            .map(hex_color)
            .unwrap_or_else(|| Color32::from_rgb(0xe1, 0x57, 0x59));
        painter.line_segment(
            [
                Pos2::new(origin.x + x, axis_bottom),
                Pos2::new(origin.x + x, content_bottom),
            ],
            Stroke::new(2.0_f32, color),
        );
    }
}

fn draw_pie(painter: &Painter, layout: &PieLayout, origin: Pos2, pal: &Palette, scale: f32) {
    if let Some(title) = &layout.title {
        if !title.is_empty() {
            text_sized(
                painter,
                origin + Vec2::new(layout.width * scale / 2.0, 22.0 * scale),
                title,
                16.0 * scale.min(1.3),
                pal.text,
                Align2::CENTER_CENTER,
            );
        }
    }
    let centre = origin + Vec2::new(layout.cx * scale, layout.cy * scale);
    let r = layout.r * scale;
    // Each slice is ONE polygon (centre + arc points) filled in
    // a single pass. The old per-4° triangle fan left radial
    // seams between adjacent triangles (antialiasing gaps
    // showing the background as spokes). A slice wider than
    // 180° is split into two polygons so each stays convex.
    for s in &layout.slices {
        let fill = hex_color(s.color);
        let sweep = s.end - s.start;
        if sweep <= 0.0 {
            continue;
        }
        let parts = if sweep > std::f32::consts::PI { 2 } else { 1 };
        for part in 0..parts {
            let a0 = s.start + sweep * part as f32 / parts as f32;
            let a1 = s.start + sweep * (part + 1) as f32 / parts as f32;
            let steps = (((a1 - a0).to_degrees() / 3.0).ceil() as usize).max(2);
            let mut points = Vec::with_capacity(steps + 2);
            points.push(centre);
            for i in 0..=steps {
                let a = a0 + (a1 - a0) * i as f32 / steps as f32;
                points.push(centre + Vec2::new(r * a.sin(), -r * a.cos()));
            }
            painter.add(Shape::convex_polygon(points, fill, Stroke::NONE));
        }
        // Slice separators: thin lines from centre to rim.
        for a in [s.start, s.end] {
            painter.line_segment(
                [centre, centre + Vec2::new(r * a.sin(), -r * a.cos())],
                Stroke::new(1.5_f32, pal.fill),
            );
        }
    }
    painter.circle_stroke(centre, r, Stroke::new(1.0_f32, pal.stroke));
    // Percentage inside each slice (Typora/mermaid style), when
    // the slice is wide enough to hold it.
    for s in &layout.slices {
        if s.fraction < 0.04 {
            continue;
        }
        let mid = (s.start + s.end) / 2.0;
        let pos = centre + Vec2::new(r * 0.62 * mid.sin(), -r * 0.62 * mid.cos());
        let fill = hex_color(s.color);
        let lum = 0.2126 * fill.r() as f32 + 0.7152 * fill.g() as f32 + 0.0722 * fill.b() as f32;
        let color = if lum > 165.0 {
            Color32::from_rgb(0x1a, 0x1d, 0x21)
        } else {
            Color32::WHITE
        };
        text_sized(
            painter,
            pos,
            &format!("{:.0}%", s.fraction * 100.0),
            (13.0 * scale).clamp(11.0, 17.0),
            color,
            Align2::CENTER_CENTER,
        );
    }
    // Legend.
    let legend_x = origin.x + (layout.cx + layout.r + 30.0) * scale;
    let mut ly = origin.y + (layout.cy - layout.r + 6.0) * scale;
    let row_h = 22.0 * scale.min(1.3);
    for s in &layout.slices {
        let pct = s.fraction * 100.0;
        let text = if layout.show_data {
            format!(
                "{}: {} ({:.0}%)",
                s.label,
                if s.value == s.value.trunc() {
                    format!("{}", s.value as i64)
                } else {
                    format!("{:.1}", s.value)
                },
                pct
            )
        } else {
            format!("{} ({:.0}%)", s.label, pct)
        };
        let sq_size = 12.0 * scale.min(1.3);
        let sq = Rect::from_min_size(Pos2::new(legend_x, ly), Vec2::new(sq_size, sq_size));
        painter.rect_filled(sq, 1.0, hex_color(s.color));
        painter.rect_stroke(
            sq,
            1.0,
            Stroke::new(1.0_f32, pal.stroke),
            egui::StrokeKind::Middle,
        );
        text_sized(
            painter,
            Pos2::new(legend_x + sq_size + 6.0, ly + sq_size / 2.0),
            &text,
            13.0 * scale.min(1.3),
            pal.text,
            Align2::LEFT_CENTER,
        );
        ly += row_h;
    }
}

/// Hollow triangle at the `from` end of a polyline (inheritance /
/// realisation) or filled arrowhead at the `to` end.
fn class_marker(
    painter: &Painter,
    pts: &[Pos2],
    at_start: bool,
    hollow: bool,
    fill: Color32,
    stroke: Stroke,
) {
    if pts.len() < 2 {
        return;
    }
    let (tip, raw_dir) = if at_start {
        (pts[0], pts[0] - pts[1])
    } else {
        let n = pts.len();
        (pts[n - 1], pts[n - 1] - pts[n - 2])
    };
    if raw_dir.length_sq() < 0.01 {
        return;
    }
    let dir = raw_dir.normalized();
    let n = Vec2::new(-dir.y, dir.x);
    let base = tip - dir * 14.0;
    painter.add(Shape::convex_polygon(
        vec![tip, base + n * 7.0, base - n * 7.0],
        if hollow { fill } else { stroke.color },
        stroke,
    ));
}

fn class_diamond(
    painter: &Painter,
    pts: &[Pos2],
    filled: bool,
    fill: Color32,
    stroke: Stroke,
) {
    if pts.len() < 2 {
        return;
    }
    let tip = pts[0];
    let raw_dir = pts[0] - pts[1];
    if raw_dir.length_sq() < 0.01 {
        return;
    }
    let dir = raw_dir.normalized();
    let n = Vec2::new(-dir.y, dir.x);
    let mid = tip - dir * 7.0;
    let base = tip - dir * 14.0;
    painter.add(Shape::convex_polygon(
        vec![tip, mid + n * 5.0, base, mid - n * 5.0],
        if filled { stroke.color } else { fill },
        stroke,
    ));
}

fn draw_class(
    painter: &Painter,
    layout: &ClassLayout,
    origin: Pos2,
    pal: &Palette,
) -> Vec<(Rect, String)> {
    draw_title(painter, origin, layout.width, &layout.title, pal);
    let clip = painter.clip_rect().expand(80.0);
    let mut links = Vec::new();
    let stroke = Stroke::new(1.5_f32, pal.stroke);
    let estroke = Stroke::new(1.5_f32, pal.edge);
    // Namespace group boxes behind everything.
    for ns in &layout.namespaces {
        let rect = Rect::from_min_size(
            origin + Vec2::new(ns.x, ns.y),
            Vec2::new(ns.w, ns.h),
        );
        painter.rect_filled(
            rect,
            4.0,
            Color32::from_rgba_unmultiplied(0x88, 0x88, 0x88, 0x14),
        );
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0_f32, pal.stroke),
            egui::StrokeKind::Middle,
        );
        text_sized(
            painter,
            Pos2::new(rect.left() + 10.0, rect.top() + 12.0),
            &ns.name,
            13.0,
            pal.text,
            Align2::LEFT_CENTER,
        );
    }
    // Edges first.
    for e in &layout.edges {
        if e.points.len() < 2 {
            continue;
        }
        let pts: Vec<Pos2> = e
            .points
            .iter()
            .map(|(x, y)| origin + Vec2::new(*x, *y))
            .collect();
        let bbox = pts
            .iter()
            .fold(Rect::from_min_max(pts[0], pts[0]), |r, p| {
                r.union(Rect::from_min_max(*p, *p))
            });
        if !bbox.intersects(clip) {
            continue;
        }
        let dashed = matches!(
            e.kind,
            ClassRelKind::Realization | ClassRelKind::Dependency
        );
        for w in pts.windows(2) {
            if dashed {
                dashed_line(painter, w[0], w[1], estroke);
            } else {
                painter.line_segment([w[0], w[1]], estroke);
            }
        }
        match e.kind {
            ClassRelKind::Inheritance | ClassRelKind::Realization => {
                class_marker(painter, &pts, true, true, pal.fill, stroke);
            }
            ClassRelKind::Composition => {
                class_diamond(painter, &pts, true, pal.fill, stroke);
            }
            ClassRelKind::Aggregation => {
                class_diamond(painter, &pts, false, pal.fill, stroke);
            }
            ClassRelKind::Association | ClassRelKind::Dependency => {
                class_marker(painter, &pts, false, false, pal.fill, estroke);
            }
            ClassRelKind::Link => {}
        }
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let n = pts.len();
                let (mx, my) = if n == 4 {
                    ((pts[1].x + pts[2].x) / 2.0, (pts[1].y + pts[2].y) / 2.0)
                } else {
                    (
                        (pts[0].x + pts[n - 1].x) / 2.0,
                        (pts[0].y + pts[n - 1].y) / 2.0,
                    )
                };
                text_centered(painter, Pos2::new(mx, my - 10.0), label, pal.text);
            }
        }
        // Cardinality labels + lollipop interface circles.
        let near = |a: Pos2, b: Pos2| {
            let d = b - a;
            let len = d.length().max(1.0);
            a + d / len * 18.0 + Vec2::new(0.0, -8.0)
        };
        if let Some(card) = &e.from_card {
            text_centered(painter, near(pts[0], pts[1]), card, pal.text);
        }
        if let Some(card) = &e.to_card {
            let n = pts.len();
            text_centered(painter, near(pts[n - 1], pts[n - 2]), card, pal.text);
        }
        if e.from_lollipop {
            let c = near(pts[0], pts[1]) + Vec2::new(0.0, 8.0);
            painter.circle_filled(c, 7.0, pal.fill);
            painter.circle_stroke(c, 7.0, estroke);
        }
        if e.to_lollipop {
            let n = pts.len();
            let c = near(pts[n - 1], pts[n - 2]) + Vec2::new(0.0, 8.0);
            painter.circle_filled(c, 7.0, pal.fill);
            painter.circle_stroke(c, 7.0, estroke);
        }
    }
    for node in &layout.nodes {
        let fill_c = node
            .style
            .fill
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.fill);
        let stroke = Stroke::new(
            node.style.stroke_width.unwrap_or(1.5),
            node.style
                .stroke
                .as_deref()
                .and_then(scene_color)
                .unwrap_or(pal.stroke),
        );
        let rect = Rect::from_min_size(
            origin + Vec2::new(node.x, node.y),
            Vec2::new(node.w, node.h),
        );
        if !rect.intersects(clip) {
            continue;
        }
        painter.rect_filled(rect, 0.0, fill_c);
        painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
        let stereos: Vec<String> = if !node.annotations.is_empty() {
            node.annotations
                .iter()
                .map(|a| format!("<<{}>>", a))
                .collect()
        } else if node.is_interface {
            vec!["<<interface>>".to_string()]
        } else if node.is_abstract {
            vec!["<<abstract>>".to_string()]
        } else {
            Vec::new()
        };
        let name_h = 28.0 + stereos.len() as f32 * 19.0;
        if !stereos.is_empty() {
            for (i, s) in stereos.iter().enumerate() {
                text_sized(
                    painter,
                    Pos2::new(rect.center().x, rect.top() + 15.0 + i as f32 * 19.0),
                    s,
                    12.0,
                    pal.text,
                    Align2::CENTER_CENTER,
                );
            }
            text_sized(
                painter,
                Pos2::new(
                    rect.center().x,
                    rect.top() + 15.0 + stereos.len() as f32 * 19.0,
                ),
                &node.display_name,
                14.0,
                pal.text,
                Align2::CENTER_CENTER,
            );
        } else {
            let name_color = if node.link.is_some() {
                Color32::from_rgb(0x4e, 0x79, 0xa7)
            } else {
                pal.text
            };
            text_sized(
                painter,
                Pos2::new(rect.center().x, rect.top() + 17.0),
                &node.display_name,
                14.0,
                name_color,
                Align2::CENTER_CENTER,
            );
        }
        if let Some(url) = &node.link {
            // Clickable target: the whole name band. Only web/mail
            // schemes are opened (diagram source is document content).
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("mailto:")
            {
                links.push((
                    Rect::from_min_size(rect.min, Vec2::new(rect.width(), name_h)),
                    url.clone(),
                ));
            }
        }
        if node.link.is_some() {
            // `click`/`link` target: underline the class name.
            let name_y = rect.top() + 15.0 + stereos.len() as f32 * 19.0;
            let uw = (node.display_name.chars().count() as f32 * 8.0).min(node.w - 16.0);
            painter.line_segment(
                [
                    Pos2::new(rect.center().x - uw / 2.0, name_y + 9.0),
                    Pos2::new(rect.center().x + uw / 2.0, name_y + 9.0),
                ],
                Stroke::new(1.5_f32, Color32::from_rgb(0x4e, 0x79, 0xa7)),
            );
        }
        painter.line_segment(
            [
                Pos2::new(rect.left(), rect.top() + name_h),
                Pos2::new(rect.right(), rect.top() + name_h),
            ],
            Stroke::new(1.0_f32, pal.stroke),
        );
        for (i, m) in node.members.iter().enumerate() {
            let text = format!("{} {}", m.visibility, m.text);
            text_sized(
                painter,
                Pos2::new(rect.left() + 12.0, rect.top() + name_h + 13.0 + i as f32 * 19.0),
                &text,
                13.0,
                pal.text,
                Align2::LEFT_CENTER,
            );
        }
    }
    for note in &layout.notes {
        let rect = Rect::from_min_size(
            origin + Vec2::new(note.x, note.y),
            Vec2::new(note.w, note.h),
        );
        if let Some((ax, ay)) = note.anchor {
            dashed_line(
                painter,
                Pos2::new(rect.center().x, rect.top()),
                origin + Vec2::new(ax, ay),
                Stroke::new(1.0_f32, pal.edge),
            );
        }
        painter.rect_filled(rect, 2.0, pal.note_fill);
        painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Middle);
        label_centered(painter, rect, &note.text, pal.text);
    }
    links
}

fn draw_state(painter: &Painter, layout: &StateLayout, origin: Pos2, pal: &Palette) {
    let clip = painter.clip_rect().expand(80.0);
    draw_title(painter, origin, layout.width, &layout.title, pal);
    let stroke = Stroke::new(1.5_f32, pal.stroke);
    // Composite-state group boxes behind everything.
    for g in &layout.groups {
        let rect = Rect::from_min_size(origin + Vec2::new(g.x, g.y), Vec2::new(g.w, g.h));
        if !rect.intersects(clip) {
            continue;
        }
        painter.rect_filled(
            rect,
            6.0,
            Color32::from_rgba_unmultiplied(0x88, 0x88, 0x88, 0x14),
        );
        painter.rect_stroke(
            rect,
            6.0,
            Stroke::new(1.0_f32, pal.stroke),
            egui::StrokeKind::Middle,
        );
        text_sized(
            painter,
            Pos2::new(rect.left() + 12.0, rect.top() + 15.0),
            &g.label,
            14.0,
            pal.text,
            Align2::LEFT_CENTER,
        );
        for sy in &g.separators {
            dashed_line(
                painter,
                Pos2::new(rect.left(), origin.y + *sy),
                Pos2::new(rect.right(), origin.y + *sy),
                Stroke::new(1.0_f32, pal.stroke),
            );
        }
    }
    for e in &layout.edges {
        if e.points.len() < 2 {
            continue;
        }
        let pts: Vec<Pos2> = e
            .points
            .iter()
            .map(|(x, y)| origin + Vec2::new(*x, *y))
            .collect();
        let bbox = pts
            .iter()
            .fold(Rect::from_min_max(pts[0], pts[0]), |r, p| {
                r.union(Rect::from_min_max(*p, *p))
            });
        if !bbox.intersects(clip) {
            continue;
        }
        for w in pts.windows(2) {
            painter.line_segment([w[0], w[1]], Stroke::new(1.5_f32, pal.edge));
        }
        let n = pts.len();
        arrowhead(painter, pts[n - 1], pts[n - 1] - pts[n - 2], pal.edge);
        if let Some(label) = &e.label {
            if !label.is_empty() {
                let (mx, my) = if n == 4 {
                    ((pts[1].x + pts[2].x) / 2.0, (pts[1].y + pts[2].y) / 2.0)
                } else {
                    (
                        (pts[0].x + pts[n - 1].x) / 2.0,
                        (pts[0].y + pts[n - 1].y) / 2.0,
                    )
                };
                text_centered(painter, Pos2::new(mx, my - 10.0), label, pal.text);
            }
        }
    }
    for node in &layout.nodes {
        let fill_c = node
            .style
            .fill
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.fill);
        let stroke = Stroke::new(
            node.style.stroke_width.unwrap_or(1.5),
            node.style
                .stroke
                .as_deref()
                .and_then(scene_color)
                .unwrap_or(pal.stroke),
        );
        let text_c = node
            .style
            .color
            .as_deref()
            .and_then(scene_color)
            .unwrap_or(pal.text);
        let cx = origin.x + node.x + node.w / 2.0;
        let cy = origin.y + node.y + node.h / 2.0;
        if node.is_start {
            painter.circle_filled(Pos2::new(cx, cy), 8.0, pal.text);
        } else if node.is_end {
            painter.circle_stroke(Pos2::new(cx, cy), 11.0, stroke);
            painter.circle_filled(Pos2::new(cx, cy), 5.0, pal.text);
        } else if matches!(node.kind, StateKind::Fork | StateKind::Join) {
            let rect = Rect::from_min_size(
                origin + Vec2::new(node.x, node.y),
                Vec2::new(node.w, node.h),
            );
            painter.rect_filled(rect, 2.0, pal.text);
            if node.label != node.id {
                text_centered(
                    painter,
                    Pos2::new(cx, origin.y + node.y - 10.0),
                    &node.label,
                    pal.text,
                );
            }
        } else if node.kind == StateKind::Choice {
            let pts = vec![
                Pos2::new(cx, origin.y + node.y),
                Pos2::new(origin.x + node.x + node.w, cy),
                Pos2::new(cx, origin.y + node.y + node.h),
                Pos2::new(origin.x + node.x, cy),
            ];
            painter.add(Shape::convex_polygon(pts, fill_c, stroke));
            if node.label != node.id {
                text_centered(
                    painter,
                    Pos2::new(cx, origin.y + node.y - 10.0),
                    &node.label,
                    pal.text,
                );
            }
        } else {
            let rect = Rect::from_min_size(
                origin + Vec2::new(node.x, node.y),
                Vec2::new(node.w, node.h),
            );
            painter.rect_filled(rect, 6.0, fill_c);
            painter.rect_stroke(rect, 6.0, stroke, egui::StrokeKind::Middle);
            label_centered(painter, rect, &node.label, text_c);
        }
    }
    for note in &layout.notes {
        let rect = Rect::from_min_size(
            origin + Vec2::new(note.x, note.y),
            Vec2::new(note.w, note.h),
        );
        // Dashed connector from the note to its state.
        let from_x = if note.anchor.0 >= note.x + note.w {
            rect.right()
        } else {
            rect.left()
        };
        dashed_line(
            painter,
            Pos2::new(from_x, rect.center().y),
            origin + Vec2::new(note.anchor.0, note.anchor.1),
            Stroke::new(1.0_f32, pal.edge),
        );
        painter.rect_filled(rect, 2.0, pal.note_fill);
        painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Middle);
        label_centered(painter, rect, &note.text, pal.text);
    }
}

// ---------------------------------------------------------------------------
// Scene diagrams (gitGraph / mindmap / journey / radar / treemap)
// ---------------------------------------------------------------------------

/// Scene colour spec (`#rrggbb` / `#rgb` / a few names / `none`) ->
/// colour, `None` for `none` or anything unparseable (do not paint).
/// The named set matches `pdf_svg`'s `parse_color`, so a prim paints
/// the same on screen and in the PDF.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    )
}

fn scene_color(spec: &str) -> Option<Color32> {
    let s = spec.trim();
    if s.eq_ignore_ascii_case("none") || s.is_empty() {
        return None;
    }
    if let Some(h) = s.strip_prefix('#') {
        if (h.len() == 6 || h.len() == 3) && h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hex_color(s));
        }
        return None;
    }
    // Functional colours from themeVariables (B6): without
    // these, an `rgb(255, 0, 0)` primaryColor baked into scene
    // prims / the GUI palette silently vanished.
    let lower = s.to_ascii_lowercase();
    for (fname, is_hsl) in [("rgb(", false), ("rgba(", false), ("hsl(", true), ("hsla(", true)] {
        if let Some(rest) = lower.strip_prefix(fname).and_then(|r| r.strip_suffix(')')) {
            let parts: Vec<&str> = rest
                .split(|c| c == ',' || c == '/')
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() < 3 {
                return None;
            }
            let alpha = if parts.len() >= 4 {
                let a = parts[3];
                let v: f32 = a.strip_suffix('%').map_or_else(
                    || a.parse().ok(),
                    |p| p.parse::<f32>().ok().map(|x| x / 100.0),
                )?;
                (v.clamp(0.0, 1.0) * 255.0).round() as u8
            } else {
                255
            };
            if is_hsl {
                let h: f32 = parts[0].trim_end_matches("deg").parse().ok()?;
                let sat: f32 = parts[1].strip_suffix('%')?.parse().ok()?;
                let lig: f32 = parts[2].strip_suffix('%')?.parse().ok()?;
                let (r, g, b) = hsl_to_rgb(h, sat / 100.0, lig / 100.0);
                return Some(Color32::from_rgba_unmultiplied(r, g, b, alpha));
            }
            let chan = |p: &str| -> Option<u8> {
                if let Some(pct) = p.strip_suffix('%') {
                    let v: f32 = pct.parse().ok()?;
                    Some((v.clamp(0.0, 100.0) / 100.0 * 255.0).round() as u8)
                } else {
                    let v: f32 = p.parse().ok()?;
                    Some(v.clamp(0.0, 255.0).round() as u8)
                }
            };
            return Some(Color32::from_rgba_unmultiplied(
                chan(parts[0])?,
                chan(parts[1])?,
                chan(parts[2])?,
                alpha,
            ));
        }
    }
    let (r, g, b) = match s.to_ascii_lowercase().as_str() {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "blue" => (0, 0, 255),
        "gray" | "grey" => (128, 128, 128),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "yellow" => (255, 255, 0),
        "orange" => (255, 165, 0),
        "purple" => (128, 0, 128),
        "aqua" | "cyan" => (0, 255, 255),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "lime" => (0, 255, 0),
        "magenta" => (255, 0, 255),
        "silver" => (192, 192, 192),
        "gold" => (255, 215, 0),
        "pink" => (255, 192, 203),
        "brown" => (165, 42, 42),
        "violet" => (238, 130, 238),
        "indigo" => (75, 0, 130),
        "coral" => (255, 127, 80),
        "salmon" => (250, 128, 114),
        "khaki" => (240, 230, 140),
        "lavender" => (230, 230, 250),
        "turquoise" => (64, 224, 208),
        "beige" => (245, 245, 220),
        "ivory" => (255, 255, 240),
        _ => return None,
    };
    Some(Color32::from_rgb(r, g, b))
}

/// Fill a possibly concave simple polygon. egui's `convex_polygon`
/// fans from the first vertex, which spills outside concave shapes
/// (a radar polygon with uneven values, a mindmap blob), so the
/// polygon is ear-clipped into a mesh instead.
fn fill_polygon(painter: &Painter, pts: &[Pos2], fill: Color32) {
    if pts.len() < 3 {
        return;
    }
    let mut mesh = egui::epaint::Mesh::default();
    for p in pts {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *p,
            uv: egui::epaint::WHITE_UV,
            color: fill,
        });
    }
    for [a, b, c] in ear_clip(pts) {
        mesh.add_triangle(a as u32, b as u32, c as u32);
    }
    painter.add(Shape::mesh(mesh));
}

/// Ear-clipping triangulation of a simple polygon (either winding).
/// Returns index triples into `pts`. Degenerate input yields fewer
/// triangles rather than looping forever.
fn ear_clip(pts: &[Pos2]) -> Vec<[usize; 3]> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    // Signed area decides the winding; ears must turn the same way.
    let mut area2 = 0.0f32;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        area2 += a.x * b.y - b.x * a.y;
    }
    let orient = if area2 >= 0.0 { 1.0 } else { -1.0 };
    let cross = |a: Pos2, b: Pos2, c: Pos2| -> f32 {
        (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
    };
    let in_tri = |p: Pos2, a: Pos2, b: Pos2, c: Pos2| -> bool {
        let (d1, d2, d3) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
        let eps = 1e-6;
        (d1 >= -eps && d2 >= -eps && d3 >= -eps)
            || (d1 <= eps && d2 <= eps && d3 <= eps)
    };
    let mut idx: Vec<usize> = (0..n).collect();
    let mut tris = Vec::new();
    let mut guard = 0usize;
    while idx.len() > 3 {
        guard += 1;
        if guard > n * n + 16 {
            break; // self-intersecting / degenerate: keep what we have
        }
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (pts[ia], pts[ib], pts[ic]);
            if cross(a, b, c) * orient <= 1e-9 {
                continue; // reflex or collinear vertex, not an ear tip
            }
            let blocked = idx
                .iter()
                .any(|&j| j != ia && j != ib && j != ic && in_tri(pts[j], a, b, c));
            if blocked {
                continue;
            }
            tris.push([ia, ib, ic]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if idx.len() == 3 {
        tris.push([idx[0], idx[1], idx[2]]);
    }
    tris
}

fn draw_scene(painter: &Painter, scene: &SceneDiagram, origin: Pos2, dark: bool) {
    // Scene colours are authored for a light background (pale fills,
    // dark text — the same palette `scene_to_svg` emits on white).
    // On a dark theme, bare dark labels/strokes would vanish, so the
    // scene gets a white card behind it, like the SVG export's
    // background rect; the prims then read exactly as authored.
    let scene_dark = scene
        .theme
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("dark"));
    if scene_dark {
        // Frontmatter dark: prims were remapped at parse time, so
        // the card is the dark background of the SVG export.
        let card = Rect::from_min_size(origin, Vec2::new(scene.width, scene.height));
        painter.rect_filled(card, 4.0, Color32::from_rgb(0x1e, 0x1e, 0x1e));
    } else if let Some(bg) = scene
        .theme_vars
        .iter()
        .find(|(k, _)| k == "background")
        .and_then(|(_, v)| scene_color(v))
    {
        // themeVariables background, as in the SVG export (B6).
        let card = Rect::from_min_size(origin, Vec2::new(scene.width, scene.height));
        painter.rect_filled(card, 4.0, bg);
    } else if dark {
        let card = Rect::from_min_size(origin, Vec2::new(scene.width, scene.height));
        painter.rect_filled(card, 4.0, Color32::WHITE);
    }
    let outline = |stroke: &str, width: f32| {
        scene_color(stroke).map(|c| Stroke::new(width.max(0.0), c))
    };
    let clip = painter.clip_rect().expand(80.0);
    for prim in &scene.prims {
        // Viewport culling, as in draw_flow.
        let prim_rect = match prim {
            ScenePrim::Rect { x, y, w, h, .. } => {
                Rect::from_min_size(origin + Vec2::new(*x, *y), Vec2::new(*w, *h))
            }
            ScenePrim::Line { x1, y1, x2, y2, .. } => Rect::from_min_max(
                origin + Vec2::new(x1.min(*x2), y1.min(*y2)),
                origin + Vec2::new(x1.max(*x2), y1.max(*y2)),
            ),
            ScenePrim::Circle { cx, cy, r, .. } => Rect::from_center_size(
                origin + Vec2::new(*cx, *cy),
                Vec2::new(r * 2.0, r * 2.0),
            ),
            ScenePrim::Polygon { points, .. } | ScenePrim::Polyline { points, .. } => {
                match points.first() {
                    Some((x, y)) => points.iter().fold(
                        Rect::from_min_max(
                            origin + Vec2::new(*x, *y),
                            origin + Vec2::new(*x, *y),
                        ),
                        |r, (x, y)| {
                            let p = origin + Vec2::new(*x, *y);
                            r.union(Rect::from_min_max(p, p))
                        },
                    ),
                    None => continue,
                }
            }
            ScenePrim::Text { x, y, size, text, .. } => Rect::from_min_size(
                origin + Vec2::new(*x - text.len() as f32 * size, *y - size),
                Vec2::new(text.len() as f32 * size * 2.0, size * 2.0),
            ),
        };
        if !prim_rect.intersects(clip) {
            continue;
        }
        match prim {
            ScenePrim::Rect { x, y, w, h, fill, stroke, rx, stroke_width } => {
                if *w <= 0.0 || *h <= 0.0 {
                    continue;
                }
                let rect = Rect::from_min_size(
                    origin + Vec2::new(*x, *y),
                    Vec2::new(*w, *h),
                );
                let radius = rx.min(w / 2.0).min(h / 2.0).max(0.0);
                if let Some(f) = scene_color(fill) {
                    painter.rect_filled(rect, radius, f);
                }
                if let Some(s) = outline(stroke, *stroke_width) {
                    painter.rect_stroke(rect, radius, s, egui::StrokeKind::Middle);
                }
            }
            ScenePrim::Line { x1, y1, x2, y2, stroke, width, dashed } => {
                if let Some(c) = scene_color(stroke) {
                    let a = origin + Vec2::new(*x1, *y1);
                    let b = origin + Vec2::new(*x2, *y2);
                    let s = Stroke::new(width.max(0.5), c);
                    if *dashed {
                        dashed_line(painter, a, b, s);
                    } else {
                        painter.line_segment([a, b], s);
                    }
                }
            }
            ScenePrim::Circle { cx, cy, r, fill, stroke, stroke_width } => {
                if *r <= 0.0 {
                    continue;
                }
                let centre = origin + Vec2::new(*cx, *cy);
                if let Some(f) = scene_color(fill) {
                    painter.circle_filled(centre, *r, f);
                }
                if let Some(s) = outline(stroke, *stroke_width) {
                    painter.circle_stroke(centre, *r, s);
                }
            }
            ScenePrim::Polygon { points, fill, stroke, stroke_width } => {
                let pts: Vec<Pos2> = points
                    .iter()
                    .map(|(x, y)| origin + Vec2::new(*x, *y))
                    .collect();
                if pts.len() < 2 {
                    continue;
                }
                if let Some(f) = scene_color(fill) {
                    fill_polygon(painter, &pts, f);
                }
                if let Some(s) = outline(stroke, *stroke_width) {
                    for i in 0..pts.len() {
                        painter.line_segment([pts[i], pts[(i + 1) % pts.len()]], s);
                    }
                }
            }
            ScenePrim::Polyline { points, stroke, width, dashed } => {
                if let Some(c) = scene_color(stroke) {
                    let pts: Vec<Pos2> = points
                        .iter()
                        .map(|(x, y)| origin + Vec2::new(*x, *y))
                        .collect();
                    let s = Stroke::new(width.max(0.5), c);
                    for seg in pts.windows(2) {
                        if *dashed {
                            dashed_line(painter, seg[0], seg[1], s);
                        } else {
                            painter.line_segment([seg[0], seg[1]], s);
                        }
                    }
                }
            }
            ScenePrim::Text { x, y, text, size, fill, anchor, bold } => {
                if text.is_empty() || *size <= 0.0 {
                    continue;
                }
                // Explicit `fill="none"` text is invisible (as in the
                // PDF); an unparseable spec falls back to near-black
                // so the label stays readable.
                let color = match scene_color(fill) {
                    Some(c) => c,
                    None if fill.trim().eq_ignore_ascii_case("none")
                        || fill.trim().is_empty() =>
                    {
                        continue;
                    }
                    None => Color32::from_rgb(0x11, 0x11, 0x11),
                };
                // `y` is the text baseline (as in the SVG output);
                // egui anchors by galley box, whose bottom sits about
                // a descent (~0.22em) below the baseline.
                let pos = origin + Vec2::new(*x, *y + size * 0.22);
                let align = match anchor {
                    SceneAnchor::Start => Align2::LEFT_BOTTOM,
                    SceneAnchor::Middle => Align2::CENTER_BOTTOM,
                    SceneAnchor::End => Align2::RIGHT_BOTTOM,
                };
                let font_id = FontId::new(*size, FontFamily::Proportional);
                painter.text(pos, align, text, font_id.clone(), color);
                if *bold {
                    // No bold font family is registered; a second
                    // pass offset by a hair thickens the glyphs.
                    painter.text(
                        pos + Vec2::new(0.6, 0.0),
                        align,
                        text,
                        font_id,
                        color,
                    );
                }
            }
        }
    }
    // Title convention (shared with `scene_to_svg`): not part of
    // `prims`, the layout reserves the top 34px, and the renderer
    // draws it bold, 16px, centred with its baseline at
    // (width / 2, 36). Drawn last so no prim can paint over it;
    // fixed dark colour because the scene background is light in
    // both themes (white card above). The +0.22em is the same
    // baseline-to-galley-bottom descent used for Text prims.
    if let Some(title) = &scene.title {
        if !title.is_empty() {
            let pos = origin + Vec2::new(scene.width / 2.0, 36.0 + 16.0 * 0.22);
            let color = if scene_dark {
                Color32::from_rgb(0xee, 0xee, 0xee)
            } else {
                Color32::from_rgb(0x11, 0x11, 0x11)
            };
            text_sized(painter, pos, title, 16.0, color, Align2::CENTER_BOTTOM);
            // Faux bold, as for bold Text prims.
            text_sized(
                painter,
                pos + Vec2::new(0.6, 0.0),
                title,
                16.0,
                color,
                Align2::CENTER_BOTTOM,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_color_parses_hex_and_none() {
        assert_eq!(scene_color("#ff8000"), Some(Color32::from_rgb(255, 128, 0)));
        assert_eq!(scene_color("#f80"), Some(Color32::from_rgb(255, 136, 0)));
        assert_eq!(scene_color("none"), None);
        assert_eq!(scene_color(""), None);
        assert_eq!(scene_color("red"), Some(Color32::from_rgb(255, 0, 0)));
        assert_eq!(scene_color("transparent"), None);
        assert_eq!(scene_color("#12"), None);
        // Functional colours (themeVariables, B6).
        assert_eq!(scene_color("rgb(255, 0, 0)"), Some(Color32::from_rgb(255, 0, 0)));
        assert_eq!(
            scene_color("rgba(0, 0, 255, 0.5)"),
            Some(Color32::from_rgba_unmultiplied(0, 0, 255, 128))
        );
        assert_eq!(scene_color("hsl(120, 100%, 50%)"), Some(Color32::from_rgb(0, 255, 0)));
        // GUI palette follows themeVariables like the export.
        let pal = palette_with_theme_vars(
            palette(false),
            &[
                ("primaryColor".to_string(), "rgb(255, 0, 0)".to_string()),
                ("lineColor".to_string(), "#0000ff".to_string()),
            ],
        );
        assert_eq!(pal.fill, Color32::from_rgb(255, 0, 0));
        assert_eq!(pal.edge, Color32::from_rgb(0, 0, 255));
    }

    #[test]
    fn ear_clip_covers_concave_polygon() {
        // Arrow/chevron shape (concave at (5,5)); area = 75.
        let pts = vec![
            Pos2::new(0.0, 0.0),
            Pos2::new(10.0, 0.0),
            Pos2::new(10.0, 10.0),
            Pos2::new(5.0, 5.0),
            Pos2::new(0.0, 10.0),
        ];
        let tris = ear_clip(&pts);
        assert_eq!(tris.len(), 3);
        let area: f32 = tris
            .iter()
            .map(|[a, b, c]| {
                let (a, b, c) = (pts[*a], pts[*b], pts[*c]);
                ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs() / 2.0
            })
            .sum();
        assert!((area - 75.0).abs() < 0.01, "triangulated area {area}");
        // Reversed winding triangulates too; degenerate input is empty.
        let rev: Vec<Pos2> = pts.iter().rev().copied().collect();
        assert_eq!(ear_clip(&rev).len(), 3);
        assert!(ear_clip(&pts[..2]).is_empty());
    }
}
