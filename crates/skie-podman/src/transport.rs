//! Byte-stream transport to the Podman API.
//!
//! On macOS and Linux the engine listens on a unix socket and [`Conn`] is simply
//! `std::os::unix::net::UnixStream`. Windows has no unix sockets in `std`, and Podman exposes its
//! machine API as a named pipe (`\\.\pipe\podman-machine-default`), so there [`Conn`] is a small
//! overlapped-I/O wrapper around the pipe handle that offers the same surface the HTTP code
//! uses: `Read`/`Write`, `set_read_timeout`/`set_write_timeout`, `try_clone` and `shutdown`.
//!
//! Everything above this module is transport-agnostic and just calls [`connect`]. The [`Listener`]
//! type is the matching server side, for SSH engines ([`crate::Tunnel`]) and for fake engines in tests.

use std::io;
#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Conn};
use std::path::{Path, PathBuf};

/// Opens a connection to the engine endpoint (a socket path, or a `\\.\pipe\...` name on Windows).
///
/// # Errors
///
/// Returns an error if nothing listens at `path` or the connection is refused.
#[cfg(unix)]
pub fn connect(path: &Path) -> io::Result<Conn> {
    Conn::connect(path)
}

#[cfg(windows)]
pub use win::{Conn, Listener, PipeAddr, connect};

/// An address only this user can reach: a socket in `dir`, which must be private, or on Windows a
/// pipe with a name nobody can guess.
pub(crate) fn private_endpoint(dir: &Path, name: &str) -> io::Result<PathBuf> {
    if cfg!(windows) {
        let token = crate::askpass::random_token()?;
        Ok(PathBuf::from(format!(r"\\.\pipe\skie-{name}-{token}")))
    } else {
        Ok(dir.join(name))
    }
}

/// A fresh endpoint for a fake engine in tests. Unix socket paths are limited to ~104 bytes on
/// macOS, so the unix form stays short; on Windows it is a unique pipe name.
#[doc(hidden)]
pub fn test_endpoint(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    #[cfg(unix)]
    {
        let path = std::env::temp_dir().join(format!("skie-t-{name}-{pid}-{n}.sock"));
        let _ = std::fs::remove_file(&path);
        path
    }
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"\\.\pipe\skie-t-{name}-{pid}-{n}"))
    }
}

/// Removes a test endpoint created by [`test_endpoint`]. A no-op for pipes, which vanish with
/// their last handle.
#[doc(hidden)]
#[cfg_attr(
    windows,
    expect(
        clippy::missing_const_for_fn,
        reason = "const only on Windows; the unix body calls std::fs::remove_file"
    )
)]
pub fn remove_test_endpoint(path: &Path) {
    #[cfg(unix)]
    let _ = std::fs::remove_file(path);
    #[cfg(windows)]
    let _ = path;
}

/// Turns a `CONTAINER_HOST` / `DOCKER_HOST` style endpoint into a path the transport can open.
///
/// Accepts `unix:///run/podman/podman.sock`, `npipe:////./pipe/podman-machine-default` (which
/// becomes `\\.\pipe\podman-machine-default`) or a bare path.
#[must_use]
pub fn parse_endpoint(endpoint: &str) -> Option<PathBuf> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return None;
    }
    if let Some(rest) = endpoint.strip_prefix("npipe:") {
        let name = rest.trim_start_matches(['/', '\\']);
        let name = name
            .strip_prefix("./")
            .or_else(|| name.strip_prefix(".\\"))?;
        return Some(PathBuf::from(format!(r"\\.\{}", name.replace('/', "\\"))));
    }
    if let Some(rest) = endpoint.strip_prefix("unix://") {
        return Some(PathBuf::from(rest));
    }
    if endpoint.contains("://") {
        return None;
    }
    Some(PathBuf::from(endpoint))
}

/// Whether something exists at the endpoint, without opening a connection (a connection would
/// occupy a server instance). A named pipe is not visible to `fs::metadata`, so ask the pipe API.
#[must_use]
pub fn endpoint_exists(path: &Path) -> bool {
    #[cfg(windows)]
    if is_pipe_path(path) {
        return win::pipe_exists(path);
    }
    std::fs::metadata(path).is_ok()
}

/// The `DOCKER_HOST` / `CONTAINER_HOST` value that points a client at `path`: `unix://...` for a
/// socket, `npipe:////./pipe/...` for a Windows named pipe.
#[must_use]
pub fn host_url(path: &Path) -> String {
    if is_pipe_path(path) {
        let forward = path.to_string_lossy().replace('\\', "/");
        format!("npipe://{forward}")
    } else {
        format!("unix://{}", path.display())
    }
}

/// True if `path` names a Windows named pipe (`\\.\pipe\...`).
#[must_use]
pub fn is_pipe_path(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('/', "\\");
    s.to_ascii_lowercase().starts_with(r"\\.\pipe\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoints() {
        assert_eq!(
            parse_endpoint("unix:///run/podman/podman.sock"),
            Some(PathBuf::from("/run/podman/podman.sock"))
        );
        assert_eq!(
            parse_endpoint("npipe:////./pipe/podman-machine-default"),
            Some(PathBuf::from(r"\\.\pipe\podman-machine-default"))
        );
        assert_eq!(
            parse_endpoint(r"npipe://\\.\pipe\x"),
            Some(PathBuf::from(r"\\.\pipe\x"))
        );
        assert_eq!(
            parse_endpoint("/tmp/a.sock"),
            Some(PathBuf::from("/tmp/a.sock"))
        );
        assert_eq!(parse_endpoint("tcp://1.2.3.4:5"), None);
        assert_eq!(parse_endpoint(" "), None);
        assert!(is_pipe_path(Path::new(r"\\.\pipe\podman-machine-default")));
        assert!(!is_pipe_path(Path::new("/tmp/a.sock")));
        assert_eq!(host_url(Path::new("/tmp/a.sock")), "unix:///tmp/a.sock");
        assert_eq!(host_url(Path::new(r"\\.\pipe\m")), "npipe:////./pipe/m");
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Win32 named-pipe FFI; every unsafe block carries a SAFETY comment"
)]
mod win {
    use std::{
        io::{self, Read, Write},
        net::Shutdown,
        os::windows::ffi::OsStrExt as _,
        path::Path,
        ptr,
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
            ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
            GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
            PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
            },
            Threading::{CreateEventW, INFINITE, WaitForSingleObject},
        },
    };

    const NO_TIMEOUT: u64 = u64::MAX;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn last_error() -> io::Error {
        // SAFETY: plain thread-local error read, no pointers involved.
        io::Error::from_raw_os_error(unsafe { GetLastError() }.cast_signed())
    }

    /// State shared by every clone of a connection.
    struct Inner {
        handle: HANDLE,
        /// Set by `shutdown`; pending and future reads then report end of stream.
        closed: AtomicBool,
        /// Number of operations in flight, so `shutdown` can wait for them before closing.
        active: Mutex<usize>,
        idle: Condvar,
        handle_closed: AtomicBool,
        read_timeout_ms: AtomicU64,
        write_timeout_ms: AtomicU64,
    }

    // The handle is only used through thread-safe Win32 calls, each with its own OVERLAPPED.
    // SAFETY: the handle is only used through thread-safe Win32 calls, each with its own OVERLAPPED.
    unsafe impl Send for Inner {}
    // SAFETY: the handle is only used through thread-safe Win32 calls, each with its own OVERLAPPED.
    unsafe impl Sync for Inner {}

    impl Inner {
        fn close_handle(&self) {
            if !self.handle_closed.swap(true, Ordering::SeqCst) {
                // SAFETY: the handle is valid and `handle_closed` guarantees it is closed at most once.
                unsafe { CloseHandle(self.handle) };
            }
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            self.close_handle();
        }
    }

    /// Marks an operation as in flight for as long as it lives.
    struct ActiveOp<'a>(&'a Inner);

    impl Drop for ActiveOp<'_> {
        fn drop(&mut self) {
            let mut active = self
                .0
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *active -= 1;
            if *active == 0 {
                self.0.idle.notify_all();
            }
        }
    }

    /// A named-pipe connection. Cloning (`try_clone`) shares the handle, like `dup` on a socket.
    pub struct Conn {
        inner: Arc<Inner>,
    }

    impl std::fmt::Debug for Conn {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Conn(named pipe)")
        }
    }

    fn timeout_ms(t: Option<Duration>) -> io::Result<u64> {
        match t {
            None => Ok(NO_TIMEOUT),
            Some(d) if d.is_zero() => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot set a zero duration timeout",
            )),
            // INFINITE is u32::MAX, so clamp just below it.
            Some(d) => Ok(
                u64::try_from(d.as_millis().clamp(1, u128::from(INFINITE - 1)))
                    .unwrap_or_else(|_| u64::from(INFINITE - 1)),
            ),
        }
    }

    impl Conn {
        fn new(handle: HANDLE) -> Self {
            Self {
                inner: Arc::new(Inner {
                    handle,
                    closed: AtomicBool::new(false),
                    active: Mutex::new(0),
                    idle: Condvar::new(),
                    handle_closed: AtomicBool::new(false),
                    read_timeout_ms: AtomicU64::new(NO_TIMEOUT),
                    write_timeout_ms: AtomicU64::new(NO_TIMEOUT),
                }),
            }
        }

        /// Sets the timeout for reads; `None` waits forever.
        ///
        /// # Errors
        ///
        /// Returns `InvalidInput` for a zero duration, as `UnixStream` does.
        pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
            self.inner
                .read_timeout_ms
                .store(timeout_ms(t)?, Ordering::Relaxed);
            Ok(())
        }

        /// Sets the timeout for writes; `None` waits forever.
        ///
        /// # Errors
        ///
        /// Returns `InvalidInput` for a zero duration, as `UnixStream` does.
        pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
            self.inner
                .write_timeout_ms
                .store(timeout_ms(t)?, Ordering::Relaxed);
            Ok(())
        }

        /// Accepted for parity with `UnixStream`; pipe connections are always blocking here.
        ///
        /// # Errors
        ///
        /// Never fails; the `Result` mirrors `UnixStream::set_nonblocking`.
        #[expect(
            clippy::unnecessary_wraps,
            clippy::unused_self,
            reason = "same signature as the `UnixStream`/`UnixListener` method, so callers stay platform-agnostic"
        )]
        pub const fn set_nonblocking(&self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        /// Another handle to the same connection.
        ///
        /// # Errors
        ///
        /// Never fails; the `Result` mirrors `UnixStream::try_clone`.
        #[expect(
            clippy::unnecessary_wraps,
            reason = "same signature as the `UnixStream`/`UnixListener` method, so callers stay platform-agnostic"
        )]
        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(Self {
                inner: Arc::clone(&self.inner),
            })
        }

        /// Unblocks any thread using this connection (readers see end of stream), then closes the
        /// pipe so the peer sees EOF right away, as `UnixStream::shutdown` does for a socket.
        ///
        /// # Errors
        ///
        /// Never fails; the `Result` mirrors `UnixStream::shutdown`.
        #[expect(
            clippy::unnecessary_wraps,
            reason = "same signature as the `UnixStream`/`UnixListener` method, so callers stay platform-agnostic"
        )]
        pub fn shutdown(&self, _how: Shutdown) -> io::Result<()> {
            let inner = &*self.inner;
            {
                // Under the gate so no new operation can start once `closed` is visible.
                let _gate = inner
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inner.closed.store(true, Ordering::SeqCst);
            }
            let mut active = inner
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while *active > 0 {
                // Cancels every pending operation on the handle, from any thread.
                // SAFETY: the handle is open (operations in flight keep it so); the OVERLAPPED, if any, outlives the call.
                unsafe { CancelIoEx(inner.handle, ptr::null()) };
                active = inner
                    .idle
                    .wait_timeout(active, Duration::from_millis(50))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            drop(active);
            inner.close_handle();
            Ok(())
        }

        /// Runs one overlapped operation to completion, honouring the timeout and `shutdown`.
        fn run(
            &self,
            timeout_ms: u64,
            start: impl FnOnce(*mut OVERLAPPED) -> i32,
        ) -> io::Result<Option<usize>> {
            let inner = &*self.inner;
            {
                let mut active = inner
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if inner.closed.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                *active += 1;
            }
            let _in_flight = ActiveOp(inner);
            // SAFETY: null attributes and name are allowed, no pointers are retained.
            let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if event.is_null() {
                return Err(last_error());
            }
            // SAFETY: plain thread-local error read, no pointers involved.
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = event;
            let outcome = (|| {
                if start(&raw mut ov) == 0 {
                    // SAFETY: plain thread-local error read, no pointers involved.
                    let err = unsafe { GetLastError() };
                    if err != ERROR_IO_PENDING {
                        return Err(io::Error::from_raw_os_error(err.cast_signed()));
                    }
                    // `shutdown` may have run between our check and the call above.
                    if inner.closed.load(Ordering::SeqCst) {
                        // SAFETY: the handle is open (operations in flight keep it so); the OVERLAPPED, if any, outlives the call.
                        unsafe { CancelIoEx(inner.handle, &raw const ov) };
                    }
                    let wait = if timeout_ms == NO_TIMEOUT {
                        INFINITE
                    } else {
                        u32::try_from(timeout_ms).unwrap_or(INFINITE - 1)
                    };
                    let mut timed_out = false;
                    // SAFETY: the handle is open (operations in flight keep it so); the OVERLAPPED, if any, outlives the call.
                    if unsafe { WaitForSingleObject(event, wait) } == WAIT_TIMEOUT {
                        timed_out = true;
                        // SAFETY: plain thread-local error read, no pointers involved.
                        unsafe { CancelIoEx(inner.handle, &raw const ov) };
                    }
                    let mut n = 0_u32;
                    // Always wait for completion: the kernel still references `ov` and the buffer.
                    // SAFETY: plain thread-local error read, no pointers involved.
                    if unsafe { GetOverlappedResult(inner.handle, &raw const ov, &raw mut n, 1) }
                        == 0
                    {
                        // SAFETY: plain thread-local error read, no pointers involved.
                        let err = unsafe { GetLastError() };
                        if err == ERROR_OPERATION_ABORTED {
                            return if inner.closed.load(Ordering::SeqCst) {
                                Ok(None)
                            } else if timed_out {
                                Err(io::ErrorKind::TimedOut.into())
                            } else {
                                Err(io::Error::from_raw_os_error(err.cast_signed()))
                            };
                        }
                        return Err(io::Error::from_raw_os_error(err.cast_signed()));
                    }
                    return Ok(Some(n as usize));
                }
                let mut n = 0_u32;
                // SAFETY: `event` was created above, is valid and closed exactly once.
                if unsafe { GetOverlappedResult(inner.handle, &raw const ov, &raw mut n, 1) } == 0 {
                    return Err(last_error());
                }
                Ok(Some(n as usize))
            })();
            // SAFETY: `event` was created above, is valid and closed exactly once.
            unsafe { CloseHandle(event) };
            outcome
        }
    }

    impl Read for Conn {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&*self).read(buf)
        }
    }

    impl Read for &Conn {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.inner.closed.load(Ordering::SeqCst) {
                return Ok(0);
            }
            let handle = self.inner.handle;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let ptr = buf.as_mut_ptr();
            let timeout = self.inner.read_timeout_ms.load(Ordering::Relaxed);
            // SAFETY: the buffer outlives the call (`run` waits for completion before returning) and `ov` is valid.
            match self.run(timeout, |ov| unsafe {
                ReadFile(handle, ptr.cast(), len, ptr::null_mut(), ov)
            }) {
                Ok(n) => Ok(n.unwrap_or(0)),
                // The peer closing its end is a normal end of stream, as on a socket.
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(c) if c == ERROR_BROKEN_PIPE.cast_signed()
                            || c == ERROR_PIPE_NOT_CONNECTED.cast_signed()
                    ) =>
                {
                    Ok(0)
                }
                Err(e) => Err(e),
            }
        }
    }

    impl Write for Conn {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&*self).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for &Conn {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let handle = self.inner.handle;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let ptr = buf.as_ptr();
            let timeout = self.inner.write_timeout_ms.load(Ordering::Relaxed);
            // SAFETY: the buffer outlives the call (`run` waits for completion before returning) and `ov` is valid.
            match self.run(timeout, |ov| unsafe {
                WriteFile(handle, ptr.cast(), len, ptr::null_mut(), ov)
            }) {
                Ok(Some(n)) => Ok(n),
                Ok(None) => Err(io::ErrorKind::BrokenPipe.into()),
                Err(e) => Err(e),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// True if a pipe with this name exists, whether or not an instance is free right now.
    pub fn pipe_exists(path: &Path) -> bool {
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
        let name = wide(path);
        // SAFETY: plain thread-local error read, no pointers involved.
        if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 {
            return true;
        }
        // SAFETY: plain thread-local error read, no pointers involved.
        let err = unsafe { GetLastError() };
        err != ERROR_FILE_NOT_FOUND && err != ERROR_PATH_NOT_FOUND
    }

    /// Connects to a named pipe such as `\\.\pipe\podman-machine-default`.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the pipe does not exist or cannot be opened, including when every
    /// instance is still busy after about 20 retries.
    pub fn connect(path: &Path) -> io::Result<Conn> {
        let name = wide(path);
        let mut busy_retries = 0;
        loop {
            // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; other arguments are plain values.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(Conn::new(handle));
            }
            // SAFETY: plain thread-local error read, no pointers involved.
            let err = unsafe { GetLastError() };
            // All server instances are busy: wait for one to free up, then try again.
            if err == ERROR_PIPE_BUSY && busy_retries < 20 {
                busy_retries += 1;
                // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call.
                unsafe { WaitNamedPipeW(name.as_ptr(), 500) };
                continue;
            }
            return Err(io::Error::from_raw_os_error(err.cast_signed()));
        }
    }

    /// The peer "address" `Listener::accept` returns: named-pipe clients have none. It stands in
    /// for `UnixListener::accept`'s `SocketAddr` so callers can write `let (conn, _) = ...` on
    /// every platform.
    #[derive(Debug, Clone, Copy)]
    pub struct PipeAddr;

    /// Server side of a named pipe, mirroring `UnixListener`.
    pub struct Listener {
        name: Vec<u16>,
        /// A pipe instance that is already listening, so clients never find the pipe missing.
        next: Mutex<Option<Conn>>,
        nonblocking: AtomicBool,
    }

    fn create_instance(name: &[u16], first: bool) -> io::Result<Conn> {
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; other arguments are plain values.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        Ok(Conn::new(handle))
    }

    impl Listener {
        /// Creates the named pipe `path` and starts listening on it.
        ///
        /// # Errors
        ///
        /// Returns the OS error if the pipe cannot be created, e.g. because another server
        /// already owns that name.
        pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
            let name = wide(path.as_ref());
            let first = create_instance(&name, true)?;
            Ok(Self {
                name,
                next: Mutex::new(Some(first)),
                nonblocking: AtomicBool::new(false),
            })
        }

        /// In non-blocking mode `accept` returns `WouldBlock` instead of waiting for a client.
        ///
        /// # Errors
        ///
        /// Never fails; the `Result` mirrors `UnixListener::set_nonblocking`.
        #[expect(
            clippy::unnecessary_wraps,
            reason = "same signature as the `UnixStream`/`UnixListener` method, so callers stay platform-agnostic"
        )]
        pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
            self.nonblocking.store(nonblocking, Ordering::Relaxed);
            Ok(())
        }

        /// Waits for a client. The second tuple field only mirrors `UnixListener::accept`.
        ///
        /// # Errors
        ///
        /// Returns `WouldBlock` in non-blocking mode when no client is waiting, or the OS error if
        /// connecting the client or creating the next pipe instance fails.
        pub fn accept(&self) -> io::Result<(Conn, PipeAddr)> {
            let nonblocking = self.nonblocking.load(Ordering::Relaxed);
            let conn = {
                let mut next = self
                    .next
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match next.take() {
                    Some(c) => c,
                    None => create_instance(&self.name, false)?,
                }
            };
            let handle = conn.inner.handle;
            let timeout = if nonblocking { 0 } else { NO_TIMEOUT };
            // SAFETY: the handle is a pipe instance created by `create_instance` and `ov` is valid until completion.
            let connected = conn.run(timeout, |ov| unsafe { ConnectNamedPipe(handle, ov) });
            match connected {
                Ok(_) => {}
                // The client got in before we started waiting: that is a success.
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED.cast_signed()) => {}
                Err(e) => {
                    if e.kind() == io::ErrorKind::TimedOut {
                        // Nobody is there yet: keep the still-listening instance for next time.
                        *self
                            .next
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    return Err(e);
                }
            }
            // Keep one instance listening for the next client.
            *self
                .next
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(create_instance(&self.name, false)?);
            Ok((conn, PipeAddr))
        }
    }
}
