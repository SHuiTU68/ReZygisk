use std::ffi::CString;
use std::os::raw::{c_int, c_void};

use crate::sys;

const TMP_PATH: &str = "/data/adb/rezygisk";

#[cfg(target_pointer_width = "64")]
const SOCKET_FILE_NAME: &str = "cp64.sock";
#[cfg(target_pointer_width = "32")]
const SOCKET_FILE_NAME: &str = "cp32.sock";

const ACTION_UPDATE_MOUNT_NAMESPACE: u8 = 7;

pub const MOUNT_NAMESPACE_CLEAN: u8 = 0;
pub const MOUNT_NAMESPACE_MOUNTED: u8 = 1;

pub fn rezygiskd_connect(retry: u8) -> c_int {
    let attempts = (retry as i32) + 1;
    let path = format!("{TMP_PATH}/{SOCKET_FILE_NAME}");

    let fd = unsafe { libc::socket(libc::PF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        sys::ploge("socket create");
        return -1;
    }

    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    let bytes = path.as_bytes();
    let max_len = addr.sun_path.len() - 1;
    let len = bytes.len().min(max_len);
    for (i, byte) in bytes[..len].iter().enumerate() {
        addr.sun_path[i] = *byte as _;
    }

    let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;

    for attempt in 0..attempts {
        let ret = unsafe {
            libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addr_len,
            )
        };

        if ret == 0 {
            return fd;
        }

        if attempt + 1 < attempts {
            sys::ploge("Retrying to connect to ReZygiskd, sleep 1s");
            unsafe { libc::sleep(1) };
        }
    }

    unsafe { libc::close(fd) };
    -1
}

fn rezygiskd_update_mns(mns_state: u8) -> Option<String> {
    let fd = rezygiskd_connect(1);
    if fd == -1 {
        sys::ploge("connection to ReZygiskd");
        return None;
    }

    let pid = unsafe { libc::getpid() } as u32;

    if sys::write_u8(fd, ACTION_UPDATE_MOUNT_NAMESPACE) != 1
        || sys::write_u32(fd, pid) != 4
        || sys::write_u8(fd, mns_state) != 1
    {
        sys::ploge("write update mount namespace");
        unsafe { libc::close(fd) };
        return None;
    }

    let Some(target_pid) = sys::read_u32(fd) else {
        sys::ploge("Failed to read target pid");
        unsafe { libc::close(fd) };
        return None;
    };

    let Some(target_fd) = sys::read_u32(fd) else {
        sys::ploge("Failed to read target fd");
        unsafe { libc::close(fd) };
        return None;
    };

    unsafe { libc::close(fd) };

    if target_fd == 0 {
        sys::loge("Failed to get target fd");
        return None;
    }

    Some(format!("/proc/{target_pid}/fd/{target_fd}"))
}

pub fn update_mnt_ns(mns_state: u8) -> bool {
    let Some(ns_path) = rezygiskd_update_mns(mns_state) else {
        sys::loge("Failed to update mount namespace");
        return false;
    };

    let cpath = CString::new(ns_path.clone()).unwrap_or_default();
    let updated_ns = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY) };
    if updated_ns == -1 {
        sys::loge(format!("Failed to open mount namespace [{ns_path}]"));
        return false;
    }

    let state_name = match mns_state {
        MOUNT_NAMESPACE_CLEAN => "clean",
        MOUNT_NAMESPACE_MOUNTED => "mounted",
        _ => "unknown",
    };

    sys::logd(format!(
        "set mount namespace to [{ns_path}] fd=[{updated_ns}]: {state_name}"
    ));

    let ret = unsafe { libc::setns(updated_ns, libc::CLONE_NEWNS) };
    unsafe { libc::close(updated_ns) };

    if ret == -1 {
        sys::loge(format!("Failed to set mount namespace [{ns_path}]"));
        return false;
    }

    true
}

pub fn switch_mount_namespace(pid: libc::pid_t) -> bool {
    let path = format!("/proc/{pid}/ns/mnt");
    let cpath = CString::new(path).unwrap_or_default();

    let nsfd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if nsfd == -1 {
        sys::ploge("switch_mount_namespace open nsfd");
        return false;
    }

    let ret = unsafe { libc::setns(nsfd, libc::CLONE_NEWNS) };
    unsafe { libc::close(nsfd) };

    if ret == -1 {
        sys::ploge("switch_mount_namespace setns nsfd");
        return false;
    }

    true
}

#[allow(dead_code)]
pub fn close_fd(fd: c_int) {
    unsafe {
        libc::close(fd as c_int);
    }
}

#[allow(dead_code)]
pub fn null_ptr() -> *mut c_void {
    std::ptr::null_mut()
}
