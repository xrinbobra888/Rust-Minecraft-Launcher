use std::sync::{Mutex, OnceLock};

fn buffer() -> &'static Mutex<Vec<String>> {
    static BUFFER: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn push(line: String) {
    if let Ok(mut buf) = buffer().lock() {
        buf.push(line);
        if buf.len() > 500 {
            buf.drain(..100);
        }
    }
}

pub fn drain() -> Vec<String> {
    match buffer().lock() {
        Ok(mut buf) => std::mem::take(&mut *buf),
        Err(_) => Vec::new(),
    }
}
