use std::ffi::CStr;
use std::os::raw::{c_int, c_void};

#[cfg(target_pointer_width = "32")]
use libc::Elf32_Phdr;

use crate::sys;

const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_HASH: u32 = 5;
const SHT_DYNSYM: u32 = 11;
const SHT_GNU_HASH: u32 = 0x6ffffff6;

const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STT_GNU_IFUNC: u8 = 10;
const SHN_UNDEF: u16 = 0;

const PT_LOAD: u32 = 1;

#[derive(Clone, Copy, Debug)]
struct Section {
    sh_type: u32,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_entsize: u64,
    sh_name: u32,
}

#[derive(Clone, Copy, Debug)]
struct Symbol {
    st_name: u32,
    st_value: u64,
    st_size: u64,
    st_info: u8,
    st_shndx: u16,
}

impl Symbol {
    fn sym_type(&self) -> u8 {
        self.st_info & 0xf
    }
}

#[derive(Clone, Copy)]
struct HashTable {
    nbucket: u32,
    nchain: u32,
    bucket_offset: usize,
    chain_offset: usize,
}

#[derive(Clone, Copy)]
struct GnuHashTable {
    nbucket: u32,
    symndx: u32,
    bloom_size: u32,
    shift2: u32,
    bloom_offset: usize,
    bucket_offset: usize,
    chain_offset: usize,
}

pub struct ElfImage {
    data: Vec<u8>,
    pub elf: String,
    pub base: usize,
    is64: bool,
    bias: i64,
    dynsym: Option<Section>,
    dynstr: Option<Section>,
    symtab: Option<Section>,
    symstr: Option<Section>,
    hash: Option<HashTable>,
    gnu_hash: Option<GnuHashTable>,
}

impl ElfImage {
    fn read_u16_at(&self, off: usize) -> Option<u16> {
        let bytes = self.data.get(off..off + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32_at(&self, off: usize) -> Option<u32> {
        let bytes = self.data.get(off..off + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64_at(&self, off: usize) -> Option<u64> {
        let bytes = self.data.get(off..off + 8)?;
        Some(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_ptr_at(&self, off: usize) -> Option<u64> {
        if self.is64 {
            self.read_u64_at(off)
        } else {
            self.read_u32_at(off).map(|v| v as u64)
        }
    }

    fn sym_size(&self) -> usize {
        if self.is64 {
            24
        } else {
            16
        }
    }

    fn parse_symbol(&self, off: usize) -> Option<Symbol> {
        if self.is64 {
            Some(Symbol {
                st_name: self.read_u32_at(off)?,
                st_value: self.read_u64_at(off + 8)?,
                st_size: self.read_u64_at(off + 16)?,
                st_info: *self.data.get(off + 4)?,
                st_shndx: self.read_u16_at(off + 6)?,
            })
        } else {
            Some(Symbol {
                st_name: self.read_u32_at(off)?,
                st_value: self.read_u32_at(off + 4)? as u64,
                st_size: self.read_u32_at(off + 8)? as u64,
                st_info: *self.data.get(off + 12)?,
                st_shndx: self.read_u16_at(off + 14)?,
            })
        }
    }

    fn dynsym_count(&self) -> u32 {
        let Some(sec) = self.dynsym else {
            return 0;
        };
        let entsize = if sec.sh_entsize > 0 {
            sec.sh_entsize as usize
        } else {
            self.sym_size()
        };
        (sec.sh_size as usize / entsize) as u32
    }

    fn symbol_at(&self, sec: Section, index: u32) -> Option<Symbol> {
        let entsize = if sec.sh_entsize > 0 {
            sec.sh_entsize as usize
        } else {
            self.sym_size()
        };
        let off = (sec.sh_offset as usize).checked_add((index as usize).checked_mul(entsize)?)?;
        self.parse_symbol(off)
    }

    fn string_at(&self, sec: Section, offset: u32) -> Option<&str> {
        if offset as u64 >= sec.sh_size {
            return None;
        }
        let start = (sec.sh_offset as usize).checked_add(offset as usize)?;
        let max_len = (sec.sh_size - offset as u64) as usize;
        let bytes = self.data.get(start..start + max_len)?;
        let nul = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..nul]).ok()
    }

    fn data_cstr(&self, offset: usize) -> Option<&str> {
        let bytes = self.data.get(offset..)?;
        let nul = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..nul]).ok()
    }

    pub fn create(name: &str, base: Option<usize>) -> Option<Self> {
        let (found_base, found_name) = match base {
            Some(base) => (base, name.to_string()),
            None => match find_module_base(name) {
                Some(result) => result,
                None => {
                    sys::loge(format!(
                        "Failed to find module base for {name} using dl_iterate_phdr"
                    ));
                    return None;
                }
            },
        };

        let data = match std::fs::read(&found_name) {
            Ok(data) => data,
            Err(_) => {
                sys::loge(format!("failed to open {found_name}"));
                return None;
            }
        };

        if data.len() <= 16 {
            sys::loge(format!("Invalid file size {} for {found_name}", data.len()));
            return None;
        }

        if data.get(0..4) != Some(b"\x7fELF") {
            sys::loge(format!("Invalid ELF header for {found_name}"));
            return None;
        }

        let is64 = data.get(4).copied() == Some(2);
        let mut image = Self {
            data,
            elf: found_name.clone(),
            base: found_base,
            is64,
            bias: 0,
            dynsym: None,
            dynstr: None,
            symtab: None,
            symstr: None,
            hash: None,
            gnu_hash: None,
        };

        image.parse_headers();
        Some(image)
    }

    fn parse_headers(&mut self) {
        let (e_shoff, e_shentsize, e_shnum, e_shstrndx, e_phoff, e_phentsize, e_phnum) =
            if self.is64 {
                (
                    self.read_u64_at(40).unwrap_or(0) as usize,
                    self.read_u16_at(58).unwrap_or(0) as usize,
                    self.read_u16_at(60).unwrap_or(0) as usize,
                    self.read_u16_at(62).unwrap_or(0) as usize,
                    self.read_u64_at(32).unwrap_or(0) as usize,
                    self.read_u16_at(54).unwrap_or(0) as usize,
                    self.read_u16_at(56).unwrap_or(0) as usize,
                )
            } else {
                (
                    self.read_u32_at(32).unwrap_or(0) as usize,
                    self.read_u16_at(46).unwrap_or(0) as usize,
                    self.read_u16_at(48).unwrap_or(0) as usize,
                    self.read_u16_at(50).unwrap_or(0) as usize,
                    self.read_u32_at(28).unwrap_or(0) as usize,
                    self.read_u16_at(42).unwrap_or(0) as usize,
                    self.read_u16_at(44).unwrap_or(0) as usize,
                )
            };

        let mut sections = Vec::new();
        if e_shoff > 0 && e_shentsize > 0 && e_shnum > 0 {
            for i in 0..e_shnum {
                let off = e_shoff + i * e_shentsize;
                let section = if self.is64 {
                    Section {
                        sh_name: self.read_u32_at(off).unwrap_or(0),
                        sh_type: self.read_u32_at(off + 4).unwrap_or(0),
                        sh_offset: self.read_u64_at(off + 24).unwrap_or(0),
                        sh_size: self.read_u64_at(off + 32).unwrap_or(0),
                        sh_link: self.read_u32_at(off + 40).unwrap_or(0),
                        sh_entsize: self.read_u64_at(off + 56).unwrap_or(0),
                    }
                } else {
                    Section {
                        sh_name: self.read_u32_at(off).unwrap_or(0),
                        sh_type: self.read_u32_at(off + 4).unwrap_or(0),
                        sh_offset: self.read_u32_at(off + 16).unwrap_or(0) as u64,
                        sh_size: self.read_u32_at(off + 20).unwrap_or(0) as u64,
                        sh_link: self.read_u32_at(off + 24).unwrap_or(0),
                        sh_entsize: self.read_u32_at(off + 36).unwrap_or(0) as u64,
                    }
                };
                sections.push(section);
            }
        }

        let shstrtab = sections.get(e_shstrndx).copied();
        let data_ref = &self.data;
        let section_name = |section: &Section| -> Option<String> {
            let shstr = shstrtab?;
            if section.sh_name as u64 >= shstr.sh_size {
                return None;
            }
            let start = shstr.sh_offset as usize + section.sh_name as usize;
            let bytes = data_ref.get(start..)?;
            let nul = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            std::str::from_utf8(&bytes[..nul])
                .ok()
                .map(|s| s.to_string())
        };

        for section in &sections {
            match section.sh_type {
                SHT_DYNSYM => {
                    if self.dynsym.is_none() {
                        self.dynsym = Some(*section);
                        if let Some(linked) = sections.get(section.sh_link as usize) {
                            if linked.sh_type == SHT_STRTAB {
                                self.dynstr = Some(*linked);
                            }
                        }
                    }
                }
                SHT_SYMTAB => {
                    if section_name(section).as_deref() == Some(".symtab") {
                        self.symtab = Some(*section);
                        if let Some(linked) = sections.get(section.sh_link as usize) {
                            if linked.sh_type == SHT_STRTAB {
                                self.symstr = Some(*linked);
                            }
                        }
                    }
                }
                SHT_HASH => {
                    let off = section.sh_offset as usize;
                    if section.sh_size >= 8 {
                        if let (Some(nbucket), Some(nchain)) =
                            (self.read_u32_at(off), self.read_u32_at(off + 4))
                        {
                            let needed = 8usize
                                + (nbucket as usize + nchain as usize) * std::mem::size_of::<u32>();
                            if nbucket > 0 && section.sh_size as usize >= needed {
                                self.hash = Some(HashTable {
                                    nbucket,
                                    nchain,
                                    bucket_offset: off + 8,
                                    chain_offset: off + 8 + nbucket as usize * 4,
                                });
                            }
                        }
                    }
                }
                SHT_GNU_HASH => {
                    let off = section.sh_offset as usize;
                    if section.sh_size >= 16 {
                        if let (Some(nbucket), Some(symndx), Some(bloom_size), Some(shift2)) = (
                            self.read_u32_at(off),
                            self.read_u32_at(off + 4),
                            self.read_u32_at(off + 8),
                            self.read_u32_at(off + 12),
                        ) {
                            let bloom_bytes = bloom_size as usize * std::mem::size_of::<usize>();
                            let bucket_bytes = nbucket as usize * 4;
                            if nbucket > 0 && bloom_size > 0 {
                                let bloom_off = off + 16;
                                let bucket_off = bloom_off + bloom_bytes;
                                let chain_off = bucket_off + bucket_bytes;
                                if chain_off <= off + section.sh_size as usize {
                                    self.gnu_hash = Some(GnuHashTable {
                                        nbucket,
                                        symndx,
                                        bloom_size,
                                        shift2,
                                        bloom_offset: bloom_off,
                                        bucket_offset: bucket_off,
                                        chain_offset: chain_off,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if e_phoff > 0 && e_phentsize > 0 && e_phnum > 0 {
            let mut bias_set = false;
            let mut first_load: Option<i64> = None;
            for i in 0..e_phnum {
                let off = e_phoff + i * e_phentsize;
                let p_type = self.read_u32_at(off).unwrap_or(0);
                if p_type != PT_LOAD {
                    continue;
                }
                let (p_offset, p_vaddr) = if self.is64 {
                    (
                        self.read_u64_at(off + 8).unwrap_or(0) as i64,
                        self.read_u64_at(off + 16).unwrap_or(0) as i64,
                    )
                } else {
                    (
                        self.read_u32_at(off + 4).unwrap_or(0) as i64,
                        self.read_u32_at(off + 8).unwrap_or(0) as i64,
                    )
                };
                let bias = p_vaddr - p_offset;
                if first_load.is_none() {
                    first_load = Some(bias);
                }
                if p_offset == 0 {
                    self.bias = bias;
                    bias_set = true;
                }
            }
            if !bias_set {
                self.bias = first_load.unwrap_or(0);
            }
        }
    }

    fn gnu_hash(name: &str) -> u32 {
        let mut h: u32 = 5381;
        for b in name.bytes() {
            h = h.wrapping_shl(5).wrapping_add(h).wrapping_add(b as u32);
        }
        h
    }

    fn elf_hash(name: &str) -> u32 {
        let mut h: u32 = 0;
        for b in name.bytes() {
            h = h.wrapping_shl(4).wrapping_add(b as u32);
            let g = h & 0xf000_0000;
            if g != 0 {
                h ^= g >> 24;
            }
            h &= !g;
        }
        h
    }

    fn lookup_gnu(&self, name: &str) -> Option<(u64, u8)> {
        let table = self.gnu_hash?;
        let dynsym_sec = self.dynsym?;
        let dynstr_sec = self.dynstr?;

        if table.nbucket == 0 || table.bloom_size == 0 {
            return None;
        }

        let hash = Self::gnu_hash(name);
        let bits = std::mem::size_of::<usize>() as u32 * 8;
        let bloom_idx = ((hash / bits) % table.bloom_size) as usize;
        let bloom_word =
            self.read_ptr_at(table.bloom_offset + bloom_idx * std::mem::size_of::<usize>())?;
        let mask =
            (1u64.wrapping_shl(hash % bits)) | (1u64.wrapping_shl((hash >> table.shift2) % bits));
        if (bloom_word & mask) != mask {
            return None;
        }

        let mut sym_index =
            self.read_u32_at(table.bucket_offset + ((hash % table.nbucket) as usize * 4))?;
        if sym_index < table.symndx {
            return None;
        }

        let dynsym_count = self.dynsym_count();
        let mut chain_val =
            self.read_u32_at(table.chain_offset + ((sym_index - table.symndx) as usize * 4))?;
        if sym_index >= dynsym_count {
            return None;
        }

        loop {
            if sym_index >= dynsym_count {
                return None;
            }
            let sym = self.symbol_at(dynsym_sec, sym_index)?;
            let sym_name = self.string_at(dynstr_sec, sym.st_name);
            if (((chain_val ^ hash) >> 1) == 0)
                && sym_name == Some(name)
                && sym.st_shndx != SHN_UNDEF
            {
                return Some((sym.st_value, sym.sym_type()));
            }

            if (chain_val & 1) != 0 {
                break;
            }

            sym_index += 1;
            chain_val =
                self.read_u32_at(table.chain_offset + ((sym_index - table.symndx) as usize * 4))?;
        }

        None
    }

    fn lookup_elf(&self, name: &str) -> Option<(u64, u8)> {
        let table = self.hash?;
        let dynsym_sec = self.dynsym?;
        let dynstr_sec = self.dynstr?;
        if table.nbucket == 0 {
            return None;
        }

        let hash = Self::elf_hash(name);
        let mut n =
            self.read_u32_at(table.bucket_offset + ((hash % table.nbucket) as usize * 4))?;
        let mut guard = 0usize;
        while n != 0 {
            if n >= self.dynsym_count() || guard > table.nchain as usize + 1 {
                break;
            }
            let sym = self.symbol_at(dynsym_sec, n)?;
            if self.string_at(dynstr_sec, sym.st_name) == Some(name) && sym.st_shndx != SHN_UNDEF {
                return Some((sym.st_value, sym.sym_type()));
            }
            n = self.read_u32_at(table.chain_offset + (n as usize * 4))?;
            guard += 1;
        }

        None
    }

    fn lookup_linear(&self, name: &str, prefix: bool) -> Option<(u64, u8)> {
        let symtab_sec = self.symtab?;
        let symstr_sec = self.symstr?;
        let entsize = if symtab_sec.sh_entsize > 0 {
            symtab_sec.sh_entsize as usize
        } else {
            self.sym_size()
        };
        let count = symtab_sec.sh_size as usize / entsize;

        for i in 0..count {
            let off = symtab_sec.sh_offset as usize + i * entsize;
            let Some(sym) = self.parse_symbol(off) else {
                continue;
            };
            if sym.st_shndx == SHN_UNDEF || sym.st_name == 0 || sym.st_size == 0 {
                continue;
            }
            let sym_type = sym.sym_type();
            if sym_type != STT_FUNC && sym_type != STT_OBJECT {
                continue;
            }
            let Some(sym_name) = self.string_at(symstr_sec, sym.st_name) else {
                continue;
            };
            let matched = if prefix {
                !name.is_empty() && sym_name.starts_with(name)
            } else {
                sym_name == name
            };
            if matched {
                return Some((sym.st_value, sym_type));
            }
        }

        None
    }

    fn get_symbol_offset(&self, name: &str, prefix: bool) -> Option<(u64, u8)> {
        if !prefix {
            if let Some(result) = self.lookup_gnu(name) {
                return Some(result);
            }
            if let Some(result) = self.lookup_elf(name) {
                return Some(result);
            }
        }

        self.lookup_linear(name, prefix)
    }

    fn handle_ifunc(&self, offset: u64) -> usize {
        let resolver_addr = (self.base as i64 + offset as i64 - self.bias) as usize;
        if resolver_addr == 0 {
            return 0;
        }

        #[cfg(target_arch = "aarch64")]
        unsafe {
            #[repr(C)]
            struct IfuncArg {
                size: u64,
                hwcap: u64,
                hwcap2: u64,
            }
            const IFUNC_ARG_HWCAP: u64 = 1u64 << 62;
            let hwcap = libc::getauxval(16) as u64;
            let hwcap2 = libc::getauxval(26) as u64;
            let mut args = IfuncArg {
                size: std::mem::size_of::<IfuncArg>() as u64,
                hwcap,
                hwcap2,
            };
            let f: unsafe extern "C" fn(u64, *mut IfuncArg) -> usize =
                std::mem::transmute(resolver_addr);
            f(hwcap | IFUNC_ARG_HWCAP, &mut args)
        }

        #[cfg(target_arch = "arm")]
        unsafe {
            let hwcap = libc::getauxval(16) as usize;
            let f: unsafe extern "C" fn(usize) -> usize = std::mem::transmute(resolver_addr);
            f(hwcap)
        }

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        unsafe {
            let f: unsafe extern "C" fn() -> usize = std::mem::transmute(resolver_addr);
            f()
        }
    }

    pub fn get_symb_address(&self, name: &str) -> usize {
        let Some((offset, sym_type)) = self.get_symbol_offset(name, false) else {
            return 0;
        };
        if offset == 0 {
            return 0;
        }
        if sym_type == STT_GNU_IFUNC {
            return self.handle_ifunc(offset);
        }
        (self.base as i64 + offset as i64 - self.bias) as usize
    }

    pub fn get_symb_address_by_prefix(&self, prefix: &str) -> usize {
        let Some((offset, sym_type)) = self.get_symbol_offset(prefix, true) else {
            return 0;
        };
        if offset == 0 {
            return 0;
        }
        if sym_type == STT_GNU_IFUNC {
            return self.handle_ifunc(offset);
        }
        (self.base as i64 + offset as i64 - self.bias) as usize
    }

    pub fn get_symb_value_by_prefix(&self, prefix: &str) -> usize {
        let address = self.get_symb_address_by_prefix(prefix);
        if address == 0 {
            return 0;
        }
        unsafe { *(address as *const usize) }
    }
}

struct BaseSearch {
    needle: Vec<u8>,
    base: Option<usize>,
    name: Option<String>,
}

unsafe extern "C" fn base_cb(
    info: *mut libc::dl_phdr_info,
    _size: usize,
    data: *mut c_void,
) -> c_int {
    let search = &mut *(data as *mut BaseSearch);
    let info = &*info;
    if info.dlpi_name.is_null() {
        return 0;
    }
    let name = CStr::from_ptr(info.dlpi_name).to_bytes();
    if name
        .windows(search.needle.len())
        .any(|w| w == search.needle.as_slice())
    {
        search.base = Some(info.dlpi_addr as usize);
        search.name = Some(
            CStr::from_ptr(info.dlpi_name)
                .to_string_lossy()
                .into_owned(),
        );
        return 1;
    }
    0
}

pub fn find_module_base(needle: &str) -> Option<(usize, String)> {
    let mut search = BaseSearch {
        needle: needle.as_bytes().to_vec(),
        base: None,
        name: None,
    };

    unsafe {
        libc::dl_iterate_phdr(Some(base_cb), &mut search as *mut BaseSearch as *mut c_void);
    }

    Some((search.base?, search.name?))
}

pub fn find_linker_name() -> Option<String> {
    struct Search {
        name: Option<String>,
    }

    unsafe extern "C" fn cb(
        info: *mut libc::dl_phdr_info,
        _size: usize,
        data: *mut c_void,
    ) -> c_int {
        let search = &mut *(data as *mut Search);
        let info = &*info;
        if info.dlpi_name.is_null() {
            return 0;
        }
        let name = CStr::from_ptr(info.dlpi_name).to_string_lossy();
        if name.contains("/linker") {
            search.name = Some(name.into_owned());
            return 1;
        }
        0
    }

    let mut search = Search { name: None };
    unsafe {
        libc::dl_iterate_phdr(Some(cb), &mut search as *mut Search as *mut c_void);
    }
    search.name
}

pub fn dladdr_name(address: usize) -> Option<String> {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::dladdr(address as *const c_void, &mut info) };
    if ret == 0 || info.dli_fname.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(info.dli_fname) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TwMemInfo {
    pub start: usize,
    pub size: usize,
}

extern "C" {
    static __ehdr_start: u8;
}

pub fn tw_get_mem_info() -> TwMemInfo {
    unsafe {
        let base = &__ehdr_start as *const u8 as usize;
        if base == 0 {
            sys::loge("Invalid in-memory ELF header");
            return TwMemInfo::default();
        }

        let ident = std::slice::from_raw_parts(base as *const u8, 4);
        if ident != b"\x7fELF" {
            sys::loge("Invalid in-memory ELF header");
            return TwMemInfo::default();
        }

        #[cfg(target_pointer_width = "64")]
        let (e_phoff, e_phentsize, e_phnum, ehdr_size) = {
            let e_phoff = ((base + 32) as *const u64).read_unaligned();
            let e_phentsize = ((base + 54) as *const u16).read_unaligned();
            let e_phnum = ((base + 56) as *const u16).read_unaligned();
            (e_phoff as usize, e_phentsize as usize, e_phnum as usize, 64usize)
        };
        #[cfg(target_pointer_width = "32")]
        let (e_phoff, e_phentsize, e_phnum, ehdr_size) = {
            let e_phoff = ((base + 28) as *const u32).read_unaligned();
            let e_phentsize = ((base + 42) as *const u16).read_unaligned();
            let e_phnum = ((base + 44) as *const u16).read_unaligned();
            (e_phoff as usize, e_phentsize as usize, e_phnum as usize, 52usize)
        };

        #[cfg(target_pointer_width = "64")]
        let phdr_size = std::mem::size_of::<libc::Elf64_Phdr>();
        #[cfg(target_pointer_width = "32")]
        let phdr_size = std::mem::size_of::<libc::Elf32_Phdr>();

        if e_phentsize != phdr_size || e_phnum == 0 || e_phoff < ehdr_size {
            sys::loge("Invalid in-memory ELF header");
            return TwMemInfo::default();
        }

        let phdrs = base.wrapping_add(e_phoff);
        let mut lo = usize::MAX;
        let mut hi = 0usize;

        for i in 0..e_phnum {
            #[cfg(target_pointer_width = "64")]
            let p = &*((phdrs + i * e_phentsize) as *const libc::Elf64_Phdr);
            #[cfg(target_pointer_width = "32")]
            let p = &*((phdrs + i * e_phentsize) as *const libc::Elf32_Phdr);

            if p.p_type != PT_LOAD {
                continue;
            }

            let start = base.wrapping_add(p.p_vaddr as usize);
            let end = start.wrapping_add(p.p_memsz as usize);
            lo = lo.min(start);
            hi = hi.max(end);
        }

        if lo == usize::MAX || hi <= lo {
            sys::loge("Failed to find a loaded segment in the in-memory ELF header");
            return TwMemInfo::default();
        }

        let page = sys::page_size();
        let start = lo & !(page - 1);
        let end = sys::align_up(hi, page);

        TwMemInfo {
            start,
            size: end - start,
        }
    }
}
