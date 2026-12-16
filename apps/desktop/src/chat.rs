//! Strict, bounded projection of the untrusted chat stream.
use serde::Deserialize;
use std::io::{BufRead, Read};

const MAX_LINE: usize = 16_384;
const MAX_TEXT: usize = 8_192;
const MAX_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Status,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Status => "status",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFrame {
    v: u64,
    session: String,
    seq: u64,
    role: String,
    text: String,
}

#[derive(Debug)]
pub struct Frame {
    pub seq: u64,
    pub role: Role,
    pub text: String,
}

impl Frame {
    pub fn digest(&self) -> String {
        let hash = self
            .text
            .as_bytes()
            .iter()
            .fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
            });
        format!("{hash:016x}")
    }
}

#[derive(Default)]
pub struct Decoder {
    session: Option<String>,
    seq: u64,
}

impl Decoder {
    fn decode(&mut self, line: &[u8]) -> Result<Frame, &'static str> {
        if line.trim_ascii_start().first() != Some(&b'{') {
            return Err("invalid frame");
        }
        let wire: WireFrame = serde_json::from_slice(line).map_err(|_| "invalid frame")?;
        let role = match wire.role.as_str() {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "status" => Role::Status,
            _ => return Err("invalid frame"),
        };
        if wire.v != 1
            || wire.seq == 0
            || wire.seq > MAX_INTEGER
            || wire.session.is_empty()
            || wire.session.len() > 64
            || !wire
                .session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || wire.text.is_empty()
            || wire.text.len() > MAX_TEXT
            || (role == Role::Status
                && !matches!(wire.text.as_str(), "completed" | "failed" | "interrupted"))
            || self
                .session
                .as_ref()
                .is_some_and(|session| session != &wire.session)
            || wire.seq <= self.seq
        {
            return Err("invalid frame");
        }
        self.session.get_or_insert(wire.session);
        self.seq = wire.seq;
        Ok(Frame {
            seq: wire.seq,
            role,
            text: wire.text,
        })
    }
}

/// The extra byte detects an overlong line without buffering unbounded input.
/// A malformed stream terminates rather than resynchronizes.
pub fn read_frame<R: BufRead>(
    reader: &mut R,
    decoder: &mut Decoder,
) -> Result<Option<Frame>, &'static str> {
    let mut line = Vec::new();
    reader
        .take((MAX_LINE + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| "input error")?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.len() > MAX_LINE {
        return Err("line too long");
    }
    decoder.decode(&line).map(Some)
}

#[cfg(feature = "gui")]
pub fn stdin_reader(sender: async_channel::Sender<Result<Option<Frame>, &'static str>>) {
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut decoder = Decoder::default();
    loop {
        let result = read_frame(&mut reader, &mut decoder);
        let done = !matches!(result, Ok(Some(_)));
        if sender.send_blocking(result).is_err() || done {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn decode(s: &str) -> Result<Frame, &'static str> {
        Decoder::default().decode(s.as_bytes())
    }

    #[test]
    fn schema_is_strict_and_integer_safe() {
        let good = r#"{"v":1,"session":"a-Z_9","seq":9007199254740991,"role":"assistant","text":"привет"}"#;
        assert!(decode(good).is_ok());
        for bad in [
            good.replace("9007199254740991", "9007199254740992"),
            good.replace("9007199254740991", "1.0"),
            good.replace("\"v\":1", "\"v\":1.0"),
            good.replace("\"v\":1", "\"v\":1,\"v\":1"),
            good.replace("\"v\":1", "\"v\":1,\"extra\":0"),
            good.replace("\"text\":\"привет\"", "\"text\":\"привет\",\"text\":\"x\""),
            good.replace("9007199254740991", "0"),
            good.replace("9007199254740991", "-1"),
            good.replace("a-Z_9", "не"),
            good.replace("a-Z_9", &"a".repeat(65)),
            good.replace("assistant", "tool"),
            good.replace("assistant", "status"),
            good.replace("привет", ""),
        ] {
            assert!(decode(&bad).is_err(), "{bad}");
        }
        assert!(
            decode(r#"{"v":1,"session":"x","seq":1,"role":"status","text":"completed"}"#).is_ok()
        );
    }

    #[test]
    fn rejects_non_object_frames_and_non_string_roles() {
        for bad in [
            r#"[1,"alpha",1,"user","synthetic"]"#,
            r#" [1,"alpha",1,"user","synthetic"]"#,
            r#"{"v":1,"session":"alpha","seq":1,"role":{"user":null},"text":"synthetic"}"#,
            r#"{"v":1,"session":"alpha","seq":1,"role":1,"text":"synthetic"}"#,
            r#"{"v":1,"session":"alpha","seq":1,"role":null,"text":"synthetic"}"#,
            "\u{000b}{\"v\":1,\"session\":\"alpha\",\"seq\":1,\"role\":\"user\",\"text\":\"x\"}",
            r#"{"v":1,"session":"alpha","seq":1,"role":"user","role":"assistant","text":"x"}"#,
        ] {
            let mut reader = BufReader::with_capacity(1, Cursor::new(format!("{bad}\n")));
            assert!(
                read_frame(&mut reader, &mut Decoder::default()).is_err(),
                "{bad}"
            );
        }
        assert!(
            decode(" \t\r{\"v\":1,\"session\":\"a\",\"seq\":1,\"role\":\"user\",\"text\":\"x\"}")
                .is_ok()
        );
    }

    #[test]
    fn stream_pins_session_and_rejects_replay_but_allows_gaps() {
        let mut d = Decoder::default();
        let frame = |session: &str, seq| {
            format!(r#"{{"v":1,"session":"{session}","seq":{seq},"role":"user","text":"x"}}"#)
        };
        assert!(d.decode(frame("a", 1).as_bytes()).is_ok());
        assert!(d.decode(frame("b", 2).as_bytes()).is_err());
        assert!(d.decode(frame("a", 1).as_bytes()).is_err());
        assert!(d.decode(frame("a", 3).as_bytes()).is_ok());
    }

    #[test]
    fn bounded_lines_text_and_utf8() {
        let input = vec![b'x'; MAX_LINE + 1];
        let mut r = BufReader::with_capacity(3, Cursor::new(input));
        assert!(read_frame(&mut r, &mut Decoder::default()).is_err());
        let frame = |text: String| {
            format!(r#"{{"v":1,"session":"a","seq":1,"role":"user","text":"{text}"}}"#)
        };
        assert!(decode(&frame("я".repeat(4096))).is_ok());
        assert!(decode(&frame("я".repeat(4097))).is_err());
        let mut r = Cursor::new(vec![0xff, b'\n']);
        assert!(read_frame(&mut r, &mut Decoder::default()).is_err());
        let valid = frame("ok".into());
        let exact = format!("{valid}{}\n", " ".repeat(MAX_LINE - valid.len()));
        assert!(read_frame(&mut Cursor::new(exact), &mut Decoder::default()).is_ok());
        let oversized = format!("{valid}{}\n", " ".repeat(MAX_LINE + 1 - valid.len()));
        assert!(read_frame(&mut Cursor::new(oversized), &mut Decoder::default()).is_err());
    }

    #[test]
    fn bounded_reader_handles_fragments_eof_and_no_smuggling() {
        let valid = r#"{"v":1,"session":"a","seq":1,"role":"user","text":"x"}"#;
        let next = r#"{"v":1,"session":"a","seq":2,"role":"assistant","text":"я"}"#;
        let exact = format!("{valid}{}\n{next}", " ".repeat(MAX_LINE - valid.len()));
        let mut reader = BufReader::with_capacity(1, Cursor::new(exact));
        let mut decoder = Decoder::default();
        assert_eq!(
            read_frame(&mut reader, &mut decoder).unwrap().unwrap().seq,
            1
        );
        assert_eq!(
            read_frame(&mut reader, &mut decoder).unwrap().unwrap().seq,
            2
        );
        assert!(read_frame(&mut reader, &mut decoder).unwrap().is_none());

        let mut long = Cursor::new(vec![b'x'; MAX_LINE * 100]);
        assert!(read_frame(&mut long, &mut Decoder::default()).is_err());
        assert_eq!(long.position(), (MAX_LINE + 1) as u64);

        let mut smuggled = BufReader::with_capacity(1, Cursor::new(format!("{valid}{next}\n")));
        assert!(read_frame(&mut smuggled, &mut Decoder::default()).is_err());
        let mut bad_utf8 = BufReader::with_capacity(
            1,
            Cursor::new(
                b"{\"v\":1,\"session\":\"a\",\"seq\":1,\"role\":\"user\",\"text\":\"\xff\"}\n",
            ),
        );
        assert!(read_frame(&mut bad_utf8, &mut Decoder::default()).is_err());
    }

    #[test]
    fn fnv_digest_uses_utf8() {
        let frame =
            decode(r#"{"v":1,"session":"a","seq":1,"role":"user","text":"hello"}"#).unwrap();
        assert_eq!(frame.digest(), "a430d84680aabd0b");
        assert_eq!(frame.seq, 1);
        assert_eq!(frame.role.name(), "user");
    }
}
