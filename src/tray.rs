//! Icone de zone de notification et son menu minimal.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionTray {
    Afficher,
    Reduire,
    Quitter,
}

pub struct Tray {
    #[cfg(not(target_os = "linux"))]
    _icone: TrayIcon,
    #[cfg(target_os = "linux")]
    main_loop: gtk::glib::MainLoop,
    #[cfg(target_os = "linux")]
    thread: Option<std::thread::JoinHandle<()>>,
    action: Arc<AtomicU8>,
}

impl Tray {
    pub fn new(ctx: &egui::Context, i18n: &crate::i18n::I18n) -> Result<Self, String> {
        let action = Arc::new(AtomicU8::new(0));
        let action_evenement = Arc::clone(&action);
        let contexte = ctx.clone();
        let labels = [
            i18n.choisir("Afficher", "Show").to_owned(),
            i18n.choisir("Reduire", "Minimise").to_owned(),
            i18n.choisir("Quitter", "Quit").to_owned(),
        ];
        let create_icon = move || -> Result<TrayIcon, String> {
            let image = image::load_from_memory(include_bytes!("../assets/icone.png"))
                .map_err(|e| e.to_string())?
                .into_rgba8();
            let (largeur, hauteur) = image.dimensions();
            let icone =
                Icon::from_rgba(image.into_raw(), largeur, hauteur).map_err(|e| e.to_string())?;

            // Le menu est bati une fois pour toutes : la bibliotheque ne permet pas
            // de le reetiqueter, il prend donc la langue du demarrage.
            let menu = Menu::new();
            let afficher = MenuItem::new(&labels[0], true, None);
            let reduire = MenuItem::new(&labels[1], true, None);
            let quitter = MenuItem::new(&labels[2], true, None);
            menu.append_items(&[&afficher, &reduire, &quitter])
                .map_err(|e| e.to_string())?;

            // Un simple receveur consulte depuis update ne suffit pas quand la
            // fenetre est cachee : certains bureaux suspendent alors ses images.
            // Le gestionnaire reveille explicitement la boucle graphique.
            let afficher_id = afficher.id().clone();
            let reduire_id = reduire.id().clone();
            let quitter_id = quitter.id().clone();
            MenuEvent::set_event_handler(Some(move |evenement: MenuEvent| {
                let valeur = if evenement.id == afficher_id {
                    1
                } else if evenement.id == reduire_id {
                    2
                } else if evenement.id == quitter_id {
                    3
                } else {
                    0
                };
                if valeur != 0 {
                    action_evenement.store(valeur, Ordering::Release);
                    contexte.request_repaint();
                }
            }));

            let icone = TrayIconBuilder::new()
                .with_tooltip("Capybara")
                .with_icon(icone)
                .with_menu(Box::new(menu))
                .build()
                .map_err(|e| e.to_string())?;

            Ok(icone)
        };

        #[cfg(target_os = "linux")]
        {
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
            let thread = std::thread::Builder::new()
                .name("capybara-tray".to_owned())
                .spawn(move || {
                    let icon = match gtk::init()
                        .map_err(|e| e.to_string())
                        .and_then(|_| create_icon())
                    {
                        Ok(icon) => icon,
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let main_loop = gtk::glib::MainLoop::new(None, false);
                    let running_loop = main_loop.clone();
                    // Signal readiness only once run() is active, so Drop can always quit it.
                    gtk::glib::idle_add_once(move || {
                        let _ = ready_tx.send(Ok(running_loop));
                    });
                    main_loop.run();
                    drop(icon);
                })
                .map_err(|e| e.to_string())?;
            let main_loop = match ready_rx.recv() {
                Ok(Ok(main_loop)) => main_loop,
                result => {
                    let _ = thread.join();
                    return Err(match result {
                        Ok(Err(error)) => error,
                        Err(error) => error.to_string(),
                        _ => unreachable!(),
                    });
                }
            };
            Ok(Self {
                main_loop,
                thread: Some(thread),
                action,
            })
        }

        #[cfg(not(target_os = "linux"))]
        Ok(Self {
            _icone: create_icon()?,
            action,
        })
    }

    pub fn action(&self) -> Option<ActionTray> {
        match self.action.swap(0, Ordering::AcqRel) {
            1 => Some(ActionTray::Afficher),
            2 => Some(ActionTray::Reduire),
            3 => Some(ActionTray::Quitter),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Tray {
    fn drop(&mut self) {
        self.main_loop.quit();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
