//! ICU word-break segmentation for double-click word selection,
//! loaded at runtime with dlopen (same pattern as libhunspell in
//! `spell.rs`) — never a link-time dependency.
//!
//! Why: Typora is Chromium, and Chromium's double-click word
//! selection is ICU UAX #29 word breaking with the CJK
//! dictionary: double-clicking 段落 in a Chinese paragraph
//! selects just 段落, `don't` and `3.14` stay whole, and
//! `snake_case` is one word (sampled against Typora 1.14.9
//! under Xvfb, v18-c). No class-run heuristic reproduces the
//! Chinese dictionary segmentation, so when a system ICU is
//! present we ask it; otherwise `docsel::word_range_at` falls
//! back to its script-class runs.
//!
//! Only the whitespace-delimited token around the click is fed
//! to ICU (a word segment never crosses whitespace), capped to
//! a window for giant tokens (base64 blobs), so a double-click
//! in a 5 MB document never scans the document.

use std::ffi::{c_char, c_int, c_void, CString};
use std::ops::Range;
use std::sync::OnceLock;

type UbrkOpen = unsafe extern "C" fn(
    c_int,
    *const c_char,
    *const u16,
    c_int,
    *mut c_int,
) -> *mut c_void;
type UbrkNext = unsafe extern "C" fn(*mut c_void) -> c_int;
type UbrkClose = unsafe extern "C" fn(*mut c_void);
type UbrkSetText =
    unsafe extern "C" fn(*mut c_void, *const u16, c_int, *mut c_int);

struct IcuLib {
    open: UbrkOpen,
    next: UbrkNext,
    close: UbrkClose,
    set_text: UbrkSetText,
}

// SAFETY: the function pointers are plain code addresses from a
// library that is never unloaded; each break iterator created
// through them is used and closed on the calling thread.
unsafe impl Send for IcuLib {}
unsafe impl Sync for IcuLib {}

/// (library name, symbol suffix) candidates. Linux ICU exports
/// version-suffixed symbols (`ubrk_open_74`) and the runtime
/// package ships only `libicui18n.so.NN`; macOS `libicucore`
/// and Windows `icu.dll` export the plain names.
/// `OPENMD_ICU_LIB`, when set, is the only candidate (explicit
/// user/test override, like `OPENMD_HUNSPELL_LIB`).
fn icu_candidates() -> Vec<(String, String)> {
    if let Some(path) = std::env::var_os("OPENMD_ICU_LIB") {
        return vec![(path.to_string_lossy().to_string(), String::new())];
    }
    #[cfg(target_os = "windows")]
    {
        vec![("icu.dll".into(), String::new())]
    }
    #[cfg(target_os = "macos")]
    {
        // libicucore has exported both plain and
        // version-suffixed symbols across macOS releases.
        let mut out = vec![("libicucore.dylib".to_string(), String::new())];
        for v in (55..=80).rev() {
            out.push(("libicucore.dylib".to_string(), format!("_{v}")));
        }
        out
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let mut out = vec![("libicui18n.so".to_string(), String::new())];
        // Newest first; the range covers every ICU a current
        // distro ships (55 = Ubuntu 18.04 … 78+ = 2025+).
        for v in (55..=80).rev() {
            out.push((format!("libicui18n.so.{v}"), format!("_{v}")));
        }
        out
    }
}

fn load_icu() -> Option<IcuLib> {
    for (name, suffix) in icu_candidates() {
        let Some(handle) = crate::spell::dlopen_library(&name) else {
            continue;
        };
        // SAFETY: symbols are the documented ICU C API
        // (ubrk_open/next/close); each is checked non-null
        // before transmuting to the matching function type.
        unsafe {
            let (Some(open), Some(next), Some(close), Some(set_text)) = (
                crate::spell::dlsym_library(handle, &format!("ubrk_open{suffix}")),
                crate::spell::dlsym_library(handle, &format!("ubrk_next{suffix}")),
                crate::spell::dlsym_library(handle, &format!("ubrk_close{suffix}")),
                crate::spell::dlsym_library(handle, &format!("ubrk_setText{suffix}")),
            ) else {
                continue;
            };
            return Some(IcuLib {
                open: std::mem::transmute::<*mut c_void, UbrkOpen>(open),
                next: std::mem::transmute::<*mut c_void, UbrkNext>(next),
                close: std::mem::transmute::<*mut c_void, UbrkClose>(close),
                set_text: std::mem::transmute::<*mut c_void, UbrkSetText>(set_text),
            });
        }
    }
    None
}

fn icu() -> Option<&'static IcuLib> {
    static LIB: OnceLock<Option<IcuLib>> = OnceLock::new();
    LIB.get_or_init(load_icu).as_ref()
}

/// Whether a system ICU was found (tests).
#[cfg(test)]
pub fn icu_available() -> bool {
    icu().is_some()
}

/// The ICU word segment containing byte `offset` in `text`, or
/// `None` when ICU is unavailable or the offset sits on
/// whitespace / outside any segment. Boundary rule matches
/// `docsel::word_range_at`: at a segment boundary the
/// following segment wins, except at the very end of the
/// token where the preceding segment wins.
/// Cap on the token window fed to ICU. The token scan itself is
/// bounded by the same order of magnitude (see
/// [`token_start_bounded`]), so a double-click inside a giant
/// whitespace-free token (a 36 MB base64 blob) is O(window),
/// never O(token).
const MAX_TOKEN: usize = 4096;

pub fn word_segment_at(text: &str, offset: usize) -> Option<Range<usize>> {
    let lib = icu()?;
    let offset = crate::docsel::floor_boundary(text, offset.min(text.len()));
    // Token = maximal non-whitespace run around the offset. If
    // the offset is on whitespace, there is no token here; the
    // caller's fallback decides (preceding/following word).
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    if after.is_none_or(|c| c.is_whitespace()) && before.is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    if after.is_none_or(|c| c.is_whitespace()) && before.is_some_and(|c| !c.is_whitespace()) {
        // Caret just after a word, before whitespace: the
        // preceding segment wins (existing boundary rule).
        // Segment the token ending at `offset` and take its
        // last segment.
        // Bounded scan: only the last MAX_TOKEN bytes of the
        // token are segmented. A segment longer than that is
        // truncated at the window edge (same trade-off as the
        // capped window below); the segment ending at `offset`
        // is otherwise exact.
        let start = token_start_bounded(text, offset, MAX_TOKEN);
        return segment_in_token(lib, &text[start..offset], offset - start, true)
            .map(|r| start + r.start..start + r.end);
    }
    // Bounded scans (MAX_TOKEN each way): a token that fits in
    // MAX_TOKEN is found whole, exactly as before; a longer one
    // is cut off by the scan limit and the window cap below
    // narrows it further around the offset, so the window fed
    // to ICU is identical to the old full-scan result while the
    // scan itself stays O(MAX_TOKEN).
    let start = token_start_bounded(text, offset, MAX_TOKEN);
    let end = token_end_bounded(text, offset, MAX_TOKEN);
    if start >= end {
        return None;
    }
    // Cap giant tokens to a window around the offset so a
    // double-click inside a base64 blob stays O(window). A
    // window edge can only mis-segment near the edge, never
    // at the offset in the middle.
    let (win_start, win_end) = if end - start > MAX_TOKEN {
        let mut s = offset.saturating_sub(MAX_TOKEN / 2).max(start);
        while s > start && !text.is_char_boundary(s) {
            s -= 1;
        }
        let mut e = (offset + MAX_TOKEN / 2).min(end);
        while e < end && !text.is_char_boundary(e) {
            e += 1;
        }
        (s, e)
    } else {
        (start, end)
    };
    segment_in_token(lib, &text[win_start..win_end], offset - win_start, false)
        .map(|r| win_start + r.start..win_start + r.end)
}

/// Ctrl+Shift+Right/Left word motion with ICU segmentation:
/// forward lands on the end of the next word segment (the
/// segment containing `offset` when inside one), backward on
/// the start of the previous word segment. `None` without
/// ICU or when the motion would leave the scanned window
/// (the caller falls back to class runs). Only a bounded
/// window around `offset` is segmented.
pub fn word_motion(text: &str, offset: usize, forward: bool) -> Option<usize> {
    let lib = icu()?;
    let offset = crate::docsel::floor_boundary(text, offset.min(text.len()));
    const WINDOW: usize = 4096;
    let mut win_start = offset.saturating_sub(WINDOW);
    while win_start > 0 && !text.is_char_boundary(win_start) {
        win_start -= 1;
    }
    let mut win_end = (offset + WINDOW).min(text.len());
    while win_end < text.len() && !text.is_char_boundary(win_end) {
        win_end += 1;
    }
    let segments = segments_in(lib, &text[win_start..win_end])?;
    let rel = offset - win_start;
    let word_like = |r: &Range<usize>| {
        text[win_start + r.start..win_start + r.end]
            .chars()
            .any(|c| c.is_alphanumeric())
    };
    if forward {
        for seg in &segments {
            if seg.end > rel && word_like(seg) {
                // Landing on the window edge may be a truncated
                // segment; let the fallback handle it unless
                // the window reaches the document end.
                if win_start + seg.end >= win_end && win_end < text.len() {
                    return None;
                }
                return Some(win_start + seg.end);
            }
        }
        (win_end == text.len()).then_some(text.len())
    } else {
        for seg in segments.iter().rev() {
            if seg.start < rel && word_like(seg) {
                if win_start + seg.start <= win_start && win_start > 0 {
                    return None;
                }
                return Some(win_start + seg.start);
            }
        }
        (win_start == 0).then_some(0)
    }
}

/// A cached break iterator. `ubrk_open` is by far the most
/// expensive part of a segmentation (measured ~86 µs/op
/// open-per-click under load vs sub-µs class runs), so one
/// iterator is kept per thread and re-pointed at each token
/// with `ubrk_setText`. ICU iterators are not thread-safe;
/// thread-local storage keeps that sound.
struct CachedBreaker {
    ptr: *mut c_void,
    close: UbrkClose,
}

impl Drop for CachedBreaker {
    fn drop(&mut self) {
        // SAFETY: ptr came from ubrk_open and is closed once.
        unsafe { (self.close)(self.ptr) };
    }
}

thread_local! {
    static BREAKER: std::cell::RefCell<Option<CachedBreaker>> =
        const { std::cell::RefCell::new(None) };
}

/// All ICU word segments of `token` as byte ranges.
fn segments_in(lib: &IcuLib, token: &str) -> Option<Vec<Range<usize>>> {
    if token.is_empty() {
        return Some(Vec::new());
    }
    let utf16: Vec<u16> = token.encode_utf16().collect();
    let bounds = BREAKER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let locale = CString::new("root").ok()?;
            let mut err: c_int = 0;
            const UBRK_WORD: c_int = 1;
            // SAFETY: null text with length 0 is the documented
            // way to open an iterator before ubrk_setText.
            let ptr = unsafe {
                (lib.open)(UBRK_WORD, locale.as_ptr(), std::ptr::null(), 0, &mut err)
            };
            if ptr.is_null() || err > 0 {
                if !ptr.is_null() {
                    unsafe { (lib.close)(ptr) };
                }
                return None;
            }
            *slot = Some(CachedBreaker {
                ptr,
                close: lib.close,
            });
        }
        let brk = slot.as_ref().unwrap().ptr;
        let mut err: c_int = 0;
        // SAFETY: `utf16` outlives this call; the iterator is
        // only used on this thread and never re-entered.
        unsafe {
            (lib.set_text)(brk, utf16.as_ptr(), utf16.len() as c_int, &mut err);
        }
        if err > 0 {
            return None;
        }
        let mut bounds = vec![0usize];
        loop {
            let next = unsafe { (lib.next)(brk) };
            if next < 0 {
                break;
            }
            bounds.push(next as usize);
        }
        Some(bounds)
    })?;
    // Never trust the FFI boundaries blindly: a non-monotonic,
    // duplicated or out-of-range boundary (broken ICU build,
    // ABI mismatch) would panic indexing `byte_of_unit` below.
    // Reject the whole segmentation instead; the caller falls
    // back to script-class runs.
    if !boundaries_valid(&bounds, utf16.len()) {
        return None;
    }
    // UTF-16 boundary -> byte offset map (boundaries fall on
    // char boundaries for word breaking).
    let mut byte_of_unit = vec![0usize; utf16.len() + 1];
    let mut units = 0usize;
    for (byte, c) in token.char_indices() {
        for k in 0..c.len_utf16() {
            byte_of_unit[units + k] = byte;
        }
        units += c.len_utf16();
    }
    byte_of_unit[utf16.len()] = token.len();
    Some(
        bounds
            .windows(2)
            .map(|w| byte_of_unit[w[0]]..byte_of_unit[w[1]])
            .filter(|r| r.start < r.end)
            .collect(),
    )
}

/// Start of the whitespace-delimited token containing `offset`,
/// scanning back at most `max_back` bytes. When the token extends
/// further, the scan stops at the limit (floored to a char
/// boundary) instead of walking the whole token — the caller
/// only ever segments a capped window around the offset, so the
/// true start of a giant token is never needed.
fn token_start_bounded(text: &str, offset: usize, max_back: usize) -> usize {
    let limit = offset.saturating_sub(max_back);
    let mut start = offset;
    while start > limit {
        let c = text[..start].chars().next_back().unwrap();
        if c.is_whitespace() {
            break;
        }
        start -= c.len_utf8();
    }
    start
}

/// End of the token containing `offset`, scanning forward at
/// most `max_fwd` bytes (see [`token_start_bounded`]).
fn token_end_bounded(text: &str, offset: usize, max_fwd: usize) -> usize {
    let limit = offset.saturating_add(max_fwd).min(text.len());
    let mut end = offset;
    while end < limit {
        let c = text[end..].chars().next().unwrap();
        if c.is_whitespace() {
            break;
        }
        end += c.len_utf8();
    }
    end
}

/// ICU word boundaries must start at 0, strictly increase, stay
/// within the UTF-16 text and end exactly at its length.
/// Anything else means the iterator misbehaved and its output
/// must not be used for indexing.
fn boundaries_valid(bounds: &[usize], utf16_len: usize) -> bool {
    bounds.first() == Some(&0)
        && bounds.last() == Some(&utf16_len)
        && bounds.windows(2).all(|w| w[0] < w[1] && w[1] <= utf16_len)
}

/// Segment `token` (no whitespace) with ICU and return the
/// segment containing byte `offset`. With `last_wins`, an
/// offset at the token end selects the final segment.
fn segment_in_token(
    lib: &IcuLib,
    token: &str,
    offset: usize,
    last_wins: bool,
) -> Option<Range<usize>> {
    let segments = segments_in(lib, token)?;
    if last_wins && offset >= token.len() {
        return segments.last().cloned();
    }
    segments
        .into_iter()
        .find(|r| r.start <= offset && offset < r.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icu_segments_match_typora_sampling() {
        if !icu_available() {
            // No system ICU on this machine: the fallback path
            // is covered by docsel tests; nothing to assert.
            eprintln!("no system ICU, skipping");
            return;
        }
        // Sampled in Typora 1.14.9 (Chromium/ICU): double-click
        // 段落 selects 段落, not the whole sentence.
        let text = "你好世界这是一个中文段落测试文本用于观察双击选词的粒度范围。";
        let at = text.find("段落").unwrap();
        assert_eq!(word_segment_at(text, at + 3), Some(at..at + 6));
        let at = text.find("你好").unwrap();
        assert_eq!(word_segment_at(text, at), Some(at..at + 6));
        // Latin: apostrophe / decimal / underscore stay whole.
        let text = "don't split 3.14 or snake_case_name here";
        let at = text.find("don't").unwrap();
        assert_eq!(word_segment_at(text, at + 2), Some(at..at + 5));
        let at = text.find("3.14").unwrap();
        assert_eq!(word_segment_at(text, at + 1), Some(at..at + 4));
        let at = text.find("snake").unwrap();
        assert_eq!(
            word_segment_at(text, at + 3),
            Some(at..at + "snake_case_name".len())
        );
        // Mixed CJK/Latin token segments by script.
        let text = "Mixed 混合text文本 end";
        let at = text.find("text").unwrap();
        assert_eq!(word_segment_at(text, at + 1), Some(at..at + 4));
        let at = text.find("混合").unwrap();
        assert_eq!(word_segment_at(text, at + 3), Some(at..at + 6));
        // Markdown markers are their own segments.
        let text = "Para **bold words** end";
        let at = text.find("bold").unwrap();
        assert_eq!(word_segment_at(text, at + 2), Some(at..at + 4));
        // Caret after a word, before a space: preceding word.
        let text = "hello world";
        assert_eq!(word_segment_at(text, 5), Some(0..5));
        // Whitespace / empty: no segment.
        assert_eq!(word_segment_at("a  b", 2), None);
        assert_eq!(word_segment_at("", 0), None);
    }

    #[test]
    fn giant_token_scan_is_bounded() {
        // A giant whitespace-free token must not be walked end
        // to end on double-click (v18 review): both scans stop
        // at their byte limit, in the middle and at the token
        // end (the word-tail branch used to segment the whole
        // token with no cap at all).
        let text = "a".repeat(1_000_000);
        let mid = text.len() / 2;
        assert_eq!(token_start_bounded(&text, mid, MAX_TOKEN), mid - MAX_TOKEN);
        assert_eq!(token_end_bounded(&text, mid, MAX_TOKEN), mid + MAX_TOKEN);
        assert_eq!(
            token_start_bounded(&text, text.len(), MAX_TOKEN),
            text.len() - MAX_TOKEN
        );
        // Short tokens are still found whole, and the limit is
        // floored to a char boundary on multi-byte text.
        let text = "ab cdef gh";
        assert_eq!(token_start_bounded(text, 5, MAX_TOKEN), 3);
        assert_eq!(token_end_bounded(text, 5, MAX_TOKEN), 7);
        let text = "é".repeat(10_000);
        let start = token_start_bounded(&text, text.len(), MAX_TOKEN);
        assert!(text.is_char_boundary(start));
        assert!(text.len() - start <= MAX_TOKEN);
        if !icu_available() {
            eprintln!("no system ICU, skipping segment assertions");
            return;
        }
        // Middle of a giant token: a bounded window segment
        // containing the offset, not the whole token.
        let text = "a".repeat(1_000_000);
        let seg = word_segment_at(&text, mid).expect("segment");
        assert!(seg.start <= mid && mid < seg.end, "seg {seg:?}");
        assert!(seg.end - seg.start <= MAX_TOKEN, "seg {seg:?}");
        // Caret at the very end of a giant token (before
        // whitespace): the preceding segment wins, bounded.
        let text = format!("{} next", "a".repeat(1_000_000));
        let at = 1_000_000;
        let seg = word_segment_at(&text, at).expect("segment");
        assert_eq!(seg.end, at);
        assert!(seg.end - seg.start <= MAX_TOKEN, "seg {seg:?}");
    }

    #[test]
    fn icu_boundaries_are_validated() {
        assert!(boundaries_valid(&[0, 3, 5], 5));
        assert!(boundaries_valid(&[0], 0));
        // Out of range / non-monotonic / duplicated / truncated
        // boundaries are rejected instead of panicking on index.
        assert!(!boundaries_valid(&[0, 3, 6], 5));
        assert!(!boundaries_valid(&[0, 4, 3, 5], 5));
        assert!(!boundaries_valid(&[0, 3, 3, 5], 5));
        assert!(!boundaries_valid(&[0, 3], 5));
        assert!(!boundaries_valid(&[1, 5], 5));
        assert!(!boundaries_valid(&[], 0));
    }
}
