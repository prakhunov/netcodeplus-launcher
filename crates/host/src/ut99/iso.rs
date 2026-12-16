//! Reading the game's files out of the original CD image (`UT_GOTY_CD1.ISO`).
//!
//! The install copies the game's data folders (`Maps`, `Music`, `Sounds`,
//! `Textures`, `System`, `Help`, `Web`) straight off the first GOTY CD. On
//! that disc they are ordinary files in ordinary directories, so all the
//! launcher needs is a reader for plain ISO 9660, not a general disc-image
//! library. This module is that reader, and it covers exactly what the image
//! uses:
//!
//! - 2048-byte logical blocks, read with `Seek` + `Read`; the image is never
//!   held in memory.
//! - The Joliet supplementary volume descriptor when there is one, which is
//!   what gives the files their real names (`System/BotPack.u`,
//!   `Maps/CTF-Face.unr.uz`). Without it the primary descriptor is used and
//!   the names are the disc's 8.3 upper-case ones.
//! - Directories of any length, each file one contiguous run of blocks.
//!
//! Anything else (files split into several extents, interleaved files,
//! extended attribute records) is refused with [`IsoError::Unsupported`]
//! rather than read wrong. Rock Ridge entries are ignored.
//!
//! # Safety
//!
//! The image is SHA-256-verified before this module sees it, but its layout is
//! still treated as hostile, in the same spirit as [`crate::zip_safety`]: every
//! name is checked before it can become a path, every extent must lie inside
//! the image, and the directory walk is bounded in depth and reads each
//! directory once, so a crafted image can neither write outside the
//! destination nor send the walk round in circles.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::zip_safety::joined_is_within;

/// Size of a logical block. Images with any other block size are refused.
const BLOCK: u64 = 2048;

/// [`BLOCK`] as a buffer length.
const BLOCK_LEN: usize = 2048;

/// The volume descriptor set starts after the 32 KiB system area.
const FIRST_DESCRIPTOR: u64 = 16;

/// How many descriptors to read before giving up on finding the terminator.
/// A real image has three or four.
const MAX_DESCRIPTORS: u64 = 64;

/// Deepest directory nesting accepted below the root. ISO 9660 itself allows
/// eight levels; the GOTY CD uses four.
const MAX_DEPTH: usize = 8;

/// Copy buffer for [`IsoImage::extract`].
const COPY_BUFFER: usize = 64 * 1024;

/// How often [`IsoImage::extract`] reports progress, matching
/// [`crate::extract`].
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// The escape sequences that mark a supplementary volume descriptor as
/// Joliet, for UCS-2 levels 1, 2 and 3.
const JOLIET_ESCAPES: [&[u8]; 3] = [b"%/@", b"%/C", b"%/E"];

/// Shortest directory record: the fixed fields plus a one-byte name.
const MIN_RECORD: usize = 34;

/// Record flag: the record is a directory.
const FLAG_DIRECTORY: u8 = 0x02;
/// Record flag: an associated file (a Mac resource fork); skipped.
const FLAG_ASSOCIATED: u8 = 0x04;
/// Record flag: the file continues in the next record.
const FLAG_MULTI_EXTENT: u8 = 0x80;

/// Why an image could not be read or extracted.
#[derive(Debug, Error)]
pub enum IsoError {
    /// Reading the image or writing an extracted file failed.
    #[error("{action} {}: {source}", path.display())]
    Io {
        /// The step that failed.
        action: &'static str,
        /// The file it failed on.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },

    /// The file has no ISO 9660 volume descriptor set.
    #[error("not an ISO 9660 image: {reason}")]
    NotIso {
        /// What was missing.
        reason: &'static str,
    },

    /// The image uses a part of the format this reader does not implement.
    #[error("{entry:?} in the image uses {feature}, which is not supported")]
    Unsupported {
        /// Path of the entry within the image.
        entry: String,
        /// The feature it uses.
        feature: &'static str,
    },

    /// A name in the image that is not a single plain path component, so it
    /// could not be written safely under the destination.
    #[error("unsafe name in the image: {entry:?}")]
    UnsafeName {
        /// Path of the entry within the image, the offending name last.
        entry: String,
    },

    /// An entry whose data would run past the end of the image.
    #[error("{entry:?} points past the end of the image")]
    ExtentOutOfRange {
        /// Path of the entry within the image.
        entry: String,
    },

    /// Directory structure that no valid image has: a record that does not
    /// fit its block, a directory read twice, nesting past the limit.
    #[error("malformed image at {entry:?}: {reason}")]
    Malformed {
        /// Path of the directory within the image (empty for the root).
        entry: String,
        /// What is wrong with it.
        reason: &'static str,
    },
}

/// One file in the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoEntry {
    path: String,
    size: u64,
    offset: u64,
}

impl IsoEntry {
    /// The file's path relative to the image root, components joined with
    /// `/` (e.g. `Maps/CTF-Face.unr.uz`). Every component has passed the name
    /// check, so none is empty, `.` or `..`, or holds a separator.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The file's size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether the file lies under the top-level directory `dir`, compared
    /// ASCII case-insensitively.
    fn is_under(&self, dir: &str) -> bool {
        self.path
            .split_once('/')
            .is_some_and(|(top, _)| top.eq_ignore_ascii_case(dir))
    }
}

/// What [`IsoImage::extract`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractSummary {
    /// Files written.
    pub files: u64,
    /// Bytes written, over all files.
    pub bytes: u64,
}

/// An open ISO 9660 image and the list of files in it.
#[derive(Debug)]
pub struct IsoImage {
    file: File,
    path: PathBuf,
    entries: Vec<IsoEntry>,
}

impl IsoImage {
    /// Open the image at `path` and read its directory tree. Uses the Joliet
    /// tree when the image has one, else the primary one.
    ///
    /// # Errors
    ///
    /// [`IsoError::Io`] if the file cannot be opened or read,
    /// [`IsoError::NotIso`] if it has no volume descriptor set, and the
    /// other variants for a tree this reader will not trust or cannot read.
    pub fn open(path: &Path) -> Result<Self, IsoError> {
        let mut file = File::open(path).map_err(io_error("open ISO image", path))?;
        let len = file
            .metadata()
            .map_err(io_error("read ISO image metadata", path))?
            .len();
        let volume = read_volume(&mut file, path, len)?;
        let mut walk = Walk {
            file: &mut file,
            image: path,
            len,
            joliet: volume.joliet,
            seen: HashSet::new(),
            entries: Vec::new(),
        };
        walk.directory(volume.root_extent, volume.root_size, &mut Vec::new())?;
        let entries = walk.entries;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            entries,
        })
    }

    /// Every file in the image, in directory order. Directories are not
    /// listed; they are implied by the paths.
    #[must_use]
    pub fn entries(&self) -> &[IsoEntry] {
        &self.entries
    }

    /// Copy every file under the top-level directories named in
    /// `top_level_dirs` (compared ASCII case-insensitively) into `dest`,
    /// keeping the image's directory layout and creating directories as
    /// needed. Existing files are overwritten. A name that matches nothing
    /// copies nothing; check the returned counts.
    ///
    /// `on_progress(done, total)` is called with bytes written so far and the
    /// total to write: once at the start, throttled while copying, and once
    /// at the end with `done == total`.
    ///
    /// # Errors
    ///
    /// [`IsoError::Io`] if reading the image or writing a file fails, and
    /// [`IsoError::UnsafeName`] if a path would leave `dest` (which the
    /// checks in [`IsoImage::open`] already rule out). Whatever was written
    /// before the error is left for the caller to clean up.
    pub fn extract(
        &mut self,
        top_level_dirs: &[&str],
        dest: &Path,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<ExtractSummary, IsoError> {
        let selected = |entry: &&IsoEntry| top_level_dirs.iter().any(|dir| entry.is_under(dir));
        let total = self
            .entries
            .iter()
            .filter(selected)
            .map(IsoEntry::size)
            .sum();

        fs::create_dir_all(dest).map_err(io_error("create directory", dest))?;
        let mut summary = ExtractSummary::default();
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut last = Instant::now();
        on_progress(0, total);

        for entry in self.entries.iter().filter(selected) {
            let Some(out_path) = joined_is_within(dest, &entry.path) else {
                return Err(IsoError::UnsafeName {
                    entry: entry.path.clone(),
                });
            };
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(io_error("create directory", parent))?;
            }
            let mut out = File::create(&out_path).map_err(io_error("create file", &out_path))?;
            self.file
                .seek(SeekFrom::Start(entry.offset))
                .map_err(io_error("seek in ISO image", &self.path))?;

            let mut left = entry.size;
            while left > 0 {
                let n = buffer
                    .len()
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                self.file
                    .read_exact(&mut buffer[..n])
                    .map_err(io_error("read ISO image", &self.path))?;
                out.write_all(&buffer[..n])
                    .map_err(io_error("write file", &out_path))?;
                left -= n as u64;
                summary.bytes += n as u64;
                if last.elapsed() >= PROGRESS_INTERVAL {
                    on_progress(summary.bytes, total);
                    last = Instant::now();
                }
            }
            summary.files += 1;
        }
        on_progress(summary.bytes, total);
        Ok(summary)
    }
}

/// Where the directory tree starts, and how to read its names.
struct Volume {
    root_extent: u32,
    root_size: u32,
    joliet: bool,
}

/// Read the volume descriptor set and pick the tree to walk: the first
/// Joliet descriptor if there is one, else the primary descriptor.
fn read_volume(file: &mut File, image: &Path, len: u64) -> Result<Volume, IsoError> {
    let mut primary = None;
    let mut joliet = None;
    let mut block = [0u8; BLOCK_LEN];
    for index in FIRST_DESCRIPTOR..FIRST_DESCRIPTOR + MAX_DESCRIPTORS {
        if (index + 1) * BLOCK > len {
            return Err(IsoError::NotIso {
                reason: if index == FIRST_DESCRIPTOR {
                    "file is too short"
                } else {
                    "volume descriptor set has no terminator"
                },
            });
        }
        read_at(file, image, index * BLOCK, &mut block)?;
        if &block[1..6] != b"CD001" {
            return Err(IsoError::NotIso {
                reason: if index == FIRST_DESCRIPTOR {
                    "no volume descriptor at block 16"
                } else {
                    "volume descriptor set has no terminator"
                },
            });
        }
        match block[0] {
            1 if primary.is_none() => primary = Some(root_record(&block)?),
            2 if joliet.is_none() && JOLIET_ESCAPES.contains(&&block[88..91]) => {
                joliet = Some(root_record(&block)?);
            }
            255 => {
                let (root, joliet) = match (joliet, primary) {
                    (Some(root), _) => (root, true),
                    (None, Some(root)) => (root, false),
                    (None, None) => {
                        return Err(IsoError::NotIso {
                            reason: "no primary volume descriptor",
                        })
                    }
                };
                return Ok(Volume {
                    root_extent: root.0,
                    root_size: root.1,
                    joliet,
                });
            }
            _ => {}
        }
    }
    Err(IsoError::NotIso {
        reason: "volume descriptor set has no terminator",
    })
}

/// The root directory's extent and size from a primary or Joliet volume
/// descriptor.
fn root_record(descriptor: &[u8; BLOCK_LEN]) -> Result<(u32, u32), IsoError> {
    // Logical block size, both-endian u16 at 128; the little-endian half.
    if u16::from_le_bytes([descriptor[128], descriptor[129]]) != 2048 {
        return Err(IsoError::Unsupported {
            entry: String::new(),
            feature: "a logical block size other than 2048 bytes",
        });
    }
    match Record::parse(&descriptor[156..156 + MIN_RECORD]) {
        Some(record) if record.flags & FLAG_DIRECTORY != 0 => Ok((record.extent, record.size)),
        _ => Err(IsoError::Malformed {
            entry: String::new(),
            reason: "the root directory record is invalid",
        }),
    }
}

/// The fields of a directory record this reader uses. Both-endian fields
/// are read from their little-endian half.
struct Record<'a> {
    extent: u32,
    size: u32,
    flags: u8,
    /// Extended attribute record length, interleave unit size and interleave
    /// gap. Any of them non-zero means the data is not one plain run of
    /// blocks.
    layout: [u8; 3],
    name: &'a [u8],
}

impl<'a> Record<'a> {
    /// Parse one record, `bytes` being exactly its length. `None` when it is
    /// too short for its fixed fields or for the name it declares.
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < MIN_RECORD {
            return None;
        }
        let name = bytes.get(33..33 + usize::from(bytes[32]))?;
        Some(Self {
            extent: u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]),
            size: u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]),
            flags: bytes[25],
            layout: [bytes[1], bytes[26], bytes[27]],
            name,
        })
    }

    /// Whether this is the `.` or `..` record of a directory.
    fn is_self_or_parent(&self) -> bool {
        self.name == [0] || self.name == [1]
    }
}

/// State of the directory walk in [`IsoImage::open`].
struct Walk<'a> {
    file: &'a mut File,
    image: &'a Path,
    len: u64,
    joliet: bool,
    /// Extents of every directory read so far. A directory reached twice
    /// means a loop or a shared subtree, neither of which a valid image has.
    seen: HashSet<u32>,
    entries: Vec<IsoEntry>,
}

impl Walk<'_> {
    /// Read the directory at `extent`/`size`, whose path is `path`, adding
    /// its files to the list and descending into its subdirectories.
    fn directory(
        &mut self,
        extent: u32,
        size: u32,
        path: &mut Vec<String>,
    ) -> Result<(), IsoError> {
        let here = path.join("/");
        if path.len() > MAX_DEPTH {
            return Err(IsoError::Malformed {
                entry: here,
                reason: "directories are nested more than 8 deep",
            });
        }
        let offset = self.check_extent(extent, size, &here)?;
        if !self.seen.insert(extent) {
            return Err(IsoError::Malformed {
                entry: here,
                reason: "a directory points back at one already read",
            });
        }

        let mut block = [0u8; BLOCK_LEN];
        let size = u64::from(size);
        let mut start = 0;
        while start < size {
            // At most one block, so the cast cannot truncate.
            let usable = (size - start).min(BLOCK) as usize;
            read_at(self.file, self.image, offset + start, &mut block[..usable])?;
            start += BLOCK;

            // Records never cross a block boundary; a zero length byte means
            // the rest of the block is padding.
            let mut at = 0;
            while at < usable && block[at] != 0 {
                let end = at + usize::from(block[at]);
                let record = block
                    .get(at..end)
                    .filter(|_| end <= usable)
                    .and_then(Record::parse)
                    .ok_or_else(|| IsoError::Malformed {
                        entry: here.clone(),
                        reason: "a directory record does not fit its block",
                    })?;
                at = end;
                if !record.is_self_or_parent() {
                    self.record(&record, path, &here)?;
                }
            }
        }
        Ok(())
    }

    /// Handle one record of the directory at `path` (`here` joined).
    fn record(
        &mut self,
        record: &Record<'_>,
        path: &mut Vec<String>,
        here: &str,
    ) -> Result<(), IsoError> {
        let is_dir = record.flags & FLAG_DIRECTORY != 0;
        let child = |name: &str| {
            if here.is_empty() {
                name.to_owned()
            } else {
                format!("{here}/{name}")
            }
        };
        let name = match decode_name(record.name, self.joliet, is_dir) {
            Some(name) if is_safe_component(&name) => name,
            Some(name) => {
                return Err(IsoError::UnsafeName {
                    entry: child(&name),
                })
            }
            None => {
                return Err(IsoError::UnsafeName {
                    entry: child(&format!("{:02x?}", record.name)),
                })
            }
        };
        let entry = child(&name);
        if record.flags & FLAG_MULTI_EXTENT != 0 {
            return Err(IsoError::Unsupported {
                entry,
                feature: "a file split over several extents",
            });
        }
        if record.layout != [0; 3] {
            return Err(IsoError::Unsupported {
                entry,
                feature: "extended attributes or interleaved data",
            });
        }

        if is_dir {
            path.push(name);
            self.directory(record.extent, record.size, path)?;
            path.pop();
        } else if record.flags & FLAG_ASSOCIATED == 0 {
            let offset = self.check_extent(record.extent, record.size, &entry)?;
            self.entries.push(IsoEntry {
                path: entry,
                size: u64::from(record.size),
                offset,
            });
        }
        Ok(())
    }

    /// Byte offset of `extent`, once `size` bytes from there are known to lie
    /// inside the image.
    fn check_extent(&self, extent: u32, size: u32, entry: &str) -> Result<u64, IsoError> {
        let offset = u64::from(extent) * BLOCK;
        if offset + u64::from(size) > self.len {
            return Err(IsoError::ExtentOutOfRange {
                entry: entry.to_owned(),
            });
        }
        Ok(offset)
    }
}

/// Fill `buf` from `file` at byte `offset`.
fn read_at(file: &mut File, image: &Path, offset: u64, buf: &mut [u8]) -> Result<(), IsoError> {
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(buf))
        .map_err(io_error("read ISO image", image))
}

/// Decode a record's name: UCS-2 big-endian for Joliet, else one character
/// per byte. A file name loses its `;1` version suffix and then a trailing
/// `.` (which ISO 9660 writes for a name without an extension). `None` for a
/// Joliet name that is not valid UCS-2.
fn decode_name(raw: &[u8], joliet: bool, is_dir: bool) -> Option<String> {
    let name: String = if joliet {
        if raw.len() % 2 != 0 {
            return None;
        }
        let units = raw
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        char::decode_utf16(units).collect::<Result<_, _>>().ok()?
    } else {
        raw.iter().copied().map(char::from).collect()
    };
    if is_dir {
        return Some(name);
    }
    let stem = match name.rsplit_once(';') {
        Some((stem, version))
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) =>
        {
            stem
        }
        _ => &name,
    };
    Some(stem.strip_suffix('.').unwrap_or(stem).to_owned())
}

/// Whether `name` is safe as one path component under the destination: not
/// empty, `.` or `..`, and free of separators, drive colons and control
/// characters.
fn is_safe_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

/// Map an `io::Error` to [`IsoError::Io`] for `action` on `path`.
fn io_error<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> IsoError + 'a {
    move |source| IsoError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A file or directory in a synthetic image, with its real-case name.
    enum Node {
        File(String, Vec<u8>),
        Dir(String, Vec<Node>),
    }

    fn file(name: &str, data: &[u8]) -> Node {
        Node::File(name.to_owned(), data.to_vec())
    }

    fn dir(name: &str, children: Vec<Node>) -> Node {
        Node::Dir(name.to_owned(), children)
    }

    /// The tree most tests use: two top-level directories, one with a
    /// subdirectory, and a file at the root.
    fn sample_tree() -> Vec<Node> {
        vec![
            dir(
                "Maps",
                vec![
                    file("CTF-Face.unr", b"face map bytes"),
                    dir("Extra", vec![file("DM-Deck16][.unr", &[7u8; 3000])]),
                ],
            ),
            dir("Help", vec![file("ReadMe.txt", b"read me")]),
            file("Setup.exe", b"MZ"),
        ]
    }

    /// A directory record with both halves of its both-endian fields filled.
    fn record(name: &[u8], extent: u32, size: u32, flags: u8) -> Vec<u8> {
        let len = 33 + name.len() + (name.len() + 1) % 2;
        let mut r = vec![0u8; len];
        r[0] = u8::try_from(len).unwrap();
        r[2..6].copy_from_slice(&extent.to_le_bytes());
        r[6..10].copy_from_slice(&extent.to_be_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[14..18].copy_from_slice(&size.to_be_bytes());
        r[25] = flags;
        r[28..30].copy_from_slice(&1u16.to_le_bytes());
        r[30..32].copy_from_slice(&1u16.to_be_bytes());
        r[32] = u8::try_from(name.len()).unwrap();
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// A record name as the primary (upper case) or Joliet (UCS-2) tree
    /// writes it, with a `;1` version on files.
    fn encode_name(name: &str, joliet: bool, is_file: bool) -> Vec<u8> {
        let mut name = if joliet {
            name.to_owned()
        } else {
            name.to_ascii_uppercase()
        };
        if is_file {
            name.push_str(";1");
        }
        if joliet {
            name.encode_utf16().flat_map(u16::to_be_bytes).collect()
        } else {
            name.into_bytes()
        }
    }

    /// Builds an image block by block.
    struct Builder {
        image: Vec<u8>,
    }

    impl Builder {
        fn alloc(&mut self, blocks: usize) -> u32 {
            let at = self.image.len() / BLOCK_LEN;
            self.image.resize(self.image.len() + blocks * BLOCK_LEN, 0);
            u32::try_from(at).unwrap()
        }

        /// Lay out the directory holding `nodes` and everything under it,
        /// packing its records so none crosses a block. Returns its extent
        /// and size.
        fn directory(&mut self, nodes: &[Node], parent: Option<u32>, joliet: bool) -> (u32, u32) {
            let names: Vec<Vec<u8>> = nodes
                .iter()
                .map(|node| match node {
                    Node::File(name, _) => encode_name(name, joliet, true),
                    Node::Dir(name, _) => encode_name(name, joliet, false),
                })
                .collect();
            let lens = [&[0u8][..], &[1u8][..]]
                .into_iter()
                .chain(names.iter().map(Vec::as_slice))
                .map(|name| record(name, 0, 0, 0).len());
            let mut blocks = 1;
            let mut used = 0;
            for len in lens {
                if used + len > BLOCK_LEN {
                    blocks += 1;
                    used = 0;
                }
                used += len;
            }
            let extent = self.alloc(blocks);
            let size = u32::try_from(blocks * BLOCK_LEN).unwrap();
            let parent = parent.unwrap_or(extent);

            let mut records = vec![
                record(&[0], extent, size, FLAG_DIRECTORY),
                record(&[1], parent, BLOCK_LEN as u32, FLAG_DIRECTORY),
            ];
            for (node, name) in nodes.iter().zip(&names) {
                records.push(match node {
                    Node::File(_, data) => {
                        let at = self.alloc(data.len().div_ceil(BLOCK_LEN));
                        let start = at as usize * BLOCK_LEN;
                        self.image[start..start + data.len()].copy_from_slice(data);
                        record(name, at, u32::try_from(data.len()).unwrap(), 0)
                    }
                    Node::Dir(_, children) => {
                        let (at, len) = self.directory(children, Some(extent), joliet);
                        record(name, at, len, FLAG_DIRECTORY)
                    }
                });
            }

            let mut pos = extent as usize * BLOCK_LEN;
            let mut block_end = pos + BLOCK_LEN;
            for r in records {
                if pos + r.len() > block_end {
                    pos = block_end;
                    block_end += BLOCK_LEN;
                }
                self.image[pos..pos + r.len()].copy_from_slice(&r);
                pos += r.len();
            }
            (extent, size)
        }
    }

    /// A volume descriptor of `kind` whose root directory is `root`.
    fn descriptor(kind: u8, root: Option<(u32, u32)>, escape: Option<&[u8]>) -> Vec<u8> {
        let mut d = vec![0u8; BLOCK_LEN];
        d[0] = kind;
        d[1..6].copy_from_slice(b"CD001");
        d[6] = 1;
        if let Some(escape) = escape {
            d[88..88 + escape.len()].copy_from_slice(escape);
        }
        if let Some((extent, size)) = root {
            d[128..130].copy_from_slice(&2048u16.to_le_bytes());
            d[130..132].copy_from_slice(&2048u16.to_be_bytes());
            d[156..190].copy_from_slice(&record(&[0], extent, size, FLAG_DIRECTORY));
        }
        d
    }

    /// An image of `tree` with a primary descriptor and, when `joliet`, a
    /// Joliet descriptor over a second copy of the tree.
    fn build_image(tree: &[Node], joliet: bool) -> Vec<u8> {
        let mut b = Builder {
            image: vec![0u8; 20 * BLOCK_LEN],
        };
        let primary = b.directory(tree, None, false);
        let mut descriptors = vec![descriptor(1, Some(primary), None)];
        if joliet {
            let root = b.directory(tree, None, true);
            descriptors.push(descriptor(2, Some(root), Some(b"%/E")));
        }
        descriptors.push(descriptor(255, None, None));
        for (i, d) in descriptors.iter().enumerate() {
            let at = (16 + i) * BLOCK_LEN;
            b.image[at..at + BLOCK_LEN].copy_from_slice(d);
        }
        b.image
    }

    /// Overwrite the flags and extent of the record named `name` (as encoded
    /// in the image) at every place it occurs.
    fn patch_record(image: &mut [u8], name: &[u8], extent: Option<u32>, flags: Option<u8>) {
        let mut needle = vec![u8::try_from(name.len()).unwrap()];
        needle.extend_from_slice(name);
        let hits: Vec<usize> = image
            .windows(needle.len())
            .enumerate()
            .filter(|(_, w)| *w == needle.as_slice())
            .map(|(i, _)| i - 32)
            .collect();
        assert!(!hits.is_empty(), "no record named {name:?}");
        for start in hits {
            if let Some(extent) = extent {
                image[start + 2..start + 6].copy_from_slice(&extent.to_le_bytes());
            }
            if let Some(flags) = flags {
                image[start + 25] = flags;
            }
        }
    }

    fn write_image(tmp: &TempDir, image: &[u8]) -> PathBuf {
        let path = tmp.path().join("image.iso");
        fs::write(&path, image).unwrap();
        path
    }

    fn open(image: &[u8]) -> (TempDir, Result<IsoImage, IsoError>) {
        let tmp = TempDir::new().unwrap();
        let path = write_image(&tmp, image);
        let result = IsoImage::open(&path);
        (tmp, result)
    }

    fn paths(iso: &IsoImage) -> Vec<(&str, u64)> {
        iso.entries().iter().map(|e| (e.path(), e.size())).collect()
    }

    #[test]
    fn lists_files_of_the_primary_tree_without_versions() {
        let (_tmp, iso) = open(&build_image(&sample_tree(), false));
        assert_eq!(
            paths(&iso.unwrap()),
            [
                ("MAPS/CTF-FACE.UNR", 14),
                ("MAPS/EXTRA/DM-DECK16][.UNR", 3000),
                ("HELP/README.TXT", 7),
                ("SETUP.EXE", 2),
            ]
        );
    }

    #[test]
    fn prefers_the_joliet_tree_and_its_real_case_names() {
        let (_tmp, iso) = open(&build_image(&sample_tree(), true));
        assert_eq!(
            paths(&iso.unwrap()),
            [
                ("Maps/CTF-Face.unr", 14),
                ("Maps/Extra/DM-Deck16][.unr", 3000),
                ("Help/ReadMe.txt", 7),
                ("Setup.exe", 2),
            ]
        );
    }

    #[test]
    fn strips_a_trailing_dot_from_a_primary_file_name() {
        let (_tmp, iso) = open(&build_image(&[file("Readme.", b"x")], false));
        assert_eq!(paths(&iso.unwrap()), [("README", 1)]);
    }

    #[test]
    fn reads_a_directory_that_spans_several_blocks() {
        let many: Vec<Node> = (0..100u8)
            .map(|i| file(&format!("File{i:03}.txt"), &[i]))
            .collect();
        let (_tmp, iso) = open(&build_image(&[dir("Many", many)], true));
        let iso = iso.unwrap();
        assert_eq!(iso.entries().len(), 100);
        assert_eq!(iso.entries()[99].path(), "Many/File099.txt");

        let tmp = TempDir::new().unwrap();
        let mut iso = iso;
        iso.extract(&["many"], tmp.path(), |_, _| {}).unwrap();
        assert_eq!(fs::read(tmp.path().join("Many/File042.txt")).unwrap(), [42]);
    }

    #[test]
    fn extracts_selected_directories_byte_for_byte() {
        let (tmp, iso) = open(&build_image(&sample_tree(), true));
        let mut iso = iso.unwrap();
        let dest = tmp.path().join("out");
        let mut calls = Vec::new();
        let summary = iso
            .extract(&["MAPS"], &dest, |done, total| calls.push((done, total)))
            .unwrap();

        assert_eq!(
            summary,
            ExtractSummary {
                files: 2,
                bytes: 3014
            }
        );
        assert_eq!(
            fs::read(dest.join("Maps/CTF-Face.unr")).unwrap(),
            b"face map bytes"
        );
        assert_eq!(
            fs::read(dest.join("Maps/Extra/DM-Deck16][.unr")).unwrap(),
            [7u8; 3000]
        );
        assert_eq!(calls.first(), Some(&(0, 3014)));
        assert_eq!(calls.last(), Some(&(3014, 3014)));
    }

    #[test]
    fn directories_not_selected_are_not_written() {
        let (tmp, iso) = open(&build_image(&sample_tree(), false));
        let dest = tmp.path().join("out");
        let summary = iso
            .unwrap()
            .extract(&["help", "Textures"], &dest, |_, _| {})
            .unwrap();

        assert_eq!(summary, ExtractSummary { files: 1, bytes: 7 });
        assert_eq!(fs::read(dest.join("HELP/README.TXT")).unwrap(), b"read me");
        assert!(!dest.join("MAPS").exists());
        assert!(!dest.join("SETUP.EXE").exists());
    }

    #[test]
    fn rejects_a_parent_directory_name() {
        let tree = [dir("..", vec![file("Evil.txt", b"x")])];
        let (_tmp, iso) = open(&build_image(&tree, false));
        assert!(matches!(iso, Err(IsoError::UnsafeName { entry }) if entry == ".."));
    }

    #[test]
    fn rejects_names_with_separators_or_control_characters() {
        for bad in ["a\\b", "c:x", "new\nline"] {
            let (_tmp, iso) = open(&build_image(&[dir(bad, vec![])], true));
            assert!(
                matches!(iso, Err(IsoError::UnsafeName { .. })),
                "should reject {bad:?}"
            );
        }
    }

    #[test]
    fn rejects_an_extent_past_the_end_of_the_image() {
        let mut image = build_image(&sample_tree(), false);
        patch_record(&mut image, b"README.TXT;1", Some(100_000), None);
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::ExtentOutOfRange { entry }) if entry == "HELP/README.TXT"
        ));
    }

    #[test]
    fn rejects_a_directory_that_loops_back_to_an_ancestor() {
        let mut image = build_image(&sample_tree(), false);
        // Point MAPS/EXTRA at MAPS itself.
        let maps = image
            .windows(5)
            .position(|w| w == b"\x04MAPS")
            .map(|at| u32::from_le_bytes(image[at - 30..at - 26].try_into().unwrap()))
            .unwrap();
        patch_record(&mut image, b"EXTRA", Some(maps), None);
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::Malformed { entry, reason })
                if entry == "MAPS/EXTRA" && reason.contains("points back")
        ));
    }

    #[test]
    fn rejects_a_multi_extent_file() {
        let mut image = build_image(&sample_tree(), false);
        patch_record(&mut image, b"SETUP.EXE;1", None, Some(FLAG_MULTI_EXTENT));
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::Unsupported { entry, .. }) if entry == "SETUP.EXE"
        ));
    }

    #[test]
    fn rejects_a_file_that_is_not_an_iso_image() {
        let (_tmp, iso) = open(&vec![0u8; 40 * BLOCK_LEN]);
        assert!(matches!(iso, Err(IsoError::NotIso { .. })));
        let (_tmp, iso) = open(b"MZ not a disc");
        assert!(matches!(iso, Err(IsoError::NotIso { .. })));
    }

    #[test]
    #[ignore = "needs the UT GOTY CD image; set UT99_ISO to its path"]
    fn reads_the_real_goty_cd_image() {
        let path = PathBuf::from(std::env::var_os("UT99_ISO").expect("UT99_ISO is not set"));
        let mut iso = IsoImage::open(&path).unwrap();
        let entries = iso.entries();
        assert!(entries.iter().any(|e| e.path() == "System/BotPack.u"));
        assert!(entries.iter().any(|e| e.path() == "Maps/CTF-Face.unr.uz"));
        assert!(entries.iter().filter(|e| e.is_under("Maps")).count() >= 80);

        let help: Vec<IsoEntry> = entries
            .iter()
            .filter(|e| e.is_under("Help"))
            .cloned()
            .collect();
        let help_bytes: u64 = help.iter().map(|e| e.size()).sum();
        let help_files = help.len() as u64;

        let tmp = TempDir::new().unwrap();
        let summary = iso.extract(&["help"], tmp.path(), |_, _| {}).unwrap();
        assert_eq!(
            summary,
            ExtractSummary {
                files: help_files,
                bytes: help_bytes
            }
        );
        let on_disk: u64 = help
            .iter()
            .map(|e| fs::metadata(tmp.path().join(e.path())).unwrap().len())
            .sum();
        assert_eq!(on_disk, help_bytes);
    }
}
