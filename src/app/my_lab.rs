use super::TamagotchiApp;
use crate::emulator::sauvegarde::{self, Sauvegarde};
use crate::emulator::Machine;
use eframe::egui::{
    self, Align, Align2, CentralPanel, Color32, Context, FontId, Frame, Key, Layout, Margin, Rect,
    RichText, Sense, TopBottomPanel, Ui, Vec2,
};

mod shell;

const BACKGROUND: Color32 = Color32::from_rgb(18, 21, 26);
const BAR: Color32 = Color32::from_rgb(27, 32, 39);
const TEXT: Color32 = Color32::from_rgb(232, 238, 245);
const MUTED: Color32 = Color32::from_rgb(168, 181, 196);
const ACCENT: Color32 = Color32::from_rgb(112, 218, 193);

pub(super) const BUTTON_KEYS: [(u32, Key); 3] = [
    (Machine::BOUTON_A, Key::Z),
    (Machine::BOUTON_B, Key::X),
    (Machine::BOUTON_C, Key::C),
];

impl TamagotchiApp {
    pub(super) fn connect_uart(&mut self, port: &str) {
        self.machine.periph.uart.vider_la_ligne();
        if let Err(error) = self.uart_bridge.connect(port) {
            self.status_msg = Some(format!("UART: {error}"));
        }
    }

    fn reset_my_lab(&mut self) {
        self.appuis.clear();
        self.maintenus.clear();
        self.tenus_distants.clear();
        self.phases_encodeur.clear();
        self.lab_wheel.clear();
        self.lab_wheel_ready = 0;

        self.machine.reset_from_pin();
        self.historique.vider();
        self.cycles_dus = 0.0;

        self.note_courante = 0.0;
        self.note_depuis = 0;
        self.son_jouait = false;
        self.notes.clear();
        self.audio.silence_buzzer();
    }

    fn draw_lab_backup(&mut self, ui: &mut Ui) {
        enum Action {
            Export,
            Import,
        }
        let button = ui.button("Backup");
        let popup = button.id.with("lab_backup");
        if button.clicked() {
            ui.memory_mut(|memory| memory.toggle_popup(popup));
        }
        let Some(action) = egui::popup::popup_above_or_below_widget(
            ui,
            popup,
            &button,
            egui::AboveOrBelow::Above,
            egui::popup::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(230.0);
                if ui
                    .button(self.i18n.choisir("Exporter la sauvegarde…", "Export save…"))
                    .clicked()
                {
                    return Some(Action::Export);
                }
                ui.button(
                    self.i18n
                        .choisir("Importer comme nouvelle partie…", "Import as new game…"),
                )
                .clicked()
                .then_some(Action::Import)
            },
        )
        .flatten() else {
            return;
        };
        ui.memory_mut(|memory| memory.close_popup());
        let dialog = rfd::FileDialog::new().add_filter("Capybara", &[sauvegarde::EXTENSION]);
        match action {
            Action::Export => {
                let filename = format!(
                    "MyLab-{}.{}",
                    chrono::Local::now().format("%Y%m%d-%H%M%S"),
                    sauvegarde::EXTENSION,
                );
                let Some(path) = dialog.set_file_name(filename).save_file() else {
                    return;
                };
                let result = Sauvegarde::depuis(&self.machine).ecrire(&path);
                self.lab_backup_status = Some(result.map(|()| {
                    self.i18n
                        .choisir("Backup enregistre", "Backup saved")
                        .to_string()
                }));
            }
            Action::Import => {
                if let Some(path) = dialog.pick_file() {
                    self.lab_backup_status = Some(self.import_lab_backup(&path));
                }
            }
        }
    }

    fn import_lab_backup(&mut self, source: &std::path::Path) -> Result<String, String> {
        let save = Sauvegarde::lire(source)?;
        let fingerprint = self.machine.empreinte.clone().ok_or_else(|| {
            self.i18n
                .choisir("Aucune ROM chargee", "No ROM loaded")
                .to_string()
        })?;
        self.rafraichir_emplacements();
        let slot = self.nom_de_partie_libre();
        let destination = sauvegarde::chemin(&fingerprint, &slot);
        if destination.exists() {
            return Err(self
                .i18n
                .choisir("Aucun emplacement libre", "No free save slot")
                .to_string());
        }
        self.machine.ecrire_sauvegarde()?;
        save.ecrire(&destination)?;
        self.ouvrir_emplacement(slot.clone());
        if self.machine.sauvegarde_active.as_ref() != Some(&destination) {
            return Err(self
                .i18n
                .choisir("Import impossible", "Import failed")
                .to_string());
        }
        self.reset_my_lab();
        Ok(format!(
            "{} {slot}",
            self.i18n.choisir("Partie importee", "Imported as")
        ))
    }

    fn draw_lab_buttons(&mut self, ui: &mut Ui, lcd: Rect, scale: f32) {
        let radius = (7.2 * scale).max(8.0);
        for (index, ((button, key), label)) in
            BUTTON_KEYS.into_iter().zip(["A", "B", "C"]).enumerate()
        {
            // The guest's button prompts sit at x=40, 80 and 120 on the 160 px LCD.
            let center = egui::pos2(
                lcd.left() + lcd.width() * (index + 1) as f32 / 4.0,
                lcd.bottom() + scale * if index == 1 { 24.0 } else { 20.0 },
            );
            let response = ui.interact(
                Rect::from_center_size(center, Vec2::splat((2.0 * radius + 9.0).max(32.0))),
                ui.id().with(button),
                Sense::click(),
            );
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
            let held = response.is_pointer_button_down_on();
            let pressed = held || self.machine.broche_basse(self.machine.button_pin(button));
            shell::button(ui.painter(), center, radius, response.hovered(), pressed);
            if held {
                self.maintenir(button);
            }
            if response.clicked() {
                response.surrender_focus();
                self.presser(button);
            }
            ui.painter().text(
                egui::pos2(center.x, center.y + radius + 3.0 * scale),
                Align2::CENTER_TOP,
                key.name(),
                FontId::proportional(12.0),
                Color32::from_rgb(42, 77, 87),
            );
        }
    }

    pub(super) fn draw_my_lab(&mut self, ctx: &Context) {
        TopBottomPanel::top("lab_toolbar")
            .frame(
                Frame::none()
                    .fill(BAR)
                    .inner_margin(Margin::symmetric(18.0, 12.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("My Lab Tamagotchi")
                            .size(18.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.draw_lab_uart(ui);
                        let open = ui.button(self.i18n.choisir("Ouvrir ROM", "Open ROM"));
                        if open.clicked() {
                            open.surrender_focus();
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("ROM", &["bin", "rom"])
                                .pick_file()
                            {
                                self.load_firmware(path);
                            }
                        }
                    });
                });
            });

        TopBottomPanel::bottom("lab_controls")
            .frame(
                Frame::none()
                    .fill(BAR)
                    .inner_margin(Margin::symmetric(18.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    self.draw_lab_backup(ui);
                    let reset = ui
                        .add_enabled(
                            self.machine
                                .last_report
                                .as_ref()
                                .is_some_and(|report| report.bootable),
                            egui::Button::new("Reset"),
                        )
                        .on_hover_text(
                            self.i18n
                                .choisir("Bouton Reset du My Lab", "My Lab hardware reset"),
                        );
                    if reset.clicked() {
                        reset.surrender_focus();
                        self.reset_my_lab();
                    }
                    ui.label(
                        RichText::new(
                            self.i18n
                                .choisir("Haut / Bas · Molette", "Up / Down · Scroll"),
                        )
                        .color(MUTED),
                    );
                    if let Some(status) = &self.lab_backup_status {
                        match status {
                            Ok(message) => ui.colored_label(ACCENT, message),
                            Err(error) => ui.colored_label(Color32::from_rgb(255, 166, 161), error),
                        };
                    }
                });
                if let Some(error) = &self.uart_bridge.last_error {
                    ui.colored_label(Color32::from_rgb(255, 166, 161), error);
                }
            });

        self.rafraichir_la_texture(ctx);
        CentralPanel::default()
            .frame(Frame::none().fill(BACKGROUND))
            .show(ctx, |ui| {
                let available = ui.max_rect();
                let display = &self.machine.periph.display;
                let pixels = Vec2::new(display.width as f32, display.height as f32);
                let shell_size = pixels + Vec2::new(2.0 * shell::SIDE, shell::TOP + shell::BOTTOM);
                let bounds = (available.size() - Vec2::splat(20.0)).max(Vec2::splat(1.0));
                let scale = (bounds.x / shell_size.x)
                    .min(bounds.y / shell_size.y)
                    .min(3.0);
                let dpi = ctx.pixels_per_point();
                let scale = if scale * dpi >= 1.0 {
                    (scale * dpi).floor() / dpi
                } else {
                    scale
                };
                let size = pixels * scale;
                let top_left = available.center() - size * 0.5
                    + Vec2::new(0.0, (shell::TOP - shell::BOTTOM) * 0.5 * scale);
                let top_left = egui::pos2(
                    (top_left.x * dpi).round() / dpi,
                    (top_left.y * dpi).round() / dpi,
                );
                let lcd = Rect::from_min_size(top_left, size);
                shell::draw(ui.painter(), lcd, scale);
                let response = ui.interact(lcd, ui.id().with("lab_lcd"), Sense::hover());
                if display.trames > 0 {
                    if let Some(texture) = &self.ecran {
                        ui.painter().image(
                            texture.id(),
                            lcd,
                            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                } else {
                    let message = if self.recherche_cle.is_some() {
                        self.i18n
                            .choisir("Recherche de la cle…", "Finding firmware key…")
                    } else if self.machine.is_running {
                        self.i18n.choisir("Demarrage…", "Starting…")
                    } else {
                        self.i18n.choisir("ROM non demarree", "Firmware stopped")
                    };
                    ui.painter().text(
                        lcd.center(),
                        Align2::CENTER_CENTER,
                        message,
                        FontId::proportional(15.0),
                        MUTED,
                    );
                }
                if response.hovered()
                    && ui.input(|i| i.focused)
                    && !ui.memory(|memory| memory.any_popup_open())
                    && self.machine.is_running
                {
                    let delta = ui.input(|i| i.raw_scroll_delta.y);
                    if delta.abs() >= 1.0 {
                        let steps = (delta.abs() / 32.0).round().clamp(1.0, 8.0) as i32;
                        self.tourner_molette(if delta > 0.0 { steps } else { -steps });
                    }
                }
                self.draw_lab_buttons(ui, lcd, scale);
            });
    }

    fn draw_lab_uart(&mut self, ui: &mut Ui) {
        let connected = self.uart_bridge.is_connected;
        let label = if connected {
            "UART · ON"
        } else {
            "UART · OFF"
        };
        let mut connect = None;
        let color = if connected {
            ACCENT
        } else {
            ui.visuals().text_color()
        };
        let menu = ui.menu_button(RichText::new(label).color(color), |ui| {
            if connected {
                ui.label(&self.uart_bridge.port_name);
                ui.small(format!(
                    "{} 8N1 · TX {} B · RX {} B",
                    self.uart_bridge.baud_rate,
                    self.uart_bridge.bytes_sent,
                    self.uart_bridge.bytes_received,
                ));
                if ui
                    .button(self.i18n.choisir("Deconnecter", "Disconnect"))
                    .clicked()
                {
                    self.uart_bridge.disconnect();
                    self.machine.periph.uart.vider_la_ligne();
                    ui.close_menu();
                }
            } else {
                if self.uart_bridge.available_ports.is_empty() {
                    ui.label(
                        self.i18n
                            .choisir("Aucun adaptateur serie", "No serial adapter"),
                    );
                }
                for port in &self.uart_bridge.available_ports {
                    if ui.button(port).clicked() {
                        connect = Some(port.clone());
                        ui.close_menu();
                    }
                }
                if ui
                    .button(self.i18n.choisir("Actualiser", "Refresh ports"))
                    .clicked()
                {
                    self.uart_bridge.refresh_ports();
                }
            }
            ui.separator();
            if ui
                .button(self.i18n.choisir("Inspection", "Inspector"))
                .clicked()
            {
                self.mode = super::Mode::Inspection;
                self.onglet = super::Onglet::Uart;
                ui.close_menu();
            }
        });
        if menu.response.clicked() && !connected {
            self.uart_bridge.refresh_ports();
        }
        if let Some(port) = connect {
            self.connect_uart(&port);
        }
    }
}
