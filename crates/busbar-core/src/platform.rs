//! OS differences the gateway has to paper over: private files, processes and program lookup.
//! Unix file modes stay at their call sites; everything Win32 lives here.

use std::{
    borrow::Cow,
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// `dir/name` when it is a file. Windows also tries `.exe`, `.cmd` and `.bat`, so npm shims
/// and installed binaries are found by their bare name.
pub fn executable_in(dir: &Path, name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    if Path::new(name).extension().is_none() {
        return ["exe", "cmd", "bat"]
            .iter()
            .map(|extension| dir.join(format!("{name}.{extension}")))
            .find(|path| path.is_file());
    }
    Some(dir.join(name)).filter(|path| path.is_file())
}

/// The first `PATH` entry holding `name`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| executable_in(&dir, name))
}

/// What to hand to `Command::new`. Windows only runs a bare name that is an `.exe`, so a bare
/// name is resolved through `PATH` there; elsewhere the OS does that itself.
pub fn program(name: &str) -> Cow<'_, OsStr> {
    #[cfg(windows)]
    if !name.contains(['/', '\\'])
        && let Some(path) = find_on_path(name)
    {
        return Cow::Owned(path.into_os_string());
    }
    Cow::Borrowed(OsStr::new(name))
}

/// This binary's path with symlinks resolved. Remembered from the first call: once an update has
/// replaced the file, the system names the old one, which is gone.
pub fn self_executable() -> std::io::Result<PathBuf> {
    static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(path) = PATH.get() {
        return Ok(path.clone());
    }
    let path = canonicalize(&std::env::current_exe()?)?;
    Ok(PATH.get_or_init(|| path).clone())
}

/// `canonicalize` without the `\\?\` prefix Windows adds: the result is written into pid files,
/// scheduled tasks and command lines that do not all accept it.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    let resolved = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(text) = resolved.to_str() {
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{share}")));
        }
        if let Some(local) = text.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(local));
        }
    }
    Ok(resolved)
}

/// Bytes this process may still write to the disk that holds `path`; `None` where that is unknown.
pub fn free_disk_space(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` ends in a NUL byte and `disk` is only read after the call filled it.
        let disk = unsafe {
            if libc::statvfs(path.as_ptr(), disk.as_mut_ptr()) != 0 {
                return None;
            }
            disk.assume_init()
        };
        #[allow(clippy::unnecessary_cast)] // 32 bits wide on some systems
        Some((disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `path` ends in a NUL, `free` is a valid out-parameter, the others may be null.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

#[cfg(windows)]
pub use win::*;

/// Limits `path` to the current user (and SYSTEM). Unix callers set file modes instead, so this
/// does nothing there.
#[cfg(not(windows))]
pub fn restrict_to_user(_path: &Path) {}

#[cfg(windows)]
mod win {
    use std::{
        ffi::{OsStr, OsString},
        io,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::{Path, PathBuf},
        ptr,
        sync::LazyLock,
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
            LocalFree, STILL_ACTIVE, SetHandleInformation,
        },
        Security::{
            ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
            },
            Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData},
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::{
            Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
            Threading::{
                GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
                TerminateProcess,
            },
        },
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned open by the call that built this value.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        // SAFETY: plain call; a null result is handled.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        (!handle.is_null()).then(|| Handle(handle))
    }

    /// Whether `pid` names a running process.
    pub fn process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let Some(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            // Another user's process exists but refuses to be opened.
            // SAFETY: reads this thread's last error.
            return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        };
        let mut code = 0;
        // SAFETY: the handle is open and `code` is a valid out-parameter.
        unsafe { GetExitCodeProcess(process.0, &mut code) != 0 && code == STILL_ACTIVE as u32 }
    }

    /// The image file of a running process.
    pub fn process_image(pid: u32) -> Option<PathBuf> {
        let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut buffer = vec![0u16; 32 * 1024];
        let mut len = buffer.len() as u32;
        // SAFETY: `len` is the buffer's capacity in UTF-16 units.
        let ok = unsafe { QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| OsString::from_wide(&buffer[..len as usize]).into())
    }

    /// Ends `pid` at once. Windows has no signal a windowless process could drain on.
    pub fn kill_process(pid: u32) -> io::Result<()> {
        let process = open(pid, PROCESS_TERMINATE).ok_or_else(io::Error::last_os_error)?;
        // SAFETY: the handle is open with terminate access.
        if unsafe { TerminateProcess(process.0, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Stops a daemon spawned next from holding this process's standard pipes open: Windows
    /// hands every inheritable handle to a child, so `busbar start | more` would never end.
    pub fn stop_std_handle_inheritance() {
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: a missing handle makes the second call fail, which changes nothing.
            unsafe { SetHandleInformation(GetStdHandle(id), HANDLE_FLAG_INHERIT, 0) };
        }
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    fn user_sid() -> io::Result<String> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `token` is a valid out-parameter.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Handle(token);
        // u64 storage keeps TOKEN_USER aligned; 256 bytes hold it and the largest SID.
        let mut buffer = [0u64; 32];
        let mut len = 0;
        // SAFETY: the buffer and its byte length match.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut text = ptr::null_mut();
        // SAFETY: the call above filled the buffer with a TOKEN_USER.
        let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` points into the live buffer and `text` is a valid out-parameter.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `text` is the NUL-terminated string the call allocated.
        let owned = unsafe {
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        };
        // SAFETY: allocated by ConvertSidToStringSidW.
        unsafe { LocalFree(text.cast()) };
        Ok(owned)
    }

    static USER_SID: LazyLock<Option<String>> = LazyLock::new(|| user_sid().ok());

    fn set_private_dacl(path: &Path) -> io::Result<()> {
        let sid = USER_SID
            .as_deref()
            .ok_or_else(|| io::Error::other("cannot read the current user's SID"))?;
        // A directory's entries are inherited by everything created inside it.
        let flags = if path.is_dir() { "OICI" } else { "" };
        let sddl = wide(OsStr::new(&format!(
            "D:P(A;{flags};FA;;;{sid})(A;{flags};FA;;;SY)"
        )));
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: NUL-terminated input, valid out-parameter.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = ptr::null_mut();
        let name = wide(path.as_os_str());
        // SAFETY: `descriptor` is valid until freed below, and `dacl` points into it.
        let status = unsafe {
            if GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) == 0 {
                GetLastError()
            } else {
                SetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null(),
                )
            }
        };
        // SAFETY: allocated by the conversion call.
        unsafe { LocalFree(descriptor) };
        match status {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    /// Limits `path` to the current user (and SYSTEM). Best effort like the Unix `chmod` it
    /// stands in for: a filesystem without ACLs (FAT, some shares) keeps what it had.
    pub fn restrict_to_user(path: &Path) {
        if let Err(error) = set_private_dacl(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("warning: cannot limit {} to this user: {error}", path.display());
        }
    }

    /// Opens a secret this user sealed with DPAPI (Chromium's cookie key).
    pub fn dpapi_unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(sealed.len()).ok()?,
            pbData: sealed.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
        // SAFETY: the input is only read; the output is allocated by the call and freed below.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                0,
                &mut output,
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: the call reported `cbData` bytes at `pbData`.
        let plain =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        // SAFETY: allocated by CryptUnprotectData.
        unsafe { LocalFree(output.pbData.cast()) };
        Some(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_program_by_bare_name() {
        let dir = tempfile::tempdir().expect("dir");
        let file = if cfg!(windows) { "tool.cmd" } else { "tool" };
        std::fs::write(dir.path().join(file), "").expect("write");
        assert_eq!(executable_in(dir.path(), "tool"), Some(dir.path().join(file)));
        assert_eq!(executable_in(dir.path(), "absent"), None);
    }

    #[cfg(unix)]
    #[test]
    fn free_disk_space_is_known_for_a_real_path_only() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(free_disk_space(dir.path()).is_some_and(|free| free > 0));
        assert_eq!(free_disk_space(&dir.path().join("absent")), None);
    }

    #[cfg(windows)]
    #[test]
    fn processes_and_private_files() {
        let pid = std::process::id();
        assert!(process_alive(pid));
        assert_eq!(
            canonicalize(&process_image(pid).expect("image")).expect("image path"),
            canonicalize(&std::env::current_exe().expect("exe")).expect("exe path")
        );
        let dir = tempfile::tempdir().expect("dir");
        restrict_to_user(dir.path());
        let file = dir.path().join("secret");
        std::fs::write(&file, "x").expect("the owner can still write");
        restrict_to_user(&file);
        assert_eq!(std::fs::read(&file).expect("and read"), b"x");
        let acl = std::process::Command::new("icacls").arg(&file).output().expect("icacls");
        let acl = String::from_utf8_lossy(&acl.stdout);
        assert!(!acl.contains("Everyone") && !acl.contains("BUILTIN"), "{acl}");
    }
}
