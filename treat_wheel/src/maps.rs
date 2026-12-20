use crate::sys;

#[derive(Clone, Debug)]
pub struct MapEntry {
    pub start: usize,
    pub end: usize,
    pub offset: usize,
    pub perms: i32,
    pub is_private: bool,
    pub dev: u64,
    pub inode: u64,
    pub path: Option<String>,
}

fn parse_hex(value: &str) -> Option<usize> {
    usize::from_str_radix(value, 16).ok()
}

pub fn parse_maps(path: &str) -> Vec<MapEntry> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(_) => {
            sys::ploge(&format!("MH: open {path}"));
            return Vec::new();
        }
    };

    let mut entries = Vec::new();

    for line in content.lines() {
        let mut fields = line.splitn(6, ' ');
        let Some(range) = fields.next() else {
            continue;
        };
        let Some(perms) = fields.next() else {
            continue;
        };
        let Some(offset) = fields.next() else {
            continue;
        };
        let Some(dev) = fields.next() else {
            continue;
        };
        let Some(inode) = fields.next() else {
            continue;
        };
        let rest = fields.next().unwrap_or("");

        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Some(start), Some(end), Some(offset)) =
            (parse_hex(start), parse_hex(end), parse_hex(offset))
        else {
            continue;
        };
        let Some((major, minor)) = dev.split_once(':') else {
            continue;
        };
        let (Ok(major), Ok(minor)) = (
            u32::from_str_radix(major, 16),
            u32::from_str_radix(minor, 16),
        ) else {
            continue;
        };
        let Ok(inode) = inode.parse::<u64>() else {
            continue;
        };

        let mut prot = 0;
        if perms.starts_with('r') {
            prot |= libc::PROT_READ;
        }
        if perms.as_bytes().get(1) == Some(&b'w') {
            prot |= libc::PROT_WRITE;
        }
        if perms.as_bytes().get(2) == Some(&b'x') {
            prot |= libc::PROT_EXEC;
        }

        let path = {
            let rest = rest.trim_start();
            if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            }
        };

        entries.push(MapEntry {
            start,
            end,
            offset,
            perms: prot,
            is_private: perms.as_bytes().get(3) == Some(&b'p'),
            dev: sys::makedev(major, minor),
            inode,
            path,
        });
    }

    entries
}

pub fn parse_mountinfo_targets(path: &str) -> Option<Vec<String>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(_) => {
            sys::ploge(&format!("RVU: open {path}"));
            return None;
        }
    };

    let mut targets = Vec::new();

    for line in content.lines() {
        let mut fields = line.split(' ');
        let _id = fields.next();
        let _parent = fields.next();
        let _dev = fields.next();
        let _root = fields.next();
        let Some(target) = fields.next() else {
            continue;
        };

        targets.push(target.to_string());
    }

    Some(targets)
}
