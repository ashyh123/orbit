//! The checks around Orbit's agent socket, made by both ends.
//!
//! What keeps other people off the socket is the account: only the person
//! whose Orbit it is may connect. So:
//!
//! - Orbit serves the socket only from a folder that is the person's own and
//!   that nobody else can write to, so no one can put a socket of their own in
//!   its place or move it.
//! - The socket is made readable and writable by its owner only. Connecting
//!   needs write permission, so nobody else can connect.
//! - Orbit asks the kernel who is on the other end of each connection, and
//!   hangs up on anyone who isn't the person. The client asks the same of
//!   Orbit before it sends anything.
//! - One copy of Orbit serves the socket: it holds a lock beside it for as
//!   long as it does, and only the holder removes an old socket.
//!
//! Any program the person runs can connect. That is the point of the switch
//! in Settings, which is on by default and turns the socket off, and of the agent window,
//! which shows whenever an agent is at work.

use std::path::{Path, PathBuf};

/// Who is on the other end of an agent connection, as far as the OS says:
/// for the audit log, not for deciding who may connect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: u32,
    pub pid: Option<u32>,
    pub exe_path: Option<PathBuf>,
}

/// Computes the deterministic Windows Named Pipe name for a socket `path`,
/// scoped by the current Windows user SID when available.
///
/// Format without user scope: `\\.\pipe\sedna-<sanitized_stem>-<path_hash>`.
/// Format with user scope: `\\.\pipe\sedna-<sanitized_stem>-<sid_hash>-<scoped_hash>`.
#[allow(dead_code)]
pub(crate) fn pipe_name_for_path(path: &Path) -> String {
    #[cfg(windows)]
    let scope = imp::current_user_sid_string().ok();
    #[cfg(not(windows))]
    let scope: Option<String> = None;
    pipe_name_for_path_and_scope(path, scope.as_deref())
}

/// Computes the deterministic Windows Named Pipe name for a socket `path` and
/// optional user scope (typically the current user's string SID on Windows).
#[allow(dead_code)]
pub(crate) fn pipe_name_for_path_and_scope(path: &Path, user_scope: Option<&str>) -> String {
    let raw = path.to_string_lossy();
    let file_name = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("pipe");
    let stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty())
        .unwrap_or(file_name);
    let mut sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if sanitized.is_empty() {
        sanitized.push_str("pipe");
    }
    match user_scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(scope) => {
            let scope_hash = crate::protocol::fnv1a64(scope.as_bytes());
            let mut combined = Vec::with_capacity(scope.len() + 1 + raw.len());
            combined.extend_from_slice(scope.as_bytes());
            combined.push(0);
            combined.extend_from_slice(raw.as_bytes());
            let scoped_hash = crate::protocol::fnv1a64(&combined);
            format!(r"\\.\pipe\sedna-{sanitized}-{scope_hash:016x}-{scoped_hash:016x}")
        }
        None => {
            let hash = crate::protocol::fnv1a64(raw.as_bytes());
            format!(r"\\.\pipe\sedna-{sanitized}-{hash:016x}")
        }
    }
}

/// Builds a protected, owner-only SDDL DACL string for a Windows Named Pipe
/// restricted exclusively to `user_sid`.
#[allow(dead_code)]
pub(crate) fn owner_only_pipe_sddl(user_sid: &str) -> std::io::Result<String> {
    let sid = user_sid.trim();
    let rest = sid.strip_prefix("S-1-").ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid Windows user SID: {sid:?}"),
        )
    })?;
    let valid_parts = !rest.is_empty()
        && rest
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    if !valid_parts {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid Windows user SID: {sid:?}"),
        ));
    }
    Ok(format!("D:P(A;;GA;;;{sid})"))
}

#[cfg(unix)]
mod imp {
    use std::{
        fs::{self, File, OpenOptions},
        io::{self, Read, Write},
        net::Shutdown,
        os::{
            fd::AsRawFd,
            unix::{
                fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
                net::{UnixListener, UnixStream},
            },
        },
        path::{Path, PathBuf},
        time::Duration,
    };

    use crate::protocol::{LOCK_SUFFIX, MAX_SOCKET_PATH as MAX_PATH};

    /// A connected stream on the agent socket.
    #[derive(Debug)]
    pub struct Stream(UnixStream);

    impl Stream {
        /// Creates a new independently owned handle to the underlying socket.
        pub fn try_clone(&self) -> io::Result<Self> {
            self.0.try_clone().map(Self)
        }

        /// Shuts down the read, write, or both halves of this connection.
        pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
            self.0.shutdown(how)
        }

        /// Sets the read timeout on the underlying socket.
        pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            self.0.set_read_timeout(dur)
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Read for &Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&self.0).read(buf)
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl Write for &Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&self.0).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            (&self.0).flush()
        }
    }

    /// Orbit's end: the socket while it serves it. Dropping it removes the
    /// socket, if it is still the one this made, and lets go of the lock.
    #[derive(Debug)]
    pub struct Listener {
        listener: UnixListener,
        path: PathBuf,
        /// The file the lock is held on. Closing it releases the lock.
        _lock: File,
        /// The socket file this made, to tell it from one made since.
        made: (u64, u64),
    }

    impl Listener {
        /// Serves a socket at `path`, after the checks in the module docs.
        pub fn bind(path: &Path) -> io::Result<Self> {
            if path.as_os_str().len() > MAX_PATH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "the socket's path is longer than the {MAX_PATH} bytes macOS allows: {}",
                        path.display()
                    ),
                ));
            }
            let folder = path.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "the socket needs a folder")
            })?;
            check_private_folder(folder)?;
            let mut lock_name = path
                .file_name()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "the socket needs a name")
                })?
                .to_os_string();
            lock_name.push(LOCK_SUFFIX);
            let lock = take_lock(&folder.join(lock_name))?;
            remove_old_socket(path)?;
            let listener = UnixListener::bind(path)?;
            // Made with the process's umask, so most likely 0755: nobody else
            // could connect even before this, since connecting needs write
            // permission. Now nobody else can read its name either.
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            let metadata = fs::symlink_metadata(path)?;
            Ok(Self {
                listener,
                path: path.to_path_buf(),
                _lock: lock,
                made: (metadata.dev(), metadata.ino()),
            })
        }

        /// The next connection, from the person themselves. A connection from
        /// anyone else is hung up on and answered with an error of kind
        /// `PermissionDenied`, so the caller can log it and go on accepting.
        pub fn accept(&self) -> io::Result<Stream> {
            let (stream, _) = self.listener.accept()?;
            check_peer_is_me(&stream)?;
            Ok(Stream(stream))
        }

        /// The next connection, as [`Listener::accept`] gives it, or `None` once
        /// `stop` has been asked to stop the wait, or dropped. The wait doesn't
        /// depend on the socket's file, so it ends even if the file is gone.
        pub fn accept_until(&self, stop: &Stopped) -> io::Result<Option<Stream>> {
            let mut waiting = [
                libc::pollfd {
                    fd: stop.0.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            loop {
                // SAFETY: `waiting` is two pollfds of sockets we own, and poll
                // writes only their `revents`.
                let ready = unsafe { libc::poll(waiting.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                // A byte from the `Stop`, or its end closed.
                if waiting[0].revents != 0 {
                    return Ok(None);
                }
                if waiting[1].revents != 0 {
                    return self.accept().map(Some);
                }
            }
        }
    }

    /// Ends a [`Listener::accept_until`] wait from another thread.
    #[derive(Debug)]
    pub struct Stop(UnixStream);

    /// The waiting thread's end of a [`Stop`].
    #[derive(Debug)]
    pub struct Stopped(UnixStream);

    /// A [`Stop`] and the [`Stopped`] it stops.
    pub fn stop_pair() -> io::Result<(Stop, Stopped)> {
        let (stop, stopped) = UnixStream::pair()?;
        Ok((Stop(stop), Stopped(stopped)))
    }

    impl Stop {
        /// Ends the wait, now and every time after.
        pub fn stop(&self) {
            // If this fails the other end is gone, and so is the wait.
            (&self.0).write_all(&[1]).ok();
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let still_ours = fs::symlink_metadata(&self.path)
                .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.made);
            if still_ours {
                fs::remove_file(&self.path).ok();
            }
        }
    }

    /// The client's end: connects to the socket at `path`, and makes sure it is
    /// the person's own Orbit on the other end before anything is sent.
    pub fn connect(path: &Path) -> io::Result<Stream> {
        if path.as_os_str().len() > MAX_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a socket's path can be {MAX_PATH} bytes at most, and this is longer"),
            ));
        }
        let stream = UnixStream::connect(path)?;
        check_peer_is_me(&stream)?;
        Ok(Stream(stream))
    }

    /// Fails unless `folder` is a real folder (not a link to one) owned by this
    /// user, which no group or other user can write to.
    pub fn check_private_folder(folder: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(folder)?;
        let refuse = |why: &str| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} {why}", folder.display()),
            ))
        };
        if !metadata.file_type().is_dir() {
            return refuse("is not a folder");
        }
        if metadata.uid() != my_uid() {
            return refuse("belongs to someone else");
        }
        if metadata.mode() & 0o022 != 0 {
            return refuse("can be written to by others");
        }
        Ok(())
    }

    fn take_lock(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            // Never through a link someone left there.
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        // SAFETY: flock on a descriptor this function owns.
        let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if !taken {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another copy of Orbit is serving agents",
            ));
        }
        Ok(file)
    }

    /// A socket left by a copy that has gone. Only ever a socket: anything else
    /// in its place is left alone, and binding then fails.
    fn remove_old_socket(path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("something that isn't a socket is at {}", path.display()),
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn check_peer_is_me(stream: &UnixStream) -> io::Result<()> {
        let peer = peer_uid(stream)?;
        if peer != my_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("user {peer} is on the other end, not this user"),
            ));
        }
        Ok(())
    }

    pub(crate) fn my_uid() -> u32 {
        // SAFETY: geteuid cannot fail.
        unsafe { libc::geteuid() }
    }

    /// Who is on the other end of `stream`, as the kernel knows it.
    pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        {
            let mut uid: libc::uid_t = 0;
            let mut gid: libc::gid_t = 0;
            // SAFETY: getpeereid writes the two ids of a connected socket we own.
            if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(uid)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(peer_ucred(stream)?.uid)
        }
    }

    #[cfg(target_os = "linux")]
    fn peer_ucred(stream: &UnixStream) -> io::Result<libc::ucred> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED fills a ucred of the size given, for a
        // connected Unix socket we own.
        let failed = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut size,
            )
        } != 0;
        if failed {
            return Err(io::Error::last_os_error());
        }
        Ok(credentials)
    }

    /// The peer's UID, and its PID and executable where the OS tells them.
    pub fn peer_identity(stream: &Stream) -> io::Result<super::PeerIdentity> {
        let stream = &stream.0;
        let uid = peer_uid(stream)?;

        #[cfg(target_os = "macos")]
        let (pid, exe_path) = {
            let mut raw_pid: libc::pid_t = 0;
            let mut size = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
            // SAFETY: LOCAL_PEERPID writes a pid_t for a connected local Unix socket we own.
            let rc = unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_LOCAL,
                    libc::LOCAL_PEERPID,
                    (&mut raw_pid as *mut libc::pid_t).cast(),
                    &mut size,
                )
            };
            if rc == 0 && raw_pid > 0 {
                let pid = u32::try_from(raw_pid).ok();
                let exe_path = pid.and_then(|_| macos_proc_pidpath(raw_pid));
                (pid, exe_path)
            } else {
                (None, None)
            }
        };

        #[cfg(target_os = "linux")]
        let (pid, exe_path) = match peer_ucred(stream) {
            Ok(cred) if cred.pid > 0 => {
                let pid = u32::try_from(cred.pid).ok();
                let exe_path = pid.and_then(|p| fs::read_link(format!("/proc/{p}/exe")).ok());
                (pid, exe_path)
            }
            _ => (None, None),
        };

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let (pid, exe_path) = (None, None);

        Ok(super::PeerIdentity { uid, pid, exe_path })
    }

    #[cfg(target_os = "macos")]
    fn macos_proc_pidpath(pid: libc::pid_t) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStrExt;

        unsafe extern "C" {
            fn proc_pidpath(
                pid: libc::c_int,
                buffer: *mut libc::c_void,
                buffersize: u32,
            ) -> libc::c_int;
        }

        let mut buf = vec![0u8; 4096];
        // SAFETY: `buf` is a valid 4096-byte writable buffer for `proc_pidpath`.
        let len = unsafe {
            proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len() as u32,
            )
        };
        if len <= 0 {
            return None;
        }
        let len = usize::try_from(len).ok()?;
        let bytes = buf.get(..len)?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
}

#[cfg(windows)]
mod imp {
    use std::{
        ffi::OsStr,
        fs,
        io::{self, Read, Write},
        net::Shutdown,
        os::windows::ffi::OsStrExt,
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, DuplicateHandle, GetLastError, LocalFree, DUPLICATE_SAME_ACCESS,
            ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND,
            ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
            ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, GENERIC_READ,
            GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
            OPEN_EXISTING, PIPE_ACCESS_DUPLEX, READ_CONTROL, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
                PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
            },
            Threading::{
                CreateEventW, GetCurrentProcess, OpenProcessToken, SetEvent,
                WaitForMultipleObjects, INFINITE,
            },
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    };

    use super::{owner_only_pipe_sddl, pipe_name_for_path_and_scope};

    const PIPE_BUFFER_SIZE: u32 = 65_536;

    #[derive(Debug)]
    struct OwnedHandle(HANDLE);

    // SAFETY: Win32 pipe and event HANDLEs can be transferred between and used across threads.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an owned Win32 HANDLE.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct SecurityDescriptorGuard(PSECURITY_DESCRIPTOR);

    impl Drop for SecurityDescriptorGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    struct LocalWideGuard(*mut u16);

    impl Drop for LocalWideGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW`.
                unsafe {
                    LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    /// Current process user SID, owning the aligned `TOKEN_USER` buffer returned
    /// by `GetTokenInformation` along with its string representation.
    struct CurrentUserSid {
        buf: Vec<usize>,
        sid_string: String,
    }

    impl CurrentUserSid {
        fn query() -> io::Result<Self> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: opens the current process access token for querying `TokenUser`.
            let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
            if ok == 0 || token.is_null() {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle(token);

            let mut needed = 0u32;
            // SAFETY: queries the required byte length for `TokenUser`.
            let ok = unsafe {
                GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed)
            };
            if ok != 0 {
                return Err(io::Error::other(
                    "GetTokenInformation unexpectedly succeeded with zero buffer",
                ));
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
                return Err(io::Error::from_raw_os_error(err as i32));
            }

            let word_size = std::mem::size_of::<usize>();
            let words = (needed as usize).div_ceil(word_size);
            let mut buf = vec![0usize; words];
            let buf_bytes = u32::try_from(words * word_size)
                .map_err(|_| io::Error::other("TOKEN_USER buffer size overflow"))?;
            // SAFETY: `buf` is `usize`-aligned and at least `needed` bytes long.
            let ok = unsafe {
                GetTokenInformation(
                    token.0,
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    buf_bytes,
                    &mut needed,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
                return Err(io::Error::other("TOKEN_USER buffer smaller than struct"));
            }
            // SAFETY: `buf` was initialized by `GetTokenInformation(TokenUser)`.
            let psid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
            if psid.is_null() {
                return Err(io::Error::other("process token user SID is null"));
            }

            let mut wide_ptr: *mut u16 = std::ptr::null_mut();
            // SAFETY: `psid` is a valid SID backed by `buf`.
            let ok = unsafe { ConvertSidToStringSidW(psid, &mut wide_ptr) };
            if ok == 0 || wide_ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            let _wide_guard = LocalWideGuard(wide_ptr);
            let mut len = 0usize;
            // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
            while unsafe { *wide_ptr.add(len) } != 0 {
                len += 1;
            }
            // SAFETY: `wide_ptr` is valid for `len` UTF-16 code units.
            let slice = unsafe { std::slice::from_raw_parts(wide_ptr, len) };
            let sid_string = String::from_utf16(slice).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-16 SID string")
            })?;

            Ok(Self { buf, sid_string })
        }

        fn psid(&self) -> PSID {
            // SAFETY: `self.buf` is `usize`-aligned and initialized with `TOKEN_USER`.
            unsafe { (*(self.buf.as_ptr() as *const TOKEN_USER)).User.Sid }
        }

        fn as_str(&self) -> &str {
            &self.sid_string
        }
    }

    pub(super) fn current_user_sid_string() -> io::Result<String> {
        CurrentUserSid::query().map(|sid| sid.sid_string)
    }

    /// Verifies that the server pipe behind `handle` is owned by `expected_sid`,
    /// preventing cross-user squatting or MitM on the Named Pipe namespace.
    fn verify_pipe_owner(handle: HANDLE, expected_sid: &CurrentUserSid) -> io::Result<()> {
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: queries `OWNER_SECURITY_INFORMATION` on an open pipe handle;
        // `sd` backs `owner_sid` and is released when `_sd_guard` drops.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        let _sd_guard = SecurityDescriptorGuard(sd);
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if owner_sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe has no owner SID",
            ));
        }
        // SAFETY: both `owner_sid` (backed by `_sd_guard`) and `expected_sid.psid()` are valid SIDs.
        if unsafe { EqualSid(owner_sid, expected_sid.psid()) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe belongs to another user",
            ));
        }
        Ok(())
    }

    fn is_pipe_eof(err: u32) -> bool {
        matches!(
            err,
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
        )
    }

    /// A connected stream on the agent Named Pipe.
    #[derive(Debug)]
    pub struct Stream {
        handle: OwnedHandle,
        closed: Arc<AtomicBool>,
        shutdown_event: Arc<OwnedHandle>,
    }

    impl Stream {
        fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
            // SAFETY: manual-reset Win32 event initially unsignalled.
            let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if ev.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle,
                closed: Arc::new(AtomicBool::new(false)),
                shutdown_event: Arc::new(OwnedHandle(ev)),
            })
        }

        /// Creates a new independently owned handle to the underlying Named Pipe.
        pub fn try_clone(&self) -> io::Result<Self> {
            let mut dup: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicating an owned handle into the current process.
            let ok = unsafe {
                let proc_handle = GetCurrentProcess();
                DuplicateHandle(
                    proc_handle,
                    self.handle.0,
                    proc_handle,
                    &mut dup,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle: OwnedHandle(dup),
                closed: Arc::clone(&self.closed),
                shutdown_event: Arc::clone(&self.shutdown_event),
            })
        }

        /// Marks the stream closed and wakes/cancels any pending or future I/O.
        pub fn shutdown(&self, _how: Shutdown) -> io::Result<()> {
            self.closed.store(true, Ordering::SeqCst);
            // SAFETY: `self.shutdown_event.0` is a valid manual-reset Win32 event,
            // `CancelIoEx` cancels any pending I/O on `self.handle.0`, and
            // `DisconnectNamedPipe` notifies the peer on server handles even if
            // cloned writer handles are still open.
            unsafe {
                SetEvent(self.shutdown_event.0);
                CancelIoEx(self.handle.0, std::ptr::null());
                DisconnectNamedPipe(self.handle.0);
            }
            Ok(())
        }

        /// No-op on Windows Named Pipes (retained for cross-platform `Stream` parity).
        pub fn set_read_timeout(&self, _dur: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        fn read_impl(&self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.closed.load(Ordering::SeqCst) {
                return Ok(0);
            }
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            // SAFETY: manual-reset event for one overlapped ReadFile call.
            let ev = OwnedHandle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
            if ev.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: zeroed OVERLAPPED with valid event handle.
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = ev.0;
            // SAFETY: `buf` is valid for `len` bytes and `ov` lives through `GetOverlappedResult`.
            let ok = unsafe { ReadFile(self.handle.0, buf.as_mut_ptr(), len, &mut read, &mut ov) };
            if ok != 0 {
                return Ok(read as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                let handles = [self.shutdown_event.0, ev.0];
                // SAFETY: both handles are valid Win32 event handles.
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 {
                    // SAFETY: cancel pending ReadFile and wait for completion before `buf`/`ov` drop.
                    unsafe {
                        CancelIoEx(self.handle.0, &ov);
                        let _ = GetOverlappedResult(self.handle.0, &ov, &mut read, 1);
                    }
                    return Ok(0);
                } else if wait == WAIT_OBJECT_0 + 1 {
                    // SAFETY: `ov` completed; query transferred byte count without waiting.
                    let done = unsafe { GetOverlappedResult(self.handle.0, &ov, &mut read, 0) };
                    if done != 0 {
                        return Ok(read as usize);
                    }
                    let err = unsafe { GetLastError() };
                    if is_pipe_eof(err) {
                        return Ok(0);
                    }
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                return Err(io::Error::last_os_error());
            }
            if is_pipe_eof(err) {
                return Ok(0);
            }
            Err(io::Error::from_raw_os_error(err as i32))
        }

        fn write_impl(&self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written = 0u32;
            // SAFETY: manual-reset event for one overlapped WriteFile call.
            let ev = OwnedHandle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
            if ev.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: zeroed OVERLAPPED with valid event handle.
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = ev.0;
            // SAFETY: `buf` is valid for `len` bytes and `ov` lives through `GetOverlappedResult`.
            let ok = unsafe { WriteFile(self.handle.0, buf.as_ptr(), len, &mut written, &mut ov) };
            if ok != 0 {
                return Ok(written as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                // SAFETY: waits for `ov` to complete while `buf` and `ov` are still alive.
                let done = unsafe { GetOverlappedResult(self.handle.0, &ov, &mut written, 1) };
                if done != 0 {
                    return Ok(written as usize);
                }
            }
            Err(io::Error::last_os_error())
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_impl(buf)
        }
    }

    impl Read for &Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_impl(buf)
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_impl(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for &Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_impl(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn create_pipe_instance(
        pipe_name: &[u16],
        sddl: &[u16],
        first: bool,
    ) -> io::Result<OwnedHandle> {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: converts NUL-terminated SDDL string into a self-relative security descriptor.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sd_guard = SecurityDescriptorGuard(sd);

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: `pipe_name` is NUL-terminated UTF-16 and `sa` points to a valid `SECURITY_ATTRIBUTES`.
        let handle = unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                open_mode,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                &sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            if matches!(err, ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY) {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another copy of Orbit is serving agents",
                ));
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        Ok(OwnedHandle(handle))
    }

    /// Orbit's end: the Windows Named Pipe while it serves it.
    #[derive(Debug)]
    pub struct Listener {
        pipe_name: Vec<u16>,
        sddl: Vec<u16>,
        pending: Mutex<Option<OwnedHandle>>,
    }

    impl Listener {
        /// Serves a Named Pipe mapped from `path`, after verifying `path`'s parent folder.
        pub fn bind(path: &Path) -> io::Result<Self> {
            let folder = path.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "the socket needs a folder")
            })?;
            check_private_folder(folder)?;
            let user_sid = CurrentUserSid::query()?;
            let sddl = to_wide(&owner_only_pipe_sddl(user_sid.as_str())?);
            let pipe_name = to_wide(&pipe_name_for_path_and_scope(path, Some(user_sid.as_str())));
            let handle = create_pipe_instance(&pipe_name, &sddl, true)?;
            Ok(Self {
                pipe_name,
                sddl,
                pending: Mutex::new(Some(handle)),
            })
        }

        /// The next connection on the Named Pipe.
        pub fn accept(&self) -> io::Result<Stream> {
            let (_stop, stopped) = stop_pair()?;
            self.accept_until(&stopped)?
                .ok_or_else(|| io::Error::other("accept stopped unexpectedly"))
        }

        /// The next connection on the Named Pipe, or `None` once `stop` is signalled.
        pub fn accept_until(&self, stop: &Stopped) -> io::Result<Option<Stream>> {
            let handle = {
                let mut guard = self
                    .pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.take() {
                    Some(h) => h,
                    None => create_pipe_instance(&self.pipe_name, &self.sddl, false)?,
                }
            };

            // SAFETY: manual-reset event for overlapped ConnectNamedPipe.
            let connect_ev =
                OwnedHandle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
            if connect_ev.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: zeroed OVERLAPPED with valid event handle.
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = connect_ev.0;

            // SAFETY: `handle.0` is an overlapped Named Pipe handle and `ov` lives for the wait.
            let ok = unsafe { ConnectNamedPipe(handle.0, &mut ov) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    // Client connected between CreateNamedPipeW and ConnectNamedPipe.
                } else if err == ERROR_NO_DATA {
                    // A client connected and already hung up (a probe) before
                    // ConnectNamedPipe ran. Free the instance and wait again on
                    // it, rather than failing the listener.
                    // SAFETY: `handle.0` is a server Named Pipe handle.
                    unsafe {
                        DisconnectNamedPipe(handle.0);
                    }
                    let mut guard = self
                        .pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    *guard = Some(handle);
                    drop(guard);
                    return self.accept_until(stop);
                } else if err == ERROR_IO_PENDING {
                    let handles = [stop.0 .0, connect_ev.0];
                    // SAFETY: both handles are valid Win32 event handles.
                    let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        // SAFETY: cancel pending ConnectNamedPipe before returning `handle` to `pending`.
                        unsafe {
                            CancelIoEx(handle.0, &ov);
                            let mut ignored = 0u32;
                            let _ = GetOverlappedResult(handle.0, &ov, &mut ignored, 1);
                        }
                        let mut guard = self
                            .pending
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *guard = Some(handle);
                        return Ok(None);
                    } else if wait == WAIT_OBJECT_0 + 1 {
                        let mut ignored = 0u32;
                        // SAFETY: checks completion status of `ov`.
                        if unsafe { GetOverlappedResult(handle.0, &ov, &mut ignored, 0) } == 0 {
                            return Err(io::Error::last_os_error());
                        }
                    } else {
                        return Err(io::Error::last_os_error());
                    }
                } else {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
            }

            let next = create_pipe_instance(&self.pipe_name, &self.sddl, false)?;
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(next);

            Ok(Some(Stream::from_handle(handle)?))
        }
    }

    /// Ends a [`Listener::accept_until`] wait from another thread.
    #[derive(Debug)]
    pub struct Stop(Arc<OwnedHandle>);

    /// The waiting thread's end of a [`Stop`].
    #[derive(Debug)]
    pub struct Stopped(Arc<OwnedHandle>);

    /// A [`Stop`] and the [`Stopped`] it stops.
    pub fn stop_pair() -> io::Result<(Stop, Stopped)> {
        // SAFETY: manual-reset Win32 event initially unsignalled.
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if ev.is_null() {
            return Err(io::Error::last_os_error());
        }
        let shared = Arc::new(OwnedHandle(ev));
        Ok((Stop(Arc::clone(&shared)), Stopped(shared)))
    }

    impl Stop {
        /// Ends the wait, now and every time after.
        pub fn stop(&self) {
            // SAFETY: `self.0 .0` is a valid manual-reset Win32 event handle.
            unsafe {
                SetEvent(self.0 .0);
            }
        }
    }

    /// Who is on the other end. The pipe's owner-only DACL already limits it
    /// to this user; the audit log takes no PID or executable here yet.
    pub fn peer_identity(_stream: &Stream) -> io::Result<super::PeerIdentity> {
        Ok(super::PeerIdentity::default())
    }

    /// Connects to the Named Pipe mapped from `path` and verifies that the
    /// server pipe is owned by the current user SID before returning the stream.
    pub fn connect(path: &Path) -> io::Result<Stream> {
        let user_sid = CurrentUserSid::query()?;
        let pipe_name = to_wide(&pipe_name_for_path_and_scope(path, Some(user_sid.as_str())));
        for _ in 0..10 {
            // SAFETY: `pipe_name` is NUL-terminated UTF-16. Open with `FILE_FLAG_OVERLAPPED`
            // so concurrent reader/writer threads on cloned handles do not serialize and deadlock,
            // and request `READ_CONTROL` so `GetSecurityInfo(OWNER_SECURITY_INFORMATION)` succeeds.
            let handle = unsafe {
                CreateFileW(
                    pipe_name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                let owned = OwnedHandle(handle);
                verify_pipe_owner(owned.0, &user_sid)?;
                return Stream::from_handle(owned);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_BUSY {
                // SAFETY: wait briefly for an available pipe instance.
                unsafe {
                    WaitNamedPipeW(pipe_name.as_ptr(), 200);
                }
                continue;
            }
            if err == ERROR_FILE_NOT_FOUND {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("named pipe not found for {}", path.display()),
                ));
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for named pipe {}", path.display()),
        ))
    }

    /// Fails unless `folder` is a real folder (not a symlink or reparse point).
    pub fn check_private_folder(folder: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(folder)?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not a real folder", folder.display()),
            ));
        }
        Ok(())
    }
}

#[cfg(unix)]
pub use imp::peer_uid;
pub use imp::{
    check_private_folder, connect, peer_identity, stop_pair, Listener, Stop, Stopped, Stream,
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        fs,
        io::{self, BufRead, BufReader, Write},
        path::PathBuf,
    };

    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// A private folder for one test, removed afterwards.
    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            // macOS caps a socket path at 104 bytes and its temp dir is long,
            // so keep this short: a per-process counter instead of the
            // thread's id, and the label cut to 8 characters.
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let label: String = name.chars().take(8).collect();
            let path = std::env::temp_dir().join(format!("oa-{label}-{}-{n}", std::process::id()));
            fs::remove_dir_all(&path).ok();
            fs::create_dir_all(&path).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn pipe_name_for_path_is_deterministic_and_sanitized() {
        let p1 = Path::new(r"C:\Users\Alice\AppData\Local\Sedna\agent.sock");
        let p2 = Path::new(r"C:\Users\Alice\AppData\Local\Sedna\cli.sock");
        let n1 = pipe_name_for_path(p1);
        let n2 = pipe_name_for_path(p2);
        assert!(n1.starts_with(r"\\.\pipe\sedna-agent-"), "{n1}");
        assert!(n2.starts_with(r"\\.\pipe\sedna-cli-"), "{n2}");
        assert_ne!(n1, n2);
        assert_eq!(n1, pipe_name_for_path(p1));

        let weird = Path::new("/tmp/my socket (v1).sock");
        let nw = pipe_name_for_path(weird);
        assert!(nw.starts_with(r"\\.\pipe\sedna-my-socket--v1--"), "{nw}");
    }

    #[test]
    fn pipe_name_isolates_by_user_sid_and_profile_path() {
        let shared = Path::new(r"C:\Temp\Sedna\agent.sock");
        let other_profile = Path::new(r"C:\Temp\Sedna-Dev\agent.sock");
        let alice = "S-1-5-21-1000-2000-3000-1001";
        let bob = "S-1-5-21-1000-2000-3000-1002";

        let alice_shared = pipe_name_for_path_and_scope(shared, Some(alice));
        let bob_shared = pipe_name_for_path_and_scope(shared, Some(bob));
        let alice_dev = pipe_name_for_path_and_scope(other_profile, Some(alice));
        let unscoped = pipe_name_for_path_and_scope(shared, None);

        assert!(
            alice_shared.starts_with(r"\\.\pipe\sedna-agent-"),
            "{alice_shared}"
        );
        assert!(alice_shared.len() <= 256, "{alice_shared}");
        assert_eq!(
            alice_shared,
            pipe_name_for_path_and_scope(shared, Some(alice))
        );
        assert_ne!(alice_shared, bob_shared);
        assert_ne!(alice_shared, alice_dev);
        assert_ne!(alice_shared, unscoped);
        assert_eq!(unscoped, pipe_name_for_path_and_scope(shared, Some("   ")));
    }

    #[test]
    fn owner_only_pipe_sddl_validates_sid_and_builds_protected_dacl() {
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        assert_eq!(
            owner_only_pipe_sddl(sid).unwrap(),
            format!("D:P(A;;GA;;;{sid})")
        );
        for bad in [
            "",
            "WD",
            "S-1-",
            "S-1-5-",
            "S-1-5-abc",
            "S-1-5-21-1000)(A;;GA;;;WD",
            "S-2-5-21-1000",
        ] {
            let err = owner_only_pipe_sddl(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "sid={bad:?}");
        }
    }

    #[test]
    fn it_serves_and_the_owner_can_connect() {
        let folder = Folder::new("serve");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        #[cfg(unix)]
        {
            let mode = fs::metadata(&path).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let mut client = connect(&path).unwrap();
        let server = listener.accept().unwrap();
        client.write_all(b"hi\n").unwrap();
        let mut line = String::new();
        BufReader::new(server).read_line(&mut line).unwrap();
        assert_eq!(line, "hi\n");
    }

    #[test]
    fn a_wait_can_be_stopped_even_with_the_socket_gone() {
        let folder = Folder::new("stop");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let (stop, stopped) = stop_pair().unwrap();
        let _client = connect(&path).unwrap();
        assert!(listener.accept_until(&stopped).unwrap().is_some());

        #[cfg(unix)]
        fs::remove_file(&path).unwrap();
        let waiting = std::thread::spawn(move || listener.accept_until(&stopped).unwrap());
        stop.stop();
        assert!(waiting.join().unwrap().is_none());
    }

    #[test]
    fn a_second_copy_is_turned_away_and_the_first_cleans_up() {
        let folder = Folder::new("twice");
        let path = folder.0.join("agent.sock");
        let first = Listener::bind(&path).unwrap();
        let second = Listener::bind(&path).unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::AddrInUse);
        #[cfg(unix)]
        assert!(
            path.exists(),
            "the second copy must not touch the first's socket"
        );
        drop(first);
        #[cfg(unix)]
        assert!(!path.exists());
        // And it can be served again.
        Listener::bind(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_old_socket_is_replaced_but_nothing_else_is() {
        use std::os::unix::net::UnixListener;
        let folder = Folder::new("old");
        let path = folder.0.join("agent.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        drop(Listener::bind(&path).unwrap());

        fs::write(&path, "not a socket").unwrap();
        let error = Listener::bind(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), "not a socket");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_write_to_is_refused() {
        let folder = Folder::new("open");
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o777)).unwrap();
        let error = Listener::bind(&folder.0.join("agent.sock")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_refused() {
        let folder = Folder::new("link");
        let real = folder.0.join("real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        let link = folder.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let error = Listener::bind(&link.join("agent.sock")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_too_long_for_the_kernel_says_so() {
        let long = PathBuf::from(format!("/tmp/{}/agent.sock", "x".repeat(120)));
        let error = Listener::bind(&long).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn the_peer_is_known() {
        use std::os::unix::net::UnixStream;
        let (one, _other) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&one).unwrap(), imp::my_uid());
    }

    #[cfg(unix)]
    #[test]
    fn peer_identity_resolves_uid_pid_and_exe_path() {
        let folder = Folder::new("peerid");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let _client = connect(&path).unwrap();
        let server = listener.accept().unwrap();

        let identity = peer_identity(&server).unwrap();
        assert_eq!(identity.uid, imp::my_uid());
        assert_eq!(identity.pid, Some(std::process::id()));
        assert!(identity.exe_path.is_some());
    }
}
