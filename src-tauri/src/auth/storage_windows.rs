//! Create credential replacements with a DACL before writing secret material.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_SUCCESS, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Security::{
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
            SE_FILE_OBJECT,
        },
        SetSecurityDescriptorControl, DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
        SE_DACL_PROTECTED,
    },
    Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
        FILE_SHARE_DELETE, FILE_SHARE_READ, READ_CONTROL,
    },
};

struct Descriptor(*mut c_void);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // Both descriptor APIs allocate this buffer with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn destination_descriptor(path: &Path) -> io::Result<Descriptor> {
    let mut descriptor = Descriptor(null_mut());
    match OpenOptions::new().access_mode(READ_CONTROL).open(path) {
        Ok(file) => {
            // The live handle and output pointers are valid for each call.
            let mut info = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if info.nNumberOfLinks != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Switcher does not support hard-linked credential files",
                ));
            }
            let status = unsafe {
                GetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    &mut descriptor.0,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            // Prevent inherited entries in the containing directory from widening
            // access to the replacement relative to the prior credential file.
            if unsafe {
                SetSecurityDescriptorControl(descriptor.0, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // New files allow the owner (OW) and Local System (SY).
            let private_dacl: Vec<u16> = "D:P(A;;FA;;;OW)(A;;FA;;;SY)"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    private_dacl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor.0,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Err(error) => return Err(error),
    }
    Ok(descriptor)
}

pub(super) fn check_destination(path: &Path) -> io::Result<()> {
    destination_descriptor(path).map(drop)
}

pub(super) fn replacement(path: &Path) -> io::Result<tempfile::NamedTempFile> {
    let descriptor = destination_descriptor(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Credential file has no parent directory"))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    tempfile::Builder::new()
        .prefix(".credentials-")
        .suffix(".tmp")
        .make_in(parent, |path| {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // CREATE_NEW refuses a pre-existing path. The descriptor and UTF-16
            // name remain valid until CreateFileW returns.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_DELETE,
                    &attributes,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // This handle is newly created and now owned by File.
            Ok(unsafe { File::from_raw_handle(handle) })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{
        Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW,
        GetSecurityDescriptorControl,
    };

    fn protected_dacl(path: &Path) -> String {
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL)
            .open(path)
            .unwrap();
        let mut descriptor = Descriptor(null_mut());
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor.0,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) },
            0
        );
        assert_eq!(control & SE_DACL_PROTECTED, SE_DACL_PROTECTED);
        let mut text = null_mut();
        let mut length = 0;
        assert_ne!(
            unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor.0,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    &mut length,
                )
            },
            0
        );
        let text_buffer = Descriptor(text.cast());
        assert!(length > 0);
        let acl = unsafe { std::slice::from_raw_parts(text, length as usize) };
        let acl = String::from_utf16_lossy(acl)
            .trim_end_matches('\0')
            .to_owned();
        drop(text_buffer);
        acl
    }

    #[test]
    fn credentials_use_and_retain_a_protected_destination_acl() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.json");
        let write = |content| crate::auth::storage::write_credential_file(&path, content).unwrap();
        write(b"synthetic-before");
        let original = protected_dacl(&path);
        assert!(original.contains(";;;OW)"));
        assert!(original.contains(";;;SY)"));
        write(b"synthetic-after");
        assert_eq!(protected_dacl(&path), original);
    }
}
