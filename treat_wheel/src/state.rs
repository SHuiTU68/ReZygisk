pub const STATE_PATH: &str = "/data/adb/rezygisk/treat_wheel/state";
#[allow(dead_code)]
pub const STATUS_PATH: &str = "/data/adb/rezygisk/treat_wheel/status";

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ModuleState {
    pub is_ignoring: bool,
    pub disable_prop_spoofing: bool,
    pub disable_gsi_hiding: bool,
    pub disable_zygote_mountinfo_leak_fixing: bool,
    pub disable_maps_hiding: bool,
    pub disable_revanced_mounts_umount: bool,
    pub disable_custom_font_loading: bool,
    pub disable_denylist_logic_inversion: bool,
    pub disable_module_loading_traces_hiding: bool,
    pub disable_frida_traces_hiding: bool,
}

impl ModuleState {
    pub const SIZE: usize = 10;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        [
            self.is_ignoring as u8,
            self.disable_prop_spoofing as u8,
            self.disable_gsi_hiding as u8,
            self.disable_zygote_mountinfo_leak_fixing as u8,
            self.disable_maps_hiding as u8,
            self.disable_revanced_mounts_umount as u8,
            self.disable_custom_font_loading as u8,
            self.disable_denylist_logic_inversion as u8,
            self.disable_module_loading_traces_hiding as u8,
            self.disable_frida_traces_hiding as u8,
        ]
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let get = |i: usize| bytes.get(i).copied().unwrap_or(0) != 0;

        Self {
            is_ignoring: get(0),
            disable_prop_spoofing: get(1),
            disable_gsi_hiding: get(2),
            disable_zygote_mountinfo_leak_fixing: get(3),
            disable_maps_hiding: get(4),
            disable_revanced_mounts_umount: get(5),
            disable_custom_font_loading: get(6),
            disable_denylist_logic_inversion: get(7),
            disable_module_loading_traces_hiding: get(8),
            disable_frida_traces_hiding: get(9),
        }
    }

    pub fn parse(content: &str) -> Self {
        let mut state = Self::default();

        for line in content.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };

            let enabled = value.starts_with("true");
            match key {
                "ignoring" => state.is_ignoring = enabled,
                "disable_prop_spoofing" => state.disable_prop_spoofing = enabled,
                "disable_gsi_hiding" => state.disable_gsi_hiding = enabled,
                "disable_zygote_mountinfo_leak_fixing" => {
                    state.disable_zygote_mountinfo_leak_fixing = enabled
                }
                "disable_maps_hiding" => state.disable_maps_hiding = enabled,
                "disable_revanced_mounts_umount" => state.disable_revanced_mounts_umount = enabled,
                "disable_custom_font_loading" => state.disable_custom_font_loading = enabled,
                "disable_denylist_logic_inversion" => {
                    state.disable_denylist_logic_inversion = enabled
                }
                "disable_module_loading_traces_hiding" => {
                    state.disable_module_loading_traces_hiding = enabled
                }
                "disable_frida_traces_hiding" => state.disable_frida_traces_hiding = enabled,
                _ => {}
            }
        }

        state
    }

    pub fn load(path: &str) -> Option<Self> {
        std::fs::read_to_string(path).ok().map(|c| Self::parse(&c))
    }
}
