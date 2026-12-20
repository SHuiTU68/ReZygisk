use std::ffi::CString;
use std::os::raw::c_char;
use std::thread;
use std::time::Duration;

#[path = "../state.rs"]
mod state;

#[path = "../props.rs"]
mod props;

use props::PropManager;
use state::ModuleState;

extern "C" {
    fn __android_log_print(prio: i32, tag: *const c_char, fmt: *const c_char, ...) -> i32;
}

fn log_info(message: &str) {
    let tag = b"Treat Wheel\0";
    let fmt = b"%s\0";
    let msg = CString::new(message.replace('\0', " ")).unwrap_or_default();
    unsafe {
        __android_log_print(
            4,
            tag.as_ptr() as *const c_char,
            fmt.as_ptr() as *const c_char,
            msg.as_ptr(),
        );
    }
}

fn main() {
    let state = match ModuleState::load(state::STATE_PATH) {
        Some(state) => state,
        None => {
            log_info("Open state file failed");
            return;
        }
    };

    if state.is_ignoring {
        log_info("Module is set to be ignoring, skipping prop spoofing.");
        return;
    }

    if state.disable_prop_spoofing {
        log_info("Prop spoofing is disabled, skipping.");
        return;
    }

    let mut props = match PropManager::new() {
        Some(props) => props,
        None => {
            log_info("Failed to initialize system properties");
            return;
        }
    };
    props.init();

    while !props.check_equal("sys.boot_completed", "1") {
        thread::sleep(Duration::from_secs(1));
    }

    /* INFO: To fix the shit other modules caused */
    thread::sleep(Duration::from_secs(5));

    props.set_if_diff("ro.boot.verifiedbootstate", "green");
    props.set_if_diff("ro.boot.veritymode", "enforcing");
    props.set_if_diff("ro.boot.vbmeta.device_state", "locked");

    /* INFO: Magisk-specific */
    props.set_if_match("ro.boot.mode", "unknown", "recovery");
    props.set_if_match("ro.bootmode", "unknown", "recovery");
    props.set_if_match("vendor.boot.mode", "unknown", "recovery");

    props.set_if_diff("ro.build.selinux", "1");
    props.set_if_diff("ro.boot.selinux", "enforcing");

    /* INFO: Samsung */
    props.set_if_diff("ro.boot.warranty_bit", "0");
    props.set_if_diff("ro.vendor.boot.warranty_bit", "0");
    props.set_if_diff("ro.vendor.warranty_bit", "0");
    props.set_if_diff("ro.warranty_bit", "0");

    /* INFO: Realme */
    props.set_if_diff("ro.boot.realmebootstate", "green");

    /* INFO: OnePlus */
    props.set_if_diff("ro.is_ever_orange", "0");

    /* INFO: Microsoft START */
    for name in [
        "ro.bootimage.build.tags",
        "ro.build.tags",
        "ro.odm.build.tags",
        "ro.product.build.tags",
        "ro.system.build.tags",
        "ro.system_dlkm.build.tags",
        "ro.system_ext.build.tags",
        "ro.vendor.build.tags",
        "ro.vendor_dlkm.build.tags",
    ] {
        props.set_if_diff(name, "release-keys");
    }
    /* INFO: Microsoft END */

    /* INFO: Others START */
    for name in [
        "ro.bootimage.build.type",
        "ro.build.type",
        "ro.odm.build.type",
        "ro.product.build.type",
        "ro.system.build.type",
        "ro.system_dlkm.build.type",
        "ro.system_ext.build.type",
        "ro.vendor.build.type",
        "ro.vendor_dlkm.build.type",
    ] {
        props.set_if_diff(name, "user");
    }
    /* INFO: Others END */

    props.delete_if_exist("init.svc.adb_root");
    props.delete_if_exist("service.adb.root");
    props.set_if_diff("ro.adb.secure", "1");
    props.set_if_diff("ro.debuggable", "0");
    props.set_if_diff("ro.force.debuggable", "0");
    props.set_if_diff("ro.secure", "1");

    /* INFO: SafetyNet/Play Integrity + OEM */
    props.set_if_diff("ro.secureboot.lockstate", "locked");

    props.set("ro.boot.flash.locked", "1");
    props.set_if_diff("ro.boot.realme.lockstate", "1");

    props.set_if_diff("ro.boot.vbmeta.device_state", "locked");

    props.set_if_diff("vendor.boot.verifiedbootstate", "green");

    props.set_if_diff("sys.oem_unlock_allowed", "0");

    props.compact();
    props.fix_serials();

    log_info("has set and adjusted system properties successfully.");
}
