use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use crate::StorageError;

static ATOMIC_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn write_lock() -> &'static Mutex<()> {
    ATOMIC_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

fn atomic_write_inner(path: &Path, bytes: &[u8], restricted: bool) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| StorageError::InvalidPath(path.display().to_string()))?;
    let tmp_path = parent.join(format!("{file_name}.tmp.{}", std::process::id()));

    let _guard = write_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let write_res: Result<(), StorageError> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);

        #[cfg(unix)]
        if restricted {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        {
            let mut f = opts.open(&tmp_path)?;
            f.write_all(bytes)?;
            f.flush()?;
            f.sync_all()?;
        }

        if restricted {
            set_restricted_permissions(&tmp_path)?;
        }

        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_res
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    atomic_write_inner(path, bytes, false)
}

pub fn atomic_write_restricted(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    atomic_write_inner(path, bytes, true)
}

pub fn set_restricted_permissions(path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        win32_acl::set_user_only_dacl(path)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

pub fn verify_restricted_permissions(path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(StorageError::InsecurePermissions {
                path: path.to_path_buf(),
                detail: format!("expected mode 0600, got {mode:04o}"),
            });
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        win32_acl::verify_user_only_dacl(path)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(windows)]
mod win32_acl {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, HANDLE, HLOCAL,
        LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, GetNamedSecurityInfoW, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
        SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid,
        GetSecurityDescriptorControl, GetTokenInformation, IsValidSid, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::StorageError;

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalFreeGuard(*mut c_void);

    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    fn to_wide_nul(path: &Path) -> Result<Vec<u16>, StorageError> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() || wide.contains(&0) {
            return Err(StorageError::InvalidPath(path.display().to_string()));
        }
        wide.push(0);
        Ok(wide)
    }

    fn current_user_sid() -> Result<Vec<u32>, StorageError> {
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "OpenProcessToken",
            });
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        let _ = unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
        let err = unsafe { GetLastError() };
        if err != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(StorageError::WindowsSecurity {
                code: err,
                context: "GetTokenInformation(size)",
            });
        }

        // 8-byte aligned backing buffer for TOKEN_USER
        let u64_len = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let mut buf = vec![0u64; u64_len];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "GetTokenInformation(data)",
            });
        }

        let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        let psid: PSID = token_user.User.Sid;
        if psid.is_null() || unsafe { IsValidSid(psid) } == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "IsValidSid",
            });
        }

        let sid_bytes = unsafe { GetLengthSid(psid) } as usize;
        if sid_bytes == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "GetLengthSid",
            });
        }

        let words = sid_bytes.div_ceil(std::mem::size_of::<u32>());
        let mut sid_copy = vec![0u32; words];
        unsafe {
            std::ptr::copy_nonoverlapping(
                psid.cast::<u8>(),
                sid_copy.as_mut_ptr().cast(),
                sid_bytes,
            );
        }
        Ok(sid_copy)
    }

    pub(super) fn set_user_only_dacl(path: &Path) -> Result<(), StorageError> {
        let mut sid = current_user_sid()?;
        let mut wide = to_wide_nul(path)?;

        let ea = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid.as_mut_ptr().cast(),
            },
        };

        let mut new_dacl: *mut ACL = null_mut();
        let rc = unsafe { SetEntriesInAclW(1, &ea, null(), &mut new_dacl) };
        if rc != ERROR_SUCCESS || new_dacl.is_null() {
            return Err(StorageError::WindowsSecurity {
                code: rc,
                context: "SetEntriesInAclW",
            });
        }
        let _dacl_guard = LocalFreeGuard(new_dacl.cast());

        let rc = unsafe {
            SetNamedSecurityInfoW(
                wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_dacl,
                null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(StorageError::WindowsSecurity {
                code: rc,
                context: "SetNamedSecurityInfoW",
            });
        }

        Ok(())
    }

    pub(super) fn verify_user_only_dacl(path: &Path) -> Result<(), StorageError> {
        let mut sid = current_user_sid()?;
        let user_psid: PSID = sid.as_mut_ptr().cast();
        let wide = to_wide_nul(path)?;

        let mut p_dacl: *mut ACL = null_mut();
        let mut p_sd: PSECURITY_DESCRIPTOR = null_mut();
        let rc = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut p_dacl,
                null_mut(),
                &mut p_sd,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(StorageError::WindowsSecurity {
                code: rc,
                context: "GetNamedSecurityInfoW",
            });
        }
        let _sd_guard = LocalFreeGuard(p_sd);

        if p_dacl.is_null() {
            return Err(StorageError::InsecurePermissions {
                path: path.to_path_buf(),
                detail: "file has a NULL DACL (grants everyone full access)".to_string(),
            });
        }

        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        let ok = unsafe { GetSecurityDescriptorControl(p_sd, &mut control, &mut revision) };
        if ok == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "GetSecurityDescriptorControl",
            });
        }
        if (control & SE_DACL_PROTECTED) == 0 {
            return Err(StorageError::InsecurePermissions {
                path: path.to_path_buf(),
                detail: "DACL is not protected against inherited permissions".to_string(),
            });
        }

        let mut size_info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        let ok = unsafe {
            GetAclInformation(
                p_dacl,
                (&raw mut size_info).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(StorageError::WindowsSecurity {
                code: unsafe { GetLastError() },
                context: "GetAclInformation",
            });
        }

        if size_info.AceCount == 0 {
            return Err(StorageError::InsecurePermissions {
                path: path.to_path_buf(),
                detail: "DACL contains zero ACEs".to_string(),
            });
        }

        for idx in 0..size_info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            let ok = unsafe { GetAce(p_dacl, idx, &mut ace_ptr) };
            if ok == 0 || ace_ptr.is_null() {
                return Err(StorageError::WindowsSecurity {
                    code: unsafe { GetLastError() },
                    context: "GetAce",
                });
            }

            let header = unsafe { &*(ace_ptr.cast::<ACE_HEADER>()) };
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE as u8 {
                return Err(StorageError::InsecurePermissions {
                    path: path.to_path_buf(),
                    detail: format!("unexpected ACE type {}", header.AceType),
                });
            }

            let allowed = unsafe { &*(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
            let ace_sid: PSID = (&raw const allowed.SidStart).cast_mut().cast();
            if unsafe { EqualSid(ace_sid, user_psid) } == 0 {
                return Err(StorageError::InsecurePermissions {
                    path: path.to_path_buf(),
                    detail: "DACL grants access to a SID other than the current user".to_string(),
                });
            }
        }

        Ok(())
    }
}
