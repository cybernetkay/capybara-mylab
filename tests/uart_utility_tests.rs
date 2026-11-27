use capybara::emulator::cpu::Nvic;
use capybara::emulator::{Edition, Machine, StepResult};

#[test]
fn downloaded_pram_starts_after_guest_system_reset() {
    let mut m = Machine::new();
    m.bus.pram.data[..4].copy_from_slice(&0x1801_F000u32.to_le_bytes());
    m.bus.pram.data[4..8].copy_from_slice(&9u32.to_le_bytes());
    m.bus.pram.data[8..10].copy_from_slice(&0x202Au16.to_le_bytes()); // MOVS r0, #42
    m.bus.pram.data[10..12].copy_from_slice(&0xE7FEu16.to_le_bytes()); // B .
    m.bus.sram.write_u8(0, 0xAB);
    // STR r0, [r1] executes from the original firmware, outside the new PRAM.
    m.bus.sram.data[0x100..0x102].copy_from_slice(&0x6008u16.to_le_bytes());
    m.cpu.regs.pc = 0x1800_0100;
    m.cpu.regs.r[0] = 0x05FA_0004;
    m.cpu.regs.r[1] = 0xE000_ED0C;
    m.cpu.regs.primask = 1;
    m.cpu.nvic.vtor = 0x1800_0000;
    m.cpu.nvic.syst_csr = 7;
    m.cpu.nvic.iser[0] = u32::MAX;
    m.cpu.cycles = 10_000;
    assert!(matches!(m.step(), StepResult::Ok(_)));
    assert!(m.cpu.nvic.reset_requested);
    let before = m.cpu.cycles;
    assert!(matches!(m.step(), StepResult::Ok(_)));
    assert_eq!(m.cpu.regs.pc, 8);
    assert_eq!(m.cpu.regs.msp, 0x1801_F000);
    assert_eq!(m.cpu.regs.primask, 0);
    assert_eq!(m.cpu.nvic.vtor, 0);
    assert_eq!(m.cpu.nvic.syst_csr, 0);
    assert_eq!(m.cpu.nvic.iser, [0; 8]);
    assert!(!m.cpu.nvic.reset_requested);
    assert!(m.cpu.cycles > before);
    assert_eq!(m.bus.sram.read_u8(0), 0xAB);
    assert!(matches!(m.step(), StepResult::Ok(_)));
    assert_eq!(m.cpu.regs.r[0], 42);
}

#[test]
fn my_lab_reset_pin_reloads_spi_boot_code_and_preserves_flash_and_clock() {
    let mut m = Machine::new();
    m.edition = Edition::MyLab;
    m.bus.flash.data[..0x200].fill(0);
    m.bus.flash.data[..8].copy_from_slice(b"SONIXDEV");
    for (offset, word) in [
        (0x10, 0x6000_1000u32),
        (0x14, 16),
        (0x1f8, 0x5a5a_0033),
        (0x1000, 0x1801_f000),
        (0x1004, 9),
        (0x1008, 0x202a), // MOVS r0, #42
    ] {
        m.bus.flash.data[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    }
    m.bus.flash.write_u8(0xef_e000, 0x5a);
    let revision = m.bus.flash.revision;
    m.bus.pram.data[8..10].copy_from_slice(&0x2001u16.to_le_bytes());
    m.bus.sram.data[0] = 0xab;
    m.bus.sram.mailbox[0] = 0xcd;
    m.bus.boot_rom.is_hidden = true;
    m.periph.xip.base = 0x6011_1000;
    m.periph.xip.ctrl = 1;
    m.periph.pmu.deep_sleep_active = true;
    m.periph.fuses.feuse0 = 0x1234;
    m.periph.snsys.secondes = 42;
    m.periph.snsys.tick(95_999_999);

    m.reset_from_pin();

    assert!(m.is_running);
    assert_eq!(m.cpu.regs.pc, 8);
    assert_eq!(m.cpu.regs.msp, 0x1801_f000);
    assert_eq!(m.bus.sram.data[0], 0);
    assert_eq!(m.bus.sram.mailbox[0], 0);
    assert_eq!(
        &m.bus.sram.mailbox[0x818..0x81c],
        &0x6000_1010u32.to_le_bytes()
    );
    assert!(!m.bus.boot_rom.is_hidden);
    assert!(!m.periph.xip.is_enabled());
    assert!(!m.en_veille_profonde());
    assert_eq!(m.periph.fuses.feuse0, 0x1234);
    assert_eq!(m.periph.snsys.secondes, 42);
    m.periph.snsys.tick(1);
    assert_eq!(m.periph.snsys.secondes, 43);
    assert_eq!(m.bus.flash.read_u8(0xef_e000), 0x5a);
    assert_eq!(m.bus.flash.revision, revision);
    assert_eq!((m.periph.display.width, m.periph.display.height), (160, 128));
    assert!(matches!(m.step(), StepResult::Ok(_)));
    assert_eq!(m.cpu.regs.r[0], 42);
}

#[test]
fn aircr_requires_write_key_and_has_read_key() {
    let mut n = Nvic::default();
    for value in [4, 0xFA05_0004, 0x05FB_0004] {
        n.write_reg(0xE000_ED0C, value);
        assert!(!n.reset_requested);
    }
    n.write_reg(0xE000_ED0C, 0x05FA_0300);
    assert_eq!(n.read_reg(0xE000_ED0C), 0xFA05_0300);
    assert!(!n.reset_requested);
    n.write_reg(0xE000_ED0C, 0x05FA_0304);
    assert!(n.reset_requested);
    let mut old = serde_json::to_value(&n).unwrap();
    old.as_object_mut().unwrap().remove("aircr");
    old.as_object_mut().unwrap().remove("reset_requested");
    let restored: Nvic = serde_json::from_value(old).unwrap();
    assert!(!restored.reset_requested);
}

fn panel_write(m: &mut Machine, data: bool, bytes: &[u8]) {
    m.periph.port0.sorties = (1 << 4) | if data { 1 << 5 } else { 0 };
    for &byte in bytes {
        m.bus
            .write_u32(0x4000_E01C, byte as u32, &mut m.periph, &mut m.cpu.nvic);
    }
}

#[test]
fn utility_draws_rgb565_through_spi_and_gpio() {
    let mut m = Machine::new();
    m.periph.port1.sorties &= !(1 << 5);
    panel_write(&mut m, false, &[0x2A]);
    panel_write(&mut m, true, &[0, 2, 0, 3]);
    panel_write(&mut m, false, &[0x2B]);
    panel_write(&mut m, true, &[0, 1, 0, 2]);
    panel_write(&mut m, false, &[0x2C]);
    panel_write(&mut m, true, &[0xF8]);
    assert_eq!(m.periph.display.vram[0], 0x1084);
    // A snapshot between the two bytes must preserve the panel transaction.
    let state = m.instantane();
    m.restaurer(&state);
    panel_write(&mut m, true, &[0, 7, 0xE0, 0, 0x1F, 0xFF, 0xFF]);
    assert_eq!(&m.periph.display.vram[..2], &[0xF800, 0x07E0]);
    assert_eq!(&m.periph.display.vram[128..130], &[0x001F, 0xFFFF]);
    assert_eq!(m.periph.display.trames, 1);
    m.periph.port1.sorties |= 1 << 5;
    panel_write(&mut m, true, &[0, 0]);
    assert_eq!(m.periph.display.vram[0], 0xF800);
}

#[test]
fn glacier_standby_wakes_by_register_without_firmware_addresses() {
    let mut m = Machine::new();
    m.cpu.regs.pc = 0x2254;
    m.periph.snsys.write_reg(0x300, 0x91);
    m.periph.snsys.secondes = 13393;
    m.periph.snsys.write_reg(0x230, 15839);
    m.periph.snsys.write_reg(0x234, 0x5AA50100);
    assert!(m.en_veille_profonde());
    assert!(m.reveiller_par_broche());
    assert!(!m.en_veille_profonde());
    assert_eq!(m.periph.snsys.read_reg(0x300), 0x90);
    assert_eq!(m.periph.snsys.secondes, 13393);
    assert!(!m.reveiller_par_broche());
    // The old Water sleep address may hold ordinary utility code.
    m.cpu.regs.pc = 0x23D0;
    assert!(!m.en_veille_profonde());
}

#[test]
fn rtc_wakeup_preserves_cycle_order_and_clears_pmu_sleep() {
    let mut m = Machine::new();
    m.cpu.cycles = 100_000;
    m.periph.pmu.write_reg(0, 2);
    m.periph.snsys.secondes = 10;
    m.periph.snsys.write_reg(0x300, 0x91);
    m.periph.snsys.write_reg(0x230, 10);
    m.periph.snsys.tick(96_000_000);
    assert!(m.periph.snsys.reveil_demande);
    assert!(matches!(m.step(), StepResult::Ok(_)));
    assert!(!m.en_veille_profonde());
    assert_eq!(m.cpu.cycles, 100_000);
    assert_eq!(m.periph.pmu.ctrl & 3, 0);
    assert_ne!(m.periph.pmu.status & 16, 0);
}
