use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use crate::daemon::switch_mount_namespace;
use crate::sys;

const TMPFS_ROOT: &str = "/mnt/rzm";
const ITEMS_DIR: &str = "/mnt/rzm/items";
const TMPFS_MARKER: &str = "/mnt/rzm/.done";
const BOOT_MARKER: &str = "/data/adb/rezygisk/treat_wheel/mounts_done";
const LOCK_PATH: &str = "/data/adb/rezygisk/treat_wheel/mounts.lock";
const MAX_COPY_SIZE: u64 = 128 * 1024 * 1024;

const SYSTEM_TARGET_PREFIXES: &[&str] = &[
    "/system/",
    "/system_ext/",
    "/product/",
    "/vendor/",
    "/odm/",
    "/apex/",
    "/etc/",
    "/bin/",
    "/sbin/",
];

#[derive(Clone, Debug)]
struct MountEntry {
    root: String,
    target: String,
    source: String,
}

extern "C" {
    fn listxattr(path: *const c_char, list: *mut c_char, size: usize) -> isize;
    fn getxattr(
        path: *const c_char,
        name: *const c_char,
        value: *mut c_void,
        size: usize,
    ) -> isize;
    fn setxattr(
        path: *const c_char,
        name: *const c_char,
        value: *const c_void,
        size: usize,
        flags: c_int,
    ) -> c_int;
}

fn decode_mount_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let a = bytes[i + 1];
            let b = bytes[i + 2];
            let c = bytes[i + 3];
            if (b'0'..=b'7').contains(&a)
                && (b'0'..=b'7').contains(&b)
                && (b'0'..=b'7').contains(&c)
            {
                out.push(((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0'));
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn parse_mountinfo(path: &str) -> Option<Vec<MountEntry>> {
    let content = fs::read_to_string(path).ok()?;
    let mut entries = Vec::new();

    for line in content.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        if fields.len() < 10 {
            continue;
        }

        let Some(dash_offset) = fields.iter().skip(6).position(|&field| field == "-") else {
            continue;
        };
        let dash = 6 + dash_offset;
        let (Some(source), Some(_)) = (fields.get(dash + 2), fields.get(dash + 1)) else {
            continue;
        };

        entries.push(MountEntry {
            root: decode_mount_path(fields[3]),
            target: decode_mount_path(fields[4]),
            source: decode_mount_path(source),
        });
    }

    Some(entries)
}

fn path_is_within(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

fn has_root_marker(root: &str, source: &str) -> bool {
    let source_lower = source.to_ascii_lowercase();

    matches!(
        source_lower.as_str(),
        "magisk" | "ksu" | "kernelsu" | "zygisk" | "apatch" | "magic_mount"
    ) || path_is_within(root, "/data/adb")
        || path_is_within(root, "/adb/modules")
        || path_is_within(root, "/.magisk")
        || path_is_within(root, "/sbin/.magisk")
        || path_is_within(root, "/dev/.magisk")
        || path_is_within(root, "/debug_ramdisk/.magisk")
        || path_is_within(root, "/.magic_mount")
}

fn is_system_target(target: &str) -> bool {
    SYSTEM_TARGET_PREFIXES
        .iter()
        .any(|prefix| target.starts_with(prefix))
}

unsafe fn copy_xattrs(src: &CString, dst: &CString) {
    let size = listxattr(src.as_ptr(), std::ptr::null_mut(), 0);
    if size <= 0 {
        return;
    }

    let mut list = vec![0u8; size as usize];
    let got = listxattr(src.as_ptr(), list.as_mut_ptr() as *mut c_char, list.len());
    if got <= 0 {
        return;
    }

    let mut start = 0usize;
    let got = got as usize;
    while start < got {
        let end = list[start..]
            .iter()
            .position(|&byte| byte == 0)
            .map(|offset| start + offset)
            .unwrap_or(got);
        if end > start {
            if let Ok(name) = CString::new(&list[start..end]) {
                let value_size = getxattr(src.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0);
                if value_size > 0 {
                    let mut value = vec![0u8; value_size as usize];
                    let value_len = getxattr(
                        src.as_ptr(),
                        name.as_ptr(),
                        value.as_mut_ptr() as *mut c_void,
                        value.len(),
                    );
                    if value_len >= 0
                        && setxattr(
                            dst.as_ptr(),
                            name.as_ptr(),
                            value.as_ptr() as *const c_void,
                            value_len as usize,
                            0,
                        ) == -1
                    {
                        sys::logw(format!(
                            "RM: setxattr {} on {} failed: {}",
                            name.to_string_lossy(),
                            dst.to_string_lossy(),
                            sys::strerror(sys::errno())
                        ));
                    }
                }
            }
        }
        start = end + 1;
    }
}

fn mount_tmpfs() -> bool {
    let _ = fs::create_dir_all(TMPFS_ROOT);

    let Some(target) = CString::new(TMPFS_ROOT).ok() else {
        return false;
    };
    let Some(fstype) = CString::new("tmpfs").ok() else {
        return false;
    };

    let flags = libc::MS_NOSUID | libc::MS_NODEV;
    let contexts = [
        Some("mode=0700,context=u:object_r:system_file:s0"),
        Some("mode=0700"),
        None,
    ];

    for opts in contexts {
        let opts_c = opts.and_then(|value| CString::new(value).ok());
        let data = opts_c
            .as_ref()
            .map(|value| value.as_ptr() as *const c_void)
            .unwrap_or(std::ptr::null());
        if unsafe {
            libc::mount(
                fstype.as_ptr(),
                target.as_ptr(),
                fstype.as_ptr(),
                flags,
                data,
            )
        } == 0
        {
            let _ = fs::create_dir_all(ITEMS_DIR);
            return true;
        }
    }

    sys::loge(format!(
        "RM: failed to mount tmpfs at {TMPFS_ROOT}: {}",
        sys::strerror(sys::errno())
    ));
    false
}

fn sanitize_entry(entry: &MountEntry, index: usize) -> bool {
    let target_path = Path::new(&entry.target);

    let meta = match fs::metadata(target_path) {
        Ok(meta) => meta,
        Err(err) => {
            sys::logd(format!("RM: stat {} failed: {err}", entry.target));
            return false;
        }
    };

    if !meta.is_file() || meta.len() > MAX_COPY_SIZE {
        return false;
    }

    let base_name = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("item");
    let safe_name: String = base_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let dst = format!("{ITEMS_DIR}/{index}_{safe_name}");

    let _ = fs::remove_file(&dst);
    if let Err(err) = fs::copy(target_path, &dst) {
        sys::logw(format!(
            "RM: copy {} to {dst} failed: {err}",
            entry.target
        ));
        return false;
    }

    let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(meta.mode() & 0o7777));

    let (Ok(src_c), Ok(dst_c), Ok(target_c)) = (
        CString::new(entry.target.as_str()),
        CString::new(dst.as_str()),
        CString::new(entry.target.as_str()),
    ) else {
        return false;
    };

    unsafe {
        if libc::chown(dst_c.as_ptr(), meta.uid(), meta.gid()) == -1 {
            sys::logd(format!(
                "RM: chown {dst} failed: {}",
                sys::strerror(sys::errno())
            ));
        }
        copy_xattrs(&src_c, &dst_c);
    }

    if unsafe { libc::umount2(target_c.as_ptr(), libc::MNT_DETACH) } == -1 {
        sys::logw(format!(
            "RM: umount {} failed: {}",
            entry.target,
            sys::strerror(sys::errno())
        ));
        return false;
    }

    if unsafe {
        libc::mount(
            dst_c.as_ptr(),
            target_c.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    } == -1
    {
        sys::loge(format!(
            "RM: bind {} over {} failed: {}",
            dst,
            entry.target,
            sys::strerror(sys::errno())
        ));
        return false;
    }

    if unsafe {
        libc::mount(
            std::ptr::null(),
            target_c.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
            std::ptr::null(),
        )
    } == -1
    {
        sys::logw(format!(
            "RM: remount {} read-only failed: {}",
            entry.target,
            sys::strerror(sys::errno())
        ));
    }

    sys::logi(format!(
        "RM: sanitized root mount {} ({} -> tmpfs {})",
        entry.target, entry.root, dst
    ));
    true
}

fn sanitize_current_namespace() -> bool {
    if Path::new(TMPFS_MARKER).exists() {
        return true;
    }

    if !mount_tmpfs() {
        return false;
    }

    let Some(entries) = parse_mountinfo("/proc/self/mountinfo") else {
        return false;
    };

    let mut changed = 0usize;
    for entry in &entries {
        if !is_system_target(&entry.target)
            || entry.target.starts_with(TMPFS_ROOT)
            || !has_root_marker(&entry.root, &entry.source)
        {
            continue;
        }

        if sanitize_entry(entry, changed) {
            changed += 1;
        }
    }

    let _ = fs::write(TMPFS_MARKER, "1");
    sys::logi(format!("RM: sanitized {changed} root mount(s) in namespace"));
    true
}

fn same_mount_namespace(pid: libc::pid_t) -> bool {
    let Ok(self_meta) = fs::metadata("/proc/self/ns/mnt") else {
        return false;
    };
    let Ok(pid_meta) = fs::metadata(format!("/proc/{pid}/ns/mnt")) else {
        return false;
    };
    self_meta.ino() == pid_meta.ino() && self_meta.dev() == pid_meta.dev()
}

fn sanitize_namespace_of(pid: libc::pid_t) -> bool {
    let child = sys::fork_like();
    if child == -1 {
        sys::ploge("RM: fork");
        return false;
    }

    if child == 0 {
        let switched = same_mount_namespace(pid) || switch_mount_namespace(pid);
        let ok = switched && sanitize_current_namespace();
        unsafe { libc::_exit(if ok { 0 } else { 1 }) };
    }

    let mut status = 0;
    unsafe {
        libc::waitpid(child, &mut status, 0);
    }
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
}

fn find_zygote_next_pids() -> Vec<libc::pid_t> {
    let mut pids = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else {
        return pids;
    };

    for entry in dir.flatten() {
        let Some(name) = entry.file_name().to_str().map(|s| s.to_owned()) else {
            continue;
        };
        let Ok(pid) = name.parse::<libc::pid_t>() else {
            continue;
        };

        let mut matched = false;
        if let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) {
            matched = String::from_utf8_lossy(&cmdline).contains("zygote_next");
        }
        if !matched {
            if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
                matched = comm.contains("zygote_next");
            }
        }
        if matched {
            pids.push(pid);
        }
    }

    pids
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn already_sanitized() -> bool {
    let current = boot_id();
    !current.is_empty()
        && fs::read_to_string(BOOT_MARKER)
            .map(|saved| saved.trim() == current)
            .unwrap_or(false)
}

fn mark_sanitized() {
    let _ = fs::write(BOOT_MARKER, boot_id());
}

pub fn sanitize_root_mounts() {
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(LOCK_PATH)
        .ok();

    if let Some(file) = lock.as_ref() {
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_EX);
        }
    }

    if already_sanitized() {
        return;
    }

    let mut pids = vec![1 as libc::pid_t];
    pids.extend(find_zygote_next_pids());
    pids.sort_unstable();
    pids.dedup();

    let mut sanitized = false;
    for pid in pids {
        if sanitize_namespace_of(pid) {
            sanitized = true;
        }
    }

    if sanitized {
        mark_sanitized();
    }
}
