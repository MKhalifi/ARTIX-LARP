//! Analyses of a program's lanes and waves made before it is lowered: VGPR
//! values made of scalars, whether a wave64 program's wave-wide values allow
//! host waves of their own, the LDS meetings of two half waves, and the
//! lane that tells the halves apart. A child module of `lower`, split out of
//! it to keep that file under the asset policy's size limit.

#![allow(clippy::wildcard_imports)]

use super::*;

/// VGPR values made of scalars ([`scalar_made`]).
#[derive(Default)]
pub(super) struct Made {
    /// The instructions and VGPR joins that make such a value.
    pub(super) makes: HashSet<Value>,
    /// The instructions among them, by site: evaluated once more in every lane, whatever EXEC.
    pub(super) evals: HashSet<(usize, usize)>,
    /// `v_readfirstlane_b32` sites that read one where the lanes in EXEC hold it.
    pub(super) reads: HashSet<(usize, usize)>,
}

/// The compiler computes with scalars in VGPRs (a float operation has no scalar form) and
/// takes the result back with `v_readfirstlane_b32`: every lane in EXEC holds the same number,
/// a function of scalars. Two host waves need not exchange such a read (two or four group
/// barriers): each lane computes the number itself, with the operation's operands replaced by
/// the numbers they were made as, whether it is in EXEC or not (a lane outside EXEC keeps
/// its register, which the value proper still says).
///
/// A value is made of scalars when a plain operation (or a buffer load at such an address)
/// writes it from constants, scalars the whole console wave shares, and such values; or a
/// join brings such values over edges the wave takes together (`all`: the blocks every lane
/// runs). An operand, and the read at the end, must stand where the lanes in EXEC all hold
/// the made number: the write was not masked (every lane that passed it has it), or it was
/// masked by an EXEC that holds every lane of the EXEC here and that no block between the
/// two can have changed (`covers`).
/// `shared` are the scalars that are not the wave's: a waterfall loop's first-lane reads and
/// what a loop over a wave OR's own bits keeps per host wave, with all that derives from them.
// shortcut: with no lane in EXEC the console's first-lane read gives lane 0's register, which
// such a lane does not hold as made; the made number is given all the same. The compiler reads
// a first lane only for values it uses under that EXEC.
pub(super) fn scalar_made(p: &Program, st: &Structured, all: &[bool], per_lane: &[Value]) -> Made {
    const PLAIN: &[&str] = &[
        "v_mov_b32", "v_add_f32", "v_sub_f32", "v_subrev_f32", "v_mul_f32", "v_mul_legacy_f32",
        "v_rcp_f32", "v_rcp_iflag_f32", "v_rsq_f32", "v_sqrt_f32", "v_max_f32", "v_min_f32",
        "v_fma_f32", "v_mad_f32", "v_mad_legacy_f32", "v_cvt_f32_u32", "v_cvt_f32_i32",
        "v_cvt_u32_f32", "v_cvt_i32_f32", "v_add_nc_u32", "v_sub_nc_u32", "v_subrev_nc_u32",
        "v_mul_lo_u32", "v_mul_hi_u32", "v_lshlrev_b32", "v_lshrrev_b32", "v_ashrrev_i32",
        "v_and_b32", "v_or_b32", "v_xor_b32", "v_not_b32", "v_lshl_add_u32", "v_add3_u32",
        "v_min_u32", "v_max_u32", "v_floor_f32", "v_trunc_f32", "v_rndne_f32", "v_ceil_f32",
        "v_cvt_f32_f16", "v_cvt_f32_ubyte0", "v_cvt_f32_ubyte1", "v_cvt_f32_ubyte2",
        "v_cvt_f32_ubyte3", "v_fma_mix_f32",
    ];
    let n = p.blocks.len();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    // scalars that derive from a per-lane or per-host-wave scalar (through scalars: what a
    // VGPR or a lane mask gives back to a scalar is a first lane, a lane or a ballot)
    let scalar = |r: Reg| matches!(r, Reg::Scc) || matches!(r, Reg::S(c) if c != EXEC && c != EXEC + 1);
    let mut tainted: HashSet<Value> = per_lane.iter().copied().collect();
    let mut def: HashMap<Value, usize> = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        def.extend(block.phis.iter().map(|phi| (phi.value, b)));
        def.extend(block.insts.iter().flat_map(|i| i.writes.iter().map(move |w| (w.1, b))));
    }
    let mut changed = !tainted.is_empty();
    while changed {
        changed = false;
        for block in &p.blocks {
            for phi in &block.phis {
                if scalar(phi.reg) && phi.args.iter().any(|a| tainted.contains(a)) {
                    changed |= tainted.insert(phi.value);
                }
            }
            for inst in &block.insts {
                if inst.reads.iter().any(|r| scalar(r.0) && tainted.contains(&r.1)) {
                    for w in inst.writes.iter().filter(|w| scalar(w.0)) {
                        changed |= tainted.insert(w.1);
                    }
                }
            }
        }
    }
    // The blocks that can run after block `from` before one of `walls` runs again (the walls
    // themselves where reached).
    let onward = |from: usize, walls: &[(usize, usize)]| -> Vec<bool> {
        let mut seen = vec![false; n];
        let mut stack = p.blocks[from].exit.successors();
        while let Some(x) = stack.pop() {
            if !std::mem::replace(&mut seen[x], true) && !walls.iter().any(|w| w.0 == x) {
                stack.extend(p.blocks[x].exit.successors());
            }
        }
        seen
    };
    // Whether the lanes in EXEC at `at` were in EXEC at each of `sites` (the writes a made
    // value comes from; a lane that holds the value passed the one that wrote it last).
    let bools = std::cell::RefCell::new(st.bools.clone());
    let covers = |sites: &[(usize, usize)], at: (usize, usize)| -> bool {
        let here = st.guards[at.0][at.1];
        sites.iter().all(|&(b, i)| {
            let there = st.guards[b][i];
            let Some(g) = there else {
                return true; // no lane passed that write outside EXEC
            };
            // EXEC here is that EXEC or a part of it (as functions of the lanes' mask bits;
            // what holds in every lane that enters this block counts for the lanes here)
            if there != here
                && !here.is_some_and(|h| bools.borrow_mut().implies(h, g))
                && !bools.borrow_mut().implies(st.reach[at.0], g)
            {
                return false;
            }
            if b == at.0 && i < at.1 {
                return true;
            }
            // That function names the same lanes as it did at the write, unless a value it
            // reads was written anew on the way from that write to here. A way that passes
            // another of the writes does not count: the value is then that one's.
            let after = onward(b, sites);
            st.bools.support(g).iter().all(|a| {
                a.values().all(|v| {
                    def.get(&v).is_none_or(|&d| {
                        !after[d] || !(d == at.0 || !sites.iter().any(|w| w.0 == d) && onward(d, sites)[at.0])
                    })
                })
            })
        })
    };
    let sections: Vec<_> = (0..n).map(|b| crate::emit::wave::sections(p, b)).collect();
    let mut sites: HashMap<Value, Vec<(usize, usize)>> = HashMap::new();
    let mut out = Made::default();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                if !matches!(phi.reg, Reg::V(_))
                    || sites.contains_key(&phi.value)
                    || !block.preds.iter().all(|&q| all.get(q).copied().unwrap_or(false))
                    || !phi.args.iter().all(|a| sites.contains_key(a))
                {
                    continue;
                }
                let mut from: Vec<(usize, usize)> = phi.args.iter().flat_map(|a| sites[a].clone()).collect();
                from.sort_unstable();
                from.dedup();
                sites.insert(phi.value, from);
                out.makes.insert(phi.value);
                changed = true;
            }
            for (i, inst) in block.insts.iter().enumerate() {
                let name = inst.name();
                if sections[b].iter().any(|(s, sec)| i > *s && i < sec.end) {
                    continue;
                }
                let made_at = |reg: u8, sites: &HashMap<Value, Vec<(usize, usize)>>, covers: &dyn Fn(&[(usize, usize)], (usize, usize)) -> bool| {
                    inst.read(Reg::V(reg)).is_some_and(|y| sites.get(&y).is_some_and(|s| covers(s, (b, i))))
                };
                if name == "v_readfirstlane_b32" {
                    if let Fields::Valu(v) = &inst.fields
                        && let Some(&Operand::Vector { reg, .. }) = v.src.first()
                        && made_at(reg, &sites, &covers)
                    {
                        changed |= out.reads.insert((b, i));
                    }
                    continue;
                }
                if out.evals.contains(&(b, i)) {
                    continue;
                }
                // (scalars: the wave's own, and no lane mask but EXEC)
                if inst.reads.iter().any(|&(r, x)| scalar(r) && (tainted.contains(&x) || is_mask(x)))
                    || inst.writes.iter().any(|w| !matches!(w.0, Reg::V(_)))
                    || inst.writes.is_empty()
                {
                    continue;
                }
                let ok = match &inst.fields {
                    Fields::Valu(v) => {
                        PLAIN.contains(&name)
                            && v.dpp.is_none()
                            && v.sdwa.is_none()
                            && inst.writes.len() == 1
                            && matches!(v.dst, Some(Operand::Vector { dwords: 1, .. }))
                            && v.src.iter().all(|op| match *op {
                                Operand::Vector { reg, dwords } => dwords == 1 && made_at(reg, &sites, &covers),
                                Operand::Scalar { .. } | Operand::Const(_) | Operand::Literal(_) => true,
                                _ => false,
                            })
                    }
                    Fields::Buffer { addr, soffset, offen, idxen, lds, tfe, .. } => {
                        name.starts_with("buffer_load_")
                            && !lds
                            && !tfe
                            && matches!(soffset, Operand::Scalar { .. } | Operand::Const(_))
                            && match *addr {
                                Operand::Vector { reg, dwords } if *offen || *idxen => {
                                    (0..dwords).all(|k| made_at(reg + k, &sites, &covers))
                                }
                                _ => true,
                            }
                    }
                    Fields::Image { addr, .. } => {
                        matches!(name, "image_load" | "image_load_mip")
                            && addr.iter().all(|op| match *op {
                                Operand::Vector { reg, dwords } => (0..dwords).all(|k| made_at(reg + k, &sites, &covers)),
                                _ => false,
                            })
                    }
                    _ => false,
                };
                if ok {
                    for w in &inst.writes {
                        sites.insert(w.1, vec![(b, i)]);
                        out.makes.insert(w.1);
                    }
                    out.evals.insert((b, i));
                    changed = true;
                }
            }
        }
    }
    out
}

/// What a register value holds, for [`wave_local`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wave {
    /// Nothing that depends on how the threads are divided into waves.
    Plain,
    /// The number of the wave's first lane in a mask (`s_ff1`).
    First,
    /// A reduction over the wave's lanes: a count, a sum, a minimum...
    Total(crate::emit::wave::Op),
    /// A count or sum over the lanes below this one.
    Prefix,
    /// Derived from what a first-lane atomic returned: the slots the wave reserved.
    Base,
    /// A mix the idiom does not make.
    Mixed,
}

/// Whether a console wave64 program may run with each host wave as a wave of its own
/// ([`with_local_waves`]): its wave-wide values are used only as the allocation idiom uses
/// them, which does not care how the threads are divided into waves. A first-lane number only
/// picks the first lane; a count or sum only goes into that lane's atomic on a shared counter;
/// a prefix only goes onto the base that atomic returned; the first lane does nothing else.
/// Anything else done with them takes one wave to be the whole thread group (a tile's result,
/// say) and is refused, with the offset and what was found.
/// Lane masks read as numbers by other instructions and lane reads outside whole-wave sections
/// are stopped by the lowering itself.
// shortcut: `v_readfirstlane` of a value that differs between lanes is taken as it is (this
// host wave's first lane), and a guarded write of a plain value over a wave-dependent one is
// the only mix of old and new lanes that is looked at.
pub(in crate::emit) fn wave_local(p: &Program, st: &Structured) -> Result<(), (usize, &'static str)> {
    use crate::emit::wave::{Op, Shape};
    const FIRST: Why = "a wave's first-lane number used as data";
    const TOTAL: Why = "a count or sum over the wave used as data";
    const PREFIX: Why = "a count or sum over the lanes below used without a reserved base";
    const MIXED: Why = "a value that depends on the wave on some paths only";
    const EFFECT: Why = "a write by the wave's first lane other than its reservation";
    // by hash ([`crate::emit::by_hash::OWN_BARRIERS`]): the reservation may be on a counter in LDS
    let lds_counter = crate::emit::by_hash::current_lowering().own_barriers.is_some();
    fn of(kind: &HashMap<Value, Wave>, v: Option<Value>) -> Wave {
        v.and_then(|v| kind.get(&v).copied()).unwrap_or(Wave::Plain)
    }
    fn put(kind: &mut HashMap<Value, Wave>, v: Value, k: Wave) {
        if k == Wave::Plain {
            kind.remove(&v);
        } else {
            kind.insert(v, k);
        }
    }
    let wild = |k: Wave| !matches!(k, Wave::Plain | Wave::Base);
    let why = |k: Wave| match k {
        Wave::First => FIRST,
        Wave::Total(_) => TOTAL,
        Wave::Prefix => PREFIX,
        _ => MIXED,
    };
    // a mask (by its low dword) under which only a wave's first lane runs
    let first_mask = |firsts: &HashSet<Value>, m: Option<Value>| {
        m.and_then(|m| st.masks.get(&m)).is_some_and(|&b| {
            st.bools
                .support(b)
                .iter()
                .any(|a| matches!(a, Atom::Lane(v) if firsts.contains(v)))
        })
    };
    // One instruction outside a section: the kind of what it writes, and whether it is a
    // first lane's reservation.
    let step = |inst: &Inst, kind: &HashMap<Value, Wave>, firsts: &mut HashSet<Value>| -> Result<(Wave, bool), Why> {
        let name = inst.name();
        let val = |op: &Operand| match *op {
            Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
            Operand::Scalar { code, .. } if code != NULL => inst.read(Reg::S(code)),
            _ => None,
        };
        let ops: Vec<Operand> = match &inst.fields {
            Fields::Valu(v) => v.src.clone(),
            Fields::Sop { dst, src, .. } => {
                let mut o = src.clone();
                if matches!(name, "s_addk_i32" | "s_mulk_i32") {
                    o.extend(dst.iter().copied());
                }
                o
            }
            Fields::Buffer { data, .. } if name.contains("_atomic_") || name.contains("_store_") => {
                data.iter().copied().collect()
            }
            Fields::Ds { data, .. } if name == "ds_add_rtn_u32" && lds_counter => data.clone(),
            _ => Vec::new(),
        };
        let kinds: Vec<Wave> = ops.iter().map(|o| of(kind, val(o))).collect();
        // Everything else it reads (addresses, descriptors, SCC, the high dwords of wide
        // operands) must not depend on the wave. Not EXEC, and not the old value of a VGPR it
        // writes, which only the lanes outside EXEC keep.
        let named: Vec<Value> = ops.iter().filter_map(&val).collect();
        for &(r, v) in &inst.reads {
            let kept = matches!(r, Reg::V(_)) && inst.writes.iter().any(|w| w.0 == r);
            if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) || kept || named.contains(&v) {
                continue;
            }
            let k = of(kind, Some(v));
            if wild(k) {
                return Err(why(k));
            }
        }
        let w = kinds.iter().copied().find(|&k| wild(k)).unwrap_or(Wave::Mixed);
        let sum = |k: Wave| k == Wave::Total(Op::AddU);
        let is_mask = |o: &Operand| {
            val(o).is_some_and(|v| st.masks.contains_key(&v) || st.highs.contains_key(&v))
        };
        let mut reserved = false;
        let out = match (name, &kinds[..]) {
            ("s_ff1_i32_b64" | "s_ff1_i32_b32", _) if ops.first().is_some_and(is_mask) => Wave::First,
            ("s_bcnt1_i32_b64" | "s_bcnt1_i32_b32", _) if ops.first().is_some_and(is_mask) => {
                Wave::Total(Op::AddU)
            }
            // bits of a mask below the lane; with -1 for the mask, the lane's number
            ("v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32", [_, b]) => {
                match (matches!(ops[0], Operand::Scalar { .. }), *b) {
                    (_, Wave::Prefix) | (true, Wave::Plain | Wave::Base) => Wave::Prefix,
                    (false, Wave::Plain | Wave::Base) => Wave::Plain,
                    (_, k) => return Err(why(k)),
                }
            }
            // nothing wave-dependent goes in; what derives from a reserved base stays marked
            _ if !kinds.iter().any(|&k| wild(k)) => {
                let derives = matches!(inst.fields, Fields::Valu(_) | Fields::Sop { .. });
                if derives && kinds.contains(&Wave::Base) { Wave::Base } else { Wave::Plain }
            }
            ("v_mov_b32" | "s_mov_b32", [k]) => *k,
            ("v_cmp_eq_i32" | "v_cmp_eq_u32" | "v_cmpx_eq_i32" | "v_cmpx_eq_u32", [a, b]) => {
                // the lane whose own number is the first lane's
                let lane = match (*a, *b) {
                    (Wave::First, k) if !wild(k) => &ops[1],
                    (k, Wave::First) if !wild(k) => &ops[0],
                    _ => return Err(why(w)),
                };
                if !matches!(lane, Operand::Vector { .. }) {
                    return Err(FIRST);
                }
                let mask = match &inst.fields {
                    _ if name.starts_with("v_cmpx") => inst.write(Reg::S(EXEC)),
                    Fields::Valu(v) => match v.dst {
                        Some(Operand::Scalar { code, .. }) => inst.write(Reg::S(code)),
                        _ => None,
                    },
                    _ => None,
                };
                firsts.extend(mask);
                Wave::Plain
            }
            ("v_add_nc_u32" | "s_add_i32", [a, b]) => match (*a, *b) {
                (Wave::Prefix, Wave::Base) | (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain | Wave::Prefix) | (Wave::Plain, Wave::Prefix) => Wave::Prefix,
                (x, y) if sum(x) && sum(y) => x,
                _ => return Err(why(w)),
            },
            ("v_sub_nc_u32" | "s_sub_i32", [a, b]) => match (*a, *b) {
                (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain) => Wave::Prefix,
                (Wave::Plain, y) if sum(y) && matches!(ops[0], Operand::Const(128)) => y,
                _ => return Err(why(w)),
            },
            ("s_mul_i32" | "v_mul_lo_u32" | "v_mul_u32_u24", [a, b]) => match (*a, *b) {
                (x, Wave::Plain) | (Wave::Plain, x) if sum(x) || x == Wave::Prefix => x,
                _ => return Err(why(w)),
            },
            ("s_lshl_b32", [x, Wave::Plain]) | ("v_lshlrev_b32", [Wave::Plain, x])
                if sum(*x) || *x == Wave::Prefix =>
            {
                *x
            }
            ("v_lshl_add_u32", [Wave::Prefix, Wave::Plain, c]) if !wild(*c) => {
                if *c == Wave::Base { Wave::Base } else { Wave::Prefix }
            }
            // The multiply and the add above in one instruction: a prefix times a plain size,
            // onto the reserved base or not. The compiler makes it where every lane takes the
            // same number of slots (the first lane reserves count * size, each lane takes
            // base + prefix * size; CS_ScanMip0-3 at 0x6b4 / 0x61c).
            ("v_mad_u32_u24", [Wave::Prefix, Wave::Plain, c] | [Wave::Plain, Wave::Prefix, c]) if !wild(*c) => {
                if *c == Wave::Base { Wave::Base } else { Wave::Prefix }
            }
            // the same on a counter in the group's LDS, which every wave of the group shares
            ("ds_add_rtn_u32", [Wave::Total(Op::AddU)]) if lds_counter => {
                if !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            // the reservation: the first lane adds its wave's total to a shared counter
            (_, [Wave::Total(op)]) if name.contains("_atomic_") => {
                let want = match op {
                    Op::AddU => "buffer_atomic_add",
                    Op::MinU => "buffer_atomic_umin",
                    Op::MaxU => "buffer_atomic_umax",
                    Op::MinI => "buffer_atomic_smin",
                    Op::MaxI => "buffer_atomic_smax",
                    Op::Or => "buffer_atomic_or",
                    Op::And => "buffer_atomic_and",
                    Op::Xor => "buffer_atomic_xor",
                    _ => "",
                };
                if name != want || !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            _ => return Err(why(w)),
        };
        Ok((out, reserved))
    };
    let sections: Vec<_> = (0..p.blocks.len()).map(|b| crate::emit::wave::sections(p, b)).collect();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let pass = |kind: &mut HashMap<Value, Wave>, firsts: &mut HashSet<Value>, check: bool| -> Result<(), (usize, Why)> {
        // Values a guarded write made plain in its own lanes only, with the block and the
        // guard: the lanes outside the guard keep a wave-dependent old value.
        let mut own: HashMap<Value, (usize, Bool)> = HashMap::new();
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                let mut k = Wave::Plain;
                for (n, &a) in phi.args.iter().enumerate() {
                    let x = of(kind, Some(a));
                    k = match (k, x) {
                        _ if n == 0 => x,
                        (k, x) if k == x => k,
                        (Wave::Plain, m @ (Wave::Base | Wave::Prefix))
                        | (m @ (Wave::Base | Wave::Prefix), Wave::Plain) => m,
                        _ => Wave::Mixed,
                    };
                }
                put(kind, phi.value, k);
            }
            for (i, inst) in block.insts.iter().enumerate() {
                // inside a whole-wave section: what the simulation found each value to be
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let k = match sec.shapes.get(&w) {
                            None => Wave::Mixed,
                            Some(&Shape::K(_)) => Wave::Plain,
                            Some(&Shape::Value(v)) => of(kind, Some(v)),
                            Some(&Shape::Masked(src, _, _)) => of(kind, Some(src)),
                            Some(&Shape::Active(op, src, mask, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Total(op),
                                // the first lane's own sum of a total is that total
                                Wave::Total(o) if o == op && first_mask(firsts, Some(mask)) => Wave::Total(op),
                                _ => Wave::Mixed,
                            },
                            Some(&Shape::Prefix(Op::AddU, src, mask, _, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Prefix,
                                Wave::Total(Op::AddU) if first_mask(firsts, Some(mask)) => Wave::Prefix,
                                _ => Wave::Mixed,
                            },
                            Some(_) => Wave::Mixed,
                        };
                        put(kind, w, k);
                    }
                    continue;
                }
                let name = inst.name();
                if name.starts_with("s_cbranch") {
                    continue; // with the block's exit, below
                }
                // An instruction under the same guard in the same block reads such a value only
                // in the lanes that hold the plain one (a guard is a function of register
                // values, which one run of a block does not change): plain to it.
                let held: Vec<Value> = match st.guards[b][i] {
                    Some(g) => inst
                        .reads
                        .iter()
                        .map(|r| r.1)
                        .filter(|v| {
                            own.get(v) == Some(&(b, g)) && kind.get(v) == Some(&Wave::Mixed)
                        })
                        .collect(),
                    None => Vec::new(),
                };
                for v in &held {
                    kind.remove(v);
                }
                let stepped = step(inst, kind, firsts);
                for &v in &held {
                    kind.insert(v, Wave::Mixed);
                }
                let (k, reserved) = match stepped {
                    Ok(r) => r,
                    Err(why) if check => return Err((inst.machine.offset, why)),
                    Err(_) => (Wave::Mixed, false),
                };
                // the same test as `Lower::inst`'s `effect`
                let effect = matches!(inst.fields, Fields::Exp { .. })
                    || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
                    || name.contains("store")
                    || name.contains("atomic")
                    || matches!(inst.fields, Fields::Ds { .. })
                        && !(name.starts_with("ds_read")
                            || name.starts_with("ds_swizzle")
                            || name.contains("permute"));
                if check && effect && !reserved && first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err((inst.machine.offset, EFFECT));
                }
                let guard = st.guards[b][i];
                for &(r, w) in &inst.writes {
                    let mut kw = match r {
                        // "some lane is counted" keeps the count's kind; any other SCC is one bit of data
                        Reg::Scc if !name.starts_with("s_bcnt1") => {
                            if wild(k) { Wave::Mixed } else { Wave::Plain }
                        }
                        _ => k,
                    };
                    // A guarded write leaves the old value in the lanes outside EXEC: mixed,
                    // but plain to what reads it under the same guard (`own`). The compiler
                    // reuses a register that held a prefix for the record the lanes store
                    // (CS_TemporalResolve2_Opaque_FrameStatistics at 0x2098: v4, the count
                    // below from 0x2060, becomes a copy of the record under the guard of the
                    // store at 0x20a4).
                    if let Some(g) = guard
                        && matches!(r, Reg::V(_))
                        && kw == Wave::Plain
                    {
                        let old = inst.read(r);
                        let was = of(kind, old);
                        if matches!(was, Wave::First | Wave::Total(_) | Wave::Prefix)
                            || was == Wave::Mixed && old.is_some_and(|o| own.contains_key(&o))
                        {
                            kw = Wave::Mixed;
                            own.insert(w, (b, g));
                        }
                    }
                    put(kind, w, kw);
                }
            }
            // a branch on "some lane is counted": fine where the structure made it the lane's
            // own bit (the mask is EXEC under a scalar condition)
            if check
                && let Some(last) = block.insts.last()
                && last.name().starts_with("s_cbranch_scc")
                && let Some(scc) = last.read(Reg::Scc)
                && wild(of(kind, Some(scc)))
            {
                let own = matches!(st.exits[b], LaneExit::Branch { when, .. }
                    if !st.bools.support(when).iter().any(|a| matches!(a, Atom::Uniform(v) if *v == scc)));
                if !own {
                    return Err((last.machine.offset, TOTAL));
                }
            }
        }
        Ok(())
    };
    let mut kind: HashMap<Value, Wave> = HashMap::new();
    let mut firsts: HashSet<Value> = HashSet::new();
    // to a fixpoint (values carried around loops), then once more to say what is wrong
    let mut settled = false;
    for _ in 0..16 {
        let before = (kind.clone(), firsts.len());
        pass(&mut kind, &mut firsts, false)?;
        if (&before.0, before.1) == (&kind, firsts.len()) {
            settled = true;
            break;
        }
    }
    if !settled {
        return Err((0, MIXED));
    }
    pass(&mut kind, &mut firsts, true)
}

/// The mode of a group barrier the translation adds (host waves meeting):
/// a wait for the group with a shared-memory fence.
pub(super) const MEETING_MODE: u32 = 1 | 8;

/// LDS accesses of a console wave run as two host waves, where some sit in blocks that only
/// some lanes run (`all` is [`all_lane_blocks`]): per IR block, whether the host waves meet (a
/// group barrier) at its start and before its exit. `None` if barriers cannot keep the
/// console's order.
///
/// The console runs the wave's lanes in step, so an LDS write is seen by every later read. Two
/// host waves keep that order if they meet between any two accesses of which one writes. A
/// barrier must be run by every thread, so it cannot stand in a lane branch's region; but
/// every way into and out of such a region passes a block all lanes run, and the waves meet
/// there: before the exit of an all-lane block into a region with LDS accesses, and at the
/// start of an all-lane block entered from one. Accesses in all-lane blocks get their own
/// barrier as before. What that cannot order is a write and a read inside one region (blocks
/// joined without an all-lane block between them): refused.
/// shortcut: two writes in one region are taken not to hit the same dword from both halves.
///
/// `lane`: the lanes' numbers in a thread group that is one console wave ([`half_lane`]). A
/// region that only lanes of one half of the console wave enter (lanes 0..31, or 32..63: one
/// host wave) may then read and write: that host wave runs its lanes in step, as the console
/// runs the wave, and the other half is not there. Only for a region of one block that an
/// all-lane block's branch skips to the block the region ends in (`if (lane < 16) { ... }`):
/// the lanes in it run the same instructions in the same order, and the other half goes
/// straight from the meeting before the region to the meeting after it.
pub(super) fn lds_meetings(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    lane: Option<Value>,
) -> Option<Vec<Meetings>> {
    let n = st.exits.len();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    // regions: blocks not every lane runs, joined by the edges between them
    let mut region: Vec<usize> = (0..n).collect();
    fn find(region: &mut [usize], mut b: usize) -> usize {
        while region[b] != b {
            region[b] = region[region[b]];
            b = region[b];
        }
        b
    }
    for b in 0..n {
        for t in succ(b) {
            if !all[b] && !all[t] {
                let (x, y) = (find(&mut region, b), find(&mut region, t));
                region[x] = y;
            }
        }
    }
    // per region: LDS reads, LDS writes
    let mut reads = vec![false; n];
    let mut writes = vec![false; n];
    for (b, block) in p.blocks.iter().enumerate().take(n) {
        if all[b] {
            continue;
        }
        let r = find(&mut region, b);
        for i in &block.insts {
            let name = i.name();
            if !matches!(i.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            if name.starts_with("ds_read") {
                reads[r] = true;
            } else {
                writes[r] = true;
            }
        }
    }
    let halves = lane.map(|v| half_atoms(p, v));
    let mut memo: HashMap<(Bool, Atom), bool> = HashMap::new();
    for r in (0..n).filter(|&r| reads[r] && writes[r]) {
        // the region's one block, between a branch of an all-lane block and that branch's
        // other way
        let blocks: Vec<usize> = (0..n).filter(|&b| !all[b] && find(&mut region, b) == r).collect();
        let one_half = match (&blocks[..], &halves) {
            (&[b], Some((lower, upper))) => {
                let skipped = match (&p.blocks[b].preds[..], st.exits[b]) {
                    (&[d], LaneExit::Jump(j)) => all[d] && all[j] && succ(d).contains(&j),
                    _ => false,
                };
                let only = |atoms: &[Atom], memo: &mut HashMap<(Bool, Atom), bool>| {
                    atoms.iter().any(|&a| holds_only_with(st, st.reach[b], a, memo))
                };
                skipped && (only(lower, &mut memo) || only(upper, &mut memo))
            }
            _ => false,
        };
        if !one_half {
            return None;
        }
    }
    let mut meet = vec![Meetings::default(); n];
    for b in 0..n {
        for t in succ(b) {
            if all[b] && !all[t] {
                let r = find(&mut region, t);
                meet[b].exit |= reads[r] || writes[r];
                meet[b].exit_writes |= writes[r];
            } else if !all[b] && all[t] {
                let r = find(&mut region, b);
                meet[t].start |= reads[r] || writes[r];
            }
        }
    }
    Some(meet)
}

/// [`lds_meetings`] for one IR block that every lane runs.
#[derive(Clone, Copy, Default)]
pub(super) struct Meetings {
    /// The host waves meet at its start: it is entered from a region with LDS accesses.
    pub(super) start: bool,
    /// They meet before its exit: it enters a region with LDS accesses.
    pub(super) exit: bool,
    /// One of the regions it enters writes LDS.
    pub(super) exit_writes: bool,
}

/// The LDS meetings of a split program ([`Lower::split_lds`]) that are left out
/// ([`lds_left_out`]).
#[derive(Default)]
pub(super) struct LdsLeft {
    /// LDS reads in blocks every lane runs, by (IR block, instruction).
    pub(super) reads: HashSet<(usize, usize)>,
    /// Per IR block: the meetings of [`lds_meetings`] at its start and before its exit.
    pub(super) start: Vec<bool>,
    pub(super) exit: Vec<bool>,
}

/// What an instruction is to the order of LDS accesses ([`lds_left_out`]).
#[derive(PartialEq)]
pub(super) enum LdsUse {
    Read,
    Write,
    /// The program's own `s_barrier`.
    Barrier,
    None,
}

pub(super) fn lds_use(inst: &Inst) -> LdsUse {
    let name = inst.name();
    match &inst.fields {
        Fields::Ds { .. } if name.starts_with("ds_swizzle") || name.contains("permute") => LdsUse::None,
        // (as `lds_meetings` and `Lower::inst` tell them)
        Fields::Ds { .. } if name.starts_with("ds_read") => LdsUse::Read,
        Fields::Ds { .. } => LdsUse::Write,
        // (a load into LDS, which the lowering refuses: taken to write all the same)
        Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. } => LdsUse::Write,
        Fields::Sopp { .. } if name == "s_barrier" => LdsUse::Barrier,
        _ => LdsUse::None,
    }
}

/// The LDS meetings of a split program left out:
/// a meeting not before a write, where no LDS write lies after the last meeting kept on any way
/// from the program's entry. The two host waves met there, or since the entry neither wrote; no
/// write lies between that meeting and the next one kept either (a write's own meeting, and the
/// one before a region that writes, always stay), so leaving it out joins two stretches between
/// meetings that hold only reads, which need no order between the halves.
///
/// `all`: the blocks every lane runs, where each LDS access gets its meeting (with `meet` `None`,
/// every block, which then holds all the accesses). `meet`: [`lds_meetings`]. The program's
/// `s_barrier` in such a block counts as a meeting kept; the barriers the lowering adds for its
/// own dwords (`group_sync`) do not count.
pub(super) fn lds_left_out(p: &Program, st: &Structured, all: &[bool], meet: Option<&[Meetings]>) -> LdsLeft {
    let n = p.blocks.len().min(st.exits.len()).min(all.len());
    let none = Meetings::default();
    let meet_at = |b: usize| meet.map_or(none, |m| m.get(b).copied().unwrap_or(none));
    // each access in such a block gets its own meeting ([`Lower::inst`], `lds_barrier`)
    let own = |b: usize| meet.is_none() || all[b];
    // the instructions of a whole-wave section past its first, which `Lower::inst` does not
    // lower (no meeting is made for them)
    let inside: Vec<HashSet<usize>> = (0..n)
        .map(|b| {
            crate::emit::wave::sections(p, b).iter().flat_map(|(&start, sec)| start + 1..sec.end).collect()
        })
        .collect();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    // Through block `b` entered with `dirty` (a write may lie after the last meeting kept): the
    // state at its exit; with `left`, the meetings left out on the way are noted.
    let walk = |b: usize, mut dirty: bool, mut left: Option<&mut LdsLeft>| -> bool {
        let m = meet_at(b);
        if m.start {
            if !dirty && let Some(l) = left.as_deref_mut() {
                l.start[b] = true;
            }
            dirty = false;
        }
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            let lowered = !inside[b].contains(&i);
            match lds_use(inst) {
                LdsUse::Write => dirty = true,
                LdsUse::Read if lowered && own(b) => {
                    if !dirty && let Some(l) = left.as_deref_mut() {
                        l.reads.insert((b, i));
                    }
                    dirty = false;
                }
                LdsUse::Barrier if lowered && all[b] => dirty = false,
                _ => {}
            }
        }
        if m.exit {
            if !dirty && !m.exit_writes && let Some(l) = left.as_deref_mut() {
                l.exit[b] = true;
            }
            dirty = false;
        }
        dirty
    };
    // to the fixpoint: a block's entry is dirty if the exit of a block before it is
    let mut dirty_in = vec![false; n];
    loop {
        let mut changed = false;
        for b in 0..n {
            if !walk(b, dirty_in[b], None) {
                continue;
            }
            for t in succ(b) {
                if t < n && !dirty_in[t] {
                    dirty_in[t] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut left = LdsLeft { reads: HashSet::new(), start: vec![false; n], exit: vec![false; n] };
    for b in 0..n {
        walk(b, dirty_in[b], Some(&mut left));
    }
    left
}

/// The value of the lanes' numbers (0..63) in a console wave64 compute program whose thread
/// group is one console wave in a row (64 x 1 x 1: the thread id's x on entry, `v0`), where
/// `by_hash` asks for it (`by_hash::HALF_WAVE_LDS`).
pub(super) fn half_lane(p: &Program, native: &crate::native::NativeProgram) -> Option<Value> {
    let StageIo::Cs(cs) = &native.io else { return None };
    if !crate::emit::by_hash::current_lowering().halves || !native.wave64 || cs.threads != [64, 1, 1] {
        return None;
    }
    p.inputs.iter().find(|i| i.0 == Reg::V(0)).map(|i| i.1)
}

/// The compares of the lane number `lane` (0..63) with a constant that only lanes of the lower
/// half of the console wave pass (0..31), and those only lanes of the upper half pass, as the
/// atoms of their results.
pub(super) fn half_atoms(p: &Program, lane: Value) -> (Vec<Atom>, Vec<Atom>) {
    let (mut lower, mut upper) = (Vec::new(), Vec::new());
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let Fields::Valu(v) = &inst.fields else { continue };
        let name = inst.name();
        let Some(rest) = name.strip_prefix("v_cmpx_").or_else(|| name.strip_prefix("v_cmp_")) else { continue };
        let Some(test) = rest.strip_suffix("_u32").or_else(|| rest.strip_suffix("_i32")) else { continue };
        if v.dpp.is_some() || v.sdwa.is_some() {
            continue;
        }
        let k = |o: &Operand| match *o {
            Operand::Const(c) => crate::resource::inline(c).filter(|&k| k < 64),
            Operand::Literal(x) if x < 64 => Some(x),
            _ => None,
        };
        let is_lane = |o: &Operand| matches!(*o, Operand::Vector { reg, .. } if inst.read(Reg::V(reg)) == Some(lane));
        // (the lane's number on the left of the test)
        let (test, k) = match &v.src[..] {
            [a, b] if is_lane(b) => match (k(a), test) {
                (Some(k), "gt") => ("lt", k),
                (Some(k), "lt") => ("gt", k),
                (Some(k), "ge") => ("le", k),
                (Some(k), "le") => ("ge", k),
                (Some(k), "eq") => ("eq", k),
                _ => continue,
            },
            [a, b] if is_lane(a) => match k(b) {
                Some(k) => (test, k),
                None => continue,
            },
            _ => continue,
        };
        let low = match test {
            "lt" if k <= 32 => true,
            "le" if k <= 31 => true,
            "eq" => k <= 31,
            "gt" if k >= 31 => false,
            "ge" if k >= 32 => false,
            _ => continue,
        };
        let atoms = inst.writes.iter().filter(|w| matches!(w.0, Reg::S(_))).map(|w| Atom::Lane(w.1));
        if low { lower.extend(atoms) } else { upper.extend(atoms) }
    }
    (lower, upper)
}

/// Whether `b` holds only in lanes where `a` does.
pub(super) fn holds_only_with(st: &Structured, b: Bool, a: Atom, memo: &mut HashMap<(Bool, Atom), bool>) -> bool {
    if b == Bool::FALSE {
        return true;
    }
    if let Some(&r) = memo.get(&(b, a)) {
        return r;
    }
    let r = match st.bools.node(b) {
        None => false,
        Some((x, lo, _)) if x == a => lo == Bool::FALSE,
        Some((_, lo, hi)) => holds_only_with(st, lo, a, memo) && holds_only_with(st, hi, a, memo),
    };
    memo.insert((b, a), r);
    r
}

/// Masks held as numbers or constant lane sets in guards or lane branches: the lane tests its
/// own bit by its console lane.
pub(super) fn lane_constant_masks(st: &Structured) -> bool {
    let whens = st.exits.iter().filter_map(|e| match *e {
        LaneExit::Branch { when, .. } => Some(when),
        _ => None,
    });
    let mut work: Vec<Bool> = st.guards.iter().flatten().flatten().copied().chain(whens).collect();
    // Through lane-mask joins too: an edge that brings a number or a constant lane set needs
    // the lane's own bit of it.
    // shortcut: masks only selects read (`v_cndmask_b32`, carries in) are not followed; such
    // a program still stops with "a constant lane mask" or "an opaque lane mask".
    let (mut seen, mut joins) = (HashSet::new(), HashSet::new());
    while let Some(g) = work.pop() {
        if !seen.insert(g) {
            continue;
        }
        for a in st.bools.support(g) {
            match a {
                Atom::Opaque(..) | Atom::Constant(_) => return true,
                Atom::Phi(id) if joins.insert(id) => {
                    if let Some(edges) = st.phi_masks.get(&id) {
                        work.extend(edges.iter().copied());
                    }
                }
                _ => {}
            }
        }
    }
    false
}

