//! Standalone `pf-serve` stub used by the M4b plugin model manager tests.
//!
//! The unit tests compile this file with `rustc` (see `plugin_models.rs`) and
//! spawn it through a real plugin install record. It depends on std only.
//!
//! Usage: `privacy_model_stub <mode> <weights-path>`
//!
//! Modes:
//! * `ok`        - hello, then one `private_person` span around `Alice`
//! * `loadhang`  - never prints hello, keeps running
//! * `loaderror` - prints `{"error":"boom"}` and exits
//! * `hang`      - hello, then never answers a request
//! * `crash`     - hello, then exits on the first request
//! * `badframe`  - hello, then a status-0 frame that promises a span and sends
//!                 no bytes (stdout closes; the host sees a protocol error)
//! * `stderr`    - writes `SECRET-STDERR` to stderr, then answers normally

use std::io::{self, Read, Write};
use std::process;
use std::thread;
use std::time::Duration;

const HELLO: &str = r#"{"device":"cpu","gpu":false,"ms":1}"#;
const STUBBED_PERSON: &[u8] = b"Alice";
const STUBBED_LABEL: &[u8] = b"private_person";
const STUBBED_SCORE: f32 = 0.98;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    // The manager always appends the weights path as the last argument.
    let _weights = std::env::args().nth(2);

    if mode == "loadhang" {
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }
    if mode == "loaderror" {
        let mut stdout = io::stdout();
        let _ = writeln!(stdout, r#"{{"error":"boom"}}"#);
        let _ = stdout.flush();
        return;
    }

    let mut stdout = io::stdout();
    if writeln!(stdout, "{HELLO}").is_err() || stdout.flush().is_err() {
        return;
    }
    if mode == "stderr" {
        eprintln!("SECRET-STDERR");
    }

    let mut stdin = io::stdin();
    loop {
        let Some(count) = read_u32(&mut stdin) else {
            return;
        };
        let mut texts = Vec::new();
        for _ in 0..count {
            let Some(length) = read_u32(&mut stdin) else {
                return;
            };
            let mut text = vec![0_u8; length as usize];
            if stdin.read_exact(&mut text).is_err() {
                return;
            }
            texts.push(text);
        }

        if mode == "hang" {
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        if mode == "crash" {
            process::exit(1);
        }
        if mode == "badframe" {
            write_u32(&mut stdout, 0);
            write_u32(&mut stdout, 1);
            let _ = stdout.flush();
            return;
        }

        for text in &texts {
            write_u32(&mut stdout, 0);
            match find(text, STUBBED_PERSON) {
                Some(start) => {
                    write_u32(&mut stdout, 1);
                    write_i32(&mut stdout, start as i32);
                    write_i32(&mut stdout, (start + STUBBED_PERSON.len()) as i32);
                    write_f32(&mut stdout, STUBBED_SCORE);
                    let _ = stdout.write_all(&[STUBBED_LABEL.len() as u8]);
                    let _ = stdout.write_all(STUBBED_LABEL);
                }
                None => write_u32(&mut stdout, 0),
            }
            let _ = stdout.flush();
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn read_u32(reader: &mut impl Read) -> Option<u32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn write_u32(writer: &mut impl Write, value: u32) {
    let _ = writer.write_all(&value.to_le_bytes());
}

fn write_i32(writer: &mut impl Write, value: i32) {
    let _ = writer.write_all(&value.to_le_bytes());
}

fn write_f32(writer: &mut impl Write, value: f32) {
    let _ = writer.write_all(&value.to_le_bytes());
}
