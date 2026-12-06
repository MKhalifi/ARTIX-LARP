use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use super::modules::{Folders, Kind, Modules, peek_into, symbol_id};
use super::tally::{NOWHERE, PLACES, Stack, Tally, ThreadLine, place};
use super::unwind::{self, Place, RSP};
use super::*;

#[test]
fn the_switches_are_read() {
    let of = |set: &[(&str, &str)]| {
        asked(&|name| set.iter().find(|s| s.0 == name).map(|s| s.1.to_owned()))
            .map(|a| (a.hz, a.from.as_secs(), a.length.as_secs()))
    };
    assert_eq!(of(&[]), None);
    assert_eq!(of(&[("ARTIX_CPU_SAMPLE", "0")]), None);
    assert_eq!(of(&[("ARTIX_CPU_SAMPLE", "x")]), None);
    assert_eq!(of(&[("ARTIX_CPU_SAMPLE", "1")]), Some((250.0, 120, 60)));
    assert_eq!(of(&[("ARTIX_CPU_SAMPLE", "99999")]), Some((2000.0, 120, 60)));
    let all = [
        ("ARTIX_CPU_SAMPLE", "500"),
        ("ARTIX_CPU_SAMPLE_FROM", "90"),
        ("ARTIX_CPU_SAMPLE_SECONDS", "30"),
    ];
    assert_eq!(of(&all), Some((500.0, 90, 30)));
}

#[test]
fn an_address_is_in_one_module_or_none() {
    let m = Modules::of(&[
        (0x5000, 0x1000, "ntdll.dll", Kind::Named),
        (0x1000, 0x2000, "artix.exe", Kind::Ours),
        (0x3000, 0x800, "artix-image-1.dll", Kind::Title),
    ]);
    let name = |a| m.find(a).map(|i| m.all[i].name.as_str());
    assert_eq!(name(0xfff), None);
    assert_eq!(name(0x1000), Some("artix.exe"));
    assert_eq!(name(0x2fff), Some("artix.exe"));
    assert_eq!(name(0x3000), Some("artix-image-1.dll"));
    assert_eq!(name(0x3800), None);
    assert_eq!(name(0x5fff), Some("ntdll.dll"));
    assert_eq!(name(0x6000), None);
    assert_eq!(name(u64::MAX), None);
}

#[test]
fn what_is_looked_into_goes_by_folder() {
    let f = Folders::new(Some(r"c:\cache\images"), &[r"c:\windows", r"c:\artix"]);
    assert_eq!(f.kind(r"C:\artix\artix.exe", true), Kind::Ours);
    assert_eq!(
        f.kind(r"C:\cache\images\artix-image-0011.dll", false),
        Kind::Title
    );
    assert_eq!(
        f.kind(r"C:\Cache\Images\middleware.dll", false),
        Kind::Title
    );
    assert_eq!(f.kind(r"D:\artix-image-0011.dll", false), Kind::Title);
    assert_eq!(f.kind(r"C:\Windows\System32\ntdll.dll", false), Kind::Named);
    assert_eq!(
        f.kind(r"C:\Windows\System32\DriverStore\nv\nvwgf2umx.dll", false),
        Kind::Plain
    );
    assert_eq!(f.kind(r"C:\artix\other.dll", false), Kind::Plain);
    // Not a folder that only begins like one of them; and the title's own folder.
    assert_eq!(f.kind(r"C:\windowsapps\x.dll", false), Kind::Closed);
    assert_eq!(f.kind(r"E:\some\where\x.dll", false), Kind::Closed);
}

fn line(group: &str, ms: f64, samples: u32) -> ThreadLine {
    ThreadLine {
        id: 7,
        name: group.to_owned(),
        group: group.to_owned(),
        ms,
        samples,
    }
}

/// Two threads, a window of 100 frames.
fn synthetic() -> (Tally, Modules) {
    let modules = Modules::of(&[
        (0x1000, 0x2000, "artix.exe", Kind::Ours),
        (0x7000_0000, 0x100, "artix-image-00112233.dll", Kind::Title),
        (0x5000, 0x1000, "ntdll.dll", Kind::Named),
        (0x9000, 0x1000, "nvwgf2umx.dll", Kind::Plain),
    ]);
    let mut t = Tally {
        frames: 100,
        seconds: 5.0,
        hz: 250.0,
        ..Tally::default()
    };
    t.threads = vec![
        line("title other", 1000.0, 10),
        line("list translation (artix-list)", 400.0, 4),
        line("idle", 0.0, 0),
    ];
    let called = |module, callers| Stack {
        module,
        called: 2,
        callers,
        ..Stack::default()
    };
    let at = |module, rva| Stack {
        module,
        rva,
        called: NOWHERE,
        end: End::Title,
        ..Stack::default()
    };
    t.counts.insert((0, at(1, 0x40)), 6);
    t.counts.insert((0, at(0, 0x10)), 2);
    t.counts.insert((0, at(2, 0)), 1);
    t.counts.insert((0, called(3, [0x20, 0x30, 0, 0])), 1);
    t.counts.insert((1, at(0, 0x11)), 3);
    t.counts.insert((1, at(NOWHERE, 0)), 1);
    (t, modules)
}

#[test]
fn the_summary_splits_each_groups_time_by_place() {
    let (t, modules) = synthetic();
    assert_eq!(
        t.summary(&modules.all),
        [
            "title other (1 threads) 10.0: artix.exe 2.0, the title 6.0, ntdll/kernel32 1.0, NVIDIA driver 1.0; outside artix.exe but called by it 1.0",
            "list translation (artix-list) (1 threads) 4.0: artix.exe 3.0, no module 1.0; outside artix.exe but called by it 0.0",
        ]
    );
    assert_eq!(
        PLACES[place(Some(("D3D12Core.dll", Kind::Plain)))],
        "d3d12/dxgi"
    );
    assert_eq!(
        PLACES[place(Some(("nvwgf2umx.dll", Kind::Plain)))],
        "NVIDIA driver"
    );
}

#[test]
fn the_file_has_the_titles_offsets_but_not_where_it_lay() {
    let (t, modules) = synthetic();
    let text = t.text(&modules.all);
    assert!(text.starts_with("artix-cpu-sample 1\n"));
    assert!(
        text.contains("\nmodule 1 t 0 0 0 artix-image-00112233.dll\n"),
        "{text}"
    );
    assert!(!text.contains("70000000"), "{text}");
    assert!(
        text.contains("\nmodule 0 o 1000 2000 0 artix.exe\n"),
        "{text}"
    );
    assert!(
        text.contains("\nthread 0 7 1000.000 10 title other|title other\n"),
        "{text}"
    );
    assert!(!text.contains("\nthread 2 "), "{text}");
    assert!(text.contains("\ns 0 6 1 40 - t\n"), "{text}");
    assert!(text.contains("\ns 0 1 3 0 2 m 20 30\n"), "{text}");
    assert!(text.contains("\ns 1 1 - 0 - t\n"), "{text}");
}

/// In the title's images neither the stack nor the code is looked at: only the offset is counted.
#[test]
fn a_place_in_the_title_is_counted_by_its_offset_alone() {
    let mut modules = Modules::of(&[(0x7000_0000, 0x1000, "artix-image-1.dll", Kind::Title)]);
    let mut shot = Shot::new();
    shot.context.0.Rip = 0x7000_0123;
    let s = stack_of(&shot, &mut modules);
    assert_eq!(
        (s.module, s.rva, s.callers, s.end),
        (0, 0x123, [0; CALLERS], End::Title)
    );
}

#[test]
fn threads_are_grouped_by_name_or_where_they_began() {
    let m = Modules::of(&[
        (0x1000, 0x2000, "artix.exe", Kind::Ours),
        (0x7000_0000, 0x1000, "artix-image-1.dll", Kind::Title),
        (0x5000, 0x1000, "ntdll.dll", Kind::Named),
    ]);
    let at = |i: usize, address: u64| Some((&m.all[i], address));
    assert_eq!(group("artix-pipelines-12", None), "artix-pipelines-*");
    assert_eq!(group("dstorage 3", None), "dstorage *");
    assert_eq!(group("artix-window", at(0, 0x1100)), "artix-window");
    assert_eq!(group("title-main", at(0, 0x1100)), "title-main");
    assert_eq!(
        group("", at(1, 0x7000_0123)),
        "title thread begun at artix-image-1.dll+0x123"
    );
    assert_eq!(group("", at(0, 0x1100)), "unnamed of ours");
    assert_eq!(group("", at(2, 0x5100)), "unnamed, begun in ntdll.dll");
    assert_eq!(group("", None), "unnamed");
}

#[test]
fn unwind_information_is_read_and_followed() {
    // push rbx; push rdi; sub rsp, 0x28: last step first.
    let image: Vec<u8> = vec![1, 6, 3, 0, 6, 0x42, 2, 0x70, 1, 0x30, 0, 0];
    let read = |rva: u32, b: &mut [u8]| {
        image
            .get(rva as usize..rva as usize + b.len())
            .map(|f| b.copy_from_slice(f))
            .is_some()
    };
    let u = unwind::parse(&read, 0).unwrap();
    assert_eq!(unwind::parse(&read, 11), None);
    let stack = |a: u64| (0x100..0x200).contains(&a).then_some(a);
    let mut regs = [0; 16];
    regs[RSP] = 0x100;
    let begin = Place { rip: 1, regs };
    // In the body: past 0x28 bytes, rdi, rbx and the return address.
    let mut p = begin;
    assert!(unwind::step(&mut p, Some(&u), 50, &stack));
    assert_eq!(
        (p.rip, p.regs[7], p.regs[3], p.regs[RSP]),
        (0x138, 0x128, 0x130, 0x140)
    );
    // After the first push alone.
    let mut p = begin;
    assert!(unwind::step(&mut p, Some(&u), 1, &stack));
    assert_eq!(
        (p.rip, p.regs[7], p.regs[3], p.regs[RSP]),
        (0x108, 0, 0x100, 0x110)
    );
    // A function without any: the return address is on top.
    let mut p = begin;
    assert!(unwind::step(&mut p, None, 0, &stack));
    assert_eq!((p.rip, p.regs[RSP]), (0x100, 0x108));
    // Beyond the copy it ends.
    let mut p = begin;
    p.regs[RSP] = 0x1f8;
    assert!(!unwind::step(&mut p, Some(&u), 50, &stack));
    // The same function's end: add rsp, 0x28; pop rdi; pop rbx; ret, and from its middle.
    let code = [0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5b, 0xc3, 0xcc];
    let mut p = begin;
    assert!(unwind::epilogue(&mut p, &code, &stack, &|_| false));
    assert_eq!((p.rip, p.regs[RSP]), (0x138, 0x140));
    let mut p = begin;
    assert!(unwind::epilogue(&mut p, &code[5..], &stack, &|_| false));
    assert_eq!((p.rip, p.regs[3], p.regs[RSP]), (0x108, 0x100, 0x110));
    // Not an epilogue: untouched.
    let mut p = begin;
    assert!(!unwind::epilogue(
        &mut p,
        &[0x48, 0x89, 0x5c, 0x24, 8],
        &stack,
        &|_| true
    ));
    assert_eq!(p, begin);
}

/// The walk here against Windows' own (`RtlVirtualUnwind`), frame by frame, from inside a callback
/// of Windows (kernel32, which lists locales), so system libraries' tables are walked too.
#[test]
fn the_walk_agrees_with_windows() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    #[inline(never)]
    fn check() -> usize {
        let mut modules = Modules::new();
        let mut shot = Shot::new();
        let mut theirs = Shot::new();
        // SAFETY: an aligned context.
        unsafe { RtlCaptureContext(&mut theirs.context.0) };
        let rsp = theirs.context.0.Rsp;
        shot.context.0 = theirs.context.0;
        let mut block = 0u64;
        // SAFETY: the thread's block's own first words: its stack's top is the second.
        unsafe { std::arch::asm!("mov {}, gs:[8]", out(reg) block) };
        let bytes = ((block - rsp) as usize).min(COPIED) & !7;
        shot.copied = peek(rsp, shot.stack.as_mut_ptr().cast(), bytes);
        assert_eq!(shot.copied, bytes);
        let mut ours = shot.place();
        let word = |a: u64| shot.word(a);
        let mut frames = 0;
        loop {
            let c = &mut theirs.context.0;
            let mut base = 0;
            // SAFETY: a walk up this thread's own stack.
            let entry = unsafe { RtlLookupFunctionEntry(c.Rip, &mut base, std::ptr::null_mut()) };
            let module = modules.find(ours.rip).expect("a module");
            let m = &mut modules.all[module];
            let rva = (ours.rip - m.base) as u32;
            match m.function(rva) {
                None => {
                    assert!(entry.is_null(), "frame {frames} {}+{rva:#x}", m.name);
                    return frames;
                }
                Some(f) => {
                    let u = m.unwind(f[2]).expect("its unwind information");
                    if !unwind::step(&mut ours, Some(&u), rva - f[0], &word) || ours.rip == 0 {
                        return frames;
                    }
                }
            }
            let (mut data, mut frame) = (std::ptr::null_mut(), 0);
            // SAFETY: as above, with the entry just found.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    c.Rip,
                    entry,
                    c,
                    &mut data,
                    &mut frame,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(
                (ours.rip, ours.regs[RSP]),
                (c.Rip, c.Rsp),
                "frame {frames}, {}+{rva:#x}",
                m.name
            );
            assert_eq!(
                (ours.regs[3], ours.regs[5], ours.regs[6], ours.regs[7]),
                (c.Rbx, c.Rbp, c.Rsi, c.Rdi)
            );
            assert_eq!(ours.regs[12..], [c.R12, c.R13, c.R14, c.R15]);
            frames += 1;
        }
    }
    unsafe extern "system" {
        // (It calls back for each locale.)
        fn EnumSystemLocalesEx(
            f: unsafe extern "system" fn(*const u16, u32, isize) -> i32,
            flags: u32,
            with: isize,
            reserved: isize,
        ) -> i32;
    }
    unsafe extern "system" fn back(_: *const u16, _: u32, with: isize) -> i32 {
        // SAFETY: the counter below.
        unsafe { *(with as *mut usize) = check() };
        0
    }
    let direct = check();
    let mut inside = 0usize;
    // SAFETY: a callback of the kind asked for, which ends the enumeration at once.
    unsafe { EnumSystemLocalesEx(back, 0, (&raw mut inside) as isize, 0) };
    assert!(direct >= 5, "{direct}");
    assert!(inside > direct, "{inside} {direct}");
}

#[inline(never)]
fn busy_in_artix(stop: &AtomicBool, count: &AtomicU64) {
    let mut x = 1u64;
    while !stop.load(Ordering::Relaxed) {
        for _ in 0..1000 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        count.fetch_add(x | 1, Ordering::Relaxed);
    }
}

#[inline(never)]
fn outer_of_busy(stop: &AtomicBool, count: &AtomicU64) {
    busy_in_artix(stop, count);
    std::hint::black_box(());
}

#[inline(never)]
fn asks_the_system(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let mut b = [0u8; 64];
        std::hint::black_box(peek_into(&raw const b as u64, &mut b));
    }
}

/// This process's own busy thread is found, with the function above it, and a thread's system
/// calls with the function that made them, while other threads allocate, load libraries and begin
/// and end threads all the time (each of them stopped again and again holding those locks). A
/// deadlock would hang the test.
#[test]
fn busy_threads_are_found_while_others_allocate() {
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicU64::new(0));
    let start = |name: &str, f: Box<dyn FnOnce(&AtomicBool, &AtomicU64) + Send>| {
        let (stop, count) = (stop.clone(), count.clone());
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || f(&stop, &count))
            .unwrap()
    };
    let mut threads = vec![
        start("artix-list-0", Box::new(outer_of_busy)),
        start("artix-submit", Box::new(|stop, _| asks_the_system(stop))),
        start(
            "artix-waits",
            Box::new(|stop, _| {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }),
        ),
        start(
            "artix-loads",
            Box::new(|stop, _| {
                use windows_sys::Win32::Foundation::FreeLibrary;
                use windows_sys::Win32::System::LibraryLoader::LoadLibraryA;
                while !stop.load(Ordering::Relaxed) {
                    // SAFETY: a small library of Windows', loaded and let go.
                    unsafe { FreeLibrary(LoadLibraryA(c"version.dll".as_ptr().cast())) };
                    std::thread::spawn(|| drop(vec![1u8; 100_000]))
                        .join()
                        .unwrap();
                }
            }),
        ),
    ];
    for i in 0..4 {
        threads.push(start(
            &format!("allocates-{i}"),
            Box::new(|stop, _| {
                let mut kept = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    for n in 1..200usize {
                        kept.push(vec![n as u8; n * 97]);
                    }
                    kept.clear();
                }
            }),
        ));
    }
    std::thread::sleep(Duration::from_millis(50));
    let (tally, modules) = std::thread::spawn(|| collect(1000.0, Duration::from_secs(3), &|| 0))
        .join()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    threads.into_iter().for_each(|t| t.join().unwrap());

    let exe = modules
        .all
        .iter()
        .position(|m| m.kind == Kind::Ours)
        .unwrap();
    let m = &modules.all[exe];
    let start_of = |f: usize| {
        m.function((f as u64 - m.base) as u32)
            .expect("a function with unwind information")[0]
    };
    let of = |name: &str| tally.threads.iter().position(|t| t.name == name).unwrap() as u16;
    let seen = |thread: u16, f: &dyn Fn(&Stack) -> bool| -> u32 {
        tally
            .counts
            .iter()
            .filter(|((t, s), _)| *t == thread && f(s))
            .map(|(_, n)| n)
            .sum()
    };
    let all = |thread: u16| seen(thread, &|_| true);

    let t = of("artix-list-0");
    let (busy, outer) = (
        start_of(busy_in_artix as *const () as usize),
        start_of(outer_of_busy as *const () as usize),
    );
    // (In a build without optimisation the arithmetic is a function of its own, above which it is.)
    let in_busy = seen(t, &|s| {
        let mut chain = vec![m.function(s.rva).map_or(0, |f| f[0])];
        chain.extend(s.callers);
        usize::from(s.module) == exe && chain.windows(2).any(|c| c == [busy, outer])
    });
    println!(
        "busy: {in_busy} of {} samples, {:.0} ms",
        all(t),
        tally.threads[usize::from(t)].ms
    );
    assert!(all(t) > 100, "{}", all(t));
    assert!(in_busy * 100 >= all(t) * 90, "{in_busy} of {}", all(t));
    assert_eq!(tally.threads[usize::from(t)].group, "artix-list-*");
    assert!(tally.threads[usize::from(t)].ms > 500.0);

    let t = of("artix-submit");
    let asks = start_of(asks_the_system as *const () as usize);
    let called = seen(t, &|s| {
        modules
            .all
            .get(usize::from(s.module))
            .is_some_and(|m| m.kind == Kind::Named)
            && s.callers
                .iter()
                .any(|c| *c != 0 && m.function(*c).is_some_and(|f| f[0] == asks))
    });
    println!("system calls: {called} of {} samples", all(t));
    assert!(called * 100 >= all(t) * 60, "{called} of {}", all(t));

    let t = of("artix-waits");
    println!(
        "waiting: {} samples of {} looks; the sampler {:.0} ms",
        all(t),
        tally.rounds,
        tally.own_ms
    );
    assert!(
        u64::from(all(t)) * 10 < tally.rounds,
        "{} of {}",
        all(t),
        tally.rounds
    );
    for name in ["artix-loads", "allocates-0", "allocates-3"] {
        assert!(all(of(name)) > 10, "{name}: {}", all(of(name)));
    }
    let lost: u32 = tally
        .counts
        .iter()
        .filter(|((_, s), _)| s.end == End::Lost && s.callers[0] == 0)
        .map(|(_, n)| n)
        .sum();
    println!(
        "without a function of ours and lost: {lost} of {}",
        tally.counts.values().sum::<u32>()
    );
    assert_eq!(symbol_id(m.base).map(|s| s.len()), Some(40));
    let text = tally.text(&modules.all);
    if let Some(file) = std::env::var_os("ARTIX_TEST_CPU_SAMPLE_FILE") {
        std::fs::write(file, &text).unwrap();
    }
    assert!(text.contains("|artix-list-0\n"));
}
