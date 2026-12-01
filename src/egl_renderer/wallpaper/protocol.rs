//! Typed subset of the Wallframe v9 consumer protocol used by Typhon.
//! Wire layout follows the v9 schema, not the Waywallen C ABI.
use super::wire::{Message, Wire};
use std::{collections::BTreeMap, io, os::fd::OwnedFd, os::unix::net::UnixStream};

pub(super) const VERSION: u32 = 9;
const MAX_PLANES: usize = 64;
pub(super) const MAX_EXTENT: u32 = 8192;
const HELLO: u16 = 1;
const REGISTER: u16 = 2;
const METRICS: u16 = 3;
const IMPORT_FAILED: u16 = 7;
const POINTER_MOTION: u16 = 8;
const POINTER_BUTTON: u16 = 9;
const POINTER_AXIS: u16 = 10;
const ACK_UNBIND: u16 = 11;
const WINDOW_STATE: u16 = 12;
const RELEASE_ARMED: u16 = 13;
const CAPABILITIES: u16 = 14;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Default)]
struct Writer(Vec<u8>);
impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn string(&mut self, v: &str) -> io::Result<()> {
        if v.len() > 4096 || v.as_bytes().contains(&0) {
            return Err(invalid("invalid Wallframe string"));
        }
        self.u32((v.len() + 1) as u32);
        self.0.extend_from_slice(v.as_bytes());
        self.0.push(0);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        Ok(())
    }
    fn u32s(&mut self, v: &[u32]) {
        self.u32(v.len() as u32);
        for &x in v {
            self.u32(x);
        }
    }
    fn u64s(&mut self, v: &[u64]) {
        self.u32(v.len() as u32);
        for &x in v {
            self.u64(x);
        }
    }
    fn metrics(&mut self, v: DisplayMetrics) {
        self.u32(v.width);
        self.u32(v.height);
        self.u32(v.refresh_millihz);
    }
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (a, b) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| invalid("truncated Wallframe body"))?;
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> io::Result<f32> {
        let v = f32::from_bits(self.u32()?);
        if !v.is_finite() {
            return Err(invalid("nonfinite Wallframe geometry"));
        }
        Ok(v)
    }
    fn string(&mut self) -> io::Result<String> {
        let n = self.u32()? as usize;
        if n == 0 || n > 4097 {
            return Err(invalid("invalid Wallframe string size"));
        }
        let bytes = self.take(n.next_multiple_of(4))?;
        let s = bytes[..n]
            .strip_suffix(&[0])
            .ok_or_else(|| invalid("unterminated Wallframe string"))?;
        if s.contains(&0) {
            return Err(invalid("embedded NUL"));
        }
        String::from_utf8(s.to_vec()).map_err(|_| invalid("invalid Wallframe UTF-8"))
    }
    fn u32s(&mut self, expected: usize) -> io::Result<Vec<u32>> {
        if self.u32()? as usize != expected {
            return Err(invalid("Wallframe plane count mismatch"));
        }
        (0..expected).map(|_| self.u32()).collect()
    }
    fn u64s(&mut self, expected: usize) -> io::Result<Vec<u64>> {
        if self.u32()? as usize != expected {
            return Err(invalid("Wallframe plane size count mismatch"));
        }
        (0..expected).map(|_| self.u64()).collect()
    }
    fn finish(self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing Wallframe data"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DisplayMetrics {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) refresh_millihz: u32,
}
impl DisplayMetrics {
    fn validate(self) -> io::Result<()> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_EXTENT
            || self.height > MAX_EXTENT
            || self.refresh_millihz < 1000
        {
            return Err(invalid("invalid Wallframe output metrics"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub(super) struct Registration {
    pub(super) name: String,
    pub(super) metrics: DisplayMetrics,
    pub(super) formats: Vec<(u32, u64)>,
    pub(super) drm_node: (u32, u32),
    pub(super) sync_caps: u32,
    pub(super) window_flags: u32,
}
impl Registration {
    fn encode(&self) -> io::Result<Vec<u8>> {
        self.metrics.validate()?;
        let mut groups = BTreeMap::<u32, Vec<u64>>::new();
        if self.formats.is_empty() || self.formats.len() > 1024 {
            return Err(invalid("invalid Wallframe format table"));
        }
        for &(f, m) in &self.formats {
            let mods = groups.entry(f).or_default();
            if !mods.contains(&m) {
                mods.push(m);
            }
        }
        let mut w = Writer::default();
        w.string(&self.name)?;
        w.string("")?;
        w.metrics(self.metrics);
        w.u32s(&groups.keys().copied().collect::<Vec<_>>());
        w.u32s(&groups.values().map(|v| v.len() as u32).collect::<Vec<_>>());
        let modifiers = groups.values().flatten().copied().collect::<Vec<_>>();
        w.u64s(&modifiers);
        w.u32s(&vec![1; modifiers.len()]);
        w.u32s(&[0; 4]);
        w.u32s(&[0; 4]);
        w.u32(self.drm_node.0);
        w.u32(self.drm_node.1);
        w.u32(1 << 1); // HOST_VISIBLE, same as the EGL consumer contract
        w.u32(self.sync_caps); // binary and timeline syncobj
        w.u32(1 | (1 << 6) | (1 << 7)); // sRGB, limited range, premultiplied alpha
        w.u32(MAX_EXTENT);
        w.u32(MAX_EXTENT);
        w.u32(0); // no presentation effects
        w.u32(self.window_flags);
        Ok(w.0)
    }
}

fn hello() -> io::Result<Vec<u8>> {
    let mut w = Writer::default();
    w.string("Typhon")?;
    w.string(env!("CARGO_PKG_VERSION", "compile with CARGO_PKG_VERSION"))?;
    w.u32(VERSION);
    Ok(w.0)
}
fn capabilities() -> Vec<u8> {
    // Tagged envelope v1, identity field (tag 4, struct kind 11),
    // nested identity envelope: role (tag 1, u32 kind 2) = desktop (0).
    [1u32, 36, 4, 11, 24, 1, 16, 1, 2, 4, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Composition {
    pub(super) generation: u64,
    pub(super) buffer_generation: u64,
}
impl Composition {
    fn read(r: &mut Reader<'_>) -> io::Result<Self> {
        let generation = r.u64()?;
        let buffer_generation = r.u64()?;
        for _ in 0..2 {
            let _ = r.f32()?;
            let _ = r.f32()?;
            if r.f32()? <= 0. || r.f32()? <= 0. {
                return Err(invalid("invalid Wallframe rectangle"));
            }
        }
        if generation == 0 || r.u32()? > 7 {
            return Err(invalid("invalid Wallframe composition"));
        }
        for _ in 0..4 {
            r.f32()?;
        }
        Ok(Self {
            generation,
            buffer_generation,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Presentation {
    pub(super) generation: u64,
    pub(super) state_generation: u64,
}
fn presentation_state(r: &mut Reader<'_>) -> io::Result<(u64, u64)> {
    let state = r.u64()?;
    let config = r.u64()?;
    if state == 0 || config == 0 || r.u32()? != 0 {
        return Err(invalid("unsupported Wallframe presentation state"));
    }
    Ok((state, config))
}
fn presentation(r: &mut Reader<'_>) -> io::Result<Presentation> {
    let generation = r.u64()?;
    let pause_kind = r.u32()?;
    let _radius = r.u32()?;
    let transition = r.u32()?;
    let _duration = r.u32()?;
    let angle = r.u32()?;
    let x = r.f32()?;
    let y = r.f32()?;
    let (state_generation, config) = presentation_state(r)?;
    if generation == 0
        || generation != config
        || pause_kind != 0
        || transition != 0
        || angle >= 360
        || !(0.0..=1.0).contains(&x)
        || !(0.0..=1.0).contains(&y)
    {
        return Err(invalid("unsupported Wallframe presentation configuration"));
    }
    Ok(Presentation {
        generation,
        state_generation,
    })
}
#[derive(Debug)]
pub(super) struct Pool {
    pub(super) generation: u64,
    pub(super) count: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) planes: u32,
    pub(super) strides: Vec<u32>,
    pub(super) offsets: Vec<u32>,
    pub(super) sizes: Vec<u64>,
    pub(super) composition: Composition,
    pub(super) presentation_generation: u64,
    pub(super) fds: Vec<OwnedFd>,
}
#[derive(Debug)]
pub(super) struct Frame {
    pub(super) generation: u64,
    pub(super) index: u32,
    pub(super) seq: u64,
    pub(super) acquire: OwnedFd,
    pub(super) release: Option<OwnedFd>,
}
#[derive(Debug)]
pub(super) enum Event {
    Welcome(String),
    Accepted(u64, Presentation),
    Bind(Pool),
    Composition(Composition),
    Frame(Frame),
    Unbind(u64),
    Error(u32, String),
    Presentation(Presentation),
    PresentationState(u64, u64),
}
impl Event {
    fn decode(m: Message) -> io::Result<Self> {
        let Message {
            opcode,
            body,
            mut fds,
        } = m;
        let mut r = Reader(&body);
        if opcode != 3 && opcode != 5 && !fds.is_empty() {
            return Err(invalid("unexpected Wallframe descriptors"));
        }
        let event = match opcode {
            1 => Self::Welcome(r.string()?),
            2 => Self::Accepted(r.u64()?, presentation(&mut r)?),
            3 => {
                let generation = r.u64()?;
                let count = r.u32()?;
                let width = r.u32()?;
                let height = r.u32()?;
                let fourcc = r.u32()?;
                let modifier = r.u64()?;
                let planes = r.u32()?;
                let n = (count as usize)
                    .checked_mul(planes as usize)
                    .filter(|n| *n > 0 && *n <= MAX_PLANES && *n == fds.len())
                    .ok_or_else(|| invalid("invalid Wallframe pool descriptor count"))?;
                if generation == 0
                    || planes > 4
                    || width == 0
                    || height == 0
                    || width > MAX_EXTENT
                    || height > MAX_EXTENT
                {
                    return Err(invalid("invalid Wallframe pool dimensions"));
                }
                let strides = r.u32s(n)?;
                let offsets = r.u32s(n)?;
                let sizes = r.u64s(n)?;
                if strides.contains(&0)
                    || offsets
                        .iter()
                        .zip(&sizes)
                        .any(|(&offset, &size)| u64::from(offset) >= size)
                {
                    return Err(invalid("invalid Wallframe plane metadata"));
                }
                let composition = Composition::read(&mut r)?;
                let token = r.u64()?;
                let presentation_generation = r.u64()?;
                if composition.buffer_generation != generation
                    || token == 0
                    || presentation_generation == 0
                {
                    return Err(invalid("invalid Wallframe pool identity"));
                }
                Self::Bind(Pool {
                    generation,
                    count,
                    width,
                    height,
                    fourcc,
                    modifier,
                    planes,
                    strides,
                    offsets,
                    sizes,
                    composition,
                    presentation_generation,
                    fds: fds.into_vec(),
                })
            }
            4 => Self::Composition(Composition::read(&mut r)?),
            5 => {
                if fds.len() != 2 {
                    return Err(invalid("Wallframe frame must carry two descriptors"));
                }
                let generation = r.u64()?;
                let index = r.u32()?;
                let seq = r.u64()?;
                let release = fds.pop().unwrap();
                let acquire = fds.pop().unwrap();
                Self::Frame(Frame {
                    generation,
                    index,
                    seq,
                    acquire,
                    release: Some(release),
                })
            }
            6 => Self::Unbind(r.u64()?),
            7 => Self::Error(r.u32()?, r.string()?),
            8 => Self::Presentation(presentation(&mut r)?),
            9 => {
                let (a, b) = presentation_state(&mut r)?;
                Self::PresentationState(a, b)
            }
            _ => return Err(invalid("unsupported Wallframe event")),
        };
        r.finish()?;
        Ok(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handshake {
    Welcome,
    Accepted,
    Ready,
}
pub(super) struct Client {
    wire: Wire,
    registration: Registration,
    handshake: Handshake,
    registered: Option<(DisplayMetrics, u32)>,
    pub(super) display_id: Option<u64>,
    pub(super) presentation: Option<Presentation>,
}
impl Client {
    pub(super) fn new(socket: UnixStream, registration: Registration) -> io::Result<Self> {
        let mut wire = Wire::new(socket)?;
        wire.queue(HELLO, &hello()?)?;
        Ok(Self {
            wire,
            registration,
            handshake: Handshake::Welcome,
            registered: None,
            display_id: None,
            presentation: None,
        })
    }
    pub(super) fn fd(&self) -> i32 {
        self.wire.fd()
    }
    pub(super) fn wants_write(&self) -> bool {
        self.wire.wants_write()
    }
    pub(super) fn flush(&mut self) -> io::Result<()> {
        self.wire.flush()
    }
    pub(super) fn ready(&self) -> bool {
        self.handshake == Handshake::Ready
    }
    pub(super) fn advance(&mut self) -> io::Result<Option<Option<Event>>> {
        let Some(message) = self.wire.receive()? else {
            return Ok(None);
        };
        let event = Event::decode(message)?;
        match (&self.handshake, event) {
            (_, Event::Error(code, message)) => Err(io::Error::other(format!(
                "Wallframe daemon error {code}: {message}"
            ))),
            (Handshake::Welcome, Event::Welcome(_version)) => {
                self.wire.queue(CAPABILITIES, &capabilities())?;
                self.wire.queue(REGISTER, &self.registration.encode()?)?;
                self.registered = Some((self.registration.metrics, self.registration.window_flags));
                self.handshake = Handshake::Accepted;
                Ok(Some(None))
            }
            (Handshake::Accepted, Event::Accepted(id, p)) => {
                if id == 0 {
                    return Err(invalid("invalid display id"));
                }
                self.display_id = Some(id);
                self.presentation = Some(p);
                self.handshake = Handshake::Ready;
                if let Some((metrics, flags)) = self.registered.take() {
                    if metrics != self.registration.metrics {
                        self.metrics(self.registration.metrics)?;
                    }
                    if flags != self.registration.window_flags {
                        self.window_state(self.registration.window_flags)?;
                    }
                }
                Ok(Some(None))
            }
            (Handshake::Ready, Event::Welcome(_) | Event::Accepted(..)) => {
                Err(invalid("repeated Wallframe handshake"))
            }
            (Handshake::Ready, event) => Ok(Some(Some(event))),
            _ => Err(invalid("unexpected Wallframe handshake event")),
        }
    }
    pub(super) fn metrics(&mut self, metrics: DisplayMetrics) -> io::Result<()> {
        metrics.validate()?;
        self.registration.metrics = metrics;
        if self.ready() {
            let mut w = Writer::default();
            w.metrics(metrics);
            self.wire.queue(METRICS, &w.0)?;
        }
        Ok(())
    }
    pub(super) fn window_state(&mut self, flags: u32) -> io::Result<()> {
        self.registration.window_flags = flags;
        if self.ready() {
            self.wire.queue(WINDOW_STATE, &flags.to_le_bytes())?;
        }
        Ok(())
    }
    pub(super) fn pointer_motion(
        &mut self,
        x: f32,
        y: f32,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        if !self.ready() {
            return Ok(());
        }
        let mut bytes = [0; 20];
        bytes[..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..16].copy_from_slice(&timestamp_us.to_le_bytes());
        bytes[16..].copy_from_slice(&modifiers.to_le_bytes());
        self.wire.queue_latest(POINTER_MOTION, &bytes)
    }
    pub(super) fn pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        let mut body = [0; 28];
        body[..4].copy_from_slice(&x.to_le_bytes());
        body[4..8].copy_from_slice(&y.to_le_bytes());
        body[8..12].copy_from_slice(&button.to_le_bytes());
        body[12..16].copy_from_slice(&u32::from(pressed).to_le_bytes());
        body[16..24].copy_from_slice(&timestamp_us.to_le_bytes());
        body[24..].copy_from_slice(&modifiers.to_le_bytes());
        self.wire.queue(POINTER_BUTTON, &body)
    }
    pub(super) fn pointer_axis(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        source: u32,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        let mut body = [0; 32];
        for (i, value) in [x, y, dx, dy].into_iter().enumerate() {
            body[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        body[16..20].copy_from_slice(&source.to_le_bytes());
        body[20..28].copy_from_slice(&timestamp_us.to_le_bytes());
        body[28..].copy_from_slice(&modifiers.to_le_bytes());
        self.wire.queue(POINTER_AXIS, &body)
    }
    pub(super) fn ack_unbind(&mut self, generation: u64) -> io::Result<()> {
        self.wire.queue(ACK_UNBIND, &generation.to_le_bytes())
    }
    pub(super) fn release_armed(&mut self, generation: u64, seq: u64) -> io::Result<()> {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&generation.to_le_bytes());
        bytes[8..].copy_from_slice(&seq.to_le_bytes());
        self.wire.queue(RELEASE_ARMED, &bytes)
    }
    pub(super) fn import_failed(&mut self, generation: u64, message: &str) -> io::Result<()> {
        let mut w = Writer::default();
        w.u64(generation);
        w.u32(2);
        w.string(message)?;
        self.wire.queue(IMPORT_FAILED, &w.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    fn registration() -> Registration {
        Registration {
            name: "Typhon-native-probe".into(),
            metrics: DisplayMetrics {
                width: 1920,
                height: 1080,
                refresh_millihz: 60_000,
            },
            formats: vec![(0x34324241, 0), (0x34325258, 0)],
            drm_node: (0, 0),
            sync_caps: 6,
            window_flags: 8,
        }
    }
    fn recv(peer: &mut UnixStream) -> (u16, Vec<u8>) {
        let mut h = [0; 4];
        peer.read_exact(&mut h).unwrap();
        let mut b = vec![0; usize::from(u16::from_le_bytes([h[2], h[3]])) - 4];
        peer.read_exact(&mut b).unwrap();
        (u16::from_le_bytes([h[0], h[1]]), b)
    }
    fn send(peer: &mut UnixStream, opcode: u16, body: &[u8]) {
        peer.write_all(&opcode.to_le_bytes()).unwrap();
        peer.write_all(&((body.len() + 4) as u16).to_le_bytes())
            .unwrap();
        peer.write_all(body).unwrap();
    }
    #[test]
    fn handshake_and_release_requests() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut c = Client::new(a, registration()).unwrap();
        c.flush().unwrap();
        let (op, body) = recv(&mut b);
        assert_eq!(op, 1);
        let mut r = Reader(&body);
        assert_eq!(r.string().unwrap(), "Typhon");
        assert!(!r.string().unwrap().is_empty());
        assert_eq!(r.u32().unwrap(), 9);
        r.finish().unwrap();
        let mut w = Writer::default();
        w.string("0.6.3").unwrap();
        send(&mut b, 1, &w.0);
        assert!(matches!(c.advance().unwrap(), Some(None)));
        c.flush().unwrap();
        assert_eq!(recv(&mut b), (14, capabilities()));
        assert_eq!(recv(&mut b), (2, registration().encode().unwrap()));
        let mut w = Writer::default();
        w.u64(123);
        w.u64(1);
        for n in [0, 20, 0, 250, 0, 0.5f32.to_bits(), 0.5f32.to_bits()] {
            w.u32(n);
        }
        w.u64(1);
        w.u64(1);
        w.u32(0);
        send(&mut b, 2, &w.0);
        assert!(matches!(c.advance().unwrap(), Some(None)));
        assert!(c.ready());
        assert_eq!(c.display_id, Some(123));
        c.release_armed(7, 8).unwrap();
        c.ack_unbind(7).unwrap();
        c.flush().unwrap();
        let mut w = Writer::default();
        w.u64(7);
        w.u64(8);
        assert_eq!(recv(&mut b), (13, w.0));
        assert_eq!(recv(&mut b), (11, 7u64.to_le_bytes().to_vec()));
        c.pointer_motion(2.0, 3.0, 44, 0).unwrap();
        c.pointer_motion(100.5, 50.25, 123_456, 5).unwrap();
        c.flush().unwrap();
        let (opcode, body) = recv(&mut b);
        assert_eq!(opcode, 8);
        assert_eq!(body.len(), 20);
        let mut r = Reader(&body);
        assert_eq!(r.f32().unwrap(), 100.5);
        assert_eq!(r.f32().unwrap(), 50.25);
        assert_eq!(r.u64().unwrap(), 123_456);
        assert_eq!(r.u32().unwrap(), 5);
        r.finish().unwrap();
        c.pointer_button(100.5, 50.25, 0x110, true, 123_457, 5)
            .unwrap();
        c.pointer_axis(100.5, 50.25, -1.0, 2.0, 1, 123_458, 5)
            .unwrap();
        c.flush().unwrap();
        let (op, body) = recv(&mut b);
        assert_eq!(op, 9);
        let mut r = Reader(&body);
        assert_eq!((r.f32().unwrap(), r.f32().unwrap()), (100.5, 50.25));
        assert_eq!((r.u32().unwrap(), r.u32().unwrap()), (0x110, 1));
        assert_eq!((r.u64().unwrap(), r.u32().unwrap()), (123_457, 5));
        r.finish().unwrap();
        let (op, body) = recv(&mut b);
        assert_eq!(op, 10);
        let mut r = Reader(&body);
        assert_eq!(
            (
                r.f32().unwrap(),
                r.f32().unwrap(),
                r.f32().unwrap(),
                r.f32().unwrap()
            ),
            (100.5, 50.25, -1.0, 2.0)
        );
        assert_eq!(
            (r.u32().unwrap(), r.u64().unwrap(), r.u32().unwrap()),
            (1, 123_458, 5)
        );
        r.finish().unwrap();
    }
    #[test]
    fn pool_and_frame_messages_own_descriptors_and_validate_identity() {
        let mut w = Writer::default();
        w.u64(4);
        for n in [2, 1920, 1080, 0x34324241] {
            w.u32(n);
        }
        w.u64(0);
        w.u32(1);
        w.u32s(&[7680, 7680]);
        w.u32s(&[0, 0]);
        w.u64s(&[8294400, 8294400]);
        w.u64(1);
        w.u64(4);
        for _ in 0..2 {
            for x in [0., 0., 1920., 1080.] {
                w.u32(f32::to_bits(x));
            }
        }
        w.u32(0);
        for x in [0., 0., 0., 1.] {
            w.u32(f32::to_bits(x));
        }
        w.u64(12);
        w.u64(1);
        let fds = || {
            (0..2)
                .map(|_| OwnedFd::from(std::fs::File::open("/dev/null").unwrap()))
                .collect()
        };
        let Event::Bind(pool) = Event::decode(Message {
            opcode: 3,
            body: w.0.clone().into(),
            fds: fds(),
        })
        .unwrap() else {
            panic!("expected pool")
        };
        assert_eq!((pool.generation, pool.count, pool.planes), (4, 2, 1));
        assert_eq!(pool.fds.len(), 2);
        assert_eq!(pool.strides, [7680, 7680]);
        assert!(
            Event::decode(Message {
                opcode: 3,
                body: w.0.into(),
                fds: Default::default()
            })
            .is_err()
        );
        let mut w = Writer::default();
        w.u64(4);
        w.u32(1);
        w.u64(7);
        let Event::Frame(frame) = Event::decode(Message {
            opcode: 5,
            body: w.0.clone().into(),
            fds: fds(),
        })
        .unwrap() else {
            panic!("expected frame")
        };
        assert_eq!((frame.generation, frame.index, frame.seq), (4, 1, 7));
        w.0.push(0);
        assert!(
            Event::decode(Message {
                opcode: 5,
                body: w.0.into(),
                fds: fds()
            })
            .is_err()
        );
    }

    #[test]
    fn rejects_invalid_pool_before_array_allocation() {
        let mut w = Writer::default();
        w.u64(1);
        for n in [u32::MAX, 1920, 1080, 0x34324241] {
            w.u32(n);
        }
        w.u64(0);
        w.u32(4);
        assert!(
            Event::decode(Message {
                opcode: 3,
                body: w.0.into(),
                fds: Default::default()
            })
            .is_err()
        );
    }
    #[test]
    #[ignore = "requires a running Waywallen daemon; registers a temporary test output"]
    fn live_daemon_handshake() {
        let path = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
            .join("waywallen/display.sock");
        let mut registration = registration();
        registration.name = format!("Typhon-native-probe-{}", std::process::id());
        let mut client = Client::new(UnixStream::connect(path).unwrap(), registration).unwrap();
        let start = std::time::Instant::now();
        while !client.ready() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "native handshake timeout"
            );
            client.flush().unwrap();
            client.advance().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        println!(
            "native Wallframe v9 accepted display_id={:?}",
            client.display_id
        );
    }
}
