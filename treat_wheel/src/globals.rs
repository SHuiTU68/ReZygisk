use std::cell::UnsafeCell;
use std::os::raw::{c_char, c_int, c_long, c_void};

use crate::elf::TwMemInfo;
use crate::maps::MapEntry;
use crate::state::ModuleState;

pub const PROCESS_ON_DENYLIST: u32 = 1 << 1;
pub const PROCESS_IS_MANAGER: u32 = 1 << 27;

pub const OPTION_DLCLOSE_MODULE_LIBRARY: c_int = 1;

#[repr(C)]
pub struct ModuleAbi {
    pub api_version: c_long,
    pub impl_: *mut c_void,
    pub pre_app_specialize: Option<unsafe extern "C" fn(*mut c_void, *mut AppSpecializeArgs)>,
    pub post_app_specialize: Option<unsafe extern "C" fn(*mut c_void, *const AppSpecializeArgs)>,
    pub pre_server_specialize: Option<unsafe extern "C" fn(*mut c_void, *mut ServerSpecializeArgs)>,
    pub post_server_specialize:
        Option<unsafe extern "C" fn(*mut c_void, *const ServerSpecializeArgs)>,
}

#[repr(C)]
pub struct AppSpecializeArgs {
    pub uid: *mut c_int,
    pub gid: *mut c_int,
    pub gids: *mut c_void,
    pub runtime_flags: *mut c_int,
    pub rlimits: *mut c_void,
    pub mount_external: *mut c_int,
    pub se_info: *mut c_void,
    pub nice_name: *mut *mut c_void,
    pub instruction_set: *mut *mut c_void,
    pub app_data_dir: *mut *mut c_void,
    pub fds_to_ignore: *mut c_void,
    pub is_child_zygote: *mut c_void,
    pub is_top_app: *mut c_void,
    pub pkg_data_info_list: *mut c_void,
    pub whitelisted_data_info_list: *mut c_void,
    pub mount_data_dirs: *mut c_void,
    pub mount_storage_dirs: *mut c_void,
    pub mount_sysprop_overrides: *mut c_void,
}

#[repr(C)]
pub struct ServerSpecializeArgs {
    pub uid: *mut c_int,
    pub gid: *mut c_int,
    pub gids: *mut c_void,
    pub runtime_flags: *mut c_int,
    pub permitted_capabilities: *mut i64,
    pub effective_capabilities: *mut i64,
}

#[repr(C)]
pub struct ApiTable {
    pub impl_: *mut c_void,
    pub register_module: Option<unsafe extern "C" fn(*mut ApiTable, *const ModuleAbi) -> bool>,
    pub hook_jni_native_methods: *const c_void,
    pub plt_hook_register: Option<
        unsafe extern "C" fn(
            libc::dev_t,
            libc::ino_t,
            *const c_char,
            *mut c_void,
            *mut *mut c_void,
        ),
    >,
    pub exempt_fd: Option<unsafe extern "C" fn(c_int) -> bool>,
    pub plt_hook_commit: Option<unsafe extern "C" fn() -> bool>,
    pub connect_companion: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub set_option: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    pub get_module_dir: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub get_flags: Option<unsafe extern "C" fn() -> u32>,
}

#[repr(C)]
pub struct JniNativeInterface {
    pub funcs: [usize; 240],
}

pub struct Globals {
    pub api: *mut ApiTable,
    pub env: *mut c_void,
    pub rz_base: usize,
    pub rz_dev: libc::dev_t,
    pub rz_ino: libc::ino_t,
    pub tw_info: TwMemInfo,
    pub flags: u32,
    pub cfd: c_int,
    pub state: ModuleState,
    pub maps: Vec<MapEntry>,
}

impl Globals {
    const fn new() -> Self {
        Self {
            api: std::ptr::null_mut(),
            env: std::ptr::null_mut(),
            rz_base: 0,
            rz_dev: 0,
            rz_ino: 0,
            tw_info: TwMemInfo { start: 0, size: 0 },
            flags: 0,
            cfd: -1,
            state: ModuleState {
                is_ignoring: false,
                disable_prop_spoofing: false,
                disable_gsi_hiding: false,
                disable_zygote_mountinfo_leak_fixing: false,
                disable_maps_hiding: false,
                disable_revanced_mounts_umount: false,
                disable_custom_font_loading: false,
                disable_denylist_logic_inversion: false,
                disable_module_loading_traces_hiding: false,
                disable_frida_traces_hiding: false,
            },
            maps: Vec::new(),
        }
    }
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static GLOBALS: SyncCell<Globals> = SyncCell(UnsafeCell::new(Globals::new()));

pub struct GlobalsPtr(*mut Globals);

impl std::ops::Deref for GlobalsPtr {
    type Target = Globals;

    fn deref(&self) -> &Self::Target {
        unsafe { &*self.0 }
    }
}

impl std::ops::DerefMut for GlobalsPtr {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.0 }
    }
}

pub fn globals() -> GlobalsPtr {
    GlobalsPtr(GLOBALS.0.get())
}

pub unsafe fn jni_call<T, F: FnOnce(&JniNativeInterface, *mut c_void) -> T>(
    env: *mut c_void,
    f: F,
) -> Option<T> {
    if env.is_null() {
        return None;
    }
    let env_value = *(env as *const usize);
    if env_value == 0 {
        return None;
    }
    let table = &*(env_value as *const JniNativeInterface);
    Some(f(table, env))
}

pub unsafe fn jni_find_class(env: *mut c_void, name: &str) -> *mut c_void {
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
            std::mem::transmute(table.funcs[6]);
        f(raw_env, cname.as_ptr())
    })
    .unwrap_or(std::ptr::null_mut())
}

pub unsafe fn jni_exception_clear(env: *mut c_void) {
    let _ = jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(table.funcs[17]);
        f(raw_env);
    });
}

pub unsafe fn jni_exception_check(env: *mut c_void) -> bool {
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void) -> u8 = std::mem::transmute(table.funcs[228]);
        f(raw_env) != 0
    })
    .unwrap_or(false)
}

pub unsafe fn jni_get_static_method(
    env: *mut c_void,
    class: *mut c_void,
    name: &str,
    sig: &str,
) -> *mut c_void {
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    let csig = std::ffi::CString::new(sig).unwrap_or_default();
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const c_char,
            *const c_char,
        ) -> *mut c_void = std::mem::transmute(table.funcs[113]);
        f(raw_env, class, cname.as_ptr(), csig.as_ptr())
    })
    .unwrap_or(std::ptr::null_mut())
}

pub unsafe fn jni_new_string_utf(env: *mut c_void, value: &str) -> *mut c_void {
    let cvalue = std::ffi::CString::new(value).unwrap_or_default();
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
            std::mem::transmute(table.funcs[167]);
        f(raw_env, cvalue.as_ptr())
    })
    .unwrap_or(std::ptr::null_mut())
}

#[repr(C)]
pub union JValue {
    l: *mut c_void,
    j: i64,
}

pub unsafe fn jni_call_static_void_method(
    env: *mut c_void,
    class: *mut c_void,
    method: *mut c_void,
    arg: *mut c_void,
) {
    let mut value = JValue { l: arg };
    let _ = jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut JValue) =
            std::mem::transmute(table.funcs[142]);
        f(raw_env, class, method, &mut value);
    });
}

pub unsafe fn jni_get_string_utf_chars(env: *mut c_void, jstring: *mut c_void) -> Option<String> {
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u8) -> *const c_char =
            std::mem::transmute(table.funcs[169]);
        let ptr = f(raw_env, jstring, std::ptr::null_mut());
        if ptr.is_null() {
            None
        } else {
            Some(std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned())
        }
    })
    .flatten()
}

pub unsafe fn jni_release_string_utf_chars(
    env: *mut c_void,
    jstring: *mut c_void,
    chars: *const c_char,
) {
    let _ = jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) =
            std::mem::transmute(table.funcs[170]);
        f(raw_env, jstring, chars);
    });
}

/* We need to keep the original char pointer to release it. */
pub unsafe fn jni_get_string_utf_chars_raw(
    env: *mut c_void,
    jstring: *mut c_void,
) -> *const c_char {
    jni_call(env, |table, raw_env| {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u8) -> *const c_char =
            std::mem::transmute(table.funcs[169]);
        f(raw_env, jstring, std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null())
}
