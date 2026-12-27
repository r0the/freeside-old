use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Clone)]
pub struct Logger {
    inner: Arc<LoggerInner>,
}

struct LoggerInner {
    tx: Mutex<Option<Sender<String>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for LoggerInner {
    fn drop(&mut self) {
        self.tx.lock().unwrap().take();
        if let Some(handle) = self.writer.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Logger {
    pub fn new(path: Option<PathBuf>) -> Self {
        let Some(path) = path else {
            return Self {
                inner: Arc::new(LoggerInner {
                    tx: Mutex::new(None),
                    writer: Mutex::new(None),
                }),
            };
        };
        let (tx, rx) = mpsc::channel::<String>();
        let writer = std::thread::Builder::new()
            .name("freeside-log-writer".into())
            .spawn(move || log_writer_loop(path, rx))
            .ok();
        let tx = if writer.is_some() { Some(tx) } else { None };
        Self {
            inner: Arc::new(LoggerInner {
                tx: Mutex::new(tx),
                writer: Mutex::new(writer),
            }),
        }
    }

    pub fn event(&self, level: &str, event: &str, msg: &str, fields: Map<String, Value>) {
        let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut obj = Map::new();
        obj.insert("ts".into(), Value::String(ts));
        obj.insert("level".into(), Value::String(level.into()));
        obj.insert("event".into(), Value::String(event.into()));
        obj.insert("msg".into(), Value::String(msg.into()));
        for (k, v) in fields {
            obj.entry(k).or_insert(v);
        }
        let line = Value::Object(obj).to_string();
        match self.inner.tx.lock().unwrap().as_ref() {
            Some(tx) => {
                if let Err(err) = tx.send(line) {
                    eprintln!("{}", err.0);
                }
            }
            None => eprintln!("{line}"),
        }
    }

    pub fn info(&self, event: &str, msg: &str) {
        self.event("info", event, msg, Map::new());
    }

    pub fn warn(&self, event: &str, msg: &str, fields: Map<String, Value>) {
        self.event("warn", event, msg, fields);
    }

    pub fn error(&self, event: &str, msg: &str, fields: Map<String, Value>) {
        self.event("error", event, msg, fields);
    }

    pub fn with_fields(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
        let mut m = Map::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), v);
        }
        m
    }
}

fn log_writer_loop(path: PathBuf, rx: mpsc::Receiver<String>) {
    let mut file_ok = true;
    for line in rx {
        eprintln!("{line}");
        if !file_ok {
            continue;
        }
        if let Some(dir) = path.parent()
            && let Err(_e) = fs::create_dir_all(dir)
        {
            file_ok = false;
            continue;
        }
        // Simple rotation when larger than 20 MiB.
        if let Ok(meta) = fs::metadata(&path)
            && meta.len() > 20 * 1024 * 1024
        {
            let rotated = path.with_extension("log.1");
            let _ = fs::rename(&path, rotated);
        }
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{line}");
            }
            Err(_) => {
                file_ok = false;
                eprintln!(
                    "{}",
                    serde_json::json!({"level": "warn", "event": "log.file_failed"})
                );
            }
        }
    }
}

pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('@'..='~').contains(&c2) && !c2.is_ascii_digit() && c2 != ';' {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}
