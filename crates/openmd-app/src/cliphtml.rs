//! Read the HTML clipboard format — the smart-paste source
//! (Typora §5).
//!
//! Primary path: arboard's `get().html()` (already a dependency),
//! which covers Windows (`CF_HTML` / "HTML Format"), macOS
//! (`NSPasteboard` HTML) and Linux X11 + native Wayland
//! (data-control, via the `wayland-data-control` feature).
//! Fallbacks, in order, for what arboard declines: the direct
//! x11rb `text/html` request (X11, incl. XWayland), `xclip`
//! (large INCR transfers), and `wl-paste --type text/html`
//! (native Wayland when the data-control feature path is
//! unavailable). The X11 path is retained, not replaced.
//!
//! Returns `None` when there is no HTML on the clipboard (plain
//! text only) or on any error — the caller then falls back to the
//! plain-text paste, on every platform.

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Hard cap on clipboard HTML accepted for smart paste. Larger
/// payloads fall back to plain-text paste instead of feeding an
/// unbounded document to the HTML converter on the UI thread.
pub const MAX_CLIPBOARD_HTML_BYTES: usize = 16 * 1024 * 1024;

/// Time budget for one external clipboard helper (`xclip` /
/// `wl-paste`): a wedged selection owner must not hang paste.
#[cfg(target_os = "linux")]
const HELPER_TIMEOUT: Duration = Duration::from_millis(1500);

/// Read HTML from the clipboard. `None` means "no HTML here" — the
/// caller should paste plain text instead.
pub fn get_html_clipboard() -> Option<String> {
    html_from_sources(&[
        &get_html_arboard,
        #[cfg(target_os = "linux")]
        &|| get_html_x11rb(None),
        #[cfg(target_os = "linux")]
        &|| get_html_xclip(None),
        #[cfg(target_os = "linux")]
        &get_html_wl_paste,
    ])
}

/// First source that yields usable HTML wins; every candidate is
/// normalised (CF_HTML header stripped, empties rejected) so a
/// source returning an empty/header-only payload falls through to
/// the next instead of suppressing the fallback. Split out so the
/// fallback order is unit-testable without a clipboard.
fn html_from_sources(sources: &[&dyn Fn() -> Option<String>]) -> Option<String> {
    sources.iter().find_map(|src| normalize_clipboard_html(&src()?))
}

/// Normalise a raw clipboard HTML payload:
/// * Windows `CF_HTML` wraps the document in a header
///   (`Version:…\r\nStartHTML:00000097\r\nEndHTML:…\r\n
///   StartFragment:…`); slice out the `StartHTML..EndHTML` byte
///   range when the offsets are present and sane.
/// * `<!--StartFragment-->`/`<!--EndFragment-->` markers (also
///   present on some macOS/Linux payloads) delimit the fragment.
/// * NUL padding is dropped; empty/whitespace-only → `None`.
pub fn normalize_clipboard_html(raw: &str) -> Option<String> {
    if raw.len() > MAX_CLIPBOARD_HTML_BYTES {
        return None;
    }
    let raw = raw.trim_matches('\0');
    let mut html = raw;
    if let (Some(start), Some(end)) = (cf_html_offset(raw, "StartHTML:"), cf_html_offset(raw, "EndHTML:")) {
        if start < end && end <= raw.len() && raw.is_char_boundary(start) && raw.is_char_boundary(end) {
            html = &raw[start..end];
        }
    }
    if let (Some(start), Some(end)) = (
        html.find("<!--StartFragment-->"),
        html.find("<!--EndFragment-->"),
    ) {
        let inner_start = start + "<!--StartFragment-->".len();
        if inner_start <= end {
            html = &html[inner_start..end];
        }
    }
    // Whitespace and NUL padding in any mix/order at the edges,
    // stray interior NULs dropped too.
    let html = html.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if html.is_empty() {
        None
    } else if html.contains('\0') {
        Some(html.replace('\0', ""))
    } else {
        Some(html.to_string())
    }
}

/// One `Key:00000123` byte offset from a CF_HTML header.
fn cf_html_offset(raw: &str, key: &str) -> Option<usize> {
    let pos = raw.find(key)? + key.len();
    let digits: String = raw[pos..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// arboard path: Windows CF_HTML, macOS pasteboard HTML, Linux
/// X11 / Wayland data-control `text/html`.
fn get_html_arboard() -> Option<String> {
    let mut clip = arboard::Clipboard::new().ok()?;
    clip.get().html().ok()
}

#[cfg(target_os = "linux")]
/// The x11rb path. `display` overrides `$DISPLAY` (tests use a bogus
/// one to prove the no-server case).
fn get_html_x11rb(display: Option<&str>) -> Option<String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::*;
    use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};
    let (conn, screen_num) = x11rb::connect(display).ok()?;
    let screen = &conn.setup().roots[screen_num];
    // A 1x1 override-redirect window: never managed, never visible.
    let window = conn.generate_id().ok()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        screen.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .override_redirect(1u32)
            .event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?;
    conn.map_window(window).ok()?;
    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let target = conn
        .intern_atom(false, b"text/html")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let property = conn
        .intern_atom(false, b"OPENMD_HTML")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let incr = conn
        .intern_atom(false, b"INCR")
        .ok()?
        .reply()
        .ok()?
        .atom;
    conn.convert_selection(window, clipboard, target, property, CURRENT_TIME)
        .ok()?;
    conn.flush().ok()?;
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        match conn.poll_for_event() {
            Ok(Some(Event::SelectionNotify(ev))) => {
                if ev.property == 0 {
                    // Target not offered: plain-text-only clipboard.
                    return None;
                }
                let reply = conn
                    .get_property(
                        false,
                        window,
                        property,
                        AtomEnum::ANY,
                        0,
                        (MAX_CLIPBOARD_HTML_BYTES / 4) as u32,
                    )
                    .ok()?
                    .reply()
                    .ok()?;
                if reply.bytes_after > 0 {
                    // Larger than the cap: leave it to plain paste.
                    let _ = conn.delete_property(window, property);
                    return None;
                }
                let _ = conn.delete_property(window, property);
                if reply.type_ == incr {
                    // Large selection via INCR: leave it to xclip.
                    return None;
                }
                return Some(String::from_utf8_lossy(&reply.value).into_owned());
            }
            Ok(Some(_)) => {}
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
/// Run a clipboard helper with a hard timeout and output cap.
/// The child is killed on timeout/overflow; output beyond
/// `MAX_CLIPBOARD_HTML_BYTES` is rejected, never buffered whole.
fn run_capped(mut cmd: std::process::Command) -> Option<Vec<u8>> {
    use std::io::Read;
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Reader reports through a channel so a grandchild holding
    // the pipe open (e.g. `sh -c 'sleep 10'`) cannot make us
    // join-block past the timeout after the child is killed.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(MAX_CLIPBOARD_HTML_BYTES as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + HELPER_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break None,
        }
    };
    let status = status?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let out = rx.recv_timeout(remaining).ok()?;
    if !status.success() || out.is_empty() || out.len() > MAX_CLIPBOARD_HTML_BYTES {
        return None;
    }
    Some(out)
}

#[cfg(target_os = "linux")]
/// The `xclip` fallback: `xclip -selection clipboard -t text/html -o`.
/// `display` overrides `$DISPLAY` for the child (tests).
fn get_html_xclip(display: Option<&str>) -> Option<String> {
    let mut cmd = std::process::Command::new("xclip");
    cmd.args(["-selection", "clipboard", "-t", "text/html", "-o"]);
    if let Some(d) = display {
        cmd.env("DISPLAY", d);
    }
    let out = run_capped(cmd)?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// The `wl-paste` fallback (native Wayland, no XWayland):
/// `wl-paste --type text/html`. Only attempted in a Wayland
/// session; a missing tool or no HTML target yields `None`.
#[cfg(target_os = "linux")]
fn get_html_wl_paste() -> Option<String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return None;
    }
    let mut cmd = std::process::Command::new("wl-paste");
    cmd.args(["--type", "text/html"]);
    let out = run_capped(cmd)?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_cf_html_header() {
        // Windows CF_HTML: header with byte offsets around the doc.
        let doc = "<html><body><!--StartFragment--><p>hi</p><!--EndFragment--></body></html>";
        let header = format!(
            "Version:0.9\r\nStartHTML:{:08}\r\nEndHTML:{:08}\r\nStartFragment:{:08}\r\nEndFragment:{:08}\r\n",
            0, 0, 0, 0
        );
        let start = header.len();
        let raw = format!(
            "Version:0.9\r\nStartHTML:{:08}\r\nEndHTML:{:08}\r\nStartFragment:{:08}\r\nEndFragment:{:08}\r\n{}",
            start,
            start + doc.len(),
            start,
            start + doc.len(),
            doc
        );
        assert_eq!(normalize_clipboard_html(&raw).as_deref(), Some("<p>hi</p>"));
    }

    #[test]
    fn normalize_plain_and_fragment_only() {
        assert_eq!(
            normalize_clipboard_html("<p>plain</p>").as_deref(),
            Some("<p>plain</p>")
        );
        assert_eq!(
            normalize_clipboard_html("<html><!--StartFragment--><b>x</b><!--EndFragment--></html>")
                .as_deref(),
            Some("<b>x</b>")
        );
        assert_eq!(normalize_clipboard_html(""), None);
        assert_eq!(normalize_clipboard_html("  \0 "), None);
        // Bogus CF_HTML offsets must not panic or slice wrongly.
        assert_eq!(
            normalize_clipboard_html("StartHTML:99999999\r\nEndHTML:1\r\n<p>y</p>")
                .as_deref(),
            Some("StartHTML:99999999\r\nEndHTML:1\r\n<p>y</p>")
        );
    }

    #[test]
    fn fallback_order_skips_empty_sources() {
        // arboard yields nothing usable -> X11/Wayland fallback wins;
        // a header-only payload does not suppress later sources.
        let html = html_from_sources(&[
            &|| None,
            &|| Some("   ".to_string()),
            &|| Some("<p>fallback</p>".to_string()),
            &|| Some("<p>never reached</p>".to_string()),
        ]);
        assert_eq!(html.as_deref(), Some("<p>fallback</p>"));
        assert_eq!(html_from_sources(&[&|| None, &|| None]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_server_returns_none() {
        // A display that does not exist: both paths must fail cleanly.
        assert!(get_html_x11rb(Some(":999")).is_none());
        assert!(get_html_xclip(Some(":999")).is_none());
    }

    #[test]
    fn oversized_html_rejected() {
        let big = format!("<p>{}</p>", "x".repeat(MAX_CLIPBOARD_HTML_BYTES));
        assert_eq!(normalize_clipboard_html(&big), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn helper_timeout_and_cap() {
        // A wedged helper is killed at the timeout, not awaited.
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 10"]);
        let start = std::time::Instant::now();
        assert!(run_capped(cmd).is_none());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "helper not timed out: {:?}",
            start.elapsed()
        );
        // Normal output passes; oversized output is rejected.
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "printf '<p>hi</p>'"]);
        assert_eq!(run_capped(cmd).as_deref(), Some(b"<p>hi</p>".as_slice()));
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "head -c 20000000 /dev/zero"]);
        assert!(run_capped(cmd).is_none());
    }

    #[test]
    fn no_display_env_returns_none() {
        // Without any display server every path fails cleanly.
        // (Run with DISPLAY and WAYLAND_DISPLAY unset.)
        if std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            assert!(get_html_clipboard().is_none());
        }
    }
}
