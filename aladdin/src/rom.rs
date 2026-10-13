//! Loading a LoROM SNES image and mapping CPU addresses to file offsets.

pub struct Vectors {
    pub native_cop: u16,
    pub native_brk: u16,
    pub native_nmi: u16,
    pub native_irq: u16,
    pub emu_reset: u16,
}

pub struct Header {
    pub title: String,
    pub map_mode: u8,
    pub rom_size: u8,
    pub region: u8,
    pub developer: u8,
    pub version: u8,
    pub checksum: u16,
    pub complement: u16,
    pub vectors: Vectors,
}

pub struct Rom {
    pub data: Vec<u8>,
    pub header: Header,
}

const HEADER: usize = 0x7FC0;

impl Rom {
    pub fn load(mut data: Vec<u8>) -> Result<Rom, String> {
        // Old copier dumps (.smc) sometimes carry a 512-byte header in front.
        if data.len() % 1024 == 512 {
            data.drain(..512);
        }
        if data.len() < 0x8000 {
            return Err(format!(
                "file is only {} bytes; too small for a SNES ROM",
                data.len()
            ));
        }
        let word = |off: usize| u16::from_le_bytes([data[off], data[off + 1]]);
        let map_mode = data[HEADER + 0x15];
        if map_mode & 0x01 != 0 {
            return Err(format!(
                "map mode ${map_mode:02X} is HiROM; only LoROM is supported"
            ));
        }
        let header = Header {
            title: String::from_utf8_lossy(&data[HEADER..HEADER + 21])
                .trim_end()
                .to_string(),
            map_mode,
            rom_size: data[HEADER + 0x17],
            region: data[HEADER + 0x19],
            developer: data[HEADER + 0x1A],
            version: data[HEADER + 0x1B],
            complement: word(HEADER + 0x1C),
            checksum: word(HEADER + 0x1E),
            vectors: Vectors {
                native_cop: word(0x7FE4),
                native_brk: word(0x7FE6),
                native_nmi: word(0x7FEA),
                native_irq: word(0x7FEE),
                emu_reset: word(0x7FFC),
            },
        };
        Ok(Rom { data, header })
    }

    pub fn checksum_ok(&self) -> bool {
        self.header.checksum ^ self.header.complement == 0xFFFF
    }

    pub fn fastrom(&self) -> bool {
        self.header.map_mode & 0x10 != 0
    }

    /// File offset of a 24-bit CPU address, if it lands in ROM.
    pub fn offset(&self, addr: u32) -> Option<usize> {
        let bank = (addr >> 16) as usize & 0x7F;
        let lo = addr as usize & 0xFFFF;
        if lo < 0x8000 || bank >= 0x7E {
            return None;
        }
        let off = bank * 0x8000 + (lo - 0x8000);
        (off < self.data.len()).then_some(off)
    }

    /// Canonical CPU address of a file offset (FastROM banks when the header says so).
    pub fn addr_of(&self, off: usize) -> u32 {
        let bank = (off / 0x8000) as u32 | if self.fastrom() { 0x80 } else { 0 };
        (bank << 16) | 0x8000 | (off % 0x8000) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_rom(len: usize) -> Rom {
        let mut data = vec![0; len];
        data[HEADER + 0x15] = 0x30; // FastROM LoROM
        Rom::load(data).unwrap()
    }

    #[test]
    fn lorom_mapping_and_mirrors() {
        let rom = blank_rom(0x20000);
        assert_eq!(rom.offset(0x008000), Some(0));
        assert_eq!(rom.offset(0x808000), Some(0));
        assert_eq!(rom.offset(0x01FFFF), Some(0xFFFF));
        assert_eq!(rom.offset(0x007FFF), None); // RAM / I/O
        assert_eq!(rom.offset(0x7E8000), None); // WRAM
        assert_eq!(rom.offset(0x048000), None); // past end of file
        assert_eq!(rom.addr_of(0x8000), 0x818000);
    }

    #[test]
    fn strips_copier_header() {
        let mut data = vec![0xEE; 512];
        data.extend(vec![0; 0x8000]);
        let rom = Rom::load(data).unwrap();
        assert_eq!(rom.data.len(), 0x8000);
    }
}
