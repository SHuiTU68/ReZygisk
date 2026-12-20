use std::ffi::CString;
use std::os::raw::c_void;

use libc;

const PROP_VALUE_MAX: usize = 92;
const PA_MAGIC: u32 = 0x504f_5250;
const PA_VERSION: u32 = 0xfc6e_d0ab;
const PROP_BT_SIZE: usize = 20;
const PROP_INFO_VALUE_OFFSET: usize = 4;
const PROP_INFO_NAME_OFFSET: usize = 96;
const PROP_AREA_HEADER_SIZE: usize = 128;
const K_LONG_FLAG: u32 = 1 << 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Serialized,
    Split,
    PreSplit,
}

struct Area {
    path: String,
    data: *mut u8,
    size: usize,
    writable: bool,
}

unsafe impl Send for Area {}
unsafe impl Sync for Area {}

impl Drop for Area {
    fn drop(&mut self) {
        if !self.data.is_null() && self.size > 0 {
            unsafe { libc::munmap(self.data as *mut c_void, self.size) };
        }
    }
}

fn rd32(ptr: *const u8) -> u32 {
    unsafe { std::ptr::read_volatile(ptr as *const u32) }
}

fn wr32(ptr: *mut u8, value: u32) {
    unsafe { std::ptr::write_volatile(ptr as *mut u32, value) };
}

impl Area {
    fn open(path: &str) -> Option<Self> {
        let cpath = CString::new(path).ok()?;
        let mut fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        let mut writable = true;
        if fd == -1 {
            fd = unsafe {
                libc::open(
                    cpath.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            writable = false;
        }
        if fd == -1 {
            return None;
        }

        let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        if size < 0 || (size as usize) < PROP_AREA_HEADER_SIZE {
            unsafe { libc::close(fd) };
            return None;
        }
        let size = size as usize;

        let prot = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
        let map = unsafe { libc::mmap(std::ptr::null_mut(), size, prot, libc::MAP_SHARED, fd, 0) };
        unsafe { libc::close(fd) };

        if map == libc::MAP_FAILED {
            return None;
        }

        let data = map as *mut u8;
        let magic = rd32(unsafe { data.add(8) });
        let version = rd32(unsafe { data.add(12) });
        if magic != PA_MAGIC || version != PA_VERSION {
            unsafe { libc::munmap(data as *mut c_void, size) };
            return None;
        }

        Some(Self {
            path: path.to_string(),
            data,
            size,
            writable,
        })
    }

    fn data_ptr(&self) -> *mut u8 {
        unsafe { self.data.add(PROP_AREA_HEADER_SIZE) }
    }

    fn data_size(&self) -> usize {
        self.size - PROP_AREA_HEADER_SIZE
    }

    fn bytes_used(&self) -> u32 {
        rd32(self.data)
    }

    fn set_bytes_used(&self, value: u32) {
        wr32(self.data, value);
    }

    fn to_ptr(&self, off: u32) -> Option<*mut u8> {
        if off as usize > self.data_size() {
            return None;
        }
        Some(unsafe { self.data_ptr().add(off as usize) })
    }

    fn align4(v: usize) -> usize {
        (v + 3) & !3
    }

    fn alloc_obj(&self, size: usize) -> Option<u32> {
        let aligned = Self::align4(size);
        let used = self.bytes_used() as usize;
        if used + aligned > self.data_size() {
            return None;
        }
        self.set_bytes_used((used + aligned) as u32);
        Some(used as u32)
    }

    fn bt_namelen(bt: *const u8) -> u32 {
        rd32(bt)
    }

    fn bt_prop(bt: *const u8) -> u32 {
        rd32(unsafe { bt.add(4) })
    }

    fn bt_left(bt: *const u8) -> u32 {
        rd32(unsafe { bt.add(8) })
    }

    fn bt_right(bt: *const u8) -> u32 {
        rd32(unsafe { bt.add(12) })
    }

    fn bt_children(bt: *const u8) -> u32 {
        rd32(unsafe { bt.add(16) })
    }

    fn bt_name<'a>(bt: *const u8) -> &'a [u8] {
        let len = Self::bt_namelen(bt) as usize;
        unsafe { std::slice::from_raw_parts(bt.add(20), len) }
    }

    fn new_bt(&self, name: &[u8]) -> Option<u32> {
        let off = self.alloc_obj(PROP_BT_SIZE + name.len() + 1)?;
        let ptr = self.to_ptr(off)?;
        wr32(ptr, name.len() as u32);
        wr32(unsafe { ptr.add(4) }, 0);
        wr32(unsafe { ptr.add(8) }, 0);
        wr32(unsafe { ptr.add(12) }, 0);
        wr32(unsafe { ptr.add(16) }, 0);
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), ptr.add(20), name.len());
            *ptr.add(20 + name.len()) = 0;
        }
        Some(off)
    }

    fn new_info(&self, name: &str, value: &str) -> Option<u32> {
        if value.len() >= PROP_VALUE_MAX {
            return None;
        }
        let off = self.alloc_obj(PROP_INFO_NAME_OFFSET + name.len() + 1)?;
        let ptr = self.to_ptr(off)?;
        wr32(ptr, (value.len() as u32) << 24);
        unsafe {
            std::ptr::copy_nonoverlapping(
                value.as_ptr(),
                ptr.add(PROP_INFO_VALUE_OFFSET),
                value.len(),
            );
            *ptr.add(PROP_INFO_VALUE_OFFSET + value.len()) = 0;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                ptr.add(PROP_INFO_NAME_OFFSET),
                name.len(),
            );
            *ptr.add(PROP_INFO_NAME_OFFSET + name.len()) = 0;
        }
        Some(off)
    }

    fn find_bt(&self, mut cur: *mut u8, name: &[u8], alloc: bool) -> Option<*mut u8> {
        let namelen = name.len() as u32;
        loop {
            let cur_len = Self::bt_namelen(cur);
            let cmp = if namelen < cur_len {
                -1
            } else if namelen > cur_len {
                1
            } else {
                let cur_name = Self::bt_name(cur);
                match cur_name.cmp(name) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }
            };

            if cmp == 0 {
                return Some(cur);
            }

            let next_off = if cmp < 0 {
                Self::bt_left(cur)
            } else {
                Self::bt_right(cur)
            };

            if next_off != 0 {
                cur = self.to_ptr(next_off)?;
                continue;
            }

            if !alloc {
                return None;
            }

            let new_off = self.new_bt(name)?;
            let new_ptr = self.to_ptr(new_off)?;
            unsafe {
                if cmp < 0 {
                    wr32(cur.add(8), new_off);
                } else {
                    wr32(cur.add(12), new_off);
                }
            }
            return Some(new_ptr);
        }
    }

    fn traverse(&self, name: &str, alloc: bool) -> Option<*mut u8> {
        let mut cur = self.to_ptr(0)?;
        let mut rem = name.as_bytes();

        loop {
            let sep = rem.iter().position(|b| *b == b'.');
            let len = sep.unwrap_or(rem.len());
            if len == 0 {
                return None;
            }
            let segment = &rem[..len];

            let mut child_off = Self::bt_children(cur);
            if child_off == 0 {
                if !alloc {
                    return None;
                }
                child_off = self.new_bt(segment)?;
                wr32(unsafe { cur.add(16) }, child_off);
            }

            let child = self.to_ptr(child_off)?;
            cur = self.find_bt(child, segment, alloc)?;

            match sep {
                Some(pos) => rem = &rem[pos + 1..],
                None => break,
            }
        }

        Some(cur)
    }

    fn find_property(&self, name: &str, alloc: bool, value: &str) -> Option<*mut u8> {
        let node = self.traverse(name, alloc)?;
        let prop_off = Self::bt_prop(node);
        if prop_off != 0 {
            return self.to_ptr(prop_off);
        }
        if !alloc {
            return None;
        }
        let off = self.new_info(name, value)?;
        let ptr = self.to_ptr(off)?;
        wr32(unsafe { node.add(4) }, off);
        Some(ptr)
    }

    fn info_name<'a>(info: *const u8) -> &'a str {
        let ptr = unsafe { info.add(PROP_INFO_NAME_OFFSET) };
        let bytes = unsafe { std::ffi::CStr::from_ptr(ptr as *const libc::c_char) }.to_bytes();
        std::str::from_utf8(bytes).unwrap_or("")
    }

    fn info_value(&self, info: *const u8) -> String {
        let serial = rd32(info);
        let len = (serial >> 24) as usize;
        let is_long = (serial & K_LONG_FLAG) != 0;

        if is_long {
            let offset = rd32(unsafe { info.add(60) }) as usize;
            let ptr = unsafe { info.add(offset) };
            let bytes = unsafe { std::ffi::CStr::from_ptr(ptr as *const libc::c_char) }.to_bytes();
            return String::from_utf8_lossy(bytes).into_owned();
        }

        let ptr = if (serial & 1) != 0 {
            unsafe { self.data_ptr().add(PROP_BT_SIZE) }
        } else {
            unsafe { info.add(PROP_INFO_VALUE_OFFSET) }
        };
        let max = len.min(PROP_VALUE_MAX - 1);
        let bytes = unsafe { std::slice::from_raw_parts(ptr, max) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn find(&self, name: &str) -> Option<*mut u8> {
        let node = self.traverse(name, false)?;
        let prop_off = Self::bt_prop(node);
        if prop_off == 0 {
            return None;
        }
        self.to_ptr(prop_off)
    }

    fn add(&self, name: &str, value: &str) -> bool {
        if !self.writable {
            return false;
        }
        match self.find_property(name, true, value) {
            Some(info) => {
                // INFO: If a property already existed, prop_area_add leaves it untouched
                // (matching bionic's behaviour used by Treat Wheel).
                Self::info_name(info) == name && rd32(info) != 0
            }
            None => false,
        }
    }

    fn update(&self, info: *mut u8, name: &str, value: &str) -> bool {
        if !self.writable || value.len() >= PROP_VALUE_MAX {
            return false;
        }
        let serial = rd32(info);
        if (serial & K_LONG_FLAG) != 0 {
            return false;
        }

        let old_len = (serial >> 24) as usize;
        let backup = unsafe { self.data_ptr().add(PROP_BT_SIZE) };
        unsafe {
            let src = info.add(PROP_INFO_VALUE_OFFSET);
            let copy_len = (old_len + 1).min(PROP_VALUE_MAX);
            std::ptr::copy_nonoverlapping(src, backup, copy_len);
        }

        wr32(info, serial | 1);
        unsafe {
            std::ptr::write_bytes(info.add(PROP_INFO_VALUE_OFFSET), 0, PROP_VALUE_MAX);
            std::ptr::copy_nonoverlapping(
                value.as_ptr(),
                info.add(PROP_INFO_VALUE_OFFSET),
                value.len(),
            );
        }

        let new_serial = ((value.len() as u32) << 24)
            | if name.starts_with("ro.") {
                0
            } else {
                (serial + 1) & 0x00ff_ffff
            };
        wr32(info, new_serial);

        unsafe {
            std::ptr::write_bytes(backup, 0, PROP_VALUE_MAX);
        }

        futex_wake(info as *mut u32);
        true
    }

    fn delete(&self, name: &str) -> bool {
        if !self.writable {
            return false;
        }
        let Some(node) = self.traverse(name, false) else {
            return false;
        };
        let prop_off = Self::bt_prop(node);
        if prop_off == 0 {
            return false;
        }
        let Some(info) = self.to_ptr(prop_off) else {
            return false;
        };
        wr32(unsafe { node.add(4) }, 0);
        unsafe {
            std::ptr::write_bytes(info, 0, PROP_INFO_NAME_OFFSET);
        }
        true
    }

    fn for_each<F: FnMut(*mut u8)>(&self, f: &mut F) {
        let Some(root) = self.to_ptr(0) else {
            return;
        };
        self.for_each_rec(root, f);
    }

    fn for_each_rec<F: FnMut(*mut u8)>(&self, node: *mut u8, f: &mut F) {
        let left = Self::bt_left(node);
        if left != 0 {
            if let Some(ptr) = self.to_ptr(left) {
                self.for_each_rec(ptr, f);
            }
        }

        let prop = Self::bt_prop(node);
        if prop != 0 {
            if let Some(ptr) = self.to_ptr(prop) {
                f(ptr);
            }
        }

        let children = Self::bt_children(node);
        if children != 0 {
            if let Some(ptr) = self.to_ptr(children) {
                self.for_each_rec(ptr, f);
            }
        }

        let right = Self::bt_right(node);
        if right != 0 {
            if let Some(ptr) = self.to_ptr(right) {
                self.for_each_rec(ptr, f);
            }
        }
    }
}

fn futex_wake(addr: *mut u32) {
    unsafe {
        let _ = libc::syscall(
            libc::SYS_futex,
            addr as usize,
            libc::FUTEX_WAKE,
            i32::MAX as usize,
            0usize,
        );
    }
}

fn parse_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn cstr_at<'a>(bytes: &'a [u8], off: usize) -> Option<&'a str> {
    let rest = bytes.get(off..)?;
    let nul = rest.iter().position(|b| *b == 0)?;
    std::str::from_utf8(&rest[..nul]).ok()
}

struct PropInfoTrie<'a> {
    bytes: &'a [u8],
    contexts_offset: u32,
    root_offset: u32,
    size: u32,
}

impl<'a> PropInfoTrie<'a> {
    fn load(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < 24 {
            return None;
        }
        let contexts_offset = parse_u32(bytes, 12)?;
        let root_offset = parse_u32(bytes, 20)?;
        let size = parse_u32(bytes, 8)?;
        Some(Self {
            bytes,
            contexts_offset,
            root_offset,
            size,
        })
    }

    fn pia_u32(&self, off: u32) -> Option<u32> {
        if off as usize + 4 > self.bytes.len() {
            return None;
        }
        parse_u32(self.bytes, off as usize)
    }

    fn pia_str(&self, off: u32) -> Option<&'a str> {
        if off == 0 || off > self.size || off as usize >= self.bytes.len() {
            return None;
        }
        cstr_at(self.bytes, off as usize)
    }

    fn context(&self, index: u32) -> Option<&'a str> {
        let count_off = self.contexts_offset as usize;
        let num_contexts = parse_u32(self.bytes, count_off)?;
        if index >= num_contexts {
            return None;
        }
        let array_off = count_off + 4 + index as usize * 4;
        let str_off = parse_u32(self.bytes, array_off)?;
        self.pia_str(str_off)
    }

    fn trie_node(&self, off: u32) -> Option<usize> {
        if off == 0 || off > self.size || (off as usize + 28) > self.bytes.len() {
            return None;
        }
        Some(off as usize)
    }

    fn node_u32(&self, node: usize, field: usize) -> u32 {
        parse_u32(self.bytes, node + field).unwrap_or(0)
    }

    fn prop_entry(&self, node: usize) -> Option<(u32, u32, u32)> {
        let ent_off = self.node_u32(node, 0) as usize;
        if ent_off == 0 || ent_off + 16 > self.bytes.len() {
            return None;
        }
        let name_offset = parse_u32(self.bytes, ent_off)?;
        let namelen = parse_u32(self.bytes, ent_off + 4)?;
        let context_index = parse_u32(self.bytes, ent_off + 8)?;
        Some((name_offset, namelen, context_index))
    }

    fn prefix_entry(&self, node: usize, index: u32) -> Option<(u32, u32, u32)> {
        let entries_off = self.node_u32(node, 16) as usize;
        if entries_off == 0 {
            return None;
        }
        let entry_off = parse_u32(self.bytes, entries_off + index as usize * 4)? as usize;
        if entry_off == 0 || entry_off + 16 > self.bytes.len() {
            return None;
        }
        Some((
            parse_u32(self.bytes, entry_off)?,
            parse_u32(self.bytes, entry_off + 4)?,
            parse_u32(self.bytes, entry_off + 8)?,
        ))
    }

    fn exact_entry(&self, node: usize, index: u32) -> Option<(u32, u32, u32)> {
        let entries_off = self.node_u32(node, 24) as usize;
        if entries_off == 0 {
            return None;
        }
        let entry_off = parse_u32(self.bytes, entries_off + index as usize * 4)? as usize;
        if entry_off == 0 || entry_off + 16 > self.bytes.len() {
            return None;
        }
        Some((
            parse_u32(self.bytes, entry_off)?,
            parse_u32(self.bytes, entry_off + 4)?,
            parse_u32(self.bytes, entry_off + 8)?,
        ))
    }

    fn child_node_off(&self, node: usize, index: u32) -> Option<u32> {
        let children_off = self.node_u32(node, 8) as usize;
        if children_off == 0 {
            return None;
        }
        parse_u32(self.bytes, children_off + index as usize * 4)
    }

    fn check_prefix(&self, rest: &str, node: usize, ci: &mut u32) {
        let count = self.node_u32(node, 12);
        for i in 0..count {
            let Some((name_offset, namelen, context_index)) = self.prefix_entry(node, i) else {
                continue;
            };
            let Some(prefix) = self.pia_str(name_offset) else {
                continue;
            };
            let n = namelen as usize;
            if n <= rest.len()
                && prefix.as_bytes().len() >= n
                && rest.as_bytes()[..n] == prefix.as_bytes()[..n]
            {
                if context_index != u32::MAX {
                    *ci = context_index;
                }
                return;
            }
        }
    }

    fn resolve(&self, name: &str) -> Option<String> {
        let mut rci = u32::MAX;
        let mut node = self.trie_node(self.root_offset)?;
        let mut rest = name;

        loop {
            if let Some((_, _, context_index)) = self.prop_entry(node) {
                if context_index != u32::MAX {
                    rci = context_index;
                }
            }

            self.check_prefix(rest, node, &mut rci);

            let Some(sep) = rest.find('.') else {
                break;
            };
            let segment = &rest[..sep];

            let count = self.node_u32(node, 4) as i32;
            let mut lo = 0i32;
            let mut hi = count - 1;
            let mut found: Option<u32> = None;

            while hi >= lo {
                let mid = (hi + lo) / 2;
                let child = self.child_node_off(node, mid as u32).unwrap_or(0);
                let cmp = self.compare_child(child, segment);
                if cmp == 0 {
                    found = Some(child);
                    break;
                } else if cmp < 0 {
                    lo = mid + 1;
                } else {
                    hi = mid - 1;
                }
            }

            let Some(child) = found else {
                break;
            };
            let Some(next_node) = self.trie_node(child) else {
                break;
            };
            node = next_node;
            rest = &rest[sep + 1..];
        }

        let exact_count = self.node_u32(node, 20);
        for i in 0..exact_count {
            let Some((name_offset, _, context_index)) = self.exact_entry(node, i) else {
                continue;
            };
            if self.pia_str(name_offset) == Some(rest) {
                let ci = if context_index != u32::MAX {
                    context_index
                } else {
                    rci
                };
                return self.context(ci).map(|s| s.to_string());
            }
        }

        self.check_prefix(rest, node, &mut rci);
        if rci == u32::MAX {
            None
        } else {
            self.context(rci).map(|s| s.to_string())
        }
    }

    fn compare_child(&self, child_off: u32, segment: &str) -> i32 {
        let Some(child_node) = self.trie_node(child_off) else {
            return -1;
        };
        let Some((name_offset, namelen, _)) = self.prop_entry(child_node) else {
            return -1;
        };
        let Some(child_name) = self.pia_str(name_offset) else {
            return -1;
        };

        let a = child_name.as_bytes();
        let b = segment.as_bytes();
        let min = a.len().min(b.len()).min(segment.len());
        for i in 0..min {
            if a[i] != b[i] {
                return if a[i] < b[i] { -1 } else { 1 };
            }
        }
        // NOTE: strncmp semantics: if all compared bytes equal, a shorter child
        // string is considered smaller when NUL is reached before segment ends.
        if a.len() < segment.len() {
            return -1;
        }
        if a.len() > segment.len() && namelen as usize > segment.len() {
            return 1;
        }
        0
    }
}

pub struct PropManager {
    mode: Mode,
    dir: String,
    areas: Vec<Area>,
    serial_area: Option<usize>,
    context_entries: Vec<(String, String)>,
    property_info: Option<Vec<u8>>,
}

impl PropManager {
    pub fn new() -> Option<Self> {
        let path = "/dev/__properties__";
        let meta = std::fs::metadata(path).ok()?;

        let mut manager = Self {
            mode: Mode::PreSplit,
            dir: path.to_string(),
            areas: Vec::new(),
            serial_area: None,
            context_entries: Vec::new(),
            property_info: None,
        };

        if meta.is_dir() {
            let info_path = format!("{path}/property_info");
            if let Ok(bytes) = std::fs::read(&info_path) {
                manager.property_info = Some(bytes);
                manager.mode = Mode::Serialized;
            } else {
                manager.mode = Mode::Split;
                manager.load_property_contexts();
            }

            for entry in std::fs::read_dir(path).ok()? {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "property_info" {
                    continue;
                }
                let full = format!("{path}/{name}");
                let Some(area) = Area::open(&full) else {
                    continue;
                };
                let index = manager.areas.len();
                if name == "properties_serial" {
                    manager.serial_area = Some(index);
                }
                manager.areas.push(area);
            }

            if manager.serial_area.is_none() {
                let serial_path = format!("{path}/properties_serial");
                if let Some(area) = Area::open(&serial_path) {
                    manager.serial_area = Some(manager.areas.len());
                    manager.areas.push(area);
                }
            }
        } else {
            manager.mode = Mode::PreSplit;
            let area = Area::open(path)?;
            manager.serial_area = Some(0);
            manager.areas.push(area);
        }

        Some(manager)
    }

    pub fn init(&mut self) {
        let _ = self.areas.first();
    }

    fn load_property_contexts(&mut self) {
        let candidates = ["/property_contexts"];
        let mut loaded = false;

        for path in candidates {
            if self.load_context_file(path) {
                loaded = true;
                break;
            }
        }

        if !loaded {
            if std::fs::metadata("/system/etc/selinux/plat_property_contexts").is_ok() {
                self.load_context_file("/system/etc/selinux/plat_property_contexts");
                if std::fs::metadata("/vendor/etc/selinux/vendor_property_contexts").is_ok() {
                    self.load_context_file("/vendor/etc/selinux/vendor_property_contexts");
                } else {
                    self.load_context_file("/vendor/etc/selinux/nonplat_property_contexts");
                }
            } else {
                self.load_context_file("/plat_property_contexts");
                if std::fs::metadata("/vendor_property_contexts").is_ok() {
                    self.load_context_file("/vendor_property_contexts");
                } else {
                    self.load_context_file("/nonplat_property_contexts");
                }
            }
        }

        self.context_entries.sort_by(|a, b| {
            let a_wild = a.0 == "*";
            let b_wild = b.0 == "*";
            if a_wild != b_wild {
                a_wild.cmp(&b_wild)
            } else {
                b.0.len().cmp(&a.0.len())
            }
        });
    }

    fn load_context_file(&mut self, path: &str) -> bool {
        let Ok(content) = std::fs::read_to_string(path) else {
            return false;
        };

        for line in content.lines() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(prefix) = parts.next() else {
                continue;
            };
            let Some(context) = parts.next() else {
                continue;
            };
            if prefix.starts_with("ctl.") {
                continue;
            }
            self.context_entries
                .push((prefix.to_string(), context.to_string()));
        }

        true
    }

    fn resolve_context(&self, name: &str) -> Option<String> {
        match self.mode {
            Mode::Serialized => {
                let bytes = self.property_info.as_ref()?;
                let trie = PropInfoTrie::load(bytes)?;
                trie.resolve(name)
            }
            Mode::Split => {
                for (prefix, context) in &self.context_entries {
                    if prefix == "*" || name.starts_with(prefix) {
                        return Some(context.clone());
                    }
                }
                None
            }
            Mode::PreSplit => None,
        }
    }

    fn area_index_for_context(&self, context: &str) -> Option<usize> {
        let target = format!("{}/{}", self.dir, context);
        self.areas.iter().position(|area| area.path == target)
    }

    fn resolve_area(&self, name: &str) -> Option<usize> {
        if self.mode == Mode::PreSplit {
            return Some(0);
        }
        let context = self.resolve_context(name)?;
        self.area_index_for_context(&context)
    }

    fn find_prop(&self, name: &str) -> Option<(usize, *mut u8)> {
        if let Some(index) = self.resolve_area(name) {
            if let Some(info) = self.areas.get(index).and_then(|area| area.find(name)) {
                return Some((index, info));
            }
        }

        for (index, area) in self.areas.iter().enumerate() {
            if let Some(info) = area.find(name) {
                return Some((index, info));
            }
        }

        None
    }

    pub fn get(&mut self, name: &str) -> String {
        let Some((index, info)) = self.find_prop(name) else {
            return String::new();
        };
        self.areas[index].info_value(info)
    }

    pub fn set(&mut self, name: &str, value: &str) {
        if let Some((index, info)) = self.find_prop(name) {
            if self.areas[index].update(info, name, value) {
                self.bump_serial();
            }
            return;
        }

        let Some(index) = self.resolve_area(name) else {
            return;
        };
        let Some(area) = self.areas.get(index) else {
            return;
        };
        if area.add(name, value) {
            self.bump_serial();
        }
    }

    pub fn delete(&mut self, name: &str) {
        if let Some((index, _)) = self.find_prop(name) {
            if self.areas[index].delete(name) {
                self.bump_serial();
            }
        }
    }

    pub fn set_if_diff(&mut self, name: &str, value: &str) {
        let current = self.get(name);
        if current.is_empty() {
            return;
        }
        if current != value {
            self.set(name, value);
        }
    }

    pub fn set_if_match(&mut self, name: &str, value: &str, needle: &str) {
        let current = self.get(name);
        if current.is_empty() {
            return;
        }
        if current == needle {
            self.set(name, value);
        }
    }

    pub fn delete_if_exist(&mut self, name: &str) {
        let current = self.get(name);
        if current.is_empty() {
            return;
        }
        self.delete(name);
    }

    pub fn check_equal(&mut self, name: &str, value: &str) -> bool {
        self.get(name) == value
    }

    pub fn compact(&mut self) -> bool {
        true
    }

    pub fn fix_serials(&mut self) {
        let mut updates: Vec<(usize, *mut u8, String, String)> = Vec::new();

        for (index, area) in self.areas.iter().enumerate() {
            area.for_each(&mut |info| {
                let name = Area::info_name(info);
                if !name.starts_with("ro.") {
                    return;
                }
                let serial = rd32(info);
                if (serial & K_LONG_FLAG) != 0 {
                    return;
                }
                let value = area.info_value(info);
                updates.push((index, info, name.to_string(), value));
            });
        }

        let mut changed = false;
        for (index, info, name, value) in updates {
            if self.areas[index].update(info, &name, &value) {
                changed = true;
            }
        }

        if changed {
            self.bump_serial();
        }
    }

    fn bump_serial(&self) {
        let Some(index) = self.serial_area else {
            return;
        };
        let Some(area) = self.areas.get(index) else {
            return;
        };
        if !area.writable {
            return;
        }
        let serial_ptr = unsafe { area.data.add(4) };
        let serial = rd32(serial_ptr).wrapping_add(1);
        wr32(serial_ptr, serial);
        futex_wake(serial_ptr as *mut u32);
    }
}
