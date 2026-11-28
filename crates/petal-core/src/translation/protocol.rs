use std::io::{self, Read, Write};

/// Maximum UTF-8 payload in a single version 1 frame.
pub const MAX_TRANSLATION_BYTES: usize = 8_192;
const HEADER_BYTES: usize = 16;
const MAGIC: [u8; 3] = [b'P', b'T', 1];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Ready = 1,
    Translate = 2,
    Result = 3,
    Error = 4,
}

pub(super) struct Frame {
    pub kind: Kind,
    pub id: u64,
    // Serializes a bounded frame across threads without transferring heap ownership.
    len: usize,
    payload: [u8; MAX_TRANSLATION_BYTES],
}

impl Frame {
    pub(super) fn new(kind: Kind, id: u64, text: &str) -> io::Result<Self> {
        let mut frame = Self {
            kind,
            id,
            len: text.len(),
            payload: [0; MAX_TRANSLATION_BYTES],
        };
        let dst = frame
            .payload
            .get_mut(..frame.len)
            .ok_or_else(invalid_frame)?;
        dst.copy_from_slice(text.as_bytes());
        Ok(frame)
    }

    pub(super) fn text(&self) -> io::Result<&str> {
        std::str::from_utf8(&self.payload[..self.len]).map_err(|_| invalid_frame())
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let mut header = [0; HEADER_BYTES];
        if input.read(&mut header[..1])? == 0 {
            return Ok(None);
        }
        input.read_exact(&mut header[1..])?;
        if header[..3] != MAGIC {
            return Err(invalid_frame());
        }
        let kind = match header[3] {
            1 => Kind::Ready,
            2 => Kind::Translate,
            3 => Kind::Result,
            4 => Kind::Error,
            _ => return Err(invalid_frame()),
        };
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let id = u64::from_le_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);
        let mut frame = Self {
            kind,
            id,
            len,
            payload: [0; MAX_TRANSLATION_BYTES],
        };
        input.read_exact(frame.payload.get_mut(..len).ok_or_else(invalid_frame)?)?;
        frame.text()?;
        Ok(Some(frame))
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        let len = u32::try_from(self.len).map_err(|_| invalid_frame())?;
        let mut header = [0; HEADER_BYTES];
        header[..3].copy_from_slice(&MAGIC);
        header[3] = self.kind as u8;
        header[4..8].copy_from_slice(&len.to_le_bytes());
        header[8..].copy_from_slice(&self.id.to_le_bytes());
        output.write_all(&header)?;
        output.write_all(&self.payload[..self.len])?;
        output.flush()
    }
}

fn invalid_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid translation protocol frame",
    )
}
