//! Themes: token structs + two built-in themes + HTML export CSS.
//!
//! All colors and CSS here are written from scratch for OpenMD; nothing is
//! copied from Typora's theme files.

use egui::{Color32, Context, Visuals};

/// Design tokens for one theme. The app renders from these; `css()` below
/// is the matching stylesheet embedded into exported HTML.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeTokens {
    pub name: &'static str,
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub code_bg: Color32,
    pub code_text: Color32,
    pub border: Color32,
    pub heading: Color32,
    pub link: Color32,
    pub quote_bar: Color32,
    pub quote_bg: Color32,
    pub selection: Color32,
    /// Highlight (`==...==`) background.
    pub highlight: Color32,
    pub dark: bool,
    /// User-theme overrides (v19-c): `None` keeps the app setting /
    /// built-in layout. Typora themes restyle fonts, measure and
    /// code colours, not just palette colours.
    pub content_width: Option<f32>,
    pub font_size: Option<f32>,
    pub line_height: Option<f32>,
    /// "serif" | "sansSerif" | "monospace" (mapped in user_themes).
    pub font_family: Option<&'static str>,
    /// Syntect theme name for code blocks (validated at use).
    pub code_theme: Option<&'static str>,
    /// Heading sizes as multiples of the body size (H1..H6),
    /// sampled per theme: Typora's themes differ a lot here
    /// (Pixyll/Whitey have display-size H1s, Newsprint's are
    /// barely above body size).
    pub heading_scale: [f32; 6],
    /// H6 renders in `muted` grey (Github/Night) instead of the
    /// heading colour (other themes).
    pub h6_muted: bool,
    /// Code-block token colours (comment / keyword / string /
    /// number / function / builtin). Typora's light themes share
    /// one CodeMirror-style palette and Night has its own dark
    /// variant; neither matches a stock syntect theme, so the
    /// colours are tokens and `render::highlight` builds a
    /// syntect theme from them.
    pub code_comment: Color32,
    pub code_keyword: Color32,
    pub code_string: Color32,
    pub code_number: Color32,
    pub code_function: Color32,
    pub code_builtin: Color32,
    /// Type/annotation, operator/docstring, and interpolated
    /// variable colours (R4 D-44: Typora #3300AA / #C1742E /
    /// #DD672D in the light themes).
    pub code_type: Color32,
    pub code_operator: Color32,
    pub code_variable: Color32,
    /// Per-theme typography beyond colour: heading alignment /
    /// weight / rules / margins, quote and link styling, YAML
    /// fill, table-header case. Typora's themes differ in all
    /// of these (Whitey centres serif headings, Pixyll italicises
    /// quotes, Newsprint uppercases table headers, …), so they
    /// are tokens sampled per theme, not one global layout.
    pub typo: ThemeTypography,
}

/// Rule drawn under a heading level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadingRule {
    None,
    /// Full content-column width (Github H1/H2, Newsprint H1).
    Full,
    /// Only as wide as the heading text, centred with it
    /// (Whitey H2).
    Text,
}

/// Table border/fill style per theme (R4 D-111): Github/Night
/// full grid, Whitey/Pixyll horizontal rules only, Newsprint
/// colour bands without vertical rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableStyle {
    Grid,
    Horizontal,
    Banded,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeTypography {
    pub heading_center: [bool; 6],
    pub heading_italic: [bool; 6],
    pub heading_bold: [bool; 6],
    /// Heading font class: `None` follows the body family,
    /// `Some(true)` serif, `Some(false)` sans (Pixyll pairs a
    /// serif body with sans display headings).
    pub heading_serif: Option<bool>,
    pub heading_rule: [HeadingRule; 6],
    /// (top, bottom) heading margins in px at a 16px body,
    /// scaled with the body size. Top applies when the heading
    /// is not the first block.
    pub heading_margins: [(f32, f32); 6],
    pub quote_italic: bool,
    /// Quote text in `muted` (Github/Pixyll/Newsprint) vs body
    /// colour (Whitey).
    pub quote_muted: bool,
    /// Links underlined at rest (Pixyll/Newsprint/Night) vs
    /// only on hover (Github/Whitey).
    pub link_underline: bool,
    /// YAML front matter on a filled panel vs plain on the page
    /// background (Newsprint/Night).
    pub yaml_fill: bool,
    /// Table headers in uppercase (Newsprint).
    pub table_header_uppercase: bool,
    /// Extra inset inside the content column (Whitey/Pixyll
    /// body text sits 30px inside the 1100px column; the YAML
    /// block still spans the full column).
    pub content_inset: f32,
    /// Space above the first block (px). Github 22; Pixyll's
    /// YAML block hugs the menu bar, Whitey's starts higher.
    pub top_padding: f32,
    /// YAML block geometry at a 16px body: (pad_x, pad_top,
    /// pad_bottom, line pitch). Measured per theme (R3):
    /// Github 71px tall for two lines, Whitey 87, Pixyll ~72.
    pub yaml_geom: (f32, f32, f32, f32),
    /// YAML fill colour override (Whitey #F8F8F8, Pixyll
    /// #FAFAFA); `None` keeps the panel_alt/Github rule.
    pub yaml_bg: Option<Color32>,
    /// Table header fill override (Newsprint #DADADA over a
    /// #E8E7E7 zebra); `None` keeps panel_alt.
    pub table_header_bg: Option<Color32>,
    /// No header/zebra table fill at all (Night).
    pub table_plain: bool,
    /// Block-quote geometry: (text indent, bar x offset, bar
    /// width) from the column text edge, measured R3.
    pub quote_geom: (i8, f32, f32),
    /// Space above a heading that opens the document (px at a
    /// 16px body, on top of `top_padding`). R4 D-110: the
    /// display themes keep a large H1 top margin even as the
    /// first block (Night/Newsprint/Pixyll/Whitey H1 ink sat
    /// 54-109px too high without YAML, while Github's 11px
    /// was already right).
    pub first_heading_top: f32,
    /// Per-level heading colour overrides (Night H4/H6 are
    /// white, the rest #DEDEDE, R4 D-61); `None` keeps the
    /// theme heading colour.
    pub heading_color_overrides: [Option<Color32>; 6],
    /// YAML text colour override (Night #CCCCCC); `None`
    /// keeps the muted colour.
    pub yaml_text: Option<Color32>,
    /// Table border/fill style (R4 D-111).
    pub table_style: TableStyle,
    /// Table cell vertical padding (px): row heights measure
    /// 39/37/32/47/43 across the five themes (R4).
    pub table_row_pad_y: i8,
    /// Extra (left, right) table inset inside the column.
    pub table_inset: (f32, f32),
    /// Amount subtracted from a heading's bottom margin when
    /// a table follows it (margin collapse, R4: Github 13,
    /// Night -3, Newsprint 23, Pixyll 9, Whitey 14).
    pub heading_table_collapse: f32,
    /// Code-block geometry: (extra left inset, right inset,
    /// inner pad_x, pad_top, pad_bottom, line pitch at a
    /// 16px body, border colour, corner radius). `None`
    /// border = no frame stroke (Night/Newsprint, R4 D-73).
    pub code_geom: (f32, f32, i8, i8, i8, f32, Option<Color32>, f32),
    /// Gap after a code block / table (px, R4: Newsprint
    /// code blocks carry a larger bottom margin, Whitey's
    /// table-to-code gap is tighter).
    pub code_gap_after: f32,
    pub table_gap_after: f32,
    /// TOC geometry at a 16px body: (space above the list,
    /// row pitch, gap after the list). R5 D-115: Github was
    /// aligned (8/23/50) but the other themes' TOC rows and
    /// the heading below drifted up to 50px (Night Alpha
    /// +27, Whitey -50) because these were global constants.
    pub toc_geom: (f32, f32, f32),
    /// Space above a paragraph that opens the document (px
    /// at a 16px body, on top of `top_padding`). R5 D-116:
    /// Github first-paragraph ink sat 13px high (65 vs 78);
    /// the paragraph's top margin does not collapse into
    /// the column padding, unlike the H1 case (D-110).
    /// R6 D-116 measured the other themes (ink 78/74/44/59
    /// vs Typora 71/87/77/76 for Night/Newsprint/Pixyll/
    /// Whitey with the inherited 13), so each theme now
    /// carries its own value (6/26/46/30).
    pub first_paragraph_top: f32,
    /// Paragraph -> blockquote gap (px). R5 D-62: Night's
    /// quote sits 22px lower than the Github gap puts it.
    pub quote_gap_before: f32,
    /// Gaps between blockquote children: (after a paragraph,
    /// after a nested quote). Night's quote rhythm is much
    /// looser (R5 D-62: pitches 61/56 vs Github ~36/39).
    pub quote_child_gaps: (f32, f32),
    /// Blockquote -> hr gap (px); Night's rule sits lower.
    pub quote_hr_gap: f32,
    /// Extra gap between a heading and a following image-only
    /// paragraph (px at a 16px body). R6 D-115: with the TOC
    /// gap aligned, the image under the Alpha heading still
    /// sat -14/+8/-4/+1px off in Night/Newsprint/Pixyll/
    /// Whitey — the themes' paragraph top margin under a
    /// heading differs, while heading -> text is already
    /// aligned by `heading_margins`, so this is image-only.
    pub heading_image_gap: f32,
    /// Width subtracted from the column for a full-width
    /// top-level single image (px at a 16px body, scaled
    /// with font/zoom; container/inline images pay none).
    /// R7 D-115: the text/table column already
    /// matches Typora in every theme (Github/Night table
    /// x218-1181, Newsprint x273-1126, Pixyll x180-1219),
    /// but Typora's image content box is narrower than
    /// that column — image widths measured 959/959/848/
    /// 1034/1034 against our column-width 964/964/860/
    /// 1052/1052 — so the image cap, not the column,
    /// carries the difference. Narrowing `content_width`
    /// instead would push the aligned table/text edges in.
    pub image_width_inset: f32,
    /// Gap after a paragraph (px at a 16px body, scaled
    /// with the body size). R7 D-116附注: paragraph pitch
    /// measured 41/41/41/46/45 against Typora's 38/50/48/
    /// 46/48 (Github/Night/Newsprint/Pixyll/Whitey) under
    /// the old uniform 12, so the margin is per-theme.
    /// Paragraph -> quote/math keep their own gaps.
    pub paragraph_gap_after: f32,
    /// Gap between a paragraph and a following list (px
    /// at a 16px body). Not the paragraph margin: R7
    /// firstpara ink pitch paragraph -> list measured
    /// 45/45/45/50/49 against Typora's 34/48/48/47/48
    /// under the old uniform 12, so Github's list top
    /// margin collapses far tighter than its paragraph
    /// margin while Night/Newsprint sit looser.
    pub paragraph_list_gap_after: f32,
    /// Gap between two consecutive lists (px at a 16px
    /// body). R7: Github's ordered list sat +13 after
    /// the unordered one (last task item only +2), the
    /// same tight list top margin; other themes were
    /// already aligned at the generic 12.
    pub list_list_gap_after: f32,
}

impl ThemeTypography {
    /// Github-like defaults; other themes override fields.
    pub const fn github() -> Self {
        ThemeTypography {
            heading_center: [false; 6],
            heading_italic: [false; 6],
            heading_bold: [true; 6],
            heading_serif: None,
            heading_rule: [
                HeadingRule::Full,
                HeadingRule::Full,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
            ],
            // Tops are lane E's measured 4/0/0/5/5/5. Bottoms
            // are E's measured gaps (7/10/10/10/10/18, taken at
            // a 1.3 heading line height) plus size*0.05, the
            // compensation for rendering headings at the 1.25
            // line height, so heading ink tops stay at E's
            // verified y (150/210/263/311/355/394).
            heading_margins: [
                (4.0, 8.8),
                // Bottoms trimmed by the H2/H4 size bump
                // (D-14 ink height) so ink tops do not move.
                (0.0, 10.8),
                (0.0, 11.2),
                (5.0, 9.8),
                (5.0, 10.2),
                (5.0, 18.8),
            ],
            quote_italic: false,
            quote_muted: true,
            link_underline: false,
            yaml_fill: true,
            table_header_uppercase: false,
            content_inset: 0.0,
            top_padding: 22.0,
            // Two-line YAML 71px (R4: y59-129; pad_bottom 14,
            // not 15, so the block is 71 not 72 tall and every
            // heading below shifts up the measured 1px).
            yaml_geom: (16.0, 17.0, 14.0, 19.5),
            yaml_bg: None,
            table_header_bg: None,
            table_plain: false,
            quote_geom: (20, 0.0, 4.0),
            first_heading_top: 11.0,
            heading_color_overrides: [None; 6],
            yaml_text: None,
            table_style: TableStyle::Grid,
            table_row_pad_y: 6,
            table_inset: (0.0, 0.0),
            heading_table_collapse: 13.0,
            code_geom: (
                2.0,
                0.0,
                12,
                9,
                4,
                23.0,
                Some(Color32::from_rgb(0xe7, 0xea, 0xed)),
                4.0,
            ),
            // R6 D-120: Github code blocks drifted -2/-3/-4px
            // cumulatively; +1.5/block centres the residual.
            code_gap_after: 13.5,
            table_gap_after: 17.0,
            toc_geom: (8.0, 23.0, 50.0),
            first_paragraph_top: 13.0,
            quote_gap_before: 9.0,
            quote_child_gaps: (7.0, 8.0),
            quote_hr_gap: 8.0,
            heading_image_gap: 0.0,
            // R7 D-115/D-116附注 Github values (see fields).
            image_width_inset: 5.0,
            paragraph_gap_after: 9.0,
            // R8 D-115: R7's Typora list top (150) was the
            // cursor top; the text top is 155, so the R7
            // tightening overshot by 5 (ours 150 vs 155).
            paragraph_list_gap_after: 6.0,
            list_list_gap_after: 1.0,
        }
    }
}

impl ThemeTokens {
    /// Copy with every colour scaled by `k` (dyn6 A D-178):
    /// a modal backdrop of black alpha `a` over colour `C`
    /// is exactly `(1-a/255)*C`, so while a modal is up the
    /// sidebar/document paint from dimmed tokens and the
    /// full-window backdrop blend pass disappears. Images
    /// and cached code-highlight runs keep their colours
    /// (small areas under a modal); everything token-driven
    /// matches the blended result.
    pub fn dimmed(&self, k: f32) -> Self {
        fn d(c: Color32, k: f32) -> Color32 {
            let [r, g, b, a] = c.to_srgba_unmultiplied();
            let s = |v: u8| (v as f32 * k).round().clamp(0.0, 255.0) as u8;
            Color32::from_rgba_unmultiplied(s(r), s(g), s(b), a)
        }
        let mut t = self.clone();
        for c in [
            &mut t.bg,
            &mut t.panel,
            &mut t.panel_alt,
            &mut t.text,
            &mut t.muted,
            &mut t.accent,
            &mut t.code_bg,
            &mut t.code_text,
            &mut t.border,
            &mut t.heading,
            &mut t.link,
            &mut t.quote_bar,
            &mut t.quote_bg,
            &mut t.selection,
            &mut t.highlight,
            &mut t.code_comment,
            &mut t.code_keyword,
            &mut t.code_string,
            &mut t.code_number,
            &mut t.code_function,
            &mut t.code_builtin,
            &mut t.code_type,
            &mut t.code_operator,
            &mut t.code_variable,
        ] {
            *c = d(*c, k);
        }
        t.typo.yaml_bg = t.typo.yaml_bg.map(|c| d(c, k));
        t.typo.table_header_bg = t.typo.table_header_bg.map(|c| d(c, k));
        t.typo.yaml_text = t.typo.yaml_text.map(|c| d(c, k));
        for c in t.typo.heading_color_overrides.iter_mut().flatten() {
            *c = d(*c, k);
        }
        t
    }

    /// Heading font size for `level` (1..=6) at body size `base`.
    pub fn heading_size(&self, level: u8, base: f32) -> f32 {
        base * self.heading_scale[(level.clamp(1, 6) - 1) as usize]
    }

    /// Effective body font size: the theme token wins over the
    /// user setting. This is the one definition preview and
    /// export both use, so they cannot drift apart.
    pub fn effective_font_size(&self, config_size: f32) -> f32 {
        self.font_size.unwrap_or(config_size)
    }

    /// Effective line-height multiplier (theme first).
    pub fn effective_line_height(&self, config_line_height: f32) -> f32 {
        self.line_height.unwrap_or(config_line_height)
    }

    /// Effective font-family name (theme first).
    pub fn effective_font_family<'a>(&'a self, config_family: &'a str) -> &'a str {
        self.font_family.unwrap_or(config_family)
    }
}

/// Checked-checkbox blue, independent of theme accent/link
/// (Typora's checkbox blue is constant across themes).
pub const CHECK_BLUE: Color32 = Color32::from_rgb(0x00, 0x75, 0xff);

/// Shared light code-token palette (sampled from Typora's light
/// themes, which all render code identically).
const LIGHT_CODE: [Color32; 9] = [
    Color32::from_rgb(0xaa, 0x55, 0x00), // comment
    Color32::from_rgb(0x77, 0x00, 0x88), // keyword
    Color32::from_rgb(0xaa, 0x11, 0x11), // string
    Color32::from_rgb(0x11, 0x66, 0x44), // number
    Color32::from_rgb(0x00, 0x00, 0xff), // function / definition
    Color32::from_rgb(0x00, 0x88, 0x55), // builtin / macro
    Color32::from_rgb(0x33, 0x00, 0xaa), // type / annotation
    Color32::from_rgb(0xc1, 0x74, 0x2e), // operator / docstring
    Color32::from_rgb(0xdd, 0x67, 0x2d), // interpolated variable
];

/// Dark code-token palette (sampled from Typora Night).
const DARK_CODE: [Color32; 9] = [
    // R5 D-44 sampled from Typora Night: comments and
    // docstrings are muted tan #A38157 (not #DA924A),
    // functions blue #6093B8 (R6; not #6DC1E7), types #8D8DF0.
    Color32::from_rgb(0xa3, 0x81, 0x57),
    Color32::from_rgb(0xc8, 0x8f, 0xd0),
    Color32::from_rgb(0xd2, 0x6b, 0x6b),
    Color32::from_rgb(0x64, 0xab, 0x8f),
    // R6 D-44: Typora Night function blue is #6093B8.
    Color32::from_rgb(0x60, 0x93, 0xb8),
    Color32::from_rgb(0x1c, 0xc6, 0x85),
    Color32::from_rgb(0x8d, 0x8d, 0xf0),
    Color32::from_rgb(0xa3, 0x81, 0x57),
    Color32::from_rgb(0xe8, 0x9a, 0x5a),
];

/// Heading scale for the extra (non-Typora) themes: the old
/// fixed +13/+9/+5/+2/0/-1 offsets at the default 14pt body.
const DEFAULT_HEADING_SCALE: [f32; 6] = [1.93, 1.64, 1.36, 1.14, 1.0, 0.93];

/// Github-like light theme (own palette, inspired by light GitHub-style docs).
pub fn github_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Github",
        bg: Color32::from_rgb(0xff, 0xff, 0xff),
        panel: Color32::from_rgb(0xfa, 0xfa, 0xfa),
        panel_alt: Color32::from_rgb(0xf8, 0xf8, 0xf8),
        text: Color32::from_rgb(0x33, 0x33, 0x33),
        muted: Color32::from_rgb(0x77, 0x77, 0x77),
        accent: Color32::from_rgb(0x41, 0x83, 0xc4),
        code_bg: Color32::from_rgb(0xf8, 0xf8, 0xf8),
        code_text: Color32::from_rgb(0x33, 0x33, 0x33),
        border: Color32::from_rgb(0xdf, 0xe2, 0xe5),
        heading: Color32::from_rgb(0x33, 0x33, 0x33),
        link: Color32::from_rgb(0x41, 0x83, 0xc4),
        quote_bar: Color32::from_rgb(0xdf, 0xe2, 0xe5),
        quote_bg: Color32::from_rgb(0xff, 0xff, 0xff),
        selection: Color32::from_rgb(0xb6, 0xd7, 0xff),
        highlight: Color32::from_rgb(0xff, 0xff, 0x00),
        dark: false,
        content_width: Some(964.0),
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
        // H2/H4 nudged up by lane E so heading ink heights
        // match Typora (32/23px at a 16px body); H6 = body
        // size per both lanes.
        // R4 D-14: H2/H4 ink height was 1px short (31/22 vs
        // 32/23); a small size bump, bottoms trimmed above.
        heading_scale: [2.25, 1.82, 1.5, 1.315, 1.03, 1.03],
        h6_muted: true,
        code_comment: LIGHT_CODE[0],
        code_keyword: LIGHT_CODE[1],
        code_string: LIGHT_CODE[2],
        code_number: LIGHT_CODE[3],
        code_function: LIGHT_CODE[4],
        code_builtin: LIGHT_CODE[5],
        code_type: LIGHT_CODE[6],
        code_operator: LIGHT_CODE[7],
        code_variable: LIGHT_CODE[8],
        typo: ThemeTypography::github(),
    }
}

/// Night dark theme (own palette).
pub fn night_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Night",
        bg: Color32::from_rgb(0x36, 0x3b, 0x40),
        panel: Color32::from_rgb(0x2e, 0x30, 0x33),
        panel_alt: Color32::from_rgb(0x33, 0x38, 0x3c),
        // Body text sampled #B8BFC6 in Typora Night (headings,
        // table and code text are the brighter #DEDEDE).
        text: Color32::from_rgb(0xb8, 0xbf, 0xc6),
        muted: Color32::from_rgb(0x9d, 0xa2, 0xa6),
        accent: Color32::from_rgb(0x6e, 0xa8, 0xfe),
        code_bg: Color32::from_rgb(0x33, 0x33, 0x33),
        code_text: Color32::from_rgb(0xde, 0xde, 0xde),
        border: Color32::from_rgb(0x47, 0x4d, 0x54),
        heading: Color32::from_rgb(0xde, 0xde, 0xde),
        link: Color32::from_rgb(0xde, 0xde, 0xde),
        quote_bar: Color32::from_rgb(0x47, 0x4d, 0x54),
        quote_bg: Color32::from_rgb(0x36, 0x3b, 0x40),
        selection: Color32::from_rgb(0x35, 0x50, 0x7a),
        highlight: Color32::from_rgb(0x6b, 0x5d, 0x00),
        dark: true,
        content_width: Some(964.0),
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
        // H3 drops to H4 size in Night (ink 20px both, R3).
        heading_scale: [2.5, 1.79, 1.25, 1.25, 1.0, 1.0],
        h6_muted: false,
        code_comment: DARK_CODE[0],
        code_keyword: DARK_CODE[1],
        code_string: DARK_CODE[2],
        code_number: DARK_CODE[3],
        code_function: DARK_CODE[4],
        code_builtin: DARK_CODE[5],
        code_type: DARK_CODE[6],
        code_operator: DARK_CODE[7],
        code_variable: DARK_CODE[8],
        typo: ThemeTypography {
            yaml_fill: false,
            // Night links stay underlined (lane E, D-61).
            link_underline: true,
            // Regular H1/H4/H6, bold H2/H3/H5; no heading
            // rules; loose vertical rhythm (H1 ink top 200
            // after YAML vs Github's 150, R3 D-62).
            heading_bold: [false, true, true, false, true, false],
            heading_rule: [HeadingRule::None; 6],
            // R4 D-62: bottoms retuned so H2-H6/body ink tops
            // land on Typora's (266/321/369/414/456/489, was
            // -2..-13px high).
            heading_margins: [
                (64.0, 6.0),
                (10.0, 5.0),
                (14.0, 5.0),
                (14.0, 4.0),
                (14.0, 5.0),
                (14.0, 11.0),
            ],
            // YAML text pitch 20, dashed rule at y114 (R3).
            yaml_geom: (0.0, 8.0, 8.0, 20.0),
            // Night tables have no header/zebra fill (R3).
            table_plain: true,
            quote_geom: (46, 15.0, 2.0),
            // R4 D-110: first-block H1 ink 84 -> 151.
            first_heading_top: 78.0,
            // R4 D-61: H4/H6 white, other headings #DEDEDE.
            heading_color_overrides: [
                None,
                None,
                None,
                Some(Color32::from_rgb(0xff, 0xff, 0xff)),
                None,
                Some(Color32::from_rgb(0xff, 0xff, 0xff)),
            ],
            yaml_text: Some(Color32::from_rgb(0xcc, 0xcc, 0xcc)),
            table_row_pad_y: 5,
            heading_table_collapse: 1.0,
            // Code text sits 35px inside a borderless square
            // frame, 26px line pitch (R4).
            code_geom: (2.0, 0.0, 33, 14, 4, 26.0, None, 0.0),
            // R5 D-115: TOC rows 210/232/256 vs Typora
            // 221/246/273, Alpha 343 vs 316.
            toc_geom: (19.0, 25.5, 4.0),
            first_paragraph_top: 6.0,
            // R6 D-120: Night code blocks -4/-9/-14 cumulative.
            code_gap_after: 16.5,
            heading_image_gap: 15.0,
            // R7 D-116附注: second paragraph -9, list -12.
            paragraph_gap_after: 21.0,
            paragraph_list_gap_after: 15.0,
            list_list_gap_after: 12.0,
            // R5 D-62: quote first line 580 vs 602, nested
            // 616 vs 663, continuation 655 vs 719, list
            // after the rule 714 vs 801.
            quote_gap_before: 31.0,
            quote_child_gaps: (32.0, 25.0),
            quote_hr_gap: 31.0,
            ..ThemeTypography::github()
        },
    }
}

/// Sepia: warm paper light theme (own palette).
pub fn sepia_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Sepia",
        bg: Color32::from_rgb(0xf7, 0xf0, 0xdd),
        panel: Color32::from_rgb(0xef, 0xe4, 0xcb),
        panel_alt: Color32::from_rgb(0xe9, 0xdb, 0xbd),
        text: Color32::from_rgb(0x43, 0x36, 0x24),
        muted: Color32::from_rgb(0x8a, 0x7a, 0x5c),
        accent: Color32::from_rgb(0xa3, 0x5a, 0x1c),
        code_bg: Color32::from_rgb(0xe6, 0xd6, 0xb4),
        code_text: Color32::from_rgb(0x43, 0x36, 0x24),
        border: Color32::from_rgb(0xd8, 0xc6, 0xa3),
        heading: Color32::from_rgb(0x35, 0x2a, 0x18),
        link: Color32::from_rgb(0xa3, 0x5a, 0x1c),
        quote_bar: Color32::from_rgb(0xc9, 0xa8, 0x6a),
        quote_bg: Color32::from_rgb(0xf1, 0xe7, 0xd2),
        selection: Color32::from_rgb(0xe8, 0xd3, 0xa8),
        highlight: Color32::from_rgb(0xff, 0xe6, 0x9e),
        dark: false,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
        heading_scale: DEFAULT_HEADING_SCALE,
        h6_muted: false,
        code_comment: LIGHT_CODE[0],
        code_keyword: LIGHT_CODE[1],
        code_string: LIGHT_CODE[2],
        code_number: LIGHT_CODE[3],
        code_function: LIGHT_CODE[4],
        code_builtin: LIGHT_CODE[5],
        code_type: LIGHT_CODE[6],
        code_operator: LIGHT_CODE[7],
        code_variable: LIGHT_CODE[8],
        typo: ThemeTypography::github(),
    }
}

/// Slate: cool blue-grey dark theme (own palette).
pub fn slate_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Slate",
        bg: Color32::from_rgb(0x1e, 0x24, 0x2e),
        panel: Color32::from_rgb(0x17, 0x1c, 0x24),
        panel_alt: Color32::from_rgb(0x26, 0x2e, 0x3a),
        text: Color32::from_rgb(0xd6, 0xde, 0xe8),
        muted: Color32::from_rgb(0x8b, 0x98, 0xa8),
        accent: Color32::from_rgb(0x5e, 0xb8, 0xd6),
        code_bg: Color32::from_rgb(0x16, 0x1b, 0x23),
        code_text: Color32::from_rgb(0xd6, 0xde, 0xe8),
        border: Color32::from_rgb(0x38, 0x43, 0x52),
        heading: Color32::from_rgb(0xec, 0xf2, 0xf8),
        link: Color32::from_rgb(0x5e, 0xb8, 0xd6),
        quote_bar: Color32::from_rgb(0x3d, 0x6b, 0x7d),
        quote_bg: Color32::from_rgb(0x22, 0x2a, 0x36),
        selection: Color32::from_rgb(0x2c, 0x4a, 0x5e),
        highlight: Color32::from_rgb(0x5e, 0x52, 0x14),
        dark: true,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
        heading_scale: DEFAULT_HEADING_SCALE,
        h6_muted: false,
        code_comment: DARK_CODE[0],
        code_keyword: DARK_CODE[1],
        code_string: DARK_CODE[2],
        code_number: DARK_CODE[3],
        code_function: DARK_CODE[4],
        code_builtin: DARK_CODE[5],
        code_type: DARK_CODE[6],
        code_operator: DARK_CODE[7],
        code_variable: DARK_CODE[8],
        typo: ThemeTypography::github(),
    }
}

/// Forest: deep green dark theme (own palette).
pub fn forest_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Forest",
        bg: Color32::from_rgb(0x1c, 0x26, 0x1e),
        panel: Color32::from_rgb(0x15, 0x1e, 0x17),
        panel_alt: Color32::from_rgb(0x24, 0x32, 0x26),
        text: Color32::from_rgb(0xdc, 0xe8, 0xdc),
        muted: Color32::from_rgb(0x94, 0xa8, 0x94),
        accent: Color32::from_rgb(0x7f, 0xc8, 0x7a),
        code_bg: Color32::from_rgb(0x14, 0x1c, 0x15),
        code_text: Color32::from_rgb(0xdc, 0xe8, 0xdc),
        border: Color32::from_rgb(0x36, 0x47, 0x38),
        heading: Color32::from_rgb(0xee, 0xf6, 0xee),
        link: Color32::from_rgb(0x7f, 0xc8, 0x7a),
        quote_bar: Color32::from_rgb(0x4a, 0x7a, 0x4e),
        quote_bg: Color32::from_rgb(0x21, 0x2e, 0x23),
        selection: Color32::from_rgb(0x2e, 0x52, 0x32),
        highlight: Color32::from_rgb(0x5c, 0x54, 0x16),
        dark: true,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
        heading_scale: DEFAULT_HEADING_SCALE,
        h6_muted: false,
        code_comment: DARK_CODE[0],
        code_keyword: DARK_CODE[1],
        code_string: DARK_CODE[2],
        code_number: DARK_CODE[3],
        code_function: DARK_CODE[4],
        code_builtin: DARK_CODE[5],
        code_type: DARK_CODE[6],
        code_operator: DARK_CODE[7],
        code_variable: DARK_CODE[8],
        typo: ThemeTypography::github(),
    }
}

/// Newsprint: warm paper serif theme (own palette, sampled
/// against Typora's Newsprint: #f3f2ee paper, near-black warm
/// text, grey code/table fills, deep blue links).
pub fn newsprint_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Newsprint",
        bg: Color32::from_rgb(0xf3, 0xf2, 0xee),
        panel: Color32::from_rgb(0xf3, 0xf2, 0xee),
        panel_alt: Color32::from_rgb(0xe8, 0xe7, 0xe7),
        text: Color32::from_rgb(0x1f, 0x09, 0x09),
        muted: Color32::from_rgb(0x6e, 0x67, 0x5f),
        accent: Color32::from_rgb(0x06, 0x55, 0x88),
        code_bg: Color32::from_rgb(0xda, 0xda, 0xda),
        code_text: Color32::from_rgb(0x1f, 0x09, 0x09),
        border: Color32::from_rgb(0xcd, 0xcd, 0xca),
        heading: Color32::from_rgb(0x1f, 0x09, 0x09),
        link: Color32::from_rgb(0x06, 0x55, 0x88),
        quote_bar: Color32::from_rgb(0xba, 0xba, 0xba),
        quote_bg: Color32::from_rgb(0xf3, 0xf2, 0xee),
        selection: Color32::from_rgb(0xe3, 0xd5, 0xb8),
        highlight: Color32::from_rgb(0xff, 0xff, 0x00),
        dark: false,
        content_width: Some(860.0),
        font_size: None,
        line_height: None,
        font_family: Some("serif"),
        code_theme: None,
        heading_scale: [1.9375, 1.375, 1.375, 1.25, 1.0625, 1.0625],
        h6_muted: false,
        code_comment: LIGHT_CODE[0],
        code_keyword: LIGHT_CODE[1],
        code_string: LIGHT_CODE[2],
        code_number: LIGHT_CODE[3],
        code_function: LIGHT_CODE[4],
        code_builtin: LIGHT_CODE[5],
        code_type: LIGHT_CODE[6],
        code_operator: LIGHT_CODE[7],
        code_variable: LIGHT_CODE[8],
        typo: ThemeTypography {
            // Serif headings, H1/H3 regular weight, only H1
            // ruled; italic muted quotes; underlined links;
            // YAML plain on the paper; uppercase table headers;
            // generous heading margins (newspaper rhythm).
            heading_bold: [false, true, false, true, true, true],
            heading_rule: [
                HeadingRule::Full,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
            ],
            heading_margins: [
                // R3: H2 sits 9px lower than the old rhythm
                // (296 vs 287) — H1 bottom carries it; H1 top
                // gives back the taller YAML block below.
                // R4: tops retuned (H2-H6 were +1..+3 low).
                (47.0, 41.0),
                (22.0, 18.0),
                (25.0, 20.0),
                (21.0, 13.0),
                (11.0, 12.0),
                (12.0, 30.0),
            ],
            quote_italic: true,
            link_underline: true,
            yaml_fill: false,
            table_header_uppercase: true,
            // YAML text y83/105 (pitch 22) vs Github 79/99.
            yaml_geom: (16.0, 21.0, 6.0, 22.0),
            // Header #DADADA over #E8E7E7 zebra (R3).
            table_header_bg: Some(Color32::from_rgb(0xda, 0xda, 0xda)),
            quote_geom: (55, 32.0, 5.0),
            // R4 D-110: first-block H1 ink 79 -> 133.
            first_heading_top: 68.0,
            // R4 D-111: colour bands, no vertical rules;
            // 32px rows, table inset 3px a side.
            table_style: TableStyle::Banded,
            table_row_pad_y: 2,
            table_inset: (3.0, 3.0),
            heading_table_collapse: 16.0,
            // R4 D-73: code frame inset 34px left, borderless,
            // text 13px inside, ~24.5px pitch.
            code_geom: (34.0, 3.0, 11, 2, 4, 24.5, None, 0.0),
            code_gap_after: 30.0,
            // R5 D-115: TOC rows 226/247/271 vs 215/238/263,
            // Alpha 364 vs 333, image 409 vs 370.
            toc_geom: (-3.0, 22.0, 26.5),
            first_paragraph_top: 26.0,
            heading_image_gap: -8.0,
            // R7 D-115 image 860 vs 848; D-116附注二段 -7.
            image_width_inset: 12.0,
            paragraph_gap_after: 19.0,
            paragraph_list_gap_after: 15.0,
            list_list_gap_after: 12.0,
            ..ThemeTypography::github()
        },
    }
}

/// Pixyll: minimal serif theme (own palette, sampled against
/// Typora's Pixyll: white, #333 text, #7a7a7a muted/quote bar,
/// display-size headings, unfilled bordered code blocks).
pub fn pixyll_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Pixyll",
        bg: Color32::from_rgb(0xff, 0xff, 0xff),
        panel: Color32::from_rgb(0xfa, 0xfa, 0xfa),
        panel_alt: Color32::from_rgb(0xf8, 0xf8, 0xf8),
        text: Color32::from_rgb(0x33, 0x33, 0x33),
        muted: Color32::from_rgb(0x7a, 0x7a, 0x7a),
        accent: Color32::from_rgb(0x33, 0x33, 0x33),
        code_bg: Color32::from_rgb(0xff, 0xff, 0xff),
        code_text: Color32::from_rgb(0x33, 0x33, 0x33),
        border: Color32::from_rgb(0xcc, 0xcc, 0xcc),
        heading: Color32::from_rgb(0x33, 0x33, 0x33),
        link: Color32::from_rgb(0x7a, 0x7a, 0x7a),
        quote_bar: Color32::from_rgb(0x7a, 0x7a, 0x7a),
        quote_bg: Color32::from_rgb(0xff, 0xff, 0xff),
        selection: Color32::from_rgb(0xb6, 0xd7, 0xff),
        highlight: Color32::from_rgb(0xff, 0xff, 0x00),
        dark: false,
        content_width: Some(1100.0),
        font_size: None,
        line_height: Some(1.75),
        font_family: Some("serif"),
        code_theme: None,
        heading_scale: [3.75, 1.9, 1.55, 1.4, 1.0, 1.0],
        h6_muted: false,
        code_comment: LIGHT_CODE[0],
        code_keyword: LIGHT_CODE[1],
        code_string: LIGHT_CODE[2],
        code_number: LIGHT_CODE[3],
        code_function: LIGHT_CODE[4],
        code_builtin: LIGHT_CODE[5],
        code_type: LIGHT_CODE[6],
        code_operator: LIGHT_CODE[7],
        code_variable: LIGHT_CODE[8],
        typo: ThemeTypography {
            // Sans display headings over a serif body, no
            // heading rules, italic muted quotes, grey
            // underlined links.
            heading_serif: Some(false),
            heading_rule: [HeadingRule::None; 6],
            // R3 ink tops 175/278/342/395/438/472, body 510.
            // R4: H1 top +4 compensates the YAML shift below;
            // H5/H6 tops trimmed (were +1/+3 low).
            heading_margins: [
                (47.0, 21.0),
                (12.0, 9.0),
                (10.0, 9.0),
                (8.0, 4.0),
                (7.0, 2.0),
                (6.0, 18.0),
            ],
            quote_italic: true,
            link_underline: true,
            // Body inset 30px in the 1100 column; YAML spans
            // the full column, hugging the menu bar, #FAFAFA
            // inside a #F8F8F8 frame (text y54/78, pitch 24).
            // R4 D-72: frame top was y37 vs Typora y29, so the
            // column starts 8px higher (negative top padding)
            // and the YAML block is 75px tall (pad_bottom 5).
            content_inset: 24.0,
            top_padding: -8.0,
            yaml_geom: (30.0, 22.0, 5.0, 24.0),
            yaml_bg: Some(Color32::from_rgb(0xfa, 0xfa, 0xfa)),
            quote_geom: (32, 0.0, 5.0),
            // R4 D-110: first-block H1 ink 70 -> 135 (the -8
            // top padding above is folded into this value).
            first_heading_top: 84.0,
            // R4 D-111: horizontal rules only (#333, header
            // rule double-weight in Typora), no fill; 47px
            // rows, table inset 6px a side.
            table_style: TableStyle::Horizontal,
            table_row_pad_y: 10,
            table_inset: (6.0, 6.0),
            heading_table_collapse: 11.0,
            // Code frame x180-1219, #7A7A7A border, text 24px
            // inside, 21px pitch (R4).
            code_geom: (
                8.0,
                4.0,
                22,
                7,
                4,
                21.0,
                Some(Color32::from_rgb(0x7a, 0x7a, 0x7a)),
                0.0,
            ),
            // R5 D-115: TOC rows 226/247/271 vs 235/266/298,
            // Alpha 363 vs 361 (gap gives the row shift back).
            toc_geom: (17.0, 29.5, 15.5),
            first_paragraph_top: 46.0,
            code_gap_after: 12.0,
            heading_image_gap: 4.0,
            // R7 D-115 image 1052 vs 1034; paragraph pitch
            // already equal, so the old uniform 12 stays.
            image_width_inset: 18.0,
            paragraph_gap_after: 12.0,
            paragraph_list_gap_after: 9.0,
            list_list_gap_after: 12.0,
            ..ThemeTypography::github()
        },
    }
}

/// Whitey: classical serif theme (own palette, sampled against
/// Typora's Whitey: #fefefe, #333 text, bright blue links,
/// centred display headings, hairline rules).
pub fn whitey_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Whitey",
        bg: Color32::from_rgb(0xfe, 0xfe, 0xfe),
        panel: Color32::from_rgb(0xfa, 0xfa, 0xfa),
        panel_alt: Color32::from_rgb(0xf7, 0xf7, 0xf7),
        text: Color32::from_rgb(0x33, 0x33, 0x33),
        muted: Color32::from_rgb(0x77, 0x77, 0x77),
        accent: Color32::from_rgb(0x24, 0x84, 0xc1),
        code_bg: Color32::from_rgb(0xfe, 0xfe, 0xfe),
        code_text: Color32::from_rgb(0x33, 0x33, 0x33),
        border: Color32::from_rgb(0xdd, 0xdd, 0xdd),
        heading: Color32::from_rgb(0x33, 0x33, 0x33),
        link: Color32::from_rgb(0x24, 0x84, 0xc1),
        quote_bar: Color32::from_rgb(0xdd, 0xdd, 0xdd),
        quote_bg: Color32::from_rgb(0xfe, 0xfe, 0xfe),
        selection: Color32::from_rgb(0xb6, 0xd7, 0xff),
        highlight: Color32::from_rgb(0xff, 0xff, 0x00),
        dark: false,
        content_width: Some(1100.0),
        font_size: None,
        line_height: Some(1.7),
        font_family: Some("serif"),
        code_theme: None,
        heading_scale: [3.8125, 2.25, 2.0, 1.8125, 1.5625, 1.3125],
        h6_muted: false,
        code_comment: LIGHT_CODE[0],
        code_keyword: LIGHT_CODE[1],
        code_string: LIGHT_CODE[2],
        code_number: LIGHT_CODE[3],
        code_function: LIGHT_CODE[4],
        code_builtin: LIGHT_CODE[5],
        code_type: LIGHT_CODE[6],
        code_operator: LIGHT_CODE[7],
        code_variable: LIGHT_CODE[8],
        typo: ThemeTypography {
            // Centred serif display headings: H1/H2 regular,
            // H3 italic, H4-H6 bold left; H2 rule only as wide
            // as its text; quotes in body colour.
            heading_center: [true, true, true, false, false, false],
            heading_italic: [false, false, true, false, false, false],
            heading_bold: [false, false, false, true, true, true],
            heading_rule: [
                HeadingRule::None,
                HeadingRule::Text,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
                HeadingRule::None,
            ],
            // R3 ink tops 238/346/424/488/546/600, body 651.
            // R4 D-71: margins retuned (H2/H6/body were
            // -3/-3/-6 high, H3 +1 low); H1 top -1 compensates
            // the YAML pad_bottom below.
            heading_margins: [
                (91.0, 21.0),
                (9.0, 0.0),
                (13.0, 3.0),
                (14.0, 4.0),
                (12.0, 4.0),
                (14.0, 23.0),
            ],
            quote_muted: false,
            // Body inset 30px in the 1100 column; YAML spans
            // the full column from y44, #F8F8F8, text pitch 27.
            // R4: block 88px tall (y44-131), pad_bottom 5.
            content_inset: 24.0,
            top_padding: 7.0,
            yaml_geom: (30.0, 29.0, 5.0, 27.0),
            yaml_bg: Some(Color32::from_rgb(0xf8, 0xf8, 0xf8)),
            quote_geom: (41, 0.0, 4.0),
            // R4 D-110: first-block H1 ink 74 -> 183.
            first_heading_top: 128.0,
            // R4 D-111: horizontal #DDD rules only, no fill;
            // 43px rows, table right edge 12px inside.
            table_style: TableStyle::Horizontal,
            table_row_pad_y: 8,
            table_inset: (0.0, 12.0),
            table_gap_after: 11.0,
            heading_table_collapse: 24.0,
            // Code frame x191-1213, text 24px inside, 26px
            // pitch (R4).
            code_geom: (
                19.0,
                10.0,
                22,
                9,
                4,
                26.0,
                Some(Color32::from_rgb(0xdd, 0xdd, 0xdd)),
                0.0,
            ),
            // R5 D-115: TOC rows 286/307/331 vs 294/320/347,
            // Alpha 417 vs 467, image 478 vs 527.
            toc_geom: (16.0, 25.0, 81.5),
            first_paragraph_top: 30.0,
            // R6 D-120: Whitey code blocks -10/-19/-28 cumulative.
            code_gap_after: 21.0,
            heading_image_gap: -1.0,
            // R7 D-115 image 1052 vs 1034; D-116附注二段 -3.
            image_width_inset: 18.0,
            paragraph_gap_after: 15.0,
            paragraph_list_gap_after: 10.0,
            list_list_gap_after: 12.0,
            ..ThemeTypography::github()
        },
    }
}

/// Look a theme up by name; user themes (from `themes/` in the platform config directory)
/// win over built-ins; unknown names fall back to Github.
pub fn theme_by_name(name: &str) -> ThemeTokens {
    if let Some(t) = crate::user_themes::load_user_theme(name) {
        return t;
    }
    match name {
        "Newsprint" => newsprint_theme(),
        "Night" => night_theme(),
        "Pixyll" => pixyll_theme(),
        "Whitey" => whitey_theme(),
        // Sepia/Slate/Forest were removed from the built-in list
        // (D-29): an old config naming one falls back to Github
        // instead of resurrecting a theme Typora does not have.
        _ => github_theme(),
    }
}

/// Names of the built-in themes, in menu order: exactly
/// Typora's five (D-29). User themes from the themes folder
/// are appended by `user_themes::all_theme_names`.
pub fn theme_names() -> [&'static str; 5] {
    ["Github", "Newsprint", "Night", "Pixyll", "Whitey"]
}

/// Normalise a configured theme name: a built-in or an
/// installed user theme passes through; anything else (a
/// removed built-in such as Sepia, a typo, a deleted user
/// theme) falls back to Github so menus/settings never show
/// a phantom selection.
pub fn normalize_theme_name(name: &str) -> String {
    if theme_names().contains(&name)
        || crate::user_themes::load_user_theme(name).is_some()
    {
        name.to_string()
    } else {
        "Github".to_string()
    }
}

/// Apply a theme to the egui context (visuals + base text sizes).
pub fn apply_theme(ctx: &Context, tokens: &ThemeTokens, font_size: f32) {
    let mut visuals = if tokens.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.window_fill = tokens.bg;
    visuals.panel_fill = tokens.panel;
    // Scrollbar hover track (D-23): egui paints the track from
    // extreme_bg_color, so it is the faint #F2F2F2 wash (github)
    // rather than the page white; text inputs that must stay
    // white override extreme_bg_color locally (find bar, Quick
    // Open, dialogs, settings).
    visuals.extreme_bg_color = blend(tokens.bg, tokens.text, 0.065);
    visuals.faint_bg_color = tokens.panel_alt;
    visuals.code_bg_color = tokens.code_bg;
    visuals.override_text_color = Some(tokens.text);
    visuals.widgets.noninteractive.bg_fill = tokens.panel;
    visuals.widgets.noninteractive.fg_stroke.color = tokens.text;
    visuals.widgets.inactive.bg_fill = tokens.panel_alt;
    visuals.widgets.inactive.fg_stroke.color = tokens.text;
    visuals.widgets.hovered.bg_fill = blend(tokens.panel_alt, tokens.accent, 0.16);
    visuals.widgets.hovered.weak_bg_fill = blend(tokens.panel, tokens.accent, 0.14);
    visuals.widgets.active.weak_bg_fill = blend(tokens.panel, tokens.accent, 0.22);
    visuals.widgets.active.bg_fill = tokens.panel_alt;
    visuals.selection.bg_fill = tokens.selection;
    // Caret blink (R12 D-173): Typora's exact 500/500 ms.
    // egui's default is already this; pin it so a future
    // default change cannot drift the period.
    visuals.text_cursor.blink = true;
    visuals.text_cursor.on_duration = 0.5;
    visuals.text_cursor.off_duration = 0.5;
    // Wheel distance (R12 D-165): Typora moves 120 px per
    // notch; winit reports a notch as 2 lines on X11, so
    // 60 px/line. (The document surfaces additionally run
    // a fixed ~180 ms tween; see `handle_doc_wheel`.)
    ctx.options_mut(|o| o.input_options.line_scroll_speed = 60.0);
    // Focus border (D-36/D-78): Typora's pale blue #66AFE9 on
    // light themes, not egui's deep-teal default selection
    // stroke (#00537D). Dark themes keep a lightened accent.
    let focus = if tokens.dark {
        blend(tokens.accent, Color32::WHITE, 0.25)
    } else {
        Color32::from_rgb(0x66, 0xaf, 0xe9)
    };
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, focus);
    visuals.hyperlink_color = tokens.link;
    visuals.window_stroke.color = tokens.border;
    visuals.widgets.noninteractive.bg_stroke.color = tokens.border;
    // Text inputs draw their frame from the widget strokes; without
    // these, a white input on a near-white panel is invisible
    // (the settings folder fields).
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, tokens.border);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, tokens.muted);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, focus);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    use egui::{FontFamily, FontId, TextStyle};
    let body = FontId::new(font_size, FontFamily::Proportional);
    style.text_styles.insert(TextStyle::Body, body);
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(font_size, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(font_size + 6.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(font_size, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new((font_size - 2.0).max(9.0), FontFamily::Proportional),
    );
    // Hover/selection transitions (Typora fades chrome states
    // over ~0.15s instead of snapping).
    style.animation_time = 0.15;
    // A press held past egui's 0.8s default stops counting as
    // a click, so buttons silently ignore a slow press-release
    // (R12 D-151/D-155: floating-toolbar and word-count clicks
    // held ~0.5s under load did nothing). Typora's web buttons
    // fire on release however long the press was held.
    ctx.options_mut(|o| o.input_options.max_click_duration = f64::INFINITY);
    // Dialog/popover padding: egui's 8px default reads cramped
    // next to Typora's roomier dialogs.
    style.spacing.window_margin = egui::Margin::same(14);
    // Scroll bars (Typora-like): a constant ~8px mid-grey handle
    // that is always visible and deepens on hover, over a faint
    // track. The handle colour is the text colour at partial
    // opacity, which reads as mid-grey on both light and dark
    // themes. The document surfaces widen the handle to 12px
    // on hover/drag (R12 D-166) by overriding `bar_width`
    // locally in `show_central`; sidebar/settings bars stay
    // at this 8px.
    style.spacing.scroll = scroll_style();
    ctx.set_style(style);
}

/// Scrollbar style shared by the theme and the document
/// surfaces (which zero the handle/track opacity and paint
/// their own Typora-measured handle, R13 D-186, restoring
/// this style for nested scroll areas).
pub fn scroll_style() -> egui::style::ScrollStyle {
    egui::style::ScrollStyle {
        floating: true,
        bar_width: 8.0,
        floating_width: 8.0,
        floating_allocated_width: 8.0,
        handle_min_length: 24.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        foreground_color: true,
        dormant_background_opacity: 0.0,
        // Track wash only while the pointer is on the bar
        // itself (interact): R6 D-23 measured the #F2F2F2
        // track showing whenever the pointer was anywhere
        // over the document, where Typora shows no track
        // until the bar is hovered.
        active_background_opacity: 0.0,
        interact_background_opacity: 1.0,
        // Handle colours (R6 D-23, Typora-measured): at rest
        // #B2B2B2 on the white document / #AEAEAE on the
        // #FAFAFA sidebar+settings ground, deepening to
        // ~#A9A9A9/#A5A5A5 only while the bar itself is
        // hovered. The old 0.30 dormant gave #BEBEBE on the
        // sidebar and the 0.375 active darkened the document
        // handle to #AAAAAA on any document hover.
        dormant_handle_opacity: 0.38,
        active_handle_opacity: 0.38,
        interact_handle_opacity: 0.395,
    }
}

/// Linear blend of two colours (`t` of `b` into `a`).
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

fn hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// Per-level heading declarations for HTML export, from the
/// typography tokens (alignment, weight, italic, rule).
fn heading_css(tokens: &ThemeTokens, level: usize) -> String {
    let t = &tokens.typo;
    let mut out = String::new();
    if t.heading_center[level] {
        out.push_str("text-align: center; ");
    }
    if t.heading_italic[level] {
        out.push_str("font-style: italic; ");
    }
    out.push_str(if t.heading_bold[level] {
        "font-weight: 600; "
    } else {
        "font-weight: 400; "
    });
    match t.heading_rule[level] {
        HeadingRule::Full => {
            out.push_str(&format!(
                "border-bottom: 1px solid {}; padding-bottom: 0.3em; ",
                hex(tokens.border)
            ));
        }
        HeadingRule::Text => {
            out.push_str(&format!(
                "text-decoration: underline; text-decoration-color: {}; text-underline-offset: 0.18em; ",
                hex(tokens.border)
            ));
        }
        HeadingRule::None => {}
    }
    out
}

/// Standalone CSS for HTML export, generated from the same tokens.
/// Written from scratch for OpenMD (not Typora's CSS).
pub fn theme_css(tokens: &ThemeTokens) -> String {
    format!(
        r#"body {{ font-family: {font_family}; background: {bg}; color: {text}; line-height: {line_height}; max-width: {content_width}px; margin: 0 auto; padding: 36px 20px; font-size: {font_size}px; }}
h1, h2, h3, h4, h5, h6 {{ color: {heading}; line-height: 1.25; margin: 1.2em 0 0.6em; font-family: {heading_font_family}; }}
h1 {{ font-size: {h1}em; {h1_style} }}
h2 {{ font-size: {h2}em; {h2_style} }}
h3 {{ font-size: {h3}em; {h3_style} }} h4 {{ font-size: {h4}em; {h4_style} }} h5 {{ font-size: {h5}em; {h5_style} }} h6 {{ font-size: {h6}em; color: {h6_color}; {h6_style} }}
p {{ margin: 0.6em 0; }}
a {{ color: {link}; text-decoration: {link_decoration}; }} a:hover {{ text-decoration: underline; }}
code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; background: {code_bg}; color: {code_text}; padding: 0.2em 0.4em; border-radius: 4px; font-size: 0.9em; }}
pre {{ background: {code_bg}; padding: 16px; border-radius: 6px; overflow-x: auto; }} pre code {{ background: none; padding: 0; }}
blockquote {{ border-left: 4px solid {quote_bar}; background: {quote_bg}; margin: 0.8em 0; padding: 0.2em 1em; color: {quote_color}; {quote_style} }}
table {{ border-collapse: collapse; margin: 0.8em 0; }} th, td {{ {table_cell_border} padding: {table_pad_y}px 13px; }} th {{ {th_bg} {th_style} }}
hr {{ border: none; border-top: 1px solid {border}; margin: 1.5em 0; }}
ul, ol {{ padding-left: 2em; }} li {{ margin: 0.25em 0; }}
img {{ max-width: 100%; }}
mark {{ background: {highlight}; padding: 0.1em 0.2em; border-radius: 3px; }}
.callout {{ background: {panel_alt}; margin: 0.8em 0; padding: 0.4em 1em; border-left: 4px solid {accent}; border-radius: 0 4px 4px 0; }}
.callout .callout-title {{ font-weight: 600; margin-bottom: 0.2em; }}
.diagram {{ background: {panel_alt}; padding: 12px; border-radius: 6px; overflow-x: auto; }}
.diagram svg {{ display: block; margin: 0 auto; }}
.math-display {{ text-align: center; margin: 0.8em 0; }}
.footnotes {{ font-size: 0.9em; color: {muted}; border-top: 1px solid {border}; margin-top: 2em; padding-top: 0.5em; }}
"#,
        bg = hex(tokens.bg),
        text = hex(tokens.text),
        heading = hex(tokens.heading),
        border = hex(tokens.border),
        muted = hex(tokens.muted),
        link = hex(tokens.link),
        code_bg = hex(tokens.code_bg),
        code_text = hex(tokens.code_text),
        panel_alt = hex(tokens.panel_alt),
        quote_bar = hex(tokens.quote_bar),
        quote_bg = hex(tokens.quote_bg),
        highlight = hex(tokens.highlight),
        accent = hex(tokens.accent),
        line_height = tokens.line_height.unwrap_or(1.6),
        content_width = tokens.content_width.unwrap_or(964.0),
        font_size = tokens.font_size.unwrap_or(16.0),
        font_family = match tokens.font_family {
            Some("serif") => "Georgia, 'Times New Roman', 'Noto Serif', serif",
            Some("monospace") => "ui-monospace, Menlo, Consolas, monospace",
            _ => "-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif",
        },
        h1 = tokens.heading_scale[0],
        h2 = tokens.heading_scale[1],
        h3 = tokens.heading_scale[2],
        h4 = tokens.heading_scale[3],
        h5 = tokens.heading_scale[4],
        h6 = tokens.heading_scale[5],
        h6_color = if tokens.h6_muted {
            hex(tokens.muted)
        } else {
            hex(tokens.heading)
        },
        heading_font_family = match tokens.typo.heading_serif {
            Some(true) => "Georgia, 'Times New Roman', 'Noto Serif', serif",
            Some(false) => "-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif",
            None => "inherit",
        },
        h1_style = heading_css(tokens, 0),
        h2_style = heading_css(tokens, 1),
        h3_style = heading_css(tokens, 2),
        h4_style = heading_css(tokens, 3),
        h5_style = heading_css(tokens, 4),
        h6_style = heading_css(tokens, 5),
        link_decoration = if tokens.typo.link_underline {
            "underline"
        } else {
            "none"
        },
        quote_color = if tokens.typo.quote_muted {
            hex(tokens.muted)
        } else {
            hex(tokens.text)
        },
        quote_style = if tokens.typo.quote_italic {
            "font-style: italic;"
        } else {
            ""
        },
        th_style = if tokens.typo.table_header_uppercase {
            "text-transform: uppercase;"
        } else {
            ""
        },
        // Table style follows the preview (R4 D-111).
        table_cell_border = match tokens.typo.table_style {
            TableStyle::Grid => {
                format!("border: 1px solid {};", hex(tokens.border))
            }
            TableStyle::Horizontal => format!(
                "border-bottom: 1px solid {};",
                hex(if tokens.name == "Pixyll" {
                    tokens.text
                } else {
                    tokens.border
                })
            ),
            TableStyle::Banded => String::new(),
        },
        table_pad_y = tokens.typo.table_row_pad_y,
        th_bg = if tokens.typo.table_plain
            || tokens.typo.table_style == TableStyle::Horizontal
        {
            String::new()
        } else {
            format!(
                "background: {};",
                hex(tokens
                    .typo
                    .table_header_bg
                    .unwrap_or(tokens.panel_alt))
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimmed_matches_backdrop_blend() {
        // dyn6 A D-178: black alpha 26 over white bg is
        // 229 grey, with or without the backdrop rect.
        let g = github_theme();
        let d = g.dimmed(1.0 - 26.0 / 255.0);
        assert_eq!(d.bg, Color32::from_rgb(229, 229, 229));
        assert_eq!(d.name, g.name);
        assert_eq!(d.dark, g.dark);
        // Alpha is preserved, rgb scaled.
        let d2 = g.dimmed(0.5);
        assert_eq!(d2.selection.a(), g.selection.a());
    }

    #[test]
    fn themes_differ() {
        let g = github_theme();
        let n = night_theme();
        assert_ne!(g.bg, n.bg);
        assert_ne!(g.text, n.text);
        assert!(!g.dark);
        assert!(n.dark);
    }

    #[test]
    fn toc_and_quote_geometry_follow_theme() {
        // R5 D-115/D-62/D-116 measured geometry tokens.
        assert_eq!(github_theme().typo.toc_geom, (8.0, 23.0, 50.0));
        assert_eq!(night_theme().typo.toc_geom, (19.0, 25.5, 4.0));
        assert_eq!(newsprint_theme().typo.toc_geom, (-3.0, 22.0, 26.5));
        assert_eq!(pixyll_theme().typo.toc_geom, (17.0, 29.5, 15.5));
        assert_eq!(whitey_theme().typo.toc_geom, (16.0, 25.0, 81.5));
        // R6 D-116/D-120/D-115 per-theme geometry.
        assert_eq!(github_theme().typo.first_paragraph_top, 13.0);
        assert_eq!(night_theme().typo.first_paragraph_top, 6.0);
        assert_eq!(newsprint_theme().typo.first_paragraph_top, 26.0);
        assert_eq!(pixyll_theme().typo.first_paragraph_top, 46.0);
        assert_eq!(whitey_theme().typo.first_paragraph_top, 30.0);
        assert_eq!(github_theme().typo.code_gap_after, 13.5);
        assert_eq!(night_theme().typo.code_gap_after, 16.5);
        assert_eq!(newsprint_theme().typo.code_gap_after, 30.0);
        assert_eq!(pixyll_theme().typo.code_gap_after, 12.0);
        assert_eq!(whitey_theme().typo.code_gap_after, 21.0);
        assert_eq!(night_theme().typo.heading_image_gap, 15.0);
        assert_eq!(newsprint_theme().typo.heading_image_gap, -8.0);
        assert_eq!(night_theme().typo.quote_gap_before, 31.0);
        assert_eq!(night_theme().typo.quote_child_gaps, (32.0, 25.0));
        assert_eq!(night_theme().typo.quote_hr_gap, 31.0);
        // R7 D-115 image cap inset / D-116附注 paragraph
        // and list gaps, per theme.
        assert_eq!(github_theme().typo.image_width_inset, 5.0);
        assert_eq!(night_theme().typo.image_width_inset, 5.0);
        assert_eq!(newsprint_theme().typo.image_width_inset, 12.0);
        assert_eq!(pixyll_theme().typo.image_width_inset, 18.0);
        assert_eq!(whitey_theme().typo.image_width_inset, 18.0);
        assert_eq!(github_theme().typo.paragraph_gap_after, 9.0);
        assert_eq!(night_theme().typo.paragraph_gap_after, 21.0);
        assert_eq!(newsprint_theme().typo.paragraph_gap_after, 19.0);
        assert_eq!(pixyll_theme().typo.paragraph_gap_after, 12.0);
        assert_eq!(whitey_theme().typo.paragraph_gap_after, 15.0);
        assert_eq!(github_theme().typo.paragraph_list_gap_after, 6.0);
        assert_eq!(night_theme().typo.paragraph_list_gap_after, 15.0);
        assert_eq!(newsprint_theme().typo.paragraph_list_gap_after, 15.0);
        assert_eq!(pixyll_theme().typo.paragraph_list_gap_after, 9.0);
        assert_eq!(whitey_theme().typo.paragraph_list_gap_after, 10.0);
        assert_eq!(github_theme().typo.list_list_gap_after, 1.0);
        assert_eq!(night_theme().typo.list_list_gap_after, 12.0);
        assert_eq!(newsprint_theme().typo.list_list_gap_after, 12.0);
        assert_eq!(pixyll_theme().typo.list_list_gap_after, 12.0);
        assert_eq!(whitey_theme().typo.list_list_gap_after, 12.0);
        // Night code palette sampled from Typora (D-44).
        let n = night_theme();
        assert_eq!(n.code_comment, Color32::from_rgb(0xa3, 0x81, 0x57));
        assert_eq!(n.code_function, Color32::from_rgb(0x60, 0x93, 0xb8));
        assert_eq!(n.code_type, Color32::from_rgb(0x8d, 0x8d, 0xf0));
    }

    #[test]
    fn theme_lookup_falls_back_to_github() {
        assert_eq!(theme_by_name("Night").name, "Night");
        assert_eq!(theme_by_name("Github").name, "Github");
        assert_eq!(theme_by_name("nope").name, "Github");
        assert_eq!(theme_names().len(), 5);
        for name in theme_names() {
            assert_eq!(theme_by_name(name).name, name);
        }
    }

    #[test]
    fn typora_five_themes_present_with_sampled_palettes() {
        // Menu order matches Typora's Themes menu.
        assert_eq!(
            &theme_names()[..5],
            ["Github", "Newsprint", "Night", "Pixyll", "Whitey"]
        );
        assert_eq!(newsprint_theme().bg, Color32::from_rgb(0xf3, 0xf2, 0xee));
        assert_eq!(newsprint_theme().font_family, Some("serif"));
        assert_eq!(pixyll_theme().muted, Color32::from_rgb(0x7a, 0x7a, 0x7a));
        assert_eq!(whitey_theme().link, Color32::from_rgb(0x24, 0x84, 0xc1));
        assert_eq!(github_theme().text, Color32::from_rgb(0x33, 0x33, 0x33));
        assert_eq!(night_theme().text, Color32::from_rgb(0xb8, 0xbf, 0xc6));
        // Heading sizes at the user-chosen 14pt body.
        assert_eq!(github_theme().heading_size(1, 14.0), 31.5);
        assert_eq!(github_theme().heading_size(6, 14.0), 14.42);
        assert!(pixyll_theme().heading_size(1, 14.0) > 40.0);
        // Display headings at the 16px matching body size
        // (font size; ink height measures ~65px for Pixyll H1).
        assert_eq!(pixyll_theme().heading_size(1, 16.0), 60.0);
        assert_eq!(whitey_theme().heading_size(1, 16.0), 61.0);
        assert_eq!(pixyll_theme().content_width, Some(1100.0));
        assert_eq!(whitey_theme().content_width, Some(1100.0));
        // Light themes share the code-token palette; Night differs.
        assert_eq!(github_theme().code_string, newsprint_theme().code_string);
        assert_ne!(github_theme().code_string, night_theme().code_string);
    }

    #[test]
    fn per_theme_typography_tokens() {
        let w = whitey_theme();
        assert_eq!(w.typo.heading_center, [true, true, true, false, false, false]);
        assert!(w.typo.heading_italic[2]);
        assert_eq!(w.typo.heading_bold, [false, false, false, true, true, true]);
        assert_eq!(w.typo.heading_rule[1], HeadingRule::Text);
        assert!(!w.typo.quote_muted);
        let p = pixyll_theme();
        assert_eq!(p.typo.heading_serif, Some(false));
        assert!(p.typo.quote_italic && p.typo.link_underline);
        assert_eq!(p.link, Color32::from_rgb(0x7a, 0x7a, 0x7a));
        let n = newsprint_theme();
        assert!(n.typo.quote_italic && !n.typo.yaml_fill);
        assert!(n.typo.table_header_uppercase);
        assert!(!n.typo.heading_bold[0] && !n.typo.heading_bold[2]);
        let g = github_theme();
        assert!(!g.typo.link_underline && g.typo.yaml_fill);
        assert_eq!(g.typo.heading_rule[0], HeadingRule::Full);
    }

    #[test]
    fn r4_render_tokens() {
        // D-110 first-block heading tops, D-111 table styles,
        // D-61 Night heading/YAML colours.
        assert_eq!(github_theme().typo.first_heading_top, 11.0);
        assert_eq!(night_theme().typo.first_heading_top, 78.0);
        assert_eq!(newsprint_theme().typo.first_heading_top, 68.0);
        assert_eq!(pixyll_theme().typo.first_heading_top, 84.0);
        assert_eq!(whitey_theme().typo.first_heading_top, 128.0);
        assert_eq!(github_theme().typo.table_style, TableStyle::Grid);
        assert_eq!(night_theme().typo.table_style, TableStyle::Grid);
        assert_eq!(
            newsprint_theme().typo.table_style,
            TableStyle::Banded
        );
        assert_eq!(pixyll_theme().typo.table_style, TableStyle::Horizontal);
        assert_eq!(whitey_theme().typo.table_style, TableStyle::Horizontal);
        let n = night_theme();
        assert_eq!(
            n.typo.heading_color_overrides[3],
            Some(Color32::from_rgb(0xff, 0xff, 0xff))
        );
        assert_eq!(
            n.typo.yaml_text,
            Some(Color32::from_rgb(0xcc, 0xcc, 0xcc))
        );
        assert!(theme_css(&whitey_theme()).contains("border-bottom: 1px solid #dddddd"));
        assert!(!theme_css(&newsprint_theme()).contains("border: 1px solid"));
    }

    #[test]
    fn theme_css_contains_tokens_and_no_typora_markers() {
        let css = theme_css(&github_theme());
        assert!(css.contains("max-width: 964px"));
        assert!(css.contains("#ffffff"));
        assert!(!css.to_lowercase().contains("typora"));
        let dark = theme_css(&night_theme());
        assert!(dark.contains("#363b40"));
        assert_ne!(css, dark);
    }
}
