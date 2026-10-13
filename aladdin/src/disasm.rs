//! Recursive-descent tracing of 65816 code, plus listing and routine reports.
//!
//! The 65816 decodes immediates differently depending on the M and X flags,
//! so the tracer carries them along every path: REP/SEP change them, SEC/CLC
//! followed by XCE switches emulation mode, and PHP/PLP pairs are matched.
//! Two heuristics keep it simple: a called routine starts with the caller's
//! flags, and a call returns with them unchanged.

use crate::opcodes::{operand_len, Mode, OPCODES};
use crate::rom::Rom;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

/// M and X flags; true means 8-bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Flags {
    pub m8: bool,
    pub x8: bool,
}

impl Flags {
    pub const EMULATION: Flags = Flags { m8: true, x8: true };

    fn describe(self) -> String {
        format!(
            "m{} x{}",
            if self.m8 { 8 } else { 16 },
            if self.x8 { 8 } else { 16 }
        )
    }
}

#[derive(Clone)]
struct State {
    flags: Flags,
    emu: bool,
    carry: Option<bool>,
    php: Vec<Flags>,
}

pub struct Instr {
    pub addr: u32,
    pub op: u8,
    pub len: usize,
    pub flags: Flags,
    /// Where control can go next without a call (fallthrough, branches, jumps).
    pub succs: Vec<usize>,
    /// Routines called from here (JSR/JSL).
    pub calls: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LabelKind {
    Loc,
    Sub,
    Vector,
}

pub struct Seed {
    pub addr: u32,
    pub name: Option<String>,
    pub kind: LabelKind,
    pub flags: Flags,
    pub emu: bool,
}

#[derive(Default)]
pub struct Disassembly {
    /// Decoded instructions keyed by file offset.
    pub instrs: BTreeMap<usize, Instr>,
    /// Labels keyed by file offset.
    pub labels: BTreeMap<usize, (LabelKind, String)>,
    pub entry_flags: BTreeMap<usize, Flags>,
    /// Indirect jumps and calls the tracer could not follow.
    pub unresolved: Vec<String>,
    pub warnings: Vec<String>,
}

fn bank_wrap(pc: u32, delta: i32) -> u32 {
    (pc & 0xFF_0000) | (pc as i32).wrapping_add(delta) as u32 & 0xFFFF
}

impl Disassembly {
    fn add_label(&mut self, off: usize, addr: u32, kind: LabelKind, name: Option<String>) {
        let name = name.unwrap_or_else(|| {
            let prefix = if kind == LabelKind::Loc { "loc" } else { "sub" };
            format!("{prefix}_{addr:06X}")
        });
        match self.labels.get(&off) {
            Some((old, _)) if *old >= kind => {}
            _ => {
                self.labels.insert(off, (kind, name));
            }
        }
    }

    pub fn trace(rom: &Rom, seeds: &[Seed]) -> Disassembly {
        let mut d = Disassembly::default();
        let mut work: Vec<(u32, State)> = Vec::new();
        for s in seeds {
            let Some(off) = rom.offset(s.addr) else {
                d.warnings
                    .push(format!("seed ${:06X} is not in ROM", s.addr));
                continue;
            };
            d.add_label(off, s.addr, s.kind, s.name.clone());
            d.entry_flags.entry(off).or_insert(s.flags);
            let st = State {
                flags: s.flags,
                emu: s.emu,
                carry: None,
                php: Vec::new(),
            };
            work.push((s.addr, st));
        }

        let mut tables: Vec<PendingTable> = Vec::new();
        loop {
            while let Some((start, mut st)) = work.pop() {
                let mut pc = start;
                loop {
                    let Some(off) = rom.offset(pc) else {
                        d.warnings
                            .push(format!("control flow leaves ROM at ${pc:06X}"));
                        break;
                    };
                    if let Some(seen) = d.instrs.get(&off) {
                        if seen.flags != st.flags {
                            d.warnings.push(format!(
                                "${pc:06X} reached as {} but first decoded as {}",
                                st.flags.describe(),
                                seen.flags.describe()
                            ));
                        }
                        break;
                    }
                    let op = rom.data[off];
                    let (_, mode) = OPCODES[op as usize];
                    let len = 1 + operand_len(mode, st.flags.m8, st.flags.x8);
                    if off + len > rom.data.len() || overlaps(&d.instrs, off, len) {
                        d.warnings
                            .push(format!("${pc:06X} overlaps another instruction; stopped"));
                        break;
                    }
                    let operand = rom.data[off + 1..off + len]
                        .iter()
                        .rev()
                        .fold(0u32, |acc, &b| acc << 8 | b as u32);
                    let next = bank_wrap(pc, len as i32);
                    let flags = st.flags;
                    let mut succs = Vec::new();
                    let mut calls = Vec::new();
                    let mut falls_through = true;
                    let mut jump =
                        |d: &mut Disassembly, target: u32, kind: LabelKind, st: &State| match rom
                            .offset(target)
                        {
                            Some(t) => {
                                d.add_label(t, target, kind, None);
                                if kind == LabelKind::Sub {
                                    d.entry_flags.entry(t).or_insert(st.flags);
                                }
                                work.push((target, st.clone()));
                                Some(t)
                            }
                            None => {
                                d.warnings
                                    .push(format!("${pc:06X} targets ${target:06X} outside ROM"));
                                None
                            }
                        };

                    match op {
                        // Conditional branches.
                        0x10 | 0x30 | 0x50 | 0x70 | 0x90 | 0xB0 | 0xD0 | 0xF0 => {
                            let target = bank_wrap(next, operand as u8 as i8 as i32);
                            succs.extend(jump(&mut d, target, LabelKind::Loc, &st));
                        }
                        0x80 | 0x82 => {
                            let delta = if op == 0x80 {
                                operand as u8 as i8 as i32
                            } else {
                                operand as u16 as i16 as i32
                            };
                            succs.extend(jump(&mut d, bank_wrap(next, delta), LabelKind::Loc, &st));
                            falls_through = false;
                        }
                        0x4C => {
                            succs.extend(jump(
                                &mut d,
                                pc & 0xFF_0000 | operand,
                                LabelKind::Loc,
                                &st,
                            ));
                            falls_through = false;
                        }
                        0x5C => {
                            succs.extend(jump(&mut d, operand, LabelKind::Loc, &st));
                            falls_through = false;
                        }
                        0x20 | 0x22 => {
                            let target = if op == 0x20 {
                                pc & 0xFF_0000 | operand
                            } else {
                                operand
                            };
                            let callee = State {
                                php: Vec::new(),
                                carry: None,
                                ..st.clone()
                            };
                            calls.extend(jump(&mut d, target, LabelKind::Sub, &callee));
                        }
                        0x7C | 0xFC => {
                            let call = op == 0xFC;
                            tables.push(PendingTable {
                                site: off,
                                table: pc & 0xFF_0000 | operand,
                                call,
                                st: State {
                                    php: Vec::new(),
                                    carry: None,
                                    ..st.clone()
                                },
                            });
                            falls_through = call;
                        }
                        0x6C | 0xDC => {
                            let text = match op {
                                0x6C => format!("JMP (${operand:04X})"),
                                _ => format!("JML [${operand:04X}]"),
                            };
                            d.unresolved
                                .push(format!("${pc:06X}  {text}  [{}]", flags.describe()));
                            falls_through = false;
                        }
                        // RTS, RTL, RTI, STP, BRK.
                        0x60 | 0x6B | 0x40 | 0xDB | 0x00 => falls_through = false,
                        0xC2 if !st.emu => {
                            st.flags.m8 &= operand & 0x20 == 0;
                            st.flags.x8 &= operand & 0x10 == 0;
                        }
                        0xE2 => {
                            st.flags.m8 |= operand & 0x20 != 0;
                            st.flags.x8 |= operand & 0x10 != 0;
                        }
                        0xFB => match st.carry {
                            Some(true) => {
                                st.emu = true;
                                st.flags = Flags::EMULATION;
                            }
                            Some(false) => st.emu = false,
                            None => d.warnings.push(format!("${pc:06X} XCE with unknown carry")),
                        },
                        0x08 => st.php.push(st.flags),
                        0x28 => {
                            if let Some(f) = st.php.pop() {
                                st.flags = f;
                            }
                        }
                        _ => {}
                    }
                    st.carry = match op {
                        0x18 => Some(false),
                        0x38 => Some(true),
                        _ => None,
                    };
                    if falls_through {
                        if let Some(n) = rom.offset(next) {
                            succs.push(n);
                        }
                    }
                    d.instrs.insert(
                        off,
                        Instr {
                            addr: pc,
                            op,
                            len,
                            flags,
                            succs,
                            calls,
                        },
                    );
                    if !falls_through {
                        break;
                    }
                    pc = next;
                }
            }
            if tables.is_empty() {
                break;
            }
            // Code reachable so far is known; now read the jump tables it uses.
            for t in std::mem::take(&mut tables) {
                let site_addr = d.instrs[&t.site].addr;
                let targets = d.scan_table(rom, t.table, t.st.flags.x8);
                if targets.is_empty() {
                    let text = if t.call { "JSR" } else { "JMP" };
                    d.unresolved.push(format!(
                        "${site_addr:06X}  {text} (${:04X},x)  [{}]",
                        t.table & 0xFFFF,
                        t.st.flags.describe()
                    ));
                }
                for target in targets {
                    let off = rom
                        .offset(target)
                        .expect("scan_table only returns ROM targets");
                    // Every handler in a jump table is its own routine, called or jumped to.
                    d.add_label(off, target, LabelKind::Sub, None);
                    d.entry_flags.entry(off).or_insert(t.st.flags);
                    let site = d.instrs.get_mut(&t.site).expect("table site was decoded");
                    if t.call {
                        site.calls.push(off)
                    } else {
                        site.succs.push(off)
                    }
                    work.push((target, t.st.clone()));
                }
            }
        }
        d.warnings.sort();
        d.warnings.dedup();
        d
    }

    /// Reads the 16-bit entries of a `JMP/JSR (table,x)` jump table.
    ///
    /// The index is unknown, so the table's end is guessed: it stops at decoded
    /// code, at a label, at an entry below $8000 or pointing into the table, at
    /// the first target that lies past the table (tables usually sit right in
    /// front of their handlers), or at 128 entries when X is 8-bit.
    fn scan_table(&self, rom: &Rom, table: u32, x8: bool) -> Vec<u32> {
        let mut out = Vec::new();
        let Some(start) = rom.offset(table) else {
            return out;
        };
        let bank_end = (start / 0x8000 + 1) * 0x8000;
        let max = if x8 { 128 } else { 256 };
        let mut limit = bank_end.min(rom.data.len());
        for i in 0..max {
            let e = start + 2 * i;
            if e + 2 > limit
                || (i > 0 && self.labels.contains_key(&e))
                || covers(&self.instrs, e)
                || covers(&self.instrs, e + 1)
            {
                break;
            }
            let entry = u16::from_le_bytes([rom.data[e], rom.data[e + 1]]) as u32;
            let target = table & 0xFF_0000 | entry;
            let Some(t) = rom.offset(target) else { break };
            let mid_instruction = covers(&self.instrs, t) && !self.instrs.contains_key(&t);
            if (start..e + 2).contains(&t) || mid_instruction || rom.data[t] == 0x00 {
                break;
            }
            if t > e {
                limit = limit.min(t);
            }
            out.push(target);
        }
        out
    }

    pub fn code_bytes(&self) -> usize {
        self.instrs.values().map(|i| i.len).sum()
    }

    pub fn routines(&self) -> Vec<Routine> {
        let entries: Vec<usize> = self
            .labels
            .iter()
            .filter(|(_, (k, _))| *k != LabelKind::Loc)
            .map(|(&o, _)| o)
            .collect();
        let is_entry: BTreeSet<usize> = entries.iter().copied().collect();
        let mut out = Vec::new();
        for &entry in &entries {
            let mut body = BTreeSet::new();
            let mut callees = BTreeSet::new();
            let mut queue = VecDeque::from([entry]);
            while let Some(off) = queue.pop_front() {
                if off != entry && is_entry.contains(&off) {
                    callees.insert(off); // tail call / fallthrough into another routine
                    continue;
                }
                let Some(ins) = self.instrs.get(&off) else {
                    continue;
                };
                if !body.insert(off) {
                    continue;
                }
                callees.extend(ins.calls.iter().copied());
                queue.extend(ins.succs.iter().copied());
            }
            let has_indirect = body
                .iter()
                .any(|o| matches!(self.instrs[o].op, 0x6C | 0x7C | 0xDC | 0xFC));
            out.push(Routine {
                name: self.labels[&entry].1.clone(),
                addr: self.instrs.get(&entry).map_or(0, |i| i.addr),
                flags: self
                    .entry_flags
                    .get(&entry)
                    .copied()
                    .unwrap_or(Flags::EMULATION),
                instrs: body.len(),
                bytes: body.iter().map(|o| self.instrs[o].len).sum(),
                callees: callees.iter().map(|o| self.labels[o].1.clone()).collect(),
                has_indirect,
            });
        }
        // Easiest first: leaf routines, then by size.
        out.sort_by_key(|r| (!r.callees.is_empty() || r.has_indirect, r.instrs, r.addr));
        out
    }

    fn operand_text(&self, rom: &Rom, ins: &Instr, off: usize) -> (String, String) {
        let (_, mode) = OPCODES[ins.op as usize];
        let raw = &rom.data[off + 1..off + ins.len];
        let v = raw.iter().rev().fold(0u32, |acc, &b| acc << 8 | b as u32);
        let label_at = |addr: u32| -> String {
            rom.offset(addr)
                .and_then(|o| self.labels.get(&o))
                .map_or_else(|| format!("${addr:06X}"), |(_, n)| n.clone())
        };
        let next = bank_wrap(ins.addr, ins.len as i32);
        let imm = |w: usize| {
            if w == 1 {
                (".b", format!("#${v:02X}"))
            } else {
                (".w", format!("#${v:04X}"))
            }
        };
        let (suffix, text) = match mode {
            Mode::Imp => ("", String::new()),
            Mode::Acc => ("", "A".into()),
            Mode::ImmM | Mode::ImmX | Mode::Imm8 => imm(raw.len()),
            Mode::Imm16 => ("", format!("${v:04X}")),
            Mode::Dp => (".b", format!("${v:02X}")),
            Mode::DpX => (".b", format!("${v:02X},x")),
            Mode::DpY => (".b", format!("${v:02X},y")),
            Mode::DpInd => ("", format!("(${v:02X})")),
            Mode::DpIndX => ("", format!("(${v:02X},x)")),
            Mode::DpIndY => ("", format!("(${v:02X}),y")),
            Mode::DpIndLong => ("", format!("[${v:02X}]")),
            Mode::DpIndLongY => ("", format!("[${v:02X}],y")),
            Mode::Sr => ("", format!("${v:02X},s")),
            Mode::SrIndY => ("", format!("(${v:02X},s),y")),
            Mode::Abs if matches!(ins.op, 0x20 | 0x4C) => ("", label_at(ins.addr & 0xFF_0000 | v)),
            Mode::Abs => (".w", format!("${v:04X}")),
            Mode::AbsX => (".w", format!("${v:04X},x")),
            Mode::AbsY => (".w", format!("${v:04X},y")),
            Mode::AbsInd => ("", format!("(${v:04X})")),
            Mode::AbsIndX => ("", format!("(${v:04X},x)")),
            Mode::AbsIndLong => ("", format!("[${v:04X}]")),
            Mode::Long if matches!(ins.op, 0x22 | 0x5C) => ("", label_at(v)),
            Mode::Long => (".l", format!("${v:06X}")),
            Mode::LongX => (".l", format!("${v:06X},x")),
            Mode::Rel8 => ("", label_at(bank_wrap(next, v as u8 as i8 as i32))),
            Mode::Rel16 => ("", label_at(bank_wrap(next, v as u16 as i16 as i32))),
            // Encoded as dest, src; written as src, dest.
            Mode::Block => ("", format!("${:02X},${:02X}", raw[1], raw[0])),
        };
        (suffix.to_string(), text)
    }

    /// Assembly listing in asar syntax: traced code plus `db` for everything else.
    pub fn listing(&self, rom: &Rom) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "; {} -- generated by aladdin-dis; do not edit by hand\nlorom\n",
            rom.header.title
        );
        let mut data: Vec<u8> = Vec::new();
        let flush = |s: &mut String, data: &mut Vec<u8>| {
            for chunk in data.chunks(16) {
                let bytes: Vec<String> = chunk.iter().map(|b| format!("${b:02X}")).collect();
                let _ = writeln!(s, "    db {}", bytes.join(","));
            }
            data.clear();
        };
        let mut off = 0;
        while off < rom.data.len() {
            if off % 0x8000 == 0 {
                flush(&mut s, &mut data);
                let _ = writeln!(s, "\norg ${:06X}", rom.addr_of(off));
            }
            if let Some((_, name)) = self.labels.get(&off) {
                flush(&mut s, &mut data);
                let _ = writeln!(s, "{name}:");
            }
            match self.instrs.get(&off) {
                Some(ins) => {
                    flush(&mut s, &mut data);
                    let (mn, _) = OPCODES[ins.op as usize];
                    let (suffix, text) = self.operand_text(rom, ins, off);
                    let code = format!("{mn}{suffix} {text}");
                    let bytes: Vec<String> = rom.data[off..off + ins.len]
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect();
                    let _ = writeln!(
                        s,
                        "    {:<28}; {:06X}  {}",
                        code.trim_end(),
                        ins.addr,
                        bytes.join(" ")
                    );
                    off += ins.len;
                }
                None => {
                    data.push(rom.data[off]);
                    off += 1;
                }
            }
        }
        flush(&mut s, &mut data);
        s
    }
}

struct PendingTable {
    site: usize,
    table: u32,
    call: bool,
    st: State,
}

/// Whether some decoded instruction includes the byte at `off`.
fn covers(instrs: &BTreeMap<usize, Instr>, off: usize) -> bool {
    instrs
        .range(..=off)
        .next_back()
        .is_some_and(|(&o, i)| o + i.len > off)
}

fn overlaps(instrs: &BTreeMap<usize, Instr>, off: usize, len: usize) -> bool {
    let before = instrs
        .range(..off)
        .next_back()
        .is_some_and(|(&o, i)| o + i.len > off);
    let inside = instrs.range(off + 1..off + len).next().is_some();
    before || inside
}

pub struct Routine {
    pub name: String,
    pub addr: u32,
    pub flags: Flags,
    pub instrs: usize,
    pub bytes: usize,
    pub callees: Vec<String>,
    pub has_indirect: bool,
}

impl Routine {
    pub fn tsv_header() -> &'static str {
        "name\taddress\tentry_flags\tinstrs\tbytes\tindirect\tcallees"
    }

    pub fn tsv(&self) -> String {
        format!(
            "{}\t${:06X}\t{}\t{}\t{}\t{}\t{}",
            self.name,
            self.addr,
            self.flags.describe(),
            self.instrs,
            self.bytes,
            if self.has_indirect { "yes" } else { "no" },
            self.callees.join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny LoROM image with `code` at $00:8000 and the reset vector pointing there.
    fn rom_with(code: &[u8]) -> Rom {
        let mut data = vec![0; 0x8000];
        data[..code.len()].copy_from_slice(code);
        data[0x7FFC] = 0x00;
        data[0x7FFD] = 0x80;
        Rom::load(data).unwrap()
    }

    fn reset_seed() -> Seed {
        Seed {
            addr: 0x8000,
            name: Some("reset".into()),
            kind: LabelKind::Vector,
            flags: Flags::EMULATION,
            emu: true,
        }
    }

    #[test]
    fn tracks_register_widths() {
        // CLC; XCE; REP #$30; LDA #$1234; LDX #$5678; SEP #$20; LDA #$9A; RTS
        let rom = rom_with(&[
            0x18, 0xFB, 0xC2, 0x30, 0xA9, 0x34, 0x12, 0xA2, 0x78, 0x56, 0xE2, 0x20, 0xA9, 0x9A,
            0x60,
        ]);
        let d = Disassembly::trace(&rom, &[reset_seed()]);
        assert_eq!(d.instrs[&4].len, 3); // 16-bit LDA
        assert_eq!(d.instrs[&7].len, 3); // 16-bit LDX
        assert_eq!(d.instrs[&12].len, 2); // 8-bit LDA after SEP
        assert_eq!(d.code_bytes(), 15);
        assert!(d.warnings.is_empty(), "{:?}", d.warnings);
    }

    #[test]
    fn rep_is_ignored_in_emulation_mode() {
        // REP #$30 while still in emulation mode; LDA # stays 8-bit.
        let rom = rom_with(&[0xC2, 0x30, 0xA9, 0x01, 0x60]);
        let d = Disassembly::trace(&rom, &[reset_seed()]);
        assert_eq!(d.instrs[&2].len, 2);
    }

    #[test]
    fn follows_calls_and_branches_and_ranks_leaves_first() {
        // 8000: JSR $8008; BEQ +1; NOP; RTS(8006)  ... 8008: NOP; RTS
        let mut code = vec![0x20, 0x08, 0x80, 0xF0, 0x01, 0xEA, 0x60, 0xFF];
        code.extend([0xEA, 0x60]);
        let rom = rom_with(&code);
        let d = Disassembly::trace(&rom, &[reset_seed()]);
        assert!(d
            .labels
            .get(&8)
            .is_some_and(|(k, n)| *k == LabelKind::Sub && n == "sub_008008"));
        assert!(d.labels.get(&6).is_some_and(|(k, _)| *k == LabelKind::Loc));
        assert!(!d.instrs.contains_key(&7)); // the $FF data byte is never decoded
        let r = d.routines();
        assert_eq!(r[0].name, "sub_008008");
        assert_eq!(r[1].name, "reset");
        assert_eq!(r[1].callees, vec!["sub_008008".to_string()]);
        assert!(d.listing(&rom).contains("JSR sub_008008"));
    }

    #[test]
    fn reads_inline_jump_tables() {
        // 8000: ASL A; TAX; JMP ($8005,x)
        // 8005: table -> $8009, $800B
        // 8009: NOP; RTS   800B: INX; RTS
        let rom = rom_with(&[
            0x0A, 0xAA, 0x7C, 0x05, 0x80, 0x09, 0x80, 0x0B, 0x80, 0xEA, 0x60, 0xE8, 0x60,
        ]);
        let d = Disassembly::trace(&rom, &[reset_seed()]);
        assert!(d.unresolved.is_empty(), "{:?}", d.unresolved);
        assert!(d.instrs.contains_key(&9) && d.instrs.contains_key(&11));
        assert!(!d.instrs.contains_key(&5)); // the table itself stays data
        assert_eq!(d.instrs[&2].succs, vec![9, 11]);
    }

    #[test]
    fn php_plp_restores_flags() {
        // CLC; XCE; PHP; REP #$20; PLP; LDA #$01; RTS
        let rom = rom_with(&[0x18, 0xFB, 0x08, 0xC2, 0x20, 0x28, 0xA9, 0x01, 0x60]);
        let d = Disassembly::trace(&rom, &[reset_seed()]);
        assert_eq!(d.instrs[&6].len, 2);
    }
}
