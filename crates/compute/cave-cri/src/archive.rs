// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The archive of a layer, with a limit for what stands before an entry.
//!
//! The header of an entry has 512 bytes. What does not fit into it comes in
//! headers of its own before the entry: a long name, a long link name (the
//! types `L` and `K`) and PAX records (`x`). `tar` 0.4 reads each of them
//! whole into memory. The regions of a sparse file (`S`) it keeps as well,
//! and they go on over any number of blocks. How large all this is stands in
//! the archive, and `tar` has no limit for it.
//!
//! Here each may have [`MAX_HEADER_BYTES`]. The archive is not looked at a
//! second time for that, which could see something else in it than `tar`
//! does: what `tar` reads on its way from one entry to the next is counted.

use std::cell::Cell;
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;

/// What a long name, a long link name, PAX records and the map of a sparse
/// file may have each. This is the limit of Go's archive/tar, with which
/// containerd reads layers (`maxSpecialFileSize` in
/// src/archive/tar/format.go, go1.27.5), and of libarchive.
pub(crate) const MAX_HEADER_BYTES: u64 = 1024 * 1024;

/// Every header begins with a block of this size, the first block of its
/// entry.
const BLOCK_BYTES: u64 = 512;
/// Where in this block the type of the entry stands.
const TYPE_FLAG: u64 = 156;

/// An archive whose entries are read with the limit.
pub(crate) struct LayerArchive<R: Read> {
    /// How entries are unpacked is said here. They are those of
    /// [`Self::entries`].
    pub(crate) tar: tar::Archive<Counted<R>>,
    header: Rc<Cell<Option<Header>>>,
}

impl<R: Read> LayerArchive<R> {
    pub(crate) fn new(inner: R) -> Self {
        let header = Rc::new(Cell::new(None));
        let reader = Counted {
            inner,
            position: 0,
            header: header.clone(),
        };
        Self {
            tar: tar::Archive::new(reader),
            header,
        }
    }

    /// The entries, one after the other. As with [`tar::Archive::entries`],
    /// one has to be done with before the next.
    pub(crate) fn entries(&mut self) -> io::Result<Entries<'_, R>> {
        Ok(Entries {
            entries: self.tar.entries_with_seek()?,
            header: &self.header,
        })
    }

    /// What the archive is read from, right after what `tar` has read.
    pub(crate) fn into_inner(self) -> R {
        self.tar.into_inner().inner
    }
}

/// See [`LayerArchive::entries`].
pub(crate) struct Entries<'a, R: Read> {
    entries: tar::Entries<'a, Counted<R>>,
    header: &'a Cell<Option<Header>>,
}

impl<'a, R: Read> Iterator for Entries<'a, R> {
    type Item = io::Result<tar::Entry<'a, Counted<R>>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.header.set(Some(Header::default()));
        let next = self.entries.next();
        self.header.set(None);
        // Global records (`g`) are an entry of their own, which `tar` reads
        // whole when it is asked for its records.
        match next {
            Some(Ok(entry)) if has_records_inside(&entry) && entry.size() > MAX_HEADER_BYTES => {
                Some(Err(too_large(b'g')))
            }
            next => next,
        }
    }
}

/// Whether `entry` is not one that has records but consists of them.
fn has_records_inside<R: Read>(entry: &tar::Entry<'_, R>) -> bool {
    let kind = entry.header().entry_type();
    kind.is_pax_global_extensions() || kind.is_pax_local_extensions()
}

/// What `tar` has read of a header so far.
#[derive(Debug, Default, Clone, Copy)]
struct Header {
    bytes: u64,
    type_flag: u8,
}

impl Header {
    /// The same header with `more` of it.
    fn and(self, more: &[u8]) -> io::Result<Self> {
        let type_flag = TYPE_FLAG
            .checked_sub(self.bytes)
            .and_then(|at| more.get(usize::try_from(at).ok()?))
            .unwrap_or(&self.type_flag);
        let header = Self {
            bytes: self.bytes + more.len() as u64,
            type_flag: *type_flag,
        };
        if header.bytes > BLOCK_BYTES + MAX_HEADER_BYTES {
            return Err(too_large(header.type_flag));
        }
        Ok(header)
    }
}

fn too_large(type_flag: u8) -> io::Error {
    let what = match type_flag {
        b'L' => "the long name of an entry has",
        b'K' => "the long link name of an entry has",
        b'S' => "the map of a sparse file has",
        _ => "the PAX records of an entry have",
    };
    io::Error::other(format!("{what} more than {MAX_HEADER_BYTES} bytes"))
}

/// What `tar` reads an archive from.
///
/// [`tar::Archive::entries_with_seek`] asks for two things: `read` for
/// headers and for the content of an entry, if somebody wants to have it, and
/// `seek` for what nobody has read of an entry and for the bytes that fill
/// its last block. Before every header there is a `seek`, also one for no
/// bytes at all. So what is read after it, while the next entry is looked
/// for, is one header.
pub(crate) struct Counted<R> {
    inner: R,
    position: u64,
    /// `None` while an entry is being read.
    header: Rc<Cell<Option<Header>>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position += n as u64;
        if let Some(header) = self.header.get() {
            self.header.set(Some(header.and(&buf[..n])?));
        }
        Ok(n)
    }
}

impl<R: Read> Seek for Counted<R> {
    /// Go on to the next header. A layer is only read forwards, and all of it
    /// belongs to its digest.
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let ahead = match to {
            SeekFrom::Current(ahead) => u64::try_from(ahead).ok(),
            _ => None,
        };
        let ahead = ahead.ok_or_else(|| io::Error::other("a layer is only read forwards"))?;
        let passed = io::copy(&mut self.inner.by_ref().take(ahead), &mut io::sink())?;
        self.position += passed;
        if passed < ahead {
            // This is what `tar` says when it does it itself.
            return Err(io::Error::other("unexpected EOF during skip"));
        }
        self.header
            .set(self.header.get().map(|_| Header::default()));
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::EntryType;

    fn header(name: &str, kind: EntryType, size: u64) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_entry_type(kind);
        header.set_mode(0o644);
        header.set_size(size);
        header.set_cksum();
        header
    }

    /// Files of several sizes; the last one has a long name and records.
    fn archive() -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, size) in [("empty", 0), ("small", 10), ("block", 512), ("large", 9000)] {
            let content = vec![name.as_bytes()[0]; size];
            let header = header(name, EntryType::Regular, size as u64);
            tar.append(&header, &content[..]).unwrap();
        }
        let records = [("comment", &b"nothing"[..])];
        tar.append_pax_extensions(records).unwrap();
        let mut last = header("short", EntryType::Regular, 3);
        tar.append_data(&mut last, "n".repeat(200), &b"end"[..])
            .unwrap();
        tar.into_inner().unwrap()
    }

    /// What there is to see of `entries` up to the first error, if `wanted`
    /// bytes of the content of each are read.
    fn seen<'a, R: Read + 'a>(
        entries: impl Iterator<Item = io::Result<tar::Entry<'a, R>>>,
        wanted: u64,
    ) -> Vec<String> {
        let look = |entry: io::Result<tar::Entry<'a, R>>| -> io::Result<String> {
            let mut entry = entry?;
            let mut content = Vec::new();
            entry.by_ref().take(wanted).read_to_end(&mut content)?;
            let records = entry.pax_extensions()?.map(|records| records.count());
            let (name, size) = (entry.path()?, entry.size());
            Ok(format!("{name:?} {size} {content:?} {records:?}"))
        };
        entries
            .map(|entry| look(entry).unwrap_or_else(|e| e.to_string()))
            .collect()
    }

    /// Reads `source` in pieces of `piece` bytes and keeps what it has read.
    struct InPieces<R> {
        source: R,
        piece: usize,
        read: Vec<u8>,
    }

    impl<R: Read> Read for InPieces<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let piece = buf.len().min(self.piece);
            let n = self.source.read(&mut buf[..piece])?;
            self.read.extend_from_slice(&buf[..n]);
            Ok(n)
        }
    }

    fn in_pieces<R: Read>(source: R, piece: usize) -> LayerArchive<InPieces<R>> {
        LayerArchive::new(InPieces {
            source,
            piece,
            read: vec![],
        })
    }

    /// Wherever an archive breaks off and however much of an entry somebody
    /// reads, the limit changes nothing of what `tar` says.
    #[test]
    fn the_entries_are_those_of_tar() {
        let whole = archive();
        for wanted in [0, 5, u64::MAX] {
            for end in (0..=whole.len()).rev().step_by(37).chain([0]) {
                let part = &whole[..end];
                let mut plain = tar::Archive::new(part);
                let expected = seen(plain.entries().unwrap(), wanted);
                let mut limited = LayerArchive::new(part);
                let found = seen(limited.entries().unwrap(), wanted);
                assert_eq!(found, expected, "{end} bytes, {wanted} of each entry");
            }
        }
    }

    /// The digest of a layer is taken from what is read here. So nothing may
    /// be left out, also of what nobody wants to have.
    #[test]
    fn every_byte_is_read_once() {
        let whole = archive();
        for piece in [1, 100, 1 << 20] {
            let mut archive = in_pieces(&whole[..], piece);
            assert_eq!(seen(archive.entries().unwrap(), 5).len(), 5);
            let mut rest = archive.into_inner();
            io::copy(&mut rest, &mut io::sink()).unwrap();
            assert!(rest.read == whole, "in pieces of {piece}");
        }
    }

    /// A header that never ends is read up to the limit and has its name in
    /// the error, in whatever pieces it comes.
    #[test]
    fn no_header_is_read_beyond_the_limit() {
        let mut sparse = header("f", EntryType::GNUSparse, 0);
        sparse.as_gnu_mut().unwrap().set_is_extended(true);
        sparse.set_cksum();
        let mut block = tar::GnuExtSparseHeader::new();
        block.set_is_extended(true);
        let map = block.as_bytes().repeat(3 * MAX_HEADER_BYTES as usize / 512);

        let endless = |kind| header("f", kind, 1 << 40);
        for (header, what) in [
            (endless(EntryType::GNULongName), "the long name of"),
            (endless(EntryType::GNULongLink), "the long link name of"),
            (endless(EntryType::XHeader), "the PAX records of"),
            (endless(EntryType::XGlobalHeader), "the PAX records of"),
            (sparse, "the map of a sparse file"),
        ] {
            for piece in [1, 157, 1 << 20] {
                let source = header.as_bytes().chain(&map[..]).chain(io::repeat(b'x'));
                let mut archive = in_pieces(source, piece);
                let why = archive.entries().unwrap().next().unwrap().err().unwrap();
                assert!(why.to_string().starts_with(what), "{why}");
                let read = archive.into_inner().read.len() as u64;
                assert!(read <= 3 * MAX_HEADER_BYTES, "{what}: {read}");
            }
        }
    }
}
