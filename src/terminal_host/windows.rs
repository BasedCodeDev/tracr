use super::SOCKET;
use std::{
    fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW},
};

pub(super) struct Runtime(PathBuf);
impl Runtime {
    pub(super) fn open() -> io::Result<Self> {
        Self::open_directory(true)
    }
    pub(super) fn open_directory(create: bool) -> io::Result<Self> {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(dirs::data_local_dir)
            .ok_or_else(|| io::Error::other("Local AppData is unavailable"))?
            .join("tracr/runtime");
        if create {
            fs::create_dir_all(&directory)?;
        }
        Ok(Self(directory))
    }
    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub(super) fn socket(&self) -> PathBuf {
        self.path(SOCKET)
    }
}

pub(super) fn is_socket(path: &Path) -> io::Result<bool> {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut data = WIN32_FIND_DATAW::default();
    let search = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        FindClose(search);
    }
    Ok(data.dwReserved0 == 0x80000023) // IO_REPARSE_TAG_AF_UNIX
}
