//! The input rules from MECHANICS.md: stick deadzones, dual-stage triggers,
//! trackpad pointer / scroll / directional pad, press and tap detection,
//! trackpad haptics and the rumble model.

use crate::config::*;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- sticks

pub fn stick_circle(x: i16, y: i16, deadzone: i32, outer: i32) -> (i16, i16) {
    if deadzone <= 0 && outer >= STICK_RAW_MAX {
        return (x, y);
    }
    let dz_raw = deadzone.clamp(0, STICK_RAW_MAX - 1);
    let dz = dz_raw as f64;
    let top = outer.clamp(dz_raw + 1, STICK_RAW_MAX) as f64;
    let mag = (x as f64).hypot(y as f64);
    if mag <= dz {
        return (0, 0);
    }
    let full = STICK_RAW_MAX as f64;
    let scale = (mag - dz) / (top - dz) * full / mag;
    let axis = |v: i16| ((v as f64 * scale).round() as i64).clamp(-32768, 32767) as i16;
    (axis(x), axis(y))
}

pub fn stick_square(x: i16, y: i16, deadzone: i32, outer: i32) -> (i16, i16) {
    let dz_raw = deadzone.clamp(0, STICK_RAW_MAX - 1);
    let dz = dz_raw as f64;
    let top = outer.clamp(dz_raw + 1, STICK_RAW_MAX) as f64;
    let full = STICK_RAW_MAX as f64;
    let axis = |v: i16| -> i16 {
        let m = (v as f64).abs();
        if m <= dz {
            return 0;
        }
        let t = (m - dz) / (top - dz);
        if t >= 1.0 {
            return if v < 0 { -32768 } else { 32767 };
        }
        let scaled = (t * full).round() as i64;
        (if v < 0 { -scaled } else { scaled }) as i16
    };
    (axis(x), axis(y))
}

pub fn apply_stick(x: i16, y: i16, s: &StickSettings) -> (i16, i16) {
    if s.mode == StickMode::Default {
        let dz = STICK_RAW_MAX * STICK_DEADZONE_PERCENT / 100;
        return stick_circle(x, y, dz, STICK_RAW_MAX);
    }
    let (mut inner, mut outer) = (s.inner, s.outer);
    clamp_stick_range(&mut inner, &mut outer);
    let inner_raw = STICK_RAW_MAX * inner as i32 / 100;
    let outer_raw = STICK_RAW_MAX * outer as i32 / 100;
    if s.mode == StickMode::Square {
        stick_square(x, y, inner_raw, outer_raw)
    } else {
        stick_circle(x, y, inner_raw, outer_raw)
    }
}

// ---------------------------------------------------------------- triggers

pub fn trigger_raw_at(percent: u32) -> i32 {
    ((percent as u64 * TRIGGER_RAW_MAX as u64 + 99) / 100) as i32
}

#[derive(Default)]
pub struct TriggerFullPress {
    held: bool,
}

impl TriggerFullPress {
    pub fn update(&mut self, raw: i32, s: &TriggerSettings) -> bool {
        if !s.is_dual() {
            self.held = false;
            return false;
        }
        let press = clamp_trigger_press(s.press);
        let release = clamp_trigger_release(s.release, press);
        if !self.held && raw >= trigger_raw_at(press) {
            self.held = true;
        } else if self.held && raw <= trigger_raw_at(release) {
            self.held = false;
        }
        self.held
    }
}

// ---------------------------------------------------------------- trackpads

pub const PAD_RING_RADIUS: f64 = 12000.0;
pub const PAD_PRESS_AREA: u16 = 1800;
pub const PAD_PRESS_FRAMES: i32 = 2;
const SECTOR_HYSTERESIS_DEG: f64 = 8.0;
const SENSITIVITY: f32 = 0.01125;
const SCROLL_SENSITIVITY: f32 = 0.02;

/// Pressed from contact area, not only the firmware click bit.
#[derive(Default)]
pub struct PressState {
    pub pressed: bool,
    transition: bool,
    above: i32,
    below: i32,
}

impl PressState {
    pub fn update(&mut self, area: u16, click_bit: bool) -> bool {
        let raw = area >= PAD_PRESS_AREA || click_bit;
        // Includes the first candidate frame as well as the frame that confirms it.
        self.transition = raw != self.pressed;
        if raw {
            self.above += 1;
            self.below = 0;
        } else {
            self.below += 1;
            self.above = 0;
        }
        if !self.pressed && self.above >= PAD_PRESS_FRAMES {
            self.pressed = true;
        } else if self.pressed && self.below >= PAD_PRESS_FRAMES {
            self.pressed = false;
        }
        self.pressed
    }
}

const TAP_MAX_FRAMES: i32 = 50;
const TAP_MAX_TRAVEL: i32 = 3000;
const TAP_PULSE_FRAMES: i32 = 12;

/// A tap: a brief contact that never pressed and did not travel, decided on lift.
#[derive(Default)]
pub struct TapState {
    frames: i32,
    saw_click: bool,
    start: (i16, i16),
    travel: i32,
    pulse: i32,
}

impl TapState {
    pub fn update(&mut self, touching: bool, clicked: bool, x: i16, y: i16) -> bool {
        if !touching {
            if self.frames > 0
                && !self.saw_click
                && self.frames <= TAP_MAX_FRAMES
                && self.travel <= TAP_MAX_TRAVEL
            {
                self.pulse = TAP_PULSE_FRAMES;
            }
            self.frames = 0;
            self.saw_click = false;
            self.travel = 0;
        } else {
            if self.frames == 0 {
                self.start = (x, y);
                self.travel = 0;
            }
            if clicked {
                self.saw_click = true;
            }
            self.frames += 1;
            let dx = x as f64 - self.start.0 as f64;
            let dy = y as f64 - self.start.1 as f64;
            let d = dx.hypot(dy) as i32;
            if d > self.travel {
                self.travel = d;
            }
        }
        if self.pulse > 0 {
            self.pulse -= 1;
            return true;
        }
        false
    }
}

/// What a pad's movement asks the desktop for this frame.
#[derive(Default, Debug, Clone, Copy)]
pub struct DesktopMotion {
    pub dx: i32,
    pub dy: i32,
    /// Hi-res wheel units, 120 per notch; positive = away from the user / right.
    pub wheel: i32,
    pub hwheel: i32,
    /// A movement too far for one frame, to be logged (at most every 3 s).
    pub jump: Option<PadJump>,
}

/// TrackpadInput::NoteJump (inside 0x140020dd0, check at 0x140020ec1):
/// a step of at least this many units between two touched frames is a sensor
/// jump rather than a finger, about a fifth of the pad's width.
pub const JUMP_REPORT_UNITS: f64 = 6000.0;
/// Least time between two jump lines in the log.
pub const JUMP_LOG_GAP: std::time::Duration = std::time::Duration::from_secs(3);

/// One logged jump. `since_ms` is the time since the previous touched frame,
/// or -1.0 when there is none yet (the program only sets "have a frame time"
/// once it has seen a jump, so the first jump always says -1.0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadJump {
    pub dist: f64,
    pub dx: i32,
    pub dy: i32,
    pub since_ms: f64,
}

/// Lines one wheel notch scrolls when the system says nothing (and Windows' default).
const DEFAULT_WHEEL_LINES: f32 = 3.0;
/// "One screen at a time" counts as this many lines (0x14005c508).
const PAGE_SCROLL_LINES: f32 = 20.0;

/// Scroll wheel correction (TrackpadInput scroll, 0x140020dd0, with the lines
/// setting read by 0x1400246e0 and cached for 1 s): factor = 3 / lines, so a
/// pad swipe scrolls the same distance whatever the desktop's wheel speed is.
/// lines 0 or unreadable → 3 (factor 1). Linux: KDE's `WheelScrollLines` in
/// `~/.config/kdeglobals` ([KDE] section), the setting Qt apps scroll by.
pub fn wheel_correction() -> f32 {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, f32)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((at, v)) = *c {
        if at.elapsed() < Duration::from_secs(1) {
            return v;
        }
    }
    let lines = wheel_lines_from(&dirs::config_dir().unwrap_or_default().join("kdeglobals"));
    let v = DEFAULT_WHEEL_LINES / lines;
    *c = Some((Instant::now(), v));
    v
}

fn wheel_lines_from(path: &std::path::Path) -> f32 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return DEFAULT_WHEEL_LINES;
    };
    let mut in_kde = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_kde = l == "[KDE]";
        } else if in_kde {
            if let Some(v) = l.strip_prefix("WheelScrollLines=") {
                return match v.trim().parse::<i64>() {
                    Ok(-1) => PAGE_SCROLL_LINES,
                    Ok(n) if n > 0 => n as f32,
                    _ => DEFAULT_WHEEL_LINES,
                };
            }
        }
    }
    DEFAULT_WHEEL_LINES
}

fn angle_delta(a: f64, b: f64) -> f64 {
    let d = (a - b).abs() % 360.0;
    if d > 180.0 {
        360.0 - d
    } else {
        d
    }
}

fn sector_dirs(sector: i32, diag: Diagonals) -> u8 {
    if sector < 0 {
        return 0;
    }
    if diag == Diagonals::FourWay {
        return match sector {
            0 => DIR_RIGHT,
            1 => DIR_UP,
            2 => DIR_LEFT,
            _ => DIR_DOWN,
        };
    }
    match sector {
        0 => DIR_RIGHT,
        1 => DIR_UP | DIR_RIGHT,
        2 => DIR_UP,
        3 => DIR_UP | DIR_LEFT,
        4 => DIR_LEFT,
        5 => DIR_DOWN | DIR_LEFT,
        6 => DIR_DOWN,
        _ => DIR_DOWN | DIR_RIGHT,
    }
}

struct PadMotionFilter {
    settings: PadMotionSettings,
    filtered: (f32, f32),
    anchor: (f32, f32),
    last_sample: Instant,
    guard_until: Option<Instant>,
}

impl PadMotionFilter {
    fn new(settings: PadMotionSettings, pos: (f32, f32), now: Instant) -> Self {
        Self { settings, filtered: pos, anchor: pos, last_sample: now, guard_until: None }
    }

    fn delta(&mut self, pos: (f32, f32), click_transition: bool, now: Instant) -> Option<(f32, f32)> {
        if click_transition && self.settings.click_guard_ms != 0 {
            self.guard_until = Some(now + Duration::from_millis(self.settings.click_guard_ms.into()));
        }
        let dt = now.duration_since(self.last_sample).as_secs_f32();
        self.last_sample = now;
        if self.guard_until.is_some_and(|until| now < until) {
            self.filtered = pos;
            self.anchor = pos;
            return None;
        }
        self.filtered = if self.settings.smoothing {
            // A short time constant keeps the response similar across report rates.
            let alpha = dt / (0.008 + dt);
            (
                self.filtered.0 + alpha * (pos.0 - self.filtered.0),
                self.filtered.1 + alpha * (pos.1 - self.filtered.1),
            )
        } else {
            pos
        };
        let dx = self.filtered.0 - self.anchor.0;
        let dy = self.filtered.1 - self.anchor.1;
        // Keep the anchor until the net travel reaches the threshold. Slow
        // movement adds up across frames, while back-and-forth jitter cancels.
        if self.settings.minimum_motion != 0 && dx.hypot(dy) < self.settings.minimum_motion as f32 {
            return Some((0.0, 0.0));
        }
        self.anchor = self.filtered;
        Some((dx, dy))
    }
}

pub struct TrackpadInput {
    mode: PadMode,
    diagonals: Diagonals,
    touching: bool,
    prev: (i16, i16),
    rem: (f32, f32),
    scroll_rem: (f32, f32),
    motion_filter: Option<PadMotionFilter>,
    dirs: u8,
    sector: i32,
    click_held: bool,
    click_in_centre: bool,
    last_frame_at: Option<std::time::Instant>,
    have_frame_time: bool,
    last_jump_log: Option<std::time::Instant>,
}

impl Default for TrackpadInput {
    fn default() -> Self {
        Self {
            mode: PadMode::None,
            diagonals: Diagonals::EightWay,
            touching: false,
            prev: (0, 0),
            rem: (0.0, 0.0),
            scroll_rem: (0.0, 0.0),
            motion_filter: None,
            dirs: 0,
            sector: -1,
            click_held: false,
            click_in_centre: true,
            last_frame_at: None,
            have_frame_time: false,
            last_jump_log: None,
        }
    }
}

impl TrackpadInput {
    fn reset(&mut self) {
        let (mode, diagonals) = (self.mode, self.diagonals);
        *self = Self::default();
        self.mode = mode;
        self.diagonals = diagonals;
    }

    /// Diagnostic only; changes nothing about the movement itself.
    fn note_jump(&mut self, dx: i32, dy: i32, now: std::time::Instant) -> Option<PadJump> {
        let dist = (dx as f64).hypot(dy as f64);
        if dist < JUMP_REPORT_UNITS {
            self.last_frame_at = Some(now);
            return None;
        }
        let since_ms = match (self.have_frame_time, self.last_frame_at) {
            (true, Some(t)) => (now - t).as_secs_f64() * 1000.0,
            _ => -1.0,
        };
        self.last_frame_at = Some(now);
        self.have_frame_time = true;
        if self.last_jump_log.is_some_and(|t| now - t < JUMP_LOG_GAP) {
            return None;
        }
        self.last_jump_log = Some(now);
        Some(PadJump { dist, dx, dy, since_ms })
    }

    pub fn directions(&self) -> u8 {
        self.dirs
    }
    pub fn click_in_centre(&self) -> bool {
        self.click_in_centre
    }

    fn resolve_sector(&self, angle: f64) -> i32 {
        let four = self.diagonals == Diagonals::FourWay;
        let count = if four { 4 } else { 8 };
        let step = if four { 90.0 } else { 45.0 };
        let half = step / 2.0;
        if self.sector >= 0
            && angle_delta(angle, self.sector as f64 * step) <= half + SECTOR_HYSTERESIS_DEG
        {
            return self.sector;
        }
        let mut s = ((angle + half) / step).floor() as i32 % count;
        if s < 0 {
            s += count;
        }
        s
    }

    fn update_directions(&mut self, clicked: bool, x: i16, y: i16) {
        if !clicked {
            self.click_held = false;
            self.sector = -1;
            self.dirs = 0;
            return;
        }
        let r = (x as f64).hypot(y as f64);
        if !self.click_held {
            self.click_held = true;
            self.click_in_centre = r < PAD_RING_RADIUS;
            self.sector = -1;
        }
        if self.click_in_centre {
            self.dirs = 0;
            return;
        }
        if r >= PAD_RING_RADIUS {
            let mut angle = (y as f64).atan2(x as f64).to_degrees();
            if angle < 0.0 {
                angle += 360.0;
            }
            self.sector = self.resolve_sector(angle);
        }
        self.dirs = sector_dirs(self.sector, self.diagonals);
    }

    /// One frame. Touch and press state are already worked out; x/y are the
    /// pad's raw position (+Y up).
    pub fn update(
        &mut self,
        s: &PadSettings,
        touching: bool,
        press: &PressState,
        x: i16,
        y: i16,
    ) -> DesktopMotion {
        self.update_at(s, touching, press, x, y, Instant::now())
    }

    pub fn update_at(
        &mut self,
        s: &PadSettings,
        touching: bool,
        press: &PressState,
        x: i16,
        y: i16,
        now: Instant,
    ) -> DesktopMotion {
        if s.mode != self.mode {
            self.mode = s.mode;
            self.reset();
        }
        if s.diagonals != self.diagonals {
            self.diagonals = s.diagonals;
            self.sector = -1;
            self.dirs = 0;
        }
        if !s.is_dpad() {
            self.click_in_centre = true;
            self.dirs = 0;
        }
        let mut out = DesktopMotion::default();
        let wants_movement = matches!(s.mode, PadMode::MousePointer | PadMode::ScrollWheel);
        if s.is_dpad() {
            self.update_directions(press.pressed, x, y);
            return out;
        }
        if !wants_movement {
            return out;
        }
        let speed = s.speed.clamp(SCROLL_SPEED_MIN, SCROLL_SPEED_MAX) as f32 / 100.0;
        let raw = if touching && self.touching {
            let dx = x as i32 - self.prev.0 as i32;
            let dy = y as i32 - self.prev.1 as i32;
            out.jump = self.note_jump(dx, dy, now);
            (dx as f32, dy as f32)
        } else {
            (0.0, 0.0)
        };
        let mut motion = s.motion;
        if s.mode != PadMode::MousePointer {
            motion.click_guard_ms = 0;
        }
        let delta = if touching && motion != PadMotionSettings::default() {
            let pos = (f32::from(x), f32::from(y));
            if self.motion_filter.as_ref().is_none_or(|f| f.settings != motion) {
                self.motion_filter = Some(PadMotionFilter::new(motion, pos, now));
                self.rem = (0.0, 0.0);
                self.scroll_rem = (0.0, 0.0);
            }
            self.motion_filter.as_mut().unwrap().delta(pos, press.transition, now)
        } else {
            if self.motion_filter.take().is_some() {
                self.rem = (0.0, 0.0);
                self.scroll_rem = (0.0, 0.0);
            }
            Some(raw)
        };
        if let Some((dx, dy)) = delta.filter(|&(dx, dy)| dx != 0.0 || dy != 0.0) {
            if s.mode == PadMode::MousePointer {
                // Pad Y grows upward, screen Y grows downward.
                let sens = SENSITIVITY * speed;
                let fx = dx * sens + self.rem.0;
                let fy = -dy * sens + self.rem.1;
                let ix = fx.trunc();
                let iy = fy.trunc();
                self.rem = (fx - ix, fy - iy);
                out.dx = ix as i32;
                out.dy = iy as i32;
            } else {
                let direction = if s.scroll_dir == ScrollDirection::Natural { -1.0 } else { 1.0 };
                let scale = SCROLL_SENSITIVITY * speed * wheel_correction();
                let fy = (dy * direction) * scale + self.scroll_rem.1;
                let fx = (dx * direction) * scale + self.scroll_rem.0;
                let iy = fy.trunc();
                let ix = fx.trunc();
                self.scroll_rem = (fx - ix, fy - iy);
                out.wheel = iy as i32;
                out.hwheel = ix as i32;
            }
        } else if delta.is_none() {
            self.rem = (0.0, 0.0);
        }
        if touching {
            self.prev = (x, y);
        }
        self.touching = touching;
        out
    }
}

// ---------------------------------------------------------------- pad haptics

const TICK_DISTANCE: f32 = 6500.0;
const MOTION_DEADZONE: f32 = 45.0;
const TICK_MAX_AREA: f32 = 900.0;
const TICK_MAX_STEP: f32 = 4000.0;
const PRESS_CONFIRM_FRAMES: i32 = 2;
const RELEASE_CONFIRM_FRAMES: i32 = 4;
const TOUCH_GRACE_FRAMES: i32 = 12;
const IDLE_RESET_FRAMES: i32 = 30;
const POST_RELEASE_GRACE_FRAMES: i32 = 45;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClickState {
    WaitingForPress,
    WaitingForRelease,
}

/// What one pad's haptics want sent this frame.
#[derive(Default, Clone, Copy)]
pub struct HapticOut {
    pub click: bool,
    pub tick: bool,
}

/// Click and movement-tick haptics for one trackpad (ReadLoop's haptics block).
pub struct PadHaptics {
    state: ClickState,
    true_frames: i32,
    low_frames: i32,
    was_touching: bool,
    prev: (i16, i16),
    accum: f32,
    touch_grace: i32,
    release_grace: i32,
    idle: i32,
}

impl Default for PadHaptics {
    fn default() -> Self {
        Self {
            state: ClickState::WaitingForPress,
            true_frames: 0,
            low_frames: 0,
            was_touching: false,
            prev: (0, 0),
            accum: 0.0,
            touch_grace: 0,
            release_grace: 0,
            idle: 0,
        }
    }
}

impl PadHaptics {
    pub fn clear_movement(&mut self, x: i16, y: i16) {
        self.prev = (x, y);
        self.accum = 0.0;
        self.idle = 0;
    }

    /// `tick_ok` asks the rate limiter whether a tick may go out now; it
    /// returns false when the previous waveform is still playing.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        touching: bool,
        pressed: bool,
        x: i16,
        y: i16,
        area: u16,
        wants_distance: bool,
        mut tick_ok: impl FnMut() -> bool,
    ) -> HapticOut {
        let mut out = HapticOut::default();
        self.true_frames = if pressed { self.true_frames + 1 } else { 0 };
        self.low_frames = if pressed { 0 } else { self.low_frames + 1 };
        match self.state {
            ClickState::WaitingForPress => {
                if self.true_frames >= PRESS_CONFIRM_FRAMES {
                    out.click = true;
                    self.state = ClickState::WaitingForRelease;
                    self.prev = (x, y);
                    self.accum = 0.0;
                }
            }
            ClickState::WaitingForRelease => {
                if self.low_frames >= RELEASE_CONFIRM_FRAMES {
                    out.click = true;
                    self.state = ClickState::WaitingForPress;
                    self.release_grace = POST_RELEASE_GRACE_FRAMES;
                    self.prev = (x, y);
                    self.accum = 0.0;
                }
            }
        }
        if touching && !self.was_touching {
            self.prev = (x, y);
            self.accum = 0.0;
            self.touch_grace = TOUCH_GRACE_FRAMES;
        }
        if self.touch_grace > 0 {
            self.touch_grace -= 1;
        }
        if self.release_grace > 0 {
            self.release_grace -= 1;
        }
        if wants_distance
            && touching
            && self.was_touching
            && !pressed
            && self.state == ClickState::WaitingForPress
            && self.touch_grace == 0
        {
            let dx = x as f32 - self.prev.0 as f32;
            let dy = y as f32 - self.prev.1 as f32;
            let dist = dx.hypot(dy);
            if self.release_grace > 0 || area as f32 > TICK_MAX_AREA || dist > TICK_MAX_STEP {
                self.prev = (x, y);
            } else if dist >= MOTION_DEADZONE {
                self.idle = 0;
                self.accum += dist;
                if self.accum >= TICK_DISTANCE {
                    if tick_ok() {
                        out.tick = true;
                        self.accum = 0.0;
                    } else {
                        self.accum = TICK_DISTANCE;
                    }
                }
                self.prev = (x, y);
            } else {
                self.idle += 1;
                if self.idle >= IDLE_RESET_FRAMES {
                    self.accum = 0.0;
                    self.prev = (x, y);
                }
            }
        }
        self.was_touching = touching;
        out
    }
}

// ---------------------------------------------------------------- rumble model

/// Trigger click buzz speed (0x5000 in the original).
pub const TRIGGER_CLICK_BUZZ_SPEED: u16 = 20480;
/// Lowest motor speed a non-zero rumble starts at (0x1200 in the original).
pub const RUMBLE_MIN_SPEED: u16 = 4608;
/// Lowest motor speed of the short start-up boost (0x2200 in the original).
pub const RUMBLE_BOOST_MIN_SPEED: u16 = 8704;
pub const TRIGGER_CLICK_BUZZ: Duration = Duration::from_millis(60);
pub const TRIGGER_CLICK_MIN_GAP: Duration = Duration::from_millis(40);
pub const PAD_HAPTIC_MIN_GAP: Duration = Duration::from_millis(50);
pub const RUMBLE_PERIOD: Duration = Duration::from_millis(40);

fn motor_byte_to_unit(v: u8) -> f64 {
    const DZ: f64 = 6.0;
    if v as f64 <= DZ {
        0.0
    } else {
        (v as f64 - DZ) / (255.0 - DZ)
    }
}

fn unit_to_speed(v: f64, minimum: u16) -> u16 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0 {
        return 0;
    }
    let curved = v.powf(0.68);
    let speed = minimum as f64 + curved * (0xFFFF - minimum) as f64;
    (speed.round() as i64).clamp(0, 0xFFFF) as u16
}

/// The enhanced haptic model (SetRumble) plus trigger-click buzzes.
#[derive(Default)]
pub struct RumbleModel {
    base: (u16, u16),
    boost: (u16, u16),
    boost_until: Option<Instant>,
    last_motor: (u8, u8),
    has_state: bool,
    pub buzz_until: [Option<Instant>; 2],
    pub last_click_at: [Option<Instant>; 2],
}

impl RumbleModel {
    pub fn set(&mut self, large: u8, small: u8, now: Instant) {
        let low = motor_byte_to_unit(large);
        let high = motor_byte_to_unit(small);
        let left_demand = (low * 1.00 + high * 0.30).clamp(0.0, 1.0);
        let right_demand = (low * 0.78 + high * 0.88).clamp(0.0, 1.0);
        let base_l = unit_to_speed(left_demand, RUMBLE_MIN_SPEED);
        let base_r = unit_to_speed(right_demand, RUMBLE_MIN_SPEED);
        let large_rise = if self.has_state { large as i32 - self.last_motor.0 as i32 } else { large as i32 };
        let small_rise = if self.has_state { small as i32 - self.last_motor.1 as i32 } else { small as i32 };
        self.last_motor = (large, small);
        self.has_state = true;
        self.base = (base_l, base_r);
        if base_l == 0 && base_r == 0 {
            self.boost = (0, 0);
            self.boost_until = None;
        } else {
            let large_punch = large_rise.max(0) as f64 / 255.0 * 0.55;
            let small_punch = small_rise.max(0) as f64 / 255.0 * 0.38;
            let punch = large_punch.max(small_punch);
            if punch >= 0.08 {
                let bl = (left_demand + punch * 0.70 + low * 0.08).clamp(0.0, 1.0);
                let br = (right_demand + punch * 0.62 + high * 0.10).clamp(0.0, 1.0);
                self.boost = (unit_to_speed(bl, RUMBLE_BOOST_MIN_SPEED), unit_to_speed(br, RUMBLE_BOOST_MIN_SPEED));
                let ms = 55 + if large >= 180 { 25 } else { 0 };
                self.boost_until = Some(now + Duration::from_millis(ms));
            }
        }
    }

    pub fn frame(&self, now: Instant) -> (u16, u16) {
        let (mut l, mut r) = self.base;
        if self.boost_until.is_some_and(|t| t > now) {
            l = l.max(self.boost.0);
            r = r.max(self.boost.1);
        }
        if self.buzz_until[0].is_some_and(|t| t > now) {
            l = l.max(TRIGGER_CLICK_BUZZ_SPEED);
        }
        if self.buzz_until[1].is_some_and(|t| t > now) {
            r = r.max(TRIGGER_CLICK_BUZZ_SPEED);
        }
        (l, r)
    }

    /// Returns true when a trigger click was accepted (not still playing).
    pub fn queue_trigger_click(&mut self, side: usize, now: Instant) -> bool {
        if let Some(last) = self.last_click_at[side] {
            if now.duration_since(last) < TRIGGER_CLICK_MIN_GAP {
                return false;
            }
        }
        self.last_click_at[side] = Some(now);
        self.buzz_until[side] = Some(now + TRIGGER_CLICK_BUZZ);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stick shaping as in the program (0x14001f9b0 / 0x14001fbe0).
    #[test]
    fn sticks_match_program() {
        assert_eq!(STICK_RAW_MAX * STICK_DEADZONE_PERCENT / 100, 0xA3D);
        let def = StickSettings { mode: StickMode::Default, ..Default::default() };
        assert_eq!(apply_stick(2621, 0, &def), (0, 0));
        assert_eq!(apply_stick(32767, 0, &def), (32767, 0));
        assert_eq!(stick_square(-32767, 100, 2621, 32767), (-32768, 0));
        assert_eq!(stick_circle(5, -7, 0, 32767), (5, -7));
    }

    #[test]
    fn wheel_lines_follow_kde() {
        let dir = std::env::temp_dir().join(format!("slc-wheel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("kdeglobals");
        std::fs::write(&f, "[General]\nWheelScrollLines=9\n[KDE]\nWheelScrollLines=6\n").unwrap();
        assert_eq!(wheel_lines_from(&f), 6.0);
        std::fs::write(&f, "[KDE]\nWheelScrollLines=-1\n").unwrap();
        assert_eq!(wheel_lines_from(&f), PAGE_SCROLL_LINES);
        std::fs::write(&f, "[KDE]\nWheelScrollLines=0\n").unwrap();
        assert_eq!(wheel_lines_from(&f), DEFAULT_WHEEL_LINES);
        assert_eq!(wheel_lines_from(&dir.join("missing")), DEFAULT_WHEEL_LINES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_deadzone_cuts_rest_offset() {
        let s = StickSettings::default();
        // 5.9% resting offset, the worst the original measured.
        assert_eq!(apply_stick(1933, 0, &s), (0, 0));
        // Full deflection still reaches full.
        assert_eq!(apply_stick(32767, 0, &s).0, 32767);
    }

    #[test]
    fn trigger_hysteresis() {
        let s = TriggerSettings { mode: TriggerMode::DualStage, ..Default::default() };
        let mut t = TriggerFullPress::default();
        assert!(!t.update(trigger_raw_at(94), &s));
        assert!(t.update(trigger_raw_at(95), &s));
        assert!(t.update(trigger_raw_at(81), &s));
        assert!(!t.update(trigger_raw_at(80), &s));
    }

    #[test]
    fn dpad_ring() {
        let s = PadSettings { mode: PadMode::DirectionalPad, ..Default::default() };
        let mut p = TrackpadInput::default();
        let press = PressState { pressed: true, ..Default::default() };
        p.update(&s, true, &press, 0, 20000);
        assert_eq!(p.directions(), DIR_UP);
        let mut c = TrackpadInput::default();
        c.update(&s, true, &press, 100, 100);
        assert_eq!(c.directions(), 0);
        assert!(c.click_in_centre());
    }

    /// Movement ticks as in ReadLoop (0x14001bf85 / 0x14001c088): hypot step,
    /// area > 900 or step > 4000 skipped, steps < 45 ignored, a tick at 6500;
    /// a tick that could not go out (0x14004c2c0 false) keeps 6500 and retries.
    /// 0x140020ec1: >= 6000 units between touched frames is logged, at most
    /// once per 3 s; the first jump has no frame time (-1.0).
    #[test]
    fn pad_jumps_match_program() {
        use std::time::{Duration, Instant};
        let s = PadSettings { mode: PadMode::MousePointer, ..PadSettings::default() };
        let mut t = TrackpadInput::default();
        let press = PressState::default();
        let t0 = Instant::now();
        assert!(t.update_at(&s, true, &press, 0, 0, t0).jump.is_none());
        assert!(t.update_at(&s, true, &press, 5999, 0, t0 + Duration::from_millis(4)).jump.is_none());
        let j = t.update_at(&s, true, &press, 5999, 6000, t0 + Duration::from_millis(8)).jump.unwrap();
        assert_eq!((j.dx, j.dy, j.dist), (0, 6000, 6000.0));
        assert_eq!(j.since_ms, -1.0);
        // Within 3 s: counted, not logged.
        assert!(t.update_at(&s, true, &press, -1, 0, t0 + Duration::from_millis(12)).jump.is_none());
        let j = t.update_at(&s, true, &press, -1, 9000, t0 + Duration::from_millis(3020)).jump.unwrap();
        assert_eq!(j.dy, 9000);
        assert!((j.since_ms - 3008.0).abs() < 0.01, "{}", j.since_ms);
    }

    #[test]
    fn pad_minimum_motion_carries_displacement_and_cancels_jitter() {
        let mut settings = PadSettings {
            mode: PadMode::MousePointer,
            motion: PadMotionSettings { minimum_motion: 200, ..Default::default() },
            ..Default::default()
        };
        let mut pad = TrackpadInput::default();
        let press = PressState::default();
        for x in [0, 50, 100, -15, 50, 100, 150] {
            assert_eq!(pad.update(&settings, true, &press, x, 0).dx, 0);
        }
        assert_eq!(pad.update(&settings, true, &press, 200, 0).dx, 2);
        assert_eq!(pad.update(&settings, true, &press, 250, 0).dx, 0);
        settings.motion.minimum_motion = 100;
        // Changing the active profile settings while touched starts a new anchor.
        assert_eq!(pad.update(&settings, true, &press, 800, 0).dx, 0);
        assert_eq!(pad.update(&settings, true, &press, 900, 0).dx, 1);
        pad.update(&settings, false, &press, 0, 0);
        assert_eq!(pad.update(&settings, true, &press, -800, 0).dx, 0);
    }

    #[test]
    fn pad_smoothing_responds_to_the_first_step_without_a_tail_on_retouch() {
        let settings = PadSettings {
            mode: PadMode::MousePointer,
            motion: PadMotionSettings { smoothing: true, ..Default::default() },
            ..Default::default()
        };
        let mut pad = TrackpadInput::default();
        let press = PressState::default();
        let start = Instant::now();
        let mut step = |ms, touching, x| {
            pad.update_at(&settings, touching, &press, x, 0, start + Duration::from_millis(ms)).dx
        };
        assert_eq!(step(0, true, 0), 0);
        assert_eq!(step(4, true, 900), 3);
        assert!(step(8, true, 900) > 0);
        assert_eq!(step(12, false, 0), 0);
        assert_eq!(step(16, true, -500), 0);
        assert_eq!(step(20, true, -500), 0);
    }

    #[test]
    fn pad_click_guard_covers_both_edges_and_allows_held_drag() {
        let settings = PadSettings {
            mode: PadMode::MousePointer,
            motion: PadMotionSettings { click_guard_ms: 20, ..Default::default() },
            ..Default::default()
        };
        let mut pad = TrackpadInput::default();
        let mut press = PressState::default();
        let start = Instant::now();
        let mut step = |ms, click_bit, x| {
            let pressed = press.update(0, click_bit);
            let dx = pad.update_at(&settings, true, &press, x, 0, start + Duration::from_millis(ms)).dx;
            (pressed, dx)
        };
        assert_eq!(step(0, false, 0), (false, 0));
        assert_eq!(step(4, true, 400), (false, 0));
        assert_eq!(step(8, true, 800), (true, 0));
        assert_eq!(step(20, true, 1000), (true, 0));
        assert_eq!(step(28, true, 1200), (true, 2));
        assert_eq!(step(32, false, 1500), (true, 0));
        assert_eq!(step(36, false, 1700), (false, 0));
        assert_eq!(step(56, false, 1800), (false, 1));
    }

    #[test]
    fn pad_default_motion_remains_active_while_pressed() {
        let settings = PadSettings { mode: PadMode::MousePointer, ..Default::default() };
        let mut pad = TrackpadInput::default();
        let mut press = PressState::default();
        pad.update(&settings, true, &press, 0, 0);
        press.update(PAD_PRESS_AREA, false);
        let out = pad.update(&settings, true, &press, 400, -200);
        assert_eq!((out.dx, out.dy), (4, 2));
        press.update(PAD_PRESS_AREA, false);
        let out = pad.update(&settings, true, &press, 800, -400);
        assert_eq!((out.dx, out.dy), (5, 2));
    }

    #[test]
    fn scroll_accumulates_small_steps_without_applying_the_pointer_click_guard() {
        let settings = PadSettings {
            mode: PadMode::ScrollWheel,
            motion: PadMotionSettings { minimum_motion: 200, click_guard_ms: 80, ..Default::default() },
            ..Default::default()
        };
        let mut pad = TrackpadInput::default();
        let mut press = PressState::default();
        assert_eq!(pad.update(&settings, true, &press, 0, 0).wheel, 0);
        assert_eq!(pad.update(&settings, true, &press, 0, 140).wheel, 0);
        press.update(PAD_PRESS_AREA, false);
        let out = pad.update(&settings, true, &press, 0, 1000);
        assert_ne!(out.wheel, 0);
        assert_eq!(out.dx, 0);
    }

    #[test]
    fn pad_ticks_match_program() {
        let mut h = PadHaptics::default();
        let mut y: i16 = 0;
        // Touch down, then sit out the 12-frame touch grace.
        for _ in 0..=TOUCH_GRACE_FRAMES {
            assert!(!h.update(true, false, 0, y, 0, true, || true).tick);
        }
        // Two 3000-unit steps: 6000, no tick yet.
        for _ in 0..2 {
            y += 3000;
            assert!(!h.update(true, false, 0, y, 0, true, || true).tick);
        }
        // A third step reaches 9000; the tick is refused, so 6500 is kept.
        y += 3000;
        assert!(!h.update(true, false, 0, y, 0, true, || false).tick);
        assert_eq!(h.accum, TICK_DISTANCE);
        // Jitter under 45 does nothing; the next real step sends the tick.
        assert!(!h.update(true, false, 0, y + 20, 0, true, || true).tick);
        assert!(h.update(true, false, 0, y + 100, 0, true, || true).tick);
        assert_eq!(h.accum, 0.0);
        // A step over 4000 or a wide contact never counts.
        assert!(!h.update(true, false, 0, y + 4200, 0, true, || true).tick);
        assert!(!h.update(true, false, 0, y + 7000, 901, true, || true).tick);
        assert_eq!(h.accum, 0.0);
    }
}
