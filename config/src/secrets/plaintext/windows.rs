//! Private DACLs are supplied at creation so staging bytes are private from the first
//! write. Check the owner and access rules on existing handles before using their data.
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: constructed only from successful Win32 calls that require LocalFree.
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    Ok(name)
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn with_user<T>(action: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    // SAFETY: the token handle is uniquely owned. TokenUser writes a TOKEN_USER followed
    // by its SID in this pointer-aligned buffer; action cannot retain a borrowed SID.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut buf = [0usize; 64];
        let mut used = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut used,
        ))?;
        action((*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid)
    }
}
fn private_attributes<T>(
    action: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    with_user(|sid| {
        // SAFETY: the descriptor borrows the live SID and ACL only during the creation
        // call. All pointers referenced by the initialized descriptor outlive action.
        unsafe {
            let rule = EXPLICIT_ACCESS_W {
                grfAccessPermissions: FILE_ALL_ACCESS,
                grfAccessMode: SET_ACCESS,
                grfInheritance: OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_USER,
                    ptstrName: sid.cast(),
                },
            };
            let mut acl = null_mut();
            status(SetEntriesInAclW(1, &rule, null(), &mut acl))?;
            let _allocation = Local(acl.cast());
            let mut descriptor = std::mem::MaybeUninit::<SECURITY_DESCRIPTOR>::uninit();
            let sd = descriptor.as_mut_ptr().cast();
            check(InitializeSecurityDescriptor(
                sd,
                SECURITY_DESCRIPTOR_REVISION,
            ))?;
            check(SetSecurityDescriptorOwner(sd, sid, 0))?;
            check(SetSecurityDescriptorDacl(sd, 1, acl, 0))?;
            check(SetSecurityDescriptorControl(
                sd,
                SE_DACL_PROTECTED,
                SE_DACL_PROTECTED,
            ))?;
            action(&SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            })
        }
    })
}
pub(super) fn create_dir(path: &Path) -> io::Result<()> {
    let name = wide(path)?;
    private_attributes(|attrs| {
        // SAFETY: name is terminated and attrs lives for this call.
        check(unsafe { CreateDirectoryW(name.as_ptr(), attrs) })
    })
}
pub(super) fn create_file(path: &Path) -> io::Result<File> {
    let name = wide(path)?;
    private_attributes(|attrs| {
        // SAFETY: CREATE_NEW cannot open an existing link. File takes the returned handle.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE | READ_CONTROL,
                0,
                attrs,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_handle(handle) })
        }
    })
}
pub(super) fn inspect_path(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    inspect_handle(&file)
}
pub(super) fn inspect_handle(file: &File) -> io::Result<()> {
    with_user(|sid| {
        // SAFETY: GetSecurityInfo returns one owned descriptor. The owner, ACL and ACEs
        // point inside it. Inspect the ACE header before interpreting its variable body.
        unsafe {
            let mut owner = null_mut();
            let mut acl = null_mut();
            let mut sd = null_mut();
            status(GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd,
            ))?;
            let _allocation = Local(sd);
            if owner.is_null() || EqualSid(owner, sid) == 0 || acl.is_null() || (*acl).AceCount == 0
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            for index in 0..(*acl).AceCount {
                let mut ace = null_mut();
                check(GetAce(acl, index.into(), &mut ace))?;
                if (*ace.cast::<ACE_HEADER>()).AceType as u32 != ACCESS_ALLOWED_ACE_TYPE {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                let trustee = std::ptr::addr_of_mut!((*allowed).SidStart).cast();
                if EqualSid(trustee, sid) == 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            Ok(())
        }
    })
}
pub(super) fn publish(tmp: &Path, dest: &Path) -> io::Result<()> {
    let tmp = wide(tmp)?;
    let dest = wide(dest)?;
    // SAFETY: both paths are terminated and live through the call.
    check(unsafe { MoveFileExW(tmp.as_ptr(), dest.as_ptr(), MOVEFILE_WRITE_THROUGH) })
}
