//! Minimal, zero-dependency Server-Sent Events (SSE) parser.
//!
//! Buffers raw bytes until newline boundaries before decoding UTF-8 so that
//! multi-byte characters split across TCP chunks never turn into replacement
//! characters.

/// One decoded SSE event relevant to OpenAI-compatible streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseEvent {
    /// A JSON payload line (or multi-line `data:` joined by `\n`).
    Data(String),
    /// The terminal `data: [DONE]` sentinel.
    Done,
}

/// Incremental byte-oriented SSE frame parser.
#[derive(Clone, Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseParser {
    /// Creates an empty parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw bytes from the HTTP response body and returns any completed events.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop(); // drop '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut events);
        }
        events
    }

    /// Flushes any remaining buffered line or pending `data:` fields at stream EOF.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let mut line = std::mem::take(&mut self.buf);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut events);
        }
        self.flush_event(&mut events);
        events
    }

    fn process_line(&mut self, raw: &[u8], events: &mut Vec<SseEvent>) {
        if raw.is_empty() {
            self.flush_event(events);
            return;
        }
        let line = String::from_utf8_lossy(raw);
        if line.starts_with(':') {
            return;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(value.to_owned());
        }
        // Other fields (event:, id:, retry:) are ignored for OpenAI chat streams.
    }

    fn flush_event(&mut self, events: &mut Vec<SseEvent>) {
        if self.data_lines.is_empty() {
            return;
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        if joined == "[DONE]" {
            events.push(SseEvent::Done);
        } else {
            events.push(SseEvent::Data(joined));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_utf8_across_chunks() {
        let full = "data: {\"text\":\"你好世界\"}\n\n";
        let bytes = full.as_bytes();
        // Split right inside a 3-byte UTF-8 Chinese character.
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        for byte in bytes {
            events.extend(parser.push(std::slice::from_ref(byte)));
        }
        events.extend(parser.finish());
        assert_eq!(
            events,
            vec![SseEvent::Data("{\"text\":\"你好世界\"}".into())]
        );
    }

    #[test]
    fn handles_crlf_comments_multiline_data_and_done() {
        let mut parser = SseParser::new();
        let stream = ": keep-alive\r\n\
                      \r\n\
                      event: message\r\n\
                      data: line1\r\n\
                      data:line2\r\n\
                      \r\n\
                      data: [DONE]\r\n\
                      \r\n";
        let mut events = parser.push(stream.as_bytes());
        events.extend(parser.finish());
        assert_eq!(
            events,
            vec![SseEvent::Data("line1\nline2".into()), SseEvent::Done]
        );
    }

    #[test]
    fn flushes_event_without_trailing_newline() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: {\"ok\":true}").is_empty());
        assert_eq!(
            parser.finish(),
            vec![SseEvent::Data("{\"ok\":true}".into())]
        );
    }
}
