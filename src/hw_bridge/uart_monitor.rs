use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 256;
const PREVIEW_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Rx,
    Tx,
}

pub struct TraceEntry {
    pub elapsed: Duration,
    pub direction: Direction,
    pub length: usize,
    pub hex: String,
    pub text: String,
}

pub struct UartMonitor {
    pub enabled: bool,
    pub entries: VecDeque<TraceEntry>,
    pub last_control: Option<(Direction, String)>,
    started: Instant,
    lines: [Vec<u8>; 2],
    discard_line: [bool; 2],
}

impl Default for UartMonitor {
    fn default() -> Self {
        Self {
            enabled: false,
            entries: VecDeque::new(),
            last_control: None,
            started: Instant::now(),
            lines: [Vec::new(), Vec::new()],
            discard_line: [false; 2],
        }
    }
}

impl UartMonitor {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.last_control = None;
        self.started = Instant::now();
        self.lines.iter_mut().for_each(Vec::clear);
        self.discard_line = [false; 2];
    }

    pub fn record(&mut self, direction: Direction, bytes: &[u8]) {
        if !self.enabled || bytes.is_empty() {
            return;
        }
        let index = usize::from(direction == Direction::Tx);
        let line = &mut self.lines[index];
        let discard = &mut self.discard_line[index];
        for &byte in bytes {
            match byte {
                b'\r' => {}
                b'\n' => {
                    let command = String::from_utf8_lossy(line);
                    if !*discard
                        && (matches!(
                            command.as_ref(),
                            "ECHO REQ" | "ECHO REP" | "ACK" | "NAK" | "CAN"
                        ) || command
                            .strip_prefix("PKT ")
                            .is_some_and(|n| n.parse::<u32>().is_ok())
                            || command
                                .strip_prefix("ENQ")
                                .is_some_and(|n| n.trim().parse::<u32>().is_ok()))
                    {
                        self.last_control = Some((direction, command.into_owned()));
                    }
                    line.clear();
                    *discard = false;
                }
                0x20..=0x7e if !*discard && line.len() < 128 => line.push(byte),
                _ => {
                    line.clear();
                    *discard = true;
                }
            }
        }
        let preview = &bytes[..bytes.len().min(PREVIEW_BYTES)];
        if self.entries.len() == MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(TraceEntry {
            elapsed: self.started.elapsed(),
            direction,
            length: bytes.len(),
            hex: preview
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" "),
            text: preview.escape_ascii().map(char::from).collect(),
        });
    }

    pub fn as_text(&self) -> String {
        use std::fmt::Write;
        let mut text = String::new();
        for entry in &self.entries {
            let _ = writeln!(
                text,
                "{:.3}ms {:?} {}B {} | {}",
                entry.elapsed.as_secs_f64() * 1000.0,
                entry.direction,
                entry.length,
                entry.hex,
                entry.text
            );
        }
        text
    }
}

pub fn decode_input(text: &str, hex: bool, crlf: bool) -> Result<Vec<u8>, String> {
    if text.len() > 65536 {
        return Err("Maximum input: 65536 characters".to_owned());
    }
    if !hex {
        if !text.is_ascii() {
            return Err("Text mode accepts ASCII; use hex for binary data".to_owned());
        }
        let mut bytes = text.as_bytes().to_vec();
        if crlf {
            bytes.extend_from_slice(b"\r\n");
        }
        return Ok(bytes);
    }
    let compact: String = text
        .split_whitespace()
        .map(|word| word.strip_prefix("0x").unwrap_or(word))
        .collect();
    if !compact.is_ascii() || compact.len() % 2 != 0 {
        return Err("Hex requires pairs of digits, for example: 45 43 48 4f".to_owned());
    }
    compact
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16)
                .map_err(|_| "Invalid hexadecimal byte".to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_survive_fragmented_uart_reads() {
        let mut monitor = UartMonitor {
            enabled: true,
            ..Default::default()
        };
        monitor.record(Direction::Rx, b"E");
        monitor.record(Direction::Rx, b"CHO REQ\r");
        monitor.record(Direction::Tx, b"ACK\r\n");
        monitor.record(Direction::Rx, b"\n");
        assert_eq!(
            monitor.last_control,
            Some((Direction::Rx, "ECHO REQ".to_owned()))
        );
        monitor.record(Direction::Tx, b"ENQ 3\r\n");
        assert_eq!(
            monitor.last_control,
            Some((Direction::Tx, "ENQ 3".to_owned()))
        );
    }

    #[test]
    fn trace_memory_is_bounded_and_binary_is_escaped() {
        let mut monitor = UartMonitor {
            enabled: true,
            ..Default::default()
        };
        for _ in 0..300 {
            monitor.record(Direction::Rx, &[0xff; 4096]);
        }
        assert_eq!(monitor.entries.len(), MAX_ENTRIES);
        let entry = monitor.entries.back().unwrap();
        assert_eq!(entry.length, 4096);
        assert_eq!(entry.text, "\\xff".repeat(PREVIEW_BYTES));
        monitor.clear();
        assert!(monitor.entries.is_empty());
    }

    #[test]
    fn binary_prefix_is_not_reported_as_a_control_line() {
        let mut monitor = UartMonitor {
            enabled: true,
            ..Default::default()
        };
        monitor.record(Direction::Rx, b"\x00ACK\r\n");
        assert!(monitor.last_control.is_none());
        monitor.record(Direction::Rx, b"ACK\r\n");
        assert_eq!(
            monitor.last_control,
            Some((Direction::Rx, "ACK".to_owned()))
        );
    }

    #[test]
    fn debug_input_preserves_binary_and_line_endings() {
        assert_eq!(
            decode_input("ECHO REQ", false, true).unwrap(),
            b"ECHO REQ\r\n"
        );
        assert_eq!(
            decode_input("00 0xff 1141", true, true).unwrap(),
            [0, 255, 17, 65]
        );
        assert!(decode_input("abc", true, false).is_err());
        assert!(decode_input("xx", true, false).is_err());
        assert!(decode_input("é", true, false).is_err());
        assert!(decode_input("é", false, false).is_err());
    }
}
