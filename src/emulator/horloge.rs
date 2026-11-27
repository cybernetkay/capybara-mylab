use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};

use super::Machine;

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn epoch() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2025, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
}

fn references(code: &[u8], address: u32) -> bool {
    code.windows(8).step_by(2).any(|bytes| {
        let w = |i| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        let (low, top) = (w(0), w(4));
        if low & 0xFBF0 != 0xF240 || top & 0xFBF0 != 0xF2C0 || w(2) & 0x8F00 != w(6) & 0x8F00 {
            return false;
        }
        let immediate = |a: u16, b: u16| -> u32 {
            ((a as u32 & 15) << 12)
                | (((a as u32 >> 10) & 1) << 11)
                | (((b as u32 >> 12) & 7) << 8)
                | (b as u32 & 255)
        };
        immediate(low, w(2)) | (immediate(top, w(6)) << 16) == address
    })
}

impl Machine {
    fn adresse_horloge(&mut self) -> Option<usize> {
        if self.last_report.as_ref()?.entry_pc != self.bus.pram.read_u32(4) {
            return None;
        }
        if let Some(address) = self.adresse_horloge {
            return Some(address);
        }
        for page in Self::PAGES_SAUVEGARDE {
            if !self.page_horloge_valide(page) {
                continue;
            }
            let signature = &self.bus.flash.data[page + 4..page + 20];
            let candidates = self
                .bus
                .sram
                .data
                .windows(16)
                .enumerate()
                .filter(|(offset, bytes)| offset % 4 == 0 && *bytes == signature);
            for (offset, _) in candidates {
                let address = 0x1800_0000 + offset as u32;
                // A settings page also appears in temporary DMA buffers. Only
                // use the live block referenced by the firmware's MOVW/MOVT.
                let code_end = self.bus.flash.data.len().min(0x111000);
                if references(&self.bus.pram.data, address)
                    || references(&self.bus.flash.data[..code_end], address)
                {
                    self.adresse_horloge = Some(offset);
                    return Some(offset);
                }
            }
        }
        None
    }

    fn page_horloge_valide(&self, page: usize) -> bool {
        let Some(bytes) = self
            .bus
            .flash
            .data
            .get(page..page + Self::TAILLE_PAGE_SAUVEGARDE)
        else {
            return false;
        };
        let crc = self.somme_sauvegarde(page);
        u16::from_le_bytes([bytes[0], bytes[1]]) == crc
            && u16::from_le_bytes([bytes[2], bytes[3]]) == !crc
    }

    pub fn date_heure(&mut self) -> Option<NaiveDateTime> {
        let address = self.adresse_horloge()?;
        let seconds =
            word(&self.bus.sram.data, address + 12) as u64 + self.periph.snsys.secondes as u64;
        let days = word(&self.bus.sram.data, address + 8).wrapping_add((seconds / 86400) as u32);
        let date = epoch().checked_add_signed(Duration::seconds(
            days as i64 * 86400 + (seconds % 86400) as i64,
        ))?;
        (2025..=2099).contains(&date.year()).then_some(date)
    }

    pub fn regler_date_heure(&mut self, date: NaiveDateTime) -> Result<(), String> {
        if !(2025..=2099).contains(&date.year()) {
            return Err("2025–2099".to_owned());
        }
        let address = self.adresse_horloge().ok_or("Clock unavailable")?;
        let delta =
            date.signed_duration_since(epoch()).num_seconds() - self.periph.snsys.secondes as i64;
        let days = (delta.div_euclid(86400) as u32).to_le_bytes();
        let seconds = (delta.rem_euclid(86400) as u32).to_le_bytes();
        let pages: Vec<_> = Self::PAGES_SAUVEGARDE
            .into_iter()
            .filter(|&page| self.page_horloge_valide(page))
            .collect();
        if pages.is_empty() {
            return Err("Clock unavailable".to_owned());
        }
        // Change the calendar origin, keeping the RTC and pet timers running.
        self.bus.sram.data[address + 8..address + 12].copy_from_slice(&days);
        self.bus.sram.data[address + 12..address + 16].copy_from_slice(&seconds);
        for page in pages {
            for (offset, byte) in days.iter().chain(&seconds).copied().enumerate() {
                self.bus.flash.write_u8(page + 12 + offset, byte);
            }
            let crc = self.somme_sauvegarde(page);
            for (offset, byte) in crc
                .to_le_bytes()
                .into_iter()
                .chain((!crc).to_le_bytes())
                .enumerate()
            {
                self.bus.flash.write_u8(page + offset, byte);
            }
        }
        self.reveiller_par_broche();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator::{loader::ImageKind, LoadReport};

    fn fixture() -> Machine {
        let mut m = Machine::new();
        m.bus.pram.data[4..8].copy_from_slice(&9u32.to_le_bytes());
        m.last_report = Some(LoadReport {
            bytes: 64,
            kind: ImageKind::RawCortexM,
            encrypted: false,
            bootable: true,
            entry_sp: 0x1801f000,
            entry_pc: 9,
            regions: Vec::new(),
        });
        // MOVW r0,#0xbe8; MOVT r0,#0x1800 from the Glacier calendar getter.
        m.bus.pram.data[8..16].copy_from_slice(&[0x40, 0xf6, 0xe8, 0x30, 0xc1, 0xf6, 0, 0]);
        m.periph.snsys.secondes = 200_000;
        for page in Machine::PAGES_SAUVEGARDE {
            m.bus.flash.data[page..page + 4096].fill(0);
            m.bus.flash.data[page + 4..page + 8].copy_from_slice(&3u32.to_le_bytes());
            m.bus.flash.data[page + 8..page + 12].copy_from_slice(&17u32.to_le_bytes());
            m.bus.flash.data[page + 12..page + 16].copy_from_slice(&665u32.to_le_bytes());
            m.bus.flash.data[page + 16..page + 20].copy_from_slice(&70560u32.to_le_bytes());
            let crc = m.somme_sauvegarde(page);
            m.bus.flash.data[page..page + 2].copy_from_slice(&crc.to_le_bytes());
            m.bus.flash.data[page + 2..page + 4].copy_from_slice(&(!crc).to_le_bytes());
        }
        let page = Machine::PAGES_SAUVEGARDE[0];
        let signature = m.bus.flash.data[page + 4..page + 20].to_vec();
        m.bus.sram.data[0xbe8..0xbf8].copy_from_slice(&signature);
        m.bus.sram.data[0xa294..0xa2a4].copy_from_slice(&signature);
        m.bus.flash.figer_reference();
        m
    }

    #[test]
    fn calendar_changes_preserve_rtc_pet_data_and_valid_settings() {
        let mut m = fixture();
        let before = m.bus.flash.data.clone();
        assert_eq!(m.adresse_horloge(), Some(0xbe8));
        let date = NaiveDate::from_ymd_opt(2025, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        m.regler_date_heure(date).unwrap();
        assert_eq!(m.date_heure(), Some(date));
        assert_eq!(m.periph.snsys.secondes, 200_000);
        for page in Machine::PAGES_SAUVEGARDE {
            assert!(m.page_horloge_valide(page));
            assert_eq!(
                &m.bus.flash.data[page + 20..page + 4096],
                &before[page + 20..page + 4096]
            );
            assert_eq!(
                &m.bus.flash.data[page + 4..page + 12],
                &before[page + 4..page + 12]
            );
        }
        assert_eq!(m.bus.flash.pages_salies.len(), 2);
        m.periph.snsys.secondes += 86400;
        assert_eq!(m.date_heure(), Some(date + Duration::days(1)));
    }

    #[test]
    fn calendar_restores_from_snapshot_and_rejects_invalid_years() {
        let mut m = fixture();
        let old = m.instantane();
        let date = NaiveDate::from_ymd_opt(2028, 2, 29)
            .unwrap()
            .and_hms_opt(23, 59, 59)
            .unwrap();
        m.regler_date_heure(date).unwrap();
        let before = m.bus.flash.data.clone();
        assert!(m.regler_date_heure(epoch() - Duration::seconds(1)).is_err());
        assert_eq!(m.bus.flash.data, before);
        m.restaurer(&old);
        assert_ne!(m.date_heure(), Some(date));
        assert_eq!(m.adresse_horloge(), Some(0xbe8));
        m.bus.pram.data[4] = 11;
        assert!(m.regler_date_heure(date).is_err());
    }
}
