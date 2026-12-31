//! git's pkt-line format (gitprotocol-common(5)): lists of text lines and
//! documents, each ended by the packet `0000`.

use std::io::{Read, Write};
use std::str;

use crate::util::{Error, Result};

/// The most bytes git accepts in one packet.
const MAX_PKT_DATA: usize = 65516;
/// One packet of git's pkt-line format.
enum Packet {
    /// Its content.
    Data(Vec<u8>),
    /// The packet `0000`, which ends a list.
    Flush,
    /// git has closed its end.
    Eof,
}

/// Reads what git sends.
pub struct PacketReader<R: Read> {
    /// This program's standard input; bytes in the tests.
    pub input: R,
}

impl<R: Read> PacketReader<R> {
    /// The next packet.
    fn packet(&mut self) -> Result<Packet> {
        let mut head = Vec::with_capacity(4);
        self.input.by_ref().take(4).read_to_end(&mut head)?;
        if head.is_empty() {
            return Ok(Packet::Eof);
        }
        if head.len() < 4 {
            return Err(Error::new("truncated pkt-line header".into()));
        }
        let n =
            usize::from_str_radix(str::from_utf8(&head).map_err(|_err| Error::new("bad pkt-line header".into()))?, 16)
                .map_err(|_err| Error::new("bad pkt-line header".into()))?;
        if n == 0 {
            return Ok(Packet::Flush);
        }
        if n < 4 {
            return Err(Error::new(format!("bad pkt-line length {n}")));
        }
        let mut data = vec![0_u8; n - 4];
        self.input.read_exact(&mut data).map_err(|_err| Error::new("truncated pkt-line".into()))?;
        Ok(Packet::Data(data))
    }

    /// Text packets up to the next flush; None at the end of input.
    pub fn text_list(&mut self) -> Result<Option<Vec<String>>> {
        let mut out = Vec::new();
        loop {
            match self.packet()? {
                Packet::Eof => {
                    return if out.is_empty() { Ok(None) } else { Err(Error::new("unexpected end of input".into())) };
                }
                Packet::Flush => return Ok(Some(out)),
                // A file name need not be UTF-8; the name is used for messages
                // and attribute and index lookups, never to open the file.
                Packet::Data(line) => {
                    // exactly the line's own LF: a name may end in one
                    let text = line.strip_suffix(b"\n").unwrap_or(&line);
                    out.push(String::from_utf8_lossy(text).into_owned());
                }
            }
        }
    }

    /// The document that follows, up to the next flush.
    pub fn content(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match self.packet()? {
                Packet::Eof => return Err(Error::new("unexpected end of input".into())),
                Packet::Flush => return Ok(out),
                Packet::Data(bytes) => out.extend_from_slice(&bytes),
            }
        }
    }
}

/// Writes what git reads.
pub struct PacketWriter<W: Write> {
    /// What standard output was at the start; bytes in the tests.
    pub output: W,
}

impl<W: Write> PacketWriter<W> {
    /// One packet per line, each with its LF.
    pub fn text(&mut self, lines: &[String]) -> Result<()> {
        for line in lines {
            let data = format!("{line}\n");
            write!(self.output, "{:04x}", data.len() + 4)?;
            self.output.write_all(data.as_bytes())?;
        }
        Ok(())
    }
    /// The packet that ends a list.
    pub fn end_list(&mut self) -> Result<()> {
        self.output.write_all(b"0000")?;
        Ok(())
    }
    /// A document, in packets as large as git takes, and the flush after it.
    pub fn content(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(MAX_PKT_DATA) {
            write!(self.output, "{:04x}", chunk.len() + 4)?;
            self.output.write_all(chunk)?;
        }
        self.end_list()
    }
    /// Hand everything written so far to git, which waits for it.
    pub fn done(&mut self) -> Result<()> {
        self.output.flush()?;
        Ok(())
    }
}
