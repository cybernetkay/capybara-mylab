use crate::emulator::aes::Aes;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AesController {
    control: u32,
    pub source: u32,
    pub destination: u32,
    length: u32,
    key: [u32; 8],
}

impl AesController {
    pub fn read_reg(&self, offset: u32) -> u32 {
        match offset {
            0x00 => self.control,
            0x10 => self.source,
            0x14 => self.destination,
            0x18 => self.length,
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, offset: u32, value: u32) -> bool {
        match offset {
            0x00 => {
                self.control = value & !1;
                return value & 1 != 0;
            }
            0x10 => self.source = value,
            0x14 => self.destination = value,
            0x18 => self.length = value,
            0x1c..=0x28 => self.key[((offset - 0x1c) / 4) as usize] = value,
            0x40..=0x44 => self.key[4 + ((offset - 0x40) / 4) as usize] = value,
            0x80..=0x84 => self.key[6 + ((offset - 0x80) / 4) as usize] = value,
            _ => {}
        }
        false
    }

    pub fn blocks(&self) -> u32 {
        (self.length / 16 + 1).min(0x4000)
    }

    pub fn ecb_cipher(&self) -> Option<Aes> {
        if self.control & 0x0300_00f0 != 0 {
            return None;
        }
        let words = match (self.control >> 28) & 3 {
            0 => 4,
            2 => 8,
            _ => return None,
        };
        let mut key = [0; 32];
        for (bytes, word) in key.chunks_exact_mut(4).zip(self.key[..words].iter().rev()) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        Some(Aes::new(&key[..words * 4]))
    }
}

#[cfg(test)]
mod tests {
    use crate::emulator::mmu::{map, periph};
    use crate::emulator::{Machine, MemoryBus};

    #[test]
    fn ecb_uses_sonix_byte_order_for_key_and_dma_buffers() {
        let mut machine = Machine::new();
        let MemoryBus { sram, .. } = &mut machine.bus;
        sram.data[..16].copy_from_slice(&[
            0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22,
            0x11, 0x00,
        ]);
        for (register, value) in [
            (0x10, map::SRAM_BASE),
            (0x14, map::SRAM_BASE + 16),
            (0x18, 0),
            (0x1c, 0x0c0d_0e0f),
            (0x20, 0x0809_0a0b),
            (0x24, 0x0405_0607),
            (0x28, 0x0001_0203),
            (0x00, 0x4000_0001),
        ] {
            machine.bus.write_u32(
                periph::AES + register,
                value,
                &mut machine.periph,
                &mut machine.cpu.nvic,
            );
        }
        assert_eq!(
            &machine.bus.sram.data[16..32],
            &[
                0x5a, 0xc5, 0xb4, 0x70, 0x80, 0xb7, 0xcd, 0xd8, 0x30, 0x04, 0x7b, 0x6a, 0xd8, 0xe0,
                0xc4, 0x69,
            ]
        );
    }
}
