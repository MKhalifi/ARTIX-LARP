//! The process's modules: which one an address is in, and the unwind tables of those that are
//! looked into. The title's are ranges and nothing more: no byte of them is read.

use std::collections::HashMap;
use std::sync::Arc;

use super::unwind::{self, Unwind};

/// What is done with a module's addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// This executable: addresses are recorded, to be named by the report.
    Ours,
    /// The title's images: the name and offsets alone are recorded. Nothing of them is read.
    Title,
    /// A library of Windows' with names the report can give: the function's start is recorded.
    Named,
    /// Any other library of Windows', the driver's, ours: the module alone is recorded; walked through.
    Plain,
    /// Anything from elsewhere (the game's folder): the name and offsets alone; not read, so a walk
    /// ends there.
    Closed,
}

impl Kind {
    pub(super) fn letter(self) -> char {
        match self {
            Kind::Ours => 'o',
            Kind::Title => 't',
            Kind::Named => 'n',
            Kind::Plain => 'p',
            Kind::Closed => 'c',
        }
    }
}

#[derive(Debug)]
pub(super) struct Module {
    pub name: String,
    pub kind: Kind,
    pub base: u64,
    pub size: u32,
    /// The header's time stamp (0 for those that are not looked into).
    pub stamp: u32,
    /// `.pdata`: (first byte, byte after the last, unwind information), sorted.
    functions: Vec<[u32; 3]>,
    /// Unwind information read so far, by its offset.
    known: HashMap<u32, Option<Arc<Unwind>>>,
}

/// A read of this process's memory that fails where nothing is readable, instead of faulting (a
/// fault would go to the write guards' handler, which takes locks). The bytes read.
pub(super) fn peek(address: u64, buffer: *mut u8, bytes: usize) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut got = 0usize;
    // SAFETY: the caller's buffer holds `bytes`; the source may be anything.
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            buffer.cast(),
            bytes,
            &mut got,
        )
    };
    got
}

pub(super) fn peek_into(address: u64, buffer: &mut [u8]) -> bool {
    peek(address, buffer.as_mut_ptr(), buffer.len()) == buffer.len()
}

/// Windows' libraries whose exported names say something (`ntdll!NtGetWriteWatch`).
const NAMED: [&str; 8] = [
    "ntdll.dll",
    "kernel32.dll",
    "kernelbase.dll",
    "win32u.dll",
    "ucrtbase.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "msvcp140.dll",
];

/// What the prepared copies of the title's images are called (`artix_loader::prepare`).
const TITLE: &str = "artix-image";

/// The folders whose modules may be walked through, the first with the title's images.
pub(super) struct Folders {
    title: Option<String>,
    open: Vec<String>,
}

fn folder(path: &str) -> String {
    path.rsplit_once(['\\', '/'])
        .map_or("", |p| p.0)
        .to_ascii_lowercase()
}

impl Folders {
    fn of_this_process(all: &[(u64, u32, String)]) -> Folders {
        // (Streamline's default folder is beside the executable, which is open.)
        let set = [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
            "ARTIX_STREAMLINE_DIR",
        ];
        let mut open: Vec<String> = set
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .chain(
                std::env::current_exe()
                    .ok()
                    .and_then(|e| e.parent().map(|p| p.to_string_lossy().into_owned())),
            )
            .map(|f| f.trim_end_matches(['\\', '/']).to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .collect();
        open.sort();
        open.dedup();
        let title = all
            .iter()
            .map(|m| &m.2)
            .find(|p| file(p).to_ascii_lowercase().starts_with(TITLE))
            .map(|p| folder(p));
        Folders { title, open }
    }

    #[cfg(test)]
    pub(super) fn new(title: Option<&str>, open: &[&str]) -> Folders {
        Folders {
            title: title.map(str::to_owned),
            open: open.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// What is done with the module at `path` (`exe`: it is this executable).
    pub(super) fn kind(&self, path: &str, exe: bool) -> Kind {
        let (name, at) = (file(path).to_ascii_lowercase(), folder(path));
        if exe {
            Kind::Ours
        } else if name.starts_with(TITLE) || self.title.as_ref() == Some(&at) {
            Kind::Title
        } else if self.open.iter().any(|f| {
            at.strip_prefix(f.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
        }) {
            if NAMED.contains(&name.as_str()) {
                Kind::Named
            } else {
                Kind::Plain
            }
        } else {
            Kind::Closed
        }
    }
}

fn file(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Modules ever seen (an index stays its module's), and the ranges of those loaded now.
pub(super) struct Modules {
    pub all: Vec<Module>,
    /// (first byte, byte after the last, index), sorted.
    live: Vec<(u64, u64, usize)>,
    /// The title's ranges.
    pub title: Vec<(u64, u64)>,
}

impl Modules {
    pub(super) fn new() -> Modules {
        let mut m = Modules {
            all: Vec::new(),
            live: Vec::new(),
            title: Vec::new(),
        };
        m.refresh();
        m
    }

    #[cfg(test)]
    pub(super) fn of(ranges: &[(u64, u32, &str, Kind)]) -> Modules {
        let mut m = Modules {
            all: Vec::new(),
            live: Vec::new(),
            title: Vec::new(),
        };
        for &(base, size, name, kind) in ranges {
            m.live.push((base, base + u64::from(size), m.all.len()));
            let name = name.to_owned();
            m.all.push(Module {
                name,
                kind,
                base,
                size,
                stamp: 0,
                functions: Vec::new(),
                known: HashMap::new(),
            });
        }
        m.live.sort_unstable();
        m
    }

    /// The modules loaded now (those of before keep their index and tables).
    pub(super) fn refresh(&mut self) {
        let list = loaded();
        if list.is_empty() {
            // (The list was being changed: the next look has it.)
            return;
        }
        let mut live = Vec::with_capacity(list.len());
        let mut folders = None;
        let exe = list.first().map_or(0, |m| m.0);
        for (base, size, path) in &list {
            let same = self.live.iter().find(|l| {
                l.0 == *base && self.all[l.2].size == *size && self.all[l.2].name == file(path)
            });
            let index = same.map_or_else(
                || {
                    let kind = folders
                        .get_or_insert_with(|| Folders::of_this_process(&list))
                        .kind(path, *base == exe);
                    self.all
                        .push(Module::read(file(path).to_owned(), kind, *base, *size));
                    self.all.len() - 1
                },
                |l| l.2,
            );
            live.push((*base, *base + u64::from(*size), index));
        }
        live.sort_unstable();
        self.title = live
            .iter()
            .filter(|l| self.all[l.2].kind == Kind::Title)
            .map(|l| (l.0, l.1))
            .collect();
        self.live = live;
    }

    /// The module `address` is in.
    pub(super) fn find(&self, address: u64) -> Option<usize> {
        let at = self
            .live
            .partition_point(|l| l.0 <= address)
            .checked_sub(1)?;
        let l = self.live.get(at)?;
        (address < l.1).then_some(l.2)
    }
}

impl Module {
    fn read(name: String, kind: Kind, base: u64, size: u32) -> Module {
        let mut m = Module {
            name,
            kind,
            base,
            size,
            stamp: 0,
            functions: Vec::new(),
            known: HashMap::new(),
        };
        if matches!(kind, Kind::Title | Kind::Closed) {
            return m;
        }
        let Some((stamp, [_, (rva, bytes), _])) = headers(base) else {
            return m;
        };
        m.stamp = stamp;
        if bytes <= size && rva <= size - bytes {
            let mut raw = vec![0u8; bytes as usize / 12 * 12];
            if peek_into(base + u64::from(rva), &mut raw) {
                let long =
                    |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                m.functions = raw
                    .chunks_exact(12)
                    .map(|b| [long(b, 0), long(b, 4), long(b, 8)])
                    .collect();
                m.functions.sort_unstable();
            }
        }
        m
    }

    /// The function (or piece of one) at an offset: its `.pdata` entry.
    pub(super) fn function(&self, rva: u32) -> Option<[u32; 3]> {
        let at = self
            .functions
            .partition_point(|f| f[0] <= rva)
            .checked_sub(1)?;
        self.functions.get(at).copied().filter(|f| rva < f[1])
    }

    /// The unwind information at an offset of the module.
    pub(super) fn unwind(&mut self, info: u32) -> Option<Arc<Unwind>> {
        let (base, size) = (self.base, self.size);
        self.known
            .entry(info)
            .or_insert_with(|| {
                let read = |rva: u32, b: &mut [u8]| {
                    (u64::from(rva) + b.len() as u64) <= u64::from(size)
                        && peek_into(base + u64::from(rva), b)
                };
                unwind::parse(&read, info).map(Arc::new)
            })
            .clone()
    }
}

/// From a module's headers: its time stamp and the (offset, bytes) of its exports, `.pdata` and
/// debug directory.
fn headers(base: u64) -> Option<(u32, [(u32, u32); 3])> {
    let long = |at: u64| {
        let mut b = [0u8; 4];
        peek_into(base + at, &mut b).then(|| u32::from_le_bytes(b))
    };
    let nt = u64::from(long(0x3c)?);
    let directory = |i: u64| Some((long(nt + 24 + 112 + i * 8)?, long(nt + 24 + 116 + i * 8)?));
    (long(nt)? == 0x4550).then_some(())?;
    Some((long(nt + 8)?, [directory(0)?, directory(3)?, directory(6)?]))
}

/// What names the symbol file of the module at `base`: the 16 bytes of its id and its age, in hex.
/// The linker writes both into the executable and the `.pdb`.
pub(super) fn symbol_id(base: u64) -> Option<String> {
    let (_, [.., (rva, bytes)]) = headers(base)?;
    for i in 0..bytes / 28 {
        let mut entry = [0u8; 28];
        peek_into(base + u64::from(rva + i * 28), &mut entry).then_some(())?;
        let long = |at: usize| {
            u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
        };
        let mut view = [0u8; 24];
        if long(12) == 2
            && peek_into(base + u64::from(long(20)), &mut view)
            && view.starts_with(b"RSDS")
        {
            return Some(view[4..].iter().map(|b| format!("{b:02x}")).collect());
        }
    }
    None
}

/// (base, bytes, path) of every module, the executable first.
fn loaded() -> Vec<(u64, u32, String)> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32EnumProcessModules, K32GetModuleFileNameExW, K32GetModuleInformation, MODULEINFO,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut handles = vec![std::ptr::null_mut(); 1024];
    let mut bytes = 0u32;
    // SAFETY: a buffer of the length given. (These three read the loader's lists as from another
    // process: no loader lock, and a list being changed gives an error or misses an entry.)
    let ok = unsafe {
        K32EnumProcessModules(
            GetCurrentProcess(),
            handles.as_mut_ptr(),
            size_of_val(&handles[..]) as u32,
            &mut bytes,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    handles.truncate(bytes as usize / size_of::<usize>());
    handles
        .into_iter()
        .filter_map(|h| {
            // SAFETY: plain data, filled below.
            let mut info: MODULEINFO = unsafe { std::mem::zeroed() };
            let mut name = [0u16; 1024];
            // SAFETY: a structure and a buffer of their sizes.
            let n = unsafe {
                if K32GetModuleInformation(
                    GetCurrentProcess(),
                    h,
                    &mut info,
                    size_of::<MODULEINFO>() as u32,
                ) == 0
                {
                    return None;
                }
                K32GetModuleFileNameExW(
                    GetCurrentProcess(),
                    h,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            };
            Some((
                h as u64,
                info.SizeOfImage,
                String::from_utf16_lossy(&name[..n as usize]),
            ))
        })
        .collect()
}
