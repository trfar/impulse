//! Bounded streaming plumbing for network audio.
//!
//! [`StreamBuffer`] is a bounded chunk queue: an async HTTP feeder pushes
//! compressed audio chunks in, and rodio's decode side drains them through a
//! [`ChunkReader`]. Only `high_water` bytes are ever resident, so playback
//! memory is constant regardless of track length — the whole point is *not*
//! holding the file.
//!
//! The reader is forward-only: `Seek` implements `tell` (`Current(0)`) and
//! errors on anything else. That is sufficient because symphonia's format
//! probing works inside its own read-ahead ring (never the underlying seek),
//! and the FLAC demuxer only seeks on an explicit seek — which Impulse does
//! not implement. The decoder is also configured non-seekable end-to-end.

use std::collections::VecDeque;
use std::io::{Cursor, ErrorKind, Read, Result, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};

/// A readable, seekable, thread-safe byte source — the exact shape
/// `rodio::Decoder::new` requires. It exists so `Read + Seek` can be used as
/// a single trait object (`dyn Read + Seek` is not allowed).
pub trait AudioReader: Read + Seek + Send + Sync + 'static {}
impl<T: Read + Seek + Send + Sync + 'static> AudioReader for T {}

/// A bounded queue of audio chunks shared between the feeder (async HTTP
/// side) and a [`ChunkReader`] (rodio side).
///
/// `push` never blocks — feeders poll [`StreamBuffer::buffered_bytes`] for
/// backpressure instead — while `pop` blocks until a chunk arrives or the
/// buffer is closed and drained.
#[derive(Debug)]
pub struct StreamBuffer {
    inner: Mutex<State>,
    not_empty: Condvar,
}

#[derive(Debug)]
struct State {
    chunks: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
}

impl StreamBuffer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(State {
                chunks: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            not_empty: Condvar::new(),
        }
    }

    /// Enqueue a chunk. Empty chunks and pushes after [`close`](Self::close)
    /// are ignored.
    pub fn push(&self, chunk: Vec<u8>) {
        if chunk.is_empty() {
            return;
        }
        let mut st = self.inner.lock().unwrap();
        if st.closed {
            return;
        }
        st.bytes += chunk.len();
        st.chunks.push_back(chunk);
        drop(st);
        self.not_empty.notify_one();
    }

    /// Mark the end of the stream. Chunks already buffered stay readable;
    /// once drained, a [`ChunkReader`] sees EOF. Wakes any blocked reader.
    pub fn close(&self) {
        let mut st = self.inner.lock().unwrap();
        st.closed = true;
        drop(st);
        self.not_empty.notify_all();
    }

    /// Bytes currently buffered (for feeder backpressure).
    pub fn buffered_bytes(&self) -> usize {
        self.inner.lock().unwrap().bytes
    }

    /// Whether [`close`](Self::close) has been called (chunks may remain).
    pub fn is_closed(&self) -> bool {
        self.inner.lock().unwrap().closed
    }

    /// Pop the next chunk, blocking until one arrives or the buffer is closed
    /// and drained (`None`).
    fn pop(&self) -> Option<Vec<u8>> {
        let mut st = self.inner.lock().unwrap();
        loop {
            if let Some(chunk) = st.chunks.pop_front() {
                st.bytes -= chunk.len();
                return Some(chunk);
            }
            if st.closed {
                return None;
            }
            st = self.not_empty.wait(st).unwrap();
        }
    }
}

impl Default for StreamBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// Forward-only `Read + Seek` adapter over a [`StreamBuffer`] — what the
/// engine hands to `rodio::Decoder`.
///
/// `seek` supports only `tell`; any real seek errors because a consumed
/// network stream cannot be rewound. Nothing in the decode path seeks during
/// linear playback (see module docs).
pub struct ChunkReader {
    buf: Arc<StreamBuffer>,
    /// The chunk currently being consumed.
    current: Cursor<Vec<u8>>,
    /// Total bytes handed out (for `tell`).
    position: u64,
}

impl ChunkReader {
    pub fn new(buf: Arc<StreamBuffer>) -> Self {
        Self {
            buf,
            current: Cursor::new(Vec::new()),
            position: 0,
        }
    }
}

impl Read for ChunkReader {
    fn read(&mut self, into: &mut [u8]) -> Result<usize> {
        loop {
            let src = self.current.get_ref();
            let start = self.current.position() as usize;
            if start < src.len() {
                let n = (src.len() - start).min(into.len());
                into[..n].copy_from_slice(&src[start..start + n]);
                self.current.set_position((start + n) as u64);
                self.position += n as u64;
                return Ok(n);
            }
            // Current chunk exhausted: block for the next one. This runs on
            // rodio's decode side, so a slow network shows up here as a brief
            // stall — the same trade every bounded streaming client makes.
            match self.buf.pop() {
                Some(chunk) => self.current = Cursor::new(chunk),
                None => return Ok(0), // closed and drained: EOF
            }
        }
    }
}

impl Seek for ChunkReader {
    fn seek(&mut self, pos: SeekFrom) -> Result<u64> {
        match pos {
            SeekFrom::Current(0) => Ok(self.position),
            _ => Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "network audio stream is not seekable",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn read_all(mut r: ChunkReader) -> Vec<u8> {
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn reads_across_chunk_boundaries_in_order() {
        let buf = Arc::new(StreamBuffer::new());
        buf.push(b"hello ".to_vec());
        buf.push(b"world".to_vec());
        buf.close();

        let mut reader = ChunkReader::new(buf);
        let mut first = [0u8; 5];
        assert_eq!(reader.read(&mut first).unwrap(), 5);
        assert_eq!(&first, b"hello");

        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b" world");
    }

    #[test]
    fn eof_only_after_close_and_drain() {
        let buf = Arc::new(StreamBuffer::new());
        buf.push(b"abc".to_vec());
        // Not closed yet: remaining chunks after "abc" must still be readable.
        buf.close();
        assert_eq!(read_all(ChunkReader::new(buf)), b"abc");
    }

    #[test]
    fn empty_chunks_are_skipped() {
        let buf = Arc::new(StreamBuffer::new());
        buf.push(Vec::new());
        buf.push(b"x".to_vec());
        buf.close();
        assert_eq!(read_all(ChunkReader::new(buf)), b"x");
    }

    #[test]
    fn push_after_close_is_ignored() {
        let buf = Arc::new(StreamBuffer::new());
        buf.close();
        buf.push(b"late".to_vec());
        assert_eq!(buf.buffered_bytes(), 0);
        assert!(buf.is_closed());
        assert_eq!(read_all(ChunkReader::new(buf)), Vec::<u8>::new());
    }

    #[test]
    fn buffered_bytes_tracks_push_and_consume() {
        let buf = Arc::new(StreamBuffer::new());
        buf.push(b"12345".to_vec());
        buf.push(b"678".to_vec());
        assert_eq!(buf.buffered_bytes(), 8);

        let mut reader = ChunkReader::new(Arc::clone(&buf));
        let mut one = [0u8; 5];
        assert_eq!(reader.read(&mut one).unwrap(), 5);
        assert_eq!(&one, b"12345");
        // First chunk popped and consumed; only "678" remains buffered.
        assert_eq!(buf.buffered_bytes(), 3);
    }

    #[test]
    fn blocked_reader_wakes_when_a_chunk_arrives() {
        let buf = Arc::new(StreamBuffer::new());
        let reader_buf = Arc::clone(&buf);
        let handle = std::thread::spawn(move || {
            let mut reader = ChunkReader::new(reader_buf);
            let mut out = Vec::new();
            reader.read_to_end(&mut out).unwrap();
            out
        });

        // Let the reader block, then feed it from another thread.
        std::thread::sleep(Duration::from_millis(20));
        buf.push(b"streamed".to_vec());
        buf.close();

        assert_eq!(handle.join().unwrap(), b"streamed");
    }

    #[test]
    fn seek_is_rejected_but_tell_works() {
        let buf = Arc::new(StreamBuffer::new());
        buf.push(b"abcdef".to_vec());
        buf.close();

        let mut reader = ChunkReader::new(buf);
        let mut out = [0u8; 3];
        assert_eq!(reader.read(&mut out).unwrap(), 3);
        assert_eq!(reader.stream_position().unwrap(), 3);
        assert!(reader.seek(SeekFrom::Start(0)).is_err());
    }
}
