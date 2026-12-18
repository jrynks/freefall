//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends, InkItem, InkShape};
use crate::draw::{self, DrawShape, DrawSpec};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Freefall and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Freefall's brain holds the port.
pub const ANOTHER_FREEFALL: &str = "another Freefall is running, and its brain serves only the Freefall that started it, \
     so this run sent nothing. Close that Freefall first (on Windows, the \"Freefall brain\" window on the taskbar), \
     then start Freefall again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Freefall started the brain gets the
/// plain words; any other error stays as it is.
fn another_freefall(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_FREEFALL.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Frame mappings the client keeps for commands planned from older frames.
/// Fantum fork: a local model can take tens of seconds per turn (public runs
/// measured ~19 s of inference), and frames arrive about once a second, so a
/// 16-frame ring evicted the planned frame before its commands were
/// dispatched ("no_frame_mapping"). The mapping is a few dozen bytes, so a
/// large ring is cheap; 256 covers ~4 minutes at 1 frame/s.
const KEEP_FRAMES: usize = 256;
const KEEP_TABLES: usize = 8;

/// Phase 4 overlay limits (the protocol's on-screen cap) and the default
/// life of a drawing: an `ink.draw` event without a ttl lives 1200 ms (as on
/// macOS); a draw line lives `limits::LIFE_SECS`, then fades on its own
/// unless it carries `keep` (an answer card never fades).
const INK_MAX_ON_SCREEN: usize = draw::limits::MAX_ON_SCREEN;
const INK_DRAW_DEFAULT_TTL: Duration = Duration::from_millis(1200);
const DRAW_LIFE: Duration = Duration::from_secs(draw::limits::LIFE_SECS);

/// One drawing on the overlay: the item to render, its `@id` for replacement
/// and erasure, and when it goes away (None: kept until erased or cleared).
struct Drawing {
    item: InkItem,
    id: Option<String>,
    until: Option<Instant>,
}

/// Whether a drawing touches an `erase X Y W H` region (approximate: its
/// bounding primitives intersect the rect, as on macOS).
fn ink_touches(shape: &InkShape, x: f64, y: f64, w: f64, h: f64) -> bool {
    let inside = |px: f64, py: f64| px >= x && px <= x + w && py >= y && py <= y + h;
    match shape {
        InkShape::Circle { cx, cy, r } => {
            let nx = cx.clamp(x, x + w);
            let ny = cy.clamp(y, y + h);
            (cx - nx).powi(2) + (cy - ny).powi(2) <= r * r
        }
        InkShape::Rect { x: rx, y: ry, w: rw, h: rh }
        | InkShape::Ellipse { x: rx, y: ry, w: rw, h: rh } => {
            *rx < x + w && *rx + *rw > x && *ry < y + h && *ry + *rh > y
        }
        InkShape::Line { x1, y1, x2, y2 } | InkShape::Arrow { x1, y1, x2, y2 } => {
            inside(*x1, *y1) || inside(*x2, *y2)
        }
        InkShape::Polyline { points } => points.iter().any(|[px, py]| inside(*px, *py)),
        InkShape::Text { x: tx, y: ty, text } => {
            let tw = text.chars().count() as f64 * 8.0;
            *tx + tw >= x && *tx <= x + w && *ty >= y - 14.0 && *ty <= y + h + 6.0
        }
    }
}

/// The activity badge (the Phase 4 overlay): while the brain plans or the
/// client runs commands, a coloured dot and a short label sit in the top
/// right corner of the screen, and disappear when the task ends or the user
/// stops the session. Amber while thinking, green while acting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Thinking,
    Working,
}

impl Status {
    fn badge(self) -> (&'static str, &'static str) {
        match self {
            Status::Thinking => ("#F2A93B", "Fantum is thinking..."),
            Status::Working => ("#3FB950", "Fantum is working..."),
        }
    }
}

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
    /// Phase 4: drawings on the overlay with their expiry (`None`: until
    /// cleared or the task ends), and the frame size their coordinates are in.
    ink: Vec<Drawing>,
    ink_frame: [u32; 2],
    /// The activity badge, while the session is busy (see [`Status`]).
    status: Option<Status>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stopped: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            refusals: Vec::new(),
            ink: Vec::new(),
            ink_frame: [0, 0],
            status: None,
        }
    }

    // ------------------------------------------------------------ overlay ink

    /// Put a drawing on the overlay until `until` (None: until cleared),
    /// dropping the oldest past the on-screen cap. A client without an
    /// overlay keeps nothing and the drawing is acknowledged as a noop.
    fn add_ink(&mut self, item: InkItem, until: Option<Instant>) -> Result<bool, String> {
        self.expire_ink()?;
        if self.b.overlay.is_none() {
            return Ok(false);
        }
        self.ink.push(Drawing {
            item,
            id: None,
            until,
        });
        self.evict_over_cap();
        self.render_ink()
    }

    /// Put a whole drawn group (a card is a wash plus text) on the overlay
    /// under one `@id`: a later line with the same id replaces the group.
    fn add_drawings(
        &mut self,
        items: Vec<InkItem>,
        id: Option<String>,
        until: Option<Instant>,
    ) -> Result<(), String> {
        self.expire_ink()?;
        if self.b.overlay.is_none() {
            return Ok(());
        }
        if let Some(id) = &id {
            self.ink.retain(|d| d.id.as_deref() != Some(id.as_str()));
        }
        self.ink.extend(items.into_iter().map(|item| Drawing { item, id: id.clone(), until }));
        self.evict_over_cap();
        self.render_ink()?;
        Ok(())
    }

    /// Drop the oldest drawing that is not kept until the set fits the cap.
    fn evict_over_cap(&mut self) {
        while self.ink.len() > INK_MAX_ON_SCREEN {
            let idx = self.ink.iter().position(|d| d.until.is_some()).unwrap_or(0);
            self.ink.remove(idx);
        }
    }

    /// The activity badge: a coloured dot with a label to its left, in the
    /// top right corner of the current frame. Empty until a frame size is
    /// known, so a badge never lands at a guessed position.
    fn status_items(&self) -> Vec<InkItem> {
        let Some(status) = self.status else { return Vec::new() };
        let [w, h] = self.ink_frame;
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let (color, text) = status.badge();
        // A rough server-font width (~8 px per character) so the label sits
        // left of the dot without measuring it.
        let x_text = ((w as f64) - 48.0 - (text.len() as f64) * 8.0).max(8.0);
        let color = Some(color.to_string());
        vec![
            InkItem {
                shape: InkShape::Text { x: x_text, y: 22.0, text: text.to_string() },
                color: color.clone(),
                width: None,
            },
            InkItem {
                shape: InkShape::Circle { cx: (w as f64) - 28.0, cy: 30.0, r: 9.0 },
                color,
                width: None,
            },
        ]
    }

    fn render_ink(&mut self) -> Result<bool, String> {
        let mut items: Vec<InkItem> = self.ink.iter().map(|d| d.item.clone()).collect();
        items.extend(self.status_items());
        match self.b.overlay.as_mut() {
            Some(o) => {
                o.render(&items, self.ink_frame)?;
                Ok(!items.is_empty())
            }
            None => Ok(false),
        }
    }

    /// Show or update the activity badge (the brain's labels and the command
    /// queue drive it; [`Self::clear_status`] takes it down).
    fn set_status(&mut self, status: Status) -> Result<(), String> {
        self.status = Some(status);
        self.render_ink()?;
        Ok(())
    }

    fn clear_status(&mut self) {
        self.status = None;
    }

    /// Drop expired drawings; redraw when any went away. True: the overlay changed.
    fn expire_ink(&mut self) -> Result<bool, String> {
        let now = Instant::now();
        let before = self.ink.len();
        self.ink.retain(|d| d.until.map_or(true, |u| u > now));
        if self.ink.len() != before {
            self.render_ink()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Erase every drawing (task end, `ink clear`, the brain's `clear`).
    fn clear_ink(&mut self) -> Result<(), String> {
        self.ink.clear();
        match self.b.overlay.as_mut() {
            Some(o) => o.clear(),
            None => Ok(()),
        }
    }

    /// An `ink.draw` event from the server (the inspect highlight, live
    /// marks). Unknown shapes are ignored, as an overlay cannot draw them.
    fn on_ink_draw(&mut self, i: &InkDraw) -> Result<(), String> {
        let num = |k: &str| i.params.get(k).and_then(|v| v.as_f64());
        let shape = match i.shape.as_str() {
            "clear" => return self.clear_ink(),
            "circle" => match (num("x"), num("y"), num("r")) {
                (Some(x), Some(y), Some(r)) => InkShape::Circle { cx: x, cy: y, r },
                _ => return Ok(()),
            },
            "rect" | "highlight" | "box" => match (num("x"), num("y"), num("w"), num("h")) {
                (Some(x), Some(y), Some(w), Some(h)) => InkShape::Rect { x, y, w, h },
                _ => return Ok(()),
            },
            "arrow" | "line" => match (num("x1"), num("y1"), num("x2"), num("y2")) {
                (Some(x1), Some(y1), Some(x2), Some(y2)) => InkShape::Arrow { x1, y1, x2, y2 },
                _ => return Ok(()),
            },
            "text" => match (num("x"), num("y"), i.params.get("text").and_then(|v| v.as_str())) {
                (Some(x), Some(y), Some(t)) => InkShape::Text { x, y, text: t.to_string() },
                _ => return Ok(()),
            },
            _ => return Ok(()),
        };
        let ttl = i.ttl_ms.map(Duration::from_millis).unwrap_or(INK_DRAW_DEFAULT_TTL);
        self.add_ink(
            InkItem {
                shape,
                color: i.color.clone(),
                width: None,
            },
            Some(Instant::now() + ttl),
        )?;
        Ok(())
    }

    /// A draw line (the full grammar). Returns the wire result: `via`
    /// `overlay` when something was drawn, `noop` without an overlay.
    fn run_draw(&mut self, spec: &DrawSpec) -> Result<Value, String> {
        let drawn = self.b.overlay.is_some();
        let via = || {
            json!({ "via": if drawn { "overlay" } else { "noop" } })
        };
        if !drawn {
            return Ok(via());
        }
        match spec.shape {
            DrawShape::Clear => {
                let ids: Vec<String> = self.ink.iter().filter_map(|d| d.id.clone()).collect();
                self.clear_ink()?;
                if !ids.is_empty() {
                    self.send_draw_event("cleared", ids)?;
                }
                return Ok(via());
            }
            DrawShape::Erase => {
                let mut removed: Vec<String> = Vec::new();
                match &spec.id {
                    Some(id) => {
                        let before = self.ink.len();
                        self.ink.retain(|d| d.id.as_deref() != Some(id.as_str()));
                        if self.ink.len() < before {
                            removed.push(id.clone());
                        }
                    }
                    None => {
                        let (x, y, w, h) = (
                            spec.nums[0] as f64,
                            spec.nums[1] as f64,
                            spec.nums[2] as f64,
                            spec.nums[3] as f64,
                        );
                        self.ink.retain(|d| {
                            let hit = ink_touches(&d.item.shape, x, y, w, h);
                            if hit && let Some(id) = &d.id {
                                removed.push(id.clone());
                            }
                            !hit
                        });
                    }
                }
                self.render_ink()?;
                if !removed.is_empty() {
                    self.send_draw_event("cleared", removed)?;
                }
                return Ok(via());
            }
            _ => {}
        }
        let items = self.compose_draw(spec)?;
        let kept = spec.keep || spec.shape == DrawShape::Answer;
        if kept && self.ink.iter().filter(|d| d.until.is_none()).count() >= draw::limits::MAX_KEPT {
            return Err(format!(
                "draw_limit: {} drawings are kept; erase one first",
                draw::limits::MAX_KEPT
            ));
        }
        let until = if kept { None } else {
            Some(Instant::now() + DRAW_LIFE)
        };
        self.add_drawings(items, spec.id.clone(), until)?;
        Ok(via())
    }

    /// Tell the brain the user's drawings went away (draw.event, `by`
    /// `client`), so its planner stops referring to them.
    fn send_draw_event(&mut self, kind: &str, ids: Vec<String>) -> Result<(), String> {
        let ids: Vec<String> = ids.into_iter().take(32).collect();
        self.send(
            ev::DRAW_EVENT,
            &json!({ "kind": kind, "ids": ids, "by": "client" }),
        )
    }

    /// The frame of element `#N` from the newest table, in frame pixels.
    fn element_frame(&self, n: u32) -> Option<[f64; 4]> {
        let (_, table) = self.tables.back()?;
        table
            .iter()
            .find(|e| e.n == Some(n))
            .map(|e| [e.x as f64, e.y as f64, e.w as f64, e.h as f64])
    }

    /// The overlay items one draw line stands for. Coordinates are frame
    /// pixels; `#N` shapes follow the element's frame (a box hugs it with a
    /// small margin, text sits beside it). Text shapes become a wash plus one
    /// text item per line; step becomes a numbered circle; pen and marker
    /// become polylines drawn at once (the pace is a macOS nicety).
    fn compose_draw(&self, spec: &DrawSpec) -> Result<Vec<InkItem>, String> {
        let num = |i: usize| -> Result<f64, String> {
            spec.nums
                .get(i)
                .map(|v| *v as f64)
                .ok_or_else(|| "missing coordinate".to_string())
        };
        let mk = |shape: InkShape, color: Option<String>, width: Option<f64>| InkItem {
            shape,
            color,
            width,
        };
        let color = spec.color.clone();
        let width = spec.width;
        let text = spec.text.clone();
        let ef = match spec.element {
            Some(n) => {
                self.element_frame(n)
                    .ok_or_else(|| format!("no element #{n} in the table"))?
            }
            None => [0.0, 0.0, 0.0, 0.0],
        };
        let el = spec.element.is_some();
        match spec.shape {
            DrawShape::Box | DrawShape::Highlight => {
                let (x, y, w, h) = if el {
                    (ef[0] - 4.0, ef[1] - 4.0, ef[2] + 8.0, ef[3] + 8.0)
                } else {
                    (num(0)?, num(1)?, num(2)?, num(3)?)
                };
                let mut items = vec![mk(InkShape::Rect { x, y, w, h }, color.clone(), width)];
                if let Some(t) = &text {
                    items.push(mk(
                        InkShape::Text { x: x + 2.0, y: y - 6.0, text: t.clone() },
                        color,
                        None,
                    ));
                }
                Ok(items)
            }
            DrawShape::Circle => {
                let (cx, cy, r) = if el {
                    (
                        ef[0] + ef[2] / 2.0,
                        ef[1] + ef[3] / 2.0,
                        ef[2].max(ef[3]) / 2.0 + 8.0,
                    )
                } else {
                    (num(0)?, num(1)?, num(2)?)
                };
                Ok(vec![mk(InkShape::Circle { cx, cy, r }, color, width)])
            }
            DrawShape::Ellipse => {
                let (x, y, w, h) = if el {
                    (ef[0] - 4.0, ef[1] - 4.0, ef[2] + 8.0, ef[3] + 8.0)
                } else {
                    (num(0)?, num(1)?, num(2)?, num(3)?)
                };
                Ok(vec![mk(InkShape::Ellipse { x, y, w, h }, color, width)])
            }
            DrawShape::Line => {
                let (x1, y1, x2, y2) = (num(0)?, num(1)?, num(2)?, num(3)?);
                Ok(vec![mk(InkShape::Line { x1, y1, x2, y2 }, color, width)])
            }
            DrawShape::Arrow => {
                let (x1, y1, x2, y2) = if el {
                    (ef[0] - 90.0, ef[1] + ef[3] / 2.0, ef[0] - 6.0, ef[1] + ef[3] / 2.0)
                } else {
                    (num(0)?, num(1)?, num(2)?, num(3)?)
                };
                let mut items = vec![mk(InkShape::Arrow { x1, y1, x2, y2 }, color.clone(), width)];
                if let Some(t) = &text {
                    items.push(mk(
                        InkShape::Text {
                            x: (x1 + x2) / 2.0,
                            y: (y1 + y2) / 2.0 - 8.0,
                            text: t.clone(),
                        },
                        color,
                        None,
                    ));
                }
                Ok(items)
            }
            DrawShape::Stroke => {
                let points: Vec<[f64; 2]> = spec
                    .nums
                    .chunks(2)
                    .map(|c| [c[0] as f64, c[1] as f64])
                    .collect();
                Ok(vec![mk(InkShape::Polyline { points }, color, width)])
            }
            DrawShape::Step => {
                let (cx, cy) = if el {
                    (ef[0] + ef[2] + 24.0, ef[1] + ef[3] / 2.0)
                } else {
                    (num(0)?, num(1)?)
                };
                let k = spec.step.unwrap_or(1).to_string();
                let mut items = vec![mk(
                    InkShape::Circle { cx, cy, r: 14.0 },
                    color.clone(),
                    Some(3.0),
                )];
                items.push(mk(
                    InkShape::Text { x: cx - 4.0, y: cy + 5.0, text: k },
                    color.clone(),
                    None,
                ));
                if let Some(t) = &text {
                    items.push(mk(
                        InkShape::Text { x: cx + 20.0, y: cy + 5.0, text: t.clone() },
                        color,
                        None,
                    ));
                }
                Ok(items)
            }
            DrawShape::Label => {
                let (x, y) = if el {
                    (ef[0] + ef[2] + 12.0, ef[1] + ef[3] / 2.0 + 6.0)
                } else {
                    (num(0)?, num(1)?)
                };
                Ok(vec![mk(
                    InkShape::Text { x, y, text: text.unwrap_or_default() },
                    color,
                    None,
                )])
            }
            DrawShape::Card | DrawShape::Answer => {
                let t = text.clone().ok_or_else(|| "needs text".to_string())?;
                let (x, y) = if el {
                    (ef[0] + ef[2] + 12.0, ef[1] + 12.0)
                } else if spec.nums.len() == 2 {
                    (num(0)?, num(1)?)
                } else {
                    // No position: bottom-centre-ish of the current frame.
                    let [fw, fh] = self.ink_frame;
                    if fw > 0 && fh > 0 {
                        ((fw as f64) * 0.3, (fh as f64) * 0.6)
                    } else {
                        (40.0, 40.0)
                    }
                };
                let lines: Vec<&str> = t.split('\n').collect();
                let longest = lines
                    .iter()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(1)
                    .max(1) as f64;
                let room = (self.ink_frame[0] as f64 - x - 8.0).max(80.0);
                let cw = (longest * 8.0 + 16.0).min(room);
                let ch = lines.len() as f64 * 20.0 + 12.0;
                let mut items = vec![mk(
                    InkShape::Rect { x: x - 8.0, y: y - 8.0, w: cw, h: ch },
                    color.clone(),
                    None,
                )];
                for (i, l) in lines.iter().enumerate() {
                    items.push(mk(
                        InkShape::Text {
                            x,
                            y: y + 12.0 + i as f64 * 20.0,
                            text: l.to_string(),
                        },
                        color.clone(),
                        None,
                    ));
                }
                Ok(items)
            }
            DrawShape::Text => {
                let (x, y) = (num(0)?, num(1)?);
                Ok(vec![mk(
                    InkShape::Text { x, y, text: text.unwrap_or_default() },
                    color,
                    None,
                )])
            }
            DrawShape::Pen | DrawShape::Marker => {
                // X Y then relative moves DX DY: absolute points as we walk.
                let mut px = num(0)?;
                let mut py = num(1)?;
                let mut points = vec![[px, py]];
                let mut rest = spec.nums.iter().skip(2);
                while let (Some(dx), Some(dy)) = (rest.next(), rest.next()) {
                    px += *dx as f64;
                    py += *dy as f64;
                    points.push([px, py]);
                }
                let marker = spec.shape == DrawShape::Marker;
                let mcolor = match (color, marker) {
                    (Some(c), _) => Some(c),
                    (None, true) => Some("#FFD60A66".to_string()), // highlighter yellow
                    (None, false) => None,
                };
                let mwidth = width.or(marker.then_some(12.0));
                Ok(vec![mk(InkShape::Polyline { points }, mcolor, mwidth)])
            }
            DrawShape::Erase | DrawShape::Clear => Ok(Vec::new()),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.b.overlay.is_some() {
            capabilities.push("draw".to_string()); // this client draws the full grammar
        }
        eprintln!("freefall: session.create capabilities {capabilities:?}");
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_freefall)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_freefall(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        // Phase 4: ink coordinates are pixels of this frame. A badge drawn
        // before the first frame lands at the new size right away.
        let resized = self.ink_frame != size;
        self.ink_frame = size;
        if resized && self.status.is_some() {
            self.render_ink()?;
        }
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first,
            // and any drawing whose ttl is over fades now (Phase 4).
            None => {
                self.expire_ink()?;
                return self.run_queue().map(|_| None);
            }
            Some(Incoming::Binary(_)) => return Ok(None), // agent voice: not in this skeleton
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        // Phase 4: drawings fade on their own; the pump is the session's clock.
        self.expire_ink()?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    // Phase 4: the task's drawings go with it (macOS clears too),
                    // and so does the activity badge.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                    self.clear_status();
                    self.clear_ink()?;
                } else if l.label.as_str() == "Thinking" {
                    self.set_status(Status::Thinking)?;
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                self.set_status(Status::Working)?;
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                let approved = self.cfg.confirm == ConfirmPolicy::Approve && !self.stopped;
                self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::InkDraw(i) => self.on_ink_draw(i)?,
            BrainEvent::TaskUpdated(_) | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        // Phase 4: a draw line draws on the overlay; it posts no input and
        // passes no mode gate (a drawing is not an action), in every mode.
        if let Line::Draw(spec) = &line {
            eprintln!("freefall: draw line {:?} -> {:?}", c.line, spec.shape);
            return self.run_draw(spec);
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run plans it; the clients
    /// have no launcher yet, so acting says so instead of acknowledging it.
    fn open(&self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                self.clear_status();
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }
}
