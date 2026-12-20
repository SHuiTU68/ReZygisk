mod companion;
mod daemon;
mod elf;
mod globals;
mod hiding;
mod maps;
mod mounts;
mod state;
mod sys;

use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;

use crate::elf::tw_get_mem_info;
use crate::globals::*;
use crate::state::ModuleState;

const DAEMON_CHECK_IGNORING: i32 = 0;
const DAEMON_CHECK_POINT: i32 = 2;
const DAEMON_GOODBYE: i32 = 5;

const MODULE_STATUS_INJECTED: i32 = 0;
const MODULE_STATUS_MIDPERFORMING: i32 = 1;
const MODULE_STATUS_HIDING: i32 = 2;

const TW_CFD_RESERVED: c_int = 300;

#[inline(never)]
unsafe extern "C" fn my_munmap_prepare(
    addr: usize,
    length: usize,
    out_addr: *mut usize,
    out_len: *mut usize,
) {
    let mut g = globals();

    sys::logd(format!(
        "munmap called with addr={addr:#x}, length={length}"
    ));

    if addr == g.rz_base {
        sys::logd("munmap: found ReZygisk's library");

        let deny_hide = (g.state.is_ignoring)
            || (((g.flags & PROCESS_ON_DENYLIST) == PROCESS_ON_DENYLIST
                && g.state.disable_denylist_logic_inversion)
                || ((g.flags & PROCESS_ON_DENYLIST) != PROCESS_ON_DENYLIST
                    && !g.state.disable_denylist_logic_inversion));

        if deny_hide {
            if g.state.is_ignoring {
                sys::logd("Module is set to be ignoring, nothing to do in deconstruction.");
            } else {
                sys::logd("Process not on denylist, nothing to do in deconstruction.");
            }
        } else if !g.state.disable_module_loading_traces_hiding {
            hiding::do_atexit_hiding();
        }

        hiding::do_deinitialize();

        let cfd = g.cfd;
        if cfd >= 0 {
            if sys::write_i32(cfd, DAEMON_CHECK_POINT) != -1
                && sys::write_i32(cfd, MODULE_STATUS_HIDING) != -1
                && sys::write_u32(cfd, libc::getpid() as u32) != -1
            {
                let _ = sys::write_i32(cfd, DAEMON_GOODBYE);
            }
            libc::close(cfd);
            g.cfd = -1;
        }

        libc::munmap(addr as *mut c_void, length);

        *out_addr = g.tw_info.start;
        *out_len = g.tw_info.size;
        return;
    }

    *out_addr = addr;
    *out_len = length;
}

extern "C" {
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn my_munmap(addr: *mut c_void, length: usize) -> c_int {
    std::arch::naked_asm!(
        "sub sp, sp, #32",
        "stp x29, x30, [sp, #0]",
        "add x2, sp, #16",
        "add x3, sp, #24",
        "bl {prepare}",
        "ldp x0, x1, [sp, #16]",
        "ldp x29, x30, [sp, #0]",
        "add sp, sp, #32",
        "b {munmap}",
        prepare = sym my_munmap_prepare,
        munmap = sym munmap,
    );
}

#[cfg(target_arch = "arm")]
#[unsafe(naked)]
unsafe extern "C" fn my_munmap(addr: *mut c_void, length: usize) -> c_int {
    std::arch::naked_asm!(
        "sub sp, sp, #24",
        "str lr, [sp, #20]",
        "add r2, sp, #8",
        "add r3, sp, #16",
        "bl {prepare}",
        "ldr r0, [sp, #8]",
        "ldr r1, [sp, #16]",
        "ldr lr, [sp, #20]",
        "add sp, sp, #24",
        "b {munmap}",
        prepare = sym my_munmap_prepare,
        munmap = sym munmap,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn my_munmap(addr: *mut c_void, length: usize) -> c_int {
    std::arch::naked_asm!(
        "sub rsp, 24",
        "mov rdx, rsp",
        "lea rcx, [rsp + 8]",
        "call {prepare}",
        "mov rdi, [rsp]",
        "mov rsi, [rsp + 8]",
        "add rsp, 24",
        "jmp {munmap}",
        prepare = sym my_munmap_prepare,
        munmap = sym munmap,
    );
}

#[cfg(target_arch = "x86")]
#[unsafe(naked)]
unsafe extern "C" fn my_munmap(addr: *mut c_void, length: usize) -> c_int {
    std::arch::naked_asm!(
        "sub esp, 44",
        "mov eax, [esp + 48]",
        "mov [esp], eax",
        "mov eax, [esp + 52]",
        "mov [esp + 4], eax",
        "lea eax, [esp + 16]",
        "mov [esp + 8], eax",
        "lea eax, [esp + 20]",
        "mov [esp + 12], eax",
        "call {prepare}",
        "mov eax, [esp + 16]",
        "mov [esp + 48], eax",
        "mov eax, [esp + 20]",
        "mov [esp + 52], eax",
        "add esp, 44",
        "jmp {munmap}@PLT",
        prepare = sym my_munmap_prepare,
        munmap = sym munmap,
    );
}

unsafe fn connect_companion() -> c_int {
    let g = globals();
    let Some(api) = g.api.as_ref() else {
        return -1;
    };
    let Some(connect) = api.connect_companion else {
        return -1;
    };
    connect(api.impl_)
}

unsafe fn exempt_fd(fd: c_int) {
    let g = globals();
    if let Some(api) = g.api.as_ref() {
        if let Some(exempt) = api.exempt_fd {
            exempt(fd);
        }
    }
}

unsafe fn set_option(option: c_int) {
    let g = globals();
    if let Some(api) = g.api.as_ref() {
        if let Some(setter) = api.set_option {
            setter(api.impl_, option);
        }
    }
}

unsafe fn get_flags() -> u32 {
    let g = globals();
    if let Some(api) = g.api.as_ref() {
        if let Some(getter) = api.get_flags {
            return getter();
        }
    }
    0
}

unsafe fn pre_specialize(process_name: &str) {
    let mut g = globals();

    let tmp_fd = connect_companion();
    if tmp_fd == -1 {
        hiding::do_deinitialize();
        return;
    }

    if libc::dup2(tmp_fd, TW_CFD_RESERVED) == -1 {
        sys::ploge("dup2 companion fd to reserved high fd");
        g.cfd = tmp_fd;
    } else {
        libc::close(tmp_fd);
        g.cfd = TW_CFD_RESERVED;
    }

    exempt_fd(g.cfd);

    let _ = sys::write_i32(g.cfd, DAEMON_CHECK_IGNORING);
    sys::logi("Checking if module is set to be ignoring.");

    let mut state_bytes = [0u8; ModuleState::SIZE];
    if sys::read_loop(g.cfd, &mut state_bytes) == -1 {
        sys::logi("Failed to read state, requested to dlclose Treat Wheel.");
        g.state = ModuleState::from_bytes(&state_bytes);
        g.state.is_ignoring = true;
        hiding::do_deinitialize();
        return;
    }

    g.state = ModuleState::from_bytes(&state_bytes);

    if g.state.is_ignoring {
        sys::logi("Module is set to be ignoring, requested to dlclose Treat Wheel.");
        hiding::do_deinitialize();
        return;
    }

    let _ = sys::write_i32(g.cfd, DAEMON_CHECK_POINT);
    let _ = sys::write_i32(g.cfd, MODULE_STATUS_INJECTED);
    let _ = sys::write_u32(g.cfd, libc::getpid() as u32);

    let flags = get_flags();
    g.flags = flags;

    let hide_extended = ((flags & PROCESS_ON_DENYLIST) == PROCESS_ON_DENYLIST
        && g.state.disable_denylist_logic_inversion)
        || ((flags & PROCESS_ON_DENYLIST) != PROCESS_ON_DENYLIST
            && !g.state.disable_denylist_logic_inversion);

    if hide_extended {
        sys::logi("Process is on denylist, cleaning extended traces.");

        if !g.state.disable_gsi_hiding && !hiding::do_gsi_hiding() {
            hiding::do_deinitialize();
            return;
        }
        if !g.state.disable_zygote_mountinfo_leak_fixing
            && !hiding::do_zygote_mountinfo_leak_hiding()
        {
            hiding::do_deinitialize();
            return;
        }
        if !g.state.disable_maps_hiding && !hiding::do_maps_hiding() {
            hiding::do_deinitialize();
            return;
        }
        if !g.state.disable_custom_font_loading && !hiding::do_custom_font_loading() {
            hiding::do_deinitialize();
            return;
        }
        if !g.state.disable_frida_traces_hiding && !hiding::do_frida_hiding() {
            hiding::do_deinitialize();
            return;
        }
    }

    if !g.state.disable_denylist_logic_inversion && !hiding::do_denylist_logic_inversion(flags) {
        hiding::do_deinitialize();
        return;
    }

    if hide_extended
        && !g.state.disable_revanced_mounts_umount
        && !hiding::do_revanced_mounts_umount(process_name)
    {
        hiding::do_deinitialize();
        return;
    }

    hiding::do_deinitialize();
}

unsafe extern "C" fn pre_app_specialize(_mod_data: *mut c_void, args: *mut AppSpecializeArgs) {
    let g = globals();

    if g.rz_dev == 0 || g.rz_ino == 0 || g.tw_info.start == 0 || g.tw_info.size == 0 {
        hiding::do_deinitialize();
        set_option(OPTION_DLCLOSE_MODULE_LIBRARY);
        return;
    }

    let env = g.env;
    let nice_name_ptr = if args.is_null() {
        ptr::null_mut()
    } else {
        (*args).nice_name
    };

    let jstring = if nice_name_ptr.is_null() {
        ptr::null_mut()
    } else {
        *nice_name_ptr
    };

    let chars = if jstring.is_null() {
        ptr::null()
    } else {
        jni_get_string_utf_chars_raw(env, jstring)
    };

    let process_name = if chars.is_null() {
        String::new()
    } else {
        CStr::from_ptr(chars).to_string_lossy().into_owned()
    };

    pre_specialize(&process_name);

    if !chars.is_null() && !jstring.is_null() {
        jni_release_string_utf_chars(env, jstring, chars);
    }

    sys::logd("Now setting custom unmap hook to hide Treat Wheel's library");

    if let Some(api) = g.api.as_ref() {
        if let Some(register) = api.plt_hook_register {
            register(
                g.rz_dev,
                g.rz_ino,
                b"munmap\0".as_ptr() as *const c_char,
                my_munmap as *mut c_void,
                ptr::null_mut(),
            );
        }
        if let Some(commit) = api.plt_hook_commit {
            if !commit() {
                sys::loge(
                    "Failed to commit plt hook for munmap, requested to dlclose Treat Wheel.",
                );
                hiding::do_deinitialize();
            }
        }
    }

    if g.cfd >= 0 {
        let _ = sys::write_i32(g.cfd, DAEMON_CHECK_POINT);
        let _ = sys::write_i32(g.cfd, MODULE_STATUS_MIDPERFORMING);
        let _ = sys::write_u32(g.cfd, libc::getpid() as u32);
    }
}

unsafe extern "C" fn pre_server_specialize(
    _mod_data: *mut c_void,
    _args: *mut ServerSpecializeArgs,
) {
    let mut g = globals();

    if g.rz_dev == 0 || g.rz_ino == 0 || g.tw_info.start == 0 || g.tw_info.size == 0 {
        hiding::do_deinitialize();
        set_option(OPTION_DLCLOSE_MODULE_LIBRARY);
        return;
    }

    let cfd = connect_companion();
    if cfd == -1 {
        return;
    }
    g.cfd = cfd;

    let _ = sys::write_i32(cfd, DAEMON_CHECK_IGNORING);

    let mut state_bytes = [0u8; ModuleState::SIZE];
    if sys::read_loop(cfd, &mut state_bytes) == -1 {
        sys::logi("Failed to read state in system server.");
        libc::close(cfd);
        return;
    }

    g.state = ModuleState::from_bytes(&state_bytes);
    libc::close(cfd);
    sys::logd("Successfully initialized Treat Wheel daemon.");
}

unsafe extern "C" fn post_app_specialize(_mod_data: *mut c_void, _args: *const AppSpecializeArgs) {}

unsafe extern "C" fn post_server_specialize(
    _mod_data: *mut c_void,
    _args: *const ServerSpecializeArgs,
) {
    set_option(OPTION_DLCLOSE_MODULE_LIBRARY);
}

struct AbiWrapper(ModuleAbi);
unsafe impl Sync for AbiWrapper {}

static MODULE_ABI: AbiWrapper = AbiWrapper(ModuleAbi {
    api_version: 5,
    impl_: b"TW FTW\0".as_ptr() as *mut c_void,
    pre_app_specialize: Some(pre_app_specialize),
    post_app_specialize: Some(post_app_specialize),
    pre_server_specialize: Some(pre_server_specialize),
    post_server_specialize: Some(post_server_specialize),
});

#[no_mangle]
pub unsafe extern "C" fn zygisk_module_entry(table: *mut ApiTable, env: *mut c_void) {
    let mut g = globals();
    g.api = table;
    g.env = env;

    if let Some(api) = table.as_ref() {
        if let Some(register) = api.register_module {
            register(table, &MODULE_ABI.0);
        }
    }
}

#[no_mangle]
pub extern "C" fn zygisk_companion_entry(module_fd: c_int) {
    companion::zygisk_companion_entry(module_fd);
}

extern "C" fn tw_initialization() {
    let prog = sys::progname();
    if !prog.starts_with("zygote") {
        sys::logi("Process is not zygote, it's ReZygiskd.");
        return;
    }

    {
        hiding::do_preinitialize();

        let mut g = globals();
        let maps_snapshot = g.maps.clone();
        for map in &maps_snapshot {
            let Some(path) = map.path.as_deref() else {
                continue;
            };
            if !path.contains("libzygisk.so") {
                continue;
            }

            if g.rz_base == 0 {
                g.rz_base = map.start;
            }
            g.rz_dev = map.dev as libc::dev_t;
            g.rz_ino = map.inode as libc::ino_t;

            sys::logd(format!(
                "Found ReZygisk map at {path}, dev={}, ino={}",
                g.rz_dev, g.rz_ino
            ));
        }

        if g.rz_dev == 0 || g.rz_ino == 0 {
            sys::loge(
                "Failed to find ReZygisk's library in maps, requested to dlclose Treat Wheel.",
            );
            g.state.is_ignoring = true;
            hiding::do_deinitialize();
            return;
        }

        let info = tw_get_mem_info();
        if info.start == 0 || info.size == 0 {
            sys::loge(
                "Failed to get Treat Wheel's memory region, requested to dlclose Treat Wheel.",
            );
            g.state.is_ignoring = true;
            hiding::do_deinitialize();
            return;
        }

        g.tw_info = info;
        sys::logd(format!(
            "Treat Wheel memory region: start={:#x}, size={}",
            info.start, info.size
        ));
    }
}

#[used]
#[link_section = ".init_array"]
static INIT_ARRAY: extern "C" fn() = tw_initialization;
