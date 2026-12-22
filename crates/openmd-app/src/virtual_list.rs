//! Large-document virtualization: block-height estimation and the
//! visible-range math used to lay out only the blocks on screen.
//!
//! The app keeps one estimated/measured height per top-level block
//! (including the 8 px gap the renderer puts after each block) plus a
//! prefix sum over those heights. On each frame the renderer binary
//! -searches the prefix sum for the blocks intersecting the viewport
//! (plus an overscan margin), renders only those, and reserves the
//! skipped blocks' heights with a single `add_space` each side. A
//! rendered block's measured height replaces its estimate, so the
//! prefix sum converges on the true layout as the user scrolls.
//!
//! Heights are *estimates* on purpose: computing them must stay cheap
//! (a character-width model over the block's text, no font shaping,
//! no syntect), because the whole point is to avoid laying out the
//! off-screen document. Estimation error only shifts where the
//! scrollbar thinks unvisited blocks are; visited blocks are exact.

use openmd_markdown::{Block, BlockKind, InlineSpan, ListItem};

/// Minimum number of blocks before virtualization kicks in. Below this
/// the old render-everything path is used unchanged, so small documents
/// behave exactly as before.
pub const VIRTUALIZE_MIN_BLOCKS: usize = 96;

/// Pixels rendered beyond the viewport on each side, so a fast scroll
/// or a one-frame-late scroll offset never shows a blank strip.
pub const OVERSCAN_PX: f32 = 600.0;

/// Overscan for one frame (dyn2 F). The animation frame
/// budget used to drop overscan to 0 while the sidebar
/// slides; combined with the 100 ms width-estimate throttle
/// in `virt_ensure` (prefix sums still describe the old
/// width) the exactly-viewport-sized range could render
/// shorter than the viewport at the new width, leaving a
/// blank strip. An unsettled width therefore keeps a
/// small overscan; a sidebar slide with a settled column
/// width (dyn5 A) and a modal/fade over a settled
/// document render just the viewport.
pub fn overscan_px(
    sidebar_anim: bool,
    width_pending: bool,
    modal_or_fade: bool,
    scroll_anim_delta: Option<f32>,
) -> f32 {
    let (top, bottom) = overscan_pair(
        sidebar_anim,
        width_pending,
        modal_or_fade,
        false,
        scroll_anim_delta,
    );
    top.max(bottom)
}

/// Directional overscan (top, bottom) for one frame (R14
/// D-178/D-174). The symmetric 600 px overscan more than
/// doubled the blocks laid out per animation frame, and
/// the outline jump (delta > 1000) kept all of it, which
/// is why its intermediate steps ran at 1/3 of Typora's.
/// During a scroll animation only the leading edge needs
/// cover (peak outline velocity ~120 px per 60 Hz frame);
/// the trailing edge renders nothing extra. A selection
/// drag keeps the viewport still, so it needs no overscan
/// at all — every block saved is drag latency saved.
pub fn overscan_pair(
    sidebar_anim: bool,
    width_pending: bool,
    modal_or_fade: bool,
    drag_selecting: bool,
    scroll_anim_delta: Option<f32>,
) -> (f32, f32) {
    if width_pending {
        // Prefix sums describe the old width: keep cover
        // against a blank strip (see `overscan_px`).
        (200.0, 200.0)
    } else if sidebar_anim || modal_or_fade || drag_selecting {
        // dyn5 A D-146/D-178: a sidebar slide whose column
        // width is settled (`width_pending` false — the
        // margin absorbs the panel at wide windows, and a
        // changing column width sets `width_pending` in
        // `virt_ensure`) has exact heights, so the 200 px
        // symmetric overscan only laid out ~45% extra
        // blocks per slide frame and coarsened the steps.
        (0.0, 0.0)
    } else if let Some(delta) = scroll_anim_delta {
        // Leading cover scaled to the travel (dyn5 A
        // D-178): a 40 px wheel notch needs its entering
        // blocks measured, not 240 px of them. The cap
        // went 240 -> 160 px in dyn7 C and 160 -> 96 px
        // in dyn8 B (R19: outline return-to-top 14 steps
        // vs Typora's 22, doc wheel 6 vs 10, at matched
        // settles — the step count is frame-cost bound):
        // a jump's peak travel per frame already exceeds
        // the cover, so it never fully pre-measures the
        // entering edge — it only adds blocks of layout
        // to every animation frame. Entering blocks
        // still render the frame they become visible;
        // only their height-estimate correction lands a
        // frame later, and 96 px still covers a wheel
        // notch's entering edge.
        let lead = (delta.abs() * 0.6 + 40.0).clamp(64.0, 96.0);
        if delta > 0.0 {
            (0.0, lead)
        } else if delta < 0.0 {
            (lead, 0.0)
        } else {
            (200.0, 200.0)
        }
    } else {
        (OVERSCAN_PX, OVERSCAN_PX)
    }
}

/// Render segments for the virtualized path (dyn2 F): the
/// visible range plus each extra block (editing / scroll-to
/// target) as its own segment when it lies outside, merged
/// when overlapping or adjacent. The old code expanded
/// `first..last` to cover a far-away editing block, laying
/// out every block in between and defeating virtualization
/// for that frame (and every frame while editing far from
/// the viewport); segments render the extra block alone and
/// reserve the gap with one `add_space`.
pub fn render_segments(
    first: usize,
    last: usize,
    count: usize,
    extras: &[Option<usize>],
) -> Vec<(usize, usize)> {
    let mut segs: Vec<(usize, usize)> = Vec::with_capacity(extras.len() + 1);
    let first = first.min(count);
    let last = last.min(count).max(first);
    if first < last {
        segs.push((first, last));
    }
    for extra in extras.iter().flatten() {
        if *extra < count {
            segs.push((*extra, *extra + 1));
        }
    }
    segs.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(segs.len());
    for seg in segs {
        match merged.last_mut() {
            Some(prev) if seg.0 <= prev.1 => prev.1 = prev.1.max(seg.1),
            _ => merged.push(seg),
        }
    }
    merged
}

/// Nominal gap after a top-level block (the renderer varies it
/// per block kind, 10-14px; estimates use the middle value).
pub const BLOCK_GAP_PX: f32 = 12.0;

/// Approximate line height as a multiple of the font size, calibrated
/// against real egui layout of the perf doc in Xvfb (see the `OPENMD_-
/// VIRT_DEBUG` measurements). Since v7 the renderer applies the
/// line-height setting (default 1.6) to body text, so the
/// proportional factor is that setting (floored, since glyphs do
/// not shrink below their natural box); the monospace face lays
/// out at ~1.30x and table cells (egui Grid) at ~1.43x.
const PROP_LINE_HEIGHT_FLOOR: f32 = 1.30;
const MONO_LINE_HEIGHT_FACTOR: f32 = 1.6;
const TABLE_LINE_HEIGHT_FACTOR: f32 = 1.43;

/// Whether a character is full-width (CJK ideograph / Hangul / kana /
/// full-width form), i.e. roughly one em wide in the UI fonts.
fn is_wide(c: char) -> bool {
    matches!(c,
        '\u{1100}'..='\u{115F}'
        | '\u{2E80}'..='\u{A4CF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FE30}'..='\u{FE6F}'
        | '\u{FF00}'..='\u{FF60}'
        | '\u{20000}'..='\u{2FFFF}')
}

/// Estimated pixel width of `text` at the given font size, using a
/// per-character width model: wide chars ~1 em, ASCII ~0.52 em,
/// spaces ~0.3 em, everything else ~0.6 em. With `mono`, ASCII is
/// ~0.60 em (the monospace face's advance).
pub fn text_width_est(text: &str, size: f32) -> f32 {
    text_width_est_mono(text, size, false)
}

pub fn text_width_est_mono(text: &str, size: f32, mono: bool) -> f32 {
    // Byte-wise fast path: this runs over every span of a large
    // document when the height cache is built. ASCII bytes are
    // handled directly; multi-byte chars are decoded only to test
    // for full-width ranges.
    let ascii_w = size * if mono { 0.60 } else { 0.545 };
    let space_w = size * 0.30;
    let other_w = size * 0.60;
    let bytes = text.as_bytes();
    let mut w = 0.0f32;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            w += if b == b' ' { space_w } else { ascii_w };
            i += 1;
        } else {
            let rest = &text[i..];
            let c = rest.chars().next().unwrap_or('\u{fffd}');
            w += if is_wide(c) { size } else { other_w };
            i += c.len_utf8();
        }
    }
    w
}

/// Height of a run of inline spans when wrapped at `avail_w`.
/// `size` is the font size the spans are rendered at;
/// `line_height` is the line-height setting multiplier.
pub fn spans_height(spans: &[InlineSpan], avail_w: f32, size: f32, line_height: f32) -> f32 {
    spans_height_with_factor(
        spans,
        avail_w,
        size,
        line_height.max(PROP_LINE_HEIGHT_FLOOR),
    )
}

/// Table-cell variant of [`spans_height_with_factor`]: Grid columns are
/// narrow (tens of px), so the width floor is 8 px instead of 40 px —
/// the 40 px floor would silently widen every cell and undercount
/// wrapped lines.
pub fn spans_height_cell(spans: &[InlineSpan], avail_w: f32, size: f32) -> f32 {
    let avail_w = avail_w.max(8.0);
    let mut width = 0.0f32;
    for span in spans {
        width += text_width_est(&span.text, size);
    }
    let lines = (width / avail_w).ceil().max(1.0);
    lines * size * TABLE_LINE_HEIGHT_FACTOR
}

pub fn spans_height_with_factor(
    spans: &[InlineSpan],
    avail_w: f32,
    size: f32,
    line_factor: f32,
) -> f32 {
    let avail_w = avail_w.max(40.0);
    let mut width = 0.0f32;
    let mut has_image = false;
    for span in spans {
        if span.image.is_some() {
            has_image = true;
            continue;
        }
        // Math / sub / superscript spans are small; count their text at
        // the base size — close enough for an estimate.
        width += text_width_est(&span.text, size);
    }
    let lines = (width / avail_w).ceil().max(1.0);
    let mut h = lines * size * line_factor;
    if has_image {
        // Images are capped at 480 px tall by the renderer.
        h += 200.0;
    }
    h
}

/// Height of one wrapped line of monospace text at `size`.
fn mono_line_height(size: f32) -> f32 {
    size * MONO_LINE_HEIGHT_FACTOR
}

fn children_height(
    children: &[Block],
    avail_w: f32,
    font_size: f32,
    zoom: f32,
    code_line_numbers: bool,
    line_height: f32,
    heading_scale: [f32; 6],
    heading_margins: [(f32, f32); 6],
    heading_rules: [f32; 6],
) -> f32 {
    let gaps = children.len().saturating_sub(1) as f32 * BLOCK_GAP_PX;
    children
        .iter()
        .map(|c| {
            estimate_block_height(c, avail_w, font_size, zoom, code_line_numbers, line_height, heading_scale, heading_margins, heading_rules)
        })
        .sum::<f32>()
        + gaps
}

/// Estimated content height of one block (without the 8 px gap).
/// `font_size` is `OpenMdApp::font_size()` (zoom already applied) and
/// `zoom` is the raw zoom factor; the formulas mirror `render.rs`,
/// which applies `zoom` a second time to most sizes.
#[allow(clippy::too_many_arguments)]
pub fn estimate_block_height(
    block: &Block,
    avail_w: f32,
    font_size: f32,
    zoom: f32,
    code_line_numbers: bool,
    line_height: f32,
    heading_scale: [f32; 6],
    heading_margins: [(f32, f32); 6],
    heading_rules: [f32; 6],
) -> f32 {
    estimate_block_height_at(
        block,
        avail_w,
        font_size,
        zoom,
        code_line_numbers,
        line_height,
        heading_scale,
        heading_margins,
        heading_rules,
        None,
    )
}

/// [`estimate_block_height`] for a block at a known document
/// position: `first_heading_top` is `Some(theme value)` only
/// for the document-opening block, whose heading top space
/// is the theme's first-heading top instead of the level's
/// top margin (render.rs D-110; the estimate used the margin
/// for every heading, under-reserving e.g. Whitey's 128 px
/// first-H1 top as its 91 px margin, Github's 11 as 4).
#[allow(clippy::too_many_arguments)]
pub fn estimate_block_height_at(
    block: &Block,
    avail_w: f32,
    font_size: f32,
    zoom: f32,
    code_line_numbers: bool,
    line_height: f32,
    heading_scale: [f32; 6],
    heading_margins: [(f32, f32); 6],
    heading_rules: [f32; 6],
    first_heading_top: Option<f32>,
) -> f32 {
    let _ = code_line_numbers;
    match &block.kind {
        BlockKind::Heading(level) => {
            let li = ((*level).clamp(1, 6) - 1) as usize;
            let size = font_size * heading_scale[li] * zoom;
            // Mirror the renderer (R13 D-186): 1.25 line
            // height, the theme's top margin (px at a 16 px
            // body), the rule under the heading, and the
            // bottom margin folded in as an adjustment to
            // the caller's BLOCK_GAP_PX. The old flat
            // 1.3/+13/+9 formula overestimated a Github H2
            // by ~17 px; sixty of them inflated the content
            // height ~10%, shrinking the scrollbar handle
            // (58 vs Typora's 72 px) and overshooting
            // outline jumps. The +3 is the column's
            // item_spacing between the margin/rule rows.
            let scale = font_size / 16.0 * zoom;
            let (top, bottom) = heading_margins[li];
            let top = first_heading_top.unwrap_or(top);
            spans_height_with_factor(&block.spans, avail_w, size, 1.25)
                + top * scale
                // The rule rows are fixed px in the renderer
                // (4+1 full, 14 text), not zoomed; multiplying
                // by zoom here drifted the estimate at zoom
                // != 1 (dyn2 F).
                + heading_rules[li]
                + bottom * scale
                - BLOCK_GAP_PX
                + 3.0
        }
        BlockKind::Paragraph => spans_height(&block.spans, avail_w, font_size * zoom, line_height),
        BlockKind::BlockQuote => {
            let inner = if block.children.is_empty() {
                spans_height(&block.spans, avail_w - 20.0, font_size * zoom, line_height)
            } else {
                children_height(
                    &block.children,
                    avail_w - 20.0,
                    font_size,
                    zoom,
                    code_line_numbers,
                    line_height,
                    heading_scale,
                    heading_margins,
                    heading_rules,
                )
            };
            inner + 4.0 // Quote frame margins (left 16, top/bottom 2)
        }
        BlockKind::List { .. } => estimate_list_height(block, avail_w, font_size, zoom, code_line_numbers, line_height, heading_scale, heading_margins, heading_rules, 0),
        BlockKind::DefinitionList => block
            .items
            .iter()
            .map(|item| {
                spans_height(&item.spans, avail_w, font_size * zoom, line_height)
                    + children_height(
                        &item.children,
                        avail_w - 24.0,
                        font_size,
                        zoom,
                        code_line_numbers,
                        line_height,
                        heading_scale,
                        heading_margins,
                        heading_rules,
                    )
            })
            .sum::<f32>()
            + 8.0,
        BlockKind::CodeBlock { .. } => {
            // Each source line is one `ui.horizontal` row in the
            // renderer at the code pitch (1.45); long lines wrap
            // to extra visual rows.
            let mono = font_size * 0.875 * zoom;
            let lh = mono_line_height(mono);
            let mut rows = 0.0f32;
            let content = openmd_markdown::code_block_content(block);
            for line in content.lines() {
                let visual =
                    (text_width_est_mono(line, mono, true) / avail_w.max(40.0)).ceil().max(1.0);
                rows += visual;
            }
            rows.max(1.0) * lh + 24.0 + 10.0 // frame padding + reserved floating-bar margin
        }
        BlockKind::Table => {
            // Mirror the renderer: columns distributed over the
            // full content width, cells padded 10px a side and
            // 8px top/bottom (~38px single-line rows).
            let cell_size = font_size * zoom;
            let ncols = block
                .rows
                .first()
                .map(|r| r.len().max(1))
                .unwrap_or(1);
            let mut widths = vec![64.0f32; ncols];
            for row in &block.rows {
                for (ci, cell) in row.iter().enumerate() {
                    if ci >= ncols {
                        break;
                    }
                    let text_w: f32 = cell
                        .iter()
                        .map(|sp| text_width_est(&sp.text, cell_size))
                        .sum();
                    widths[ci] = widths[ci].max((text_w * 1.08 + 24.0).min(420.0));
                }
            }
            let target = (avail_w - 14.0 - 6.0 * (ncols.saturating_sub(1)) as f32).max(80.0);
            let total: f32 = widths.iter().sum();
            if total > 0.0 {
                let scale = target / total;
                for w in widths.iter_mut() {
                    *w = (*w * scale).max(48.0);
                }
            }
            let mut h = 2.0; // grip row (toolbar floats, no strip)
            for row in &block.rows {
                let mut row_h = cell_size * TABLE_LINE_HEIGHT_FACTOR;
                for (ci, cell) in row.iter().enumerate() {
                    let w = widths.get(ci).copied().unwrap_or(64.0);
                    row_h = row_h.max(spans_height_cell(cell, (w - 20.0).max(8.0), cell_size));
                }
                h += row_h + 14.0; // cell vertical padding
            }
            h
        }
        BlockKind::Hr => 9.0,
        // Definitions render in place (R3 D-49): one small
        // line plus the block gap, wrapping like prose.
        BlockKind::FootnoteDef { .. } => {
            spans_height(&block.spans, avail_w, font_size * zoom * 0.875, line_height) + 12.0
        }
        BlockKind::Html if !block.children.is_empty() => children_height(
            &block.children,
            avail_w,
            font_size,
            zoom,
            code_line_numbers,
            line_height,
            heading_scale,
            heading_margins,
            heading_rules,
        ),
        BlockKind::Yaml | BlockKind::Html => {
            let lines = block.source.lines().count().max(1) as f32;
            lines * mono_line_height(font_size * 0.875 * zoom) + 24.0
        }
        BlockKind::Toc => {
            // "Contents" label + one line per heading is over-counted
            // here (headings live on the ParsedDoc, not the block); use
            // the block source as a rough proxy instead.
            let lines = block.source.lines().count().max(1) as f32;
            (lines + 1.0) * font_size * zoom * line_height.max(PROP_LINE_HEIGHT_FLOOR)
        }
        BlockKind::Math { .. } => (font_size * zoom) * 2.6 + 8.0,
        // Rough per-source-line estimate: a 3000-node flowchart is
        // ~10^5 px tall, and estimating 240 px made the scrollbar
        // (and scroll position) jump violently when the measured
        // height replaced the estimate. The measured height still
        // wins once the block has rendered.
        BlockKind::Diagram { .. } => {
            let lines = block.source.lines().count() as f32;
            (lines * 40.0).clamp(240.0, 400_000.0)
        }
        BlockKind::Callout { .. } => {
            let inner = if block.children.is_empty() {
                spans_height(&block.spans, avail_w - 20.0, font_size * zoom, line_height)
            } else {
                children_height(
                    &block.children,
                    avail_w - 20.0,
                    font_size,
                    zoom,
                    code_line_numbers,
                    line_height,
                    heading_scale,
                    heading_margins,
                    heading_rules,
                )
            };
            font_size * zoom * line_height.max(PROP_LINE_HEIGHT_FLOOR) + inner + 4.0
            // label line + frame padding
        }
    }
}

fn estimate_list_height(
    block: &Block,
    avail_w: f32,
    font_size: f32,
    zoom: f32,
    code_line_numbers: bool,
    line_height: f32,
    heading_scale: [f32; 6],
    heading_margins: [(f32, f32); 6],
    heading_rules: [f32; 6],
    depth: usize,
) -> f32 {
    let indent = depth as f32 * 30.0 + 31.0;
    let mut h = 0.0f32;
    for item in &block.items {
        h += estimate_item_height(
            item,
            avail_w - indent,
            font_size,
            zoom,
            code_line_numbers,
            line_height,
            heading_scale,
            heading_margins,
            heading_rules,
            depth,
        );
        // Per-item row spacing in the renderer: egui's default
        // item_spacing.y (3 px) + the 5px item gap (Typora item
        // pitch ~34px at 16px body).
        h += 8.0;
    }
    h
}

fn estimate_item_height(
    item: &ListItem,
    avail_w: f32,
    font_size: f32,
    zoom: f32,
    code_line_numbers: bool,
    line_height: f32,
    heading_scale: [f32; 6],
    heading_margins: [(f32, f32); 6],
    heading_rules: [f32; 6],
    depth: usize,
) -> f32 {
    let size = font_size * zoom;
    let mut h = spans_height(&item.spans, avail_w, size, line_height);
    // Wrapped rows inside a list item keep egui's default
    // item_spacing.y (3 px) between rows (render_spans_inline does
    // not zero it, unlike paragraph rendering).
    let line_h = size * line_height.max(PROP_LINE_HEIGHT_FLOOR);
    let lines = (h / line_h).round().max(1.0);
    h += (lines - 1.0) * 3.0;
    for child in &item.children {
        h += match &child.kind {
            BlockKind::List { .. } => estimate_list_height(
                child,
                avail_w,
                font_size,
                zoom,
                code_line_numbers,
                line_height,
                heading_scale,
                heading_margins,
                heading_rules,
                depth + 1,
            ),
            _ => estimate_block_height(
                child,
                avail_w,
                font_size,
                zoom,
                code_line_numbers,
                line_height,
                heading_scale,
                heading_margins,
                heading_rules,
            ),
        };
    }
    h
}

/// Prefix sums of `heights`: `prefix[i]` is the y offset of block `i`,
/// `prefix[n]` the total height. Length is `heights.len() + 1`.
#[cfg(test)]
pub fn build_prefix(heights: &[f32]) -> Vec<f32> {
    let mut prefix = Vec::with_capacity(heights.len() + 1);
    build_prefix_into(heights, &mut prefix);
    prefix
}

/// `build_prefix` reusing `prefix`'s allocation (the renderer
/// rebuilds prefix sums on scroll frames; a fresh Vec per frame
/// for a 10k-block document is pure allocator churn).
pub fn build_prefix_into(heights: &[f32], prefix: &mut Vec<f32>) {
    prefix.clear();
    prefix.reserve(heights.len() + 1);
    prefix.push(0.0);
    let mut acc = 0.0f32;
    for h in heights {
        acc += h.max(1.0);
        prefix.push(acc);
    }
}

/// Half-open range `[first, last)` of blocks intersecting
/// `[vis_top, vis_bottom)` given the prefix sums. Returns `(0, 0)`
/// when the document is empty.
pub fn visible_range(prefix: &[f32], vis_top: f32, vis_bottom: f32) -> (usize, usize) {
    let n = prefix.len().saturating_sub(1);
    if n == 0 || vis_bottom <= 0.0 {
        return (0, 0);
    }
    // First block whose bottom edge is below vis_top.
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if prefix[mid + 1] <= vis_top {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let first = lo.min(n);
    // First block whose top edge is at or below vis_bottom.
    let mut lo = first;
    let mut hi = n;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if prefix[mid] < vis_bottom {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let last = lo.min(n);
    (first, last.max(first))
}

#[cfg(test)]
mod tests {
    const GITHUB_MARGINS: [(f32, f32); 6] = [
        (4.0, 8.8),
        (0.0, 10.8),
        (0.0, 11.2),
        (5.0, 9.8),
        (5.0, 10.2),
        (5.0, 18.8),
    ];
    const GITHUB_RULES: [f32; 6] = [5.0, 5.0, 0.0, 0.0, 0.0, 0.0];
    use super::*;
    use openmd_markdown::{BlockKind, InlineSpan};

    fn para(text: &str) -> Block {
        let mut b = Block::new(BlockKind::Paragraph, 0, text.len(), text.to_string());
        b.spans = vec![InlineSpan::plain(text, 0, text.len())];
        b
    }

    #[test]
    fn text_width_cjk_wider_than_ascii() {
        let cjk = text_width_est("中文中文", 15.0);
        let ascii = text_width_est("abcd", 15.0);
        assert!(cjk > ascii, "cjk {cjk} vs ascii {ascii}");
    }

    #[test]
    fn paragraph_height_grows_with_wrapping() {
        let short = para("hello world");
        let long = para(&"hello world ".repeat(200));
        let hs = estimate_block_height(&short, 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        let hl = estimate_block_height(&long, 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(hl > hs * 4.0, "short {hs} long {hl}");
        // Narrower viewport wraps more.
        let narrow = estimate_block_height(&long, 200.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(narrow > hl);
    }

    #[test]
    fn code_block_height_scales_with_lines() {
        let one = Block::new(
            BlockKind::CodeBlock { lang: Some("rust".into()) },
            0, 20, "```rust\nfn a() {}\n```".to_string(),
        );
        let many = Block::new(
            BlockKind::CodeBlock { lang: Some("rust".into()) },
            0, 20, format!("```rust\n{}\n```", "fn a() {}\n".repeat(20)),
        );
        let h1 = estimate_block_height(&one, 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        let h2 = estimate_block_height(&many, 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(h2 > h1 * 3.0, "one {h1} many {h2}");
    }

    #[test]
    fn code_block_matches_perf_doc_measurement() {
        // 12 rust lines like the perf doc's code blocks. v15:
        // code pitch is 1.45 and the trailing-newline second
        // row is gone (v9 measured 477px double-spaced), plus
        // the floating bar's 24px reserved margin:
        // 12 rows x 14px x 1.45 + frame 16 + reserved 24
        // = ~284px.
        let src = format!(
            "```rust\n{}\n```",
            (0..12)
                .map(|i| format!(
                    "fn function_{}() -> i32 {{ let x = {} * 1; println!(\"value {{}} section {{}}\", x, 1); x }}",
                    i, i
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let b = Block::new(
            BlockKind::CodeBlock { lang: Some("rust".into()) },
            0,
            src.len(),
            src,
        );
        let h = estimate_block_height(&b, 1060.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(
            (h - 284.0).abs() < 40.0,
            "code block estimate {h} vs measured 284"
        );
    }

    #[test]
    fn table_matches_perf_doc_measurement() {
        // 11-row x 6-col table like the perf doc's. v15 rows
        // are padded cells (~36px at this size: 14px text x
        // 1.43 + 16px vertical padding) under a 22px toolbar
        // row and 8px grip row: 30 + 11 x 36 = ~426px (the
        // v8 probe measured ~327px for the old unpadded grid).
        let mut b = Block::new(BlockKind::Table, 0, 100, String::new());
        let mut rows: Vec<Vec<Vec<InlineSpan>>> = vec![vec![
            vec![InlineSpan::plain("列 A", 0, 3)],
            vec![InlineSpan::plain("列 B", 0, 3)],
            vec![InlineSpan::plain("列 C", 0, 3)],
            vec![InlineSpan::plain("列 D", 0, 3)],
            vec![InlineSpan::plain("列 E", 0, 3)],
            vec![InlineSpan::plain("列 F", 0, 3)],
        ]];
        for i in 0..10 {
            rows.push(vec![
                vec![InlineSpan::plain(&format!("数据 {}", i), 0, 5)],
                vec![InlineSpan::plain("3101", 0, 4)],
                vec![InlineSpan::plain(
                    &format!("文本内容 {} 较长的单元格文本", i),
                    0,
                    20,
                )],
                vec![InlineSpan::plain("0.6600", 0, 6)],
                vec![InlineSpan::plain("状态 OK", 0, 5)],
                vec![InlineSpan::plain(&format!("备注 {}", i), 0, 4)],
            ]);
        }
        b.rows = rows;
        let h = estimate_block_height(&b, 1060.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(
            (h - 426.0).abs() < 65.0,
            "table estimate {h} vs measured ~426"
        );
    }

    #[test]
    fn heading_bigger_than_paragraph() {
        let mut h = Block::new(BlockKind::Heading(1), 0, 5, "# Hi".to_string());
        h.spans = vec![InlineSpan::plain("Hi", 0, 2)];
        let hh = estimate_block_height(&h, 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        let ph = estimate_block_height(&para("Hi"), 1000.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES);
        assert!(hh > ph);
    }

    #[test]
    fn prefix_sums_are_offsets() {
        let p = build_prefix(&[10.0, 20.0, 30.0]);
        assert_eq!(p, vec![0.0, 10.0, 30.0, 60.0]);
        assert!(build_prefix(&[]).is_empty() == false);
        assert_eq!(build_prefix(&[]), vec![0.0]);
    }

    #[test]
    fn visible_range_finds_intersecting_blocks() {
        // Blocks of 100 px each: [0,100) [100,200) [200,300) [300,400).
        let p = build_prefix(&[100.0, 100.0, 100.0, 100.0]);
        assert_eq!(visible_range(&p, 0.0, 100.0), (0, 1));
        assert_eq!(visible_range(&p, 50.0, 150.0), (0, 2));
        assert_eq!(visible_range(&p, 100.0, 200.0), (1, 2));
        assert_eq!(visible_range(&p, 350.0, 1000.0), (3, 4));
        assert_eq!(visible_range(&p, 500.0, 600.0), (4, 4));
        assert_eq!(visible_range(&p, 0.0, 0.0), (0, 0));
        assert_eq!(visible_range(&build_prefix(&[]), 0.0, 100.0), (0, 0));
    }

    #[test]
    fn overscan_never_zero_while_width_unsettled() {
        // Throttled width estimate: small overscan, never
        // 0 (blank-strip regression). A sidebar slide with
        // a settled column width has exact heights and
        // renders just the viewport (dyn5 A D-146).
        assert_eq!(overscan_px(true, false, false, None), 0.0);
        assert_eq!(overscan_px(false, true, false, None), 200.0);
        assert_eq!(overscan_px(true, true, true, None), 200.0);
        assert_eq!(overscan_px(false, true, true, Some(50.0)), 200.0);
        // Settled modal/fade keeps the frame budget.
        assert_eq!(overscan_px(false, false, true, None), 0.0);
        // Scroll animation: leading-edge cover only (R14
        // D-178); idle keeps the full overscan.
        assert_eq!(overscan_px(false, false, false, Some(2000.0)), 96.0);
        // Wheel-notch travel scales the cover down (dyn5 A).
        assert_eq!(overscan_px(false, false, false, Some(40.0)), 64.0);
        assert_eq!(overscan_px(false, false, false, Some(120.0)), 96.0);
        assert_eq!(overscan_px(false, false, false, None), OVERSCAN_PX);
        assert_eq!(
            overscan_pair(false, false, false, false, Some(2000.0)),
            (0.0, 96.0)
        );
        assert_eq!(
            overscan_pair(false, false, false, false, Some(-2000.0)),
            (96.0, 0.0)
        );
        // Selection drag: no overscan (R14 D-174).
        assert_eq!(
            overscan_pair(false, false, false, true, None),
            (0.0, 0.0)
        );
    }

    #[test]
    fn render_segments_far_editing_block_alone() {
        // Far editing/scroll-to blocks render as single-block
        // segments; the span between is not laid out.
        assert_eq!(
            render_segments(100, 130, 1000, &[Some(900), None]),
            vec![(100, 130), (900, 901)]
        );
        assert_eq!(
            render_segments(100, 130, 1000, &[Some(5), Some(900)]),
            vec![(5, 6), (100, 130), (900, 901)]
        );
        // Inside / adjacent extras merge into the range.
        assert_eq!(
            render_segments(100, 130, 1000, &[Some(110), Some(130)]),
            vec![(100, 131)]
        );
        assert_eq!(
            render_segments(100, 130, 1000, &[Some(99), Some(99)]),
            vec![(99, 130)]
        );
        // Out-of-range extras and empty visible range.
        assert_eq!(render_segments(0, 0, 10, &[Some(10), None]), Vec::new());
        assert_eq!(
            render_segments(10, 10, 10, &[Some(3), None]),
            vec![(3, 4)]
        );
        let total: usize = render_segments(100, 130, 1000, &[Some(900), Some(5)])
            .iter()
            .map(|seg| seg.1 - seg.0)
            .sum();
        assert_eq!(total, 32, "not the 801-block expanded span");
    }

    #[test]
    fn heading_estimate_first_top_and_unzoomed_rule() {
        let mut h = Block::new(BlockKind::Heading(1), 0, 5, "# Hi".to_string());
        h.spans = vec![InlineSpan::plain("Hi", 0, 2)];
        let scale = [2.25, 1.75, 1.5, 1.25, 1.0, 0.875];
        // Non-first: level top margin (Github H1 = 4).
        let plain = estimate_block_height(
            &h, 1000.0, 16.0, 1.0, false, 1.6, scale, GITHUB_MARGINS, GITHUB_RULES,
        );
        // First block: Whitey-style first_heading_top 128
        // replaces the 4 px margin (scale = 16/16*1 = 1).
        let first = estimate_block_height_at(
            &h,
            1000.0,
            16.0,
            1.0,
            false,
            1.6,
            scale,
            GITHUB_MARGINS,
            GITHUB_RULES,
            Some(128.0),
        );
        assert!((first - plain - 124.0).abs() < 0.01, "first {first} plain {plain}");
        // Rule rows are fixed px in the renderer: at zoom 2
        // the full-rule heading exceeds the no-rule one by
        // exactly the 5 px rule, not 10.
        let no_rules = [0.0; 6];
        let with_rule = estimate_block_height(
            &h, 1000.0, 16.0, 2.0, false, 1.6, scale, GITHUB_MARGINS, GITHUB_RULES,
        );
        let without_rule = estimate_block_height(
            &h, 1000.0, 16.0, 2.0, false, 1.6, scale, GITHUB_MARGINS, no_rules,
        );
        assert!(
            (with_rule - without_rule - 5.0).abs() < 0.01,
            "rule delta {}",
            with_rule - without_rule
        );
    }

    #[test]
    fn visible_range_with_fractional_heights() {
        let p = build_prefix(&[33.5, 66.5, 100.0]);
        assert_eq!(visible_range(&p, 30.0, 40.0), (0, 2));
        assert_eq!(visible_range(&p, 100.0, 101.0), (2, 3));
    }
    #[test]
    fn list_height_matches_perf_doc_measurement() {
        // perf-big list block: 8 items, each wrapping to 2 lines
        // with a 1-line nested child; measured 664 px incl. the
        // 8 px block gap in the v9 Xvfb probe (avail ~1060 px).
        // v15 adds a 2px item gap after each of the 16 items
        // (8 + 8 nested), so the measurement becomes ~696px.
        // UI-D (Typora list pitch) adds 3px more per item and a
        // 12px block gap: ~748px.
        // Item text width must wrap to exactly 2 lines: ~130 CJK
        // chars at 15 px = 1950 px over ~1036 px available.
        let item_text = "列".repeat(130);
        let mut b = Block::new(
            BlockKind::List { ordered: false, start: 0 },
            0,
            100,
            String::new(),
        );
        for _ in 0..8 {
            let mut child = Block::new(
                BlockKind::List { ordered: false, start: 0 },
                0,
                10,
                String::new(),
            );
            child.items = vec![ListItem {
                checked: None,
                spans: vec![InlineSpan::plain("子项", 0, 6)],
                children: Vec::new(),
                source_start: 0,
                source_end: 10,
            }];
            b.items.push(ListItem {
                checked: None,
                spans: vec![InlineSpan::plain(&item_text, 0, item_text.len())],
                children: vec![child],
                source_start: 0,
                source_end: 100,
            });
        }
        let h = estimate_block_height(&b, 1060.0, 15.0, 1.0, false, 1.6, [2.25, 1.75, 1.5, 1.25, 1.0, 0.875], GITHUB_MARGINS, GITHUB_RULES) + BLOCK_GAP_PX;
        assert!(
            (h / 748.0 - 1.0).abs() < 0.03,
            "list estimate {h} vs measured 748"
        );
    }
}
