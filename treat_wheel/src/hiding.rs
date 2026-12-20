use std::ffi::CStr;
use std::os::raw::{c_int, c_void};
use std::os::unix::fs::MetadataExt;

use crate::daemon::{
    switch_mount_namespace, update_mnt_ns, MOUNT_NAMESPACE_CLEAN, MOUNT_NAMESPACE_MOUNTED,
};
use crate::elf::{dladdr_name, find_linker_name, ElfImage};
use crate::globals::*;
use crate::sys;

const DAEMON_GET_MNT_STRING: i32 = 3;
const DAEMON_GET_RVX_MOUNTS: i32 = 4;
const DAEMON_CHECK_FONTS: i32 = 1;

const PROT_READ_WRITE: c_int = libc::PROT_READ | libc::PROT_WRITE;
const MREMAP_MAYMOVE: c_int = 1;
const MREMAP_FIXED: c_int = 2;

pub fn do_preinitialize() -> bool {
    let maps = crate::maps::parse_maps("/proc/self/maps");
    if maps.is_empty() {
        sys::loge("Failed to parse /proc/self/maps");
        return false;
    }

    sys::logi(format!("Parsed /proc/self/maps, found {} maps", maps.len()));

    globals().maps = maps;
    true
}

pub fn do_deinitialize() {
    let mut g = globals();
    if !g.maps.is_empty() {
        g.maps.clear();
        sys::logi("Deinitialized /proc/self/maps");
    }
}

pub fn do_gsi_hiding() -> bool {
    sys::logi("GH: GSI hiding is enabled, hiding traces.");

    for name in ["PHH_STEP1", "PHH_STEP2", "PHH_STEP3"] {
        let cname = sys::cstring(name);
        unsafe {
            if !libc::getenv(cname.as_ptr()).is_null() {
                libc::unsetenv(cname.as_ptr());
            }
        }
    }

    sys::logi("GH: Finished hiding GSI traces.");
    true
}

pub fn do_zygote_mountinfo_leak_hiding() -> bool {
    sys::logi("ZMLH: Zygote mountinfo leak hiding is enabled, hiding traces.");

    let cfd = globals().cfd;
    if sys::write_i32(cfd, DAEMON_GET_MNT_STRING) == -1 {
        sys::ploge("ZMLH: Write operation");
        return false;
    }

    let zygote_pid = unsafe { libc::getppid() } as u32;
    if sys::write_u32(cfd, zygote_pid) == -1 {
        sys::ploge("ZMLH: Write zygote_pid");
        return false;
    }

    let Some(has_mnt_string) = sys::read_u8(cfd) else {
        sys::ploge("ZMLH: Read has_mnt_string");
        return false;
    };

    let mut mntent_string = [0u8; 1024];
    let mntent_line: usize;

    if has_mnt_string == 0 {
        let mut pipes = [0 as c_int; 2];
        if unsafe { libc::pipe(pipes.as_mut_ptr()) } == -1 {
            sys::ploge("ZMLH: Pipe");
            return false;
        }

        let pid = sys::fork_like();
        if pid == -1 {
            sys::ploge("ZMLH: Clone");
            unsafe {
                libc::close(pipes[0]);
                libc::close(pipes[1]);
            }
            return false;
        }

        if pid == 0 {
            unsafe {
                libc::close(pipes[0]);
                let stream = sys::open_mntent("/proc/self/mounts");
                if stream.is_null() {
                    sys::ploge("ZMLH: setmntent mounts");
                    libc::close(pipes[1]);
                    libc::_exit(0);
                }

                let value = sys::bionic_mntent_buffer(stream).unwrap_or(0);
                sys::close_mntent(stream);

                if value != 0 {
                    let _ = sys::write_loop(
                        pipes[1],
                        std::slice::from_raw_parts(value as *const u8, 1024),
                    );
                    let _ = sys::write_loop(pipes[1], &value.to_ne_bytes());
                }

                libc::close(pipes[1]);
                libc::_exit(0);
            }
        }

        unsafe { libc::close(pipes[1]) };

        if sys::read_loop(pipes[0], &mut mntent_string) != 1024 {
            sys::ploge("ZMLH: Read pipe");
            unsafe { libc::close(pipes[0]) };
            return false;
        }

        let Some(line) = sys::read_usize(pipes[0]) else {
            sys::ploge("ZMLH: Read pipe mntent line");
            unsafe { libc::close(pipes[0]) };
            return false;
        };
        mntent_line = line;

        sys::logd(format!(
            "ZMLH: Got mntent string: {} ({})",
            String::from_utf8_lossy(&mntent_string)
                .trim_end_matches('\0')
                .to_string(),
            mntent_string.iter().take_while(|b| **b != 0).count()
        ));

        unsafe { libc::close(pipes[0]) };
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };

        if sys::write_usize(cfd, mntent_line) == -1 {
            sys::ploge("ZMLH: Write mntent_line");
            return false;
        }

        if sys::write_loop(cfd, &mntent_string) == -1 {
            sys::ploge("ZMLH: Write mntent_string");
            return false;
        }
    } else {
        let Some(line) = sys::read_usize(cfd) else {
            sys::ploge("ZMLH: Read mntent_line");
            return false;
        };
        mntent_line = line;

        if sys::read_loop(cfd, &mut mntent_string) == -1 {
            sys::ploge("ZMLH: Read mntent_string");
            return false;
        }
    }

    if mntent_line == 0 {
        sys::loge("ZMLH: Got NULL mntent_line, nothing to overwrite");
        return false;
    }

    unsafe {
        std::ptr::copy_nonoverlapping(mntent_string.as_ptr(), mntent_line as *mut u8, 1024);
    }

    sys::logi("ZMLH: Finished hiding Zygote mountinfo leak traces.");
    true
}

pub fn do_maps_hiding() -> bool {
    sys::logi("MH: Maps hiding is enabled, hiding traces.");

    let seed = match std::fs::metadata("/data") {
        Ok(meta) => meta.dev(),
        Err(_) => {
            sys::ploge("MH: Stat /data");
            return false;
        }
    };

    let g = globals();
    if g.maps.is_empty() {
        sys::logi("MH: No suspicious maps found, returning.");
        return true;
    }

    let maps = g.maps.clone();

    for map in &maps {
        let Some(path) = map.path.as_deref() else {
            continue;
        };

        if !path.starts_with("/data/adb/") && !path.starts_with("/data/local/tmp/") {
            continue;
        }
        if path.starts_with("/data/adb/modules/rezygisk/")
            || path.starts_with("/data/adb/modules/treat_wheel/")
        {
            continue;
        }
        if map.dev != seed {
            continue;
        }

        let size = map.end.saturating_sub(map.start);
        if size == 0 {
            continue;
        }

        sys::logi(format!(
            "MH: Hiding suspicious map: {:#x} - {:#x}",
            map.start, map.end
        ));

        let copy = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_WRITE,
                libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if copy == libc::MAP_FAILED {
            sys::ploge("MH: mmap");
            continue;
        }

        if (map.perms & libc::PROT_READ) == 0 {
            unsafe { libc::mprotect(map.start as *mut c_void, size, libc::PROT_READ) };
        }

        unsafe {
            std::ptr::copy_nonoverlapping(map.start as *const u8, copy as *mut u8, size);
            let ret = sys::mremap_fixed(
                copy,
                size,
                size,
                MREMAP_MAYMOVE | MREMAP_FIXED,
                map.start as *mut c_void,
            );
            if ret == libc::MAP_FAILED {
                sys::ploge("MH: mremap");
            }
            libc::mprotect(map.start as *mut c_void, size, map.perms);
        }
    }

    sys::logi("MH: Finished hiding maps traces.");
    true
}

pub fn do_revanced_mounts_umount(process_name: &str) -> bool {
    sys::logi("RVU: Revanced mounts umount is enabled, hiding traces.");

    let cfd = globals().cfd;
    if sys::write_i32(cfd, DAEMON_GET_RVX_MOUNTS) == -1 {
        sys::ploge("RVU: Write operation");
        return false;
    }

    sys::logd("RVU: Waiting for ReVanced mounts data...");

    let pid = unsafe { libc::getpid() } as u32;
    if sys::write_u32(cfd, pid) == -1 {
        sys::ploge("RVU: Write pid");
        return false;
    }

    let process_name_bytes = process_name.as_bytes();
    if sys::write_usize(cfd, process_name_bytes.len()) == -1 {
        sys::ploge("RVU: Write process_name_len");
        return false;
    }

    if sys::write_loop(cfd, process_name_bytes) == -1 {
        sys::ploge("RVU: Write process_name");
        return false;
    }

    let Some(has_rvx_checked) = sys::read_u8(cfd) else {
        sys::ploge("RVU: Read has_rvx_checked");
        return false;
    };

    if has_rvx_checked == 0 {
        sys::logi("RVU: Something went wrong, returning.");
        return true;
    }

    sys::logi("RVU: Finished hiding revanced mounts traces.");
    true
}

pub fn do_custom_font_loading() -> bool {
    sys::logi("CFL: Custom font loading is enabled, hiding traces.");

    let cfd = globals().cfd;
    if sys::write_i32(cfd, DAEMON_CHECK_FONTS) == -1 {
        sys::ploge("CFL: Write operation");
        return false;
    }

    let Some(finished_verifying) = sys::read_u8(cfd) else {
        sys::ploge("CFL: Read verification");
        return false;
    };

    if finished_verifying == 0 {
        sys::logi("CFL: No custom fonts to be loaded, returning.");
        return true;
    }

    let Some(fonts_length) = sys::read_usize(cfd) else {
        sys::ploge("CFL: Read fonts length");
        return false;
    };

    let mut fonts_fds = Vec::with_capacity(fonts_length);
    for _ in 0..fonts_length {
        let fd = sys::read_fd(cfd);
        if fd == -1 {
            sys::ploge("CFL: Read font cfd");
            for old in fonts_fds {
                if old != 0 {
                    unsafe { libc::close(old) };
                }
            }
            return false;
        }
        fonts_fds.push(fd);
        sys::logi(format!("CFL: Found font cfd: {fd}"));
    }

    let env = globals().env;
    let font_class = unsafe { jni_find_class(env, "android/graphics/Typeface") };
    if font_class.is_null() {
        sys::loge("CFL: Failed to find Typeface class");
        for fd in fonts_fds {
            if fd != 0 {
                unsafe { libc::close(fd) };
            }
        }
        return false;
    }

    let native_warm_up_cache = unsafe {
        jni_get_static_method(
            env,
            font_class,
            "nativeWarmUpCache",
            "(Ljava/lang/String;)V",
        )
    };
    if native_warm_up_cache.is_null() {
        sys::loge("CFL: Failed to find nativeWarmUpCache method");
        unsafe { jni_exception_clear(env) };
        for fd in fonts_fds {
            if fd != 0 {
                unsafe { libc::close(fd) };
            }
        }
        return false;
    }

    for fd in &fonts_fds {
        if *fd == 0 {
            continue;
        }

        let path = format!("/proc/self/fd/{fd}");
        let jpath = unsafe { jni_new_string_utf(env, &path) };
        unsafe {
            jni_call_static_void_method(env, font_class, native_warm_up_cache, jpath);
        }

        if unsafe { jni_exception_check(env) } {
            sys::loge("CFL: Exception occurred while calling nativeWarmUpCache");
            unsafe { jni_exception_clear(env) };
            for old in &fonts_fds {
                unsafe { libc::close(*old) };
            }
            return false;
        }

        sys::logi(format!("CFL: Warmed up cache for font cfd: {fd}"));
    }

    for fd in fonts_fds {
        if fd != 0 {
            unsafe { libc::close(fd) };
        }
    }

    sys::logi("CFL: Finished hiding custom font loading traces.");
    true
}

pub fn do_denylist_logic_inversion(flags: u32) -> bool {
    sys::logi("DLI: Denylist logic inversion is enabled, inverting logic.");

    if (flags & PROCESS_IS_MANAGER) == PROCESS_IS_MANAGER {
        sys::logi("DLI: Process is Root Manager, skipping.");
        return true;
    }

    if (flags & PROCESS_ON_DENYLIST) == PROCESS_ON_DENYLIST {
        sys::logi("DLI: Process is on denylist, setting mount namespace to Mounted.");
        update_mnt_ns(MOUNT_NAMESPACE_MOUNTED);
    } else {
        sys::logi("DLI: Process is not on denylist, setting mount namespace to Clean.");
        update_mnt_ns(MOUNT_NAMESPACE_CLEAN);
    }

    sys::logi("DLI: Finished inverting denylist logic.");
    true
}

#[repr(C)]
struct AtExitEntry {
    func_ptr: *mut c_void,
    arg: *mut c_void,
    dso_handle: *mut c_void,
}

#[repr(C)]
struct AtExitArray {
    array_: *mut AtExitEntry,
    size_: usize,
    extracted_count_: usize,
    capacity_: usize,
    total_appends_: u64,
}

fn page_start(addr: usize, page_size: usize) -> usize {
    addr & !(page_size - 1)
}

fn page_end(addr: usize, page_size: usize) -> usize {
    page_start(addr + page_size - 1, page_size)
}

unsafe fn set_writable(
    array: *mut AtExitArray,
    writable: bool,
    start_idx: usize,
    num_entries: usize,
    page_size: usize,
) {
    if array.is_null() || (*array).array_.is_null() {
        return;
    }

    let entry_size = std::mem::size_of::<AtExitEntry>();
    let start_byte = page_start(start_idx * entry_size, page_size);
    let stop_byte = page_end((start_idx + num_entries) * entry_size, page_size);
    let byte_len = stop_byte.saturating_sub(start_byte);
    if byte_len == 0 {
        return;
    }

    let prot = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
    let ptr = ((*array).array_ as *mut u8).add(start_byte) as *mut c_void;

    if libc::mprotect(ptr, byte_len, prot) != 0 {
        sys::ploge("Failed to mprotect atexit array");
        return;
    }

    sys::logi(format!(
        "Atexit array set to {} writable from index {} to {}",
        if writable { "writable" } else { "read-only" },
        start_idx,
        start_idx + num_entries - 1
    ));
}

pub fn do_atexit_hiding() -> bool {
    sys::logi("AH: Atexit hiding is enabled, hiding traces.");

    let pagesize = sys::page_size();

    let libc_img = match ElfImage::create("libc.so", None) {
        Some(img) => img,
        None => {
            sys::loge("AH: Failed to create elf image for libc.so");
            return false;
        }
    };

    let mut atexit_array = libc_img.get_symb_address("_ZL7g_array.0") as *mut AtExitArray;
    if atexit_array.is_null() {
        atexit_array = libc_img.get_symb_address("_ZL7g_array") as *mut AtExitArray;
        if atexit_array.is_null() {
            sys::loge("AH: Failed to find atexit array");
            return false;
        }
    }

    let atexit_lock =
        libc_img.get_symb_address_by_prefix("_ZL13g_atexit_lock") as *mut libc::pthread_mutex_t;
    if atexit_lock.is_null() {
        sys::loge("AH: Failed to find atexit lock");
        return false;
    }

    unsafe {
        libc::pthread_mutex_lock(atexit_lock);

        set_writable(atexit_array, true, 0, (*atexit_array).size_, pagesize);
        let old_size = (*atexit_array).size_;

        sys::logd(format!(
            "AH: Found atexit array at {:p} with size {} and capacity {}",
            (*atexit_array).array_,
            (*atexit_array).size_,
            (*atexit_array).capacity_
        ));

        let mut libart_block_i = 0usize;
        let mut libart_block_candidate_entries = 0usize;

        for i in (1..=(*atexit_array).size_).rev() {
            let entry = &*(*atexit_array).array_.add(i - 1);
            if entry.func_ptr.is_null() {
                continue;
            }

            match dladdr_name(entry.func_ptr as usize) {
                Some(name) if name.contains("libart.so") => {
                    sys::logd(format!("AH: Found libart entry at index {}.", i - 1));
                    if libart_block_i == 0 {
                        libart_block_i = i - 1;
                    }
                    libart_block_candidate_entries += 1;
                    if libart_block_candidate_entries >= 5 {
                        sys::logd(format!(
                            "AH: Found 5 consecutive libart entries, stopping at index {}.",
                            i - 1
                        ));
                        break;
                    }
                    continue;
                }
                _ => {
                    libart_block_i = 0;
                    libart_block_candidate_entries = 0;
                }
            }
        }

        if libart_block_i == 0 {
            sys::loge("AH: Failed to find a contiguous block of libart entries, skipping.");
            set_writable(atexit_array, false, 0, (*atexit_array).size_, pagesize);
            libc::pthread_mutex_unlock(atexit_lock);
            return false;
        }

        let mut i = libart_block_i as isize;
        let mut new_size = (*atexit_array).size_;
        while i < new_size as isize && i >= 0 {
            let idx = i as usize;
            let entry = &mut *(*atexit_array).array_.add(idx);
            if entry.func_ptr.is_null() {
                if idx + 1 < new_size {
                    std::ptr::copy(
                        (*atexit_array).array_.add(idx + 1),
                        (*atexit_array).array_.add(idx),
                        new_size - idx - 1,
                    );
                }
                new_size -= 1;
                (*atexit_array).total_appends_ = (*atexit_array).total_appends_.saturating_sub(1);
                (*atexit_array).extracted_count_ =
                    (*atexit_array).extracted_count_.saturating_sub(1);

                sys::logd(format!(
                    "AH: Removed atexit entry at index {idx}, new size is {new_size}"
                ));

                i -= 1;
            }
            i += 1;
        }

        (*atexit_array).size_ = new_size;

        let old_bytes = page_end(old_size * std::mem::size_of::<AtExitEntry>(), pagesize);
        let new_bytes = page_end(new_size * std::mem::size_of::<AtExitEntry>(), pagesize);
        if new_bytes < old_bytes {
            libc::madvise(
                ((*atexit_array).array_ as *mut u8).add(new_bytes) as *mut c_void,
                old_bytes - new_bytes,
                libc::MADV_DONTNEED,
            );
        }

        set_writable(atexit_array, false, 0, (*atexit_array).size_, pagesize);
        libc::pthread_mutex_unlock(atexit_lock);
    }

    sys::logi("AH: Finished hiding __cxa_atexit traces.");
    true
}

#[repr(C)]
struct LinkMapLayout {
    l_addr: usize,
    l_name: *const libc::c_char,
    l_ld: *mut c_void,
    l_next: *mut c_void,
    l_prev: *mut c_void,
}

pub fn do_frida_hiding() -> bool {
    sys::logi("FH: Frida hiding is enabled, hiding traces.");

    let linker = match ElfImage::create("/linker", None) {
        Some(img) => img,
        None => {
            sys::loge("FH: Failed to create elf image for linker");
            return false;
        }
    };

    let mut protected_data_protect = linker.get_symb_address("__dl__ZN18ProtectedDataGuardD2Ev");
    if protected_data_protect == 0 {
        protected_data_protect = linker.get_symb_address("__dl__ZN18ProtectedDataGuardD1Ev");
    }
    let mut protected_data_unprotect = linker.get_symb_address("__dl__ZN18ProtectedDataGuardC2Ev");
    if protected_data_unprotect == 0 {
        protected_data_unprotect = linker.get_symb_address("__dl__ZN18ProtectedDataGuardC1Ev");
    }

    let mut protect_data = 0usize;
    if protected_data_protect == 0 || protected_data_unprotect == 0 {
        protect_data = linker.get_symb_address("__dl__ZN18ProtectedDataGuard12protect_dataEi");
        if protect_data == 0 {
            sys::loge("FH: Failed to find ProtectedDataGuard symbols");
            return false;
        }
    }

    let Some(linker_name) = find_linker_name() else {
        sys::loge("FH: Failed to find linker name");
        return false;
    };

    let soinfo_unload_addr = linker.get_symb_address_by_prefix("__dl__ZL13soinfo_unloadP6soinfo");
    if soinfo_unload_addr == 0 {
        sys::loge("FH: Failed to find soinfo_unload");
        return false;
    }

    let solist_get_head_addr = linker.get_symb_address("__dl__Z15solist_get_headv");
    if solist_get_head_addr == 0 {
        sys::loge("FH: Failed to find solist_get_head");
        return false;
    }

    let solist_get_head: unsafe extern "C" fn() -> usize =
        unsafe { std::mem::transmute(solist_get_head_addr) };
    let head = unsafe { solist_get_head() };
    if head == 0 {
        sys::loge("FH: solist_get_head returned NULL");
        return false;
    }
    sys::logi(format!("FH: Found head of SoInfo list at {head:#x}"));

    let somain = linker.get_symb_value_by_prefix("__dl__ZL6somain");
    if somain == 0 {
        sys::loge("FH: Failed to find somain __dl__ZL6somain");
        return false;
    }

    let solist_get_vdso_addr = linker.get_symb_address("__dl__Z15solist_get_vdsov");
    if solist_get_vdso_addr == 0 {
        sys::loge("FH: Failed to find solist_get_vdso");
        return false;
    }
    let solist_get_vdso: unsafe extern "C" fn() -> usize =
        unsafe { std::mem::transmute(solist_get_vdso_addr) };
    let vdso = unsafe { solist_get_vdso() };
    sys::logi(format!("FH: Found vdso at {vdso:#x}"));

    let solinker = linker.get_symb_value_by_prefix("__dl__ZL8solinker");
    if solinker == 0 {
        sys::loge("FH: Failed to find solinker __dl__ZL8solinker");
        return false;
    }
    sys::logd(format!("FH: Found solinker at {solinker:#x}"));

    let word = std::mem::size_of::<usize>();
    let mut next_offset: isize = -1;
    let mut size_offset: isize = -1;
    let mut link_map_offset: isize = -1;
    let mut constructors_called_offset: isize = -1;

    for i in 0..(1024 / word) {
        unsafe {
            let possible_next = *((head + i * word) as *const usize);
            if next_offset == -1
                && (possible_next == somain
                    || possible_next == solinker
                    || (vdso != 0 && possible_next == vdso))
            {
                next_offset = (i * word) as isize;
            }

            let possible_size = *((somain + i * word) as *const usize);
            if size_offset == -1 && possible_size < 0x100000 && possible_size > 0x100 {
                size_offset = (i * word) as isize;
            }

            if constructors_called_offset == -1 {
                let field_solinker = solinker + i * word;
                let map = field_solinker as *const LinkMapLayout;
                let index_gap = (std::mem::size_of::<LinkMapLayout>() + word - 1) / word;
                let look_forward = field_solinker + index_gap * word;
                let is_constructors_called = *(look_forward as *const u8) != 0;

                if is_constructors_called
                    && (*map).l_addr == linker.base
                    && !(*map).l_name.is_null()
                    && CStr::from_ptr((*map).l_name).to_string_lossy() == linker_name.as_str()
                {
                    link_map_offset = (i * word) as isize;
                    constructors_called_offset = (look_forward - solinker) as isize;
                }
            }
        }

        if next_offset != -1 && size_offset != -1 && constructors_called_offset != -1 {
            break;
        }
    }

    if next_offset == -1 || size_offset == -1 || constructors_called_offset == -1 {
        sys::loge(
            "FH: Failed to find solist_next offset, solist_size_offset or solist_size_constructors_called_offset",
        );
        return false;
    }

    sys::logi(format!("FH: Found solist_next offset at {next_offset}"));
    sys::logi(format!("FH: Found solist_size_offset at {size_offset}"));
    sys::logi(format!(
        "FH: Found solist_size_constructors_called_offset at {constructors_called_offset}"
    ));

    let mut found_frida = false;
    let mut so = head;
    while so != 0 {
        unsafe {
            let lmap = (so as isize + link_map_offset) as *const LinkMapLayout;
            let l_name = (*lmap).l_name;
            if !l_name.is_null() {
                let realpath = CStr::from_ptr(l_name).to_string_lossy();
                if realpath == "/memfd:frida-agent-64.so" || realpath == "/memfd:frida-agent-32.so"
                {
                    sys::logi(format!(
                        "FH: Found frida SoInfo at {so:#x} with realpath {realpath}, removing from list"
                    ));
                    found_frida = true;

                    if protect_data != 0 {
                        let f: unsafe extern "C" fn(*mut c_void, c_int) =
                            std::mem::transmute(protect_data);
                        f(std::ptr::null_mut(), PROT_READ_WRITE);
                    } else {
                        let f: unsafe extern "C" fn() =
                            std::mem::transmute(protected_data_unprotect);
                        f();
                    }

                    *((so as isize + size_offset) as *mut usize) = 0;
                    *((so as isize + constructors_called_offset) as *mut u8) = 0;

                    let unload: unsafe extern "C" fn(usize) =
                        std::mem::transmute(soinfo_unload_addr);
                    unload(so);

                    if protect_data != 0 {
                        let f: unsafe extern "C" fn(*mut c_void, c_int) =
                            std::mem::transmute(protect_data);
                        f(std::ptr::null_mut(), libc::PROT_READ);
                    } else {
                        let f: unsafe extern "C" fn() = std::mem::transmute(protected_data_protect);
                        f();
                    }

                    break;
                }
            }

            so = *((so as isize + next_offset) as *const usize);
        }
    }

    if found_frida {
        if let Some(counter) = (linker.get_symb_address("__dl__ZL21g_module_load_counter") != 0)
            .then(|| linker.get_symb_address("__dl__ZL21g_module_load_counter"))
            .filter(|v| *v != 0)
        {
            sys::logi(format!(
                "FH: Found g_module_load_counter at {counter:#x}, decrementing"
            ));
            unsafe { *(counter as *mut usize) = (*(counter as *const usize)).wrapping_sub(1) };
        }

        if let Some(counter) = (linker.get_symb_address("__dl__ZL23g_module_unload_counter") != 0)
            .then(|| linker.get_symb_address("__dl__ZL23g_module_unload_counter"))
            .filter(|v| *v != 0)
        {
            sys::logi(format!(
                "FH: Found g_module_unload_counter at {counter:#x}, decrementing"
            ));
            unsafe { *(counter as *mut usize) = (*(counter as *const usize)).wrapping_sub(1) };
        }
    }

    sys::logi("FH: Finished hiding Frida traces.");
    true
}

#[allow(dead_code)]
pub fn _unused_switch(pid: libc::pid_t) -> bool {
    switch_mount_namespace(pid)
}
