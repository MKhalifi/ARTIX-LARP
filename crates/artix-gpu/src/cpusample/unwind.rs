//! Walking a copied stack with a module's own unwind tables (the x64 `.pdata` and `.xdata` the
//! compilers write). Windows' `RtlLookupFunctionEntry` and `RtlVirtualUnwind` are not used: the
//! first takes a lock the sampled thread may hold (a library being loaded), the second reads the
//! stack itself, which has moved on by the time the thread runs again. Here every read is
//! checked: a walk that goes wrong ends, it cannot fault.

/// `rsp`'s place among the registers.
pub(super) const RSP: usize = 4;

/// A thread's place: the instruction pointer and the general registers (rax, rcx, rdx, rbx, rsp,
/// rbp, rsi, rdi, r8 to r15).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Place {
    pub rip: u64,
    pub regs: [u64; 16],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Push(u8),
    Alloc(u32),
    /// The frame register is set from `rsp` (plus the frame offset).
    SetFrame,
    Save(u8, u32),
    /// A machine frame (an interrupt or exception), with an error code or not.
    Machine(bool),
}

/// What a function's prologue did, last step first.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Unwind {
    frame_reg: u8,
    frame_off: u32,
    /// (offset in the prologue after the step, the step); offset 0 for the steps of the functions
    /// this one is a piece of (they are always done).
    steps: Vec<(u8, Op)>,
}

const CHAINED: u8 = 4;

/// The unwind information at `rva`; `read` fills a buffer from an offset in the module and says
/// whether it could.
pub(super) fn parse(read: &dyn Fn(u32, &mut [u8]) -> bool, rva: u32) -> Option<Unwind> {
    let mut out = Unwind::default();
    let mut at = rva;
    // (A piece of a function names the function; a chain is a few long.)
    for depth in 0..8 {
        if at & 1 != 0 {
            // Another function's entry: its third value is where the information is.
            let mut entry = [0u8; 12];
            if !read(at & !1, &mut entry) {
                return None;
            }
            at = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
            continue;
        }
        let mut head = [0u8; 4];
        if !read(at, &mut head) {
            return None;
        }
        let (version, flags, count) = (head[0] & 7, head[0] >> 3, usize::from(head[2]));
        if version == 0 || version > 2 {
            return None;
        }
        let mut bytes = [0u8; 512];
        let codes = &mut bytes[..count * 2];
        if count > 0 && !read(at + 4, codes) {
            return None;
        }
        if depth == 0 {
            (out.frame_reg, out.frame_off) = (head[3] & 15, u32::from(head[3] >> 4) * 16);
        }
        let slot = |i: usize| {
            codes
                .get(i * 2..i * 2 + 2)
                .map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])))
        };
        let mut i = 0;
        while i < count {
            let (off, op, info) = (codes[i * 2], codes[i * 2 + 1] & 15, codes[i * 2 + 1] >> 4);
            let off = if depth == 0 { off } else { 0 };
            let wide = || Some(slot(i + 1)? | slot(i + 2)? << 16);
            let (step, slots) = match op {
                0 => (Some(Op::Push(info)), 1),
                1 if info == 0 => (Some(Op::Alloc(slot(i + 1)?.wrapping_mul(8))), 2),
                1 => (Some(Op::Alloc(wide()?)), 3),
                2 => (Some(Op::Alloc(u32::from(info) * 8 + 8)), 1),
                3 => (Some(Op::SetFrame), 1),
                4 => (Some(Op::Save(info, slot(i + 1)?.wrapping_mul(8))), 2),
                5 => (Some(Op::Save(info, wide()?)), 3),
                // (Version 2: where the epilogues are. Version 1 had them for vector registers.)
                6 => (None, if version == 2 { 1 } else { 2 }),
                7 => (None, 3),
                // Vector registers: none of what is followed here.
                8 => (None, 2),
                9 => (None, 3),
                10 => (Some(Op::Machine(info != 0)), 1),
                _ => return None,
            };
            out.steps.extend(step.map(|s| (off, s)));
            i += slots;
        }
        if flags & CHAINED == 0 {
            return Some(out);
        }
        // The entry of the function this is a piece of follows the codes (an even number of them).
        let mut entry = [0u8; 12];
        if !read(at + 4 + (count.div_ceil(2) * 4) as u32, &mut entry) {
            return None;
        }
        at = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
    }
    None
}

/// One frame out: `place`, `offset` bytes into the function (or piece) `unwind` is of, becomes its
/// caller's place. `unwind` none: a function that leaves the stack alone. False if a value needed
/// is not in the copy.
pub(super) fn step(
    place: &mut Place,
    unwind: Option<&Unwind>,
    offset: u32,
    stack: &dyn Fn(u64) -> Option<u64>,
) -> bool {
    let before = place.regs[RSP];
    if let Some(u) = unwind {
        let done = |off: u8| offset >= u32::from(off);
        // Saved registers lie from the frame register, once it is set, else from rsp.
        let framed = u.frame_reg != 0 && u.steps.iter().all(|s| s.1 != Op::SetFrame || done(s.0));
        let fixed =
            |p: &Place| p.regs[usize::from(u.frame_reg)].wrapping_sub(u64::from(u.frame_off));
        let base = if framed { fixed(place) } else { before };
        for &(off, op) in &u.steps {
            if !done(off) {
                continue;
            }
            match op {
                Op::Push(reg) => {
                    let Some(v) = stack(place.regs[RSP]) else {
                        return false;
                    };
                    place.regs[usize::from(reg & 15)] = v;
                    place.regs[RSP] = place.regs[RSP].wrapping_add(8);
                }
                Op::Alloc(bytes) => {
                    place.regs[RSP] = place.regs[RSP].wrapping_add(u64::from(bytes))
                }
                Op::SetFrame => place.regs[RSP] = fixed(place),
                Op::Save(reg, at) => {
                    let Some(v) = stack(base.wrapping_add(u64::from(at))) else {
                        return false;
                    };
                    place.regs[usize::from(reg & 15)] = v;
                }
                Op::Machine(code) => {
                    let at = place.regs[RSP].wrapping_add(if code { 8 } else { 0 });
                    let (Some(rip), Some(rsp)) = (stack(at), stack(at.wrapping_add(24))) else {
                        return false;
                    };
                    (place.rip, place.regs[RSP]) = (rip, rsp);
                    return rsp > before;
                }
            }
        }
    }
    ret(place, stack) && place.regs[RSP] > before
}

fn ret(place: &mut Place, stack: &dyn Fn(u64) -> Option<u64>) -> bool {
    let Some(rip) = stack(place.regs[RSP]) else {
        return false;
    };
    place.rip = rip;
    place.regs[RSP] = place.regs[RSP].wrapping_add(8);
    true
}

/// The innermost frame may be in its epilogue, whose steps the unwind information of version 1
/// does not tell: `code` (the bytes from the instruction on) is read as `add rsp, n` or `lea rsp,
/// [reg+n]` (or neither), `pop`s, and a return or a jump out. True: it was one, and `place` is the
/// caller's. `outside`: whether a jump by that many bytes from `code`'s start leaves the function.
pub(super) fn epilogue(
    place: &mut Place,
    code: &[u8],
    stack: &dyn Fn(u64) -> Option<u64>,
    outside: &dyn Fn(i64) -> bool,
) -> bool {
    let long = |at: usize| {
        code.get(at..at + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mut p = *place;
    let mut at = 0;
    match *code {
        [0x48, 0x83, 0xc4, n, ..] => {
            p.regs[RSP] = p.regs[RSP].wrapping_add_signed(i64::from(n as i8));
            at = 4;
        }
        [0x48, 0x81, 0xc4, ..] => {
            let Some(n) = long(3) else { return false };
            p.regs[RSP] = p.regs[RSP].wrapping_add_signed(i64::from(n));
            at = 7;
        }
        // lea rsp, [reg+disp]: no SIB byte, and rsp as the target.
        [rex @ (0x48 | 0x49), 0x8d, modrm, n, ..]
            if modrm & 0x38 == 0x20 && modrm & 7 != 4 && matches!(modrm >> 6, 1 | 2) =>
        {
            let reg = usize::from(modrm & 7 | (rex & 1) << 3);
            let (n, len) = if modrm >> 6 == 1 {
                (i64::from(n as i8), 4)
            } else {
                (i64::from(long(3).unwrap_or(0)), 7)
            };
            p.regs[RSP] = p.regs[reg].wrapping_add_signed(n);
            at = len;
        }
        _ => {}
    }
    let mut pops = at > 0;
    loop {
        let (reg, len) = match code.get(at..) {
            Some([0x41, b @ 0x58..=0x5f, ..]) => (b - 0x58 + 8, 2),
            Some([b @ 0x58..=0x5f, ..]) if *b != 0x5c => (b - 0x58, 1),
            _ => break,
        };
        let Some(v) = stack(p.regs[RSP]) else {
            return false;
        };
        p.regs[usize::from(reg)] = v;
        p.regs[RSP] = p.regs[RSP].wrapping_add(8);
        at += len;
        pops = true;
    }
    let ends = match code.get(at..) {
        Some([0xc3 | 0xc2, ..] | [0xf3, 0xc3, ..]) => true,
        // (A jump out alone may be any jump: only after the stack was given back.)
        Some([0xe9, ..]) => {
            pops && long(at + 1).is_some_and(|n| outside(at as i64 + 5 + i64::from(n)))
        }
        Some([0x48, 0xff, 0x25, ..] | [0xff, 0x25, ..] | [0x48, 0xff, 0xe0, ..]) => pops,
        _ => false,
    };
    if !ends || !ret(&mut p, stack) {
        return false;
    }
    *place = p;
    true
}
