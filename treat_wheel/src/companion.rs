use std::ffi::CString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::raw::c_int;

use crate::daemon::switch_mount_namespace;
use crate::maps::parse_mountinfo_targets;
use crate::state::{ModuleState, STATE_PATH, STATUS_PATH};
use crate::sys;

const DAEMON_CHECK_IGNORING: i32 = 0;
const DAEMON_CHECK_FONTS: i32 = 1;
const DAEMON_CHECK_POINT: i32 = 2;
const DAEMON_GET_MNT_STRING: i32 = 3;
const DAEMON_GET_RVX_MOUNTS: i32 = 4;
const DAEMON_GOODBYE: i32 = 5;

const MODULE_STATUS_INJECTED: i32 = 0;
const MODULE_STATUS_MIDPERFORMING: i32 = 1;
const MODULE_STATUS_HIDING: i32 = 2;

const RVX_PREFIX: &str = "/data/app/~~XXXXXXXXXXXXXXXXXXXXXX==/";

struct ProcessState {
    performed_hiding: bool,
    pid: u32,
    opened_at: i64,
}

pub struct CompanionState {
    has_crashed: bool,
    mnt_string: [u8; 1024],
    mnt_line: usize,
    mnt_zygote_pid: i32,
    rvx_mounts: Vec<String>,
    has_rvx_checked: bool,
    tw_rvx_modules_size: usize,
    process_states: Vec<ProcessState>,
}

impl CompanionState {
    fn new() -> Self {
        Self {
            has_crashed: false,
            mnt_string: [0u8; 1024],
            mnt_line: 0,
            mnt_zygote_pid: 0,
            rvx_mounts: Vec::new(),
            has_rvx_checked: false,
            tw_rvx_modules_size: 0,
            process_states: Vec::new(),
        }
    }
}

pub fn zygisk_companion_entry(module_fd: c_int) {
    let mut state = CompanionState::new();

    loop {
        let mut op_bytes = [0u8; 4];
        let ret = sys::read_loop(module_fd, &mut op_bytes);
        if ret == 0 {
            break;
        }
        if ret < 0 {
            sys::ploge("Read operation");
            break;
        }
        if ret != 4 {
            break;
        }
        let op = i32::from_ne_bytes(op_bytes);

        match op {
            DAEMON_CHECK_IGNORING => {
                let Some(loaded) = ModuleState::load(STATE_PATH) else {
                    sys::ploge("Open state file");
                    break;
                };
                sys::logi(format!(
                    "Found ignoring state: {}",
                    loaded.is_ignoring as u8
                ));
                if !loaded.is_ignoring {
                    crate::mounts::sanitize_root_mounts();
                }
                let bytes = loaded.to_bytes();
                if sys::write_loop(module_fd, &bytes) != bytes.len() as isize {
                    break;
                }
            }
            DAEMON_CHECK_FONTS => {
                if !handle_fonts(module_fd) {
                    break;
                }
            }
            DAEMON_CHECK_POINT => {
                if !handle_checkpoint(module_fd, &mut state) {
                    break;
                }
            }
            DAEMON_GET_MNT_STRING => {
                if !handle_mnt_string(module_fd, &mut state) {
                    break;
                }
            }
            DAEMON_GET_RVX_MOUNTS => {
                if !handle_rvx_mounts(module_fd, &mut state) {
                    break;
                }
            }
            DAEMON_GOODBYE => {
                sys::logi("Received goodbye operation, exiting companion.");
                break;
            }
            _ => {}
        }
    }

    unsafe { libc::close(module_fd) };
}

fn handle_fonts(module_fd: c_int) -> bool {
    let modules_dir = match std::fs::read_dir("/data/adb/modules") {
        Ok(dir) => dir,
        Err(_) => {
            sys::ploge("Open /data/adb/modules");
            let _ = sys::write_u8(module_fd, 0);
            return false;
        }
    };

    let mut fonts_fds: Vec<c_int> = Vec::new();

    for entry in modules_dir.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "." || name == ".." {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path.join("disable").exists() {
            sys::logi(format!("Module {name} is disabled, skipping."));
            continue;
        }

        for subdir in ["system/fonts", "product/fonts"] {
            let fonts_path = path.join(subdir);
            let Ok(fonts_dir) = std::fs::read_dir(&fonts_path) else {
                continue;
            };

            for font_entry in fonts_dir.flatten() {
                let font_path = font_entry.path();
                let meta = match font_entry.metadata() {
                    Ok(meta) => meta,
                    Err(_) => continue,
                };
                if !meta.is_file() {
                    continue;
                }

                sys::logd(format!("Found font file: {}", font_path.display()));

                let cpath =
                    CString::new(font_path.to_string_lossy().as_bytes()).unwrap_or_default();
                let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
                if fd == -1 {
                    sys::ploge("Open font file");
                    continue;
                }

                fonts_fds.push(fd);
            }
        }
    }

    let fonts_length = fonts_fds.len();
    let ret_state = if fonts_length != 0 { 1u8 } else { 0u8 };
    if sys::write_u8(module_fd, ret_state) != 1 {
        return false;
    }

    if fonts_length == 0 {
        sys::logi("No fonts found, nothing to do.");
        return true;
    }

    sys::logi(format!("Found {fonts_length} fonts to be loaded."));

    if sys::write_usize(module_fd, fonts_length) == -1 {
        sys::ploge("Write fonts length");
        for fd in fonts_fds {
            unsafe { libc::close(fd) };
        }
        return false;
    }

    for fd in fonts_fds {
        if sys::write_fd(module_fd, fd) == -1 {
            sys::ploge("Write font fd");
        }
        unsafe { libc::close(fd) };
    }

    sys::logi("Finished sending fonts to be loaded.");
    true
}

fn write_status(content: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(STATUS_PATH)
    {
        let _ = file.write_all(content.as_bytes());
    } else {
        sys::ploge("Open status file");
    }
}

fn reset_status_to_hiding() {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(STATUS_PATH)
    {
        Ok(mut file) => {
            let mut current = String::new();
            let _ = file.read_to_string(&mut current);
            if current == "hiding\n" {
                sys::logd("Status is already hiding, nothing to do.");
                return;
            }
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.set_len(0);
            let _ = file.write_all(b"hiding\n");
        }
        Err(_) => sys::ploge("Open status file"),
    }
}

fn handle_checkpoint(module_fd: c_int, state: &mut CompanionState) -> bool {
    let Some(status) = sys::read_u32(module_fd).map(|v| v as i32) else {
        sys::ploge("Read status");
        return false;
    };

    let Some(ppid) = sys::read_u32(module_fd) else {
        sys::ploge("Read ppid");
        return false;
    };

    if state.has_crashed {
        sys::logw("Treat Wheel has crashed, refusing to set new state.");
        return true;
    }

    let now = sys::mono_sec_now();
    for proc_state in &state.process_states {
        if now - proc_state.opened_at > 30 && !proc_state.performed_hiding {
            sys::loge(format!(
                "Process {} has been opened for more than 30 seconds ({} seconds), assuming it has crashed.",
                proc_state.pid,
                now - proc_state.opened_at
            ));
            state.process_states.clear();
            state.has_crashed = true;
            break;
        }
    }

    if state.has_crashed {
        sys::loge("Treat Wheel has crashed, setting proper state.");
        state.process_states.clear();
        write_status("crashed\n");
        return true;
    }

    if status == MODULE_STATUS_HIDING {
        if let Some(index) = state.process_states.iter().position(|p| p.pid == ppid) {
            sys::logd(format!(
                "Found process now finalized in Treat Wheel execution with pid {ppid}, removing. Now, {} process being tracked.",
                state.process_states.len().saturating_sub(1)
            ));
            state.process_states.remove(index);
        }

        if state.process_states.is_empty() {
            sys::logd("No existing process states, resetting status to hiding.");
            reset_status_to_hiding();
        }
        return true;
    }

    if status == MODULE_STATUS_MIDPERFORMING {
        if let Some(proc_state) = state.process_states.iter_mut().find(|p| p.pid == ppid) {
            proc_state.performed_hiding = true;
            sys::logd(format!(
                "Updated state for process with pid {ppid} in Treat Wheel execution."
            ));
        }
        return true;
    }

    if status == MODULE_STATUS_INJECTED {
        state.process_states.push(ProcessState {
            performed_hiding: false,
            pid: ppid,
            opened_at: sys::mono_sec_now(),
        });
        sys::logd(format!(
            "Started now Treat Wheel execution for process with pid {ppid}. Now, {} processes are being tracked.",
            state.process_states.len()
        ));
    }

    true
}

fn handle_mnt_string(module_fd: c_int, state: &mut CompanionState) -> bool {
    let Some(zygote_pid) = sys::read_u32(module_fd).map(|v| v as i32) else {
        sys::ploge("Read zygote_pid");
        return false;
    };

    if state.mnt_string[0] == 0 || state.mnt_zygote_pid != zygote_pid {
        if sys::write_u8(module_fd, 0) != 1 {
            return false;
        }

        let Some(line) = sys::read_usize(module_fd) else {
            sys::ploge("Read mnt_line");
            return false;
        };
        state.mnt_line = line;

        if sys::read_loop(module_fd, &mut state.mnt_string) == -1 {
            sys::ploge("Read mnt_string");
            return false;
        }

        state.mnt_zygote_pid = zygote_pid;
        return true;
    }

    if sys::write_u8(module_fd, 1) != 1 {
        return false;
    }

    if sys::write_usize(module_fd, state.mnt_line) == -1 {
        sys::ploge("Write mnt_line");
        return false;
    }

    if sys::write_loop(module_fd, &state.mnt_string) == -1 {
        sys::ploge("Write mnt_string");
        return false;
    }

    true
}

fn read_rvx_config(path: &std::path::Path) -> Option<(String, bool)> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut module_type = String::new();
    let mut allow_umount = false;

    for line in content.lines() {
        if let Some(value) = line.strip_prefix("module_type=") {
            module_type = value.trim_end_matches('\n').to_string();
        } else if let Some(value) = line.strip_prefix("allow_umount=") {
            allow_umount = value.starts_with("true");
        }
    }

    Some((module_type, allow_umount))
}

fn handle_rvx_mounts(module_fd: c_int, state: &mut CompanionState) -> bool {
    let Some(ppid) = sys::read_u32(module_fd) else {
        sys::ploge("Read ppid");
        return false;
    };

    let Some(process_name_len) = sys::read_usize(module_fd) else {
        sys::ploge("Read process_name_len");
        return false;
    };

    let mut process_name_bytes = vec![0u8; process_name_len];
    if sys::read_loop(module_fd, &mut process_name_bytes) == -1 {
        sys::ploge("Read process_name");
        return false;
    }
    let process_name = String::from_utf8_lossy(&process_name_bytes).into_owned();

    if !state.has_rvx_checked {
        sys::logd("Getting ReVanced mounts for the first time.");

        if state.tw_rvx_modules_size == 0 {
            let modules_dir = match std::fs::read_dir("/data/adb/modules") {
                Ok(dir) => dir,
                Err(_) => {
                    sys::ploge("Open /data/adb/modules");
                    let _ = sys::write_u8(module_fd, 0);
                    return false;
                }
            };

            for entry in modules_dir.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "." || name == ".." {
                    continue;
                }
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                if path.join("disable").exists() {
                    sys::logi(format!("Module {name} is disabled, skipping."));
                    continue;
                }

                let config_path = path.join("tw_config");
                if !config_path.exists() {
                    sys::logd(format!("Module {name} has no tw_config, skipping."));
                    continue;
                }

                let Some((module_type, allow_umount)) = read_rvx_config(&config_path) else {
                    sys::ploge("Open tw_config");
                    let _ = sys::write_u8(module_fd, 0);
                    return false;
                };

                if (module_type == "revanced" || module_type == "morphe") && allow_umount {
                    state.tw_rvx_modules_size += 1;
                    sys::logd(format!(
                        "Module {name} is a {module_type} module with umount allowed."
                    ));
                }
            }
        }

        if state.tw_rvx_modules_size == 0 {
            sys::logd("No ReVanced modules with umount allowed found, skipping mountinfo parsing.");
            let _ = sys::write_u8(module_fd, 1);
            state.has_rvx_checked = true;
            return true;
        }

        let targets = parse_mountinfo_targets("/proc/self/mountinfo");
        let Some(targets) = targets else {
            sys::ploge("Parse mountinfo");
            let _ = sys::write_u8(module_fd, 0);
            return false;
        };

        sys::logd(format!("Parsed {} mounts", targets.len()));

        for target in targets {
            if target.starts_with("/data/app/") {
                sys::logd(format!("Found ReVanced mount at {target}"));
                state.rvx_mounts.push(target);
            }
        }

        sys::logd(format!("Found {} ReVanced mounts", state.rvx_mounts.len()));

        if state.rvx_mounts.len() == state.tw_rvx_modules_size {
            sys::logi("All ReVanced mounts were now found. Skipping future searches.");
            state.has_rvx_checked = true;
        }
    }

    sys::logd(format!(
        "Received request to umount ReVanced mounts for process {process_name} in namespace of {ppid}"
    ));

    let prefix_len = RVX_PREFIX.len();

    for rvx_mount in &state.rvx_mounts {
        if rvx_mount.len() <= prefix_len {
            sys::logw(format!(
                "ReVanced mount {rvx_mount} is shorter than expected, skipping"
            ));
            continue;
        }

        let targeted = &rvx_mount[prefix_len..];
        let targeted_app = targeted.split('-').next().unwrap_or(targeted);
        if targeted_app == process_name {
            sys::logd(format!(
                "Skipping sending mount {rvx_mount} for process {process_name}"
            ));
            continue;
        }

        sys::logd(format!(
            "Sending mount {rvx_mount} for process {process_name}"
        ));

        let new_pid = sys::fork_like();
        if new_pid == -1 {
            sys::ploge("Failed to fork");
            sys::ploge("RVU: fork");
            return false;
        }

        if new_pid == 0 {
            sys::logi("Switching to new namespace");
            switch_mount_namespace(ppid as libc::pid_t);

            let mount_c = CString::new(rvx_mount.as_str()).unwrap_or_default();
            if unsafe { libc::umount2(mount_c.as_ptr(), libc::MNT_DETACH) } == -1 {
                sys::ploge("Umount2");
                unsafe { libc::_exit(1) };
            }

            sys::logi("Umounted for namespace in child");
            unsafe { libc::_exit(0) };
        }

        unsafe {
            libc::waitpid(new_pid, std::ptr::null_mut(), 0);
        }
        sys::logi(format!("Finished umounting {rvx_mount}"));
    }

    sys::logi(format!(
        "Umounted {} ReVanced mounts to Zygisk module.",
        state.rvx_mounts.len()
    ));

    let _ = sys::write_u8(module_fd, 1);

    if !state.has_rvx_checked {
        state.rvx_mounts.clear();
    }

    true
}
