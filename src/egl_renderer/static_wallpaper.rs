//! Native static wallpaper source. Decode under the compositor's own UID;
//! the restricted greeter reads only the administrator-approved public source.
//! One worker, immutable image snapshots, event-driven reload, bounded inputs.
use resvg::tiny_skia::{self as sk, FilterQuality, IntSize, Pixmap, PixmapPaint, Transform};
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Cursor, Read},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_FILE: usize = 24 * 1024 * 1024;
const MAX_PIXELS: usize = 16_777_216;
const RECORD: &str = "static-wallpaper.json";
const LEGACY: &str = "login-wallpaper-source.json";
const LOCK_RECORD: &str = "lock-wallpaper.json";
const FACTORY: [&str; 2] = [
    "/usr/local/share/AstreaOS/wallpapers/default.jpg",
    "/usr/share/AstreaOS/wallpapers/default.jpg",
];
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Fit {
    #[default]
    Cover,
    Contain,
    Stretch,
    Center,
    Tile,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    version: u32,
    source: PathBuf,
    #[serde(default)]
    fit: Fit,
    #[serde(default, rename = "generation")]
    _generation: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    path: PathBuf,
    fit: Fit,
    stamp: (u64, u64, i64, i64, u64),
}
pub(super) struct Image {
    pub revision: u64,
    pub fit: Fit,
    pixels: Pixmap,
}
struct Snapshot {
    image: Option<Arc<Image>>,
    lock_image: Option<Arc<Image>>,
    attempted: bool,
    /// Desktop image revision some output could not take as a texture.
    upload_failed: Option<u64>,
    /// The desktop's wallpaper is a texture. While a newer image waits for its
    /// upload the previous one is still shown, so this holds until it settles.
    paints_desktop: bool,
}
impl Snapshot {
    /// Records how the upload of `revision` went on one output. Returns whether
    /// `paints_desktop` changed. Lock screen images do not count.
    fn note_upload(&mut self, revision: u64, uploaded: bool) -> bool {
        if self.image.as_ref().is_none_or(|image| image.revision != revision) {
            return false;
        }
        if !uploaded {
            self.upload_failed = Some(revision);
        }
        let paints = self.upload_failed != Some(revision);
        std::mem::replace(&mut self.paints_desktop, paints) != paints
    }
}
struct Manager {
    state: Arc<(Mutex<Snapshot>, Condvar)>,
    notice: Arc<OwnedFd>,
}
static MANAGER: OnceLock<Manager> = OnceLock::new();
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid static wallpaper")
}
fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
fn open_regular(path: &Path, max: usize, owner: Option<u32>) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.len() > max as u64
        || owner.is_some_and(|u| m.uid() != u || m.mode() & 0o022 != 0)
    {
        return Err(invalid());
    }
    Ok(f)
}
fn trusted(path: &Path, max: usize) -> io::Result<File> {
    // All parents are root-owned and cannot be modified by ordinary users.
    for p in path.ancestors().skip(1) {
        let m = fs::symlink_metadata(p)?;
        if !m.is_dir() || m.uid() != 0 || m.mode() & 0o022 != 0 {
            return Err(invalid());
        }
    }
    open_regular(path, max, Some(0))
}
fn bounded(f: File, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    f.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(invalid());
    }
    Ok(bytes)
}
fn trusted_text(path: &str) -> Option<Vec<u8>> {
    bounded(trusted(Path::new(path), 256).ok()?, 256).ok()
}
// The administrator's text file commonly ends with a newline, whereas
// the supervisor publishes a canonical NAME:UID without one. Compare the
// same UTF-8 text as the supervisor and the Eclipse greeter do, not raw
// bytes. The files themselves must still pass trusted().
fn matching_wallpaper_owner(approved: Option<&[u8]>, cached: Option<&[u8]>) -> bool {
    let (Some(approved), Some(cached)) = (approved, cached) else {
        return false;
    };
    let (Ok(approved), Ok(cached)) = (
        std::str::from_utf8(approved),
        std::str::from_utf8(cached),
    ) else {
        return false;
    };
    !approved.trim().is_empty() && approved.trim() == cached.trim()
}
fn factory() -> Option<PathBuf> {
    FACTORY
        .iter()
        .map(PathBuf::from)
        .find(|p| trusted(p, MAX_FILE).is_ok())
}
fn public_source() -> Option<PathBuf> {
    for p in [
        "/etc/astrea/login/wallpaper.jpg",
        "/etc/astrea/login/wallpaper.png",
        "/etc/astrea/login/wallpaper-synced.image",
    ] {
        if p.ends_with("synced.image") {
            let a = trusted_text("/etc/astrea/login/appearance-owner");
            let b = trusted_text("/etc/astrea/login/wallpaper-synced-owner");
            if !matching_wallpaper_owner(a.as_deref(), b.as_deref()) {
                continue;
            }
        }
        if trusted(Path::new(p), MAX_FILE).is_ok() {
            return Some(p.into());
        }
    }
    factory()
}
fn config_dir() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
    root.is_absolute().then(|| root.join("AstreaOS"))
}
fn read_record(dir: &Path, name: &str) -> Option<Selection> {
    let f = open_regular(&dir.join(name), 8192, Some(unsafe { libc::geteuid() })).ok()?;
    let bytes = bounded(f, 8192).ok()?;
    let s = serde_json::from_slice::<Selection>(&bytes).ok()?;
    (s.version == 1
        && (s.source.as_os_str().is_empty() || s.source.is_absolute())
        && s.source.as_os_str().len() <= 4096)
        .then_some(s)
}
fn data_home() -> Option<PathBuf> {
    let p = std::env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))?;
    p.is_absolute().then_some(p)
}
fn percent_decode(value: &str) -> Option<String> {
    let mut result = Vec::with_capacity(value.len());
    let mut bytes = value.as_bytes().iter().copied();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            result.push((hi * 16 + lo) as u8);
        } else {
            result.push(b);
        }
    }
    String::from_utf8(result).ok()
}
fn catalog_path(dir: &Path, id: &str) -> Option<PathBuf> {
    // Only a literal basename, never a path traversal or wildcard.
    if id.is_empty()
        || id.len() > 255
        || !matches!(
            (
                Path::new(id).components().next(),
                Path::new(id).components().count()
            ),
            (Some(std::path::Component::Normal(_)), 1)
        )
    {
        return None;
    }
    let mut matches = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_stem().and_then(|s| s.to_str()) == Some(id)
                && p.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp"
                    )
                })
        })
        .filter(|p| open_regular(p, MAX_FILE, None).is_ok());
    let path = matches.next()?;
    matches.next().is_none().then_some(path)
}
/// Read only Paper's bounded, percent-encoded persistence schema. This is
/// a migration route for sessions before the native publication exists;
/// Paper still owns validation and all writes.
fn migrate_paper_selection(config: &[u8], data: Option<&Path>) -> Option<Selection> {
    let text = std::str::from_utf8(config).ok()?;
    let mut wallpaper = false;
    let (mut version, mut logical, mut original, mut fit) = (None, None, None, Fit::Cover);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            wallpaper = line == "[wallpaper]";
            continue;
        }
        if !wallpaper {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "version" => version = value.parse::<u32>().ok(),
            "logicalId" => logical = percent_decode(value),
            "source" => original = percent_decode(value),
            "fit" => {
                fit = match value {
                    "contain" => Fit::Contain,
                    "stretch" => Fit::Stretch,
                    "center" => Fit::Center,
                    "tile" => Fit::Tile,
                    _ => Fit::Cover,
                }
            }
            _ => {}
        }
    }
    if !matches!(version, Some(1 | 2)) {
        return None;
    }
    let id = logical
        .as_deref()
        .filter(|v| !v.is_empty())
        .or(original.as_deref())?;
    let path = if id == "astrea://wallpaper/default" {
        PathBuf::new()
    } else if let Some(name) = id.strip_prefix("astrea://wallpaper/user/") {
        catalog_path(&data?.join("AstreaOS/Paper/wallpapers"), name)?
    } else if let Some(name) = id.strip_prefix("astrea://wallpaper/system/") {
        catalog_path(&data?.join("AstreaOS/wallpapers"), name)?
    } else {
        let p = PathBuf::from(original.as_deref().unwrap_or(id));
        if !p.is_absolute() {
            return None;
        }
        p
    };
    Some(Selection {
        version: 1,
        source: path,
        fit,
        _generation: 0,
    })
}
fn read_selection(dir: &Path) -> Option<Selection> {
    // A newly saved Paper selection must outrank an older derived cache,
    // for example if a previous shell exited before publishing the update.
    let cached = read_record(dir, RECORD);
    let path = dir.join("paper.ini");
    match open_regular(&path, 8192, Some(unsafe { libc::geteuid() })) {
        Ok(f) => {
            let saved_time = f.metadata().ok()?.modified().ok()?;
            let cache_time = fs::metadata(dir.join(RECORD))
                .ok()
                .and_then(|m| m.modified().ok());
            if cached.is_some() && cache_time.is_some_and(|t| t >= saved_time) {
                return cached;
            }
            migrate_paper_selection(&bounded(f, 8192).ok()?, data_home().as_deref())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            cached.or_else(|| read_record(dir, LEGACY))
        }
        Err(_) => None,
    }
}
fn source(greeter: bool, dir: Option<&Path>) -> Option<(Source, File)> {
    let (path, fit) = if greeter {
        (public_source()?, Fit::Cover)
    } else {
        match dir.and_then(read_selection) {
            Some(s) if !s.source.as_os_str().is_empty() => (s.source, s.fit),
            Some(s) => (factory()?, s.fit),
            // An unresolved persisted selection is not an explicit factory
            // reset. Leave the client fallback in charge until Paper validates
            // and publishes its choice. Do not flash unrelated factory art.
            None if dir.is_some_and(|d| d.join("paper.ini").exists()) => return None,
            None => (factory()?, Fit::Cover),
        }
    };
    let f = if greeter {
        trusted(&path, MAX_FILE)
    } else {
        open_regular(&path, MAX_FILE, None)
    }
    .ok()?;
    let m = f.metadata().ok()?;
    Some((
        Source {
            path,
            fit,
            stamp: (m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len()),
        },
        f,
    ))
}
// Only read the session's explicit lock override. Empty/missing means
// reuse the desktop asset without a second decode.
fn lock_source(dir: &Path) -> Option<(Source, File)> {
    let selection = read_record(dir, LOCK_RECORD)?;
    if selection.source.as_os_str().is_empty() { return None; }
    let f = open_regular(&selection.source, MAX_FILE, None).ok()?;
    let m = f.metadata().ok()?;
    Some((Source {
        path: selection.source, fit: Fit::Cover,
        stamp: (m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len()),
    }, f))
}
fn dimensions(w: u32, h: u32) -> io::Result<usize> {
    let n = (w as usize)
        .checked_mul(h as usize)
        .filter(|&n| n > 0 && n <= MAX_PIXELS && w <= 8192 && h <= 8192)
        .ok_or_else(invalid)?;
    Ok(n)
}
fn decode(bytes: Vec<u8>) -> io::Result<Pixmap> {
    let (w, h, channels, data) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut d = png::Decoder::new(Cursor::new(bytes));
        d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        d.set_limits(png::Limits {
            bytes: 96 * 1024 * 1024,
        });
        let mut r = d.read_info().map_err(err)?;
        let (w, h) = (r.info().width, r.info().height);
        dimensions(w, h)?;
        let len = r
            .output_buffer_size()
            .filter(|&n| n <= MAX_PIXELS * 4)
            .ok_or_else(invalid)?;
        let mut data = vec![0; len];
        let i = r.next_frame(&mut data).map_err(err)?;
        let c = match i.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            _ => return Err(invalid()),
        };
        data.truncate(i.buffer_size());
        (w, h, c, data)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        use zune_jpeg::zune_core::{
            bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
        };
        let options = DecoderOptions::default()
            .set_max_width(8192)
            .set_max_height(8192)
            .jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&bytes), options);
        d.decode_headers().map_err(err)?;
        let i = d.info().ok_or_else(invalid)?;
        let (w, h) = (u32::from(i.width), u32::from(i.height));
        dimensions(w, h)?;
        // EXIF orientation/ICC remain Qt's responsibility until qualified.
        // Decode the raw raster; preserve the existing fallback client.
        let data = d.decode().map_err(err)?;
        (w, h, 4, data)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        let mut d =
            image_webp::WebPDecoder::new(BufReader::new(Cursor::new(bytes))).map_err(err)?;
        d.set_memory_limit(96 * 1024 * 1024);
        let (w, h) = d.dimensions();
        dimensions(w, h)?;
        if d.is_animated() {
            return Err(invalid());
        }
        let c = if d.has_alpha() { 4 } else { 3 };
        let len = d
            .output_buffer_size()
            .filter(|&n| n <= MAX_PIXELS * 4)
            .ok_or_else(invalid)?;
        let mut data = vec![0; len];
        d.read_image(&mut data).map_err(err)?;
        (w, h, c, data)
    } else {
        return Err(invalid());
    };
    let n = dimensions(w, h)?;
    if data.len() != n * channels {
        return Err(invalid());
    }
    // Composite transparent sources against the existing neutral background,
    // so the native backing is opaque and cannot reveal other scene pixels.
    let mut rgba = Vec::with_capacity(n * 4);
    for p in data.chunks_exact(channels) {
        let (r, g, b, a) = match channels {
            1 => (p[0], p[0], p[0], 255),
            2 => (p[0], p[0], p[0], p[1]),
            3 => (p[0], p[1], p[2], 255),
            _ => (p[0], p[1], p[2], p[3]),
        };
        let blend = |v: u8, bg: u8| {
            ((u32::from(v) * u32::from(a) + u32::from(bg) * (255 - u32::from(a)) + 127) / 255) as u8
        };
        rgba.extend_from_slice(&[blend(r, 8), blend(g, 10), blend(b, 14), 255]);
    }
    Pixmap::from_vec(rgba, IntSize::from_wh(w, h).ok_or_else(invalid)?).ok_or_else(invalid)
}
impl Image {
    // Fit once per image/output change, not per frame. The render owner
    // performs this bounded resample; decoding is entirely off-thread.
    pub(super) fn raster(&self, w: u32, h: u32) -> io::Result<std::borrow::Cow<'_, [u8]>> {
        dimensions(w, h)?;
        let (sw, sh) = (self.pixels.width(), self.pixels.height());
        if (w, h) == (sw, sh) {
            return Ok(std::borrow::Cow::Borrowed(self.pixels.data()));
        }
        let mut out = Pixmap::new(w, h).ok_or_else(invalid)?;
        out.fill(sk::Color::from_rgba8(8, 10, 14, 255));
        if self.fit == Fit::Tile {
            let shader = sk::Pattern::new(
                self.pixels.as_ref(),
                sk::SpreadMode::Repeat,
                FilterQuality::Nearest,
                1.0,
                Transform::identity(),
            );
            let paint = sk::Paint {
                shader,
                anti_alias: false,
                ..Default::default()
            };
            out.fill_rect(
                sk::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).ok_or_else(invalid)?,
                &paint,
                Transform::identity(),
                None,
            );
        } else {
            let (sx, sy) = (w as f32 / sw as f32, h as f32 / sh as f32);
            let (sx, sy) = match self.fit {
                Fit::Cover => (sx.max(sy), sx.max(sy)),
                Fit::Contain => (sx.min(sy), sx.min(sy)),
                Fit::Stretch => (sx, sy),
                Fit::Center => (1.0, 1.0),
                Fit::Tile => unreachable!(),
            };
            let (x, y) = (
                (w as f32 - sw as f32 * sx) * 0.5,
                (h as f32 - sh as f32 * sy) * 0.5,
            );
            let transform = Transform::from_row(sx, 0.0, 0.0, sy, x, y);
            let paint = PixmapPaint {
                quality: FilterQuality::Bilinear,
                ..Default::default()
            };
            out.draw_pixmap(0, 0, self.pixels.as_ref(), &paint, transform, None);
        }
        Ok(std::borrow::Cow::Owned(out.take()))
    }
}
fn watch_dir(dir: &Path) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let p = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(err)?;
    let mask = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_DELETE
        | libc::IN_MOVE_SELF
        | libc::IN_DELETE_SELF
        | libc::IN_ONLYDIR
        | libc::IN_DONT_FOLLOW;
    if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), p.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}
fn worker(
    greeter: bool,
    dir: Option<PathBuf>,
    state: Arc<(Mutex<Snapshot>, Condvar)>,
    notify: Arc<OwnedFd>,
) {
    // Watch before loading to avoid a lost atomic replacement at startup.
    let watch = if !greeter {
        dir.as_deref().and_then(|p| watch_dir(p).ok())
    } else {
        None
    };
    let mut previous: Option<Source> = None;
    let mut previous_lock: Option<Source> = None;
    let mut revision = 0u64;
    loop {
        let started = Instant::now();
        let selected = source(greeter, dir.as_deref());
        let mut next = None;
        let mut clear = false;
        if let Some((s, f)) = selected {
            if previous.as_ref() != Some(&s) {
                match bounded(f, MAX_FILE).and_then(decode) {
                    Ok(pixels) => {
                        revision = revision.wrapping_add(1).max(1);
                        next = Some(Arc::new(Image {
                            revision,
                            fit: s.fit,
                            pixels,
                        }));
                        previous = Some(s);
                    }
                    Err(e) => {
                        eprintln!("native static wallpaper: decode failed: {e}");
                        previous = Some(s);
                        clear = true;
                    }
                }
            }
        } else {
            previous = None;
            clear = true;
        }
        // Predecode the custom lock image on this existing worker. Do not
        // open user files in the greeter and do not duplicate the default.
        let selected_lock = if greeter { None } else { dir.as_deref().and_then(lock_source) };
        let mut lock_changed = false;
        let mut next_lock = None;
        match selected_lock {
            Some((source, file)) if previous_lock.as_ref() != Some(&source) => {
                lock_changed = true;
                if let Ok(pixels) = bounded(file, MAX_FILE).and_then(decode) {
                    revision = revision.wrapping_add(1).max(1);
                    next_lock = Some(Arc::new(Image { revision, fit: Fit::Cover, pixels }));
                }
                previous_lock = Some(source);
            }
            None if previous_lock.take().is_some() => { lock_changed = true; }
            _ => {}
        }
        {
            let (lock, cv) = &*state;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if lock_changed {
                st.lock_image = next_lock;
                let one = 1u64.to_ne_bytes();
                unsafe { libc::write(notify.as_raw_fd(), one.as_ptr().cast(), 8); }
            }
            if let Some(image) = next {
                eprintln!(
                    "native static wallpaper: ready revision={} size={}x{} decode_ms={}",
                    image.revision,
                    image.pixels.width(),
                    image.pixels.height(),
                    started.elapsed().as_millis()
                );
                st.image = Some(image);
                let one = 1u64.to_ne_bytes();
                unsafe {
                    libc::write(notify.as_raw_fd(), one.as_ptr().cast(), 8);
                }
            } else if clear && st.image.take().is_some() {
                st.paints_desktop = false;
                let one = 1u64.to_ne_bytes();
                unsafe {
                    libc::write(notify.as_raw_fd(), one.as_ptr().cast(), 8);
                }
            }
            st.attempted = true;
            cv.notify_all();
        }
        let Some(watch) = &watch else { break };
        // Block in inotify; no idle timers. Coalesced atomic publications.
        let mut events = [0u8; 4096];
        let n = unsafe { libc::read(watch.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        let mut offset = 0usize;
        let mut reload = false;
        while offset + std::mem::size_of::<libc::inotify_event>() <= n as usize {
            let ev = unsafe {
                std::ptr::read_unaligned(events.as_ptr().add(offset).cast::<libc::inotify_event>())
            };
            offset += std::mem::size_of::<libc::inotify_event>();
            let end = offset.saturating_add(ev.len as usize);
            if end > n as usize {
                break;
            }
            let name = &events[offset..end];
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            reload |= name == RECORD.as_bytes()
                || name == LEGACY.as_bytes()
                || name == LOCK_RECORD.as_bytes()
                || name == b"paper.ini"
                || ev.mask & libc::IN_Q_OVERFLOW != 0;
            offset = end;
        }
        if !reload {
            // unrelated files: next iteration only checks metadata, no decode
            continue;
        }
    }
}
pub(crate) fn start(greeter: bool) {
    if std::env::var_os("TYPHON_NATIVE_STATIC_WALLPAPER").is_some_and(|s| s == "0") {
        return;
    }
    if MANAGER.get().is_some() {
        return;
    }
    let dir = if greeter { None } else { config_dir() };
    if let Some(p) = &dir {
        let _ = fs::create_dir_all(p);
    }
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return;
    }
    let read = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let write = read.clone();
    let state = Arc::new((
        Mutex::new(Snapshot {
            image: None,
            lock_image: None,
            attempted: false,
            upload_failed: None,
            paints_desktop: false,
        }),
        Condvar::new(),
    ));
    let worker_state = state.clone();
    if std::thread::Builder::new()
        .name("static-wallpaper".into())
        .spawn(move || worker(greeter, dir, worker_state, write))
        .is_ok()
    {
        let _ = MANAGER.set(Manager {
            state,
            notice: read,
        });
    }
}
pub(crate) fn enabled() -> bool {
    MANAGER.get().is_some()
}
pub(crate) fn has_lock_override() -> bool {
    MANAGER.get().is_some_and(|manager| {
        let (state, _) = &*manager.state;
        state.lock().is_ok_and(|snapshot| snapshot.lock_image.is_some())
    })
}
/// Whether the desktop's wallpaper comes from here, not from the shell's
/// surface. `fd` becomes readable whenever the answer may have changed.
pub(crate) fn paints_desktop() -> bool {
    MANAGER.get().is_some_and(|manager| {
        let (state, _) = &*manager.state;
        state.lock().is_ok_and(|snapshot| snapshot.paints_desktop)
    })
}
pub(super) fn note_upload(revision: u64, uploaded: bool) {
    let Some(manager) = MANAGER.get() else { return };
    if manager.state.0.lock().is_ok_and(|mut snapshot| snapshot.note_upload(revision, uploaded)) {
        let one = 1u64.to_ne_bytes();
        unsafe { libc::write(manager.notice.as_raw_fd(), one.as_ptr().cast(), 8) };
    }
}
pub(crate) fn fd() -> Option<RawFd> {
    Some(MANAGER.get()?.notice.as_raw_fd())
}
pub(crate) fn drain() -> bool {
    let Some(m) = MANAGER.get() else { return false };
    let mut count = 0u64;
    unsafe { libc::read(m.notice.as_raw_fd(), (&mut count as *mut u64).cast(), 8) == 8 }
}
pub(super) fn latest(wait: bool, locked: bool) -> Option<Arc<Image>> {
    let m = MANAGER.get()?;
    let (lock, cv) = &*m.state;
    let st = lock.lock().ok()?;
    let st = if wait && !st.attempted {
        cv.wait_timeout_while(st, Duration::from_millis(120), |s| !s.attempted)
            .ok()?
            .0
    } else {
        st
    };
    if locked { st.lock_image.clone().or_else(|| st.image.clone()) } else { st.image.clone() }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_lock_selection_is_independent_and_empty_means_follow() {
        let dir = std::env::temp_dir().join(format!("typhon-lock-wallpaper-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("wallpaper.png");
        fs::write(&image, b"test").unwrap();
        let record = dir.join(LOCK_RECORD);
        fs::write(&record, serde_json::json!({"version":1,"source":image}).to_string()).unwrap();
        let (source, _) = lock_source(&dir).unwrap();
        assert_eq!(source.path, image);
        assert_eq!(source.fit, Fit::Cover);
        fs::write(&record, r#"{"version":1,"source":""}"#).unwrap();
        assert!(lock_source(&dir).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn synced_wallpaper_owner_ignores_only_outer_whitespace() {
        let matches = |a: &[u8], b: &[u8]| matching_wallpaper_owner(Some(a), Some(b));
        assert!(matches(b"agony:1000\n", b"agony:1000"));
        assert!(matches(b" alice:1000\r\n", b"alice:1000"));
        assert!(!matches(b"alice:1000", b"alice:1001"));
        assert!(!matches(b"alice:1000", b"bob:1000"));
        assert!(!matches(b"alice: 1000", b"alice:1000"));
        assert!(!matches(b" \n", b""));
        assert!(!matches(b"\xff", b"\xff"));
        assert!(!matching_wallpaper_owner(None, Some(b"alice:1000")));
        assert!(!matching_wallpaper_owner(Some(b"alice:1000"), None));
    }

    #[test]
    fn first_launch_migrates_configured_image_and_fit() {
        let tmp =
            std::env::temp_dir().join(format!("typhon-wallpaper-migration-{}", std::process::id()));
        let dir = tmp.join("AstreaOS/Paper/wallpapers");
        fs::create_dir_all(&dir).unwrap();
        let selected = dir.join("selected.png");
        fs::write(&selected, b"image").unwrap();
        let cfg=b"[wallpaper]\nversion=2\nlogicalId=astrea%3A%2F%2Fwallpaper%2Fuser%2Fselected\nfit=contain\n";
        let result = migrate_paper_selection(cfg, Some(&tmp)).unwrap();
        assert_eq!(result.source, selected);
        assert_eq!(result.fit, Fit::Contain);
        assert!(
            migrate_paper_selection(
                b"[wallpaper]\nversion=2\nlogicalId=astrea%3A%2F%2Fwallpaper%2Fuser%2Fmissing\n",
                Some(&tmp)
            )
            .is_none()
        );
        assert!(catalog_path(&dir, "../selected").is_none());
        fs::remove_dir_all(tmp).unwrap();
    }
    #[test]
    fn bounded_dimensions() {
        assert!(dimensions(1920, 1080).is_ok());
        assert!(dimensions(8192, 8192).is_err());
        assert!(dimensions(0, 1).is_err());
    }
    #[test]
    fn png_decode_and_fit() {
        let mut data = Vec::new();
        {
            let mut e = png::Encoder::new(&mut data, 2, 1);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()
                .unwrap()
                .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255])
                .unwrap();
        }
        let pixels = decode(data).unwrap();
        let image = Image {
            revision: 1,
            fit: Fit::Stretch,
            pixels,
        };
        assert_eq!(
            &*image.raster(2, 1).unwrap(),
            &[255, 0, 0, 255, 0, 255, 0, 255]
        );
        assert_eq!(image.raster(4, 4).unwrap().len(), 64);
    }
    #[test]
    fn fit_contains_opaque_letterbox() {
        let mut pixels = Pixmap::new(2, 1).unwrap();
        pixels.fill(sk::Color::WHITE);
        let image = Image {
            revision: 1,
            fit: Fit::Contain,
            pixels,
        };
        let raster = image.raster(4, 4).unwrap();
        assert_eq!(&raster[..4], &[8, 10, 14, 255]);
        assert_eq!(&raster[16..20], &[255, 255, 255, 255]);
    }
    #[test]
    fn paints_the_desktop_only_with_an_image_that_reached_the_gpu() {
        let image = |revision| {
            Some(Arc::new(Image {
                revision,
                fit: Fit::Cover,
                pixels: Pixmap::new(1, 1).unwrap(),
            }))
        };
        // Decoded is not enough: the CPU scanout backends never upload.
        let mut snapshot = Snapshot {
            image: image(1),
            lock_image: image(2),
            attempted: true,
            upload_failed: None,
            paints_desktop: false,
        };
        // The lock screen's image says nothing about the desktop.
        assert!(!snapshot.note_upload(2, true));
        assert!(!snapshot.paints_desktop);
        assert!(snapshot.note_upload(1, true));
        assert!(!snapshot.note_upload(1, true));
        assert!(snapshot.paints_desktop);

        // One output failing is enough, whichever comes first.
        snapshot.image = image(3);
        assert!(snapshot.paints_desktop);
        assert!(snapshot.note_upload(3, false));
        assert!(!snapshot.note_upload(3, true));
        assert!(!snapshot.note_upload(2, false));
        assert!(!snapshot.note_upload(3, true));
        assert!(!snapshot.paints_desktop);

        snapshot.image = image(4);
        assert!(snapshot.note_upload(4, true));
        assert!(snapshot.paints_desktop);
    }
    #[test]
    fn rejects_unknown_format() {
        assert!(decode(vec![1, 2, 3]).is_err());
    }
}
