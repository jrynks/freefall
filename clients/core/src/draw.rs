//! The full on-screen draw grammar (`x-draw` in protocol/freefall-protocol.v1.json),
//! a mirror of `freefall/draw.py` and the Swift `DrawParser`:
//!
//! ```text
//! box X Y W H ["label"] | box #N          circle X Y R | circle #N
//! ellipse X Y W H | ellipse #N            line X1 Y1 X2 Y2
//! arrow X1 Y1 X2 Y2 ["label"] | arrow #N  stroke X1 Y1 X2 Y2 ...
//! step K X Y ["label"] | step K #N        label X Y "text" | label #N "text"
//! card X Y "text" | card #N "text"        text X Y "text"
//! pen X Y DX DY ...    marker X Y DX DY ...
//! erase @id | erase X Y W H               clear
//! answer "markdown" | answer #N "..." | answer X Y "..."
//! ```
//!
//! Options: `@id`/`id=NAME`, `color=NAME|#RRGGBB[AA]` (or a bare colour
//! name), `keep`, `icon=NAME`, `width=N`, `speed=N|slow|normal|fast`,
//! `straight`. Coordinates are screenshot frame pixels. A draw line never
//! posts input, in every mode.

use crate::lines;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawShape {
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Answer,
    Clear,
}

impl DrawShape {
    /// Shapes that also take `#N` (an element of the turn's table).
    pub fn takes_element(self) -> bool {
        matches!(
            self,
            DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
                | DrawShape::Arrow
                | DrawShape::Step
                | DrawShape::Label
                | DrawShape::Card
                | DrawShape::Answer
        )
    }
    fn takes_label(self) -> bool {
        matches!(
            self,
            DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
                | DrawShape::Arrow
                | DrawShape::Step
        )
    }
    fn needs_text(self) -> bool {
        matches!(
            self,
            DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer
        )
    }
    fn takes_width(self) -> bool {
        matches!(
            self,
            DrawShape::Line
                | DrawShape::Arrow
                | DrawShape::Stroke
                | DrawShape::Pen
                | DrawShape::Marker
                | DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
        )
    }
    fn takes_icon(self) -> bool {
        matches!(
            self,
            DrawShape::Label | DrawShape::Card | DrawShape::Step | DrawShape::Answer
        )
    }
    fn paced(self) -> bool {
        matches!(self, DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker)
    }

    /// The verb, after aliases (the Swift `DrawParser.aliases` mirror).
    pub fn canonical_verb(verb: &str) -> Option<DrawShape> {
        Some(match verb {
            "box" => DrawShape::Box,
            "highlight" => DrawShape::Highlight,
            "circle" => DrawShape::Circle,
            "ellipse" => DrawShape::Ellipse,
            "line" => DrawShape::Line,
            "arrow" => DrawShape::Arrow,
            "stroke" => DrawShape::Stroke,
            "step" => DrawShape::Step,
            "label" => DrawShape::Label,
            "card" => DrawShape::Card,
            "text" => DrawShape::Text,
            "pen" => DrawShape::Pen,
            "marker" => DrawShape::Marker,
            "erase" => DrawShape::Erase,
            "answer" => DrawShape::Answer,
            "clear" => DrawShape::Clear,
            "rect" | "rectangle" => DrawShape::Box,
            "oval" => DrawShape::Ellipse,
            "polyline" => DrawShape::Stroke,
            "highlighter" => DrawShape::Marker,
            "badge" => DrawShape::Step,
            "eraser" => DrawShape::Erase,
            "callout" => DrawShape::Card,
            _ => return None,
        })
    }

    /// Whether this word is a draw verb at all (alias or canonical), so the
    /// command dispatcher can route it here.
    pub fn is_draw_verb(verb: &str) -> bool {
        Self::canonical_verb(verb).is_some()
    }
}

/// Limits from `DrawLimits` (Swift) / `draw.py`; the brain enforces its own
/// copies, the client re-checks so a bad line fails here, not on screen.
pub mod limits {
    pub const MAX_LABEL: usize = 120;
    pub const MAX_TEXT: usize = 120;
    pub const MAX_CARD: usize = 600;
    pub const MAX_ANSWER: usize = 4_000;
    pub const MAX_STROKE_POINTS: usize = 48;
    pub const MAX_INK_MOVES: usize = 64;
    pub const MAX_STEP: i64 = 99;
    pub const MAX_WIDTH: i64 = 24;
    pub const MIN_SPEED: i64 = 50;
    pub const MAX_SPEED: i64 = 4_000;
    /// Drawings on screen at once and kept ones; a drawing's life in seconds
    /// unless it is kept.
    pub const MAX_ON_SCREEN: usize = 24;
    pub const MAX_KEPT: usize = 8;
    pub const LIFE_SECS: u64 = 6;
    pub const COLORS: [&str; 15] = [
        "red", "orange", "yellow", "green", "mint", "teal", "cyan", "blue", "indigo", "purple",
        "pink", "brown", "gray", "white", "black",
    ];
    /// `speed=slow|normal|fast` (points per second).
    pub fn speed_preset(name: &str) -> Option<i64> {
        match name {
            "slow" => Some(300),
            "normal" => Some(700),
            "fast" => Some(1_600),
            _ => None,
        }
    }
}

/// One parsed draw line. `nums` are the frame-pixel numbers as written;
/// `element` is the `#N` the drawing follows, when the shape takes one.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawSpec {
    pub shape: DrawShape,
    pub nums: Vec<i64>,
    pub element: Option<u32>,
    pub step: Option<i64>,
    pub text: Option<String>,
    pub id: Option<String>,
    pub color: Option<String>,
    pub keep: bool,
    /// Reserved for clients that can show icons; never refused for it.
    pub icon: Option<String>,
    pub width: Option<f64>,
    /// Reserved: this client draws ink at once rather than animating it.
    pub speed: Option<i64>,
    pub straight: bool,
}

/// The lowest alpha a `#RRGGBBAA` colour may carry (draw.MIN_ALPHA).
const MIN_ALPHA: u32 = 0x40;

fn bad(shape: DrawShape) -> String {
    let verb = match shape {
        DrawShape::Box => "box",
        DrawShape::Highlight => "highlight",
        DrawShape::Circle => "circle",
        DrawShape::Ellipse => "ellipse",
        DrawShape::Line => "line",
        DrawShape::Arrow => "arrow",
        DrawShape::Stroke => "stroke",
        DrawShape::Step => "step",
        DrawShape::Label => "label",
        DrawShape::Card => "card",
        DrawShape::Text => "text",
        DrawShape::Pen => "pen",
        DrawShape::Marker => "marker",
        DrawShape::Erase => "erase",
        DrawShape::Answer => "answer",
        DrawShape::Clear => "clear",
    };
    let needs = match shape {
        DrawShape::Box | DrawShape::Ellipse => "needs X Y W H or #N",
        DrawShape::Highlight => "needs X Y W H",
        DrawShape::Circle => "needs X Y R",
        DrawShape::Line | DrawShape::Arrow => "needs X1 Y1 X2 Y2",
        DrawShape::Label | DrawShape::Card => "needs X Y \"text\" or #N \"text\"",
        DrawShape::Text => "needs X Y \"text\"",
        DrawShape::Stroke => "needs 2-48 points: X1 Y1 X2 Y2 ...",
        DrawShape::Pen | DrawShape::Marker => "needs X Y then moves DX DY",
        DrawShape::Step => "needs K X Y or K #N",
        DrawShape::Erase => "needs @id or X Y W H",
        DrawShape::Answer => "needs \"text\" (answer \"...\", answer #N \"...\", answer X Y \"...\")",
        DrawShape::Clear => "takes no arguments",
    };
    format!("{verb} {needs}")
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn valid_id(name: &str) -> bool {
    !name.is_empty() && name.len() <= 24 && name.chars().all(is_id_char)
}

fn valid_icon(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.')
}

fn is_hex(s: &str) -> bool {
    s.starts_with('#')
        && s.len() >= 7
        && (s.len() == 7 || s.len() == 9)
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `[text](url)` becomes `text` and `<scheme:...>` its plain address
/// (draw.strip_links): nothing on the overlay is a live link.
fn strip_links(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            // Find the matching `]` (no newline inside), then `(...)`.
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ']' && chars[j] != '\n' {
                j += 1;
            }
            if j < chars.len()
                && chars[j] == ']'
                && j + 1 < chars.len()
                && chars[j + 1] == '('
            {
                let mut k = j + 2;
                while k < chars.len() && chars[k] != ')' && chars[k] != '\n' {
                    k += 1;
                }
                if k < chars.len() && chars[k] == ')' {
                    out.extend(chars[i + 1..j].iter());
                    i = k + 1;
                    continue;
                }
            }
        }
        if chars[i] == '<' {
            // `<scheme:...>` with no whitespace or `>` inside.
            let mut j = i + 1;
            let mut scheme = false;
            let mut plain = true;
            while j < chars.len() && chars[j] != '>' && chars[j] != '\n' && chars[j] != ' ' {
                if j == i + 1 && chars[j].is_ascii_alphabetic() {
                    scheme = true;
                } else if chars[j] == ':' {
                    // A scheme runs to the first `:`; anything after it must
                    // exist for this to be `<scheme:...>`.
                }
                if !chars[j].is_ascii_alphanumeric()
                    && !matches!(chars[j], '+' | '-' | '.' | ':' | '/' | '?' | '#' | '_' | '%' | '&' | '=' | '~')
                {
                    plain = false;
                }
                j += 1;
            }
            if j < chars.len() && chars[j] == '>' && scheme && j > i + 2 && plain {
                // Only when a `:` sits in the scheme part.
                let body: String = chars[i + 1..j].iter().collect();
                if let Some((sch, rest)) = body.split_once(':') {
                    if !sch.is_empty() && !rest.is_empty() {
                        out.push_str(rest);
                        i = j + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

const SECRET_ASK_VERBS: [&str; 17] = [
    "enter", "type", "give", "send", "share", "tell", "provide", "paste", "input", "write",
    "reenter", "re-enter", "confirm", "submit", "say", "read out", "what's",
];
const SECRET_NOUNS: [&str; 13] = [
    "password", "passcode", "passphrase", "pin", "verification code", "security code",
    "one-time code", "one time code", "2fa code", "login code", "sms code",
    "authentication code", "auth code",
];

/// Text that asks the user for a credential (draw._ASKS_SECRET): the client
/// never asks for one on screen.
fn asks_for_secret(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    SECRET_ASK_VERBS.iter().any(|verb| {
        let mut from = 0;
        while let Some(at) = lower[from..].find(verb) {
            let start = from + at;
            let tail = &lower[start + verb.len()..];
            let window: String = tail.chars().take(34).collect();
            if SECRET_NOUNS.iter().any(|noun| window.contains(noun)) {
                return true;
            }
            from = start + verb.len();
        }
        false
    })
        || lower.contains("what is")
            && {
                let at = lower.find("what is").unwrap();
                let tail: String = lower[at + 8..].chars().take(34).collect();
                SECRET_NOUNS.iter().any(|noun| tail.contains(noun))
            }
}

fn shape_text(raw: &str, shape: DrawShape) -> Result<String, String> {
    let t = lines::unquote(raw)?;
    let verb_name = bad(shape).split(' ').next().unwrap_or("text").to_string();
    if matches!(shape, DrawShape::Card | DrawShape::Answer) {
        let limit = if shape == DrawShape::Card {
            limits::MAX_CARD
        } else {
            limits::MAX_ANSWER
        };
        let s = t.trim().to_string();
        if s.is_empty() {
            return Err(format!("{verb_name} needs text"));
        }
        if s.chars().count() > limit {
            return Err(format!("{verb_name} text longer than {limit} chars"));
        }
        if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(format!("{verb_name} text has control characters"));
        }
        let plain = strip_links(&s);
        if asks_for_secret(&plain) {
            return Err(format!(
                "{verb_name} text asks for a password or code: Fantum never asks for one on screen"
            ));
        }
        return Ok(plain);
    }
    let s = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let limit = if shape == DrawShape::Text {
        limits::MAX_TEXT
    } else {
        limits::MAX_LABEL
    };
    if shape.needs_text() && s.is_empty() {
        return Err(format!("{verb_name} needs text"));
    }
    if s.chars().count() > limit || s.chars().any(|c| c.is_control()) {
        return Err(format!(
            "{verb_name} text must be 1-{limit} printable chars on one line"
        ));
    }
    if asks_for_secret(&s) {
        return Err(format!(
            "{verb_name} text asks for a password or code: Fantum never asks for one on screen"
        ));
    }
    Ok(s)
}

fn options(
    spec: &mut DrawSpec,
    opts: &[String],
) -> Result<(), String> {
    for o in opts {
        let (key, value) = match o.split_once('=') {
            Some((k, v)) => (k.to_ascii_lowercase(), Some(v)),
            None => (o.to_ascii_lowercase(), None),
        };
        let bare = value.is_none();
        if o.starts_with('@') || (key == "id" && !bare) {
            let name = if let Some(v) = value { v } else { &o[1..] };
            if !valid_id(name) {
                return Err(format!("bad id '{o}': 1-24 letters, digits, - or _"));
            }
            spec.id = Some(name.to_string());
        } else if key == "keep" && bare {
            spec.keep = true;
        } else if key == "straight" && bare && spec.shape == DrawShape::Arrow {
            spec.straight = true;
        } else if (key == "color" || key == "colour") && !bare
            || bare && limits::COLORS.contains(&key.as_str())
        {
            let c = value.unwrap_or(&key);
            if limits::COLORS.contains(&c.to_ascii_lowercase().as_str()) {
                spec.color = Some(c.to_ascii_lowercase());
            } else if is_hex(c) {
                if c.len() == 9 {
                    let a = u32::from_str_radix(&c[7..], 16).unwrap_or(0);
                    if a < MIN_ALPHA {
                        return Err(format!(
                            "color '{c}' is nearly invisible: alpha at least 40"
                        ));
                    }
                }
                spec.color = Some(c.to_ascii_lowercase());
            } else {
                return Err(format!(
                    "unknown color '{c}': use a name (red, orange, yellow, green, mint, teal...) or #RRGGBB"
                ));
            }
        } else if key == "icon" && !bare && spec.shape.takes_icon() {
            if !valid_icon(value.unwrap()) {
                return Err(format!(
                    "bad icon '{}': a symbol name like star.fill",
                    value.unwrap()
                ));
            }
            if matches!(value.unwrap(), "apple.logo" | "applelogo") {
                return Err(
                    "icon is not allowed: a drawing never wears the system's marks".into()
                );
            }
            spec.icon = value.map(str::to_string);
        } else if key == "width" && !bare && spec.shape.takes_width() {
            let w = lines::number(value.unwrap())?;
            if !(1..=limits::MAX_WIDTH).contains(&w) {
                return Err(format!("width must be 1-{}", limits::MAX_WIDTH));
            }
            spec.width = Some(w as f64);
        } else if key == "speed" && !bare && spec.shape.paced() {
            let s = limits::speed_preset(&value.unwrap().to_ascii_lowercase())
                .or_else(|| lines::number(value.unwrap()).ok())
                .ok_or_else(|| {
                    format!(
                        "speed must be slow, normal, fast or {}-{}",
                        limits::MIN_SPEED, limits::MAX_SPEED
                    )
                })?;
            if !(limits::MIN_SPEED..=limits::MAX_SPEED).contains(&s) {
                return Err(format!(
                    "speed must be slow, normal, fast or {}-{}",
                    limits::MIN_SPEED, limits::MAX_SPEED
                ));
            }
            spec.speed = Some(s);
        } else {
            return Err(format!(
                "unknown {} option '{o}'",
                bad(spec.shape).split(' ').next().unwrap_or("draw")
            ));
        }
    }
    Ok(())
}

fn geometry(shape: DrawShape, nums: &[i64]) -> Result<(), String> {
    let n = nums.len() as i64;
    let ok = match shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Line
        | DrawShape::Arrow => n == 4,
        DrawShape::Circle => n == 3,
        DrawShape::Label | DrawShape::Card | DrawShape::Text => n == 2,
        DrawShape::Step => n == 2,
        DrawShape::Stroke => {
            n % 2 == 0 && (4..=(2 * limits::MAX_STROKE_POINTS as i64)).contains(&n)
        }
        DrawShape::Pen | DrawShape::Marker => {
            n % 2 == 0 && (4..=(2 + 2 * limits::MAX_INK_MOVES as i64)).contains(&n)
        }
        DrawShape::Erase => n == 0 || n == 4,
        DrawShape::Answer => n == 0 || n == 2,
        DrawShape::Clear => n == 0,
    };
    if ok {
        Ok(())
    } else {
        Err(bad(shape))
    }
}

fn element_ref(tok: &str) -> Option<u32> {
    let digits = tok.strip_prefix('#')?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn number(tok: &str) -> Option<i64> {
    lines::number(tok).ok()
}

/// One draw line, `verb` already lowercased. `None` is prose ("Label the
/// field"): not a command, and the dispatcher acknowledges it as a no-op.
pub fn parse(verb_word: &str, rest: &str) -> Result<Option<DrawSpec>, String> {
    let Some(shape) = DrawShape::canonical_verb(verb_word) else {
        return Ok(None);
    };
    if shape == DrawShape::Clear {
        let toks = draw_tokens(rest)?;
        return if toks.is_empty() {
            Ok(Some(DrawSpec {
                shape,
                nums: Vec::new(),
                element: None,
                step: None,
                text: None,
                id: None,
                color: None,
                keep: false,
                icon: None,
                width: None,
                speed: None,
                straight: false,
            }))
        } else {
            Ok(None)
        };
    }
    let mut toks = draw_tokens(rest)?;
    // `answer: "..."` is accepted like `type: "..."`.
    if shape == DrawShape::Answer && toks.first().map_or(false, |f| f.starts_with(':')) {
        let first = toks.remove(0);
        let stripped = first.trim_start_matches(':').to_string();
        if stripped.is_empty() {
            // keep the rest
        } else {
            toks.insert(0, stripped);
        }
    }
    let first = toks.first().cloned().unwrap_or_default();
    let mut starts = !first.is_empty()
        && (number(&first).is_some()
            || element_ref(&first).is_some()
            || lines::is_quoted(&first)
            || (shape == DrawShape::Erase && first.starts_with('@')));
    if shape == DrawShape::Answer && !toks.is_empty() && !starts {
        // `answer The menu is at the top`: the rest is the text.
        let body = rest.trim().trim_start_matches(':').trim().to_string();
        toks = vec![format!("\"{}\"", body.replace('"', "\\\""))];
        starts = true;
    }
    if !starts {
        return Ok(None); // prose
    }
    let mut spec = DrawSpec {
        shape,
        nums: Vec::new(),
        element: None,
        step: None,
        text: None,
        id: None,
        color: None,
        keep: false,
        icon: None,
        width: None,
        speed: None,
        straight: false,
    };
    let mut i = 0;
    if shape == DrawShape::Step {
        let k = number(&first).ok_or_else(|| bad(shape))?;
        if !(1..=limits::MAX_STEP).contains(&k) {
            return Err(format!("step number must be 1-{}", limits::MAX_STEP));
        }
        spec.step = Some(k);
        i = 1;
    }
    if let Some(n) = toks.get(i).and_then(|t| element_ref(t)) {
        if !shape.takes_element() {
            return Err(format!("{verb_word} takes coordinates, not #N"));
        }
        if !(1..=100_000).contains(&n) {
            return Err(format!("no element #{n} in the table"));
        }
        spec.element = Some(n);
        i += 1;
    } else {
        while let Some(t) = toks.get(i) {
            match number(t) {
                Some(v) => {
                    spec.nums.push(v);
                    i += 1;
                }
                None => break,
            }
        }
    }
    if let Some(t) = toks.get(i).filter(|t| lines::is_quoted(t)) {
        spec.text = Some(shape_text(t, shape)?);
        if !shape.takes_label() && !shape.needs_text() {
            return Err(format!("{verb_word} takes no text"));
        }
        i += 1;
    }
    options(&mut spec, &toks[i..])?;
    if shape.needs_text() && spec.text.is_none() {
        return Err(bad(shape));
    }
    if shape == DrawShape::Erase {
        // `erase @id` arrives as one `@`-token, not an option.
        if let Some(t) = toks.get(0).filter(|t| t.starts_with('@') && spec.id.is_none()) {
            let name = &t[1..];
            if !valid_id(name) {
                return Err(format!("bad id '{t}': 1-24 letters, digits, - or _"));
            }
            spec.id = Some(name.to_string());
        }
    }
    if spec.element.is_none() {
        geometry(shape, &spec.nums)?;
    }
    if spec.text.as_deref() == Some("") {
        spec.text = None;
    }
    Ok(Some(spec))
}

/// Split on spaces and commas outside quotes (draw.tokens mirror).
fn draw_tokens(rest: &str) -> Result<Vec<String>, String> {
    let s: Vec<char> = rest.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        while i < s.len() && matches!(s[i], ' ' | '\t' | ',' | '\n') {
            i += 1;
        }
        if i >= s.len() {
            return Ok(out);
        }
        if s[i] == '"' || s[i] == '\'' {
            let q = s[i];
            let mut j = i + 1;
            let mut closed = false;
            while j < s.len() {
                if s[j] == '\\' {
                    j += 2;
                    continue;
                }
                if s[j] == q {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed || j >= s.len() {
                return Err("unterminated quoted string".into());
            }
            out.push(s[i..=j].iter().collect());
            i = j + 1;
        } else {
            let mut j = i;
            while j < s.len() && !matches!(s[j], ' ' | '\t' | '\n' | ',' | '"' | '\'') {
                j += 1;
            }
            out.push(s[i..j].iter().collect());
            i = j;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(verb: &str, rest: &str) -> DrawSpec {
        parse(verb, rest).unwrap().expect("a command, not prose")
    }

    #[test]
    fn parses_shapes_and_coordinates() {
        assert_eq!(spec("circle", "640 360 80").nums, vec![640, 360, 80]);
        assert_eq!(
            spec("box", "10, 20, 100, 40 \"Click here\"").text.as_deref(),
            Some("Click here")
        );
        assert_eq!(spec("ellipse", "1 2 30 40").nums, vec![1, 2, 30, 40]);
        assert_eq!(spec("line", "1 2 3 4").nums, vec![1, 2, 3, 4]);
        assert_eq!(spec("stroke", "1 2 3 4 5 6").nums.len(), 6);
        assert_eq!(spec("step", "3 100 200").step, Some(3));
        assert_eq!(
            spec("label", "10 20 \"hello there\"").text.as_deref(),
            Some("hello there")
        );
        assert_eq!(spec("pen", "10 20 5 5 5 5").nums.len(), 6);
        assert_eq!(spec("erase", "1 2 30 40").nums, vec![1, 2, 30, 40]);
        let cleared = parse("clear", "").unwrap().unwrap();
        assert_eq!(cleared.shape, DrawShape::Clear);
    }

    #[test]
    fn aliases_and_prose() {
        assert_eq!(spec("rect", "1 2 3 4").shape, DrawShape::Box);
        assert_eq!(spec("oval", "1 2 3 4").shape, DrawShape::Ellipse);
        assert_eq!(spec("polyline", "1 2 3 4").shape, DrawShape::Stroke);
        assert_eq!(spec("highlighter", "1 2 5 5").shape, DrawShape::Marker);
        assert_eq!(spec("badge", "1 10 20").shape, DrawShape::Step);
        assert_eq!(spec("eraser", "@a").shape, DrawShape::Erase);
        assert_eq!(spec("callout", "1 2 \"hi\"").shape, DrawShape::Card);
        // Prose that starts with a draw word is not a command.
        assert_eq!(parse("label", "the search field").unwrap(), None);
        assert!(parse("clear", "everything please").unwrap().is_none());
    }

    #[test]
    fn options_are_parsed_and_checked() {
        let s = spec("circle", "1 2 3 color=red keep @my_id width=6");
        assert_eq!(s.color.as_deref(), Some("red"));
        assert!(s.keep);
        assert_eq!(s.id.as_deref(), Some("my_id"));
        assert_eq!(s.width, Some(6.0));
        assert_eq!(
            spec("pen", "1 2 5 5 speed=fast").speed,
            Some(1_600),
            "speed presets"
        );
        assert_eq!(
            spec("arrow", "1 2 3 4 straight color=#ff000080").straight,
            true
        );
        assert!(parse("circle", "1 2 3 color=chartreuse").is_err());
        assert!(parse("circle", "1 2 3 color=#ff000010").is_err(), "alpha too low");
        assert!(parse("circle", "1 2 3 width=99").is_err());
        assert!(parse("circle", "1 2 3 sideways").is_err());
        assert!(parse("circle", "1 2 3 @a_much_too_long_identifier_x9").is_err());
    }

    #[test]
    fn element_references() {
        assert_eq!(spec("circle", "#3").element, Some(3));
        assert_eq!(spec("box", "#12 \"Go\"").element, Some(12));
        assert!(parse("pen", "1 2 #3").is_err(), "pen takes coordinates");
        assert!(parse("circle", "#999999").is_err(), "out of table range");
    }

    #[test]
    fn geometry_counts_are_enforced() {
        assert!(parse("circle", "1 2").is_err());
        assert!(parse("box", "1 2 3").is_err());
        assert!(parse("stroke", "1 2 3").is_err(), "odd count");
        assert!(parse("step", "100 1 2").is_err(), "step over 99");
        assert!(parse("erase", "@ok extra").is_err());
    }

    #[test]
    fn text_limits_links_and_secrets() {
        let long = "x".repeat(limits::MAX_CARD + 1);
        assert!(parse("card", &format!("1 2 \"{long}\"")).is_err());
        let s = spec("card", "1 2 \"see [docs](https://e.x/a) now\"").text.unwrap();
        assert_eq!(s, "see docs now", "links are stripped");
        assert!(asks_for_secret("enter your password"));
        assert!(!asks_for_secret("the password field"));
        assert!(parse("card", "1 2 \"enter your PIN\"").is_err());
    }
}