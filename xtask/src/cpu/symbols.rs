//! Names for addresses: the executable's from its `.pdb`, Windows' libraries'
//! from their exports, both read by Windows' own `dbghelp.dll`. Nothing is
//! downloaded.

use std::path::Path;

use super::{Module, Named, Names};

/// What an executable file names its `.pdb` by: the id's 16 bytes and the age,
/// in hex (as the sampler writes it).
fn symbol_id(file: &[u8]) -> Option<String> {
    let long = |at: usize| {
        let b = file.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let nt = long(0x3c)? as usize;
    (long(nt)? == 0x4550).then_some(())?;
    let sections = usize::try_from(long(nt + 6)? & 0xffff).ok()?;
    let table = nt + 24 + (long(nt + 20)? & 0xffff) as usize;
    let (rva, bytes) = (long(nt + 24 + 112 + 48)?, long(nt + 24 + 112 + 52)?);
    let at = (0..sections).find_map(|i| {
        let s = table + i * 40;
        let (size, start, raw) = (long(s + 16)?, long(s + 12)?, long(s + 20)?);
        (start <= rva && rva - start < size).then(|| (raw + (rva - start)) as usize)
    })?;
    (0..bytes as usize / 28).find_map(|i| {
        let entry = at + i * 28;
        let data = long(entry + 24)? as usize;
        let view = file.get(data..data.checked_add(24)?)?;
        (long(entry + 12)? == 2 && view.starts_with(b"RSDS"))
            .then(|| view[4..].iter().map(|b| format!("{b:02x}")).collect())
    })
}

/// Says what is wrong with `exe` for a sample whose symbols are `recorded`.
fn mismatch(exe: &Path, recorded: &str) -> Option<String> {
    let found = match std::fs::read(exe) {
        Ok(file) => symbol_id(&file),
        Err(e) => return Some(format!("{}: {e}", exe.display())),
    };
    match found {
        Some(id) if id == recorded => None,
        Some(id) => Some(format!(
            "{} is another build than the one sampled ({id}, sampled: {recorded})",
            exe.display()
        )),
        None => Some(format!("{} names no .pdb", exe.display())),
    }
}

/// Our functions without a name, by their offset.
fn offset(module: &Module, rva: u32) -> Named {
    let name = module.name.strip_suffix(".dll").unwrap_or(&module.name);
    Named {
        function: format!("{name}+{rva:#x}"),
        inlined: None,
    }
}

pub use imp::Symbols;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Diagnostics::Debug::*;

    use super::{Module, Named, Names, mismatch, offset};

    /// `dbghelp` keeps its modules by a handle of the caller's choice.
    pub struct Symbols {
        session: HANDLE,
        /// Where each module was put (0: it has no names).
        bases: HashMap<String, u64>,
        next: u64,
    }

    const LONGEST: usize = 1000;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    impl Symbols {
        /// The names of `exe`, if it is the one sampled (`recorded`), and what
        /// to say if it is not.
        pub fn new(exe: &Path, recorded: &str) -> (Symbols, Vec<String>) {
            // (Any value that is no other session's: one a report, a few in the tests.)
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(4);
            let session = NEXT.fetch_add(4, std::sync::atomic::Ordering::Relaxed) as HANDLE;
            let mut s = Symbols {
                session,
                bases: HashMap::new(),
                next: 0x1000_0000,
            };
            let folder = wide(exe.parent().unwrap_or(Path::new(".")));
            // SAFETY: a path that ends with 0. (A path given: the symbol
            // servers of the environment are not asked.)
            unsafe {
                SymSetOptions(
                    SYMOPT_UNDNAME
                        | SYMOPT_LOAD_LINES
                        | SYMOPT_FAIL_CRITICAL_ERRORS
                        | SYMOPT_NO_PROMPTS,
                );
                SymInitializeW(session, folder.as_ptr(), 0);
            }
            let mut notes = Vec::new();
            if let Some(wrong) = mismatch(exe, recorded) {
                notes.push(format!(
                    "{wrong}. Our functions are offsets below; `--exe <file>` names a copy of that build (its .pdb beside it)"
                ));
                s.bases.insert("artix.exe".into(), 0);
            } else {
                let base = s.load(exe);
                if !s.has_pdb(base) {
                    notes.push(format!(
                        "no .pdb of {} was found: our functions are offsets below",
                        exe.display()
                    ));
                    s.bases.insert("artix.exe".into(), 0);
                } else {
                    s.bases.insert("artix.exe".into(), base);
                }
            }
            (s, notes)
        }

        fn load(&mut self, file: &Path) -> u64 {
            let name = wide(file);
            // SAFETY: a path that ends with 0; no other data.
            let base = unsafe {
                SymLoadModuleExW(
                    self.session,
                    std::ptr::null_mut(),
                    name.as_ptr(),
                    std::ptr::null(),
                    self.next,
                    0,
                    std::ptr::null(),
                    0,
                )
            };
            self.next += 0x1_0000_0000;
            base
        }

        fn info(&self, base: u64) -> Option<IMAGEHLP_MODULE64> {
            // SAFETY: plain data of the size it says.
            unsafe {
                let mut info: IMAGEHLP_MODULE64 = std::mem::zeroed();
                info.SizeOfStruct = size_of::<IMAGEHLP_MODULE64>() as u32;
                (SymGetModuleInfo64(self.session, base, &mut info) != 0).then_some(info)
            }
        }

        /// (Looks the symbols up if they were not yet: without the deferred
        /// option they are read when the module is loaded.)
        fn has_pdb(&self, base: u64) -> bool {
            base != 0 && self.info(base).is_some_and(|i| i.SymType == SymPdb)
        }

        /// Where a module of the sample was put; Windows' libraries are loaded
        /// when first asked for, if they are still the ones sampled.
        fn base(&mut self, module: &Module) -> u64 {
            if module.kind == 'o' {
                return self.bases["artix.exe"];
            }
            if let Some(base) = self.bases.get(&module.name) {
                return *base;
            }
            let root = std::env::var_os("SystemRoot").unwrap_or_default();
            let file = Path::new(&root).join("System32").join(&module.name);
            let mut base = self.load(&file);
            if base != 0
                && self
                    .info(base)
                    .is_none_or(|i| i.TimeDateStamp != module.stamp)
            {
                base = 0;
            }
            self.bases.insert(module.name.clone(), base);
            base
        }

        /// The name a call of `dbghelp`'s gives, and how far into it.
        fn symbol(
            &self,
            ask: impl FnOnce(*mut u64, *mut SYMBOL_INFOW) -> i32,
        ) -> Option<(String, u64)> {
            let mut buffer = vec![0u64; (size_of::<SYMBOL_INFOW>() + LONGEST * 2).div_ceil(8)];
            let info = buffer.as_mut_ptr().cast::<SYMBOL_INFOW>();
            let mut by = 0;
            // SAFETY: a buffer for the structure and the longest name.
            unsafe {
                (*info).SizeOfStruct = size_of::<SYMBOL_INFOW>() as u32;
                (*info).MaxNameLen = LONGEST as u32;
                if ask(&mut by, info) == 0 {
                    return None;
                }
                let n = ((*info).NameLen as usize).min(LONGEST);
                let name = std::slice::from_raw_parts((&raw const (*info).Name).cast::<u16>(), n);
                Some((
                    String::from_utf16_lossy(name)
                        .trim_end_matches('\0')
                        .to_string(),
                    by,
                ))
            }
        }
    }

    impl Symbols {
        /// The source line of the function at `rva` (its own line: where
        /// what is inlined there was called), as `file:line`.
        pub fn line(&mut self, module: &Module, rva: u32) -> Option<String> {
            let base = self.base(module);
            if base == 0 {
                return None;
            }
            let (session, at) = (self.session, base + u64::from(rva));
            let text = |line: &IMAGEHLP_LINEW64| {
                // SAFETY: a name the session returned, ended by a zero.
                let file = unsafe {
                    let n = (0..1024)
                        .take_while(|&i| *line.FileName.add(i) != 0)
                        .count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(line.FileName, n))
                };
                // (The standard library's and other crates' sources say less.)
                let ours = [r"crates\artix", "crates/artix", r"apps\artix", "apps/artix"]
                    .iter()
                    .any(|p| file.contains(p));
                let name = file.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                (ours, format!("{name}:{}", line.LineNumber))
            };
            // SAFETY: a session of ours; the structures are sized as asked.
            unsafe {
                let mut line: IMAGEHLP_LINEW64 = std::mem::zeroed();
                line.SizeOfStruct = size_of::<IMAGEHLP_LINEW64>() as u32;
                let mut by = 0u32;
                // The innermost inlined function of ours first, then outwards.
                let frames = SymAddrIncludeInlineTrace(session, at);
                let (mut context, mut index) = (0, 0);
                if frames > 0
                    && SymQueryInlineTrace(session, at, 0, at, at, &mut context, &mut index) != 0
                {
                    for k in 0..frames {
                        if SymGetLineFromInlineContextW(
                            session,
                            at,
                            context + k,
                            0,
                            &mut by,
                            &mut line,
                        ) != 0
                            && !line.FileName.is_null()
                        {
                            let (ours, place) = text(&line);
                            if ours {
                                return Some(place);
                            }
                        }
                    }
                }
                if SymGetLineFromAddrW64(session, at, &mut by, &mut line) == 0
                    || line.FileName.is_null()
                {
                    return None;
                }
                Some(text(&line).1)
            }
        }
    }

    impl Names for Symbols {
        fn at(&mut self, module: &Module, rva: u32) -> Named {
            let base = self.base(module);
            let at = base + u64::from(rva);
            let session = self.session;
            // SAFETY: (this and below) the session made in `new`.
            let found = (base != 0)
                .then(|| self.symbol(|by, info| unsafe { SymFromAddrW(session, at, by, info) }))
                .flatten();
            let Some((function, by)) = found else {
                return offset(module, rva);
            };
            if module.kind != 'o' {
                // Exports alone: the nearest one before may not be the function.
                let name = module.name.strip_suffix(".dll").unwrap_or(&module.name);
                let function = if by == 0 {
                    format!("{name}!{function}")
                } else {
                    format!("{name}+{rva:#x} (after {function})")
                };
                return Named {
                    function,
                    inlined: None,
                };
            }
            let (mut context, mut index) = (0, 0);
            // SAFETY: as above, with two out values.
            let inlined = unsafe {
                SymAddrIncludeInlineTrace(session, at) > 0
                    && SymQueryInlineTrace(session, at, 0, at, at, &mut context, &mut index) != 0
            }
            .then(|| {
                // SAFETY: as above.
                self.symbol(|by, info| unsafe {
                    SymFromInlineContextW(session, at, context, by, info)
                })
            })
            .flatten()
            .map(|s| s.0)
            .filter(|s| *s != function);
            Named { function, inlined }
        }
    }

    impl Drop for Symbols {
        fn drop(&mut self) {
            // SAFETY: the session made in `new`.
            unsafe { SymCleanup(self.session) };
        }
    }
}

/// `dbghelp.dll` is Windows': elsewhere every place is an offset.
#[cfg(not(windows))]
mod imp {
    use super::{Module, Named, Names, mismatch, offset};

    pub struct Symbols;

    impl Symbols {
        pub fn new(exe: &std::path::Path, recorded: &str) -> (Symbols, Vec<String>) {
            let note = mismatch(exe, recorded);
            (Symbols, note.into_iter().collect())
        }

        pub fn line(&mut self, _: &Module, _: u32) -> Option<String> {
            None
        }
    }

    impl Names for Symbols {
        fn at(&mut self, module: &Module, rva: u32) -> Named {
            offset(module, rva)
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[inline(never)]
    fn a_function_to_be_named(x: u64) -> u64 {
        std::hint::black_box(x) + 1
    }

    /// This test's own executable and `.pdb`, through the same way as a run's.
    #[test]
    fn our_functions_and_windows_exports_get_their_names() {
        a_function_to_be_named(1);
        let exe = std::env::current_exe().unwrap();
        let id = symbol_id(&std::fs::read(&exe).unwrap()).expect("an id");
        assert_eq!(id.len(), 40);
        let (mut s, notes) = Symbols::new(&exe, &id);
        assert!(notes.is_empty(), "{notes:?}");
        let module = |kind, stamp, name: &str| Module {
            kind,
            stamp,
            name: name.into(),
        };
        let mut info = [0usize; 1];
        // SAFETY: this executable's own base.
        let base = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
        } as usize;
        info[0] = a_function_to_be_named as *const () as usize - base;
        let ours = s.at(&module('o', 0, "artix.exe"), info[0] as u32);
        assert!(ours.function.contains("a_function_to_be_named"), "{ours:?}");

        // A library that is not the one sampled is not named.
        let other = s.at(&module('n', 1, "ntdll.dll"), 0x1000);
        assert_eq!(other.function, "ntdll+0x1000");

        // Another build's sample: no names, and it says so.
        let (mut s, notes) = Symbols::new(&exe, "00");
        assert!(notes[0].contains("another build"), "{notes:?}");
        let ours = s.at(&module('o', 0, "artix.exe"), 0x1234);
        assert_eq!(ours.function, "artix.exe+0x1234");
    }
}
