use chrono::{Local, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_MEMORY_ENTRIES: usize = 300;
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: String,
    pub iso: String,
    pub level: String,
    pub module: String,
    pub msg: String,
}

#[derive(Clone)]
pub struct StructuredLogger {
    log_path: PathBuf,
    entries: Arc<Mutex<VecDeque<LogEntry>>>,
}

impl StructuredLogger {
    pub fn new(install_dir: &Path) -> Self {
        let log_dir = install_dir.join("data").join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("easy2agy.jsonl");
        let mut initial = VecDeque::with_capacity(MAX_MEMORY_ENTRIES);

        // Hydrate recent entries from previous session if present
        if let Ok(text) = std::fs::read_to_string(&log_path) {
            for line in text.lines().rev().take(80).collect::<Vec<_>>().into_iter().rev() {
                if let Ok(e) = serde_json::from_str::<LogEntry>(line) {
                    if initial.len() >= MAX_MEMORY_ENTRIES {
                        initial.pop_front();
                    }
                    initial.push_back(e);
                }
            }
        }

        Self {
            log_path,
            entries: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn log_dir(&self) -> PathBuf {
        self.log_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn record(&self, level: &str, module: &str, msg: impl AsRef<str>) {
        let clean_msg = sanitize_log_text(msg.as_ref());
        let entry = LogEntry {
            ts: Local::now().format("%H:%M:%S").to_string(),
            iso: Utc::now().to_rfc3339(),
            level: level.to_ascii_uppercase(),
            module: module.to_ascii_uppercase(),
            msg: clean_msg,
        };

        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= MAX_MEMORY_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }

        self.append_disk(&entry);
    }

    pub fn ok(&self, module: &str, msg: impl AsRef<str>) {
        self.record("OK", module, msg);
    }

    pub fn info(&self, module: &str, msg: impl AsRef<str>) {
        self.record("INFO", module, msg);
    }

    pub fn warn(&self, module: &str, msg: impl AsRef<str>) {
        self.record("WARN", module, msg);
    }

    pub fn err(&self, module: &str, msg: impl AsRef<str>) {
        self.record("ERR", module, msg);
    }

    pub fn agy(&self, module: &str, msg: impl AsRef<str>) {
        self.record("AGY", module, msg);
    }

    /// Return newest-first entries optionally filtered by level/category.
    pub fn recent(&self, filter: Option<&str>, limit: usize) -> Vec<LogEntry> {
        let guard = match self.entries.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let f = filter.unwrap_or("ALL").to_ascii_uppercase();
        guard
            .iter()
            .rev()
            .filter(|e| match f.as_str() {
                "" | "ALL" => true,
                "ISSUE" | "ISSUES" => e.level == "WARN" || e.level == "ERR",
                "AGY" => e.level == "AGY" || e.module == "BRIDGE" || e.module == "AGY",
                other => e.level == other || e.module == other,
            })
            .take(limit.clamp(1, MAX_MEMORY_ENTRIES))
            .cloned()
            .collect()
    }

    fn append_disk(&self, entry: &LogEntry) {
        if let Some(parent) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(meta) = std::fs::metadata(&self.log_path) {
            if meta.len() >= MAX_LOG_FILE_BYTES {
                let rotated = self.log_path.with_extension("jsonl.1");
                let _ = std::fs::remove_file(&rotated);
                let _ = std::fs::rename(&self.log_path, &rotated);
            }
        }
        if let Ok(line) = serde_json::to_string(entry) {
            if let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)
            {
                let _ = writeln!(f, "{}", line);
            }
        }
    }
}

/// Redact sensitive tokens, API keys, and query secrets from log lines before saving or exporting.
pub fn sanitize_log_text(input: &str) -> String {
    let re_query = Regex::new(r"(?i)(token|secret|password|key|auth)=([^&\s]+)").unwrap();
    let s1 = re_query.replace_all(input, "${1}=***");
    let re_gh = Regex::new(r"\b(ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{8,}\b").unwrap();
    let s2 = re_gh.replace_all(&s1, "${1}_***");
    let re_bearer = Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{10,}").unwrap();
    re_bearer.replace_all(&s2, "${1}***").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_redacts_secrets_cleanly() {
        let raw = "GET https://sub.example.com/?token=supersecret999 Bearer abcdefghijkl1234 gho_1234567890abcdef";
        let clean = sanitize_log_text(raw);
        assert!(!clean.contains("supersecret999"));
        assert!(!clean.contains("abcdefghijkl1234"));
        assert!(!clean.contains("1234567890abcdef"));
        assert!(clean.contains("token=***"));
        assert!(clean.contains("gho_***"));
    }

    #[test]
    fn logger_persists_and_filters() {
        let dir = std::env::temp_dir().join(format!("e2agy_log_test_{}", rand::random::<u32>()));
        let logger = StructuredLogger::new(&dir);
        logger.ok("CORE", "started");
        logger.warn("PROXY", "timeout token=abc123456");
        logger.agy("BRIDGE", "opened gemini");

        let issues = logger.recent(Some("ISSUE"), 10);
        assert_eq!(issues.len(), 1);
        assert!(!issues[0].msg.contains("abc123456"));

        let agy = logger.recent(Some("AGY"), 10);
        assert_eq!(agy.len(), 1);
        assert!(logger.log_path().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
