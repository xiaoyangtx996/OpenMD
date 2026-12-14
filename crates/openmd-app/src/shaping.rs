//! Minimal complex-text shaping for display (Preview spans only;
//! the document source, copy and export keep the logical text).
//!
//! egui/epaint has no bidi or OpenType shaping, and no shaping
//! crate (rustybuzz/harfbuzz) is available in the offline cargo
//! registry, so this module implements the display transform that
//! covers the common cases without a dependency:
//!
//! * Arabic joining: letters are mapped to their presentation
//!   forms (isolated / final / initial / medial) by joining class,
//!   including lam-alef ligatures and tatweel. Diacritics are
//!   transparent to joining.
//! * Bidi visual order (simplified UAX#9): strong RTL runs
//!   (Arabic/Hebrew) are reversed cluster-wise; run order is
//!   reversed when the paragraph base direction is RTL. Digits
//!   keep their LTR order inside an RTL paragraph.
//! * Indic pre-base matras (Devanagari ि, Bengali ি, Tamil
//!   ெ/ே/ை, …) are moved before their consonant cluster
//!   (including virama conjuncts), which is the visible
//!   reordering egui otherwise gets wrong.
//!
//! Residual (needs a real shaper): GSUB conjunct ligatures
//! (virama clusters still show the virama), nested bidi
//! embeddings / bracket mirroring, Thai mark stacking position,
//! and Arabic contextual forms beyond the basic/Persian set.

/// Shape `text` for display. Text with no Arabic/Hebrew/Indic
/// pre-base matra is returned borrowed (fast path, no alloc):
/// this runs per visible span per frame.
pub fn shape_for_display(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(needs_shaping) {
        return std::borrow::Cow::Borrowed(text);
    }
    let indic = reorder_indic(text);
    let joined = arabic_join(&indic);
    std::borrow::Cow::Owned(bidi_visual(&joined))
}

fn needs_shaping(c: char) -> bool {
    matches!(c,
        '\u{0590}'..='\u{05ff}'   // Hebrew
        | '\u{0600}'..='\u{06ff}' // Arabic
        | '\u{0750}'..='\u{077f}'
        | '\u{08a0}'..='\u{08ff}'
        | '\u{fb50}'..='\u{fdff}'
        | '\u{fe70}'..='\u{feff}')
        || is_prebase_matra(c)
}

// ---------------------------------------------------------------------------
// Arabic joining
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Joins on both sides (ب ت س …).
    Dual,
    /// Joins to the previous letter only (ا د ر و …).
    Right,
    /// Never joins (ء).
    Never,
    /// Diacritic: does not break joining.
    Transparent,
}

/// (isolated, final, initial, medial); `'\0'` = form does not exist.
fn arabic_forms(c: char) -> Option<(Join, [char; 4])> {
    use Join::*;
    let (join, forms): (Join, [u32; 4]) = match c {
        '\u{0621}' => (Never, [0xfe80, 0, 0, 0]), // ء
        '\u{0622}' => (Right, [0xfe81, 0xfe82, 0, 0]), // آ
        '\u{0623}' => (Right, [0xfe83, 0xfe84, 0, 0]), // أ
        '\u{0624}' => (Right, [0xfe85, 0xfe86, 0, 0]), // ؤ
        '\u{0625}' => (Right, [0xfe87, 0xfe88, 0, 0]), // إ
        '\u{0626}' => (Dual, [0xfe89, 0xfe8a, 0xfe8b, 0xfe8c]), // ئ
        '\u{0627}' => (Right, [0xfe8d, 0xfe8e, 0, 0]), // ا
        '\u{0628}' => (Dual, [0xfe8f, 0xfe90, 0xfe91, 0xfe92]), // ب
        '\u{0629}' => (Right, [0xfe93, 0xfe94, 0, 0]), // ة
        '\u{062a}' => (Dual, [0xfe95, 0xfe96, 0xfe97, 0xfe98]), // ت
        '\u{062b}' => (Dual, [0xfe99, 0xfe9a, 0xfe9b, 0xfe9c]), // ث
        '\u{062c}' => (Dual, [0xfe9d, 0xfe9e, 0xfe9f, 0xfea0]), // ج
        '\u{062d}' => (Dual, [0xfea1, 0xfea2, 0xfea3, 0xfea4]), // ح
        '\u{062e}' => (Dual, [0xfea5, 0xfea6, 0xfea7, 0xfea8]), // خ
        '\u{062f}' => (Right, [0xfea9, 0xfeaa, 0, 0]), // د
        '\u{0630}' => (Right, [0xfeab, 0xfeac, 0, 0]), // ذ
        '\u{0631}' => (Right, [0xfead, 0xfeae, 0, 0]), // ر
        '\u{0632}' => (Right, [0xfeaf, 0xfeb0, 0, 0]), // ز
        '\u{0633}' => (Dual, [0xfeb1, 0xfeb2, 0xfeb3, 0xfeb4]), // س
        '\u{0634}' => (Dual, [0xfeb5, 0xfeb6, 0xfeb7, 0xfeb8]), // ش
        '\u{0635}' => (Dual, [0xfeb9, 0xfeba, 0xfebb, 0xfebc]), // ص
        '\u{0636}' => (Dual, [0xfebd, 0xfebe, 0xfebf, 0xfec0]), // ض
        '\u{0637}' => (Dual, [0xfec1, 0xfec2, 0xfec3, 0xfec4]), // ط
        '\u{0638}' => (Dual, [0xfec5, 0xfec6, 0xfec7, 0xfec8]), // ظ
        '\u{0639}' => (Dual, [0xfec9, 0xfeca, 0xfecb, 0xfecc]), // ع
        '\u{063a}' => (Dual, [0xfecd, 0xfece, 0xfecf, 0xfed0]), // غ
        '\u{0641}' => (Dual, [0xfed1, 0xfed2, 0xfed3, 0xfed4]), // ف
        '\u{0642}' => (Dual, [0xfed5, 0xfed6, 0xfed7, 0xfed8]), // ق
        '\u{0643}' => (Dual, [0xfed9, 0xfeda, 0xfedb, 0xfedc]), // ك
        '\u{0644}' => (Dual, [0xfedd, 0xfede, 0xfedf, 0xfee0]), // ل
        '\u{0645}' => (Dual, [0xfee1, 0xfee2, 0xfee3, 0xfee4]), // م
        '\u{0646}' => (Dual, [0xfee5, 0xfee6, 0xfee7, 0xfee8]), // ن
        '\u{0647}' => (Dual, [0xfee9, 0xfeea, 0xfeeb, 0xfeec]), // ه
        '\u{0648}' => (Right, [0xfeed, 0xfeee, 0, 0]), // و
        '\u{0649}' => (Right, [0xfeef, 0xfef0, 0, 0]), // ى
        '\u{064a}' => (Dual, [0xfef1, 0xfef2, 0xfef3, 0xfef4]), // ي
        // Persian / Urdu additions.
        '\u{067e}' => (Dual, [0xfb56, 0xfb57, 0xfb58, 0xfb59]), // پ
        '\u{0686}' => (Dual, [0xfb7a, 0xfb7b, 0xfb7c, 0xfb7d]), // چ
        '\u{0698}' => (Right, [0xfb8a, 0xfb8b, 0, 0]), // ژ
        '\u{06a9}' => (Dual, [0xfb8e, 0xfb8f, 0xfb90, 0xfb91]), // ک
        '\u{06af}' => (Dual, [0xfb92, 0xfb93, 0xfb94, 0xfb95]), // گ
        '\u{06cc}' => (Dual, [0xfbfc, 0xfbfd, 0xfbfe, 0xfbff]), // ی
        '\u{0671}' => (Right, [0xfb50, 0xfb51, 0, 0]), // ٱ
        _ => return None,
    };
    Some((
        join,
        forms.map(|u| if u == 0 { '\0' } else { char::from_u32(u).unwrap() }),
    ))
}

fn join_class(c: char) -> Option<Join> {
    if c == '\u{0640}' {
        return Some(Join::Dual); // tatweel joins both sides
    }
    if matches!(c, '\u{064b}'..='\u{065f}' | '\u{0670}' | '\u{06d6}'..='\u{06ed}') {
        return Some(Join::Transparent);
    }
    arabic_forms(c).map(|(j, _)| j)
}

/// Lam-alef ligature (isolated, final) for ل + alef variant.
fn lam_alef(alef: char) -> Option<(char, char)> {
    Some(match alef {
        '\u{0622}' => ('\u{fef5}', '\u{fef6}'),
        '\u{0623}' => ('\u{fef7}', '\u{fef8}'),
        '\u{0625}' => ('\u{fef9}', '\u{fefa}'),
        '\u{0627}' => ('\u{fefb}', '\u{fefc}'),
        _ => return None,
    })
}

fn arabic_join(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let Some((join, forms)) = arabic_forms(c) else {
            out.push(c);
            i += 1;
            continue;
        };
        // Previous/next joining letter, skipping diacritics.
        let prev_join = (0..i).rev().find_map(|k| match join_class(chars[k]) {
            Some(Join::Transparent) => None,
            other => Some(other),
        });
        let next_join = (i + 1..chars.len()).find_map(|k| match join_class(chars[k]) {
            Some(Join::Transparent) => None,
            other => Some(other),
        });
        let joins_prev = join != Join::Never && prev_join.flatten() == Some(Join::Dual);
        // Lam-alef: ل directly followed by an alef variant.
        if c == '\u{0644}' {
            if let Some((iso, fin)) = chars.get(i + 1).and_then(|&a| lam_alef(a)) {
                out.push(if joins_prev { fin } else { iso });
                i += 2;
                continue;
            }
        }
        let joins_next =
            join == Join::Dual && matches!(next_join.flatten(), Some(Join::Dual | Join::Right));
        let form = match (joins_prev, joins_next) {
            (true, true) => forms[3],
            (true, false) => forms[1],
            (false, true) => forms[2],
            (false, false) => forms[0],
        };
        out.push(if form == '\0' { forms[0] } else { form });
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Simplified bidi visual order
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    L,
    R,
    /// Digits: LTR order, weak for run ordering.
    Digit,
    Neutral,
}

fn char_dir(c: char) -> Dir {
    match c {
        '\u{0590}'..='\u{05ff}'
        | '\u{0600}'..='\u{06ff}'
        | '\u{0750}'..='\u{077f}'
        | '\u{08a0}'..='\u{08ff}'
        | '\u{fb1d}'..='\u{fdff}'
        | '\u{fe70}'..='\u{feff}' => {
            if c.is_ascii_digit()
                || ('\u{0660}'..='\u{0669}').contains(&c)
                || ('\u{06f0}'..='\u{06f9}').contains(&c)
            {
                Dir::Digit
            } else {
                Dir::R
            }
        }
        _ if c.is_ascii_digit() => Dir::Digit,
        _ if c.is_alphabetic() => Dir::L,
        _ => Dir::Neutral,
    }
}

fn is_combining(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036f}' | '\u{0591}'..='\u{05bd}' | '\u{05bf}'
        | '\u{05c1}'..='\u{05c2}' | '\u{05c4}'..='\u{05c7}'
        | '\u{064b}'..='\u{065f}' | '\u{0670}' | '\u{06d6}'..='\u{06ed}'
        | '\u{0900}'..='\u{0903}' | '\u{093a}'..='\u{094f}'
        | '\u{0951}'..='\u{0957}' | '\u{0962}'..='\u{0963}'
        | '\u{0e31}' | '\u{0e34}'..='\u{0e3a}' | '\u{0e47}'..='\u{0e4e}')
}

fn bidi_visual(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let dirs: Vec<Dir> = chars.iter().map(|&c| char_dir(c)).collect();
    let Some(base) = dirs.iter().find(|d| matches!(d, Dir::L | Dir::R)).copied() else {
        return text.to_string();
    };
    if !dirs.contains(&Dir::R) {
        return text.to_string();
    }
    // Resolve neutrals/digits to a run direction: between two
    // same-direction strongs take that direction, else base.
    // Digits always form LTR runs.
    let mut run_dir: Vec<Dir> = dirs.clone();
    for i in 0..chars.len() {
        run_dir[i] = match dirs[i] {
            Dir::Digit => Dir::L,
            Dir::Neutral => {
                let prev = (0..i).rev().find_map(|k| match dirs[k] {
                    Dir::L | Dir::R => Some(dirs[k]),
                    _ => None,
                });
                let next = (i + 1..chars.len()).find_map(|k| match dirs[k] {
                    Dir::L | Dir::R => Some(dirs[k]),
                    _ => None,
                });
                match (prev, next) {
                    (Some(p), Some(n)) if p == n => p,
                    _ => base,
                }
            }
            d => d,
        };
    }
    // Split into runs; reverse run order for an RTL paragraph;
    // reverse clusters inside RTL runs.
    let mut runs: Vec<(Dir, Vec<char>)> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        match runs.last_mut() {
            Some((d, v)) if *d == run_dir[i] => v.push(c),
            _ => runs.push((run_dir[i], vec![c])),
        }
    }
    if base == Dir::R {
        runs.reverse();
    }
    let mut out = String::with_capacity(text.len());
    for (d, run) in runs {
        if d == Dir::R {
            // Reverse by cluster (base + combining marks) so
            // diacritics stay on their letter.
            let mut clusters: Vec<Vec<char>> = Vec::new();
            for c in run {
                if is_combining(c) {
                    if let Some(last) = clusters.last_mut() {
                        last.push(c);
                        continue;
                    }
                }
                clusters.push(vec![c]);
            }
            for cluster in clusters.iter().rev() {
                out.extend(cluster);
            }
        } else {
            out.extend(run);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Indic pre-base matra reordering
// ---------------------------------------------------------------------------

fn is_prebase_matra(c: char) -> bool {
    matches!(c,
        '\u{093f}' // Devanagari ि
        | '\u{09bf}' // Bengali ি
        | '\u{0a3f}' // Gurmukhi ਿ
        | '\u{0abf}' // Gujarati િ
        | '\u{0b3f}' // Oriya ି
        | '\u{0bc6}'..='\u{0bc8}' // Tamil ெ ே ை
        | '\u{0d46}'..='\u{0d48}' // Malayalam െ േ ൈ
    )
}

fn is_virama(c: char) -> bool {
    matches!(c,
        '\u{094d}' | '\u{09cd}' | '\u{0a4d}' | '\u{0acd}' | '\u{0b4d}'
        | '\u{0bcd}' | '\u{0c4d}' | '\u{0ccd}' | '\u{0d4d}')
}

fn reorder_indic(text: &str) -> String {
    if !text.chars().any(is_prebase_matra) {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if is_prebase_matra(chars[i]) && i > 0 {
            // Walk back over the consonant cluster:
            // consonant (virama consonant)* — matra goes first.
            let mut start = i - 1;
            while start >= 2 && is_virama(chars[start - 1]) {
                start -= 2;
            }
            // Only reorder when the cluster head is a letter in an
            // Indic block (not e.g. a Latin letter + stray matra).
            if ('\u{0900}'..='\u{0d7f}').contains(&chars[start]) {
                let matra = chars.remove(i);
                chars.insert(start, matra);
            }
        }
        i += 1;
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_letters_join_and_reverse() {
        // سلام = seen-lam-alef-meem. Logical shaping: seen initial,
        // lam-alef final ligature, meem isolated; visual order is
        // the reverse: meem, lam-alef, seen.
        let out = shape_for_display("سلام");
        assert_eq!(out, "\u{fee1}\u{fefc}\u{feb3}", "got {out:?}");
        // مرحبا: meem initial, reh final, hah initial, beh medial,
        // alef final -> visual reverse.
        let out = shape_for_display("مرحبا");
        assert_eq!(
            out,
            "\u{fe8e}\u{fe92}\u{fea3}\u{feae}\u{fee3}",
            "got {out:?}"
        );
        // A lone letter is isolated; right-joining letters break
        // the join after them (دار: dal, alef, reh all isolated/
        // final forms, no initial/medial).
        assert_eq!(shape_for_display("ب"), "\u{fe8f}");
        let out = shape_for_display("دار");
        assert_eq!(out, "\u{fead}\u{fe8d}\u{fea9}", "got {out:?}");
        // Diacritics stay attached and don't break joining:
        // بِسْم (beh kasra seen sukun meem).
        let out = shape_for_display("بِسْم");
        assert!(out.contains('\u{0650}'), "kasra kept: {out:?}");
        assert!(out.contains('\u{fe92}') || out.contains('\u{fe91}'), "beh joined: {out:?}");
    }

    #[test]
    fn bidi_mixed_direction_runs() {
        // Hebrew in an LTR sentence keeps its place, reversed.
        assert_eq!(shape_for_display("say שלום ok"), "say םולש ok");
        // RTL paragraph: digits keep LTR order and move to the
        // visual left of the word they follow logically.
        let out = shape_for_display("عدد 123");
        assert!(out.starts_with("123 "), "digits first visually: {out:?}");
        // Persian/Urdu digits (U+06F0..) also keep LTR order:
        // ۱۲۳ must not display reversed as ۳۲۱.
        let out = shape_for_display("عدد \u{06f1}\u{06f2}\u{06f3}");
        assert!(
            out.starts_with("\u{06f1}\u{06f2}\u{06f3} "),
            "persian digits not reversed: {out:?}"
        );
        // Pure LTR is untouched.
        assert_eq!(shape_for_display("hello world"), "hello world");
        assert_eq!(shape_for_display("中文测试"), "中文测试");
    }

    #[test]
    fn indic_prebase_matra_moves_before_cluster() {
        // कि = ka + i-matra -> display िक.
        assert_eq!(shape_for_display("कि"), "\u{093f}\u{0915}");
        // Conjunct: क्ति = ka virama ta i-matra -> ि क ् त.
        assert_eq!(
            shape_for_display("क्ति"),
            "\u{093f}\u{0915}\u{094d}\u{0924}"
        );
        // Post-base matras stay put (का).
        assert_eq!(shape_for_display("का"), "का");
        // Tamil கெ -> ெக.
        assert_eq!(shape_for_display("கெ"), "\u{0bc6}\u{0b95}");
    }
}
