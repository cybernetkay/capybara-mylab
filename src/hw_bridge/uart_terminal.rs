/// Dossier ou sont deposees les captures de la liaison.
///
/// Sous le dossier de donnees, a cote des sauvegardes. Une variable
/// d'environnement conviendrait mal : elle ne survit pas a un lancement par
/// double-clic, et c'est justement dans ce cas qu'on veut la capture.
#[cfg(not(target_arch = "wasm32"))]
pub fn dossier_captures() -> std::path::PathBuf {
    let d = crate::emulator::sauvegarde::dossier_donnees().join("liaison");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Ouvre le fichier de capture d'un sens. La capture est toujours active
/// pendant une connexion : rejouer les octets reels hors interface est le seul
/// moyen d'instrumenter un echange qui ne se reproduit qu'avec un outil
/// exterieur et une paire de ports virtuels.
#[cfg(not(target_arch = "wasm32"))]
fn fichier_de_capture(sens: &str) -> Option<std::fs::File> {
    let chemin = dossier_captures().join(format!("echange.{sens}"));
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(chemin)
        .ok()
}

/// Nombre de lectures consecutives par tour de boucle.
///
/// Le tampon du systeme derriere un port serie est petit, souvent quatre kilo
/// octets. Une seule lecture par image d'interface ne suffit pas a le vider
/// quand l'outil de transfert envoie un bloc de plus de quatre mille octets :
/// le tampon deborde et le systeme jette des octets, sans que rien ne le
/// signale. On vide donc le port jusqu'a ce qu'il n'ait plus rien a rendre.
const LECTURES_PAR_TOUR: usize = 16;

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;

use super::uart_monitor::{Direction, UartMonitor};
use crate::emulator::peripherals::UartController;
#[cfg(unix)]
use serialport::SerialPort;

/// Reserve assez de place dans la file d'entree Windows avant de lancer les
/// fils de service. Un bloc de transfert fait 4112 octets : la file par defaut
/// de certains ports s'arrete a 4096 et les quinze derniers octets se perdent
/// pendant que le premier est deja en cours de lecture.
#[cfg(windows)]
fn ouvrir_port(
    builder: serialport::SerialPortBuilder,
) -> Result<Box<dyn serialport::SerialPort>, String> {
    #[link(name = "kernel32")]
    extern "system" {
        #[link_name = "Setup\x43omm"]
        fn configurer_files(h_file: *mut c_void, dw_in_queue: u32, dw_out_queue: u32) -> i32;
    }

    let port = builder.open_native().map_err(|e| e.to_string())?;
    const TAILLE_FILE: u32 = 64 * 1024;
    let ok = unsafe { configurer_files(port.as_raw_handle(), TAILLE_FILE, TAILLE_FILE) };
    if ok == 0 {
        return Err(format!(
            "configuration des files serie impossible : {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(Box::new(port))
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn ouvrir_port(
    builder: serialport::SerialPortBuilder,
) -> Result<Box<dyn serialport::SerialPort>, String> {
    let port = builder.open_native().map_err(|e| e.to_string())?;
    configure_native_port(&port)?;
    Ok(Box::new(port))
}

#[cfg(unix)]
pub(super) fn configure_native_port(port: &serialport::TTYPort) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let fd = port.as_raw_fd();
    // poll() followed by a blocking write can hang on a full PTY. Clones share these flags.
    for (get, set, flag) in [
        (libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK),
        (libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC),
    ] {
        let flags = unsafe { libc::fcntl(fd, get) };
        if flags < 0 || unsafe { libc::fcntl(fd, set, flags | flag) } < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_pty(path: &str) -> bool {
    path.strip_prefix("/dev/ttys")
        .is_some_and(|number| number.len() == 3 && number.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn serial_builder(path: &str, baud_rate: u32) -> serialport::SerialPortBuilder {
    // Darwin PTYs reject IOSSIOSPEED. Passing zero asks serialport to leave
    // the PTY speed alone, while physical USB adapters still use 460800.
    #[cfg(target_os = "macos")]
    let baud_rate = if is_macos_pty(path) { 0 } else { baud_rate };
    serialport::new(path, baud_rate)
}

/// Pont entre l'UART1 emule et un flux serie de l'ordinateur hote.
pub struct UartHostBridge {
    pub port_name: String,
    pub baud_rate: u32,
    pub is_connected: bool,
    pub bytes_sent: usize,
    pub bytes_received: usize,
    pub last_error: Option<String>,
    /// Premiers octets de chaque sens depuis la connexion. Quand un transfert
    /// echoue sans qu'aucun octet ne se perde, seuls les octets eux memes
    /// disent si l'en-tete du paquet arrive intact.
    pub debut_vers_tama: Vec<u8>,
    pub debut_vers_hote: Vec<u8>,
    pub available_ports: Vec<String>,
    pub monitor: UartMonitor,
    pub input_text: String,
    pub input_hex: bool,
    pub append_crlf: bool,
    pub send_to_peer: bool,

    // Files du transport en memoire, utilisees par les tests et par les
    // integrations qui ne passent pas par un port serie du systeme.
    host_rx_stream: VecDeque<u8>,
    host_tx_stream: VecDeque<u8>,
    pending_to_host: VecDeque<u8>,

    #[cfg(not(target_arch = "wasm32"))]
    serial: Option<Box<dyn serialport::SerialPort>>,
    #[cfg(unix)]
    virtual_peer: Option<serialport::TTYPort>,
    #[cfg(unix)]
    paramix: Option<super::paramix::ParamixServer>,
    #[cfg(not(target_arch = "wasm32"))]
    workers: Vec<std::thread::JoinHandle<()>>,
    #[cfg(not(target_arch = "wasm32"))]
    worker_error: Arc<Mutex<Option<String>>>,
    /// Octets releves par le fil de lecture, en attente d'etre remis au
    /// controleur.
    #[cfg(not(target_arch = "wasm32"))]
    recus: Arc<Mutex<VecDeque<u8>>>,
    /// Drapeau d'arret des fils de service.
    #[cfg(not(target_arch = "wasm32"))]
    arret_lecteur: Option<Arc<AtomicBool>>,
    /// Octets a pousser vers l'hote, remplis par la boucle d'interface et vides
    /// par le fil d'ecriture.
    #[cfg(not(target_arch = "wasm32"))]
    a_envoyer: Arc<Mutex<VecDeque<u8>>>,
    /// Total ecrit par le fil d'ecriture.
    #[cfg(not(target_arch = "wasm32"))]
    compteur_emis: Arc<AtomicUsize>,
    /// Autorise les captures et traces de diagnostic. Le transport serie reste
    /// actif quand ce drapeau est coupe.
    #[cfg(not(target_arch = "wasm32"))]
    diagnostic_actif: Arc<AtomicBool>,
}

impl Default for UartHostBridge {
    fn default() -> Self {
        let mut bridge = Self {
            port_name: String::new(),
            baud_rate: 460_800,
            is_connected: false,
            bytes_sent: 0,
            bytes_received: 0,
            last_error: None,
            debut_vers_tama: Vec::new(),
            debut_vers_hote: Vec::new(),
            available_ports: Vec::new(),
            monitor: UartMonitor::default(),
            input_text: "ECHO REQ".to_owned(),
            input_hex: false,
            append_crlf: true,
            send_to_peer: false,
            host_rx_stream: VecDeque::new(),
            host_tx_stream: VecDeque::new(),
            pending_to_host: VecDeque::new(),
            #[cfg(not(target_arch = "wasm32"))]
            serial: None,
            #[cfg(unix)]
            virtual_peer: None,
            #[cfg(unix)]
            paramix: None,
            #[cfg(not(target_arch = "wasm32"))]
            workers: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            worker_error: Arc::new(Mutex::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            recus: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(not(target_arch = "wasm32"))]
            arret_lecteur: None,
            #[cfg(not(target_arch = "wasm32"))]
            a_envoyer: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(not(target_arch = "wasm32"))]
            compteur_emis: Arc::new(AtomicUsize::new(0)),
            #[cfg(not(target_arch = "wasm32"))]
            diagnostic_actif: Arc::new(AtomicBool::new(false)),
        };
        bridge.refresh_ports();
        bridge
    }
}

impl UartHostBridge {
    /// Cree un pont en memoire deja connecte. Ce constructeur est destine aux
    /// tests et aux transports personnalises.
    pub fn new(port_name: &str, baud_rate: u32) -> Self {
        Self {
            port_name: port_name.to_string(),
            baud_rate,
            is_connected: true,
            bytes_sent: 0,
            bytes_received: 0,
            last_error: None,
            debut_vers_tama: Vec::new(),
            debut_vers_hote: Vec::new(),
            available_ports: Vec::new(),
            monitor: UartMonitor::default(),
            input_text: "ECHO REQ".to_owned(),
            input_hex: false,
            append_crlf: true,
            send_to_peer: false,
            host_rx_stream: VecDeque::new(),
            host_tx_stream: VecDeque::new(),
            pending_to_host: VecDeque::new(),
            #[cfg(not(target_arch = "wasm32"))]
            serial: None,
            #[cfg(unix)]
            virtual_peer: None,
            #[cfg(unix)]
            paramix: None,
            #[cfg(not(target_arch = "wasm32"))]
            workers: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            worker_error: Arc::new(Mutex::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            recus: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(not(target_arch = "wasm32"))]
            arret_lecteur: None,
            #[cfg(not(target_arch = "wasm32"))]
            a_envoyer: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(not(target_arch = "wasm32"))]
            compteur_emis: Arc::new(AtomicUsize::new(0)),
            #[cfg(not(target_arch = "wasm32"))]
            diagnostic_actif: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Relit les ports serie declares par le systeme.
    pub fn refresh_ports(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match serialport::available_ports() {
                Ok(ports) => {
                    self.available_ports = ports.into_iter().map(|p| p.port_name).collect();
                    self.available_ports.sort();
                    self.available_ports.dedup();
                    if self.port_name.is_empty() && self.available_ports.len() == 1 {
                        self.port_name = self.available_ports[0].clone();
                    }
                }
                Err(e) => self.last_error = Some(format!("Liste des ports indisponible : {e}")),
            }
        }
    }

    /// Ouvre un port hote en 460800 bauds, huit bits, sans parite, un bit
    /// d'arret et sans controle de flux.
    pub fn connect(&mut self, port_name: &str) -> Result<(), String> {
        self.disconnect();
        self.port_name = port_name.trim().to_string();
        self.last_error = None;
        self.bytes_sent = 0;
        self.bytes_received = 0;
        self.debut_vers_tama.clear();
        self.debut_vers_hote.clear();
        self.monitor.clear();
        #[cfg(not(target_arch = "wasm32"))]
        self.compteur_emis.store(0, Ordering::Relaxed);
        if self.port_name.is_empty() {
            let message = "Choisissez un port serie".to_string();
            self.last_error = Some(message.clone());
            return Err(message);
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let opened = if self.port_name == "pty://" {
                #[cfg(unix)]
                {
                    serialport::TTYPort::pair()
                        .and_then(|(mut master, mut peer)| {
                            master.set_timeout(Duration::from_millis(50))?;
                            if !cfg!(target_os = "macos") {
                                peer.set_baud_rate(self.baud_rate)?;
                            }
                            for port in [&master, &peer] {
                                configure_native_port(port).map_err(|e| {
                                    serialport::Error::new(serialport::ErrorKind::Unknown, e)
                                })?;
                            }
                            self.port_name = peer.name().ok_or_else(|| {
                                serialport::Error::new(
                                    serialport::ErrorKind::Unknown,
                                    "PTY has no device path",
                                )
                            })?;
                            self.virtual_peer = Some(peer);
                            Ok(Box::new(master) as Box<dyn serialport::SerialPort>)
                        })
                        .map_err(|error| error.to_string())
                }
                #[cfg(not(unix))]
                {
                    Err("Built-in virtual serial ports require Linux or macOS".to_owned())
                }
            } else {
                let builder = serial_builder(&self.port_name, self.baud_rate)
                    .data_bits(serialport::DataBits::Eight)
                    .parity(serialport::Parity::None)
                    .stop_bits(serialport::StopBits::One)
                    .flow_control(serialport::FlowControl::None)
                    .dtr_on_open(false)
                    // Une milliseconde tronquait les ecritures : le pilote
                    // comptait trente deux octets emis quand l'autre bout n'en
                    // recevait que vingt deux. La lecture se faisant desormais dans
                    // un fil dedie, un delai confortable ne fige plus l'interface.
                    .timeout(Duration::from_millis(50));
                ouvrir_port(builder).map(|mut port| {
                    let _ = port.write_request_to_send(false);
                    port
                })
            };
            let port = opened.map_err(|e| {
                let message = format!("{} : {e}", self.port_name);
                self.last_error = Some(message.clone());
                message
            })?;
            // Un fil dedie vide le port sans discontinuer. Sans lui, plus rien
            // ne lit pendant la tranche d'emulation, le tampon du systeme
            // deborde et il jette des octets en silence : un bloc de quatre
            // mille octets arrivait ampute de quelques dizaines.
            match port.try_clone() {
                Ok(lecture) => {
                    let arret = Arc::new(AtomicBool::new(false));
                    self.arret_lecteur = Some(Arc::clone(&arret));
                    let fanion = Arc::clone(&arret);
                    let file = Arc::clone(&self.recus);
                    let diagnostic = Arc::clone(&self.diagnostic_actif);
                    let errors = Arc::clone(&self.worker_error);
                    self.workers.push(std::thread::spawn(move || {
                        let mut lecture = lecture;
                        let mut capture: Option<std::fs::File> = None;
                        let mut buf = [0u8; 64 * 1024];
                        while !fanion.load(Ordering::Relaxed) {
                            match lecture.read(&mut buf) {
                                Ok(n) if n > 0 => {
                                    if diagnostic.load(Ordering::Relaxed) {
                                        if capture.is_none() {
                                            capture = fichier_de_capture("recu");
                                        }
                                        if let Some(c) = capture.as_mut() {
                                            let _ = c.write_all(&buf[..n]);
                                            let _ = c.flush();
                                        }
                                    } else {
                                        capture = None;
                                    }
                                    if let Ok(mut f) = file.lock() {
                                        f.extend(buf[..n].iter().copied());
                                    }
                                }
                                Ok(_) => {
                                    if let Ok(mut error) = errors.lock() {
                                        *error = Some("Serial peer closed".to_owned());
                                    }
                                    fanion.store(true, Ordering::Relaxed);
                                    break;
                                }
                                Err(e) if attente_normale(&e) => {}
                                Err(e) => {
                                    if let Ok(mut error) = errors.lock() {
                                        *error = Some(e.to_string());
                                    }
                                    fanion.store(true, Ordering::Relaxed);
                                    break;
                                }
                            }
                        }
                    }));
                    // Un second fil pousse ce que la console repond. Ecrire
                    // depuis la boucle d'interface la figeait : le delai du
                    // port est confortable pour ne rien tronquer, et cette
                    // attente se paie sur le fil, pas sur l'emulation.
                    match port.try_clone() {
                        Ok(ecriture) => {
                            let fanion = Arc::clone(&arret);
                            let file = Arc::clone(&self.a_envoyer);
                            let compte = Arc::clone(&self.compteur_emis);
                            let diagnostic = Arc::clone(&self.diagnostic_actif);
                            let errors = Arc::clone(&self.worker_error);
                            self.workers.push(std::thread::spawn(move || {
                                let mut ecriture = ecriture;
                                let mut capture: Option<std::fs::File> = None;
                                while !fanion.load(Ordering::Relaxed) {
                                    let bloc: Vec<u8> = match file.lock() {
                                        Ok(mut f) => f.drain(..).collect(),
                                        Err(_) => break,
                                    };
                                    if bloc.is_empty() {
                                        std::thread::sleep(Duration::from_millis(1));
                                        continue;
                                    }
                                    if diagnostic.load(Ordering::Relaxed) {
                                        if capture.is_none() {
                                            capture = fichier_de_capture("emis");
                                        }
                                        if let Some(c) = capture.as_mut() {
                                            let _ = c.write_all(&bloc);
                                            let _ = c.flush();
                                        }
                                    } else {
                                        capture = None;
                                    }
                                    let mut reste = &bloc[..];
                                    while !reste.is_empty() && !fanion.load(Ordering::Relaxed) {
                                        match ecriture.write(reste) {
                                            Ok(0) => {
                                                if let Ok(mut error) = errors.lock() {
                                                    *error = Some(
                                                        "Serial write returned zero bytes"
                                                            .to_owned(),
                                                    );
                                                }
                                                fanion.store(true, Ordering::Relaxed);
                                                return;
                                            }
                                            Ok(n) => {
                                                compte.fetch_add(n, Ordering::Relaxed);
                                                reste = &reste[n..];
                                            }
                                            Err(e) if attente_normale(&e) => {
                                                std::thread::sleep(Duration::from_millis(1))
                                            }
                                            Err(e) => {
                                                if let Ok(mut error) = errors.lock() {
                                                    *error = Some(e.to_string());
                                                }
                                                fanion.store(true, Ordering::Relaxed);
                                                return;
                                            }
                                        }
                                    }
                                }
                            }));
                        }
                        Err(e) => {
                            let message = format!("{} : {e}", self.port_name);
                            self.disconnect();
                            self.last_error = Some(message.clone());
                            return Err(message);
                        }
                    }
                    self.arret_lecteur = Some(arret);
                }
                Err(e) => {
                    let message = format!("{} : {e}", self.port_name);
                    self.disconnect();
                    self.last_error = Some(message.clone());
                    return Err(message);
                }
            }
            self.serial = Some(port);
            self.is_connected = true;
            return Ok(());
        }

        #[cfg(target_arch = "wasm32")]
        {
            let message =
                "Les ports serie locaux ne sont pas disponibles dans le navigateur".to_string();
            self.last_error = Some(message.clone());
            Err(message)
        }
    }

    /// Ferme le port sans toucher aux donnees deja emises par le controleur.
    pub fn disconnect(&mut self) {
        #[cfg(unix)]
        {
            self.paramix.take();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(arret) = self.arret_lecteur.take() {
                arret.store(true, Ordering::Relaxed);
            }
            for worker in self.workers.drain(..) {
                let _ = worker.join();
            }
            if let Ok(mut f) = self.a_envoyer.lock() {
                f.clear();
            }
            self.serial = None;
            #[cfg(unix)]
            {
                self.virtual_peer = None;
            }
            if let Ok(mut error) = self.worker_error.lock() {
                *error = None;
            }
            if let Ok(mut f) = self.recus.lock() {
                f.clear();
            }
        }
        self.is_connected = false;
        self.pending_to_host.clear();
        self.host_rx_stream.clear();
        self.host_tx_stream.clear();
    }

    pub fn virtual_port(&self) -> Option<&str> {
        #[cfg(unix)]
        if self.virtual_peer.is_some() {
            return Some(&self.port_name);
        }
        None
    }

    #[cfg(unix)]
    pub fn paramix_url(&mut self) -> Result<String, String> {
        let path = self
            .virtual_port()
            .ok_or("Create a virtual UART first")?
            .to_owned();
        if self.paramix.is_none() {
            self.paramix = Some(super::paramix::ParamixServer::start(path)?);
        }
        Ok(self.paramix.as_ref().unwrap().url().to_owned())
    }

    pub fn send_debug_bytes(
        &mut self,
        uart: &mut UartController,
        bytes: &[u8],
        to_peer: bool,
    ) -> Result<(), String> {
        if to_peer {
            if !self.is_connected {
                return Err("Connect a serial peer first".to_owned());
            }
            #[cfg(not(target_arch = "wasm32"))]
            if self.serial.is_some() {
                self.a_envoyer
                    .lock()
                    .map_err(|e| e.to_string())?
                    .extend(bytes.iter().copied());
                self.monitor.record(Direction::Tx, bytes);
                return Ok(());
            }
            self.host_tx_stream.extend(bytes.iter().copied());
            self.bytes_sent += bytes.len();
            self.monitor.record(Direction::Tx, bytes);
        } else {
            uart.inject_rx_bytes(bytes);
            self.bytes_received += bytes.len();
            self.monitor.record(Direction::Rx, bytes);
        }
        Ok(())
    }

    /// Ecrit des octets du cote hote d'un pont en memoire.
    pub fn host_write(&mut self, bytes: &[u8]) {
        self.host_rx_stream.extend(bytes.iter().copied());
    }

    /// Lit les octets recus par le cote hote d'un pont en memoire.
    pub fn host_read(&mut self) -> Vec<u8> {
        self.host_tx_stream.drain(..).collect()
    }

    /// Active les captures uniquement pendant l'affichage de l'onglet UART.
    pub fn regler_diagnostic(&mut self, actif: bool) {
        self.monitor.enabled = actif;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let precedent = self.diagnostic_actif.swap(actif, Ordering::Relaxed);
            if actif && !precedent {
                self.debut_vers_tama.clear();
                self.debut_vers_hote.clear();
            }
        }
    }

    fn diagnostic_est_actif(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            return self.diagnostic_actif.load(Ordering::Relaxed);
        }
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// Synchronise le transport en memoire avec le controleur.
    pub fn sync(&mut self, uart: &mut UartController) {
        if !self.is_connected {
            return;
        }

        let to_host = uart.drain_hote();
        self.bytes_sent += to_host.len();
        self.monitor.record(Direction::Tx, &to_host);
        self.host_tx_stream.extend(to_host);

        let from_host: Vec<u8> = self.host_rx_stream.drain(..).collect();
        self.bytes_received += from_host.len();
        self.monitor.record(Direction::Rx, &from_host);
        uart.inject_rx_bytes(&from_host);
    }

    /// Echange les donnees disponibles avec le port serie ouvert. La methode
    /// est bornee et peut etre appelee a chaque image de l'interface.
    pub fn poll_serial(&mut self, uart: &mut UartController) {
        if !self.is_connected {
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let error = self
                .worker_error
                .lock()
                .ok()
                .and_then(|mut error| error.take());
            if let Some(error) = error {
                self.disconnect();
                self.last_error = Some(error);
                return;
            }
            self.pending_to_host.extend(uart.drain_hote());

            // Ce que la console repond est simplement depose : le fil
            // d'ecriture s'en charge, et la boucle d'interface ne bloque
            // jamais sur le port.
            if !self.pending_to_host.is_empty() {
                let bloc: Vec<u8> = self.pending_to_host.drain(..).collect();
                self.monitor.record(Direction::Tx, &bloc);
                if self.diagnostic_est_actif() {
                    Self::garder_debut(&mut self.debut_vers_hote, &bloc);
                }
                if let Ok(mut f) = self.a_envoyer.lock() {
                    f.extend(bloc.iter().copied());
                }
            }
            self.bytes_sent = self.compteur_emis.load(Ordering::Relaxed);

            // Les octets releves par le fil de lecture sont remis au
            // controleur. Rien ne se perd entre deux images de l'interface.
            let arrives: Vec<u8> = match self.recus.lock() {
                Ok(mut f) => f.drain(..).collect(),
                Err(_) => Vec::new(),
            };
            if !arrives.is_empty() {
                self.bytes_received += arrives.len();
                self.monitor.record(Direction::Rx, &arrives);
                if self.diagnostic_est_actif() {
                    Self::garder_debut(&mut self.debut_vers_tama, &arrives);
                }
                // A physical peer may already be transmitting while the guest UART
                // is off. Those bytes cannot arrive after the guest enables RX.
                if self.virtual_port().is_some() || uart.ctrl & 0x41 == 0x41 {
                    uart.inject_rx_bytes(&arrives);
                }
            }
        }
    }

    /// Transfert direct avec un flux implementant `Read + Write`.
    pub fn sync_with_stream<S: Read + Write>(
        &mut self,
        uart: &mut UartController,
        stream: &mut S,
    ) -> io::Result<()> {
        self.pending_to_host.extend(uart.drain_hote());
        if !self.pending_to_host.is_empty() {
            let donnees = self.pending_to_host.make_contiguous();
            let n = stream.write(donnees)?;
            self.monitor.record(Direction::Tx, &donnees[..n]);
            self.pending_to_host.drain(..n);
            self.bytes_sent += n;
        }

        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => {
                self.bytes_received += n;
                self.monitor.record(Direction::Rx, &buf[..n]);
                uart.inject_rx_bytes(&buf[..n]);
            }
            Ok(_) => {}
            Err(e) if attente_normale(&e) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Retient les premiers octets d'un sens, sans jamais grossir.
    fn garder_debut(trace: &mut Vec<u8>, octets: &[u8]) {
        const MAX: usize = 96;
        if trace.len() >= MAX {
            return;
        }
        let reste = MAX - trace.len();
        trace.extend(octets.iter().take(reste).copied());
    }

    /// Rend une trace en hexadecimal, lisible dans l'interface.
    pub fn trace_hex(octets: &[u8]) -> String {
        octets
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn pending_bytes(&self) -> usize {
        self.pending_to_host.len()
    }
}

fn attente_normale(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

impl Drop for UartHostBridge {
    fn drop(&mut self) {
        self.disconnect();
    }
}

pub type UartBridge = UartHostBridge;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_pty_detection_leaves_usb_serial_paths_alone() {
        assert!(is_macos_pty("/dev/ttys000"));
        assert!(is_macos_pty("/dev/ttys999"));
        assert!(!is_macos_pty("/dev/tty.SLAB_USBtoUART"));
        assert!(!is_macos_pty("/dev/cu.usbserial-123"));
        assert!(!is_macos_pty("/dev/pts/0"));
    }

    #[cfg(unix)]
    fn receive_uart(
        bridge: &mut UartHostBridge,
        uart: &mut UartController,
        length: usize,
    ) -> Vec<u8> {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut received = Vec::new();
        while received.len() < length && std::time::Instant::now() < deadline {
            bridge.poll_serial(uart);
            uart.tick(100_000, 96_000_000);
            while !uart.rx_fifo.is_empty() {
                received.push(uart.read_reg(0) as u8);
            }
            if uart.rx_in.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(
            received.len(),
            length,
            "UART error: {:?}",
            bridge.last_error
        );
        received
    }

    #[cfg(unix)]
    #[test]
    fn virtual_uart_transfers_a_complete_paradise_block_and_reconnects() {
        let mut bridge = UartHostBridge::default();
        bridge.connect("pty://").unwrap();
        let path = bridge.virtual_port().unwrap().to_owned();
        let mut peer = serial_builder(&path, 460_800)
            .timeout(Duration::from_millis(100))
            .open_native()
            .unwrap();
        let mut uart = UartController::new();
        let payload: Vec<u8> = (0..4112).map(|index| index as u8).collect();
        peer.write_all(&payload).unwrap();
        assert_eq!(receive_uart(&mut bridge, &mut uart, payload.len()), payload);
        for chunk in payload.chunks(16) {
            for &byte in chunk {
                uart.write_reg(0, byte as u32);
            }
            uart.tick(100_000, 96_000_000);
            bridge.poll_serial(&mut uart);
        }
        let mut received = vec![0; payload.len()];
        peer.read_exact(&mut received).unwrap();
        assert_eq!(received, payload);
        assert_eq!(uart.tx_perdus, 0);
        peer.write_all(b"stale").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        bridge.disconnect();
        assert!(bridge.workers.is_empty());
        assert!(bridge.virtual_port().is_none());
        #[cfg(target_os = "linux")]
        assert!(!std::path::Path::new(&path).exists());
        bridge.connect("pty://").unwrap();
        assert!(bridge.is_connected);
        let mut next_peer = serial_builder(bridge.virtual_port().unwrap(), 460_800)
            .timeout(Duration::from_millis(100))
            .open_native()
            .unwrap();
        next_peer.write_all(b"fresh").unwrap();
        assert_eq!(receive_uart(&mut bridge, &mut uart, 5), b"fresh");
        assert_eq!(bridge.bytes_received, 5);
        bridge.disconnect();
    }

    #[cfg(unix)]
    #[test]
    fn virtual_and_physical_transport_exchange_paradise_control_lines() {
        let mut emulator = UartHostBridge::default();
        emulator.connect("pty://").unwrap();
        let mut physical = UartHostBridge::default();
        physical.connect(emulator.virtual_port().unwrap()).unwrap();
        physical.monitor.enabled = true;
        let mut emulated_uart = UartController::new();
        let mut physical_uart = UartController::new();
        physical_uart.write_reg(0x30, 0);
        emulator
            .send_debug_bytes(&mut emulated_uart, b"idle", true)
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while physical.bytes_received < 4 && std::time::Instant::now() < deadline {
            physical.poll_serial(&mut physical_uart);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(physical.bytes_received, 4);
        assert!(physical_uart.rx_in.is_empty());
        physical_uart.write_reg(0x30, 0xC1);
        emulator
            .send_debug_bytes(&mut emulated_uart, b"\r\nECHO REQ\r\n", true)
            .unwrap();
        assert_eq!(
            receive_uart(&mut physical, &mut physical_uart, 12),
            b"\r\nECHO REQ\r\n"
        );
        assert_eq!(
            physical.monitor.last_control,
            Some((Direction::Rx, "ECHO REQ".to_owned()))
        );
        for &byte in b"ECHO REP\r\n" {
            physical_uart.write_reg(0, byte as u32);
        }
        physical_uart.tick(100_000, 96_000_000);
        physical.poll_serial(&mut physical_uart);
        assert_eq!(
            receive_uart(&mut emulator, &mut emulated_uart, 10),
            b"ECHO REP\r\n"
        );
        emulator.disconnect();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while physical.is_connected && std::time::Instant::now() < deadline {
            physical.poll_serial(&mut physical_uart);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!physical.is_connected);
        assert!(physical.last_error.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn virtual_uart_disconnect_does_not_wait_for_an_unresponsive_peer() {
        let mut bridge = UartHostBridge::default();
        bridge.connect("pty://").unwrap();
        bridge
            .send_debug_bytes(&mut UartController::new(), &vec![0x55; 65536], true)
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let start = std::time::Instant::now();
        bridge.disconnect();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(bridge.workers.is_empty());
    }

    #[test]
    fn debug_rx_injection_does_not_need_a_peer() {
        let mut bridge = UartHostBridge::default();
        let mut uart = UartController::new();
        bridge.monitor.enabled = true;
        bridge
            .send_debug_bytes(&mut uart, &[0, 0xff, 0x13], false)
            .unwrap();
        uart.tick(10_000, 96_000_000);
        assert_eq!(uart.read_reg(0), 0);
        assert_eq!(uart.read_reg(0), 255);
        assert_eq!(uart.read_reg(0), 0x13);
        assert_eq!(bridge.monitor.entries.len(), 1);
        assert!(bridge
            .send_debug_bytes(&mut uart, b"ECHO REQ\r\n", true)
            .is_err());
    }

    #[test]
    fn pont_memoire_bidirectionnel_sans_perte() {
        let mut bridge = UartHostBridge::new("test", 460_800);
        let mut uart = UartController::new();

        bridge.host_write(&(0..32u8).collect::<Vec<_>>());
        bridge.sync(&mut uart);
        uart.tick(100_000, 96_000_000);
        assert_eq!(uart.rx_fifo.len(), 16);
        assert_eq!(uart.rx_in.len(), 16);

        uart.write_reg(0x00, 0x12);
        uart.write_reg(0x00, 0x34);
        uart.tick(4_200, 96_000_000);
        bridge.sync(&mut uart);
        assert_eq!(bridge.host_read(), vec![0x12, 0x34]);
        assert_eq!(bridge.bytes_sent, 2);
        assert_eq!(bridge.bytes_received, 32);
    }
}
