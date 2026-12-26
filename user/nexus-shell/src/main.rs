//! `shell`: the desktop.
//!
//! The strip along the bottom of the screen, and the one place on the machine
//! where a person can start a program or bring one back. Until this existed the
//! compositor drew that strip itself and decided what a click in it meant, and
//! the only programs that ever ran were the two it started at boot.
//!
//! # Why it is a program and not part of the compositor
//!
//! The compositor owns the display. Everything it does is therefore something
//! nothing else can check: a bug in it is pixels anywhere on screen, and a
//! decision in it is a decision no other program can replace. A dock is
//! *policy* -- what a strip looks like, what a click in it means, which
//! programs are worth launching -- and policy in the one program that owns the
//! framebuffer is the same mistake as policy in the kernel, one layer up.
//!
//! So the desktop is a client. It is handed a surface exactly as any other
//! client is, it draws into memory, and it has no idea where that memory ends
//! up. What it is given that other clients are not is a *list*: which windows
//! exist and what state each is in, and a channel to say what should happen to
//! them. It cannot draw a window, move one, read one, or reach the display.
//!
//! # What it draws
//!
//! A button that starts a program, a tab per window, and a line saying what is
//! running -- in the interface language, which arrives from the kernel through
//! the compositor. Pressing F1 changes the kernel's panel and this strip at the
//! same moment, because both read the same table and neither counts keys.
//!
//! And a clock, and whose machine it is. Both come from the settings file that
//! the first-run wizard wrote, which this program is handed a directory handle
//! to read -- not a path, and not the filesystem: the one directory, read-only.
//! A desktop that could open anything in order to find out what time it is
//! would be a desktop with the run of the disk for the sake of four digits.
//!
//! # Why this one program waits on a clock
//!
//! Everything else here redraws when something changed. A clock has nothing to
//! change *except* time, so this waits on its channel with a deadline: it wakes
//! when the compositor says something, or when the minute turns, whichever
//! comes first. That is one wake a minute on an idle machine, against fifty a
//! second for a program that polled.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::{String, ToString as _};
use core::panic::PanicInfo;

use nexus_config::{key, Settings};
use nexus_ime::Script;
use nexus_look::{Font, Look};
use nexus_time::Zone;
use nexus_ui::{Canvas, Colour, Rect};
use nexus_user::Handle;

/// Where this program's allocations come from.
#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

/// The channel to the compositor that started this program.
const COMPOSITOR: Handle = Handle(1);

/// Where the strip is mapped. This program's own choice, as every mapping is.
const SURFACE_AT: usize = 0x0000_0000_1000_0000;

/// What the settings file is called inside the directory this is handed.
const SETTINGS_NAME: &str = "settings.txt";

/// And what the updater leaves there, saying what it found and what it did.
///
/// Read and never written. What this program knows about updating is one
/// number; the deciding, the checking and the installing happen in a program
/// that holds the filesystem, and a dock that could install software would be a
/// dock with the run of the disk.
const UPDATES_NAME: &str = "updates.txt";

/// Longest settings file this will read.
///
/// A bound rather than a trust, on a file that is a few hundred bytes when it
/// is right: a desktop that read whatever it found there would be a desktop a
/// large file could stop from starting.
const SETTINGS_MAX: usize = 8 * 1024;

/// How long the strip waits before redrawing with nothing to redraw for.
///
/// A second and not a minute, even though the clock shows minutes. What this
/// bounds is how late the display is when the minute turns, and a strip whose
/// clock changed up to sixty seconds after the minute did would be a clock
/// nobody could set a watch by. The redraw itself is skipped unless the text
/// actually differs, so the cost of being prompt is a compare.
const TICK_MS: u64 = 1_000;

/// What the compositor says, and what this program says back.
///
/// Distinguished by a word rather than by a length: a length is a thing two
/// messages can share by accident.
mod wire {
    /// A frame is on screen.
    pub const SHOWN: &[u8] = b"shown";
    /// Here is every window and what state it is in.
    pub const WINDOWS: &[u8] = b"win";
    /// Somebody clicked in the strip, at these coordinates within it.
    pub const CLICK: &[u8] = b"clk";
    /// The interface language is now this.
    pub const LANGUAGE: &[u8] = b"lng";
    /// The text face is now this: `crisp` (0) or `smooth` (1), four bytes.
    pub const FONT_FACE: &[u8] = b"fnt ";
    /// The input script is now this: `Direct` (0), `Hiragana` (1), `Katakana` (2).
    pub const IME_SCRIPT: &[u8] = b"ime ";

    /// This program has drawn.
    pub const DAMAGED: &[u8] = b"damaged";
    /// Bring this window back and give it focus.
    pub const SHOW: &[u8] = b"show";
    /// Put this window away.
    pub const HIDE: &[u8] = b"hide";
    /// Start another program.
    pub const OPEN: &[u8] = b"open";
    /// Start a window that can fetch a page.
    pub const BROWSE: &[u8] = b"web ";
    /// Start a window with a prompt in it.
    pub const TERMINAL: &[u8] = b"term";
    /// Start a window that changes what this machine is.
    pub const SETTINGS: &[u8] = b"sett";
    /// Start a window that shows what there is to install.
    pub const PACKAGES: &[u8] = b"pkgs";
    /// Start a window that shows pictures.
    pub const PICTURES: &[u8] = b"pics";
    /// Start the agent.
    pub const ASSIST: &[u8] = b"asst";
    /// Start the calculator.
    pub const CALC: &[u8] = b"calc";
    /// Start the network inspector.
    pub const NETOOL: &[u8] = b"netw";
    /// End the session.
    pub const QUIT: &[u8] = b"quit";
    /// Turn the machine off.
    pub const HALT: &[u8] = b"halt";
    /// Restart it.
    pub const RESTART: &[u8] = b"rest";
    /// Put the screen out until somebody touches the machine.
    pub const SLEEP: &[u8] = b"slep";
    /// Go to the desk numbered by the little-endian `u32` that follows.
    pub const DESK: &[u8] = b"desk";
    /// Open or close the Control Center.
    pub const CONTROL: &[u8] = b"ctrl";
}

/// What state a window can be in, as the compositor reports it.
mod state {
    /// No such window, or it has ended.
    pub const GONE: u8 = 0;
    /// On screen.
    pub const SHOWN: u8 = 1;
    /// Put away, reachable only by its tab.
    pub const AWAY: u8 = 2;
    /// On screen and holding focus.
    pub const FOCUSED: u8 = 3;
}

/// The most windows this program will ever be told about.
///
/// A fixed ceiling because the strip has a fixed width: a dock that accepted
/// any number of windows would draw tabs one pixel wide and then none at all.
/// The compositor has its own limit and it is the smaller of the two that
/// decides; neither trusts the other's.
const MAX_WINDOWS: usize = 8;

/// Pixels between things in the strip.
const GAP: u32 = 4;

/// Rows of the strip that are the floating top bar. The compositor shows these
/// at the top of the screen and the rest, the dock, at the bottom.
const TOP: u32 = 30;

/// How many desks the compositor has.
const DESKS: usize = 9;

/// Everything this program knows about the desktop.
struct Desktop {
    /// How many window slots the compositor has.
    slots: usize,
    /// What state each is in.
    windows: [u8; MAX_WINDOWS],
    /// Where the strip is, and how large.
    width: u32,
    height: u32,
    /// Whose machine this is, if the settings said.
    ///
    /// `None` on a machine whose settings could not be read, which is drawn as
    /// a strip with no name rather than as an error: a desktop that refused to
    /// appear because it could not find out who owned it would be a machine
    /// nobody could use to repair the file.
    owner: Option<String>,
    /// The timezone the clock is shown in.
    zone: &'static Zone,
    /// What this machine picks things out in.
    ///
    /// Read once at startup and again whenever the settings change, on the same
    /// minute tick as the clock -- because somebody changing the accent expects
    /// the strip to follow the windows, and the windows follow it already.
    look: Look,
    /// The face text is drawn in, and whether its edges are soft.
    ///
    /// What the settings said at startup, until the compositor announces
    /// another -- then the strip redraws in the face the machine is set to,
    /// not the one that happened to be saved when it started.
    text_style: (nexus_ui::font::Face, bool),
    /// What script typing goes through: `Direct`, `Hiragana`, `Katakana`.
    ///
    /// The compositor owns the one machine-wide script and announces it on
    /// `ime `; this is what the bottom-right indicator shows.
    ime_script: Script,
    /// The directory the settings and the update record live in, if this
    /// program was given one.
    settings: Option<Handle>,
    /// What the machine is doing, when it is stopping.
    ///
    /// Drawn across the whole strip in place of the buttons, because the
    /// buttons are about to stop meaning anything. This is the last text on the
    /// screen before the machine goes: the compositor darkens everything above
    /// the strip and leaves this alone.
    stopping: Option<String>,
    /// How many updates are waiting, and how many were installed this boot.
    ///
    /// Re-read when the minute turns rather than watched, because the updater
    /// runs once at boot and there is nothing to watch: a file that changes
    /// twice in a machine's life does not need a channel.
    pending: u32,
    installed: u32,
    /// What the clock said when the strip was last drawn.
    ///
    /// Kept so that a wake-up with nothing to show for it costs a string
    /// compare rather than a frame. Empty before the first draw, which no
    /// clock ever reads as, so the first tick always draws.
    clock: String,
    /// The desk on screen, `0..DESKS`.
    workspace: u8,
    /// The layout that desk uses: 0 main and stack, 1 columns, 2 monocle.
    layout: u8,
    /// One bit per desk with a window on it.
    occupied: u16,
    /// Today's date, worded for the interface language. Kept with the clock.
    date: String,
    /// Audio volume level text from settings.
    volume: String,
}

impl Desktop {
    fn dock_left(&self) -> u32 {
        self.width.saturating_sub(self.dock_width()) / 2
    }

    fn dock_width(&self) -> u32 {
        (7 * 72 + 6 * 8 + 28).min(self.width.saturating_sub(24))
    }

    fn app(&self, index: u32) -> Rect {
        let width = self.dock_width().saturating_sub(6 * 8 + 28) / 7;
        Rect::new(
            self.dock_left() + 14 + index * (width + 8),
            TOP + 4,
            width,
            48,
        )
    }

    fn launcher(&self) -> Rect {
        self.app(0)
    }
    fn web(&self) -> Rect {
        self.app(1)
    }
    fn terminal(&self) -> Rect {
        self.app(2)
    }
    fn settings(&self) -> Rect {
        self.app(3)
    }
    fn packages(&self) -> Rect {
        self.app(4)
    }
    fn pictures(&self) -> Rect {
        self.app(5)
    }
    fn assist(&self) -> Rect {
        self.app(6)
    }

    /// Where the button that ends the session is, and how wide.
    ///
    /// At the far right, which is where a machine's own controls go on every
    /// desktop anybody has used, and as wide as the word in it -- "Log out" and
    /// "ログアウト" are not the same number of pixels, and a fixed width would
    /// clip one of them.
    fn leave(&self) -> Rect {
        let width = nexus_ui::measure(nexus_i18n::text("shell.leave")) + GAP * 4;
        Rect::new(
            self.width.saturating_sub(width + GAP * 2),
            (TOP - 20) / 2,
            width,
            20,
        )
    }

    /// Where the button that turns the machine off is.
    ///
    /// Inside the session controls at the right, in the order a person reads
    /// back from the edge: log out, then off, then restart, then sleep. Off is
    /// nearest the edge of the three because it is the one most often wanted
    /// and the one a person reaches for without looking.
    fn shutdown(&self) -> Rect {
        Self::before(self.leave(), nexus_i18n::text("shell.shutdown"))
    }

    /// Where the button that restarts the machine is.
    fn restart(&self) -> Rect {
        Self::before(self.shutdown(), nexus_i18n::text("shell.restart"))
    }

    /// Where the button that puts the screen out is.
    fn sleep(&self) -> Rect {
        Self::before(self.restart(), nexus_i18n::text("shell.sleep"))
    }

    /// A button of its own width, immediately left of another.
    ///
    /// The width comes from the text, for the same reason `leave` does: these
    /// are words in two languages and a fixed width clips one of them.
    fn before(right: Rect, label: &str) -> Rect {
        let width = nexus_ui::measure(label) + GAP * 3;
        Rect::new(
            right.x.saturating_sub(width + GAP),
            right.y,
            width,
            right.height,
        )
    }

    /// Where the input-script indicator lives: bottom-right of the strip,
    /// like a language bar on a taskbar.
    ///
    /// Small, always visible, and clear of the session controls at the top
    /// right and of the dock buttons.
    fn ime_rect(&self) -> Rect {
        let width = 28;
        let height = 20;
        Rect::new(
            self.width.saturating_sub(width + GAP * 2),
            self.height.saturating_sub(height + GAP * 2),
            width,
            height,
        )
    }

    /// Where a window's tab is.
    ///
    /// By slot, so a tab does not move when another window is put away or
    /// brought back. A tab that shuffled sideways under the pointer would be a
    /// tab somebody clicked and missed.
    fn tab(&self, slot: usize) -> Rect {
        let left = self.dock_left() + 14;
        Rect::new(left + slot as u32 * 28, TOP + 55, 24, 10)
    }

    /// What to say about updates, if there is anything to say.
    ///
    /// What is waiting takes precedence over what was installed, because one is
    /// something somebody still has to do and the other is news.
    fn update_line(&self) -> Option<String> {
        if self.pending > 0 {
            return Some(nexus_i18n::format(
                "shell.updates.pending",
                &[("number", &self.pending)],
            ));
        }
        if self.installed > 0 {
            return Some(nexus_i18n::format(
                "shell.updates.installed",
                &[("number", &self.installed)],
            ));
        }
        None
    }

    /// What the update record says now.
    ///
    /// Zero and zero for a machine with no record, which is every machine until
    /// the first check has finished. That reads as "nothing to say", which is
    /// the truth: not knowing is not the same as being up to date, and the
    /// strip shows nothing either way.
    fn updates(&self) -> (u32, u32) {
        let Some(directory) = self.settings else {
            return (0, 0);
        };
        let Some(text) = read_text(directory, UPDATES_NAME) else {
            return (0, 0);
        };
        let number = |name: &str| -> u32 {
            text.lines()
                .filter_map(|line| line.split_once('='))
                .find(|(key, _)| key.trim() == name)
                .and_then(|(_, value)| value.trim().parse::<u32>().ok())
                .unwrap_or(0)
        };
        (number("pending"), number("installed"))
    }

    /// What the clock says now, in the machine's timezone.
    ///
    /// Empty when the machine has no clock to read -- a board with no battery,
    /// or an emulator that was not given one. Drawn as nothing rather than as
    /// zeroes: a strip showing 00:00 all day is worse than a strip showing no
    /// time at all, because the first one looks like an answer.
    fn now(&self) -> String {
        match nexus_user::now() {
            Ok(seconds) => nexus_time::local(seconds as i64, self.zone).to_clock(),
            Err(_) => String::new(),
        }
    }

    /// Today, as the top bar shows it: "Fri, Dec 18" or "12月18日(金)".
    ///
    /// Empty when there is no clock, for the same reason [`Desktop::now`] is.
    fn today(&self) -> String {
        const WEEKDAYS: [&str; 7] = [
            "shell.wd.0",
            "shell.wd.1",
            "shell.wd.2",
            "shell.wd.3",
            "shell.wd.4",
            "shell.wd.5",
            "shell.wd.6",
        ];
        const MONTHS: [&str; 12] = [
            "shell.mon.1",
            "shell.mon.2",
            "shell.mon.3",
            "shell.mon.4",
            "shell.mon.5",
            "shell.mon.6",
            "shell.mon.7",
            "shell.mon.8",
            "shell.mon.9",
            "shell.mon.10",
            "shell.mon.11",
            "shell.mon.12",
        ];
        let Ok(seconds) = nexus_user::now() else {
            return String::new();
        };
        let local = nexus_time::local(seconds as i64, self.zone);
        // The epoch was a Thursday. Days are counted from the local date, so a
        // timezone east of UTC does not show yesterday's weekday after midnight.
        let days = local.unix_seconds().div_euclid(86_400);
        let weekday = (days + 4).rem_euclid(7) as usize;
        let month = usize::from(local.month.clamp(1, 12)) - 1;
        nexus_i18n::format(
            "shell.date",
            &[
                ("weekday", &nexus_i18n::text(WEEKDAYS[weekday])),
                ("month", &nexus_i18n::text(MONTHS[month])),
                ("day", &local.day),
            ],
        )
    }

    /// Where everything in the floating top bar is.
    ///
    /// One rounded island in the middle of the screen, as wide as what is in
    /// it: network, sound and input language on the left, a dot for each desk
    /// in the middle, the time and date on the right, and the power control.
    fn island(&self) -> Island {
        const PAD: u32 = 16;
        const ICON: u32 = 16;
        const NEAR: u32 = 12;
        const APART: u32 = 22;
        const DOT: u32 = 6;
        const ACTIVE: u32 = 18;
        let language = nexus_ui::measure(nexus_i18n::text("shell.lang"));
        let time = nexus_ui::measure(&self.clock);
        let date = nexus_ui::measure(&self.date);
        let dots = DOT * (DESKS as u32 - 1) + ACTIVE + DOT * (DESKS as u32 - 1);
        let clock = if self.clock.is_empty() {
            0
        } else {
            time + if date > 0 { 10 + date } else { 0 }
        };
        let width = PAD
            + ICON
            + NEAR
            + ICON
            + NEAR
            + language
            + APART
            + dots
            + APART
            + clock
            + if clock > 0 { APART } else { 0 }
            + ICON
            + PAD;
        let width = width.min(self.width.saturating_sub(16));
        let left = self.width.saturating_sub(width) / 2;
        let bar = Rect::new(left, 1, width, TOP - 2);
        let mut x = left + PAD;
        let network = Rect::new(x, 7, ICON, ICON);
        x += ICON + NEAR;
        let volume = Rect::new(x, 7, ICON, ICON);
        x += ICON + NEAR;
        let language_at = Rect::new(x, 7, language, 16);
        x += language + APART;
        let mut desks = [Rect::new(0, 0, 0, 0); DESKS];
        for (index, desk) in desks.iter_mut().enumerate() {
            let wide = if index == usize::from(self.workspace) {
                ACTIVE
            } else {
                DOT
            };
            *desk = Rect::new(x, 12, wide, DOT);
            x += wide + DOT;
        }
        x += APART - DOT;
        let clock_at = Rect::new(x, 7, clock, 16);
        if clock > 0 {
            x += clock + APART;
        }
        let power = Rect::new(x, 7, ICON, ICON);
        Island {
            bar,
            network,
            volume,
            language: language_at,
            time,
            desks,
            clock: clock_at,
            power,
        }
    }
}

/// Where everything in the floating top bar is, from [`Desktop::island`].
struct Island {
    bar: Rect,
    network: Rect,
    volume: Rect,
    language: Rect,
    /// How wide the time is, so the date can follow it in another colour.
    time: u32,
    desks: [Rect; DESKS],
    clock: Rect,
    power: Rect,
}

impl Island {
    /// What a press on a desk dot should reach: the dot with room around it,
    /// because a six-pixel target is one a person misses.
    fn desk_target(&self, index: usize) -> Rect {
        let dot = self.desks[index];
        Rect::new(dot.x.saturating_sub(3), 2, dot.width + 6, TOP - 4)
    }
}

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
    // Before anything allocates, and both the toolkit and the translations do.
    if !nexus_user::heap::init(nexus_user::heap::DEFAULT_SIZE) {
        failed("shell: FAILED: could not get a heap");
        finish();
    }

    let mut buffer = [0u8; 32];
    // Two: the surface, and the directory the settings live in. The second is
    // optional here and not in the compositor -- this program is the thing that
    // gets it wrong if it is missing, and a desktop that would not start
    // because it had no clock would be a worse machine than one with no clock.
    let mut handles = [Handle(0); 2];
    let Ok(received) = nexus_user::receive(COMPOSITOR, &mut buffer, &mut handles) else {
        failed("shell: FAILED: nothing arrived to draw on");
        finish();
    };
    if received.handles == 0 || received.bytes < 16 {
        failed("shell: FAILED: no surface came with the message");
        finish();
    }

    let settings = (received.handles >= 2).then(|| handles[1]);
    let (owner, zone, language, volume) = match settings {
        Some(directory) => read_settings(directory),
        None => {
            nexus_user::log("shell: started without a settings directory; no clock, no name").ok();
            (None, &nexus_time::ZONES[0], None, "100%".to_string())
        }
    };

    // Before the first frame, so that nothing is ever drawn in one language and
    // then redrawn in another. The compositor sends the language too -- what it
    // sends is what the *kernel* is showing, which a person can change with F1;
    // this is what the machine was set up as, and it is the starting point.
    if let Some(tag) = &language {
        nexus_i18n::set_locale(tag);
    }

    // The defaults only when there is genuinely nothing to read, which on
    // a machine nobody has configured is the truth.
    let look = read_look(settings).unwrap_or_default();
    let text_style = (
        match look.font {
            Font::Smooth => nexus_ui::font::Face::Smooth,
            Font::Crisp => nexus_ui::font::Face::Crisp,
        },
        look.smooth,
    );

    let mut desktop = Desktop {
        slots: (read_u32(&buffer, 8) as usize).min(MAX_WINDOWS),
        windows: [state::GONE; MAX_WINDOWS],
        width: read_u32(&buffer, 0),
        height: read_u32(&buffer, 4),
        owner,
        zone,
        look,
        settings,
        stopping: None,
        pending: 0,
        installed: 0,
        clock: String::new(),
        workspace: 0,
        layout: 0,
        occupied: 0,
        date: String::new(),
        volume,
        text_style,
        ime_script: Script::Direct,
    };
    let surface = handles[0];

    let Ok(mapped) = nexus_user::memory_map(surface, SURFACE_AT, true) else {
        failed("shell: FAILED: could not map the strip");
        finish();
    };
    // Checked against the mapping rather than against the message, because
    // memory is handed out in whole pages and the two need not agree.
    if desktop.width as usize * desktop.height as usize * 4 > mapped {
        failed("shell: FAILED: the strip is smaller than the size it was given");
        finish();
    }
    if desktop.slots == 0 {
        failed("shell: FAILED: a desktop with no window slots");
        finish();
    }

    nexus_user::log("shell: took the strip along the bottom of the screen").ok();

    // The line the setup test looks for, and the first thing on this machine
    // that says a person's name back to them. Said once, at the start, because
    // it is a fact about the machine and not an event.
    match &desktop.owner {
        Some(name) => nexus_user::log(&alloc::format!(
            "desktop: welcome, {name} ({}, {})",
            nexus_i18n::LOCALES[nexus_i18n::current_index()].tag,
            desktop.zone.name
        ))
        .ok(),
        None => nexus_user::log("desktop: welcome; this machine has no owner on record").ok(),
    };

    run(&mut desktop);
    finish()
}

/// Read the settings file: who owns this machine, and where it is.
///
/// Every failure is the same answer -- no name, UTC, no language -- because
/// every failure means the same thing to this program. It has a strip to draw
/// and it draws it; what it cannot do is report the problem to anyone, since
/// the thing that would show a message is itself.
fn read_look(directory: Option<Handle>) -> Option<Look> {
    // `None` means "could not read it", not "it says the defaults".
    //
    // Replacing that file means removing the name and making it again, because
    // there is no truncate, so there is a short window in which the name does
    // not exist. A strip that answered that window with the defaults would
    // repaint itself in somebody else's colours for one frame, and -- worse --
    // would then treat the defaults as the current state and not notice the
    // colour that was actually written. The wallpaper did exactly that.
    let directory = directory?;
    let text = read_text(directory, SETTINGS_NAME)?;
    if text.is_empty() {
        return None;
    }
    Some(Look::parse(&text))
}

fn read_settings(directory: Handle) -> (Option<String>, &'static Zone, Option<String>, String) {
    let utc = &nexus_time::ZONES[0];

    let Some(text) = read_text(directory, SETTINGS_NAME) else {
        nexus_user::log("shell: no settings to read; showing the strip without a name").ok();
        return (None, utc, None, "100%".to_string());
    };
    let settings = Settings::parse(&text);

    let owner = settings.get(key::USER_NAME).map(String::from);
    // By name and not by index: an index is a position in a table this program
    // did not build, and a table that gained an entry would silently move every
    // machine's clock.
    let zone = settings
        .get(key::TIMEZONE)
        .and_then(nexus_time::zone_by_name)
        .unwrap_or(utc);
    let language = settings
        .get(key::LANGUAGE)
        .filter(|tag| nexus_i18n::LOCALES.iter().any(|locale| locale.tag == *tag))
        .map(String::from);
    let volume = settings.get(key::VOLUME).unwrap_or("100%").to_string();

    (owner, zone, language, volume)
}

/// A whole text file out of a directory, if it is there and readable.
///
/// Every failure is the same answer, because every failure means the same thing
/// to this program: there is nothing to show. It has a strip to draw either
/// way, and what it cannot do is report the problem to anyone -- the thing that
/// would show a message is itself.
fn read_text(directory: Handle, name: &str) -> Option<String> {
    let file = nexus_user::open(directory, name).ok()?;
    let size = nexus_user::size(file).unwrap_or(0).min(SETTINGS_MAX);
    let mut bytes = alloc::vec![0u8; size];
    let read = nexus_user::read_at(file, 0, &mut bytes).unwrap_or(0);
    nexus_user::close(file).ok();
    bytes.truncate(read);
    String::from_utf8(bytes).ok()
}

/// Draw, say so, and act on whatever comes back.
///
/// Event-driven with one exception. This program redraws when something it
/// shows has changed, and the clock is something it shows: so the wait has a
/// deadline, and a wake-up with nothing behind it re-reads the clock and
/// redraws only if the text differs. On an idle machine that is one frame a
/// minute -- the minute turning -- and not one a second, because fifty-nine of
/// every sixty wake-ups find the same four digits and go back to sleep.
fn run(desktop: &mut Desktop) {
    let mut drawn = 0u32;
    let mut launched = 0u32;
    let mut acted = 0u32;
    let mut announced = false;
    let mut ticked = false;
    let mut said_updates = false;
    let mut said_missed = false;
    // What was last said about where the tabs are, so it is said again only
    // when it is no longer true.
    let mut said_layout = (0u32, 0usize);

    // The channel, watched rather than read directly, because a blocking read
    // is a read with no deadline and the clock needs one.
    let Ok(set) = nexus_user::wait_set() else {
        failed("shell: FAILED: could not make a wait set");
        return;
    };
    const COMPOSITOR_SAID: u64 = 1;
    if nexus_user::watch(set, COMPOSITOR, COMPOSITOR_SAID).is_err() {
        failed("shell: FAILED: could not watch the compositor");
        return;
    }

    // Whether the strip on screen is out of date, and whether the frame that
    // would replace it has been acknowledged. Both, because they are different
    // questions: a frame sent and not yet shown must not be sent again, and a
    // change that arrives while one is in flight must not be forgotten.
    let mut stale = true;
    let mut in_flight = false;

    // Bounded, so a desktop whose compositor stops answering cannot spin. The
    // bound is a backstop and not a schedule: at one frame a minute this is
    // most of a day, and every frame it does draw is one somebody asked for.
    for _ in 0..65_536 {
        if stale && !in_flight {
            desktop.clock = desktop.now();
            desktop.date = desktop.today();
            draw(desktop);
            if nexus_user::send(COMPOSITOR, wire::DAMAGED, &[]).is_err() {
                break;
            }
            drawn += 1;
            stale = false;
            in_flight = true;
        }

        let mut keys = [0u64; 2];
        let Ok(ready) = nexus_user::wait_any_until(set, &mut keys, TICK_MS) else {
            break;
        };
        if ready == 0 {
            // Nothing was said. The only thing that can have changed is the
            // time, so ask it, and draw only if the answer is different.
            // The minute turning is also when the update record is looked at
            // again. Once a minute rather than once a second, because the
            // updater runs at boot and this is a file, not an event -- and a
            // strip that opened a file fifty times a minute to find the same
            // number would be the polling the rest of this avoids.
            // Left alone when it could not be read.
            let now = read_look(desktop.settings).unwrap_or_else(|| desktop.look.clone());
            if now != desktop.look {
                desktop.look = now;
                stale = true;
            }
            if let Some(directory) = desktop.settings {
                let (_, _, _, vol) = read_settings(directory);
                if vol != desktop.volume {
                    desktop.volume = vol;
                    stale = true;
                }
            }

            let seen = desktop.updates();
            let changed = seen != (desktop.pending, desktop.installed);
            if changed {
                desktop.pending = seen.0;
                desktop.installed = seen.1;
                stale = true;
            }
            // Said on the first look and again whenever it changes, rather than
            // only on the first *change*. The updater runs while this window is
            // already up, so the first look is often at a record it has not
            // written yet -- and a line that only appeared when the number
            // moved would be missing on a machine that had nothing to install.
            if changed || !said_updates {
                said_updates = true;
                nexus_user::log(&alloc::format!(
                    "desktop: {} update(s) waiting, {} installed this boot",
                    desktop.pending,
                    desktop.installed
                ))
                .ok();
            }
            if desktop.now() != desktop.clock {
                stale = true;
                // Said once, the first time the clock moves on its own. It is
                // the only evidence from outside this program that the timed
                // wait works: a deadline that never expired would leave this
                // line missing and the strip showing the minute it started in.
                if !ticked {
                    ticked = true;
                    nexus_user::log("shell: the clock moved on without anything being said").ok();
                }
            }
            continue;
        }

        // One message per wake-up, not a drain. The set is level-triggered:
        // whatever is still queued makes it ready again on the next turn round
        // this loop, and taking them one at a time means the clock is checked
        // between them rather than after a burst.
        let mut message = [0u8; 64];
        let mut none = [Handle(0); 1];
        let Ok(received) = nexus_user::receive(COMPOSITOR, &mut message, &mut none) else {
            report(drawn);
            return;
        };
        let message = &message[..received.bytes];

        // Where the tabs are, whenever that changes.
        //
        // Written for the tests, and worth having for that reason alone: a
        // test that clicks a tab has to know where one is, and every time a
        // button was added to the left of them every such test moved. Reading
        // the position out of the machine instead of guessing it means a sixth
        // button costs nothing.
        if (desktop.width, desktop.slots) != said_layout {
            said_layout = (desktop.width, desktop.slots);
            let first = desktop.tab(0);
            nexus_user::log(&alloc::format!(
                "shell: {} tabs start at {} and are {} wide, {} apart",
                desktop.slots,
                first.x,
                first.width,
                first.width + GAP,
            ))
            .ok();
        }

        if message == wire::SHOWN {
            in_flight = false;
            continue;
        }

        if message.starts_with(wire::WINDOWS) && message.len() >= 4 {
            let count = (message.len() - 3).min(MAX_WINDOWS);
            desktop.windows = [state::GONE; MAX_WINDOWS];
            desktop.windows[..count].copy_from_slice(&message[3..3 + count]);
            // Then the desk on screen, its layout, and which desks have
            // windows. Each is optional, so an older compositor still works.
            let tail = 3 + MAX_WINDOWS;
            if let Some(&desk) = message.get(tail) {
                desktop.workspace = desk.min(DESKS as u8 - 1);
            }
            if let Some(&layout) = message.get(tail + 1) {
                desktop.layout = layout;
            }
            if message.len() >= tail + 4 {
                desktop.occupied = u16::from_le_bytes([message[tail + 2], message[tail + 3]]);
            }
            stale = true;
            continue;
        }

        if message.starts_with(wire::LANGUAGE) && message.len() >= 7 {
            let index = read_u32(message, 3) as usize;
            // Set by tag rather than by index, because an index is a position
            // in a table this program did not build. The tag is what both sides
            // actually agree on.
            if let Some(locale) = nexus_i18n::LOCALES.get(index) {
                nexus_i18n::set_locale(locale.tag);
                if !announced {
                    announced = true;
                    nexus_user::log("shell: drew its strip in the language it was told").ok();
                }
            }
            stale = true;
            continue;
        }

        // The compositor announcing the text face: switch at once so the
        // strip redraws in the face the machine is set to.
        if message.starts_with(wire::FONT_FACE) && message.len() >= 8 {
            let face = read_u32(message, 4);
            desktop.text_style = if face == 1 {
                (nexus_ui::font::Face::Smooth, true)
            } else {
                (nexus_ui::font::Face::Crisp, true)
            };
            nexus_user::log("shell: text face changed").ok();
            stale = true;
            continue;
        }

        // The compositor announcing the input script: switch at once so the
        // strip's indicator agrees with what typing produces.
        if message.starts_with(wire::IME_SCRIPT) && message.len() >= 8 {
            let script = read_u32(message, 4);
            desktop.ime_script = match script {
                1 => Script::Hiragana,
                2 => Script::Katakana,
                _ => Script::Direct,
            };
            nexus_user::log(&alloc::format!(
                "shell: input script is now {}",
                desktop.ime_script.name()
            ))
            .ok();
            stale = true;
            continue;
        }

        if message.starts_with(wire::CLICK) && message.len() >= 11 {
            let x = read_u32(message, 3);
            let y = read_u32(message, 7);
            let acted_on = clicked(desktop, x, y);
            if acted_on.is_none() && !said_missed {
                // Once, and with the numbers. A press that lands on nothing is
                // ordinary -- there is space between the tabs -- but a press
                // that lands on nothing *when somebody meant it to land on
                // something* is the hardest thing here to work out afterwards,
                // because the only evidence is a click that did not happen.
                said_missed = true;
                nexus_user::log(&alloc::format!(
                    "shell: a press at ({x}, {y}) in a {}x{} strip landed on nothing;                      the launcher is at {}..{}, tabs start at {} and are {} wide",
                    desktop.width,
                    desktop.height,
                    desktop.launcher().x,
                    desktop.launcher().x + desktop.launcher().width,
                    desktop.tab(0).x,
                    desktop.tab(0).width
                ))
                .ok();
            }
            if let Some(sent) = acted_on {
                // Logged the first time rather than counted up and reported at
                // the end: this program ends when the compositor does, and a
                // claim that only appears at shutdown is a claim nothing can
                // check while the machine is running.
                if acted == 0 {
                    nexus_user::log("shell: turned a click in the strip into a command").ok();
                }
                acted += 1;
                if sent {
                    if launched == 0 {
                        nexus_user::log("shell: asked for a program to be started").ok();
                    }
                    launched += 1;
                }
            }
            // No repaint asked for: the compositor answers with a new list, and
            // drawing a state this program merely expected would be a strip
            // that lies for as long as the compositor takes to disagree.
            continue;
        }
    }

    report(drawn);
}

/// Decide what a click in the strip meant, and say so.
///
/// Returns `None` if it landed on nothing, and otherwise whether it started a
/// program. Nothing is changed here: this program says what should happen and
/// the compositor decides whether it does.
fn clicked(desktop: &mut Desktop, x: u32, y: u32) -> Option<bool> {
    // The floating top bar. Its controls are checked first; a press between
    // them falls through to the session buttons at the right edge.
    if y < TOP {
        let island = desktop.island();
        for index in 0..DESKS {
            if island.desk_target(index).contains(x, y) {
                let mut message = [0u8; 8];
                message[..4].copy_from_slice(wire::DESK);
                message[4..8].copy_from_slice(&(index as u32).to_le_bytes());
                nexus_user::log(&alloc::format!(
                    "shell: desk {} chosen in the top bar",
                    index + 1
                ))
                .ok();
                return nexus_user::send(COMPOSITOR, &message, &[])
                    .ok()
                    .map(|_| false);
            }
        }
        let target = |area: Rect| Rect::new(area.x.saturating_sub(5), 2, area.width + 10, TOP - 4);
        if target(island.network).contains(x, y) {
            nexus_user::log("shell: network chip clicked, opening network tool").ok();
            return nexus_user::send(COMPOSITOR, wire::NETOOL, &[])
                .ok()
                .map(|_| true);
        }
        if target(island.volume).contains(x, y) {
            nexus_user::log("shell: audio chip clicked, opening settings").ok();
            return nexus_user::send(COMPOSITOR, wire::SETTINGS, &[])
                .ok()
                .map(|_| true);
        }
        if target(island.language).contains(x, y) {
            let next_locale = nexus_i18n::next_locale();
            nexus_user::log(&alloc::format!(
                "shell: toggled IME language to {}",
                next_locale.tag
            ))
            .ok();
            return Some(true);
        }
        if target(island.power).contains(x, y) {
            nexus_user::log("shell: power glyph clicked, toggling the Control Center").ok();
            return nexus_user::send(COMPOSITOR, wire::CONTROL, &[])
                .ok()
                .map(|_| true);
        }
        if target(island.clock).contains(x, y) && island.clock.width > 0 {
            nexus_user::log("shell: clock clicked, opening calculator").ok();
            return nexus_user::send(COMPOSITOR, wire::CALC, &[])
                .ok()
                .map(|_| true);
        }
    }

    if desktop.terminal().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::TERMINAL, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.assist().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::ASSIST, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.pictures().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::PICTURES, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.packages().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::PACKAGES, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.settings().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::SETTINGS, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.web().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::BROWSE, &[])
            .ok()
            .map(|_| true);
    }

    if desktop.ime_rect().contains(x, y) {
        // Click the indicator to cycle the input script, like clicking the
        // language bar on a Windows taskbar. The compositor owns the script
        // and broadcasts the result on `ime `, so this just asks.
        nexus_user::log("shell: clicked the input-script indicator").ok();
        return nexus_user::send(COMPOSITOR, wire::IME_SCRIPT, &[])
            .ok()
            .map(|_| false);
    }

    if desktop.leave().contains(x, y) {
        nexus_user::log("shell: somebody pressed the button that ends the session").ok();
        return nexus_user::send(COMPOSITOR, wire::QUIT, &[])
            .ok()
            .map(|_| false);
    }

    // Off and restart both stop the machine, so both say what is happening in
    // the strip *before* the message goes. The compositor darkens everything
    // above this strip and leaves it alone, so this line is the last thing on
    // the screen -- which is the whole reason it is written here, by the one
    // program in the session that draws text.
    if desktop.shutdown().contains(x, y) {
        nexus_user::log("shell: somebody pressed the button that turns the machine off").ok();
        desktop.stopping = Some(nexus_i18n::text("shell.shuttingdown").to_string());
        draw(desktop);
        nexus_user::send(COMPOSITOR, wire::DAMAGED, &[]).ok();
        return nexus_user::send(COMPOSITOR, wire::HALT, &[])
            .ok()
            .map(|_| false);
    }

    if desktop.restart().contains(x, y) {
        nexus_user::log("shell: somebody pressed the button that restarts the machine").ok();
        desktop.stopping = Some(nexus_i18n::text("shell.restarting").to_string());
        draw(desktop);
        nexus_user::send(COMPOSITOR, wire::DAMAGED, &[]).ok();
        return nexus_user::send(COMPOSITOR, wire::RESTART, &[])
            .ok()
            .map(|_| false);
    }

    if desktop.sleep().contains(x, y) {
        nexus_user::log("shell: somebody pressed the button that puts the screen out").ok();
        return nexus_user::send(COMPOSITOR, wire::SLEEP, &[])
            .ok()
            .map(|_| false);
    }

    if desktop.launcher().contains(x, y) {
        return nexus_user::send(COMPOSITOR, wire::OPEN, &[])
            .ok()
            .map(|_| true);
    }

    for slot in 0..desktop.slots {
        if !desktop.tab(slot).contains(x, y) {
            continue;
        }
        let command = match desktop.windows[slot] {
            state::AWAY => wire::SHOW,
            state::SHOWN | state::FOCUSED => wire::HIDE,
            // A tab for a window that has ended is a tab that does nothing.
            // Left drawn, because a gap where a tab was is a strip that
            // reshuffles under the pointer.
            _ => return None,
        };
        let mut message = [0u8; 8];
        message[..command.len()].copy_from_slice(command);
        message[4..8].copy_from_slice(&(slot as u32).to_le_bytes());
        return nexus_user::send(COMPOSITOR, &message, &[])
            .ok()
            .map(|_| false);
    }

    None
}

/// Draw the whole strip.
fn draw(desktop: &Desktop) {
    let mut canvas = unsafe { Canvas::packed(SURFACE_AT, desktop.width, desktop.height) };
    canvas.set_layer(true);
    canvas.set_text_style(desktop.text_style.0, desktop.text_style.1);
    // Zero is transparent only for the desktop overlay. All app surfaces
    // retain their original opaque pixel format.
    canvas.fill(canvas.bounds(), Colour(0));
    let ink = Colour::rgb(38, 45, 63);
    let muted = Colour::rgb(99, 110, 132);
    let accent = Colour(desktop.look.accent.packed());
    if let Some(what) = &desktop.stopping {
        canvas.fill(canvas.bounds(), Colour::rgb(235, 239, 248));
        canvas.text_centred(canvas.bounds(), what, ink);
        return;
    }
    draw_island(&mut canvas, desktop, ink, muted, accent);

    // The session controls: their own small glass pill at the right edge.
    let first = desktop.sleep();
    let last = desktop.leave();
    let left = first.x.saturating_sub(6);
    let session = Rect::new(
        left,
        1,
        (last.x + last.width + 6).saturating_sub(left),
        TOP - 2,
    );
    canvas.fill_rounded(session, session.height / 2, Colour(0x78ff_ffff));
    canvas.fill_rounded(
        session.inset(1),
        (session.height / 2).saturating_sub(1),
        Colour(0xbcf4_f5fb),
    );
    for (area, label) in [
        (desktop.sleep(), "shell.sleep"),
        (desktop.restart(), "shell.restart"),
        (desktop.shutdown(), "shell.shutdown"),
        (desktop.leave(), "shell.leave"),
    ] {
        canvas.text_centred(area, nexus_i18n::text(label), muted);
    }
    let dock = Rect::new(desktop.dock_left(), TOP, desktop.dock_width(), 66);
    canvas.fill_rounded(dock, 18, Colour(0xaef5f3ff));
    canvas.fill_rounded(
        Rect::new(dock.x + 8, dock.y, dock.width.saturating_sub(16), 1),
        0,
        Colour::rgb(249, 251, 255),
    );
    let colours = [
        0x6868e8, 0x348fe8, 0x374152, 0x8795aa, 0xe9a84a, 0x47b5a2, 0xc77ad6,
    ];
    let labels = [
        "shell.launch",
        "shell.web",
        "shell.term",
        "shell.settings",
        "shell.packages",
        "shell.pictures",
        "shell.assist",
    ];
    for index in 0..7 {
        let area = desktop.app(index);
        let icon = Rect::new(
            area.x + area.width.saturating_sub(28) / 2,
            area.y,
            28.min(area.width),
            28,
        );
        canvas.fill_rounded(icon, 8, Colour(colours[index as usize]));
        let white = Colour::rgb(255, 255, 255);
        match index {
            0 => {
                for row in 0..2 {
                    for column in 0..2 {
                        canvas.fill_rounded(
                            Rect::new(icon.x + 7 + column * 8, icon.y + 7 + row * 8, 6, 6),
                            2,
                            white,
                        );
                    }
                }
            }
            1 => {
                canvas.outline(icon.inset(6), 1, white);
                canvas.fill(Rect::new(icon.x + 6, icon.y + 13, 16, 2), white);
                canvas.fill(Rect::new(icon.x + 13, icon.y + 6, 2, 16), white);
            }
            2 => {
                canvas.text(icon.x + 6, icon.y + 6, ">_", white);
            }
            3 => {
                canvas.fill_rounded(icon.inset(6), 8, white);
                canvas.fill_rounded(icon.inset(10), 4, Colour(colours[index as usize]));
            }
            4 => {
                canvas.outline(icon.inset(6), 2, white);
                canvas.fill(Rect::new(icon.x + 13, icon.y + 6, 2, 16), white);
            }
            5 => {
                canvas.outline(icon.inset(5), 1, white);
                canvas.fill_rounded(Rect::new(icon.x + 9, icon.y + 9, 4, 4), 2, white);
                canvas.fill(Rect::new(icon.x + 8, icon.y + 18, 12, 3), white);
            }
            _ => {
                canvas.text(icon.x + 6, icon.y + 6, "AI", white);
            }
        }
        let label = nexus_i18n::text(labels[index as usize]);
        if nexus_ui::measure(label) <= area.width {
            canvas.text_centred(Rect::new(area.x, area.y + 30, area.width, 16), label, ink);
        }
    }
    for slot in 0..desktop.slots {
        let area = desktop.tab(slot);
        let state = desktop.windows[slot];
        if state == state::GONE {
            continue;
        }
        let colour = if state == state::FOCUSED {
            accent
        } else {
            muted
        };
        canvas.fill_rounded(Rect::new(area.x + 9, area.y + 2, 6, 6), 3, colour);
        if state == state::AWAY {
            canvas.fill_rounded(
                Rect::new(area.x + 10, area.y + 3, 4, 4),
                2,
                Colour::rgb(232, 237, 245),
            );
        }
    }
    if let Some(text) = desktop.update_line() {
        canvas.text(dock.x + 250, TOP + 52, &text, muted);
    }

    // The input-script indicator: bottom-right, like a language bar.
    // Pill-shaped, glass-filled, with the current script's name inside.
    let ime = desktop.ime_rect();
    canvas.fill_rounded(ime, ime.height / 2, Colour(0x78ff_ffff));
    canvas.fill_rounded(
        ime.inset(1),
        (ime.height / 2).saturating_sub(1),
        Colour(0xbcf4_f5fb),
    );
    canvas.text_centred(ime, desktop.ime_script.name(), ink);
}

/// The floating top bar: a glass island in the middle of the screen.
fn draw_island(canvas: &mut Canvas, desktop: &Desktop, ink: Colour, muted: Colour, accent: Colour) {
    let island = desktop.island();
    let bar = island.bar;
    // Glass: a bright rim, a translucent body, and a highlight along the top
    // edge where the light would catch it.
    canvas.fill_rounded(bar, bar.height / 2, Colour(0x78ff_ffff));
    canvas.fill_rounded(
        bar.inset(1),
        (bar.height / 2).saturating_sub(1),
        Colour(0xbcf4_f5fb),
    );
    canvas.fill_rounded(
        Rect::new(
            bar.x + bar.height / 2,
            bar.y + 1,
            bar.width.saturating_sub(bar.height),
            1,
        ),
        0,
        Colour(0xb0ff_ffff),
    );

    network_icon(canvas, island.network, ink);
    let muted_sound = desktop.volume.starts_with('0');
    speaker_icon(canvas, island.volume, ink, muted_sound);
    canvas.text(
        island.language.x,
        island.language.y,
        nexus_i18n::text("shell.lang"),
        ink,
    );

    for (index, dot) in island.desks.iter().enumerate() {
        let colour = if index == usize::from(desktop.workspace) {
            accent
        } else if desktop.occupied & (1 << index) != 0 {
            Colour(0xb026_2d3f)
        } else {
            Colour(0x4826_2d3f)
        };
        canvas.fill_rounded(*dot, dot.height / 2, colour);
    }

    if island.clock.width > 0 {
        canvas.text(island.clock.x, island.clock.y, &desktop.clock, ink);
        if !desktop.date.is_empty() {
            canvas.text(
                island.clock.x + island.time + 10,
                island.clock.y,
                &desktop.date,
                muted,
            );
        }
    }
    power_icon(canvas, island.power, ink);
}

/// Points on a circle of radius 1000, sixteen to a turn, starting straight up
/// and going clockwise. Integers, because the user target has no floating
/// point it would want to spend on an icon.
const CIRCLE: [(i32, i32); 16] = [
    (0, -1000),
    (383, -924),
    (707, -707),
    (924, -383),
    (1000, 0),
    (924, 383),
    (707, 707),
    (383, 924),
    (0, 1000),
    (-383, 924),
    (-707, 707),
    (-924, 383),
    (-1000, 0),
    (-924, -383),
    (-707, -707),
    (-383, -924),
];

/// Part of a circle, from one sixteenth-turn step to another, clockwise.
fn arc(canvas: &mut Canvas, cx: i32, cy: i32, radius: i32, from: usize, to: usize, colour: Colour) {
    let mut step = from;
    while step != to {
        let next = (step + 1) % CIRCLE.len();
        let (ax, ay) = CIRCLE[step];
        let (bx, by) = CIRCLE[next];
        canvas.line_aa(
            cx + ax * radius / 1000,
            cy + ay * radius / 1000,
            cx + bx * radius / 1000,
            cy + by * radius / 1000,
            colour,
        );
        step = next;
    }
}

/// Three rising bars: the network.
fn network_icon(canvas: &mut Canvas, area: Rect, colour: Colour) {
    for (index, height) in [5u32, 9, 13].into_iter().enumerate() {
        let x = area.x + 2 + index as u32 * 5;
        canvas.fill_rounded(Rect::new(x, area.y + 14 - height, 3, height), 1, colour);
    }
}

/// A speaker, with sound coming out of it or a cross through it.
fn speaker_icon(canvas: &mut Canvas, area: Rect, colour: Colour, silent: bool) {
    let (x, y) = (area.x as i32, area.y as i32);
    canvas.fill(Rect::new(area.x + 1, area.y + 6, 3, 5), colour);
    for row in 0..9i32 {
        let reach = 4 - (row - 4).abs();
        canvas.fill(
            Rect::new(
                area.x + 4,
                (y + 4 + row) as u32,
                (reach.max(0) + 2) as u32,
                1,
            ),
            colour,
        );
    }
    if silent {
        canvas.line_aa(x + 11, y + 5, x + 15, y + 11, colour);
        canvas.line_aa(x + 15, y + 5, x + 11, y + 11, colour);
    } else {
        arc(canvas, x + 8, y + 8, 4, 2, 6, colour);
        arc(canvas, x + 8, y + 8, 7, 2, 6, colour);
    }
}

/// The power symbol: a broken ring with a stroke through the gap.
fn power_icon(canvas: &mut Canvas, area: Rect, colour: Colour) {
    let (cx, cy) = (area.x as i32 + 8, area.y as i32 + 9);
    arc(canvas, cx, cy, 6, 2, 14, colour);
    arc(canvas, cx, cy, 5, 2, 14, colour);
    canvas.fill(Rect::new(area.x + 7, area.y + 1, 2, 8), colour);
}

/// Say what this program did, at the end.
///
/// Only the drawing. What it was asked to do is logged as it happens, because
/// this program ends when the compositor does and a claim that appears only at
/// shutdown is a claim nothing can check while the machine is running.
fn report(drawn: u32) {
    if drawn > 0 {
        nexus_user::log("shell: drew the desktop strip for as long as it was asked to").ok();
    }
}

/// Read a little-endian `u32` out of a message.
fn read_u32(buffer: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buffer[offset],
        buffer[offset + 1],
        buffer[offset + 2],
        buffer[offset + 3],
    ])
}

/// Whether anything has gone wrong, for the status this program exits with.
static FAILED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Say what happened and stop. Never returns.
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
    nexus_user::log("shell: PANIC").ok();
    nexus_user::exit_with(2)
}
