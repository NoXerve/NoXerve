//! Directories that only the account running this process can open: where
//! a worker keeps its peer key, its files and its Unix sockets.
//!
//! A symbolic link in a private directory's place is refused, and so, on
//! Unix, is a directory another account owns: either would let another
//! account choose what the worker reads there.
//!
//! On Unix a private directory has mode `0700`. On Windows it has a
//! protected access list with a single entry: full control for the account
//! that runs this process, inherited by everything created in it. Nothing
//! is inherited from the directory above, so no group (`Users`,
//! `Authenticated Users`, `Everyone`) can open it.

use std::io;
use std::path::Path;

/// Creates `dir` and its parents, then makes `dir` itself private to the
/// account running this process. Refuses, with
/// [`io::ErrorKind::PermissionDenied`], a symbolic link in `dir`'s place
/// and, on Unix, a directory that another account owns.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    restrict(dir)
}

fn refused(dir: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: {why}", dir.display()),
    )
}

/// Opens `dir` itself, never what a link there points to, checks that this
/// account owns it, and sets its mode on that same open directory: nothing
/// can be put in its place between the check and the change.
#[cfg(unix)]
fn restrict(dir: &Path) -> io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(dir, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            return Err(refused(dir, "a symbolic link, not a directory"));
        }
        Err(e) => return Err(e.into()),
    };
    let stat = rustix::fs::fstat(&fd)?;
    if stat.st_uid != rustix::process::geteuid().as_raw() {
        return Err(refused(dir, "another account owns it"));
    }
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))?;
    Ok(())
}

#[cfg(windows)]
fn restrict(dir: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(refused(dir, "a symbolic link, not a directory"));
    }
    windows::restrict(dir)
}

#[cfg(not(any(unix, windows)))]
fn restrict(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// The calls into the Windows security API, this crate's only `unsafe`
/// code besides the shared-memory region.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
        SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        PSID, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// A handle closed on drop.
    struct Owned(HANDLE);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by this process and is closed
            // once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Memory the security API allocated, freed on drop.
    struct Local(*mut core::ffi::c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from the API with `LocalAlloc`
                // and is freed once.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn win32(code: u32) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    /// The account running this process: its `TOKEN_USER`, which holds its
    /// security identifier.
    pub(super) struct User {
        /// Eight-byte words, so the structure at the start is aligned.
        buf: Vec<u64>,
    }

    impl User {
        pub(super) fn current() -> io::Result<Self> {
            let mut token: HANDLE = null_mut();
            // SAFETY: the process pseudo-handle needs no closing; `token`
            // receives a handle that `Owned` closes.
            check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
            let token = Owned(token);
            let mut len = 0u32;
            // SAFETY: a null buffer of length zero asks only for the length
            // needed, which the call writes to `len`; it fails by design.
            unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            // SAFETY: `buf` has at least `len` writable bytes.
            check(unsafe {
                GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len)
            })?;
            Ok(Self { buf })
        }

        pub(super) fn sid(&self) -> PSID {
            // SAFETY: the buffer holds the `TOKEN_USER` the call wrote, and
            // the identifier it points to lies within the same buffer.
            unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Replaces the access list of `path` with one entry: full control for
    /// this account, inherited by what is created in it, and protected
    /// from what the directory above would pass down.
    pub(super) fn restrict(path: &Path) -> io::Result<()> {
        let user = User::current()?;
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: user.sid().cast(),
            },
        };
        let mut acl: *mut ACL = null_mut();
        // SAFETY: one entry, no previous list; the call allocates the new
        // list, which `Local` frees.
        win32(unsafe { SetEntriesInAclW(1, &access, null(), &mut acl) })?;
        let acl = Local(acl.cast());
        let name = wide(path);
        // SAFETY: `name` ends in a zero; only the access list is set.
        win32(unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl.0.cast(),
                null(),
            )
        })
    }

    /// What the access list of `path` says: whether it is protected, and
    /// for each entry whether it allows access to this account.
    #[cfg(test)]
    pub(super) fn entries(path: &Path) -> io::Result<(bool, Vec<bool>)> {
        use windows_sys::Win32::Security::Authorization::GetNamedSecurityInfoW;
        use windows_sys::Win32::Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL_SIZE_INFORMATION, AclSizeInformation, EqualSid,
            GetAce, GetAclInformation, GetSecurityDescriptorControl, PSECURITY_DESCRIPTOR,
            SE_DACL_PROTECTED,
        };
        use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

        let user = User::current()?;
        let name = wide(path);
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the call allocates the descriptor, which `Local` frees;
        // `dacl` points into it.
        win32(unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        })?;
        let descriptor = Local(descriptor);
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: the descriptor is the one the call returned.
        check(unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) })?;
        let mut size = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: `size` is the structure the class asks for.
        check(unsafe {
            GetAclInformation(
                dacl,
                (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        })?;
        let mut mine = Vec::new();
        for i in 0..size.AceCount {
            let mut ace = null_mut();
            // SAFETY: `i` is below the list's count.
            check(unsafe { GetAce(dacl, i, &mut ace) })?;
            // SAFETY: every entry starts with a header; an allowing entry
            // is an `ACCESS_ALLOWED_ACE`, whose identifier starts at
            // `SidStart`.
            let allows_me = unsafe {
                let header = &*ace.cast::<ACE_HEADER>();
                u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE && {
                    let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                    let sid = (&raw const (*allowed).SidStart).cast_mut().cast();
                    EqualSid(sid, user.sid()) != 0
                }
            };
            mine.push(allows_me);
        }
        Ok((control & SE_DACL_PROTECTED != 0, mine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_directory_is_this_accounts_alone() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a").join("worker");
        create_private_dir(&dir).unwrap();
        assert!(dir.is_dir());
        // A file made in it afterwards is as private.
        let file = dir.join("peer.key");
        std::fs::write(&file, b"secret").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        #[cfg(windows)]
        {
            let (protected, entries) = windows::entries(&dir).unwrap();
            assert!(protected, "nothing is inherited from above");
            assert_eq!(entries, [true], "one entry, for this account");
            let (_, entries) = windows::entries(&file).unwrap();
            assert!(!entries.is_empty());
            assert!(entries.iter().all(|mine| *mine), "{entries:?}");
        }
        // Making it private again changes nothing.
        create_private_dir(&dir).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"secret");
    }
}
