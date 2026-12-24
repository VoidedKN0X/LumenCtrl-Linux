// SPDX-License-Identifier: GPL-3.0-only
//! Password protection for the library export (data/ProtectedFile.kt), the same format as on Android
//! so files move both ways.
//!
//! File: "CTRL-PW1\n", a 16-byte salt, the PBKDF2 round count (4 bytes) and a 4-byte nonce prefix,
//! then the content in chunks of up to 1 MiB, each [4-byte length][AES-256-GCM ciphertext and tag]
//! (numbers big-endian). A chunk's nonce is the prefix plus its number, and its associated data is its
//! number plus whether it's the last chunk, so chunks can't be reordered, dropped, swapped between
//! files or cut off without it being noticed. The key comes from the password with
//! PBKDF2-HMAC-SHA256 (600,000 rounds). Without the password nobody can open the file, LumenCtrl
//! included.

use std::io::{self, Read, Write};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;

const MAGIC: &[u8; 9] = b"CTRL-PW1\n";
pub const ROUNDS: u32 = 600_000;
const CHUNK: usize = 1 << 20;
/// Added to the name of a protected file.
pub const EXTENSION: &str = ".enc";
pub const MIN_PASSWORD: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    WrongPassword,
    /// Changed, cut off, or not made by this format.
    Damaged,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Problem::WrongPassword => "wrong password",
            Problem::Damaged => "damaged or incomplete",
        })
    }
}

impl std::error::Error for Problem {}

fn err(p: Problem) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, p)
}

/// The [Problem] inside an error from [Opening], if that's what it is.
pub fn problem_of(e: &io::Error) -> Option<Problem> {
    e.get_ref().and_then(|x| x.downcast_ref::<Problem>()).copied()
}

pub fn is_protected(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

fn cipher(password: &str, salt: &[u8], rounds: u32) -> Aes256Gcm {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), salt, rounds, &mut key);
    let c = Aes256Gcm::new_from_slice(&key).expect("32 bytes");
    key.fill(0);
    c
}

fn nonce(prefix: &[u8; 4], index: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(prefix);
    n[4..].copy_from_slice(&index.to_be_bytes());
    n
}

fn aad(index: u64, last: bool) -> [u8; 9] {
    let mut a = [0u8; 9];
    a[..8].copy_from_slice(&index.to_be_bytes());
    a[8] = last as u8;
    a
}

/// Seals everything written to it in chunks. [Sealing::finish] writes the last one; a file without
/// it doesn't open.
pub struct Sealing<W: Write> {
    out: W,
    cipher: Aes256Gcm,
    prefix: [u8; 4],
    buf: Vec<u8>,
    index: u64,
}

impl<W: Write> Sealing<W> {
    pub fn new(out: W, password: &str) -> io::Result<Self> {
        Self::with_rounds(out, password, ROUNDS)
    }

    fn with_rounds(mut out: W, password: &str, rounds: u32) -> io::Result<Self> {
        let (mut salt, mut prefix) = ([0u8; 16], [0u8; 4]);
        rand::rngs::OsRng.fill_bytes(&mut salt);
        rand::rngs::OsRng.fill_bytes(&mut prefix);
        out.write_all(MAGIC)?;
        out.write_all(&salt)?;
        out.write_all(&rounds.to_be_bytes())?;
        out.write_all(&prefix)?;
        Ok(Sealing { out, cipher: cipher(password, &salt, rounds), prefix, buf: Vec::with_capacity(CHUNK), index: 0 })
    }

    fn seal(&mut self, last: bool) -> io::Result<()> {
        let n = nonce(&self.prefix, self.index);
        let n = Nonce::try_from(&n[..]).expect("12 bytes");
        let ct = self.cipher.encrypt(&n, Payload { msg: &self.buf, aad: &aad(self.index, last) }).map_err(|_| io::Error::other("encryption failed"))?;
        self.out.write_all(&(ct.len() as u32).to_be_bytes())?;
        self.out.write_all(&ct)?;
        self.index += 1;
        self.buf.clear();
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.seal(true)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W: Write> Write for Sealing<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.buf.len() == CHUNK {
            self.seal(false)?;
        }
        let n = b.len().min(CHUNK - self.buf.len());
        self.buf.extend_from_slice(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        // (Only whole chunks go out; the rest waits for [Sealing::finish].)
        self.out.flush()
    }
}

/// Opens a protected file chunk by chunk, refusing anything changed, reordered or cut off. The
/// first chunk is opened at once, so a wrong password is known right away.
pub struct Opening<R: Read> {
    input: R,
    cipher: Aes256Gcm,
    prefix: [u8; 4],
    chunk: Vec<u8>,
    pos: usize,
    index: u64,
    ended: bool,
    failed: Option<Problem>,
}

/// A file that ends too early is damaged; other errors stay what they are.
fn cut(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::UnexpectedEof { err(Problem::Damaged) } else { e }
}

impl<R: Read> Opening<R> {
    pub fn new(mut input: R, password: &str) -> io::Result<Self> {
        let mut head = [0u8; 9 + 16 + 4 + 4];
        input.read_exact(&mut head).map_err(cut)?;
        if !is_protected(&head) {
            return Err(err(Problem::Damaged));
        }
        let rounds = u32::from_be_bytes(head[25..29].try_into().expect("4 bytes"));
        if !(1_000..=10_000_000).contains(&rounds) {
            return Err(err(Problem::Damaged));
        }
        let prefix = head[29..33].try_into().expect("4 bytes");
        let mut o = Opening { input, cipher: cipher(password, &head[9..25], rounds), prefix, chunk: vec![], pos: 0, index: 0, ended: false, failed: None };
        o.next()?;
        Ok(o)
    }

    /// Opens the next chunk; false after the last one.
    fn next(&mut self) -> io::Result<bool> {
        if let Some(p) = self.failed {
            return Err(err(p));
        }
        if self.ended {
            return Ok(false);
        }
        let r = self.open_chunk();
        if let Err(e) = &r {
            // Stays failed: nothing after a bad chunk is ever handed out.
            self.failed = Some(problem_of(e).unwrap_or(Problem::Damaged));
        }
        r.map(|()| true)
    }

    fn open_chunk(&mut self) -> io::Result<()> {
        let mut len = [0u8; 4];
        self.input.read_exact(&mut len).map_err(cut)?;
        let len = u32::from_be_bytes(len) as usize;
        if !(16..=CHUNK + 16).contains(&len) {
            return Err(err(Problem::Damaged));
        }
        let mut ct = vec![0u8; len];
        self.input.read_exact(&mut ct).map_err(cut)?;
        let n = nonce(&self.prefix, self.index);
        let n = Nonce::try_from(&n[..]).expect("12 bytes");
        let open = |last: bool| self.cipher.decrypt(&n, Payload { msg: &ct, aad: &aad(self.index, last) }).ok();
        // Only the last chunk says so in its associated data.
        let (plain, last) = match open(false) {
            Some(p) => (p, false),
            None => match open(true) {
                Some(p) => (p, true),
                None => return Err(err(if self.index == 0 { Problem::WrongPassword } else { Problem::Damaged })),
            },
        };
        self.chunk = plain;
        self.pos = 0;
        self.index += 1;
        self.ended = last;
        Ok(())
    }
}

impl<R: Read> Read for Opening<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.chunk.len() {
            if !self.next()? {
                return Ok(0);
            }
        }
        let n = b.len().min(self.chunk.len() - self.pos);
        b[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal(plain: &[u8], pw: &str) -> Vec<u8> {
        let mut s = Sealing::with_rounds(vec![], pw, 1_000).unwrap();
        s.write_all(plain).unwrap();
        s.finish().unwrap()
    }
    fn open(file: &[u8], pw: &str) -> Result<Vec<u8>, Problem> {
        let mut out = vec![];
        match Opening::new(file, pw).and_then(|mut o| o.read_to_end(&mut out)) {
            Ok(_) => Ok(out),
            Err(e) => Err(problem_of(&e).expect("a Problem")),
        }
    }

    #[test]
    fn round_trips_at_every_size() {
        for n in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 5] {
            let plain: Vec<u8> = (0..n).map(|i| (i * 31 % 251) as u8).collect();
            assert_eq!(open(&seal(&plain, "long enough"), "long enough").unwrap(), plain, "{n} bytes");
        }
    }

    #[test]
    fn says_what_is_wrong() {
        let file = seal(&vec![7u8; CHUNK + 100], "long enough");
        assert_eq!(open(&file, "long enougH"), Err(Problem::WrongPassword));
        // Cut off anywhere, also exactly between two chunks.
        let between = 33 + 4 + CHUNK + 16;
        for n in [5, 20, 33, 40, between, file.len() - 1] {
            let r = open(&file[..n], "long enough");
            assert!(r.is_err(), "cut at {n}");
        }
        assert_eq!(open(&file[..between], "long enough"), Err(Problem::Damaged));
        let mut bad = file.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(open(&bad, "long enough"), Err(Problem::Damaged));
        // Chunks can't change places.
        let three = seal(&vec![7u8; 2 * CHUNK + 1], "long enough");
        let (a, b) = (33, 33 + 4 + CHUNK + 16);
        let mut swapped = three[..33].to_vec();
        swapped.extend_from_slice(&three[b..b + 4 + CHUNK + 16]);
        swapped.extend_from_slice(&three[a..b]);
        swapped.extend_from_slice(&three[b + 4 + CHUNK + 16..]);
        assert!(open(&swapped, "long enough").is_err());
    }

    /// Made with another implementation (Python's cryptography) from the format's description, with
    /// the full number of rounds and a password that isn't ASCII.
    #[test]
    fn opens_a_file_made_elsewhere() {
        let file = hex::decode(include_str!("testdata/protected.hex").trim()).unwrap();
        assert_eq!(open(&file, "pässwörd-ß1").unwrap(), b"Trail photos");
    }
}
