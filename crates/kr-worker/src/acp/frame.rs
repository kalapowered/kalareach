//! One line of the agent's output at a time, with a bound.
//!
//! The agent writes one JSON object to a line. A line is read to its newline whatever its length,
//! because the next line starts after it, but only a line of at most [`MAX_LINE_BYTES`] is kept
//! whole. For a longer one the first [`PREFIX_BYTES`] bytes are kept and the rest is read and
//! thrown away, so one large message costs the worker at most the bound's memory and does not stop
//! the agent's next line from being read.

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// The most bytes a line may have, newline not counted: the host's frame bound.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// The bytes kept of a line over [`MAX_LINE_BYTES`].
pub const PREFIX_BYTES: usize = 256;

/// What the next line of the agent's output is.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// A line of at most [`MAX_LINE_BYTES`], newline not included.
    Frame(Vec<u8>),
    /// A longer line: its first [`PREFIX_BYTES`] bytes. The rest was read and dropped.
    Oversized(Vec<u8>),
    /// The agent's output ended. A last line with no newline after it is not a frame.
    End,
}

/// Reads the lines of the agent's output.
#[derive(Debug)]
pub struct LineReader<R> {
    reader: R,
    /// The start of the line being read.
    kept: Vec<u8>,
    /// The bytes of the line being read, kept or not.
    total: usize,
}

impl<R: AsyncBufRead + Unpin> LineReader<R> {
    /// Reads lines from `reader`.
    pub const fn new(reader: R) -> Self {
        Self {
            reader,
            kept: Vec::new(),
            total: 0,
        }
    }

    /// Reads the next line.
    ///
    /// Cancel safe: the part of a line read so far stays in the reader, so a call that is dropped
    /// loses no byte and the next call goes on with the same line.
    ///
    /// # Errors
    ///
    /// Returns the error of the underlying read.
    pub async fn next(&mut self) -> std::io::Result<Line> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(Line::End);
            }
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let body = &chunk[..newline.unwrap_or(chunk.len())];
            self.total = self.total.saturating_add(body.len());
            let room = if self.total > MAX_LINE_BYTES {
                PREFIX_BYTES.saturating_sub(self.kept.len())
            } else {
                usize::MAX
            };
            if self.kept.len() < MAX_LINE_BYTES {
                self.kept.extend_from_slice(
                    &body[..body.len().min(room).min(MAX_LINE_BYTES - self.kept.len())],
                );
            }
            let used = newline.map_or(chunk.len(), |at| at + 1);
            self.reader.consume(used);
            if newline.is_some() {
                let total = std::mem::take(&mut self.total);
                let mut kept = std::mem::take(&mut self.kept);
                if total <= MAX_LINE_BYTES {
                    return Ok(Line::Frame(kept));
                }
                kept.truncate(PREFIX_BYTES);
                return Ok(Line::Oversized(kept));
            }
        }
    }
}
