use std::ffi::{CStr, CString};
use std::io::Error;
use std::os::raw::{c_char, c_int, c_void};

use libc::{c_ulong, c_ushort};

extern "C" {
    fn __android_log_print(prio: c_int, tag: *const c_char, fmt: *const c_char, ...) -> c_int;
    fn getprogname() -> *const c_char;
    fn setmntent(filename: *const c_char, ty: *const c_char) -> *mut c_void;
    fn getmntent(stream: *mut c_void) -> *mut c_void;
    fn endmntent(stream: *mut c_void) -> c_int;
    fn mremap(
        old_address: *mut c_void,
        old_size: usize,
        new_size: usize,
        flags: c_int,
        ...
    ) -> *mut c_void;
}

const ANDROID_LOG_DEBUG: c_int = 3;
const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_WARN: c_int = 5;
const ANDROID_LOG_ERROR: c_int = 6;
const ANDROID_LOG_FATAL: c_int = 7;

fn log_enabled() -> bool {
    cfg!(debug_assertions)
}

fn log_raw(prio: c_int, message: &str) {
    if !log_enabled() {
        return;
    }

    let tag = b"TreatWheel\0";
    let fmt = b"%s\0";
    let msg = CString::new(message.replace('\0', " ")).unwrap_or_default();

    unsafe {
        __android_log_print(
            prio,
            tag.as_ptr() as *const c_char,
            fmt.as_ptr() as *const c_char,
            msg.as_ptr(),
        );
    }
}

pub fn logd(message: impl AsRef<str>) {
    log_raw(ANDROID_LOG_DEBUG, message.as_ref());
}

pub fn logi(message: impl AsRef<str>) {
    log_raw(ANDROID_LOG_INFO, message.as_ref());
}

pub fn logw(message: impl AsRef<str>) {
    log_raw(ANDROID_LOG_WARN, message.as_ref());
}

pub fn loge(message: impl AsRef<str>) {
    log_raw(ANDROID_LOG_ERROR, message.as_ref());
}

pub fn logf(message: impl AsRef<str>) {
    log_raw(ANDROID_LOG_FATAL, message.as_ref());
}

pub fn errno() -> c_int {
    Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn strerror(err: c_int) -> String {
    unsafe {
        let ptr = libc::strerror(err);
        if ptr.is_null() {
            format!("errno {err}")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

pub fn ploge(what: &str) {
    let err = errno();
    loge(format!("{what}: {} ({err})", strerror(err)));
}

pub fn progname() -> String {
    unsafe {
        let ptr = getprogname();
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

pub fn write_loop(fd: c_int, mut buf: &[u8]) -> isize {
    let mut written = 0isize;

    while !buf.is_empty() {
        let ret = unsafe { libc::write(fd, buf.as_ptr() as *const c_void, buf.len()) };

        if ret < 0 {
            let err = errno();
            if err == libc::EINTR || err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                continue;
            }

            return -1;
        }

        if ret == 0 {
            break;
        }

        let n = ret as usize;
        written += ret;
        buf = &buf[n..];
    }

    written
}

pub fn read_loop(fd: c_int, buf: &mut [u8]) -> isize {
    let mut offset = 0usize;

    while offset < buf.len() {
        let ret = unsafe {
            libc::read(
                fd,
                buf.as_mut_ptr().add(offset) as *mut c_void,
                buf.len() - offset,
            )
        };

        if ret < 0 {
            let err = errno();
            if err == libc::EINTR || err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                continue;
            }

            return -1;
        }

        if ret == 0 {
            break;
        }

        offset += ret as usize;
    }

    offset as isize
}

pub fn write_u8(fd: c_int, value: u8) -> isize {
    write_loop(fd, &[value])
}

pub fn write_u32(fd: c_int, value: u32) -> isize {
    write_loop(fd, &value.to_ne_bytes())
}

pub fn write_i32(fd: c_int, value: i32) -> isize {
    write_loop(fd, &value.to_ne_bytes())
}

pub fn write_usize(fd: c_int, value: usize) -> isize {
    write_loop(fd, &value.to_ne_bytes())
}

pub fn read_u8(fd: c_int) -> Option<u8> {
    let mut buf = [0u8; 1];
    if read_loop(fd, &mut buf) == 1 {
        Some(buf[0])
    } else {
        None
    }
}

pub fn read_u32(fd: c_int) -> Option<u32> {
    let mut buf = [0u8; 4];
    if read_loop(fd, &mut buf) == 4 {
        Some(u32::from_ne_bytes(buf))
    } else {
        None
    }
}

pub fn read_usize(fd: c_int) -> Option<usize> {
    let mut buf = [0u8; std::mem::size_of::<usize>()];
    if read_loop(fd, &mut buf) == buf.len() as isize {
        Some(usize::from_ne_bytes(buf))
    } else {
        None
    }
}

fn cmsg_align(len: usize) -> usize {
    let align = std::mem::size_of::<usize>();
    (len + align - 1) & !(align - 1)
}

pub fn write_fd(fd: c_int, sendfd: c_int) -> isize {
    let mut control = [0u8; 64];
    let mut data = [0u8; 1];

    let cmsg_len = cmsg_align(std::mem::size_of::<libc::cmsghdr>()) + std::mem::size_of::<c_int>();
    let controllen = cmsg_align(cmsg_len);

    unsafe {
        let cmsg = control.as_mut_ptr() as *mut libc::cmsghdr;
        (*cmsg).cmsg_len = cmsg_len as _;
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;

        let data_ptr = control
            .as_mut_ptr()
            .add(cmsg_align(std::mem::size_of::<libc::cmsghdr>()));
        std::ptr::copy_nonoverlapping(
            &sendfd as *const c_int as *const u8,
            data_ptr,
            std::mem::size_of::<c_int>(),
        );

        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr() as *mut c_void,
            iov_len: data.len(),
        };

        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut c_void;
        msg.msg_controllen = controllen as _;

        let ret = libc::sendmsg(fd, &msg, 0);
        if ret < 0 {
            ploge("sendmsg");
            return -1;
        }

        ret as isize
    }
}

pub fn read_fd(fd: c_int) -> c_int {
    let mut control = [0u8; 64];
    let mut data = [0u8; 1];

    unsafe {
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr() as *mut c_void,
            iov_len: data.len(),
        };

        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut c_void;
        msg.msg_controllen = control.len() as _;

        let ret = libc::recvmsg(fd, &mut msg, libc::MSG_WAITALL);
        if ret < 0 {
            ploge("recvmsg");
            return -1;
        }

        if msg.msg_controllen < std::mem::size_of::<libc::cmsghdr>() as _ {
            loge("CMSG_FIRSTHDR failed: no control message");
            return -1;
        }

        let cmsg = control.as_ptr() as *const libc::cmsghdr;
        if (*cmsg).cmsg_level != libc::SOL_SOCKET || (*cmsg).cmsg_type != libc::SCM_RIGHTS {
            loge("read_fd: unexpected control message");
            return -1;
        }

        let data_ptr = control
            .as_ptr()
            .add(cmsg_align(std::mem::size_of::<libc::cmsghdr>()));
        let mut sendfd: c_int = -1;
        std::ptr::copy_nonoverlapping(
            data_ptr,
            &mut sendfd as *mut c_int as *mut u8,
            std::mem::size_of::<c_int>(),
        );

        sendfd
    }
}

pub fn mono_sec_now() -> i64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0;
    }

    ts.tv_sec as i64
}

pub fn fork_like() -> libc::pid_t {
    unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD as c_ulong, 0usize) as libc::pid_t }
}

pub fn page_size() -> usize {
    let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if v <= 0 {
        4096
    } else {
        v as usize
    }
}

pub fn cstring(value: &str) -> CString {
    CString::new(value).unwrap_or_else(|_| CString::new("").unwrap())
}

pub fn makedev(major: u32, minor: u32) -> u64 {
    (((major as u64) & 0xfffff000) << 32)
        | (((major as u64) & 0xfff) << 8)
        | (((minor as u64) & 0xffffff00) << 12)
        | ((minor as u64) & 0xff)
}

pub unsafe fn bionic_mntent_buffer(stream: *mut c_void) -> Option<usize> {
    let mut last = std::ptr::null_mut::<c_void>();
    loop {
        let entry = getmntent(stream);
        if entry.is_null() {
            break;
        }
        last = entry;
    }

    if last.is_null() {
        return None;
    }

    /* INFO: bionic's mnt_fsname points to the start of the static line buffer. */
    Some(*(last as *const usize))
}

pub unsafe fn open_mntent(path: &str) -> *mut c_void {
    let path = cstring(path);
    let mode = cstring("r");
    setmntent(path.as_ptr(), mode.as_ptr())
}

pub unsafe fn close_mntent(stream: *mut c_void) {
    if !stream.is_null() {
        endmntent(stream);
    }
}

pub fn mremap_fixed(
    old_address: *mut c_void,
    old_size: usize,
    new_size: usize,
    flags: c_int,
    new_address: *mut c_void,
) -> *mut c_void {
    unsafe { mremap(old_address, old_size, new_size, flags, new_address) }
}

pub fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

#[allow(dead_code)]
#[cfg(any(target_os = "android", target_os = "linux"))]
pub type ElfHalf = c_ushort;
