//! `control`: the Control Center.
//!
//! One glass pane, opened with Super+C or the power glyph in the top bar,
//! holding the handful of things a person reaches for without wanting to open
//! the whole of Settings: the network, Night Shift, the screen's brightness,
//! the devices the machine found, and the session -- lock, log out, sleep,
//! restart, off.
//!
//! # Only what is real
//!
//! Every control here does something, and every status is read from the
//! machine rather than drawn to look busy. That rules some things out for now:
//!
//! * there is no volume slider, because the sound driver plays at the level it
//!   set at boot and nothing can change it yet;
//! * there is no battery, because nothing reads one;
//! * Bluetooth shows the adapter the kernel found, if any, and says that no
//!   driver runs it. A switch for a radio nothing drives would be a switch
//!   that lies.
//!
//! # What it is lent
//!
//! The settings directory, read and write, and nothing else. Brightness and
//! Night Shift are lines in `settings.txt`; the compositor reads them and
//! applies them to every frame it presents. The session controls are the same
//! four-byte requests the desktop's strip sends, and the compositor decides
//! what they mean, exactly as it does for the command bar.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::panic::PanicInfo;

use nexus_config::Settings;
use nexus_ui::{Canvas, Colour, Rect};
use nexus_ui::font;
use nexus_user::{Handle, Kind};
use nexus_window::{App, Key, Movement, Window};

/// Where this program's allocations come from.
#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

/// The channel to the compositor that started this program.
const COMPOSITOR: Handle = Handle(1);

/// Where the surface is mapped.
const SURFACE_AT: usize = 0x0000_0000_3800_0000;

/// Settings are a few kilobytes; the rest is drawing.
const HEAP: usize = 1024 * 1024;

/// The settings file, in the directory this program is lent.
const SETTINGS_NAME: &str = "settings.txt";

/// What the kernel found at boot, in the same directory.
const HARDWARE_NAME: &str = "hardware.txt";

/// Larger than this and the file is not ours to rewrite.
const MAX_FILE: usize = 64 * 1024;

/// The compositor draws a title over the first rows of the surface.
const TITLE: u32 = 32;

/// Space around and between things.
const PAD: u32 = 16;
const SPACE: u32 = 12;

/// The two-by-two tiles.
const TILE_HEIGHT: u32 = 72;

/// The brightness card.
const SLIDER_HEIGHT: u32 = 64;

/// The session card.
const SESSION_HEIGHT: u32 = 84;

/// Brightness never goes so low the screen looks off.
const DIMMEST: u32 = 30;

/// Settings keys this program writes. Shared with the compositor through
/// `nexus-config`, so the two cannot drift apart.
use nexus_config::key;

/// Something on the pane that can be chosen with the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Network,
    NightShift,
    Devices,
    Appearance,
    Brightness,
    Lock,
    Leave,
    Sleep,
    Restart,
    Off,
}

/// In reading order, which is also the order Tab and the arrows walk.
const CONTROLS: [Control; 10] = [
    Control::Network,
    Control::NightShift,
    Control::Devices,
    Control::Appearance,
    Control::Brightness,
    Control::Lock,
    Control::Leave,
    Control::Sleep,
    Control::Restart,
    Control::Off,
];

/// The session buttons: what each sends, and its name.
const SESSION: [(Control, &[u8], &str); 5] = [
    (Control::Lock, b"lock", "control.lock"),
    (Control::Leave, b"quit", "shell.leave"),
    (Control::Sleep, b"slep", "shell.sleep"),
    (Control::Restart, b"rest", "shell.restart"),
    (Control::Off, b"halt", "shell.shutdown"),
];

#[unsafe(naked)]
#[no_mangle]
#[link_section = ".text.entry"]
pub extern "C" fn _start() -> ! {
    core::arch::naked_asm!(
        "xor rbp, rbp",
        "call {main}",
        "ud2",
        main = sym main,
    )
}

extern "C" fn main() -> ! {
    if !nexus_user::heap::init(HEAP) {
        failed("control: FAILED: could not get a heap");
        finish();
    }

    let mut lent = [Handle(0); 2];
    let (window, carried) = match Window::open(COMPOSITOR, SURFACE_AT, &mut lent) {
        Ok(opened) => opened,
        Err(trouble) => {
            failed(&format!("control: FAILED: {trouble}"));
            finish();
        }
    };
    // The settings directory, if it came. Anything beyond it is closed rather
    // than held: this program has a use for exactly one handle.
    let settings = (carried > 0).then_some(lent[0]);
    for handle in lent.iter().take(carried).skip(1) {
        nexus_user::close(*handle).ok();
    }

    let mut pane = Pane::new(settings);
    nexus_user::log("control: Control Center open").ok();

    let outcome = window.run(&mut pane);
    if outcome.ended != nexus_window::Ended::Finished
        && outcome.ended != nexus_window::Ended::Disconnected
    {
        failed(&format!("control: FAILED: {}", outcome.ended));
    }
    finish()
}

/// The pane, and what it last read from the machine.
struct Pane {
    /// The settings directory, read and write. `None` if it was not lent, in
    /// which case the switches show their state and change nothing.
    settings: Option<Handle>,
    /// Whether the network is set to configure itself.
    network_on: bool,
    /// The address it last had, if it said.
    address: String,
    /// Night Shift.
    night: bool,
    /// Screen brightness, percent.
    brightness: u32,
    /// The Bluetooth adapter the kernel found, or empty.
    bluetooth: String,
    /// The display adapter the kernel found, or empty.
    graphics: String,
    /// The host renderer the GPU's 3D path drew on at boot, or empty.
    gpu3d: String,
    /// The accent, from the look.
    accent: Colour,
    /// Which control the keyboard is on.
    at: usize,
    /// The surface's width when it was last drawn, for placing clicks.
    width: u32,
    /// Still open.
    open: bool,
    /// A request went to the compositor; close when it says it took it.
    awaiting_acceptance: bool,
    /// The text face and smoothing, from the machine's persisted look.
    ///
    /// Read from settings at startup, and kept in step with the compositor's
    /// `fnt ` announcements so the control pane redraws in the face that is
    /// in force instead of its own hard-coded choice.
    text_style: (font::Face, bool),
}

impl Pane {
    fn new(settings: Option<Handle>) -> Self {
        let mut pane = Self {
            settings,
            network_on: false,
            address: String::new(),
            night: false,
            brightness: 100,
            bluetooth: String::new(),
            graphics: String::new(),
            gpu3d: String::new(),
            accent: Colour(nexus_look::Look::default().accent.packed()),
            at: 0,
            width: 380,
            open: true,
            awaiting_acceptance: false,
            text_style: (
                nexus_ui::font::Face::parse(Some(nexus_look::Font::default().name())),
                true,
            ),
        };
        pane.reload();
        pane
    }

    /// Read everything shown again.
    fn reload(&mut self) {
        let Some(directory) = self.settings else {
            return;
        };
        if let Some(text) = read_text(directory, SETTINGS_NAME) {
            let settings = Settings::parse(&text);
            self.network_on = settings.get(key::NETWORK).unwrap_or("dhcp") != "off";
            self.address = String::from(settings.get(key::NETWORK_ADDRESS).unwrap_or(""));
            self.night = settings.is_yes(key::NIGHT_SHIFT);
            self.brightness = settings
                .get_number(key::BRIGHTNESS)
                .map_or(100, |value| value.clamp(u64::from(DIMMEST), 100) as u32);
            self.accent = Colour(nexus_look::Look::parse(&text).accent.packed());
            let look = nexus_look::Look::parse(&text);
            self.text_style = (
                nexus_ui::font::Face::parse(Some(look.font.name())),
                look.smooth,
            );
        }
        if let Some(report) = read_text(directory, HARDWARE_NAME) {
            self.bluetooth = device_name(report_value(&report, "bluetooth"));
            self.graphics = device_label(report_value(&report, "graphics"));
            self.gpu3d = report_value(&report, "gpu3d")
                .and_then(|value| value.strip_prefix("virgl|"))
                .map(renderer_name)
                .unwrap_or_default();
        }
    }

    /// Change one line of `settings.txt`, keeping every other line.
    ///
    /// Read again first rather than written from what was read at startup:
    /// Settings may have changed something else since this pane opened, and
    /// writing back an old copy would quietly undo it.
    fn save(&mut self, name: &str, value: &str) {
        let Some(directory) = self.settings else {
            nexus_user::log("control: no settings were lent; nothing saved").ok();
            return;
        };
        let text = read_text(directory, SETTINGS_NAME).unwrap_or_default();
        let mut settings = Settings::parse(&text);
        settings.set(name, value);
        match write_text(directory, SETTINGS_NAME, &settings.to_text()) {
            Ok(()) => {
                nexus_user::log(&format!("control: saved {name} = {value}")).ok();
            }
            Err(error) => failed(&format!("control: FAILED: {error}")),
        }
    }

    fn set_brightness(&mut self, percent: u32) -> bool {
        let percent = percent.clamp(DIMMEST, 100);
        if percent == self.brightness {
            return false;
        }
        self.brightness = percent;
        self.save(key::BRIGHTNESS, &format!("{percent}"));
        true
    }

    /// Ask the compositor for something by its four-byte name, then close
    /// once it says it has it.
    fn ask(&mut self, tag: &[u8]) -> bool {
        if nexus_user::send(COMPOSITOR, tag, &[]).is_err() {
            failed("control: FAILED: the compositor would not take the request");
            return false;
        }
        nexus_user::log(&format!(
            "control: asked for {}",
            core::str::from_utf8(tag).unwrap_or("????").trim()
        ))
        .ok();
        self.awaiting_acceptance = true;
        true
    }

    /// Do whatever the control does.
    fn activate(&mut self, control: Control) -> bool {
        match control {
            Control::Network => self.ask(b"netw"),
            Control::Devices | Control::Appearance => self.ask(b"sett"),
            Control::NightShift => {
                self.night = !self.night;
                let value = if self.night { "yes" } else { "no" };
                self.save(key::NIGHT_SHIFT, value);
                nexus_user::log(if self.night {
                    "control: night shift on"
                } else {
                    "control: night shift off"
                })
                .ok();
                true
            }
            Control::Brightness => {
                // Enter on the slider steps it, wrapping from full back to
                // the dimmest, so the keyboard alone can reach every value.
                let next = if self.brightness >= 100 {
                    DIMMEST
                } else {
                    self.brightness + 10
                };
                self.set_brightness(next)
            }
            other => SESSION
                .iter()
                .find(|(control, _, _)| *control == other)
                .is_some_and(|(_, tag, _)| self.ask(tag)),
        }
    }

    /// Where each control is, for drawing and for clicks. Coordinates are in
    /// the content area, below the compositor's title.
    fn layout(width: u32) -> Layout {
        let inner = width.saturating_sub(PAD * 2);
        let half = inner.saturating_sub(SPACE) / 2;
        let mut y = PAD;
        let network = Rect::new(PAD, y, half, TILE_HEIGHT);
        let night = Rect::new(PAD + half + SPACE, y, half, TILE_HEIGHT);
        y += TILE_HEIGHT + SPACE;
        let devices = Rect::new(PAD, y, half, TILE_HEIGHT);
        let appearance = Rect::new(PAD + half + SPACE, y, half, TILE_HEIGHT);
        y += TILE_HEIGHT + SPACE;
        let brightness = Rect::new(PAD, y, inner, SLIDER_HEIGHT);
        y += SLIDER_HEIGHT + SPACE;
        let session = Rect::new(PAD, y, inner, SESSION_HEIGHT);
        let mut buttons = [Rect::new(0, 0, 0, 0); 5];
        let each = inner / 5;
        for (index, button) in buttons.iter_mut().enumerate() {
            *button = Rect::new(PAD + index as u32 * each, y + 10, each, SESSION_HEIGHT - 16);
        }
        y += SESSION_HEIGHT + SPACE;
        Layout {
            network,
            night,
            devices,
            appearance,
            brightness,
            track: Rect::new(
                brightness.x + 52,
                brightness.y + 40,
                brightness.width.saturating_sub(52 + 16),
                8,
            ),
            session,
            buttons,
            footer: y,
        }
    }
}

/// Where everything is, from [`Pane::layout`].
struct Layout {
    network: Rect,
    night: Rect,
    devices: Rect,
    appearance: Rect,
    brightness: Rect,
    /// The slider's track, inside the brightness card.
    track: Rect,
    session: Rect,
    buttons: [Rect; 5],
    footer: u32,
}

impl Layout {
    fn area(&self, control: Control) -> Rect {
        match control {
            Control::Network => self.network,
            Control::NightShift => self.night,
            Control::Devices => self.devices,
            Control::Appearance => self.appearance,
            Control::Brightness => self.brightness,
            Control::Lock => self.buttons[0],
            Control::Leave => self.buttons[1],
            Control::Sleep => self.buttons[2],
            Control::Restart => self.buttons[3],
            Control::Off => self.buttons[4],
        }
    }
}

/// The colours of the pane.
struct Ink {
    text: Colour,
    quiet: Colour,
    card: Colour,
    accent: Colour,
    white: Colour,
}

impl App for Pane {
    fn message(&mut self, bytes: &[u8]) -> bool {
        if bytes == b"accepted" && self.awaiting_acceptance {
            self.open = false;
            return true;
        }
        // Super+C again, or the power glyph again: the compositor asks this
        // pane to go, the way pressing a toggle twice should.
        if bytes == b"dismiss" {
            nexus_user::log("control: dismissed").ok();
            self.open = false;
            return true;
        }
        // The compositor announcing the input script: not drawn here, but the
        // pane passes it on by redrawing nothing -- kept for parity with the
        // other clients that react to it.
        if bytes.len() >= 4 && bytes.starts_with(b"ime ") {
            nexus_user::log("control: input script changed").ok();
            return true;
        }
        // The compositor announcing the text face: redraw in the face that is
        // in force instead of the one this pane was born with.
        if bytes.len() >= 8 && bytes.starts_with(b"fnt ") {
            let face = read_u32(bytes, 4);
            self.text_style = if face == 1 {
                (nexus_ui::font::Face::Smooth, true)
            } else {
                (nexus_ui::font::Face::Crisp, true)
            };
            nexus_user::log("control: text face changed").ok();
            return true;
        }
        false
    }

    fn draw(&mut self, canvas: &mut Canvas) {
        canvas.set_layer(true);
        canvas.set_text_style(self.text_style.0, self.text_style.1);
        let ink = Ink {
            text: Colour(0x0026_2d3f),
            quiet: Colour(0x0066_6f88),
            card: Colour(0xc4ff_ffff),
            accent: self.accent,
            white: Colour(0x00ff_ffff),
        };
        canvas.fill(canvas.bounds(), Colour(0xb8f4_f3fb));

        // Everything below is placed in content coordinates; the canvas is the
        // whole surface, so shift down past the compositor's title.
        self.width = canvas.width();
        let place = Self::layout(self.width);
        let shift = |area: Rect| Rect::new(area.x, area.y + TITLE, area.width, area.height);
        let focused = CONTROLS[self.at];

        let network_detail = if !self.network_on {
            String::from(nexus_i18n::text("control.off"))
        } else if self.address.is_empty() {
            String::from(nexus_i18n::text("control.network.dhcp"))
        } else {
            self.address.clone()
        };
        tile(
            canvas,
            &ink,
            shift(place.network),
            self.network_on,
            focused == Control::Network,
            Glyph::Network,
            nexus_i18n::text("control.network"),
            &network_detail,
        );
        tile(
            canvas,
            &ink,
            shift(place.night),
            self.night,
            focused == Control::NightShift,
            Glyph::Moon,
            nexus_i18n::text("control.night"),
            nexus_i18n::text(if self.night {
                "control.on"
            } else {
                "control.off"
            }),
        );
        let bluetooth = if self.bluetooth.is_empty() {
            String::from(nexus_i18n::text("control.bluetooth.none"))
        } else {
            String::from(nexus_i18n::text("control.bluetooth.nodriver"))
        };
        tile(
            canvas,
            &ink,
            shift(place.devices),
            false,
            focused == Control::Devices,
            Glyph::Bluetooth,
            nexus_i18n::text("control.bluetooth"),
            &bluetooth,
        );
        tile(
            canvas,
            &ink,
            shift(place.appearance),
            false,
            focused == Control::Appearance,
            Glyph::Palette,
            nexus_i18n::text("control.appearance"),
            nexus_i18n::text("control.appearance.detail"),
        );

        // Brightness: a card with a sun, the value, and a slider.
        let card = shift(place.brightness);
        card_with_focus(canvas, &ink, card, focused == Control::Brightness);
        draw_glyph(canvas, Glyph::Sun, card.x + 16, card.y + 12, ink.text);
        canvas.text(
            card.x + 52,
            card.y + 12,
            nexus_i18n::text("control.brightness"),
            ink.text,
        );
        let percent = format!("{}%", self.brightness);
        canvas.text(
            card.x + card.width.saturating_sub(16 + nexus_ui::measure(&percent)),
            card.y + 12,
            &percent,
            ink.quiet,
        );
        let track = shift(place.track);
        canvas.fill_rounded(track, 4, Colour(0x3026_2d3f));
        let filled = track.width * self.brightness / 100;
        canvas.fill_rounded(
            Rect::new(track.x, track.y, filled.max(8), track.height),
            4,
            ink.accent,
        );
        let knob_x = (track.x + filled) as i32;
        canvas.fill_circle_aa(knob_x, track.y as i32 + 4, 9, Colour(0x00e8_e9f0));
        canvas.fill_circle_aa(knob_x, track.y as i32 + 4, 8, ink.white);

        // The session: five round buttons.
        let session = shift(place.session);
        canvas.fill_rounded(session, 16, ink.card);
        for (index, (control, _, name)) in SESSION.iter().enumerate() {
            let area = shift(place.buttons[index]);
            let cx = (area.x + area.width / 2) as i32;
            let cy = area.y as i32 + 20;
            let chosen = focused == *control;
            let warn = matches!(control, Control::Off | Control::Restart);
            let fill = if chosen {
                ink.accent
            } else if warn {
                Colour(0x00f6_e3e8)
            } else {
                Colour(0x00ec_ecf5)
            };
            canvas.fill_circle_aa(cx, cy, 19, fill);
            let mark = if chosen { ink.white } else { ink.text };
            let glyph = match control {
                Control::Lock => Glyph::Lock,
                Control::Leave => Glyph::Leave,
                Control::Sleep => Glyph::Moon,
                Control::Restart => Glyph::Restart,
                _ => Glyph::Power,
            };
            draw_glyph(canvas, glyph, cx as u32 - 8, cy as u32 - 8, mark);
            let label = nexus_i18n::text(name);
            let label_width = nexus_ui::measure(label);
            canvas.text(
                (cx as u32).saturating_sub(label_width / 2),
                area.y + 44,
                label,
                if chosen { ink.accent } else { ink.text },
            );
        }

        canvas.text(
            PAD,
            place.footer + TITLE,
            nexus_i18n::text("control.keys"),
            ink.quiet,
        );
        if !self.graphics.is_empty() {
            let line = nexus_i18n::format("control.graphics", &[("device", &self.graphics)]);
            canvas.text(
                PAD,
                place.footer + TITLE + nexus_ui::LINE_HEIGHT + 4,
                &fit(&line, self.width.saturating_sub(PAD * 2)),
                ink.quiet,
            );
        }
        // Whether the GPU's 3D path worked at boot, and on which host renderer.
        let three_d = if self.gpu3d.is_empty() {
            String::from(nexus_i18n::text("control.gpu3d.none"))
        } else {
            nexus_i18n::format("control.gpu3d", &[("renderer", &self.gpu3d)])
        };
        canvas.text(
            PAD,
            place.footer + TITLE + (nexus_ui::LINE_HEIGHT + 4) * 2,
            &fit(&three_d, self.width.saturating_sub(PAD * 2)),
            ink.quiet,
        );
    }

    fn key(&mut self, key: Key) -> bool {
        let focused = CONTROLS[self.at];
        match key {
            Key::Escape => {
                nexus_user::log("control: closed").ok();
                self.open = false;
                true
            }
            Key::Enter | Key::Character(' ') => self.activate(focused),
            Key::Move(Movement::Right) if focused == Control::Brightness => {
                self.set_brightness(self.brightness + 10)
            }
            Key::Move(Movement::Left) if focused == Control::Brightness => {
                self.set_brightness(self.brightness.saturating_sub(10))
            }
            Key::Tab | Key::Move(Movement::Right) => {
                self.at = (self.at + 1) % CONTROLS.len();
                true
            }
            Key::Move(Movement::Left) => {
                self.at = (self.at + CONTROLS.len() - 1) % CONTROLS.len();
                true
            }
            Key::Move(Movement::Down) => {
                self.at = row_below(self.at);
                true
            }
            Key::Move(Movement::Up) => {
                self.at = row_above(self.at);
                true
            }
            Key::Move(Movement::Home) => {
                self.at = 0;
                true
            }
            Key::Move(Movement::End) => {
                self.at = CONTROLS.len() - 1;
                true
            }
            Key::Language => true,
            _ => false,
        }
    }

    fn click(&mut self, x: u32, y: u32) -> bool {
        let place = Self::layout(self.width);
        // The slider takes a press anywhere along its card, not just on the
        // eight pixels of its track.
        let track = place.track;
        if place.brightness.contains(x, y) && y >= track.y.saturating_sub(12) {
            let along = x.saturating_sub(track.x).min(track.width);
            let percent = (along * 100 / track.width.max(1)).div_ceil(10) * 10;
            self.at = 4;
            return self.set_brightness(percent);
        }
        for (index, control) in CONTROLS.iter().enumerate() {
            if place.area(*control).contains(x, y) {
                self.at = index;
                return self.activate(*control);
            }
        }
        false
    }

    fn running(&self) -> bool {
        self.open
    }
}

/// Which control is in the row below, keeping roughly the same column.
fn row_below(at: usize) -> usize {
    match at {
        0 => 2,
        1 => 3,
        2 | 3 => 4,
        4 => 5,
        other => other,
    }
}

/// Which control is in the row above.
fn row_above(at: usize) -> usize {
    match at {
        2 => 0,
        3 => 1,
        4 => 2,
        5..=9 => 4,
        other => other,
    }
}

/// A rounded card, with a ring when the keyboard is on it.
fn card_with_focus(canvas: &mut Canvas, ink: &Ink, area: Rect, focused: bool) {
    if focused {
        canvas.fill_rounded(area, 16, ink.accent);
        canvas.fill_rounded(area.inset(2), 14, ink.card);
    } else {
        canvas.fill_rounded(area, 16, ink.card);
    }
}

/// One of the four big tiles: an icon in a circle, a name, and its state.
#[allow(clippy::too_many_arguments)]
fn tile(
    canvas: &mut Canvas,
    ink: &Ink,
    area: Rect,
    on: bool,
    focused: bool,
    glyph: Glyph,
    name: &str,
    detail: &str,
) {
    if on {
        canvas.fill_rounded(area, 16, ink.accent);
        if focused {
            canvas.fill_rounded(area.inset(2), 14, ink.white);
            canvas.fill_rounded(area.inset(4), 12, ink.accent);
        }
    } else {
        card_with_focus(canvas, ink, area, focused);
    }
    let (text, quiet, circle, mark) = if on {
        (
            ink.white,
            Colour(0x00e6_e8ff),
            Colour(0x00ff_ffff),
            ink.accent,
        )
    } else {
        (ink.text, ink.quiet, Colour(0x00e4_e6f0), ink.text)
    };
    let cx = area.x as i32 + 30;
    let cy = (area.y + area.height / 2) as i32;
    canvas.fill_circle_aa(cx, cy, 16, circle);
    draw_glyph(canvas, glyph, cx as u32 - 8, cy as u32 - 8, mark);
    let left = area.x + 56;
    let room = area.width.saturating_sub(56 + 10);
    canvas.text(left, area.y + 18, &fit(name, room), text);
    canvas.text(left, area.y + 38, &fit(detail, room), quiet);
}

/// Shorten text to fit, with an ellipsis.
fn fit(text: &str, width: u32) -> String {
    if nexus_ui::measure(text) <= width {
        return String::from(text);
    }
    let mut shortened = String::new();
    for character in text.chars() {
        shortened.push(character);
        if nexus_ui::measure(&shortened) + nexus_ui::measure("...") > width {
            shortened.pop();
            break;
        }
    }
    shortened.push_str("...");
    shortened
}

/// The little pictures, drawn from lines and circles rather than from a font
/// that may not have them.
#[derive(Clone, Copy)]
enum Glyph {
    Network,
    Moon,
    Bluetooth,
    Palette,
    Sun,
    Lock,
    Leave,
    Restart,
    Power,
}

/// Draw a glyph in the sixteen-pixel square at `x`, `y`.
fn draw_glyph(canvas: &mut Canvas, glyph: Glyph, x: u32, y: u32, colour: Colour) {
    let (ix, iy) = (x as i32, y as i32);
    match glyph {
        Glyph::Network => {
            for (index, height) in [5u32, 9, 13].into_iter().enumerate() {
                let left = x + 2 + index as u32 * 5;
                canvas.fill_rounded(Rect::new(left, y + 14 - height, 3, height), 1, colour);
            }
        }
        Glyph::Moon => {
            canvas.fill_circle_aa(ix + 8, iy + 8, 7, colour);
            // The bite, in whatever is behind: drawn by reading the pixel
            // just outside the moon, so it works on any tile colour.
            let behind = canvas.get(x + 15, y).unwrap_or(Colour(0x00ff_ffff));
            canvas.fill_circle_aa(ix + 12, iy + 4, 6, behind);
        }
        Glyph::Bluetooth => {
            canvas.line_aa(ix + 8, iy, ix + 8, iy + 16, colour);
            canvas.line_aa(ix + 8, iy, ix + 12, iy + 4, colour);
            canvas.line_aa(ix + 12, iy + 4, ix + 4, iy + 12, colour);
            canvas.line_aa(ix + 8, iy + 16, ix + 12, iy + 12, colour);
            canvas.line_aa(ix + 12, iy + 12, ix + 4, iy + 4, colour);
        }
        Glyph::Palette => {
            canvas.circle_aa(ix + 8, iy + 8, 7, colour);
            for (dx, dy) in [(5, 5), (10, 4), (12, 9), (5, 10)] {
                canvas.fill_circle_aa(ix + dx, iy + dy, 1, colour);
            }
        }
        Glyph::Sun => {
            canvas.fill_circle_aa(ix + 8, iy + 8, 4, colour);
            for (dx, dy) in [
                (0, -7),
                (5, -5),
                (7, 0),
                (5, 5),
                (0, 7),
                (-5, 5),
                (-7, 0),
                (-5, -5),
            ] {
                canvas.line_aa(
                    ix + 8 + dx * 6 / 7,
                    iy + 8 + dy * 6 / 7,
                    ix + 8 + dx,
                    iy + 8 + dy,
                    colour,
                );
            }
        }
        Glyph::Lock => {
            canvas.fill_rounded(Rect::new(x + 3, y + 7, 10, 8), 2, colour);
            canvas.circle_aa(ix + 8, iy + 6, 3, colour);
            canvas.line_aa(ix + 5, iy + 6, ix + 5, iy + 8, colour);
            canvas.line_aa(ix + 11, iy + 6, ix + 11, iy + 8, colour);
        }
        Glyph::Leave => {
            canvas.line_aa(ix + 2, iy + 2, ix + 2, iy + 14, colour);
            canvas.line_aa(ix + 2, iy + 2, ix + 8, iy + 2, colour);
            canvas.line_aa(ix + 2, iy + 14, ix + 8, iy + 14, colour);
            canvas.line_aa(ix + 6, iy + 8, ix + 15, iy + 8, colour);
            canvas.line_aa(ix + 12, iy + 5, ix + 15, iy + 8, colour);
            canvas.line_aa(ix + 12, iy + 11, ix + 15, iy + 8, colour);
        }
        Glyph::Restart => {
            canvas.circle_aa(ix + 8, iy + 8, 6, colour);
            // The arrowhead, at the top of the ring.
            canvas.line_aa(ix + 8, iy, ix + 11, iy + 2, colour);
            canvas.line_aa(ix + 8, iy + 4, ix + 11, iy + 2, colour);
        }
        Glyph::Power => {
            canvas.circle_aa(ix + 8, iy + 9, 6, colour);
            canvas.fill(Rect::new(x + 7, y, 2, 9), colour);
        }
    }
}

/// The value of one `name=value` line in the hardware report.
/// The host GPU's name out of a renderer string. ANGLE's reads
/// `ANGLE (vendor, device (id) backend)`; the device is the part a person
/// recognises. Anything else is shown as it came.
fn renderer_name(renderer: &str) -> String {
    let Some(inner) = renderer.strip_prefix("ANGLE (") else {
        return renderer.into();
    };
    let device = inner.split(", ").nth(1).unwrap_or(inner);
    let device = device.split(" (0x").next().unwrap_or(device).trim();
    if device.is_empty() {
        renderer.into()
    } else {
        device.into()
    }
}

fn report_value<'a>(report: &'a str, name: &str) -> Option<&'a str> {
    report.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key == name).then_some(value)
    })
}

/// The device's name from a report value, `name|vendor:device`, or nothing.
fn device_name(value: Option<&str>) -> String {
    match value {
        None | Some("none") => String::new(),
        Some(value) => String::from(value.split_once('|').map_or(value, |(name, _)| name)),
    }
}

/// The device's name with its PCI identity, `name (vendor:device)`, or nothing.
fn device_label(value: Option<&str>) -> String {
    match value {
        None | Some("none") => String::new(),
        Some(value) => match value.split_once('|') {
            Some((name, id)) => format!("{name} ({id})"),
            None => String::from(value),
        },
    }
}

/// A whole text file, or `None` if it is not there or will not read.
fn read_text(directory: Handle, name: &str) -> Option<String> {
    let file = nexus_user::open(directory, name).ok()?;
    let text = (|| {
        let size = nexus_user::size(file).ok()?;
        if size > MAX_FILE {
            return None;
        }
        let mut bytes = alloc::vec![0u8; size];
        let read = nexus_user::read_at(file, 0, &mut bytes).ok()?;
        bytes.truncate(read);
        String::from_utf8(bytes).ok()
    })();
    nexus_user::close(file).ok();
    text
}

/// Replace a text file with this content.
fn write_text(directory: Handle, name: &str, text: &str) -> Result<(), String> {
    // Removed first: the filesystem has no truncate, so a shorter file written
    // over a longer one would keep the old ending.
    match nexus_user::remove(directory, name) {
        Ok(()) | Err(nexus_user::Error::NotFound) => {}
        Err(error) => return Err(format!("{name}: {error}")),
    }
    let file = nexus_user::create(directory, name, Kind::File)
        .map_err(|error| format!("{name}: {error}"))?;
    let contents = text.as_bytes();
    let mut written = 0;
    while written < contents.len() {
        match nexus_user::write_at(file, written as u64, &contents[written..]) {
            Ok(0) | Err(_) => {
                nexus_user::close(file).ok();
                return Err(format!("{name}: stopped after {written} bytes"));
            }
            Ok(count) => written += count,
        }
    }
    nexus_user::close(file).ok();
    Ok(())
}

/// Whether anything has gone wrong, for the status this program exits with.
static FAILED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Say what happened and stop. Never returns.
/// Read a little-endian `u32` out of a message.
fn read_u32(buffer: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([buffer[offset], buffer[offset + 1], buffer[offset + 2], buffer[offset + 3]])
}

fn finish() -> ! {
    if FAILED.load(core::sync::atomic::Ordering::Relaxed) {
        nexus_user::exit_with(1)
    } else {
        nexus_user::exit()
    }
}

/// Log a failure and remember it.
fn failed(what: &str) {
    FAILED.store(true, core::sync::atomic::Ordering::Relaxed);
    nexus_user::log(what).ok();
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    nexus_user::log("control: PANIC").ok();
    nexus_user::exit_with(2)
}
