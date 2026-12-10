//! Verify that the Windows kernel attributes an AF_UNIX peer to the current user.
use std::{
    io,
    mem::{size_of, size_of_val},
    os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use uds_windows::UnixStream;
use windows_sys::Win32::{
    Foundation::HANDLE,
    Networking::WinSock::{SIO_AF_UNIX_GETPEERPID, WSAGetLastError, WSAIoctl},
    Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

// A TOKEN_USER contains a pointer into its own backing buffer. Keep the
// aligned allocation live until after EqualSid has finished comparing it.
fn user(process: HANDLE) -> io::Result<Vec<usize>> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0;
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
    }
    if size < size_of::<TOKEN_USER>() as u32 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

pub(crate) fn verify_peer(stream: &UnixStream) -> io::Result<u32> {
    let mut pid = 0u32;
    let mut count = 0;
    if unsafe {
        WSAIoctl(
            stream.as_raw_socket() as _,
            SIO_AF_UNIX_GETPEERPID,
            null(),
            0,
            (&mut pid as *mut u32).cast(),
            size_of_val(&pid) as _,
            &mut count,
            null_mut(),
            None,
        )
    } != 0
    {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    if pid == 0 {
        return Err(io::Error::other(format!(
            "Invalid terminal peer PID (returned {count} bytes)"
        )));
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let peer = user(process.as_raw_handle())?;
    let own = user(unsafe { GetCurrentProcess() })?;
    if unsafe {
        EqualSid(
            (*peer.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*own.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    } == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Terminal peer belongs to a different Windows user",
        ));
    }
    Ok(pid)
}

/// NTFS change time also advances on renames. Last-write time alone would let
/// a replaced checkout marker appear to predate its installation.
pub(crate) fn change_time(file: &std::fs::File) -> io::Result<std::time::SystemTime> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_BASIC_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks = info
        .ChangeTime
        .checked_sub(116444736000000000)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(|| io::Error::other("Invalid Windows change time"))?;
    Ok(std::time::UNIX_EPOCH
        + std::time::Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100))
}
