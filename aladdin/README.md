# aladdin-dis

Step one of decompiling the SNES version of **Disney's Aladdin** (Capcom, 1993)
and rewriting it in Rust: a tracing 65816 disassembler, written in Rust with no
dependencies.

The plan follows the "one-shot decompilation" approach
([write-up](https://blog.chrislewis.au/the-unexpected-effectiveness-of-one-shot-decompilation-with-claude/)):
break the game into small routines, then work through them one at a time,
easiest first, with tooling that checks each result.

1. **Disassemble** (this tool): find the game's code, split it into routines,
   and rank them by difficulty.
2. **Label**: work out what each routine does, and name its RAM variables.
3. **Port**: rewrite each routine in Rust, checking the Rust version against
   the original running in an emulator on the same inputs.

## Bring your own ROM

This repo contains **no** game data. The ROM and everything generated from it
(`out/`) are git-ignored, so keep it that way. You need your own copy of the
US ROM:

| | |
|---|---|
| Title | `ALADDIN` |
| Size | 1,310,720 bytes (a 512-byte copier header is stripped automatically) |
| Header checksum | `$060A` |

## Usage

```sh
cargo run --release -- "Disney's Aladdin.smc" --out out
```

This writes three files:

- `out/aladdin.asm`: the full ROM as an [asar](https://github.com/RPGHacker/asar)
  listing, with traced code as instructions and everything else as `db` bytes.
- `out/routines.tsv`: every routine found, sorted easiest first (leaf routines
  with no calls, then by size). This is the work queue for steps 2 and 3.
- `out/report.txt`: header info, coverage, jump tables it couldn't resolve,
  and warnings.

Run the tests with `cargo test`.

## How it works

- Tracing starts at the reset and interrupt vectors and follows branches,
  jumps and calls.
- On the 65816, the length of an instruction depends on the M and X flags.
  The tracer follows `REP`/`SEP`, `CLC`/`SEC`+`XCE` and `PHP`/`PLP` along every
  path to keep track of them.
- `JMP (table,x)` and `JSR (table,x)` jump tables are read automatically.
  Each handler in a table becomes its own routine.
- Some things are guesses. A routine is assumed to start with its caller's
  flags, and a call is assumed to return with them unchanged. When the same
  code is reached with different flags, `report.txt` lists it as a warning.

## Hints

When the tracer can't find code on its own (a jump through RAM, or a table
whose length it guessed wrong), add entry points to a hints file and pass it
with `--hints hints.txt`:

```
# address  M      X      name (optional)
83C058     m8     x8     intro_state_0
80A1F3     m16    x16    player_update
```

## Status (first run)

- 28 KB of code traced (12,600 instructions) in 837 routines, with a median
  routine size of 13 instructions.
- 5 jump tables still unresolved.
- 38 flag-width conflicts to review.

Most of the 1.25 MB ROM is graphics, level, and music data, so the 2.2% code
coverage figure is lower than it sounds. Some code is certainly still missing,
though, and the warnings and unresolved tables point to where it is.
