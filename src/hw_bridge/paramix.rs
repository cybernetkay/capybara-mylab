use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::uart_terminal::{configure_native_port, serial_builder};
use serialport::SerialPort;

struct ParamixAssets {
    page: Vec<u8>,
    license: Vec<u8>,
}

impl ParamixAssets {
    fn load() -> Result<Self, String> {
        let installed = crate::emulator::sauvegarde::dossier_donnees().join("paramix");
        let local = Path::new("assets/paramix");
        let directory = if installed.join("index.html").is_file() {
            &installed
        } else {
            local
        };
        let read = |name| {
            let path = directory.join(name);
            std::fs::read(&path).map_err(|error| format!(
                "Local Paramix file {}: {error}. Install your adapted Paramix page and license in {}.",
                path.display(), installed.display()
            ))
        };
        Ok(Self {
            page: read("index.html")?,
            license: read("LICENSE")?,
        })
    }
}

struct SerialState {
    path: String,
    assets: ParamixAssets,
    reader: Mutex<Option<serialport::TTYPort>>,
    writer: Mutex<Option<serialport::TTYPort>>,
}

impl SerialState {
    fn open(&self) -> Result<(), String> {
        let mut reader = self.reader.lock().map_err(|e| e.to_string())?;
        let mut writer = self.writer.lock().map_err(|e| e.to_string())?;
        if writer.is_some() {
            return Err("Paramix is already connected. Disconnect the other tab first.".to_owned());
        }
        let port = serial_builder(&self.path, 460_800)
            .timeout(Duration::from_millis(20))
            .open_native()
            .map_err(|e| e.to_string())?;
        configure_native_port(&port)?;
        port.clear(serialport::ClearBuffer::All)
            .map_err(|e| e.to_string())?;
        *reader = Some(port.try_clone_native().map_err(|e| e.to_string())?);
        *writer = Some(port);
        Ok(())
    }

    fn close(&self) {
        if let (Ok(mut reader), Ok(mut writer)) = (self.reader.lock(), self.writer.lock()) {
            reader.take();
            writer.take();
        }
    }
}

pub struct ParamixServer {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ParamixServer {
    pub fn start(path: String) -> Result<Self, String> {
        Self::start_with_assets(path, ParamixAssets::load()?)
    }

    fn start_with_assets(path: String, assets: ParamixAssets) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let token: String = rand::random::<[u8; 16]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let prefix = format!("/{token}/");
        let url = format!(
            "http://{}{prefix}index.html",
            listener.local_addr().map_err(|e| e.to_string())?
        );
        let state = Arc::new(SerialState {
            path,
            assets,
            reader: Mutex::new(None),
            writer: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("capybara-paramix".to_owned())
            .spawn(move || {
                let mut clients: Vec<JoinHandle<()>> = Vec::new();
                while !stopped.load(Ordering::Relaxed) {
                    for index in (0..clients.len()).rev() {
                        if clients[index].is_finished() {
                            let _ = clients.swap_remove(index).join();
                        }
                    }
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if clients.len() >= 16 {
                                let _ =
                                    response(&mut stream, 503, "text/plain", b"Too many requests");
                                continue;
                            }
                            let state = Arc::clone(&state);
                            let stopped = Arc::clone(&stopped);
                            let prefix = prefix.clone();
                            clients.push(thread::spawn(move || {
                                let _ = handle(stream, &prefix, &state, &stopped);
                            }));
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(_) => break,
                    }
                }
                state.close();
                for client in clients {
                    let _ = client.join();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            url,
            stop,
            thread: Some(worker),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for ParamixServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Error" };
    write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body)
}

fn handle(
    mut stream: TcpStream,
    prefix: &str,
    state: &SerialState,
    stop: &AtomicBool,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    reader.by_ref().take(8193).read_line(&mut line)?;
    if line.len() > 8192 {
        return response(reader.get_mut(), 400, "text/plain", b"Request too large");
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let Some(path) = target.strip_prefix(prefix) else {
        return response(
            reader.get_mut(),
            403,
            "text/plain",
            b"Use the URL opened by Capybara",
        );
    };
    let mut length = 0usize;
    let mut header_size = line.len();
    loop {
        line.clear();
        let count = reader
            .by_ref()
            .take((8193 - header_size) as u64)
            .read_line(&mut line)?;
        header_size += count;
        if count == 0 || header_size > 8192 {
            return response(reader.get_mut(), 400, "text/plain", b"Invalid headers");
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                let Ok(value) = value.trim().parse::<usize>() else {
                    return response(
                        reader.get_mut(),
                        400,
                        "text/plain",
                        b"Invalid content length",
                    );
                };
                length = value;
            }
        }
    }
    if length > 65536 {
        return response(
            reader.get_mut(),
            413,
            "text/plain",
            b"Request body too large",
        );
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let stream = reader.get_mut();
    match (method.as_str(), path) {
        ("GET", "" | "index.html") => {
            response(stream, 200, "text/html; charset=utf-8", &state.assets.page)
        }
        ("GET", "LICENSE") => response(
            stream,
            200,
            "text/plain; charset=utf-8",
            &state.assets.license,
        ),
        ("POST", "uart/open") => match state.open() {
            Ok(()) => {
                let info = serde_json::json!({"port": state.path, "baud": 460800});
                response(stream, 200, "application/json", info.to_string().as_bytes())
            }
            Err(error) => response(stream, 409, "text/plain", error.as_bytes()),
        },
        ("POST", "uart/close") => {
            state.close();
            response(stream, 200, "text/plain", b"")
        }
        ("GET", "uart/read") => {
            let mut reader = state
                .reader
                .lock()
                .map_err(|_| io::Error::other("UART reader lock poisoned"))?;
            let Some(port) = reader.as_mut() else {
                return response(stream, 409, "text/plain", b"UART is closed");
            };
            let mut bytes = [0; 4096];
            match port.read(&mut bytes) {
                Ok(count) => response(stream, 200, "application/octet-stream", &bytes[..count]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    response(stream, 200, "application/octet-stream", b"")
                }
                Err(error) => response(stream, 500, "text/plain", error.to_string().as_bytes()),
            }
        }
        ("POST", "uart/write") => {
            let mut writer = state
                .writer
                .lock()
                .map_err(|_| io::Error::other("UART writer lock poisoned"))?;
            let Some(port) = writer.as_mut() else {
                return response(stream, 409, "text/plain", b"UART is closed");
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut offset = 0;
            while offset < body.len() {
                if stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
                    return response(
                        stream,
                        503,
                        "text/plain",
                        b"UART write interrupted or timed out",
                    );
                }
                match port.write(&body[offset..]) {
                    Ok(0) => {
                        return response(stream, 500, "text/plain", b"UART write returned zero")
                    }
                    Ok(count) => offset += count,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(error) => {
                        return response(stream, 500, "text/plain", error.to_string().as_bytes())
                    }
                }
            }
            response(stream, 200, "text/plain", b"")
        }
        _ => response(stream, 404, "text/plain", b"Not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator::peripherals::UartController;
    use crate::hw_bridge::UartBridge;

    fn request(url: &str, method: &str, route: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let (address, path) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let target = if route.starts_with('/') {
            route.to_owned()
        } else {
            format!("/{}{route}", path.strip_suffix("index.html").unwrap())
        };
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(stream, "{method} {target} HTTP/1.1\r\nHost: {address}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        stream.write_all(body).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let header_end = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        let header = std::str::from_utf8(&response[..header_end]).unwrap();
        let status = header.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, response[header_end + 4..].to_vec())
    }

    #[test]
    fn paramix_page_uses_the_selected_virtual_uart_without_python() {
        let mut bridge = UartBridge::default();
        assert!(bridge.paramix_url().is_err());
        bridge.connect("pty://").unwrap();
        let path = bridge.virtual_port().unwrap().to_owned();
        let server = ParamixServer::start_with_assets(path.clone(), test_assets()).unwrap();
        let url = server.url().to_owned();
        let (status, page) = request(&url, "GET", "index.html", b"");
        assert_eq!(status, 200);
        assert_eq!(page, test_assets().page);
        assert_eq!(
            request(&url, "GET", "LICENSE", b""),
            (200, test_assets().license)
        );
        assert_eq!(request(&url, "GET", "/", b"").0, 403);
        let (status, info) = request(&url, "POST", "uart/open", b"");
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&info).unwrap()["port"],
            path
        );
        assert_eq!(request(&url, "POST", "uart/open", b"").0, 409);
        let payload: Vec<u8> = (0..4112).map(|index| index as u8).collect();
        assert_eq!(request(&url, "POST", "uart/write", &payload).0, 200);
        let mut uart = UartController::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while uart.rx_in.len() < payload.len() && Instant::now() < deadline {
            bridge.poll_serial(&mut uart);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(uart.rx_in.iter().copied().collect::<Vec<_>>(), payload);
        for &byte in b"ECHO REP\r\n" {
            uart.write_reg(0, byte as u32);
        }
        uart.tick(100_000, 96_000_000);
        bridge.poll_serial(&mut uart);
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while received.len() < 10 && Instant::now() < deadline {
            let (status, bytes) = request(&url, "GET", "uart/read", b"");
            assert_eq!(status, 200);
            received.extend(bytes);
        }
        assert_eq!(received, b"ECHO REP\r\n");
        assert_eq!(request(&url, "POST", "uart/close", b"").0, 200);
        assert_eq!(request(&url, "GET", "uart/read", b"").0, 409);
        let peer = serial_builder(&path, 460_800).open_native().unwrap();
        drop(peer);
        assert_eq!(request(&url, "POST", "uart/open", b"").0, 200);
        let address = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        drop(server);
        bridge.disconnect();
        assert!(TcpStream::connect(address).is_err());
    }

    #[test]
    fn paramix_shutdown_does_not_wait_for_an_idle_http_client() {
        let server = ParamixServer::start_with_assets("unused".to_owned(), test_assets()).unwrap();
        let address = server
            .url()
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client.write_all(b"GET ").unwrap();
        thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        drop(server);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    fn test_assets() -> ParamixAssets {
        ParamixAssets {
            page: b"<!doctype html><title>Capybara UART test</title>".to_vec(),
            license: b"Test fixture".to_vec(),
        }
    }
}
