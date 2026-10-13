mod disasm;
mod opcodes;
mod rom;

use disasm::{Disassembly, Flags, LabelKind, Routine, Seed};
use rom::Rom;
use std::path::{Path, PathBuf};
use std::{env, fs, process};

const USAGE: &str = "usage: aladdin-dis <rom.smc|rom.sfc> [--out DIR] [--hints FILE]

Traces the ROM's code from its reset and interrupt vectors and writes:
  DIR/aladdin.asm     full listing (asar syntax): traced code + db for the rest
  DIR/routines.tsv    every routine found, easiest (small, leaf) first
  DIR/report.txt      header info, coverage, unresolved jumps, warnings

DIR defaults to ./out. The hints file adds entry points the tracer can't find
on its own (e.g. jump-table targets), one per line:
  <address> <m8|m16> <x8|x16> [name]      e.g.  80A1F3 m16 x16 player_update";

fn die(msg: &str) -> ! {
    eprintln!("error: {msg}");
    process::exit(1);
}

fn parse_hints(path: &Path) -> Vec<Seed> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let mut seeds = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        let bad = || -> ! {
            die(&format!(
                "{}:{}: expected `<address> <m8|m16> <x8|x16> [name]`",
                path.display(),
                n + 1
            ))
        };
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 {
            bad();
        }
        let addr = u32::from_str_radix(f[0].trim_start_matches('$'), 16).unwrap_or_else(|_| bad());
        let width = |s: &str, p: &str| match s.strip_prefix(p) {
            Some("8") => true,
            Some("16") => false,
            _ => bad(),
        };
        let flags = Flags {
            m8: width(f[1], "m"),
            x8: width(f[2], "x"),
        };
        seeds.push(Seed {
            addr,
            name: f.get(3).map(|s| s.to_string()),
            kind: LabelKind::Sub,
            flags,
            emu: false,
        });
    }
    seeds
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut rom_path = None;
    let mut out = PathBuf::from("out");
    let mut hints = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            "-o" | "--out" => {
                out = it
                    .next()
                    .unwrap_or_else(|| die("--out needs a directory"))
                    .into()
            }
            "--hints" => {
                hints = Some(PathBuf::from(
                    it.next().unwrap_or_else(|| die("--hints needs a file")),
                ))
            }
            _ if rom_path.is_none() => rom_path = Some(PathBuf::from(a)),
            _ => die(&format!("unexpected argument `{a}`\n\n{USAGE}")),
        }
    }
    let rom_path = rom_path.unwrap_or_else(|| die(USAGE));
    let bytes =
        fs::read(&rom_path).unwrap_or_else(|e| die(&format!("{}: {e}", rom_path.display())));
    let rom = Rom::load(bytes).unwrap_or_else(|e| die(&e));
    let h = &rom.header;
    let v = &h.vectors;

    let vector = |addr: u16, name: &str, emu: bool| Seed {
        addr: addr as u32,
        name: Some(name.to_string()),
        kind: LabelKind::Vector,
        flags: Flags::EMULATION,
        emu,
    };
    let mut seeds = vec![vector(v.emu_reset, "reset", true)];
    for (addr, name) in [
        (v.native_nmi, "nmi"),
        (v.native_irq, "irq"),
        (v.native_brk, "brk"),
        (v.native_cop, "cop"),
    ] {
        // Unused vectors usually point at a lone RTI or at $0000/$FFFF.
        if addr >= 0x8000 && addr != 0xFFFF {
            seeds.push(vector(addr, name, false));
        }
    }
    if let Some(p) = &hints {
        seeds.extend(parse_hints(p));
    }

    let d = Disassembly::trace(&rom, &seeds);
    let routines = d.routines();

    fs::create_dir_all(&out).unwrap_or_else(|e| die(&format!("{}: {e}", out.display())));
    let write = |name: &str, text: String| {
        let p = out.join(name);
        fs::write(&p, text).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
    };
    write("aladdin.asm", d.listing(&rom));
    let mut tsv = format!("{}\n", Routine::tsv_header());
    for r in &routines {
        tsv.push_str(&r.tsv());
        tsv.push('\n');
    }
    write("routines.tsv", tsv);

    let code = d.code_bytes();
    let leaves = routines
        .iter()
        .filter(|r| r.callees.is_empty() && !r.has_indirect)
        .count();
    let mut report = format!(
        "title        {}\nmap mode     ${:02X} ({})\nrom size     {} bytes (header code ${:02X})\n\
         region       ${:02X}\ndeveloper    ${:02X}\nversion      1.{}\nchecksum     ${:04X} / ${:04X} ({})\n\
         vectors      reset ${:04X}  nmi ${:04X}  irq ${:04X}  brk ${:04X}  cop ${:04X}\n\n\
         traced code  {} bytes ({:.1}% of ROM)\ninstructions {}\nroutines     {} ({} leaf)\n",
        h.title,
        h.map_mode,
        if rom.fastrom() { "LoROM, FastROM" } else { "LoROM, SlowROM" },
        rom.data.len(),
        h.rom_size,
        h.region,
        h.developer,
        h.version,
        h.checksum,
        h.complement,
        if rom.checksum_ok() { "complement ok" } else { "complement MISMATCH" },
        v.emu_reset,
        v.native_nmi,
        v.native_irq,
        v.native_brk,
        v.native_cop,
        code,
        100.0 * code as f64 / rom.data.len() as f64,
        d.instrs.len(),
        routines.len(),
        leaves,
    );
    report.push_str(&format!(
        "\nunresolved indirect jumps ({}) -- add their targets to a hints file:\n",
        d.unresolved.len()
    ));
    for u in &d.unresolved {
        report.push_str(&format!("  {u}\n"));
    }
    report.push_str(&format!("\nwarnings ({}):\n", d.warnings.len()));
    for w in &d.warnings {
        report.push_str(&format!("  {w}\n"));
    }
    write("report.txt", report);

    println!(
        "{}: traced {} bytes of code ({:.1}%), {} routines, {} unresolved indirect jumps, {} warnings -> {}",
        h.title,
        code,
        100.0 * code as f64 / rom.data.len() as f64,
        routines.len(),
        d.unresolved.len(),
        d.warnings.len(),
        out.display()
    );
}
