//! Reads a zsh `EXTENDED_HISTORY` file for `zhis import`, or newline-delimited
//! JSON entries for `zhis import-jsonl`.

use std::borrow::Cow;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use crate::store::{
    Entry, Store, StoreError, MAX_JSON_LINE_SIZE, MAX_JSON_LINE_SIZE_U64, READ_BUF_CAP,
};

// zsh's HISTFILE metafication prefix: `Meta` followed by `b` encodes `b ^ 0x20`.
const ZSH_META: u8 = 0x83;

/// Decodes zsh `HISTFILE` metafication so non-ASCII UTF-8 bytes survive import.
fn unmetafy(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.contains(&ZSH_META) {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == ZSH_META && i + 1 < bytes.len() {
            out.push(bytes[i + 1] ^ 0x20);
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// Parses a zsh `EXTENDED_HISTORY` header line: `: <t>:<n>;<cmd>`.
/// Returns the timestamp and the command text.
fn parse_zsh_hist_line(line: &str) -> Option<(i64, &str)> {
    let rest = line.strip_prefix(": ")?;
    let (t_str, rest) = rest.split_once(':')?;
    if t_str.is_empty() || !t_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (n_str, cmd) = rest.split_once(';')?;
    if n_str.is_empty() || !n_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let t = t_str.parse::<i64>().ok()?;
    Some((t, cmd))
}

/// Drops the one trailing backslash zsh writes as its continuation marker.
/// zsh keeps any backslash before it, so stripping every one loses a character.
fn strip_continuation(line: &str) -> &str {
    line.strip_suffix('\\').unwrap_or(line)
}

/// Reads a zsh `EXTENDED_HISTORY` file. Directory and exit status are unknown
/// for imported entries.
pub fn import_history(source: &Path, store: &Store) -> Result<usize, StoreError> {
    let f = File::open(source)?;
    let mut reader = BufReader::with_capacity(READ_BUF_CAP, f);
    let mut entries: Vec<Entry> = Vec::new();
    let mut cur: Option<Entry> = None;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        let mut raw = buf.as_slice();
        while let Some((&b'\r' | &b'\n', rest)) = raw.split_last() {
            raw = rest;
        }
        let decoded = unmetafy(raw);
        let line = String::from_utf8_lossy(&decoded);
        if let Some(mut cur_entry) = cur.take() {
            cur_entry.c.push('\n');
            cur_entry.c.push_str(strip_continuation(&line));
            if line.ends_with('\\') {
                cur = Some(cur_entry);
            } else {
                entries.push(cur_entry);
            }
            continue;
        }
        if let Some((t, cmd)) = parse_zsh_hist_line(&line) {
            if cmd.is_empty() {
                continue;
            }
            let entry = Entry {
                t,
                d: String::new(),
                x: -1,
                c: strip_continuation(cmd).to_string(),
                m: 0,
            };
            if cmd.ends_with('\\') {
                cur = Some(entry);
            } else {
                entries.push(entry);
            }
        }
    }
    if cur.is_some() {
        return Err(StoreError::Message(
            "unexpected end of file in multiline entry".to_string(),
        ));
    }
    store.append(&entries)?;
    Ok(entries.len())
}

/// Reads newline-delimited JSON entries — `{"t":..,"d":..,"x":..,"c":..,"m":..}`
/// — and appends them in one batch. Lines larger than `MAX_JSON_LINE_SIZE` are
/// rejected before parsing.
pub fn import_jsonl(mut source: impl BufRead, store: &Store) -> Result<usize, StoreError> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        let n = Read::by_ref(&mut source)
            .take(MAX_JSON_LINE_SIZE_U64 + 1)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if buf.len() > MAX_JSON_LINE_SIZE {
            return Err(StoreError::Message(format!(
                "JSONL line is at least {} bytes; limit is {MAX_JSON_LINE_SIZE}",
                buf.len()
            )));
        }
        let line = std::str::from_utf8(&buf)
            .map_err(|e| StoreError::Message(format!("invalid UTF-8 in JSONL input: {e}")))?;
        if line.trim().is_empty() {
            continue;
        }
        let entry: Entry = serde_json::from_str(line)
            .map_err(|e| StoreError::Message(format!("invalid entry: {e}")))?;
        entries.push(entry);
    }
    store.append(&entries)?;
    Ok(entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_zsh_hist_lines() {
        assert_eq!(
            parse_zsh_hist_line(": 123456:0;echo hi"),
            Some((123_456, "echo hi"))
        );
        assert_eq!(parse_zsh_hist_line(": 123456:0;"), Some((123_456, "")));
        assert_eq!(parse_zsh_hist_line("echo hi"), None);
        assert_eq!(parse_zsh_hist_line(": abc:0;echo hi"), None);
        assert_eq!(parse_zsh_hist_line(": 123456;echo hi"), None);
        assert_eq!(parse_zsh_hist_line(": 123456:0echo hi"), None);
    }

    #[test]
    fn import_decodes_zsh_metafied_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("zsh_history");
        // Exact bytes zsh writes for `echo 中文` (0x96 -> 0x83 0xb6, 0x87 -> 0x83 0xa7).
        std::fs::write(
            &src,
            b": 1700000000:0;echo \xe4\xb8\xad\xe6\x83\xb6\x83\xa7\n",
        )
        .unwrap();

        let store = Store::new(dir.path().join("history.jsonl"));
        assert_eq!(import_history(&src, &store).unwrap(), 1);
        let rows = store.list().unwrap();
        assert_eq!(rows[0].entry.c, "echo 中文");
    }

    #[test]
    fn unmetafy_handles_literal_meta_and_passthrough() {
        assert_eq!(unmetafy(b"plain ascii").as_ref(), b"plain ascii");
        assert_eq!(unmetafy(b"\x83\xa3").as_ref(), b"\x83");
    }

    #[test]
    fn import_keeps_literal_backslash_before_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("zsh_history");
        std::fs::write(&src, ": 1700000000:0;echo a\\\\\nnext\n").unwrap();

        let store = Store::new(dir.path().join("history.jsonl"));
        assert_eq!(import_history(&src, &store).unwrap(), 1);
        let rows = store.list().unwrap();
        assert_eq!(rows[0].entry.c, "echo a\\\nnext");
    }

    #[test]
    fn import_jsonl_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("history.jsonl"));
        let ndjson = concat!(
            r#"{"t":10,"d":"/tmp","x":0,"c":"echo one","m":5}"#,
            "\n",
            "\n",
            r#"{"t":20,"d":"/tmp","x":1,"c":"multi\nline"}"#,
            "\n",
        );
        let n = import_jsonl(ndjson.as_bytes(), &store).unwrap();
        assert_eq!(n, 2);

        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].entry,
            Entry {
                t: 10,
                d: "/tmp".into(),
                x: 0,
                c: "echo one".into(),
                m: 5
            }
        );
        assert_eq!(
            rows[1].entry,
            Entry {
                t: 20,
                d: "/tmp".into(),
                x: 1,
                c: "multi\nline".into(),
                m: 0
            }
        );
    }

    #[test]
    fn import_jsonl_rejects_oversized_line_and_accepts_exact_limit() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("history.jsonl"));
        let huge = "a".repeat(MAX_JSON_LINE_SIZE + 1);
        let err = import_jsonl(huge.as_bytes(), &store).unwrap_err();
        assert!(
            err.to_string().contains("limit"),
            "unexpected error (expected size guard): {err}"
        );

        let entry = r#"{"t":1,"d":"/tmp","x":0,"c":"ok"}"#;
        let pad = MAX_JSON_LINE_SIZE - entry.len() - 1;
        let exact = format!("{entry}{}\n", " ".repeat(pad));
        assert_eq!(exact.len(), MAX_JSON_LINE_SIZE);
        assert_eq!(import_jsonl(exact.as_bytes(), &store).unwrap(), 1);
    }
}
