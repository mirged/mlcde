//! A minimal blocking D-Bus client (issue #24): enough to own a name on the
//! session bus, answer method calls and send signals. No dependency: the
//! marshalling below covers the D-Bus wire format for the types mlcde uses,
//! and can skip any other value.
//!
//! Spec: <https://dbus.freedesktop.org/doc/dbus-specification.html>.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;
/// Message flag: the sender doesn't want a reply.
pub const NO_REPLY_EXPECTED: u8 = 1;

const MAX_MESSAGE: usize = 128 * 1024 * 1024;

// ----------------------------------------------------------------------
// Marshalling

/// Builds a message body (or header), little-endian.
#[derive(Default, Clone)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    fn pad(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }
    pub fn byte(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.pad(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    #[allow(dead_code)] // used by the tests
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.u32(v as u32)
    }
    #[allow(dead_code)] // used by the tests
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u32(v as u32)
    }
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        self
    }
    pub fn sig(&mut self, s: &str) -> &mut Self {
        self.buf.push(s.len() as u8);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        self
    }
    /// An array whose elements align to `align`; `f` writes the elements.
    pub fn array(&mut self, align: usize, f: impl FnOnce(&mut Writer)) -> &mut Self {
        self.u32(0);
        let len_at = self.buf.len() - 4;
        self.pad(align);
        let start = self.buf.len();
        f(self);
        let len = (self.buf.len() - start) as u32;
        self.buf[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
        self
    }
    pub fn str_array(&mut self, items: &[&str]) -> &mut Self {
        self.array(4, |w| {
            for s in items {
                w.str(s);
            }
        })
    }
    pub fn struct_start(&mut self) -> &mut Self {
        self.pad(8);
        self
    }
}

/// Reads a message body. Alignment counts from the start of the body, which
/// is 8-aligned in the message.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    be: bool,
}

type R<T> = Result<T, String>;

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8], be: bool) -> Reader<'a> {
        Reader { buf, pos: 0, be }
    }
    fn align(&mut self, n: usize) -> R<()> {
        let p = self.pos.next_multiple_of(n);
        if p > self.buf.len() {
            return Err("truncated".into());
        }
        self.pos = p;
        Ok(())
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let s = self.buf.get(self.pos..self.pos + n).ok_or("truncated")?;
        self.pos += n;
        Ok(s)
    }
    pub fn byte(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> R<u32> {
        self.align(4)?;
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(if self.be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }
    pub fn i32(&mut self) -> R<i32> {
        Ok(self.u32()? as i32)
    }
    pub fn str(&mut self) -> R<String> {
        let n = self.u32()? as usize;
        let s = self.take(n + 1)?;
        Ok(String::from_utf8_lossy(&s[..n]).into_owned())
    }
    pub fn sig(&mut self) -> R<String> {
        let n = self.byte()? as usize;
        let s = self.take(n + 1)?;
        Ok(String::from_utf8_lossy(&s[..n]).into_owned())
    }
    pub fn str_array(&mut self) -> R<Vec<String>> {
        let n = self.u32()? as usize;
        self.align(4)?;
        let end = self.pos + n;
        let mut out = vec![];
        while self.pos < end {
            out.push(self.str()?);
        }
        Ok(out)
    }
    /// Reads `a{sv}`, calling `f(key, reader-at-the-variant's-value, its signature)`
    /// for each entry; `f` returns whether it consumed the value (else it is skipped).
    pub fn dict_sv(&mut self, mut f: impl FnMut(&str, &mut Reader<'a>, &str) -> R<bool>) -> R<()> {
        let n = self.u32()? as usize;
        self.align(8)?;
        let end = self.pos + n;
        while self.pos < end {
            self.align(8)?;
            let key = self.str()?;
            let sig = self.sig()?;
            if !f(&key, self, &sig)? {
                self.skip(&sig)?;
            }
        }
        Ok(())
    }
    /// Skips one complete value of each type in `sig`.
    pub fn skip(&mut self, sig: &str) -> R<()> {
        let mut rest = sig;
        while !rest.is_empty() {
            let (one, tail) = split_type(rest)?;
            self.skip_one(one)?;
            rest = tail;
        }
        Ok(())
    }
    fn skip_one(&mut self, t: &str) -> R<()> {
        match t.as_bytes()[0] {
            b'y' => {
                self.take(1)?;
            }
            b'n' | b'q' => {
                self.align(2)?;
                self.take(2)?;
            }
            b'b' | b'i' | b'u' | b'h' => {
                self.u32()?;
            }
            b'x' | b't' | b'd' => {
                self.align(8)?;
                self.take(8)?;
            }
            b's' | b'o' => {
                self.str()?;
            }
            b'g' => {
                self.sig()?;
            }
            b'v' => {
                let s = self.sig()?;
                self.skip(&s)?;
            }
            b'a' => {
                let n = self.u32()? as usize;
                self.align(align_of(&t[1..]))?;
                self.take(n)?;
            }
            b'(' | b'{' => {
                self.align(8)?;
                self.skip(&t[1..t.len() - 1])?;
            }
            c => return Err(format!("unknown type '{}'", c as char)),
        }
        Ok(())
    }
}

fn align_of(t: &str) -> usize {
    match t.as_bytes().first() {
        Some(b'n' | b'q') => 2,
        Some(b'x' | b't' | b'd' | b'(' | b'{') => 8,
        Some(b'y' | b'g' | b'v') => 1,
        _ => 4,
    }
}

/// Splits the first complete type off a signature.
fn split_type(sig: &str) -> R<(&str, &str)> {
    let b = sig.as_bytes();
    let mut i = 0;
    while b.get(i) == Some(&b'a') {
        i += 1;
    }
    let end = match b.get(i) {
        None => return Err("bad signature".into()),
        Some(b'(' | b'{') => {
            let mut depth = 0;
            let mut j = i;
            loop {
                match b.get(j) {
                    Some(b'(' | b'{') => depth += 1,
                    Some(b')' | b'}') => {
                        depth -= 1;
                        if depth == 0 {
                            break j + 1;
                        }
                    }
                    Some(_) => {}
                    None => return Err("bad signature".into()),
                }
                j += 1;
            }
        }
        Some(_) => i + 1,
    };
    Ok(sig.split_at(end))
}

// ----------------------------------------------------------------------
// Messages

#[derive(Debug, Default, Clone)]
pub struct Message {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub error_name: String,
    pub reply_serial: u32,
    pub destination: String,
    pub sender: String,
    pub signature: String,
    pub body: Vec<u8>,
    pub big_endian: bool,
}

impl Message {
    pub fn body(&self) -> Reader<'_> {
        Reader::new(&self.body, self.big_endian)
    }

    /// Serialises the message with `serial`.
    pub fn encode(&self, serial: u32) -> Vec<u8> {
        let mut h = Writer::default();
        h.byte(b'l').byte(self.kind).byte(self.flags).byte(1).u32(self.body.len() as u32).u32(serial);
        h.array(8, |w| {
            let mut field = |code: u8, sig: &str, f: &dyn Fn(&mut Writer)| {
                w.struct_start();
                w.byte(code).sig(sig);
                f(w);
            };
            if !self.path.is_empty() {
                field(1, "o", &|w| {
                    w.str(&self.path);
                });
            }
            if !self.interface.is_empty() {
                field(2, "s", &|w| {
                    w.str(&self.interface);
                });
            }
            if !self.member.is_empty() {
                field(3, "s", &|w| {
                    w.str(&self.member);
                });
            }
            if !self.error_name.is_empty() {
                field(4, "s", &|w| {
                    w.str(&self.error_name);
                });
            }
            if self.reply_serial != 0 {
                field(5, "u", &|w| {
                    w.u32(self.reply_serial);
                });
            }
            if !self.destination.is_empty() {
                field(6, "s", &|w| {
                    w.str(&self.destination);
                });
            }
            if !self.signature.is_empty() {
                field(8, "g", &|w| {
                    w.sig(&self.signature);
                });
            }
        });
        h.pad(8);
        h.buf.extend_from_slice(&self.body);
        h.buf
    }

    /// Parses one message from the start of `buf`; returns it and its length,
    /// or None if `buf` doesn't hold a whole message yet.
    pub fn decode(buf: &[u8]) -> R<Option<(Message, usize)>> {
        if buf.len() < 16 {
            return Ok(None);
        }
        let be = match buf[0] {
            b'l' => false,
            b'B' => true,
            c => return Err(format!("bad endianness byte {c}")),
        };
        let rd = |b: &[u8]| {
            let a: [u8; 4] = b.try_into().unwrap();
            if be { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
        };
        let body_len = rd(&buf[4..8]) as usize;
        let fields_len = rd(&buf[12..16]) as usize;
        let header_end = (16 + fields_len).next_multiple_of(8);
        let total = header_end + body_len;
        if total > MAX_MESSAGE {
            return Err("message too large".into());
        }
        if buf.len() < total {
            return Ok(None);
        }
        let mut m = Message {
            kind: buf[1],
            flags: buf[2],
            serial: rd(&buf[8..12]),
            big_endian: be,
            body: buf[header_end..total].to_vec(),
            ..Default::default()
        };
        // header fields: a(yv), starting at offset 12 (aligned in the message)
        let mut r = Reader { buf: &buf[..16 + fields_len], pos: 16, be };
        while r.pos < 16 + fields_len {
            r.align(8)?;
            let code = r.byte()?;
            let sig = r.sig()?;
            match (code, sig.as_str()) {
                (1, "o") => m.path = r.str()?,
                (2, "s") => m.interface = r.str()?,
                (3, "s") => m.member = r.str()?,
                (4, "s") => m.error_name = r.str()?,
                (5, "u") => m.reply_serial = r.u32()?,
                (6, "s") => m.destination = r.str()?,
                (7, "s") => m.sender = r.str()?,
                (8, "g") => m.signature = r.sig()?,
                _ => r.skip(&sig)?,
            }
        }
        Ok(Some((m, total)))
    }

    pub fn method_return(call: &Message, signature: &str, body: Writer) -> Message {
        Message {
            kind: METHOD_RETURN,
            flags: NO_REPLY_EXPECTED,
            reply_serial: call.serial,
            destination: call.sender.clone(),
            signature: signature.into(),
            body: body.buf,
            ..Default::default()
        }
    }

    pub fn error(call: &Message, name: &str, text: &str) -> Message {
        let mut w = Writer::default();
        w.str(text);
        Message {
            kind: ERROR,
            flags: NO_REPLY_EXPECTED,
            reply_serial: call.serial,
            destination: call.sender.clone(),
            error_name: name.into(),
            signature: "s".into(),
            body: w.buf,
            ..Default::default()
        }
    }

    pub fn signal(path: &str, interface: &str, member: &str, signature: &str, body: Writer) -> Message {
        Message {
            kind: SIGNAL,
            flags: NO_REPLY_EXPECTED,
            path: path.into(),
            interface: interface.into(),
            member: member.into(),
            signature: signature.into(),
            body: body.buf,
            ..Default::default()
        }
    }

    pub fn call(dest: &str, path: &str, interface: &str, member: &str, signature: &str, body: Writer) -> Message {
        Message {
            kind: METHOD_CALL,
            destination: dest.into(),
            path: path.into(),
            interface: interface.into(),
            member: member.into(),
            signature: signature.into(),
            body: body.buf,
            ..Default::default()
        }
    }
}

// ----------------------------------------------------------------------
// Connection

/// The session bus socket from `DBUS_SESSION_BUS_ADDRESS` (unix:path= or
/// unix:abstract=, the first that works).
fn connect_address(addr: &str) -> R<UnixStream> {
    let mut errors = vec![];
    for a in addr.split(';').filter(|a| !a.is_empty()) {
        let Some(params) = a.strip_prefix("unix:") else {
            errors.push(format!("{a}: only unix: addresses are supported"));
            continue;
        };
        for kv in params.split(',') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            let v = unescape(v);
            let r = match k {
                "path" => UnixStream::connect(&v),
                "abstract" => {
                    use std::os::linux::net::SocketAddrExt;
                    std::os::unix::net::SocketAddr::from_abstract_name(v.as_bytes())
                        .and_then(|sa| UnixStream::connect_addr(&sa))
                }
                _ => continue,
            };
            match r {
                Ok(s) => return Ok(s),
                Err(e) => errors.push(format!("{v}: {e}")),
            }
        }
    }
    Err(if errors.is_empty() { format!("no usable address in {addr:?}") } else { errors.join("; ") })
}

fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = v.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(h);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The reading half of a connection, used by its own thread.
pub struct Conn {
    reader: BufReader<UnixStream>,
    buf: Vec<u8>,
    pub writer: Sender,
    pub unique_name: String,
}

/// The writing half; cheap to clone, usable from any thread.
#[derive(Clone)]
pub struct Sender {
    inner: std::sync::Arc<std::sync::Mutex<(UnixStream, u32)>>,
}

impl Sender {
    /// Shuts the connection down; the reading thread then gets an error.
    pub fn close(&self) {
        if let Ok(g) = self.inner.lock() {
            let _ = g.0.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Sends `m`; returns its serial.
    pub fn send(&self, m: &Message) -> R<u32> {
        let mut g = self.inner.lock().map_err(|_| "poisoned")?;
        g.1 = g.1.wrapping_add(1).max(1);
        let serial = g.1;
        g.0.write_all(&m.encode(serial)).map_err(|e| e.to_string())?;
        Ok(serial)
    }
}

impl Conn {
    /// Connects to the session bus and authenticates (SASL EXTERNAL).
    pub fn session() -> R<Conn> {
        let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(|_| "DBUS_SESSION_BUS_ADDRESS is not set")?;
        let mut s = connect_address(&addr)?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
        // SAFETY: getuid can't fail.
        let uid = unsafe { libc::getuid() }.to_string();
        let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
        s.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes()).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(s.try_clone().map_err(|e| e.to_string())?);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| format!("auth: {e}"))?;
        if !line.starts_with("OK ") {
            return Err(format!("auth refused: {}", line.trim()));
        }
        s.write_all(b"BEGIN\r\n").map_err(|e| e.to_string())?;
        let writer = Sender { inner: std::sync::Arc::new(std::sync::Mutex::new((s, 0))) };
        let mut c = Conn { reader, buf: vec![], writer, unique_name: String::new() };
        let hello = c.call_wait(Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            Writer::default(),
        ))?;
        c.unique_name = hello.body().str()?;
        c.reader.get_ref().set_read_timeout(None).ok();
        Ok(c)
    }

    /// Reads the next message (blocking).
    pub fn read(&mut self) -> R<Message> {
        loop {
            if let Some((m, n)) = Message::decode(&self.buf)? {
                self.buf.drain(..n);
                return Ok(m);
            }
            let mut chunk = [0u8; 8192];
            let n = self.reader.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("the bus closed the connection".into());
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Sends a method call and waits for its reply, dropping other messages
    /// (only used during setup, before anything else arrives).
    pub fn call_wait(&mut self, m: Message) -> R<Message> {
        let serial = self.writer.send(&m)?;
        loop {
            let r = self.read()?;
            if r.reply_serial == serial {
                return match r.kind {
                    ERROR => Err(format!("{}: {}", r.error_name, r.body().str().unwrap_or_default())),
                    _ => Ok(r),
                };
            }
        }
    }

    /// RequestName; true if we are now the primary owner.
    pub fn request_name(&mut self, name: &str, flags: u32) -> R<bool> {
        let mut w = Writer::default();
        w.str(name).u32(flags);
        let r = self.call_wait(Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            "su",
            w,
        ))?;
        Ok(r.body().u32()? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_header_and_body() {
        let mut w = Writer::default();
        w.str("app").u32(7).str("icon").str("Hi").str("body").str_array(&["default", "Open"]);
        w.array(8, |w| {
            w.struct_start();
            w.str("urgency").sig("y").byte(2);
            w.struct_start();
            w.str("image-data").sig("(iiibiiay)");
            w.struct_start();
            w.i32(1).i32(1).i32(4).bool(true).i32(8).i32(4);
            w.array(1, |w| {
                w.buf.extend_from_slice(&[1, 2, 3, 4]);
            });
            w.struct_start();
            w.str("x-extra").sig("as").str_array(&["a", "b"]);
        });
        w.i32(-1);
        let mut m = Message::call(
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            "susssasa{sv}i",
            w,
        );
        m.sender = String::new();
        let bytes = m.encode(42);
        let (d, n) = Message::decode(&bytes).unwrap().unwrap();
        assert_eq!(n, bytes.len());
        assert_eq!((d.serial, d.member.as_str(), d.signature.as_str()), (42, "Notify", "susssasa{sv}i"));
        let mut r = d.body();
        assert_eq!(r.str().unwrap(), "app");
        assert_eq!(r.u32().unwrap(), 7);
        r.str().unwrap();
        assert_eq!(r.str().unwrap(), "Hi");
        assert_eq!(r.str().unwrap(), "body");
        assert_eq!(r.str_array().unwrap(), vec!["default", "Open"]);
        let mut urgency = None;
        r.dict_sv(|k, r, sig| {
            if k == "urgency" && sig == "y" {
                urgency = Some(r.byte()?);
                return Ok(true);
            }
            Ok(false)
        })
        .unwrap();
        assert_eq!(urgency, Some(2));
        assert_eq!(r.i32().unwrap(), -1);
        // incomplete input waits for more
        assert!(Message::decode(&bytes[..bytes.len() - 1]).unwrap().is_none());
    }

    #[test]
    fn signatures_split() {
        assert_eq!(split_type("a{sv}i").unwrap(), ("a{sv}", "i"));
        assert_eq!(split_type("(ii(s))x").unwrap(), ("(ii(s))", "x"));
        assert_eq!(split_type("aas").unwrap(), ("aas", ""));
        assert!(split_type("(ii").is_err());
    }

    #[test]
    fn addresses() {
        assert_eq!(unescape("/run/user/1000/bus%2cx"), "/run/user/1000/bus,x");
        assert!(connect_address("tcp:host=localhost,port=1").is_err());
    }
}
