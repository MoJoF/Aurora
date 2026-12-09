//! Журнал аудита с цепочкой хешей (`EMERGENCY_STOP_PROTOCOL.md` §10, `AUDIT_AND_PRIVACY.md` §7, ADR-0012).
//!
//! Используется аварийным журналом guardian, журналом записей ядра у guardian и локальным журналом
//! ядра в разработке.
//!
//! Строка журнала: `{"entry": {...}, "hash": "...", "prev_hash": "...", "seq": N}`, где
//! `hash = SHA-256(prev_hash + "\n" + entry)`, а `entry` — канонический JSON (ключи по алфавиту, без пробелов).
//! Только добавление; `fsync` после каждой записи. Изменение, удаление или перестановка записей внутри
//! журнала обнаруживаются [`verify_file`]; удаление последних записей — сравнением с головой журнала,
//! которую владелец получает в каждом ответе.

use std::fs::{self, File};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};

use aurora_owner_auth::AuditHead;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Хеш, на который ссылается первая запись.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Наибольшая длина строки журнала при проверке.
const MAX_LINE_BYTES: usize = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    entry: serde_json::Value,
    hash: String,
    prev_hash: String,
    seq: u64,
}

/// Нарушение цепочки.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("запись {line}: {reason}")]
pub struct ChainError {
    /// Номер строки (с 1).
    pub line: u64,
    pub reason: String,
}

/// Результат открытия журнала.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenOutcome {
    /// Журнал проверен (или создан).
    Verified,
    /// Цепочка нарушена: файл сохранён под новым именем как доказательство, начат новый журнал.
    BrokenPreserved {
        error: ChainError,
        preserved_as: PathBuf,
    },
}

/// Журнал, открытый на добавление.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    file: File,
    head: Option<AuditHead>,
}

/// SHA-256 в шестнадцатеричной записи.
fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn link_hash(prev_hash: &str, canonical_entry: &str) -> String {
    sha256_hex(format!("{prev_hash}\n{canonical_entry}").as_bytes())
}

/// Есть ли в значении числа с плавающей точкой (их сериализация не гарантирует повторяемость).
fn has_float(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Number(n) => n.is_f64(),
        serde_json::Value::Array(items) => items.iter().any(has_float),
        serde_json::Value::Object(map) => map.values().any(has_float),
        _ => false,
    }
}

/// Канонизирует значение: ключи объектов по алфавиту на любой глубине.
fn canonical(value: &serde_json::Value) -> String {
    fn sort(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                serde_json::Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sort(&map[k])))
                        .collect(),
                )
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(sort).collect())
            }
            other => other.clone(),
        }
    }
    sort(value).to_string()
}

/// Проверяет журнал. `Ok(None)` — журнал пуст или отсутствует.
///
/// # Errors
/// [`ChainError`] — первое нарушение цепочки или формата.
pub fn verify_file(path: &Path) -> Result<Option<AuditHead>, ChainError> {
    scan(path, |_| {})
}

/// Читает записи проверенного журнала по порядку. Пустой или отсутствующий журнал — пустой список.
///
/// # Errors
/// [`ChainError`] — нарушение цепочки: записям такого журнала доверять нельзя, ни одна не возвращается.
pub fn read_entries(path: &Path) -> Result<Vec<serde_json::Value>, ChainError> {
    let mut entries = Vec::new();
    scan(path, |entry| entries.push(entry))?;
    Ok(entries)
}

fn scan(
    path: &Path,
    mut visit: impl FnMut(serde_json::Value),
) -> Result<Option<AuditHead>, ChainError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ChainError {
                line: 0,
                reason: format!("не удалось открыть: {e}"),
            });
        }
    };
    let mut reader = BufReader::new(file);
    let mut head: Option<AuditHead> = None;
    let mut number = 0u64;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        number += 1;
        let fail = |reason: String| ChainError {
            line: number,
            reason,
        };
        let read = reader
            .by_ref()
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| fail(e.to_string()))?;
        if read == 0 {
            return Ok(head);
        }
        if buf.last() != Some(&b'\n') {
            return Err(fail("строка оборвана или слишком длинная".into()));
        }
        let line: Line = serde_json::from_slice(&buf).map_err(|e| fail(format!("формат: {e}")))?;
        let expected_seq = head.as_ref().map_or(1, |h| h.seq + 1);
        let expected_prev = head.as_ref().map_or(GENESIS_HASH, |h| h.hash.as_str());
        if line.seq != expected_seq {
            return Err(fail(format!("номер {} вместо {expected_seq}", line.seq)));
        }
        if line.prev_hash != expected_prev {
            return Err(fail("ссылка на предыдущую запись не совпадает".into()));
        }
        if link_hash(&line.prev_hash, &canonical(&line.entry)) != line.hash {
            return Err(fail("хеш записи не совпадает (запись изменена)".into()));
        }
        head = Some(AuditHead {
            seq: line.seq,
            hash: line.hash,
        });
        visit(line.entry);
    }
}

/// Открывает файл для записи с правами `0600` (Unix).
fn private_file_options() -> std::fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.mode(0o600);
        options
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
    }
}

/// `fsync` каталога: фиксирует создание или переименование файла. На Windows не требуется.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

impl AuditLog {
    /// Открывает журнал, проверяя существующие записи. Нарушенный журнал сохраняется рядом
    /// (`<имя>.broken-<время>`) и не продолжается — новый журнал начинается с записи об этом
    /// (её добавляет вызывающий по [`OpenOutcome::BrokenPreserved`]).
    ///
    /// # Errors
    /// Ошибка ввода-вывода.
    pub fn open(path: &Path, now_unix: u64) -> io::Result<(Self, OpenOutcome)> {
        let (head, outcome) = match verify_file(path) {
            Ok(head) => (head, OpenOutcome::Verified),
            Err(error) => {
                let preserved_as = path.with_extension(format!("jsonl.broken-{now_unix}"));
                fs::rename(path, &preserved_as)?;
                (
                    None,
                    OpenOutcome::BrokenPreserved {
                        error,
                        preserved_as,
                    },
                )
            }
        };
        let file = private_file_options()
            .append(true)
            .create(true)
            .open(path)?;
        if let Some(dir) = path.parent() {
            sync_dir(dir)?;
        }
        Ok((
            Self {
                path: path.to_path_buf(),
                file,
                head,
            },
            outcome,
        ))
    }

    /// Путь к журналу.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Последняя запись.
    #[must_use]
    pub fn head(&self) -> Option<AuditHead> {
        self.head.clone()
    }

    /// Добавляет запись и сбрасывает её на диск.
    ///
    /// # Errors
    /// Ошибка ввода-вывода или запись с числами с плавающей точкой.
    pub fn append(&mut self, entry: serde_json::Value) -> io::Result<AuditHead> {
        if has_float(&entry) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "запись аудита не может содержать дробные числа",
            ));
        }
        let seq = self.head.as_ref().map_or(1, |h| h.seq + 1);
        let prev_hash = self
            .head
            .as_ref()
            .map_or_else(|| GENESIS_HASH.to_string(), |h| h.hash.clone());
        let canonical_entry = canonical(&entry);
        let hash = link_hash(&prev_hash, &canonical_entry);
        let entry: serde_json::Value =
            serde_json::from_str(&canonical_entry).map_err(io::Error::other)?;
        let mut text = serde_json::to_string(&Line {
            entry,
            hash: hash.clone(),
            prev_hash,
            seq,
        })
        .map_err(io::Error::other)?;
        text.push('\n');
        self.file.write_all(text.as_bytes())?;
        self.file.sync_all()?;
        let head = AuditHead { seq, hash };
        self.head = Some(head.clone());
        Ok(head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn open(path: &Path) -> AuditLog {
        let (log, outcome) = AuditLog::open(path, 1).unwrap();
        assert_eq!(outcome, OpenOutcome::Verified);
        log
    }

    #[test]
    fn appended_chain_verifies_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut log = open(&path);
        log.append(json!({"event": "a", "n": 1})).unwrap();
        let head = log
            .append(json!({"z": {"b": 2, "a": [1, "x"]}, "event": "b"}))
            .unwrap();
        assert_eq!(head.seq, 2);
        drop(log);
        assert_eq!(verify_file(&path).unwrap(), Some(head.clone()));
        let mut log = open(&path);
        assert_eq!(log.head(), Some(head));
        assert_eq!(log.append(json!({"event": "c"})).unwrap().seq, 3);
        assert_eq!(verify_file(&path).unwrap().unwrap().seq, 3);
        let entries = read_entries(&path).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2], json!({"event": "c"}));
    }

    #[test]
    fn modification_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut log = open(&path);
        log.append(json!({"event": "stop", "result": "ok"}))
            .unwrap();
        log.append(json!({"event": "release"})).unwrap();
        drop(log);
        let text = fs::read_to_string(&path)
            .unwrap()
            .replacen("\"ok\"", "\"failed\"", 1);
        fs::write(&path, text).unwrap();
        assert_eq!(verify_file(&path).unwrap_err().line, 1);
        assert!(read_entries(&path).is_err());
    }

    #[test]
    fn removal_and_reordering_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut log = open(&path);
        for n in 0..3 {
            log.append(json!({"n": n})).unwrap();
        }
        drop(log);
        let lines: Vec<String> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        fs::write(&path, format!("{}\n{}\n", lines[0], lines[2])).unwrap();
        assert_eq!(verify_file(&path).unwrap_err().line, 2);
        fs::write(&path, format!("{}\n{}\n", lines[1], lines[0])).unwrap();
        assert_eq!(verify_file(&path).unwrap_err().line, 1);
    }

    #[test]
    fn broken_journal_is_preserved_and_new_chain_started() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        fs::write(&path, "garbage\n").unwrap();
        let (mut log, outcome) = AuditLog::open(&path, 42).unwrap();
        let OpenOutcome::BrokenPreserved { preserved_as, .. } = outcome else {
            panic!("ожидалось сохранение нарушенного журнала");
        };
        assert_eq!(fs::read_to_string(&preserved_as).unwrap(), "garbage\n");
        assert_eq!(log.append(json!({"event": "x"})).unwrap().seq, 1);
        assert!(verify_file(&path).is_ok());
    }

    #[test]
    fn truncated_last_line_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut log = open(&path);
        log.append(json!({"n": 1})).unwrap();
        drop(log);
        let mut text = fs::read_to_string(&path).unwrap();
        text.pop();
        fs::write(&path, text).unwrap();
        assert!(verify_file(&path).is_err());
    }

    #[test]
    fn floats_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(&dir.path().join("audit.jsonl"));
        assert!(log.append(json!({"x": 1.5})).is_err());
        assert_eq!(log.head(), None);
    }

    #[test]
    fn canonical_form_is_key_order_independent() {
        let a = serde_json::from_str::<serde_json::Value>(r#"{"b":1,"a":{"d":2,"c":3}}"#).unwrap();
        let b = serde_json::from_str::<serde_json::Value>(r#"{"a":{"c":3,"d":2},"b":1}"#).unwrap();
        assert_eq!(canonical(&a), canonical(&b));
        assert_eq!(canonical(&a), r#"{"a":{"c":3,"d":2},"b":1}"#);
    }
}
