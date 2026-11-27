use egui::Color32;

pub const LCD_WIDTH: usize = 128;
pub const LCD_HEIGHT: usize = 128;
const MY_LAB_WIDTH: usize = 160;
const MY_LAB_HEIGHT: usize = 128;

/// Registre de donnees du panneau, destination des trames poussees par le
/// controleur de transferts.
///
/// Le pilote garde ses adresses dans un descripteur en 0x1801C9C0 : le premier
/// mot vaut 0x4000E000, et il programme la destination du canal a cette base
/// plus 0x1C, en 0x00004506.
pub const PANNEAU_DONNEES: u32 = 0x4000_E01C;

#[cfg(test)]
mod tests {
    use super::DisplayController;

    #[test]
    fn my_lab_spi_and_dma_rotate_pixels_the_same_way() {
        let mut display = DisplayController::my_lab();
        display.write_panel_byte(false, 0x2c);
        display.write_panel_byte(true, 0x12);
        display.write_panel_byte(true, 0x34);
        assert_eq!(display.vram[159], 0x1234);

        display.recevoir_trame(&[0xf800, 0x001f]);
        assert_eq!(display.vram[159], 0xf800);
        assert_eq!(display.vram[319], 0x001f);
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PanelState {
    command: u8,
    params: Vec<u8>,
    columns: [u16; 2],
    rows: [u16; 2],
    x: u16,
    y: u16,
    pixel_hi: Option<u8>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            command: 0,
            params: Vec::new(),
            columns: [2, 129],
            rows: [1, 128],
            x: 2,
            y: 1,
            pixel_hi: None,
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct DisplayController {
    pub ctrl: u32,
    pub fb_base_addr: u32,
    pub width: usize,
    pub height: usize,
    pub vram: Vec<u16>, // RGB565 in display order
    pub is_enabled: bool,
    pub dirty: bool,
    /// Nombre de trames recues du controleur de transferts. Un compteur fige
    /// est le signe le plus direct d'un blocage.
    pub trames: u64,
    #[serde(default)]
    panel: PanelState,
    #[serde(default)]
    my_lab_panel: bool,
}

impl Default for DisplayController {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayController {
    pub fn new() -> Self {
        Self {
            ctrl: 0x01, // Enabled
            fb_base_addr: 0x1800_8000,
            width: LCD_WIDTH,
            height: LCD_HEIGHT,
            vram: vec![0x1084; LCD_WIDTH * LCD_HEIGHT], // Initial retro green-grey tint
            is_enabled: true,
            dirty: true,
            trames: 0,
            panel: PanelState::default(),
            my_lab_panel: false,
        }
    }

    pub fn my_lab() -> Self {
        let mut display = Self::new();
        display.width = MY_LAB_WIDTH;
        display.height = MY_LAB_HEIGHT;
        display.vram.resize(display.width * display.height, 0x1084);
        display.panel.columns = [0, MY_LAB_HEIGHT as u16 - 1];
        display.panel.rows = [0, MY_LAB_WIDTH as u16 - 1];
        display.my_lab_panel = true;
        display
    }

    pub fn is_my_lab_panel(&self) -> bool {
        self.my_lab_panel
    }

    pub fn read_reg(&self, offset: u32) -> u32 {
        match offset {
            0x00 => self.ctrl,
            0x04 => self.fb_base_addr,
            0x08 => (self.width as u32) | ((self.height as u32) << 16),
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, offset: u32, val: u32) {
        match offset {
            0x00 => {
                self.ctrl = val;
                self.is_enabled = (val & 1) != 0;
            }
            0x04 => self.fb_base_addr = val,
            0x08 => {
                self.width = (val & 0xFFFF) as usize;
                self.height = (val >> 16) as usize;
            }
            _ => {}
        }
    }

    pub fn write_vram_pixel(&mut self, x: usize, y: usize, rgb565: u16) {
        if x < self.width && y < self.height {
            let idx = y * self.width + x;
            if idx < self.vram.len() {
                self.vram[idx] = rgb565;
                self.dirty = true;
            }
        }
    }

    pub fn write_panel_byte(&mut self, data: bool, byte: u8) {
        if !data {
            self.panel.command = byte;
            self.panel.params.clear();
            self.panel.pixel_hi = None;
            if byte == 0x2C {
                self.panel.x = self.panel.columns[0];
                self.panel.y = self.panel.rows[0];
            }
            return;
        }
        match self.panel.command {
            0x2A | 0x2B if self.panel.params.len() < 4 => {
                self.panel.params.push(byte);
                if self.panel.params.len() == 4 {
                    let p = &self.panel.params;
                    let window = [
                        u16::from_be_bytes([p[0], p[1]]),
                        u16::from_be_bytes([p[2], p[3]]),
                    ];
                    if window[0] <= window[1] {
                        if self.panel.command == 0x2A {
                            self.panel.columns = window;
                        } else {
                            self.panel.rows = window;
                        }
                    }
                }
            }
            0x2C | 0x3C => {
                if let Some(hi) = self.panel.pixel_hi.take() {
                    let pixel = u16::from_be_bytes([hi, byte]);
                    let (column, row) = (self.panel.x as usize, self.panel.y as usize);
                    if self.my_lab_panel {
                        if row < MY_LAB_WIDTH {
                            self.write_vram_pixel(MY_LAB_WIDTH - 1 - row, column, pixel);
                        }
                    } else if column >= 2 && row >= 1 {
                        self.write_vram_pixel(column - 2, row - 1, pixel);
                    }
                    if self.panel.x < self.panel.columns[1] {
                        self.panel.x += 1;
                    } else {
                        self.panel.x = self.panel.columns[0];
                        if self.panel.y < self.panel.rows[1] {
                            self.panel.y += 1;
                        } else {
                            self.panel.y = self.panel.rows[0];
                            self.trames += 1;
                        }
                    }
                } else {
                    self.panel.pixel_hi = Some(byte);
                }
            }
            _ => {}
        }
    }

    /// Recoit une trame entiere poussee par le controleur de transferts.
    ///
    /// Le jeu programme un canal qui deverse le tampon d'image dans le
    /// registre de donnees. Une trame plus courte que l'ecran
    /// n'ecrase que son debut, une trame plus longue est tronquee.
    pub fn recevoir_trame(&mut self, pixels: &[u16]) {
        let n = pixels.len().min(self.vram.len());
        if self.my_lab_panel {
            // The SPI panel scans 128 columns at a time, with its rows running right to left.
            for (row, line) in pixels[..n].chunks(MY_LAB_HEIGHT).enumerate() {
                for (column, &pixel) in line.iter().enumerate() {
                    self.vram[column * MY_LAB_WIDTH + MY_LAB_WIDTH - 1 - row] = pixel;
                }
            }
        } else {
            self.vram[..n].copy_from_slice(&pixels[..n]);
        }
        self.dirty = true;
        self.trames += 1;
    }

    pub fn sync_from_sram(&mut self, sram: &[u8]) {
        let vram_offset = (self.fb_base_addr.saturating_sub(0x1800_0000)) as usize;
        let pixel_count = self.width * self.height;
        let vram_byte_len = pixel_count * 2;
        if vram_offset + vram_byte_len <= sram.len() {
            for i in 0..pixel_count {
                let off = vram_offset + i * 2;
                let b0 = sram[off] as u16;
                let b1 = sram[off + 1] as u16;
                self.vram[i] = b0 | (b1 << 8);
            }
            self.dirty = true;
        }
    }

    pub fn get_rgba_buffer(&self) -> Vec<Color32> {
        let mut pixels = Vec::with_capacity(self.width * self.height);
        for &raw in &self.vram {
            let r = (((raw >> 11) & 0x1F) * 255 / 31) as u8;
            let g = (((raw >> 5) & 0x3F) * 255 / 63) as u8;
            let b = ((raw & 0x1F) * 255 / 31) as u8;
            pixels.push(Color32::from_rgb(r, g, b));
        }
        pixels
    }
}
