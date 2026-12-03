//! Named pipes: the endpoint is the pipe's name, `\\.\pipe\…`.
//!
//! Every instance is created with the DACL `D:P(A;;GA;;;OW)`: protected
//! (no inherited entries), one entry granting all access to the owner, so
//! no other account can even open the pipe. Remote clients are rejected by
//! the pipe itself. Both ends additionally compare the other process's user
//! SID with their own, as defence in depth.

#![expect(
    unsafe_code,
    reason = "Win32 security descriptors, process tokens and SIDs have no safe wrapper in our dependencies"
)]

use std::ffi::c_void;
use std::future::{Future as _, poll_fn};
use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::ptr::null_mut;
use std::task::Poll;
use std::time::Duration;

use core_ports::{PortError, PortResult};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, FALSE, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::LocalStream;

/// Owner only, nothing inherited.
const SDDL: &str = "D:P(A;;GA;;;OW)";
const PREFIX: &str = r"\\.\pipe\";
/// How long a client retries while every instance is momentarily busy.
const BUSY_RETRY: Duration = Duration::from_secs(1);
/// Instances waiting for clients: like a socket's listen backlog, clients
/// may connect before the listener accepts them.
const BACKLOG: usize = 8;

fn check_name(name: &str) -> PortResult<()> {
    let rest = name.strip_prefix(PREFIX).unwrap_or_default();
    if rest.is_empty() || rest.contains('\\') || name.len() > 256 {
        return Err(PortError::Refused(format!(
            "{name} is not a local pipe name (\\\\.\\pipe\\<name>, at most 256 characters)"
        )));
    }
    Ok(())
}

/// Creates one pipe instance carrying the owner-only DACL.
fn create_instance(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sddl: Vec<u16> = SDDL.encode_utf16().chain([0]).collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `sddl` is NUL-terminated UTF-16 that outlives the call; on
    // success `descriptor` receives a LocalAlloc'd block we free below.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).expect("small struct"),
        lpSecurityDescriptor: descriptor,
        bInheritHandle: FALSE,
    };
    // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor
    // stays alive until after the call returns.
    let server = unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
    };
    // SAFETY: `descriptor` came from the conversion above and is not used
    // after this point (the pipe keeps its own copy).
    unsafe { LocalFree(descriptor) };
    server
}

/// The user SID of the process behind `process`, as bytes.
fn user_sid(process: HANDLE) -> io::Result<Vec<u8>> {
    let mut token: HANDLE = null_mut();
    // SAFETY: `process` is a valid process handle; on success `token`
    // receives a new handle that `OwnedHandle` closes.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `token` is a fresh handle owned by nobody else.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut len = 0u32;
    // SAFETY: querying the size with a null buffer is the documented way to
    // learn the needed length; the call fails with that length set.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            null_mut(),
            0,
            &raw mut len,
        );
    }
    // u64 words keep TOKEN_USER (which holds a pointer) aligned.
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buffer` holds at least `len` bytes and is 8-byte aligned.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            len,
            &raw mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID
    // points into the same buffer, which is alive for these reads.
    let sid = unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let sid = user.User.Sid;
        std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec()
    };
    Ok(sid)
}

fn own_sid() -> io::Result<Vec<u8>> {
    // SAFETY: the pseudo handle of the current process needs no closing.
    user_sid(unsafe { GetCurrentProcess() })
}

fn process_sid(pid: u32) -> io::Result<Vec<u8>> {
    // SAFETY: plain call; a null result is checked.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `process` is a fresh handle owned by nobody else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    user_sid(process.as_raw_handle())
}

/// Refuses a peer process that runs as another user. `pid_of` asks the
/// pipe for the peer's process ID.
fn same_user(
    pipe: HANDLE,
    pid_of: unsafe extern "system" fn(HANDLE, *mut u32) -> i32,
) -> PortResult<()> {
    let mut pid = 0;
    // SAFETY: `pipe` is a connected pipe handle owned by the caller.
    if unsafe { pid_of(pipe, &raw mut pid) } == 0 {
        return Err(PortError::Io(io::Error::last_os_error().to_string()));
    }
    let peer = process_sid(pid).map_err(|e| PortError::Io(format!("peer process {pid}: {e}")))?;
    let own = own_sid().map_err(|e| PortError::Io(e.to_string()))?;
    if peer == own {
        Ok(())
    } else {
        Err(PortError::Refused(format!(
            "peer process {pid} runs as another user"
        )))
    }
}

fn win32(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == i32::try_from(code).ok()
}

#[derive(Debug)]
pub(crate) struct Listener {
    name: String,
    /// Instances waiting for clients; any of them may be connected already.
    waiting: Vec<NamedPipeServer>,
}

impl Listener {
    pub(crate) fn bind(name: &str) -> PortResult<Self> {
        check_name(name)?;
        let io = |e: io::Error| PortError::Io(format!("{name}: {e}"));
        let first = create_instance(name, true).map_err(|e| {
            if win32(&e, ERROR_ACCESS_DENIED) || win32(&e, ERROR_PIPE_BUSY) {
                PortError::Refused(format!("{name} is already in use"))
            } else {
                io(e)
            }
        })?;
        let mut waiting = Vec::with_capacity(BACKLOG);
        waiting.push(first);
        for _ in 1..BACKLOG {
            waiting.push(create_instance(name, false).map_err(io)?);
        }
        Ok(Self {
            name: name.to_owned(),
            waiting,
        })
    }

    /// The next connection from this user; others are dropped unanswered.
    pub(crate) async fn accept(&mut self) -> PortResult<LocalStream> {
        loop {
            let (index, connected) = {
                // `connect` is cancel safe: the instances that lose the race
                // stay waiting, and keep any client that already arrived.
                let mut connects: Vec<_> = self
                    .waiting
                    .iter()
                    .map(|instance| Box::pin(instance.connect()))
                    .collect();
                poll_fn(|cx| {
                    connects
                        .iter_mut()
                        .enumerate()
                        .find_map(|(index, connect)| match connect.as_mut().poll(cx) {
                            Poll::Ready(result) => Some(Poll::Ready((index, result))),
                            Poll::Pending => None,
                        })
                        .unwrap_or(Poll::Pending)
                })
                .await
            };
            connected.map_err(|e| PortError::Io(e.to_string()))?;
            // Keep the backlog full before handing this instance out.
            let fresh = create_instance(&self.name, false)
                .map_err(|e| PortError::Io(format!("{}: {e}", self.name)))?;
            let connected = std::mem::replace(&mut self.waiting[index], fresh);
            if same_user(connected.as_raw_handle(), GetNamedPipeClientProcessId).is_ok() {
                return Ok(LocalStream::new(connected));
            }
        }
    }
}

pub(crate) async fn connect(name: &str) -> PortResult<LocalStream> {
    check_name(name)?;
    let deadline = tokio::time::Instant::now() + BUSY_RETRY;
    let client = loop {
        match ClientOptions::new().open(name) {
            Ok(client) => break client,
            Err(e) if win32(&e, ERROR_FILE_NOT_FOUND) => return Err(PortError::NotFound),
            // Every instance is taken: either the listener is between two
            // accepts, or it is gone and only old connections remain.
            Err(e) if win32(&e, ERROR_PIPE_BUSY) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(PortError::NotFound);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => return Err(PortError::Io(format!("{name}: {e}"))),
        }
    };
    same_user(client.as_raw_handle(), GetNamedPipeServerProcessId)?;
    Ok(LocalStream::new(client))
}
