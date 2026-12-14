//! Single-instance handoff (v18): a newly launched `openmd` process
//! hands the files it was asked to open to the already-running
//! OpenMD and exits, instead of starting a second copy. This is
//! what makes double-clicking a `.md` file in a file manager (or
//! running `openmd notes.md` in a terminal) open a window in the
//! existing process. `--new-instance` / `-n` opts out entirely:
//! the process neither forwards nor receives (same behaviour as
//! the reference editor's flag of the same name).
//!
//! Mechanism (Unix): the running instance holds an advisory file
//! lock (`openmd-app.lock`, one per user) and listens on a Unix
//! socket (`openmd-app.sock`, mode 0600) in a private directory —
//! `$XDG_RUNTIME_DIR` when it is really private (owned by the
//! user, no group/other permission bits), otherwise the config
//! directory. The message is a one-line greeting followed by the
//! absolute paths as NUL-separated fields; an empty path list
//! just asks the running instance to come to the front. The
//! listener answers `ok` once the UI thread has taken the paths,
//! or `busy` when the UI thread does not answer in time (it is
//! exiting, or wedged) — in that case, and whenever the handoff
//! is refused or unreachable past a short claim window, the new
//! process simply opens the files itself. A handoff must never
//! lose a file the user asked to open.
//!
//! Non-Unix (Windows): the same protocol over a loopback TCP
//! connection whose port and a per-run token are published in a
//! file inside the (per-user) config directory; a peer that does
//! not present the token is not answered.
//!
//! This module is behaviour-compatible with, but not derived
//! from, any other editor's implementation: the wire format,
//! file names and code here are OpenMD's own.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

/// First line of a handoff message: protocol name + version.
const HELLO: &str = "openmd-open 1\n";
/// How long the listener waits for the UI thread to accept the
/// paths before answering `busy` (the sender then opens the
/// files itself). Long enough for a normal frame, short enough
/// that double-clicking a file never feels hung.
const ANSWER_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a sender waits for the reply. Longer than
/// `ANSWER_TIMEOUT` so the listener's `busy` wins the race.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest handoff message accepted (paths from a command line
/// cannot legitimately approach this).
const MESSAGE_LIMIT: u64 = 16 << 20;
/// Most paths one handoff may carry. A file-manager multi-open
/// stays far below this; beyond it the message is refused and
/// the sender opens its own window, so no file is lost.
const MAX_PATHS: usize = 4096;
/// Longest single path accepted (bytes). Above every platform's
/// usable path length (Windows extended-length paths cap at
/// 32767 UTF-16 units, up to ~128 KiB as UTF-8); longer fields
/// are refused the same way.
const MAX_PATH_BYTES: usize = 128 * 1024;
/// Most connections handled at once. Each runs on its own
/// thread (a slow client must not block later handoffs), and
/// excess connections are dropped immediately — their senders
/// fall back to opening their own window.
const MAX_CONNECTIONS: usize = 64;
/// Claim retry cadence / budget: several processes launched at
/// once (file manager opening many files) — one wins the lock
/// and becomes the instance, the rest retry the handoff until
/// its listener is up, then give up and open their own window.
const CLAIM_RETRY: Duration = Duration::from_millis(20);
const CLAIM_TIMEOUT: Duration = Duration::from_secs(5);

/// Outcome of trying to hand paths to a running instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handoff {
    /// The running instance took the paths; exit now.
    Accepted,
    /// Something answered but did not take them (busy/exiting,
    /// wrong protocol, wrong token): open them ourselves.
    Refused,
    /// Nobody is listening (yet): claim the instance role.
    Unreachable,
}

/// Encode a handoff message: greeting line, then each path as a
/// NUL-terminated field (raw OS bytes on Unix, UTF-8 elsewhere).
fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = HELLO.as_bytes().to_vec();
    for path in paths {
        out.extend_from_slice(&path_bytes(path));
        out.push(0);
    }
    out
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// Decode a handoff message; `None` on any format error.
fn decode(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let body = bytes.strip_prefix(HELLO.as_bytes())?;
    if body.is_empty() {
        return Some(Vec::new());
    }
    let body = body.strip_suffix(&[0])?;
    // Count and per-path caps on top of the message-size limit:
    // 16 MiB of one-byte fields would otherwise become millions
    // of PathBufs (and windows) from a single connection.
    let mut paths = Vec::new();
    for field in body.split(|&b| b == 0) {
        if field.is_empty() || field.len() > MAX_PATH_BYTES || paths.len() >= MAX_PATHS {
            return None;
        }
        paths.push(path_from_bytes(field)?);
    }
    Some(paths)
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

/// Absolute form of `path` for handoff: the receiving process
/// has a different working directory, so a relative path must be
/// resolved here. Lexical only (symlinks are preserved, matching
/// how the path would have been opened by this process).
pub fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Candidate directories for the lock/socket (or port file),
/// most preferred first. Private to the user; see the module
/// docs. `OPENMD_INSTANCE_DIR` overrides it outright (tests,
/// and running two isolated copies on purpose) — no fallback
/// then, or the isolation would silently break.
fn instance_dirs() -> Vec<PathBuf> {
    // Cached: this used to re-run `create_dir_all` (and the
    // privacy stats) on every handoff/claim/bind call in a
    // launch (v19 review A-2). The environment does not change
    // within a process.
    static DIRS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    DIRS.get_or_init(compute_instance_dirs).clone()
}

fn compute_instance_dirs() -> Vec<PathBuf> {
    if let Some(dir) = std::env::var_os("OPENMD_INSTANCE_DIR") {
        let dir = PathBuf::from(dir);
        // The override names the directory, but the socket/lock
        // inside it still get the privacy treatment: tighten an
        // existing loose directory, and refuse a directory we
        // cannot make private rather than binding in public.
        return if ensure_private_dir(&dir) {
            vec![dir]
        } else {
            Vec::new()
        };
    }
    let mut dirs = Vec::new();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        if private_dir(&dir) {
            dirs.push(dir);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // $TMPDIR is per-user on macOS; still verify privacy.
        let dir = std::env::temp_dir();
        if private_dir(&dir) {
            dirs.push(dir);
        }
    }
    // Config-dir fallback: an existing config directory is
    // commonly 0755, and `create_private_dir` only sets the mode
    // on creation — the socket used to land in a world-traversable
    // directory (any local user could connect and hand us paths,
    // or squat the socket name). Tighten it to 0700 first, and
    // skip the fallback entirely when that is not possible
    // (v19 review A-2).
    let dir = crate::config::config_dir();
    if ensure_private_dir(&dir) && !dirs.contains(&dir) {
        dirs.push(dir);
    }
    dirs
}

/// Create `dir` if needed and make sure only the current user
/// can enter it: tighten an existing directory's permissions to
/// 0700 (Unix). Returns whether the directory is private now.
/// A directory owned by someone else cannot be tightened (the
/// chmod fails) and is reported non-private, so callers do not
/// bind a socket inside it.
fn ensure_private_dir(dir: &Path) -> bool {
    create_private_dir(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        if meta.permissions().mode() & 0o077 != 0 {
            let _ = std::fs::set_permissions(
                dir,
                std::fs::Permissions::from_mode(0o700),
            );
        }
        std::fs::metadata(dir)
            .map(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        dir.is_dir()
    }
}

#[cfg(not(unix))]
fn instance_dir() -> Option<PathBuf> {
    instance_dirs().into_iter().next()
}

/// First candidate whose socket path fits the `sun_path`
/// limit. A deep `$XDG_RUNTIME_DIR` (or config dir) used to
/// disable single-instance entirely — every launch opened its
/// own process — even when the other candidate was short
/// enough (v19-a).
#[cfg(any(unix, test))]
fn pick_socket_path(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| d.join("openmd-app.sock"))
        // sun_path limit: 108 bytes on Linux, 104 on macOS
        // (incl. the terminating NUL).
        .find(|path| path.as_os_str().len() <= 103)
}

/// True when only the current user can enter `dir` (Unix: owned
/// by the same user as $HOME, no group/other bits).
#[cfg(unix)]
fn private_dir(dir: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (Ok(meta), Some(home)) = (std::fs::metadata(dir), std::env::var_os("HOME")) else {
        return false;
    };
    let Ok(home) = std::fs::metadata(home) else {
        return false;
    };
    meta.is_dir() && meta.uid() == home.uid() && meta.permissions().mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> bool {
    dir.is_dir()
}

fn create_private_dir(dir: &Path) {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let _ = builder.create(dir);
}

fn lock_path() -> Option<PathBuf> {
    // Keep the lock beside the socket when one can exist, so
    // the pair always names the same instance.
    let dirs = instance_dirs();
    #[cfg(unix)]
    if let Some(sock) = pick_socket_path(&dirs) {
        return sock.parent().map(|d| d.join("openmd-app.lock"));
    }
    dirs.into_iter().next().map(|d| d.join("openmd-app.lock"))
}

/// The instance-role credential: one process per user holds it
/// (advisory file lock, released by the OS on exit, including
/// crashes — a stale lock file never blocks the next launch).
pub struct AppLock {
    _file: std::fs::File,
}

fn open_lock_file(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()
}

/// Result of claiming the instance role after a handoff found
/// nobody listening.
pub enum Claim {
    /// Another process won and accepted our paths; exit now.
    Forwarded,
    /// We open the files ourselves. `Some(lock)` when we are now
    /// the instance and should listen for later launches.
    Own(Option<AppLock>),
}

/// After an `Unreachable` handoff, race for the instance role:
/// the winner opens its window and starts listening; losers keep
/// retrying the handoff (the winner needs a moment to bind)
/// until accepted, refused, or the claim budget runs out — then
/// they open their own window rather than losing the files.
pub fn claim(handoff: impl Fn() -> Handoff) -> Claim {
    let Some(path) = lock_path() else {
        return Claim::Own(None);
    };
    claim_at(&path, handoff)
}

fn claim_at(lock: &Path, handoff: impl Fn() -> Handoff) -> Claim {
    let Some(file) = open_lock_file(lock) else {
        return Claim::Own(None);
    };
    let deadline = std::time::Instant::now() + CLAIM_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Claim::Own(Some(AppLock { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(_)) => return Claim::Own(None),
        }
        match handoff() {
            Handoff::Accepted => return Claim::Forwarded,
            Handoff::Refused => return Claim::Own(None),
            Handoff::Unreachable if std::time::Instant::now() >= deadline => {
                return Claim::Own(None);
            }
            Handoff::Unreachable => std::thread::sleep(CLAIM_RETRY),
        }
    }
}

/// Hand `paths` (already absolute) to the running instance.
pub fn forward_to_app(paths: &[PathBuf]) -> Handoff {
    #[cfg(unix)]
    {
        match socket_path() {
            Some(path) => forward_to(&path, paths),
            None => Handoff::Refused,
        }
    }
    #[cfg(not(unix))]
    {
        forward_tcp(paths)
    }
}

#[cfg(unix)]
fn socket_path() -> Option<PathBuf> {
    // Too long everywhere means no socket can exist; the
    // caller opens its own window.
    pick_socket_path(&instance_dirs())
}

/// Would this handoff exceed the listener's caps? Checked
/// before connecting so an oversized launch (thousands of
/// files from a file manager) falls back to its own window
/// immediately instead of waiting out the reply timeout
/// against a listener that silently drops it (v19-a).
fn handoff_too_large(paths: &[PathBuf]) -> bool {
    paths.len() > MAX_PATHS
        || paths.iter().any(|p| path_bytes(p).len() > MAX_PATH_BYTES)
        || HELLO.len()
            + paths.iter().map(|p| path_bytes(p).len() + 1).sum::<usize>()
            > MESSAGE_LIMIT as usize
}

/// Hand `paths` to whoever listens on the Unix socket at `path`.
#[cfg(unix)]
pub fn forward_to(path: &Path, paths: &[PathBuf]) -> Handoff {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    if handoff_too_large(paths) {
        return Handoff::Refused;
    }
    let mut stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(_) => return Handoff::Unreachable,
    };
    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REPLY_TIMEOUT));
    if stream.write_all(&encode(paths)).is_err()
        || stream.shutdown(std::net::Shutdown::Write).is_err()
    {
        return Handoff::Refused;
    }
    let mut reply = String::new();
    match BufReader::new(stream).read_line(&mut reply) {
        Ok(_) if reply == "ok\n" => Handoff::Accepted,
        _ => Handoff::Refused,
    }
}

/// The listening side. Dropping it stops accepting and removes
/// the socket / port file. The callback runs on a background
/// thread per connection with the received paths and an answer
/// channel: send `true` once the UI has taken them (the sender
/// then exits), `false` (or drop the channel, or never answer)
/// and the sender opens the files itself.
pub struct Listener {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(not(unix))]
    port_file: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

type OpenCallback = std::sync::Arc<dyn Fn(Vec<PathBuf>, Sender<bool>) + Send + Sync + 'static>;

/// Keep the instance lock only when the listener actually
/// bound. Holding the lock with no listener would make every
/// later launch wait out the claim budget forwarding to nobody
/// before opening its own window; releasing it lets the next
/// launch become the instance instead.
pub fn retain_lock_if_listening(lock: Option<AppLock>, listening: bool) -> Option<AppLock> {
    if listening {
        lock
    } else {
        None
    }
}

/// Serve one connection on its own thread: reading a slow or
/// silent client (up to the read timeout, plus the UI answer
/// wait) must not block the accept loop and every handoff
/// behind it. Concurrency is capped; excess connections and
/// spawn failures drop the stream, and the sender falls back
/// to opening its own window.
fn spawn_connection<S>(
    stream: S,
    token: Option<std::sync::Arc<str>>,
    open: OpenCallback,
    active: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) where
    S: std::io::Read + std::io::Write + Send + 'static,
{
    use std::sync::atomic::Ordering;
    if active.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
        active.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let counter = active.clone();
    let spawned = std::thread::Builder::new()
        .name("openmd-instance-conn".into())
        .spawn(move || {
            handle_connection(stream, token.as_deref(), &open);
            active.fetch_sub(1, Ordering::Relaxed);
        });
    if spawned.is_err() {
        counter.fetch_sub(1, Ordering::Relaxed);
    }
}

fn handle_connection<S: std::io::Read + std::io::Write>(
    mut stream: S,
    token: Option<&str>,
    open: &OpenCallback,
) {
    use std::io::Read;
    let mut bytes = Vec::new();
    let read = (&mut stream).take(MESSAGE_LIMIT + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > MESSAGE_LIMIT {
        return;
    }
    // TCP variant: first line must be the token from the port
    // file (only this user can read it).
    let body: &[u8] = match token {
        Some(token) => match bytes
            .strip_prefix(token.as_bytes())
            .and_then(|r| r.strip_prefix(b"\n"))
        {
            Some(rest) => rest,
            None => return,
        },
        None => &bytes,
    };
    // Not our protocol (or over the path caps): stay silent,
    // the sender falls back to opening its own window.
    let Some(paths) = decode(body) else { return };
    let (answer, answered) = std::sync::mpsc::channel();
    open(paths, answer);
    let accepted = answered.recv_timeout(ANSWER_TIMEOUT) == Ok(true);
    let _ = stream.write_all(if accepted { b"ok\n" } else { b"busy\n" });
}

impl Listener {
    /// Start listening as the instance. The caller must hold the
    /// `AppLock`: only then can a pre-existing socket file be a
    /// leftover from a crashed instance, safe to remove.
    pub fn bind_app(
        open: impl Fn(Vec<PathBuf>, Sender<bool>) + Send + Sync + 'static,
    ) -> Option<Listener> {
        #[cfg(unix)]
        {
            Self::bind_at(socket_path()?, open)
        }
        #[cfg(not(unix))]
        {
            Self::bind_tcp(open)
        }
    }

    #[cfg(unix)]
    fn bind_at(
        path: PathBuf,
        open: impl Fn(Vec<PathBuf>, Sender<bool>) + Send + Sync + 'static,
    ) -> Option<Listener> {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).ok()?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let open: OpenCallback = std::sync::Arc::new(open);
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("openmd-instance".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT));
                    spawn_connection(stream, None, open.clone(), active.clone());
                }
            })
            .ok()?;
        Some(Listener { path, stop })
    }

    #[cfg(not(unix))]
    fn bind_tcp(
        open: impl Fn(Vec<PathBuf>, Sender<bool>) + Send + Sync + 'static,
    ) -> Option<Listener> {
        let dir = instance_dir()?;
        let port_file = dir.join("openmd-app.port");
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        let token = make_token();
        std::fs::write(&port_file, format!("{port}\n{token}\n")).ok()?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let open: OpenCallback = std::sync::Arc::new(open);
        let token: std::sync::Arc<str> = token.into();
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("openmd-instance".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT));
                    spawn_connection(
                        stream,
                        Some(token.clone()),
                        open.clone(),
                        active.clone(),
                    );
                }
            })
            .ok()?;
        Some(Listener { port_file, stop })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        #[cfg(unix)]
        {
            // Wake the accept loop so it can observe `stop`,
            // then remove the socket file.
            let _ = std::os::unix::net::UnixStream::connect(&self.path);
            let _ = std::fs::remove_file(&self.path);
        }
        #[cfg(not(unix))]
        {
            if let Ok(text) = std::fs::read_to_string(&self.port_file) {
                if let Some(port) = text.lines().next().and_then(|l| l.parse::<u16>().ok()) {
                    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
                }
            }
            let _ = std::fs::remove_file(&self.port_file);
        }
    }
}

#[cfg(not(unix))]
fn make_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u32(std::process::id());
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    format!("{:016x}{:016x}", h.finish(), {
        let mut h2 = RandomState::new().build_hasher();
        h2.write_u64(h.finish());
        h2.finish()
    })
}

#[cfg(not(unix))]
fn forward_tcp(paths: &[PathBuf]) -> Handoff {
    use std::io::{BufRead, BufReader, Write};
    if handoff_too_large(paths) {
        return Handoff::Refused;
    }
    let Some(dir) = instance_dir() else {
        return Handoff::Refused;
    };
    let Ok(text) = std::fs::read_to_string(dir.join("openmd-app.port")) else {
        return Handoff::Unreachable;
    };
    let mut lines = text.lines();
    let (Some(port), Some(token)) = (
        lines.next().and_then(|l| l.parse::<u16>().ok()),
        lines.next(),
    ) else {
        return Handoff::Refused;
    };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = match std::net::TcpStream::connect_timeout(&addr, REPLY_TIMEOUT) {
        Ok(s) => s,
        Err(_) => return Handoff::Unreachable,
    };
    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REPLY_TIMEOUT));
    let mut msg = format!("{token}\n").into_bytes();
    msg.extend_from_slice(&encode(paths));
    if stream.write_all(&msg).is_err() || stream.shutdown(std::net::Shutdown::Write).is_err() {
        return Handoff::Refused;
    }
    let mut reply = String::new();
    match BufReader::new(stream).read_line(&mut reply) {
        Ok(_) if reply == "ok\n" => Handoff::Accepted,
        _ => Handoff::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-instance-test-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn encode_decode_round_trip() {
        let paths = vec![
            PathBuf::from("/tmp/a b.md"),
            PathBuf::from("/home/u/文档.md"),
        ];
        assert_eq!(decode(&encode(&paths)), Some(paths));
        assert_eq!(decode(&encode(&[])), Some(Vec::new()));
        assert_eq!(decode(b"hello\n"), None);
        assert_eq!(decode(b"openmd-open 1\n/no-nul"), None);
        assert_eq!(decode(b"openmd-open 1\n\0"), None);
        assert_eq!(decode(b"openmd-open 2\n/a\0"), None);
    }

    #[cfg(unix)]
    #[test]
    fn encode_decode_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe.md"));
        assert_eq!(decode(&encode(&[path.clone()])), Some(vec![path]));
    }

    #[cfg(unix)]
    #[test]
    fn handoff_accepted_busy_and_unreachable() {
        let dir = temp_dir("handoff");
        let sock = dir.join("app.sock");
        // Nobody listening yet.
        assert_eq!(forward_to(&sock, &[PathBuf::from("/x.md")]), Handoff::Unreachable);

        let received: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::default();
        let got = received.clone();
        let listener = Listener::bind_at(sock.clone(), move |paths, answer| {
            got.lock().unwrap().push(paths);
            let _ = answer.send(true);
        })
        .unwrap();
        let paths = vec![PathBuf::from("/tmp/one.md"), PathBuf::from("/tmp/two.md")];
        assert_eq!(forward_to(&sock, &paths), Handoff::Accepted);
        assert_eq!(*received.lock().unwrap(), vec![paths]);
        // Empty launch (bring to front) is accepted too.
        assert_eq!(forward_to(&sock, &[]), Handoff::Accepted);
        drop(listener);
        assert!(!sock.exists(), "socket file removed on drop");

        // A listener whose UI never answers: sender must fall
        // back (Refused), not hang. Shorten via a refusing UI
        // (answer false) to keep the test fast; the timeout
        // path shares the same reply handling.
        let listener = Listener::bind_at(sock.clone(), |_paths, answer| {
            let _ = answer.send(false);
        })
        .unwrap();
        assert_eq!(
            forward_to(&sock, &[PathBuf::from("/x.md")]),
            Handoff::Refused
        );
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_wins_once_then_forwards() {
        let dir = temp_dir("claim");
        let lock = dir.join("app.lock");
        // First claim wins the role without forwarding.
        let first = claim_at(&lock, || panic!("winner must not forward"));
        let Claim::Own(Some(_held)) = first else {
            panic!("first claim should own the lock");
        };
        // While held, a second claim forwards instead.
        let second = claim_at(&lock, || Handoff::Accepted);
        assert!(matches!(second, Claim::Forwarded));
        // Refusal also ends the claim (open our own window).
        let third = claim_at(&lock, || Handoff::Refused);
        assert!(matches!(third, Claim::Own(None)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_caps_path_count_and_length() {
        let at_cap: Vec<PathBuf> = (0..MAX_PATHS)
            .map(|i| PathBuf::from(format!("/tmp/{i}.md")))
            .collect();
        assert_eq!(decode(&encode(&at_cap)).map(|p| p.len()), Some(MAX_PATHS));
        let mut over = at_cap.clone();
        over.push(PathBuf::from("/tmp/one-more.md"));
        assert_eq!(decode(&encode(&over)), None, "path count cap");
        let long_ok = PathBuf::from(format!("/{}", "a".repeat(MAX_PATH_BYTES - 1)));
        assert_eq!(decode(&encode(&[long_ok.clone()])), Some(vec![long_ok]));
        let too_long = PathBuf::from(format!("/{}", "a".repeat(MAX_PATH_BYTES)));
        assert_eq!(decode(&encode(&[too_long])), None, "path length cap");
    }

    #[cfg(unix)]
    #[test]
    fn slow_client_does_not_block_later_handoff() {
        use std::io::Write;
        let dir = temp_dir("slow-client");
        let sock = dir.join("app.sock");
        let listener = Listener::bind_at(sock.clone(), |_paths, answer| {
            let _ = answer.send(true);
        })
        .unwrap();
        // A client that connects and then says nothing (until
        // its read timeout): the next handoff must still be
        // accepted promptly on its own connection thread.
        let mut slow = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        let _ = slow.write_all(b"openmd-open 1\n/partial");
        let started = std::time::Instant::now();
        assert_eq!(
            forward_to(&sock, &[PathBuf::from("/tmp/real.md")]),
            Handoff::Accepted
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "handoff waited on slow client: {:?}",
            started.elapsed()
        );
        drop(slow);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_released_when_listener_failed() {
        let dir = temp_dir("lock-release");
        let lock = dir.join("app.lock");
        let Claim::Own(Some(held)) = claim_at(&lock, || panic!("winner must not forward"))
        else {
            panic!("first claim should own the lock");
        };
        // Bind failed: the lock is dropped, so the next launch
        // can claim the role instead of forwarding to nobody.
        assert!(retain_lock_if_listening(Some(held), false).is_none());
        let Claim::Own(Some(held)) = claim_at(&lock, || panic!("lock was released")) else {
            panic!("claim after release should win");
        };
        // Bind succeeded: the lock stays held.
        let held = retain_lock_if_listening(Some(held), true);
        assert!(held.is_some());
        let second = claim_at(&lock, || Handoff::Accepted);
        assert!(matches!(second, Claim::Forwarded));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_path_falls_back_to_shorter_candidate() {
        let long = PathBuf::from(format!("/{}", "deep/".repeat(30)));
        let short = PathBuf::from("/tmp/openmd-test");
        assert_eq!(
            pick_socket_path(&[long.clone(), short.clone()]),
            Some(short.join("openmd-app.sock"))
        );
        assert_eq!(pick_socket_path(&[long]), None);
        assert_eq!(pick_socket_path(&[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn oversized_handoff_is_refused_without_waiting() {
        let dir = temp_dir("oversized");
        let sock = dir.join("app.sock");
        // Nobody listening: a normal handoff is Unreachable,
        // an oversized one is Refused up front (the listener
        // would drop it silently and the sender would wait
        // out the reply timeout).
        assert_eq!(
            forward_to(&sock, &[PathBuf::from("/x.md")]),
            Handoff::Unreachable
        );
        let many: Vec<PathBuf> = (0..=MAX_PATHS)
            .map(|i| PathBuf::from(format!("/tmp/{i}.md")))
            .collect();
        assert_eq!(forward_to(&sock, &many), Handoff::Refused);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_tightens_loose_directory() {
        // A-2: the config-dir fallback used to bind the socket
        // in an existing 0755 directory. It must be tightened
        // to 0700 (or refused) before use.
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("private");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_dir(&dir));
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "tightened: {mode:o}");
        // Already private: unchanged, still accepted.
        assert!(ensure_private_dir(&dir));
        // A plain file is not a usable directory.
        let file = dir.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(!ensure_private_dir(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absolute_resolves_relative_paths() {
        let abs = absolute(Path::new("notes.md"));
        assert!(abs.is_absolute());
        assert!(abs.ends_with("notes.md"));
        let already = PathBuf::from("/tmp/x.md");
        assert_eq!(absolute(&already), already);
    }
}
