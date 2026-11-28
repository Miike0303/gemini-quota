//! Line-delimited JSON files: one record per line, appended, read leniently.

use serde::{de::DeserializeOwned, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

/// Every line that parses as `T`, in file order. Malformed lines (invalid
/// JSON, invalid UTF-8, a partially written last line) are skipped without
/// hiding the lines after them.
pub fn read_all<T: DeserializeOwned>(path: &Path) -> Vec<T> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice(&line).ok())
        .collect()
}

/// Appends `record` as one line, creating the file and its folder if needed.
pub fn append<T: Serialize>(path: &Path, record: &T) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = serde_json::to_string(record).map_err(io::Error::other)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_bad_lines_without_hiding_later_ones() {
        let path = std::env::temp_dir().join(format!("gemini-quota-jsonl-{}.jsonl", std::process::id()));
        let mut bytes = b"1\r\n".to_vec();
        bytes.extend_from_slice(&[0xFF, 0xFE, b'\n']);
        bytes.extend_from_slice(b"not json\n2\n{\"partial\":");
        fs::write(&path, bytes).unwrap();
        append(&path, &3).unwrap();

        let values: Vec<u32> = read_all(&path);
        // The partial line and the appended record share a line, so 3 is lost
        // with it; every complete line still loads.
        assert_eq!(values, [1, 2]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn appends_one_record_per_line() {
        let path = std::env::temp_dir()
            .join(format!("gemini-quota-jsonl-dir-{}", std::process::id()))
            .join("records.jsonl");
        let _ = fs::remove_dir_all(path.parent().unwrap());
        append(&path, &"a").unwrap();
        append(&path, &"b").unwrap();
        assert_eq!(read_all::<String>(&path), ["a", "b"]);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
