//! Reading and editing Unreal Engine 1 `.ini` files (`UnrealTournament.ini`,
//! `User.ini`, `InstaGibPlus.ini`).
//!
//! The launcher applies a handful of settings to a player's own files, so an
//! edit must leave every other byte alone: comments, blank lines, repeated keys
//! (`Paths=` in `[Core.System]`, `ServerPackages=` in `[Engine.GameEngine]`),
//! each line's own terminator, and the file's encoding. The UT4 ini code in
//! [`crate::config`] normalises all of those, so this module keeps the file as
//! a list of raw lines and only ever rewrites the lines an edit is about.
//!
//! The format as the engine reads it:
//!
//! - A `[Section.Name]` line starts a section; section names are
//!   case-insensitive.
//! - `Key=Value` splits at the first `=`, so a value may itself contain `=`.
//!   Keys are case-insensitive, and an index is part of the key:
//!   `CrosshairLayers[3]` and `CrosshairLayers[13]` are different keys.
//! - A key may repeat; each occurrence is one more value.
//! - A line starting with `;` is a comment.
//!
//! A file can name the same section twice. Every read and edit here acts on
//! the first header of that name only; the second is carried through as is.

use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use tempfile::NamedTempFile;
use thiserror::Error;

use crate::fs_util::{annotate, rename_with_retry};

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];

/// An edit the launcher refused because it would not have written what the
/// caller asked for.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IniError {
    /// A section name that is empty, spans lines or contains `]`, any of
    /// which would write a header that reads back as something else.
    #[error("invalid ini section name {name:?}: {reason}")]
    InvalidSection {
        /// The name as passed in.
        name: String,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// A key that is empty, spans lines, contains `=` or starts with `;` or
    /// `[`, any of which would write a line that does not read back as that
    /// key.
    #[error("invalid ini key {key:?}: {reason}")]
    InvalidKey {
        /// The key as passed in.
        key: String,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// A value that spans lines, which would inject further lines.
    #[error("invalid value for ini key {key:?}: {reason}")]
    InvalidValue {
        /// The key the value was meant for.
        key: String,
        /// What is wrong with the value.
        reason: &'static str,
    },

    /// Text with a character the file's single-byte code page cannot hold.
    /// Writing it would silently corrupt the file, so the edit is refused.
    #[error("{ch:?} in {text:?} cannot be written to an ini file in a single-byte code page")]
    Unrepresentable {
        /// The section name, key or value holding the character.
        text: String,
        /// The first character above U+00FF in it.
        ch: char,
    },
}

/// An ini file held as its raw lines, so it writes back byte for byte except
/// for the lines an edit touched.
///
/// [`IniDoc::parse`] accepts any bytes: UTF-16 LE with a BOM, UTF-8 with or
/// without a BOM, and otherwise a single-byte Windows code page whose bytes
/// are kept as the characters U+0000..U+00FF, so they round-trip without the
/// code page being known. A file of plain ASCII reads as UTF-8, so text added
/// to it is written as UTF-8. [`IniDoc::to_bytes`] writes back in the
/// encoding that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniDoc {
    encoding: Encoding,
    lines: Vec<Line>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8 { bom: bool },
    Utf16Le,
    SingleByte,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// The line without its terminator.
    text: String,
    /// `None` only for a last line the file did not end with a newline.
    eol: Option<Eol>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    Lf,
    CrLf,
}

impl Eol {
    fn as_str(self) -> &'static str {
        match self {
            Eol::Lf => "\n",
            Eol::CrLf => "\r\n",
        }
    }
}

impl IniDoc {
    /// Parse `bytes` as an ini file. Never fails: bytes that are neither
    /// UTF-16 nor UTF-8 are read as a single-byte code page, and any line that
    /// is not a header or a `Key=Value` is kept as an opaque line.
    pub fn parse(bytes: &[u8]) -> Self {
        let (encoding, text) = decode(bytes);
        let mut lines = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let Some(end) = rest.find('\n') else {
                lines.push(Line {
                    text: rest.to_owned(),
                    eol: None,
                });
                break;
            };
            let line = &rest[..end];
            rest = &rest[end + 1..];
            lines.push(match line.strip_suffix('\r') {
                Some(text) => Line {
                    text: text.to_owned(),
                    eol: Some(Eol::CrLf),
                },
                None => Line {
                    text: line.to_owned(),
                    eol: Some(Eol::Lf),
                },
            });
        }
        Self { encoding, lines }
    }

    /// The file's bytes in the encoding it was read in. Equal to the parsed
    /// input when nothing was edited.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self.encoding {
            Encoding::Utf8 { bom: true } => out.extend_from_slice(UTF8_BOM),
            Encoding::Utf16Le => out.extend_from_slice(UTF16_LE_BOM),
            Encoding::Utf8 { bom: false } | Encoding::SingleByte => {}
        }
        for line in &self.lines {
            self.encoding.encode(&line.text, &mut out);
            if let Some(eol) = line.eol {
                self.encoding.encode(eol.as_str(), &mut out);
            }
        }
        out
    }

    /// Read and parse the file at `path`.
    ///
    /// # Errors
    ///
    /// Any I/O error reading the file, annotated with its path. A missing file
    /// is an error of kind [`io::ErrorKind::NotFound`]; whether that matters
    /// is the caller's call.
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| annotate(e, "read ini", path))?;
        Ok(Self::parse(&bytes))
    }

    /// Write the file to `path` atomically: the bytes go to a temp file in
    /// the same directory, are flushed to disk, and the temp file is renamed
    /// over `path`, so a crash leaves either the old file or the new one. The
    /// rename is retried briefly on a transient lock (an AV scan, the game
    /// still closing). A read-only target is not made writable; the save
    /// fails instead.
    ///
    /// # Errors
    ///
    /// Any I/O error creating, writing or syncing the temp file, or renaming
    /// it into place, annotated with the step and path that failed.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let mut tmp =
            NamedTempFile::new_in(dir).map_err(|e| annotate(e, "create temp ini", dir))?;
        tmp.write_all(&self.to_bytes())
            .map_err(|e| annotate(e, "write temp ini", tmp.path()))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| annotate(e, "sync temp ini", tmp.path()))?;
        // Close the handle before the rename; Windows refuses to move an open
        // file. The temp path still deletes itself if the rename fails.
        let tmp = tmp.into_temp_path();
        rename_with_retry(&tmp, path).map_err(|e| annotate(e, "replace ini", path))?;
        // Already renamed away, so there is nothing left to clean up.
        let _ = tmp.keep();
        Ok(())
    }

    /// The names of the file's section headers in file order, trimmed. A name
    /// that appears twice in the file is yielded twice.
    pub fn section_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.lines.iter().filter_map(|l| header_name(&l.text))
    }

    /// Every `Key=Value` line of `section` in file order as `(key, value)`,
    /// the key trimmed and the value exactly as written after the first `=`.
    /// Comments, blank lines and other lines are skipped. Empty when the file
    /// has no such section.
    pub fn entries(&self, section: &str) -> impl Iterator<Item = (&str, &str)> + '_ {
        let body = self.section_body(section).unwrap_or(0..0);
        self.lines[body].iter().filter_map(|l| {
            let (key, eq) = split_entry(&l.text)?;
            Some((key, &l.text[eq + 1..]))
        })
    }

    /// The value of the first `key` line in `section`.
    #[must_use]
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let key = key.trim_ascii();
        self.entries(section)
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// The values of every `key` line in `section`, in file order. This is
    /// how a repeated key such as `Paths` or `ServerPackages` is read.
    #[must_use]
    pub fn get_all(&self, section: &str, key: &str) -> Vec<&str> {
        let key = key.trim_ascii();
        self.entries(section)
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
            .collect()
    }

    /// Set a single-valued key: the first `key` line of `section` gets
    /// `value` in place, keeping how the key was spelled there, and any later
    /// `key` lines in the section are removed. When the key is absent its line
    /// is added after the section's last non-blank line; when the section is
    /// absent it is added at the end of the file, after one blank line.
    ///
    /// # Errors
    ///
    /// [`IniError`] when the section name, key or value would write something
    /// other than that one setting (see the variants), or holds a character
    /// the file's encoding cannot. The document is unchanged on error.
    pub fn set(&mut self, section: &str, key: &str, value: &str) -> Result<(), IniError> {
        self.set_all(section, key, &[value])
    }

    /// Set a repeated key: every `key` line of `section` is replaced by one
    /// line per entry of `values`, placed where the first of them was and
    /// spelled the way it was. When the key is absent the lines are added as
    /// [`IniDoc::set`] adds one. Empty `values` removes the key and creates
    /// nothing.
    ///
    /// # Errors
    ///
    /// As [`IniDoc::set`], for the section name, the key and each value.
    pub fn set_all(&mut self, section: &str, key: &str, values: &[&str]) -> Result<(), IniError> {
        let section = valid_section(section)?;
        let key = valid_key(key)?;
        for value in values {
            valid_value(key, value)?;
        }
        for text in [section, key].iter().chain(values) {
            self.encoding.check(text)?;
        }

        let Some(body) = self.section_body(section) else {
            if !values.is_empty() {
                self.append_section(section, key, values);
            }
            return Ok(());
        };
        let hits: Vec<usize> = body.clone().filter(|&i| self.is_key_line(i, key)).collect();
        let Some((&first, later)) = hits.split_first() else {
            let at = body
                .clone()
                .rev()
                .find(|&i| !self.lines[i].text.trim_ascii().is_empty())
                .map_or(body.start, |i| i + 1);
            let lines = values.iter().map(|v| format!("{key}={v}")).collect();
            self.splice(at..at, lines);
            return Ok(());
        };
        // Later lines first, so `first` keeps its index.
        for &i in later.iter().rev() {
            self.splice(i..i + 1, Vec::new());
        }
        let text = &self.lines[first].text;
        let prefix = split_entry(text).map_or(text.len(), |(_, eq)| eq + 1);
        let prefix = &text[..prefix];
        let lines = values.iter().map(|v| format!("{prefix}{v}")).collect();
        self.splice(first..first + 1, lines);
        Ok(())
    }

    /// Remove every `key` line of `section`, returning how many there were.
    pub fn remove(&mut self, section: &str, key: &str) -> usize {
        let key = key.trim_ascii();
        let Some(body) = self.section_body(section) else {
            return 0;
        };
        let hits: Vec<usize> = body.filter(|&i| self.is_key_line(i, key)).collect();
        for &i in hits.iter().rev() {
            self.splice(i..i + 1, Vec::new());
        }
        hits.len()
    }

    /// The line indices of the body of the first `section` header: from the
    /// line after it up to the next header or the end of the file.
    fn section_body(&self, section: &str) -> Option<Range<usize>> {
        let section = section.trim_ascii();
        let start =
            self.lines.iter().position(|l| {
                header_name(&l.text).is_some_and(|n| n.eq_ignore_ascii_case(section))
            })? + 1;
        let end = self.lines[start..]
            .iter()
            .position(|l| header_name(&l.text).is_some())
            .map_or(self.lines.len(), |n| start + n);
        Some(start..end)
    }

    fn is_key_line(&self, i: usize, key: &str) -> bool {
        split_entry(&self.lines[i].text).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))
    }

    /// The line ending for lines the launcher adds: that of the first line
    /// that has one, or CRLF for a file without any, as the game writes its
    /// ini files on Windows (it reads LF too).
    fn eol(&self) -> Eol {
        self.lines.iter().find_map(|l| l.eol).unwrap_or(Eol::CrLf)
    }

    /// Add `[section]` with `key` lines at the end of the file, after a blank
    /// line unless the file is empty or already ends with one.
    fn append_section(&mut self, section: &str, key: &str, values: &[&str]) {
        let mut lines = Vec::with_capacity(values.len() + 2);
        if self
            .lines
            .last()
            .is_some_and(|l| !l.text.trim_ascii().is_empty())
        {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.extend(values.iter().map(|v| format!("{key}={v}")));
        let end = self.lines.len();
        self.splice(end..end, lines);
    }

    /// Replace the lines in `range` with `texts`. New lines end the way the
    /// replaced span did (the file's ending for a pure insertion), so a
    /// one-line edit keeps its terminator, and a file without a final newline
    /// still has none afterwards.
    fn splice(&mut self, range: Range<usize>, texts: Vec<String>) {
        let eol = self.eol();
        let unterminated_end =
            range.end == self.lines.len() && self.lines.last().is_some_and(|l| l.eol.is_none());
        let fill = self.lines[range.clone()]
            .last()
            .and_then(|l| l.eol)
            .unwrap_or(eol);
        let start = range.start;
        self.lines.splice(
            range,
            texts.into_iter().map(|text| Line {
                text,
                eol: Some(fill),
            }),
        );
        if unterminated_end {
            // The old last line may now be followed by new ones.
            if let Some(before) = start.checked_sub(1).and_then(|i| self.lines.get_mut(i)) {
                before.eol.get_or_insert(eol);
            }
            if let Some(last) = self.lines.last_mut() {
                last.eol = None;
            }
        }
    }
}

impl Encoding {
    /// Fail when `text` holds a character this encoding cannot write.
    fn check(self, text: &str) -> Result<(), IniError> {
        if self != Encoding::SingleByte {
            return Ok(());
        }
        match text.chars().find(|&c| u32::from(c) > 0xFF) {
            Some(ch) => Err(IniError::Unrepresentable {
                text: text.to_owned(),
                ch,
            }),
            None => Ok(()),
        }
    }

    fn encode(self, text: &str, out: &mut Vec<u8>) {
        match self {
            Encoding::Utf8 { .. } => out.extend_from_slice(text.as_bytes()),
            Encoding::Utf16Le => {
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
            }
            // Every char is at most U+00FF: parsing made them from single
            // bytes and `check` keeps the setters from adding higher ones.
            Encoding::SingleByte => out.extend(text.chars().map(|c| c as u8)),
        }
    }
}

/// Detect the encoding of `bytes` and decode them. UTF-16 needs its BOM and
/// must decode cleanly; anything that is not UTF-16 or UTF-8 reads one char
/// per byte, which also covers a broken UTF-16 or UTF-8 file losslessly.
fn decode(bytes: &[u8]) -> (Encoding, String) {
    if let Some(text) = bytes.strip_prefix(UTF16_LE_BOM).and_then(decode_utf16_le) {
        return (Encoding::Utf16Le, text);
    }
    let (bom, body) = match bytes.strip_prefix(UTF8_BOM) {
        Some(body) => (true, body),
        None => (false, bytes),
    };
    match std::str::from_utf8(body) {
        Ok(text) => (Encoding::Utf8 { bom }, text.to_owned()),
        Err(_) => (
            Encoding::SingleByte,
            bytes.iter().copied().map(char::from).collect(),
        ),
    }
}

fn decode_utf16_le(body: &[u8]) -> Option<String> {
    let units = body.chunks_exact(2);
    if !units.remainder().is_empty() {
        return None;
    }
    char::decode_utf16(units.map(|u| u16::from_le_bytes([u[0], u[1]])))
        .collect::<Result<String, _>>()
        .ok()
}

/// The trimmed name of a `[Section]` header line, `None` for any other line.
fn header_name(line: &str) -> Option<&str> {
    let inner = line.trim_ascii().strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.trim_ascii())
}

/// The trimmed key of a `Key=Value` line and the index of its first `=`.
/// `None` for comments, lines without `=`, and lines with an empty key.
fn split_entry(line: &str) -> Option<(&str, usize)> {
    if line.trim_ascii_start().starts_with(';') {
        return None;
    }
    let eq = line.find('=')?;
    let key = line[..eq].trim_ascii();
    (!key.is_empty()).then_some((key, eq))
}

fn valid_section(name: &str) -> Result<&str, IniError> {
    let invalid = |reason| IniError::InvalidSection {
        name: name.to_owned(),
        reason,
    };
    let trimmed = name.trim_ascii();
    if trimmed.is_empty() {
        Err(invalid("it is empty"))
    } else if trimmed.contains(['\r', '\n']) {
        Err(invalid("it contains a line break"))
    } else if trimmed.contains(']') {
        Err(invalid("it contains ']'"))
    } else {
        Ok(trimmed)
    }
}

fn valid_key(key: &str) -> Result<&str, IniError> {
    let invalid = |reason| IniError::InvalidKey {
        key: key.to_owned(),
        reason,
    };
    let trimmed = key.trim_ascii();
    if trimmed.is_empty() {
        Err(invalid("it is empty"))
    } else if trimmed.contains(['\r', '\n']) {
        Err(invalid("it contains a line break"))
    } else if trimmed.contains('=') {
        Err(invalid("it contains '='"))
    } else if trimmed.starts_with(';') {
        Err(invalid("it would make the line a comment"))
    } else if trimmed.starts_with('[') {
        Err(invalid("it could make the line a section header"))
    } else {
        Ok(trimmed)
    }
}

fn valid_value(key: &str, value: &str) -> Result<(), IniError> {
    if value.contains(['\r', '\n']) {
        return Err(IniError::InvalidValue {
            key: key.to_owned(),
            reason: "it contains a line break",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trips(bytes: &[u8]) {
        assert_eq!(IniDoc::parse(bytes).to_bytes(), bytes);
    }

    fn utf16(text: &str) -> Vec<u8> {
        let mut out = UTF16_LE_BOM.to_vec();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn set(bytes: &[u8], section: &str, key: &str, value: &str) -> Vec<u8> {
        let mut doc = IniDoc::parse(bytes);
        doc.set(section, key, value).unwrap();
        doc.to_bytes()
    }

    const SYSTEM: &str = "[Core.System]\r\n\
        PurgeCacheDays=30\r\n\
        Paths=../System/*.u\r\n\
        Paths=../Maps/*.unr\r\n\
        Paths=../Textures/*.utx\r\n\
        CachePath=../Cache\r\n";

    #[test]
    fn crlf_file_round_trips_byte_for_byte() {
        round_trips(b"[Engine.Engine]\r\nGameRenderDevice=D3D9Drv.D3D9RenderDevice\r\n\r\n");
    }

    #[test]
    fn lf_file_round_trips_byte_for_byte() {
        round_trips(b"[Engine.Engine]\nGameRenderDevice=OpenGLDrv.OpenGLRenderDevice\n");
    }

    #[test]
    fn mixed_endings_without_final_newline_and_preamble_round_trip() {
        round_trips(b"stray preamble\n; comment\r\n[A]\r\nX=1\nno equals here\r\n\r\nY=2");
        round_trips(b"lone\rcarriage return\n");
        round_trips(b"");
        round_trips(b"\n\r\n\n");
    }

    #[test]
    fn utf16_le_file_with_bom_round_trips_and_reads() {
        let bytes = utf16("[Engine.Engine]\r\nLanguage=int\r\nName=Jürgen\u{20AC}\r\n");
        round_trips(&bytes);
        let doc = IniDoc::parse(&bytes);
        assert_eq!(doc.get("Engine.Engine", "Name"), Some("Jürgen\u{20AC}"));
    }

    #[test]
    fn utf8_bom_is_kept() {
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend_from_slice("[A]\r\nName=Jürgen\r\n".as_bytes());
        round_trips(&bytes);
        assert_eq!(IniDoc::parse(&bytes).get("A", "Name"), Some("Jürgen"));
    }

    #[test]
    fn single_byte_code_page_file_round_trips_and_edits_keep_other_bytes() {
        // "Jürgen" and "…" in Windows-1252: not valid UTF-8.
        let bytes = b"[A]\r\nName=J\xFCrgen\r\nNote=\x85\x80\r\n";
        round_trips(bytes);
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("A", "Name"), Some("J\u{FC}rgen"));
        assert_eq!(
            set(bytes, "A", "Name", "Bob"),
            b"[A]\r\nName=Bob\r\nNote=\x85\x80\r\n"
        );
    }

    #[test]
    fn broken_utf16_and_utf8_fall_back_to_single_byte_losslessly() {
        // Odd length after the BOM, and an unpaired surrogate.
        round_trips(b"\xFF\xFE[\x00A\x00]");
        round_trips(b"\xFF\xFE\x00\xD8\n\x00");
        // UTF-8 BOM followed by invalid UTF-8.
        round_trips(b"\xEF\xBB\xBF[A]\nX=\xC3\n");
    }

    #[test]
    fn set_of_an_existing_key_rewrites_only_that_line() {
        let bytes = b"; keep me\r\n[Engine.Engine]\r\n  GameRenderDevice = D3DDrv\r\nAudio=Galaxy\r\n\r\n[B]\nX=1\n";
        assert_eq!(
            set(bytes, "engine.engine", "gamerenderdevice", "OpenGLDrv.OpenGLRenderDevice"),
            b"; keep me\r\n[Engine.Engine]\r\n  GameRenderDevice =OpenGLDrv.OpenGLRenderDevice\r\nAudio=Galaxy\r\n\r\n[B]\nX=1\n"
        );
    }

    #[test]
    fn set_to_the_current_value_changes_nothing() {
        let bytes = SYSTEM.as_bytes();
        assert_eq!(set(bytes, "Core.System", "CachePath", "../Cache"), bytes);
    }

    #[test]
    fn indexed_keys_with_different_indices_are_distinct() {
        let bytes = b"[IGPlus]\nCrosshairLayers[3]=a\nCrosshairLayers[13]=b\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[3]"), Some("a"));
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[13]"), Some("b"));
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[1]"), None);
        assert_eq!(
            set(bytes, "IGPlus", "CrosshairLayers[3]", "c"),
            b"[IGPlus]\nCrosshairLayers[3]=c\nCrosshairLayers[13]=b\n"
        );
    }

    #[test]
    fn repeated_paths_survive_a_set_of_another_key_in_the_section() {
        let out = set(SYSTEM.as_bytes(), "Core.System", "PurgeCacheDays", "0");
        assert_eq!(
            out,
            SYSTEM
                .replace("PurgeCacheDays=30", "PurgeCacheDays=0")
                .as_bytes()
        );
        assert_eq!(
            IniDoc::parse(&out).get_all("Core.System", "Paths"),
            ["../System/*.u", "../Maps/*.unr", "../Textures/*.utx"]
        );
    }

    #[test]
    fn set_removes_later_occurrences_of_the_key() {
        assert_eq!(
            set(b"[A]\nX=1\nY=2\nx=3\n", "A", "X", "9"),
            b"[A]\nX=9\nY=2\n"
        );
    }

    #[test]
    fn set_all_replaces_every_occurrence_where_the_first_one_was() {
        let mut doc = IniDoc::parse(SYSTEM.as_bytes());
        doc.set_all("Core.System", "paths", &["../A/*.u", "../B/*.u"])
            .unwrap();
        assert_eq!(
            doc.to_bytes(),
            b"[Core.System]\r\nPurgeCacheDays=30\r\nPaths=../A/*.u\r\nPaths=../B/*.u\r\nCachePath=../Cache\r\n"
        );
        doc.set_all("Core.System", "Paths", &[]).unwrap();
        assert_eq!(
            doc.to_bytes(),
            b"[Core.System]\r\nPurgeCacheDays=30\r\nCachePath=../Cache\r\n"
        );
    }

    #[test]
    fn set_of_a_missing_key_lands_before_the_sections_trailing_blank_lines() {
        assert_eq!(
            set(b"[A]\r\nX=1\r\n\r\n\r\n[B]\r\nY=2\r\n", "A", "Z", "3"),
            b"[A]\r\nX=1\r\nZ=3\r\n\r\n\r\n[B]\r\nY=2\r\n"
        );
        assert_eq!(set(b"[A]\n\n[B]\n", "A", "Z", "3"), b"[A]\nZ=3\n\n[B]\n");
        // Last section, no final newline: the file still ends without one.
        assert_eq!(set(b"[A]\nX=1", "A", "Z", "3"), b"[A]\nX=1\nZ=3");
    }

    #[test]
    fn missing_section_is_added_at_the_end_after_one_blank_line() {
        assert_eq!(
            set(b"[A]\nX=1\n", "IGPlus.Settings", "bEnable", "True"),
            b"[A]\nX=1\n\n[IGPlus.Settings]\nbEnable=True\n"
        );
        assert_eq!(
            set(b"[A]\r\nX=1\r\n\r\n", "B", "Y", "2"),
            b"[A]\r\nX=1\r\n\r\n[B]\r\nY=2\r\n"
        );
        assert_eq!(set(b"", "B", "Y", "2"), b"[B]\r\nY=2\r\n");
        assert_eq!(set(b"[A]\nX=1", "B", "Y", "2"), b"[A]\nX=1\n\n[B]\nY=2");
    }

    #[test]
    fn value_containing_equals_splits_at_the_first_one() {
        let bytes = b"[Engine.Input]\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(
            doc.get("Engine.Input", "Aliases[0]"),
            Some("(Command=\"Button bFire | Fire\",Alias=Fire)")
        );
        assert_eq!(
            set(
                bytes,
                "Engine.Input",
                "Aliases[0]",
                "(Command=\"Jump\",Alias=Up)"
            ),
            b"[Engine.Input]\nAliases[0]=(Command=\"Jump\",Alias=Up)\n"
        );
    }

    #[test]
    fn lookup_ignores_case_and_surrounding_whitespace() {
        let doc = IniDoc::parse(b" [ WinDrv.WindowsClient ] \n  StartupFullscreen = True\n");
        assert_eq!(
            doc.get("windrv.windowsclient", " startupfullscreen "),
            Some(" True")
        );
        assert_eq!(
            doc.section_names().collect::<Vec<_>>(),
            ["WinDrv.WindowsClient"]
        );
    }

    #[test]
    fn entries_skip_comments_and_blank_lines_and_are_empty_for_a_missing_section() {
        let doc = IniDoc::parse(b"P=0\n[A]\n; X=1\n\njunk\nY=2\n=3\nY=4\n[B]\nZ=5\n");
        assert_eq!(
            doc.entries("A").collect::<Vec<_>>(),
            [("Y", "2"), ("Y", "4")]
        );
        assert_eq!(doc.entries("C").count(), 0);
    }

    #[test]
    fn remove_drops_every_occurrence_and_counts_them() {
        let mut doc = IniDoc::parse(b"[A]\nX=1\nY=2\nX=3");
        assert_eq!(doc.remove("A", "x"), 2);
        assert_eq!(doc.to_bytes(), b"[A]\nY=2");
        assert_eq!(doc.remove("A", "x"), 0);
        assert_eq!(doc.remove("Missing", "x"), 0);
    }

    #[test]
    fn setters_refuse_to_inject_lines_or_sections() {
        let bytes = b"[A]\nX=1\n";
        let mut doc = IniDoc::parse(bytes);
        let attempts = [
            ("A]\n[B", "X", "1"),
            ("A\r\nY=2", "X", "1"),
            ("A]", "X", "1"),
            ("", "X", "1"),
            ("A", "", "1"),
            ("A", "X=Y", "1"),
            ("A", "X\nY", "1"),
            ("A", ";X", "1"),
            ("A", "[B", "]"),
            ("A", "X", "1\r\n[B]"),
            ("A", "X", "1\rY=2"),
        ];
        for (section, key, value) in attempts {
            assert!(
                doc.set(section, key, value).is_err(),
                "{section:?} {key:?} {value:?}"
            );
        }
        // One bad value anywhere in the list refuses the whole edit.
        assert!(doc.set_all("A", "X", &["ok", "2\n[B]"]).is_err());
        assert_eq!(doc.to_bytes(), bytes);
    }

    #[test]
    fn char_above_u00ff_is_refused_only_for_a_single_byte_file() {
        let mut latin = IniDoc::parse(b"[A]\nName=J\xFCrgen\n");
        assert_eq!(
            latin.set("A", "Name", "5\u{20AC}"),
            Err(IniError::Unrepresentable {
                text: "5\u{20AC}".into(),
                ch: '\u{20AC}'
            })
        );
        latin.set("A", "Name", "\u{E9}").unwrap();
        assert_eq!(latin.to_bytes(), b"[A]\nName=\xE9\n");

        let mut utf8 = IniDoc::parse(b"[A]\nName=x\n");
        utf8.set("A", "Name", "5\u{20AC}").unwrap();
        assert_eq!(utf8.to_bytes(), "[A]\nName=5\u{20AC}\n".as_bytes());

        let mut wide = IniDoc::parse(&utf16("[A]\r\nName=x\r\n"));
        wide.set("A", "Name", "5\u{20AC}").unwrap();
        assert_eq!(wide.to_bytes(), utf16("[A]\r\nName=5\u{20AC}\r\n"));
    }

    #[test]
    fn duplicate_section_header_reads_the_first_and_keeps_both() {
        let bytes = b"[A]\nX=1\n[B]\nY=2\n[a]\nX=3\nZ=4\n";
        round_trips(bytes);
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("A", "X"), Some("1"));
        assert_eq!(doc.get("A", "Z"), None);
        assert_eq!(doc.section_names().collect::<Vec<_>>(), ["A", "B", "a"]);
        assert_eq!(
            set(bytes, "A", "X", "9"),
            b"[A]\nX=9\n[B]\nY=2\n[a]\nX=3\nZ=4\n"
        );
    }

    #[test]
    fn save_then_load_round_trips_and_missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("User.ini");
        let err = IniDoc::load(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let original = b"[Engine.Input]\r\nF=Fire\r\n";
        std::fs::write(&path, original).unwrap();
        let mut doc = IniDoc::load(&path).unwrap();
        doc.set("Engine.Input", "F", "AltFire").unwrap();
        doc.save(&path).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"[Engine.Input]\r\nF=AltFire\r\n"
        );
        assert_eq!(IniDoc::load(&path).unwrap(), doc);
        // Nothing but the file itself is left in the directory.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
