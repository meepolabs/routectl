//! Reads the event stream of a provider's reply. The one place that names the
//! library behind it, so every lane sees the same events and the same two
//! ways a stream can fail.

use std::error::Error as StdError;
use std::str::Utf8Error;

use bytes::Bytes;
use futures::{Stream, StreamExt, future};
use sse_stream::SseByteStream;

/// The name of an event that states none.
const DEFAULT_EVENT: &str = "message";

/// The most bytes one character has.
const LONGEST_CHARACTER: usize = 4;

/// One event that carried data, which may be empty.
pub struct Event {
    /// Not read by the gemini lane, whose events have no names.
    #[cfg_attr(
        not(any(
            feature = "openai-compat",
            feature = "anthropic-api",
            feature = "openai-responses"
        )),
        allow(dead_code)
    )]
    pub event: String,
    pub data: String,
}

/// Why no further event can be read. A client may read the text.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The bytes stopped arriving.
    #[error("{0}")]
    Stopped(String),
    /// The bytes are not valid UTF-8.
    #[error("{0}")]
    Unreadable(String),
}

/// The events of `bytes`, and at most one error, which is the last item. An
/// event is read once its blank line has arrived. Bytes that are not UTF-8
/// end the stream wherever they are, after the events before them.
pub fn events<S, E>(bytes: S) -> impl Stream<Item = Result<Event, ReadError>>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: StdError,
{
    SseByteStream::new(checked(bytes)).filter_map(|read| {
        future::ready(match read {
            Ok(block) => block.data.map(|data| {
                Ok(Event {
                    event: block
                        .event
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| DEFAULT_EVENT.to_owned()),
                    data,
                })
            }),
            Err(error) => Some(Err(error.into())),
        })
    })
}

impl From<sse_stream::Error> for ReadError {
    fn from(error: sse_stream::Error) -> Self {
        match error {
            sse_stream::Error::Body(e) => match e.downcast::<Self>() {
                Ok(read) => *read,
                Err(other) => Self::Stopped(other.to_string()),
            },
            other => Self::Unreadable(other.to_string()),
        }
    }
}

/// `bytes` up to the first that is not UTF-8. The library drops a line whose
/// field name it does not know, and takes an end inside a character for a
/// clean one, so neither may reach it unchecked.
fn checked<S, E>(bytes: S) -> impl Stream<Item = Result<Bytes, ReadError>>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: StdError,
{
    async_stream::stream! {
        let mut check = Utf8Check::default();
        futures::pin_mut!(bytes);
        while let Some(read) = bytes.next().await {
            let chunk = match read {
                Ok(chunk) => chunk,
                Err(e) => {
                    yield Err(ReadError::Stopped(format!("Transport error: {e}")));
                    return;
                }
            };
            if let Err((valid, e)) = check.push(&chunk) {
                yield Ok(chunk.slice(..valid));
                yield Err(ReadError::Unreadable(format!("UTF8 error: {e}")));
                return;
            }
            yield Ok(chunk);
        }
        if let Err(e) = std::str::from_utf8(&check.unfinished) {
            yield Err(ReadError::Stopped(format!("UTF8 error: {e}")));
        }
    }
}

/// Checks bytes as UTF-8 across chunks.
#[derive(Default)]
struct Utf8Check {
    /// The start of a character whose rest has not arrived.
    unfinished: Vec<u8>,
}

impl Utf8Check {
    /// Check the next `chunk`. An error comes with the length of the chunk
    /// before the bad character, and counts from that character.
    fn push(&mut self, chunk: &[u8]) -> Result<(), (usize, Utf8Error)> {
        let rest = self.finish_character(chunk).map_err(|e| (0, e))?;
        let Err(e) = std::str::from_utf8(rest) else {
            return Ok(());
        };
        let from_character = &rest[e.valid_up_to()..];
        if e.error_len().is_none() {
            self.unfinished.extend_from_slice(from_character);
            return Ok(());
        }
        let valid = chunk.len() - from_character.len();
        std::str::from_utf8(from_character).map_err(|e| (valid, e))?;
        Ok(())
    }

    /// Finish the held character with the start of `chunk` and return what
    /// follows it.
    fn finish_character<'a>(&mut self, chunk: &'a [u8]) -> Result<&'a [u8], Utf8Error> {
        let held = self.unfinished.len();
        if held == 0 {
            return Ok(chunk);
        }
        let taken = chunk.len().min(LONGEST_CHARACTER - held);
        self.unfinished.extend_from_slice(&chunk[..taken]);
        let end = match std::str::from_utf8(&self.unfinished) {
            Ok(text) => text.chars().next().map_or(0, char::len_utf8),
            Err(e) if e.valid_up_to() > 0 => e.valid_up_to(),
            Err(e) if e.error_len().is_some() => return Err(e),
            Err(_) => return Ok(&[]),
        };
        self.unfinished.clear();
        Ok(&chunk[end - held..])
    }
}

#[cfg(test)]
#[path = "event_stream_tests.rs"]
mod tests;
