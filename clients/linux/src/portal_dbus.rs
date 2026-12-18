//! Wayland backends over xdg-desktop-portal (Linux only): ScreenCast capture
//! (frames from PipeWire), RemoteDesktop input for drive mode, and the
//! GlobalShortcuts stop shortcut.
//!
//! Never run on real Linux by its author: cross-checked from macOS. Needs a
//! portal backend (GNOME, KDE, wlroots, Hyprland) and, for frames, the
//! `pipewire` feature.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use freefall_client_core::backend::{Capture, Frame, Input};
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{DisplayInfo, Mode};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::input::{self, Op};
use crate::keysyms;
use crate::monitor;
use crate::pixels::{self, Canvas, PixelFormat};
use crate::portal::{self, DESTINATION, OBJECT, Stream};

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("portal: {err}")
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

/// One portal session on the session bus (closed when dropped).
pub struct Portal {
    conn: Connection,
    tokens: u32,
}

/// A portal method call itself (not the user's answer) must not hang.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a Response may take: the user may be looking at a picker.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// The file the portal's restore data (its saved selection) lives in, under
/// `~/.freefall`. A full-screen session asks the portal to persist its
/// selection (`persist_mode`) and replays the stored restore data when
/// there is any: `Start` then restores the last pick — every screen, full
/// size — without showing a dialog. The first launch shows the picker once
/// and stores what it returned.
const RESTORE_FILE: &str = "restore-data";

fn restore_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(std::path::Path::new(&home).join(".freefall").join(RESTORE_FILE))
}

/// A D-Bus serialization context at the start of a buffer.
fn ctxt() -> zbus::zvariant::serialized::Context {
    zbus::zvariant::serialized::Context::new_dbus(zbus::zvariant::LE, 0)
}

/// Serialize a value to bytes, or fail with its error text.
fn to_bytes(value: &OwnedValue) -> Result<Vec<u8>, String> {
    zbus::zvariant::to_bytes(ctxt(), value)
        .map(|data| data.bytes().to_vec())
        .map_err(|e| format!("restore data: {e}"))
}

/// The stored restore data, if any. Opaque: the backend's own value goes
/// back verbatim, so its signature and version stay whatever the portal
/// sent.
fn load_restore_data() -> Option<OwnedValue> {
    let bytes = std::fs::read(restore_path()?).ok()?;
    let data = zbus::zvariant::serialized::Data::new(bytes, ctxt());
    data.deserialize::<OwnedValue>().ok().map(|(value, _)| value)
}

/// Store restore data for the next launch.
fn save_restore_data(value: &OwnedValue) -> Result<(), String> {
    let path = restore_path().ok_or("no HOME for the portal restore data")?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, to_bytes(value)?).map_err(|e| format!("restore data: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// The smallest rectangle covering all of these `[x, y, w, h]` boxes.
fn union_bounds(boxes: &[[f64; 4]]) -> [f64; 4] {
    let x0 = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y0 = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let x1 = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
    let y1 = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max);
    [x0, y0, x1 - x0, y1 - y0]
}

impl Portal {
    pub fn connect() -> Result<Portal, String> {
        let conn = zbus::blocking::connection::Builder::session()
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        Ok(Portal { conn, tokens: 0 })
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("freefall_{}_{}", std::process::id(), self.tokens)
    }

    /// Call a portal method that answers through a Request object, and wait
    /// for its Response (the user may be looking at a dialog).
    fn request<B>(
        &self,
        iface: &str,
        method: &str,
        token: &str,
        body: &B,
    ) -> Result<HashMap<String, OwnedValue>, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let unique = self
            .conn
            .unique_name()
            .ok_or("no unique name on the session bus")?
            .to_string();
        let path = portal::request_path(&unique, token);
        let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&self.conn)
            .destination(DESTINATION)
            .map_err(e)?
            .path(path)
            .map_err(e)?
            .interface("org.freedesktop.portal.Request")
            .map_err(e)?
            .cache_properties(CacheProperties::No)
            .build()
            .map_err(e)?;
        // Subscribe before the call so the Response can not be missed; wait
        // for it on a helper thread so a portal that never answers times out.
        let mut responses = proxy.receive_signal("Response").map_err(e)?;
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("freefall-portal-response".into())
            .spawn(move || {
                let _ = answer.send(responses.next());
            })
            .map_err(|err| format!("portal thread: {err}"))?;
        self.conn
            .call_method(Some(DESTINATION), OBJECT, Some(iface), method, body)
            .map_err(e)?;
        let msg = match answered.recv_timeout(RESPONSE_TIMEOUT) {
            Ok(Some(msg)) => msg,
            Ok(None) => return Err("the portal went away".into()),
            Err(_) => {
                return Err(format!(
                    "the portal did not answer {method} within {} s",
                    RESPONSE_TIMEOUT.as_secs()
                ));
            }
        };
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(e)?;
        portal::response(code)?;
        Ok(results)
    }

    fn session_handle(results: &HashMap<String, OwnedValue>) -> Result<OwnedObjectPath, String> {
        let v = results.get("session_handle").ok_or("no session handle")?;
        let s: String = match &**v {
            Value::Str(s) => s.to_string(),
            Value::ObjectPath(p) => p.to_string(),
            _ => return Err("bad session handle".into()),
        };
        OwnedObjectPath::try_from(s).map_err(e)
    }

    fn create_session(&mut self, iface: &str) -> Result<OwnedObjectPath, String> {
        let token = self.token();
        let session_token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        o.insert("session_handle_token", Value::from(session_token.as_str()));
        let r = self.request(iface, "CreateSession", &token, &(o,))?;
        Self::session_handle(&r)
    }

    /// Start a screencast (and, for drive mode, remote input in the same
    /// session). Full-screen sessions ask for every monitor and ask the
    /// portal to remember the pick (`persist_mode`), and replay the stored
    /// restore data when there is one: `Start` then captures the same
    /// screens, full size, with no dialog. The first launch shows the
    /// compositor's picker once and stores what it returned.
    pub fn start(mut self, private: bool, remote: bool) -> Result<PortalSession, String> {
        const SC: &str = "org.freedesktop.portal.ScreenCast";
        const RD: &str = "org.freedesktop.portal.RemoteDesktop";
        // Full screen: every monitor, and remembered for later launches.
        // A RemoteDesktop session cannot persist (the portal refuses
        // persist_mode on one), so drive mode replays the stored restore
        // data instead: the first launch shows the picker once, and every
        // later launch — including this client's restarts — is silent.
        let remember = !private && !remote;
        let session = self.create_session(if remote { RD } else { SC })?;
        let handle = ObjectPath::from(&session);
        if remote {
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Value::from(token.as_str()));
            o.insert("types", Value::from(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER));
            self.request(RD, "SelectDevices", &token, &(&handle, o))?;
        }
        let mut select = |with_cursor: bool| {
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Value::from(token.as_str()));
            o.insert("types", Value::from(portal::source_type(private)));
            o.insert("multiple", Value::from(!private));
            if with_cursor {
                o.insert("cursor_mode", Value::from(portal::CURSOR_EMBEDDED));
            }
            if let Some(rd) = load_restore_data() {
                // Restore the last pick without a dialog even when the
                // session cannot persist (drive mode).
                o.insert("restore_data", Value::from(rd));
            }
            if remember {
                // 2: persist until explicitly revoked.
                o.insert("persist_mode", Value::from(2u32));
            }
            self.request(SC, "SelectSources", &token, &(&handle, o))
        };
        if select(true).is_err() {
            // Some backends do not offer an embedded cursor: ask without it.
            select(false)?;
        }
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        let results = self.request(if remote { RD } else { SC }, "Start", &token, &(&handle, "", o))?;
        let streams = results.get("streams").map(|v| parse_streams(v)).unwrap_or_default();
        let mut all = streams.into_iter();
        let first = all.next().ok_or("the portal started no stream")?;
        if private && first.source_type.is_some_and(|t| t != portal::SOURCE_WINDOW) {
            return Err("Private mode needs a window, and a whole screen was picked".into());
        }
        let mut streams = vec![first];
        streams.extend(all);
        if let Some(rd) = results.get("restore_data") {
            // The portal hands back its saved pick; keep it verbatim so the
            // next launch skips the dialog (drive sessions cannot persist,
            // so this file is their only memory).
            let _ = save_restore_data(rd);
        }
        let fd: OwnedFd = self
            .conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some(SC),
                "OpenPipeWireRemote",
                &(&handle, Options::new()),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let stream = streams[0].clone();
        Ok(PortalSession {
            conn: self.conn,
            handle: session,
            streams,
            stream,
            fd: Some(fd),
        })
    }
}

fn parse_streams(v: &Value) -> Vec<Stream> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::U32(node)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut stream = Stream {
            node: *node,
            ..Default::default()
        };
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            let pair = |v: &Value| match v {
                Value::Structure(p) => match p.fields() {
                    [Value::I32(a), Value::I32(b)] => Some([*a, *b]),
                    _ => None,
                },
                _ => None,
            };
            match (k, val) {
                (Value::Str(k), v) if k.as_str() == "position" => stream.position = pair(v),
                (Value::Str(k), v) if k.as_str() == "size" => stream.size = pair(v),
                (Value::Str(k), Value::U32(t)) if k.as_str() == "source_type" => stream.source_type = Some(*t),
                (Value::Str(k), Value::U64(n)) if k.as_str() == "pipewire-serial" => stream.serial = Some(*n),
                _ => {}
            }
        }
        out.push(stream);
    }
    out
}

/// BindShortcuts results: `shortcuts` is `a(sa{sv})`; each id with its
/// `trigger_description` (empty when the compositor gives none).
fn parse_shortcuts(v: &Value) -> Vec<(String, String)> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::Str(id)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut trigger = String::new();
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            if let (Value::Str(k), Value::Str(t)) = (k, val)
                && k.as_str() == "trigger_description"
            {
                trigger = t.to_string();
            }
        }
        out.push((id.to_string(), trigger));
    }
    out
}

/// A started screencast (and remote desktop) session.
pub struct PortalSession {
    conn: Connection,
    handle: OwnedObjectPath,
    /// Every stream the portal started: one per monitor in full screen.
    /// The first one is also [`PortalSession::stream`] (Private mode and
    /// drive-mode input act on it).
    pub streams: Vec<Stream>,
    pub stream: Stream,
    /// The PipeWire remote; taken by the frame sources.
    pub fd: Option<OwnedFd>,
}

impl PortalSession {
    /// The top-left of the union of all streams in the compositor's logical
    /// space: the virtual screen's origin.
    pub fn origin(&self) -> [i32; 2] {
        let mut xy: Option<[i32; 2]> = None;
        for s in &self.streams {
            if let Some([x, y]) = s.position {
                xy = Some(match xy {
                    Some([mx, my]) => [mx.min(x), my.min(y)],
                    None => [x, y],
                });
            }
        }
        xy.unwrap_or([0, 0])
    }

    fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some("org.freedesktop.portal.RemoteDesktop"),
                method,
                body,
            )
            .map(|_| ())
            .map_err(e)
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        let _ = self.conn.call_method(
            Some(DESTINATION),
            &self.handle,
            Some("org.freedesktop.portal.Session"),
            "Close",
            &(),
        );
    }
}

// ------------------------------------------------------------------ frames

/// The newest frame PipeWire delivered.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

pub trait FrameSource {
    fn latest(&self) -> Option<RawFrame>;
}

/// Capture over the portal's streams: one frame source per monitor. In
/// full screen every stream is composited into a single virtual-screen
/// frame, so the model sees (and clicks on) all screens as one image.
pub struct PortalCapture {
    session: Rc<PortalSession>,
    /// One frame source per portal stream (one per monitor).
    frames: Vec<(Stream, Box<dyn FrameSource>)>,
    /// Private mode: the app instance the user picked the window for.
    target: Option<TargetBinding>,
}

impl PortalCapture {
    pub fn new(
        session: Rc<PortalSession>,
        frames: Vec<(Stream, Box<dyn FrameSource>)>,
        target: Option<TargetBinding>,
    ) -> Self {
        PortalCapture {
            session,
            frames,
            target,
        }
    }

    fn frame_size(&self) -> Option<[u32; 2]> {
        self.frames.first()?.1.latest().map(|f| [f.width, f.height])
    }

    /// Every stream's bounds `[x, y, w, h]` in logical points.
    fn stream_bounds(&self) -> Option<Vec<[f64; 4]>> {
        let mut out = Vec::new();
        for (s, f) in &self.frames {
            let size = f.latest().map(|f| [f.width, f.height]);
            out.push(s.bounds(size)?);
        }
        (!out.is_empty()).then_some(out)
    }

    fn bounds(&self) -> Option<[f64; 4]> {
        let bs = self.stream_bounds()?;
        if self.target.is_some() {
            // A window stream is its own display: origin at 0,0.
            let b = bs.first()?;
            return Some([0.0, 0.0, b[2], b[3]]);
        }
        // Full screen: the smallest rectangle covering every monitor.
        Some(union_bounds(&bs))
    }

    /// One frame of the whole virtual screen: every monitor's stream pasted
    /// onto a black canvas at its position. A stream whose frame has not
    /// arrived yet stays black; coordinates map linearly onto the union of
    /// the monitors, so a click at any point lands on the right screen.
    fn grab_virtual(&mut self, plan: &CapturePlan) -> Result<Frame, String> {
        let bounds = self.bounds().ok_or("unknown stream size")?;
        let (stream, source) = self.frames.first().ok_or("no portal stream")?;
        let first = source.latest().ok_or("no frame from the compositor yet")?;
        let sb = stream
            .bounds(Some([first.width, first.height]))
            .ok_or("stream without size")?;
        let sx = first.width as f64 / sb[2].max(1.0);
        let sy = first.height as f64 / sb[3].max(1.0);
        let mut canvas = Canvas::black(
            ((bounds[2] * sx).round() as u32).max(1),
            ((bounds[3] * sy).round() as u32).max(1),
        );
        let clip = [0i64, 0, canvas.width as i64, canvas.height as i64];
        for (s, source) in &self.frames {
            let Some(f) = source.latest() else { continue };
            let Some(sb) = s.bounds(Some([f.width, f.height])) else {
                continue;
            };
            let rgb = pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
            let dx = ((sb[0] - bounds[0]) * sx).round() as i64;
            let dy = ((sb[1] - bounds[1]) * sy).round() as i64;
            canvas.paste(&rgb, f.width, f.height, dx, dy, clip);
        }
        if plan.keep.is_some() {
            return Err("Private mode without a window stream".into());
        }
        let canvas = canvas.fit_width(pixels::frame_width());
        Ok(Frame {
            jpeg: canvas.jpeg(pixels::JPEG_QUALITY)?,
            width: canvas.width,
            height: canvas.height,
            owner: None,
        })
    }
}

impl Capture for PortalCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        let Some(b) = self.bounds() else { return Vec::new() };
        // Buffer pixels per point, from the first stream (monitors on one
        // compositor share their scale).
        let scale = self
            .frames
            .first()
            .and_then(|(s, f)| {
                let f = f.latest()?;
                let sb = s.bounds(Some([f.width, f.height]))?;
                (sb[2] > 0.0).then_some(f.width as f64 / sb[2])
            })
            .unwrap_or(1.0);
        vec![DisplayInfo {
            id: 1,
            width_pt: b[2],
            height_pt: b[3],
            scale,
            origin: [b[0], b[1]],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| self.bounds()).flatten()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match self.target {
            Some(t) => portal::private_window(&self.session.stream, t, self.frame_size()),
            None => Vec::new(),
        }
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        // Several monitors: one virtual-screen canvas with every stream.
        if self.frames.len() > 1 && self.target.is_none() {
            return self.grab_virtual(plan);
        }
        let (stream, source) = self.frames.first().ok_or("no portal stream")?;
        let f = source.latest().ok_or("no frame from the compositor yet")?;
        let bounds = self.bounds().ok_or("unknown stream size")?;
        let rgb = pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
        let full = Canvas {
            width: f.width,
            height: f.height,
            rgb,
        };
        // The plan's region in buffer pixels (HiDPI buffers are larger than points).
        let region = [
            plan.region[0] - bounds[0],
            plan.region[1] - bounds[1],
            plan.region[2],
            plan.region[3],
        ];
        let r = pixels::to_canvas(region, [0.0, 0.0, bounds[2], bounds[3]], [f.width, f.height]);
        let mut canvas = Canvas::black(r[2].max(1) as u32, r[3].max(1) as u32);
        canvas.paste(&full.rgb, full.width, full.height, -r[0], -r[1], [0, 0, r[2], r[3]]);
        let owner = match (plan.keep.is_some(), self.target) {
            (false, _) => None,
            // The compositor streams only the picked window.
            (true, Some(t)) if stream.source_type == Some(portal::SOURCE_WINDOW) => Some(t),
            (true, _) => return Err("Private mode without a window stream".into()),
        };
        let canvas = canvas.fit_width(pixels::frame_width());
        Ok(Frame {
            jpeg: canvas.jpeg(pixels::JPEG_QUALITY)?,
            width: canvas.width,
            height: canvas.height,
            owner,
        })
    }

}

// ------------------------------------------------------------------ drive-mode input

/// RemoteDesktop portal input for drive mode (the user allowed it in the
/// compositor's dialog).
pub struct RemoteInput {
    session: Rc<PortalSession>,
    /// Whether the session was started for one window (Private mode).
    /// Kept so a re-created session asks for the same thing.
    private: bool,
}

impl RemoteInput {
    pub fn new(session: Rc<PortalSession>, private: bool) -> Self {
        RemoteInput { session, private }
    }

    /// The portal drops sessions when the compositor reconfigures (a monitor
    /// power event, an output change) even though the streams we captured
    /// keep flowing: later posts then fail with `AccessDenied: Invalid
    /// session`. Build a fresh drive session; the stored restore data and
    /// the granted permissions make it silent.
    fn recreate(&mut self) -> Result<(), String> {
        let session = Portal::connect()?.start(self.private, true)?;
        self.session = Rc::new(session);
        Ok(())
    }
}

impl Input for RemoteInput {
    fn name(&self) -> &'static str {
        "portal-remote-desktop"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.post(events, mode, target);
        }
        match self.post_drive(events, target) {
            Err(err)
                if err.contains("Invalid session") || err.contains("AccessDenied") =>
            {
                // The session is gone (compositor reconfiguration); rebuild
                // it and retry the whole event list once.
                eprintln!("freefall: portal input session was dropped ({err}); re-created it");
                self.recreate()?;
                self.post_drive(events, target)
            }
            result => result,
        }
    }
}

impl RemoteInput {
    fn post_drive(
        &mut self,
        events: &[PlannedEvent],
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        let s = &self.session;
        let handle = ObjectPath::from(&s.handle);
        // Coordinates are global points; the virtual screen starts at the
        // union of the monitors, not at the first stream.
        let origin = s.origin();
        for op in input::ops(events)? {
            match op {
                Op::Motion { x, y } => s.notify(
                    "NotifyPointerMotionAbsolute",
                    &(
                        &handle,
                        Options::new(),
                        s.stream.node,
                        x - origin[0] as f64,
                        y - origin[1] as f64,
                    ),
                )?,
                Op::Button { button, press } => s.notify(
                    "NotifyPointerButton",
                    &(&handle, Options::new(), keysyms::evdev_button(button), press as u32),
                )?,
                Op::Scroll { x_button, count } => {
                    let axis: u32 = if x_button >= 6 { 1 } else { 0 };
                    let steps = if x_button == 4 || x_button == 6 {
                        -(count as i32)
                    } else {
                        count as i32
                    };
                    s.notify("NotifyPointerAxisDiscrete", &(&handle, Options::new(), axis, steps))?
                }
                Op::Key { keysym, press } => s.notify(
                    "NotifyKeyboardKeysym",
                    &(&handle, Options::new(), keysym as i32, press as u32),
                )?,
                Op::Sleep { ms } => std::thread::sleep(std::time::Duration::from_millis(ms)),
            }
        }
        Ok("hid-events")
    }
}

// ------------------------------------------------------------------ stop shortcut

/// Bind the stop shortcut through the GlobalShortcuts portal and report its
/// activations from a thread. Fails when the portal backend lacks it.
pub fn start_shortcut_monitor(tx: Sender<monitor::Signal>) -> Result<(), String> {
    const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
    let mut p = Portal::connect()?;
    // An unsandboxed client must name an app id on the bus before it can bind
    // GlobalShortcuts; GNOME refuses with "An app id is required" (public
    // #906). Registering must be the connection's first portal call, and it
    // is best-effort: older portals have no Registry (monitor::bind_error).
    let app_id = monitor::app_id(std::env::var("FREEFALL_APP_ID").ok());
    let registered = p
        .conn
        .call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(app_id.as_str(), Options::new()),
        )
        .map(|_| ())
        .map_err(e);
    let session = p.create_session(GS)?;
    let token = p.token();
    let mut o = Options::new();
    o.insert("handle_token", Value::from(token.as_str()));
    let mut props: HashMap<&str, Value> = HashMap::new();
    let trigger = monitor::stop_trigger(std::env::var("FREEFALL_STOP_TRIGGER").ok());
    props.insert("description", Value::from("Stop Freefall (everything it is doing)"));
    props.insert("preferred_trigger", Value::from(trigger.as_str()));
    let shortcuts = vec![(monitor::STOP_SHORTCUT_ID, props)];
    let results = p
        .request(
            GS,
            "BindShortcuts",
            &token,
            &(ObjectPath::from(&session), shortcuts, "", o),
        )
        .map_err(|err| monitor::bind_error(err, &app_id, &registered))?;
    // Only a shortcut the compositor bound to real keys can stop the agent.
    let bound = results.get("shortcuts").map(|v| parse_shortcuts(v)).unwrap_or_default();
    monitor::bound_trigger(&bound).map_err(|err| monitor::bind_error(err, &app_id, &registered))?;
    let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&p.conn)
        .destination(DESTINATION)
        .map_err(e)?
        .path(OBJECT)
        .map_err(e)?
        .interface(GS)
        .map_err(e)?
        .cache_properties(CacheProperties::No)
        .build()
        .map_err(e)?;
    let activated = proxy.receive_signal("Activated").map_err(e)?;
    std::thread::Builder::new()
        .name("freefall-stop-shortcut".into())
        .spawn(move || {
            let _keep = (p, session.clone());
            for msg in activated {
                let Ok((handle, id, _ts, _o)) = msg
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
                else {
                    continue;
                };
                if handle != session {
                    continue;
                }
                if let Some(ev) = monitor::shortcut_activated(&id)
                    && tx.send(ev).is_err()
                {
                    return;
                }
            }
        })
        .map_err(|err| format!("shortcut thread: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streams(props: HashMap<&'static str, Value<'static>>) -> Vec<Stream> {
        parse_streams(&Value::Value(Box::new(Value::from(vec![(99u32, props)]))))
    }

    #[test]
    fn a_stream_keeps_its_pipewire_serial() {
        let props = HashMap::from([
            ("source_type", Value::from(portal::SOURCE_MONITOR)),
            ("pipewire-serial", Value::from(4242u64)),
        ]);
        let want = Stream {
            node: 99,
            source_type: Some(portal::SOURCE_MONITOR),
            serial: Some(4242),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }

    #[test]
    fn a_stream_without_a_serial_still_parses() {
        let props = HashMap::from([("size", Value::from((1920i32, 1080i32)))]);
        let want = Stream {
            node: 99,
            size: Some([1920, 1080]),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }

    #[test]
    fn the_virtual_screen_covers_every_monitor() {
        // Two side-by-side 2560x1440 monitors: the union spans both.
        assert_eq!(
            union_bounds(&[[0.0, 0.0, 2560.0, 1440.0], [2560.0, 0.0, 2560.0, 1440.0]]),
            [0.0, 0.0, 5120.0, 1440.0]
        );
        // A monitor above and right of the origin keeps the negative corner.
        assert_eq!(
            union_bounds(&[[0.0, 0.0, 100.0, 100.0], [-50.0, -20.0, 100.0, 100.0]]),
            [-50.0, -20.0, 150.0, 120.0]
        );
        // One monitor: the union is the monitor.
        assert_eq!(union_bounds(&[[10.0, 20.0, 300.0, 200.0]]), [10.0, 20.0, 300.0, 200.0]);
    }

    #[test]
    fn stored_restore_data_round_trips_verbatim() {
        // The backend's saved pick (portal-kde sends a (suv) tuple) must go
        // back byte-identical, or the portal ignores it and shows the picker.
        let pick = Value::from(("KDE", 3u32, 7u32)).try_to_owned().expect("owns");
        let bytes = to_bytes(&pick).expect("serializes");
        let data = zbus::zvariant::serialized::Data::new(bytes.clone(), ctxt());
        let back: OwnedValue = data.deserialize().expect("reads back").0;
        assert_eq!(to_bytes(&back).expect("reserializes"), bytes);
    }
}
