//! `compositor`: the process that owns the display.
//!
//! Everything drawn before this was drawn by whoever could reach the
//! framebuffer. The kernel drew the banner and the status panel because it had
//! the framebuffer; `paint` drew a rectangle because it was handed the
//! framebuffer. Both are the same arrangement — draw by having the display —
//! and it does not survive a second program wanting to draw.
//!
//! This is the other arrangement. One process holds the display. Everyone else
//! holds a *surface*: memory of their own, of a size they were told, that they
//! draw into and never see the destination of. A client cannot scribble over
//! another client's window because it cannot reach one; cannot read what
//! another client is showing for the same reason; and cannot be broken by this
//! program moving things around, because it was never told where it was.
//!
//! # What it does
//!
//! Asks for two clients, gives each a surface, and lays them out side by side
//! in the rectangle the kernel reserved for it. Then it waits — on every client
//! channel and every client process at once, in one wait set — and does one of
//! two things with whatever it hears:
//!
//! * a client says it has drawn, so its surface is copied to the display and
//!   it is told it may draw again;
//! * a client has ended, so its tile is cleared and it is forgotten;
//! * a key was pressed, so it goes to whichever client has focus.
//!
//! All three arrive through the same wait, which is why a wait set had to exist
//! before this program could. A compositor that blocked reading one client
//! would stop compositing for everyone else the moment that client stopped
//! talking; one that could not hear a client *end* would hold a dead client's
//! tile on screen forever; and one that had to choose between waiting for a
//! client and waiting for the keyboard would be deaf to one of them.
//!
//! # Focus
//!
//! Keys go to one client and not to all of them, and tab moves which. That is
//! the first piece of policy this program owns rather than the kernel: the
//! kernel knows a key was pressed and has no idea what a window is, let alone
//! which one someone is looking at. A compositor that sent every key to every
//! client would be broadcasting rather than routing, and that is how what
//! someone types into one window arrives in another.
//!
//! Which client has focus is drawn as a ring around its tile — by this program,
//! over the client's own pixels, after its surface has been copied out. That is
//! what a decoration is: something the client did not draw, cannot draw and
//! cannot remove. A client that could paint its own focus ring could claim a
//! focus it does not have.
//!
//! # Windows
//!
//! A window can be picked up by its title bar and carried, and one that is
//! clicked comes to the front. Both are this program's alone: the client is
//! never told where it is, so it cannot notice being moved, and the bar is a
//! decoration -- drawn over the client's own pixels, after its surface has been
//! copied out, so a client can neither draw one nor remove the one it has.
//!
//! Once windows can move they can overlap, and once they overlap there has to
//! be an order. It is kept back-to-front and a click raises what was clicked.
//! Painting is then a full recomposite of the rectangle this program owns:
//! clear it, and draw every window in order. That is more work than repainting
//! what changed, and it is what makes overlap simply work -- a compositor that
//! repainted only the damaged tile would leave the window above it with a hole
//! in it, and getting that right needs the damage arithmetic that this does not
//! have and does not yet need. The rectangle is ninety thousand pixels.
//!
//! # Resizing
//!
//! A window has a grip in its bottom-right corner, and dragging it makes the
//! window bigger or smaller. That needs a *new surface*: a client's surface is
//! tightly packed, so its size is its shape, and there is no changing one
//! without replacing the other. So the compositor makes a new memory object,
//! copies across what still fits, hands the client a handle to it, and unmaps
//! and drops the old one.
//!
//! The client is told a size and given a handle and nothing else. It is not
//! told why, or where the window is, or that anyone can see it -- a client that
//! had to be told why its window changed size would be a client that knew it
//! had a window.
//!
//! Copying across what still fits is not necessary and it is what keeps a
//! resize from flashing: without it the window is blank until the client draws
//! its next frame, which at two frames a second is half a second of black.
//!
//! # Minimising
//!
//! The right button on a title bar puts a window away, and a strip along the
//! bottom of the rectangle holds a tab for each one that has been put away.
//! Clicking a tab brings its window back, raised and focused.
//!
//! The tab is the whole reason minimising is a feature rather than a trap. A
//! window that can be put away and not brought back has been destroyed with
//! extra steps, and the client would go on drawing frames into a surface
//! nobody would ever see again. So the strip is *reserved*: windows are laid
//! out and clamped within the rectangle above it, and cannot be moved over the
//! one place that can undo the thing.
//!
//! A minimised client is still told its frames are shown. It has not been
//! stopped, it is not being punished, and it does not know: a client that could
//! tell whether it was visible would be a client that could behave differently
//! when nobody was looking.
//!
//! # What it is not
//!
//! No window that is not a rectangle.

#![no_std]
#![no_main]

extern crate alloc;
mod gpu;
mod wm;

/// Where this program's allocations come from.
///
/// It went the whole of its life without one: a compositor moves pixels and
/// never needed a string it had not been given. What it needs one for now is
/// arithmetic it has to report -- how much of the display each repaint actually
/// touched -- and a number that cannot be printed is a measurement nobody can
/// check.
#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

use core::panic::PanicInfo;

use nexus_user::Handle;

/// The channel the kernel hands the display over on.
const KERNEL: Handle = Handle(1);
/// The channel to whoever is allowed to start programs.
const SPAWNER: Handle = Handle(2);
/// The channel keys arrive on.
const KEYS: Handle = Handle(3);
/// The channel pointer movements arrive on.
const POINTER: Handle = Handle(4);
/// The network.
///
/// Held for the same reason as the settings directory, and read no more than
/// that one is: this program's business is the display. What it does with this
/// is hand it to the browser, and a compositor that could not would be a
/// machine where nothing started from the desktop could reach the wire.
const NETWORK: Handle = Handle(6);

/// The filesystem, held to lend to a terminal and read by nothing here.
///
/// Except for one file: [`open_roots`] reaches through it for the root
/// certificate store, so that a browser can be handed that one file rather than
/// the disk it sits on.
const FILESYSTEM: Handle = Handle(7);

/// Where the root certificate store lives on the store.
const SYSTEM: &str = "SYSTEM";
const ROOTS: &str = "ROOTS.NXR";

/// The speaker, held on the same terms and never used by this program.
///
/// A compositor that made a noise of its own would be a compositor with an
/// opinion about when a machine should beep, and that belongs to whatever the
/// person is actually using.
const SOUND: Handle = Handle(8);
/// And what the machine is doing: memory, processors, processes.
///
/// Lent to the terminal, which is where somebody asks a machine about itself.
/// Held separately from everything else because it is the one endowment that
/// describes the person using the machine rather than what a program may do to
/// it -- so a program can be given the disk and the speaker and not this.
const MACHINE: Handle = Handle(9);

/// The channel a removable drive is reached through.
///
/// Held on the same terms as the rest and read by nothing here: what this
/// program does with it is lend it to the window that looks at files.
const REMOVABLE: Handle = Handle(11);

/// The channel that stops the machine.
///
/// Held to pass a request on, and never used on this program's own initiative.
/// A compositor that could turn the machine off by itself would be a
/// compositor with an opinion about when somebody has finished, which is not a
/// decision anything drawing windows should make. The desktop asks; this sends
/// the ask on.
const POWER: Handle = Handle(10);

/// The directory the system's settings live in.
///
/// Never read here. This program's whole business is the display, and what it
/// does with this handle is hand it to the one program that has business in it:
/// the setup wizard, on a machine that has never been configured. Holding a
/// handle in order to pass it on is a real thing to hold -- the alternative is
/// the wizard asking the kernel for the filesystem, which is ambient authority
/// with more steps.
const SETTINGS: Handle = Handle(5);

/// The keys this program gives the keyboard and the pointer in its wait set.
///
/// Above anything a client can be given, since client keys are an index shifted
/// left with a bit for which of its two things became ready.
const KEY_KEYBOARD: u64 = 0xFFFF;
const KEY_POINTER: u64 = 0xFFFE;
/// And the desktop's, whose channel and process are watched like a client's.
const KEY_SHELL: u64 = 0xFFFD;
const KEY_SHELL_ENDED: u64 = 0xFFFC;
/// The wallpaper's channel, which carries only "I have drawn".
const KEY_WALL: u64 = 0xFFFB;

/// The pointer, and what it is over.
///
/// Where it is on the screen is this program's business and nobody else's. The
/// mouse reports that it *moved*, never where it is -- it cannot know, because
/// where a pointer is depends on how large the screen is and what is on it.
struct Pointer {
    x: u32,
    y: u32,
    /// Whether a button was down at the last report, so that a press can be
    /// told from being held. A compositor that acted on "down" rather than on
    /// "went down" would refocus a window forty times a second while somebody
    /// held the button.
    held: bool,
    /// The same, for the right button, which puts a window away.
    other_held: bool,
    /// Every button as of the last movement acted on, so that a run of
    /// movements with nothing pressed or released can be acted on once.
    buttons: u32,
    /// What is under it, saved before the cursor was drawn over it.
    beneath: [u32; CURSOR * CURSOR],
    /// Whether `beneath` holds anything, and where it was taken from.
    drawn: Option<(u32, u32)>,
    /// The window being carried, and where it was grabbed within it.
    ///
    /// The offset matters: without it a window would jump so that its corner
    /// met the pointer the instant it was picked up, which is not what picking
    /// something up looks like.
    dragging: Option<Drag>,
}

/// What dragging is doing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Carrying the window.
    Moving,
    /// Changing its size from the bottom-right corner.
    Resizing,
}

/// A window being carried or resized.
struct Drag {
    tile: usize,
    doing: Doing,
    grab_x: u32,
    grab_y: u32,
    /// Whether this drag has already said so.
    ///
    /// Said when the window first *moves*, not when it is taken hold of: a
    /// press on a title bar that never moves anywhere is not a window being
    /// carried, and a line per movement would be a hundred lines a second.
    announced: bool,
}

/// How large the pointer is, in pixels.
const CURSOR: usize = 10;

/// How the pointer has felt: how many pointer messages arrived, how many
/// frames were drawn for them, and how long those frames took.
///
/// Reported every few seconds while the pointer is in use, because a pointer
/// that lags behind the hand looks fine in every other figure this program
/// keeps -- every packet arrives, every click lands -- and is still broken.
struct Feel {
    frames: u64,
    total_ms: u64,
    worst_ms: u64,
    reported_moves: u32,
    last_report: u64,
}

impl Feel {
    fn new() -> Self {
        Self {
            frames: 0,
            total_ms: 0,
            worst_ms: 0,
            reported_moves: 0,
            last_report: nexus_user::uptime(),
        }
    }

    /// Say how it went, at most every five seconds and only if it moved.
    fn report(&mut self, moves: u32) {
        let now = nexus_user::uptime();
        if now.saturating_sub(self.last_report) < 5_000 || moves == self.reported_moves {
            return;
        }
        let messages = moves.wrapping_sub(self.reported_moves);
        let average = self.total_ms / self.frames.max(1);
        nexus_user::log(&alloc::format!(
            "compositor: pointer {messages} messages in {} frames, {average} ms average, {} ms worst",
            self.frames,
            self.worst_ms
        ))
        .ok();
        self.reported_moves = moves;
        self.last_report = now;
        self.frames = 0;
        self.total_ms = 0;
        self.worst_ms = 0;
    }
}

/// How long painting takes, said now and then.
///
/// Repaints only, not pointer moves, which `Feel` covers. The first report
/// comes early and later ones further apart, so a session that runs all day
/// does not fill the log with them.
struct Meter {
    repaints: u32,
    total_ms: u64,
    worst_ms: u64,
    pixels: u64,
    report_at: u32,
    by: &'static str,
}

impl Meter {
    const fn new() -> Self {
        Self {
            by: "CPU",
            repaints: 0,
            total_ms: 0,
            worst_ms: 0,
            pixels: 0,
            report_at: 60,
        }
    }

    fn note(&mut self, took: u64, pixels: u64, by: &'static str) {
        // One painter's figures are not mixed with the other's.
        if self.by != by {
            *self = Self { by, ..Self::new() };
        }
        self.repaints += 1;
        self.total_ms += took;
        self.worst_ms = self.worst_ms.max(took);
        self.pixels += pixels;
        if self.repaints < self.report_at {
            return;
        }
        let count = u64::from(self.repaints);
        nexus_user::log(&alloc::format!(
            "compositor: {count} repaints by the {by}, {} ms average, {} ms worst, {} pixels average",
            self.total_ms / count,
            self.worst_ms,
            self.pixels / count
        ))
        .ok();
        *self = Self {
            report_at: (self.report_at * 2).min(2_000),
            by,
            ..Self::new()
        };
    }
}

/// What a movement looks like on the wire: two signed numbers and the buttons.
mod pointer {
    pub const SIZE: usize = 12;
    pub const LEFT: u32 = 1 << 0;
    pub const RIGHT: u32 = 1 << 1;
}

/// What a key looks like on the wire: a kind, then a number.
///
/// Only tab is named here, because it is the only one this program acts on
/// itself. Everything else is forwarded without being looked at -- a compositor
/// that inspected the keys it routes would be a compositor that could read what
/// someone typed into a window.
#[allow(dead_code)]
mod key {
    pub const CHARACTER: u8 = 1;
    pub const BACKSPACE: u8 = 2;
    pub const ENTER: u8 = 3;
    pub const ESCAPE: u8 = 4;
    pub const TAB: u8 = 5;
    pub const FUNCTION: u8 = 6;
    pub const LANGUAGE: u8 = 7;
    pub const MOVE: u8 = 8;
    pub const SUPER: u8 = 9;
    /// Not a key: the text face the machine is set to, as a number.
    ///
    /// Mirrored here so the kernel can announce a face change the same way it
    /// announces a language one; until it does, the compositor reads the
    /// settings file itself and broadcasts the face to every client.
    pub const FONT: u8 = 10;
    pub const SIZE: usize = 5;
}

/// What this program and the desktop say to each other.
///
/// The desktop is a client with a list: it is told which windows exist and what
/// state each is in, and it says what should happen to them. It cannot do any
/// of it itself -- it has no handle to a window, no way to reach the display,
/// and no idea where its own strip is.
/// What a client says to this program.
mod wire {
    /// This client has drawn. Optionally followed by four little-endian `u32`s
    /// -- x, y, width, height in the client's own surface -- saying which part
    /// of it changed. Without them it means the whole surface, which is what
    /// every client meant before the rectangle existed and what any client may
    /// still mean.
    pub const DAMAGED: &[u8] = b"damaged";
}

mod desk {
    /// Here is every window and what state it is in.
    pub const WINDOWS: &[u8] = b"win";
    /// Somebody clicked in the strip, at these coordinates within it.
    pub const CLICK: &[u8] = b"clk";
    /// The interface language is now this.
    pub const LANGUAGE: &[u8] = b"lng";
    /// The text face is now this: `crisp` or `smooth`, as one byte.
    pub const FONT: &[u8] = b"fnt ";
    /// The input script is now this: `Direct` (0), `Hiragana` (1), `Katakana` (2).
    ///
    /// One value for the whole machine, announced by the compositor whenever it
    /// changes -- so the strip's indicator and every typing window agree.
    pub const IME: &[u8] = b"ime ";
    /// Cycle active workspace.
    pub const CYCLE_WORKSPACE: &[u8] = b"wksp";
    /// Go to the desk numbered by the little-endian `u32` that follows.
    pub const DESK: &[u8] = b"desk";
    /// Open the Control Center, or close it if it is open.
    pub const CONTROL: &[u8] = b"ctrl";
    /// Lock the screen until the account's password is typed.
    pub const LOCK: &[u8] = b"lock";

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
    /// Show this machine its own settings.
    pub const SETTINGS: &[u8] = b"sett";
    /// Show what there is to install.
    pub const PACKAGES: &[u8] = b"pkgs";
    /// Show the pictures on this machine.
    pub const PICTURES: &[u8] = b"pics";
    /// Open a window a file can be written in.
    pub const EDITOR: &[u8] = b"edit";
    /// Open a window for moving files about.
    pub const FILES: &[u8] = b"file";
    /// Start the agent.
    pub const ASSIST: &[u8] = b"asst";
    /// Unpack whatever was downloaded.
    pub const UNPACK: &[u8] = b"unpk";
    /// Draw a solid, in three dimensions, with the processor.
    pub const SOLID: &[u8] = b"sold";
    /// Start the local game demo; no Steam account is involved.
    pub const GAME: &[u8] = b"game";
    /// Start the signed-out Steam integration preview.
    pub const STEAM: &[u8] = b"stim";
    /// Start the Task Manager.
    pub const TASKMGR: &[u8] = b"task";
    /// Start the Calculator.
    pub const CALC: &[u8] = b"calc";
    /// Start the cube the host's GPU draws.
    pub const CUBE: &[u8] = b"cube";
    /// Start the Device Manager.
    pub const DEVMGR: &[u8] = b"devm";
    /// Start the Synthesizer & Music Studio.
    pub const MUSIC: &[u8] = b"musi";
    /// Start the Paint & Pixel Art Studio.
    pub const PAINT: &[u8] = b"pain";
    /// Start the Archive & Package Manager.
    pub const ARCHIVE: &[u8] = b"arch";
    /// Find out what is on the network.
    pub const NETOOL: &[u8] = b"netw";
    /// Ask the machine which Linux calls it does not have.
    pub const PROBE: &[u8] = b"prob";
    /// Move a file and look at where it went.
    pub const FILEPROBE: &[u8] = b"fchk";
    /// End the session.
    ///
    /// The desktop asks; this program does it. Which is the right way round: a
    /// dock that could not end a session would be a machine with no way out
    /// except the power switch, and a dock that ended it *itself* would be a
    /// dock deciding when the display stops.
    pub const QUIT: &[u8] = b"quit";
    /// Turn the machine off.
    pub const HALT: &[u8] = b"halt";
    /// Restart it.
    pub const RESTART: &[u8] = b"rest";
    /// Put the screen out until somebody touches the machine.
    pub const SLEEP: &[u8] = b"slep";

    /// What state a window can be in, as the desktop is told it.
    pub const GONE: u8 = 0;
    pub const SHOWN: u8 = 1;
    pub const AWAY: u8 = 2;
    pub const FOCUSED: u8 = 3;
}

/// What the kernel's power service is asked, and answers.
///
/// Four-byte tags and a little-endian version, the same shape as every other
/// service on this machine. The reply is read rather than assumed: a machine
/// that cannot turn itself off says so, and a button that appeared to work and
/// did not would be worse than one that said it could not.
mod power {
    /// Turn the machine off.
    pub const OFF: &[u8] = b"off ";
    /// Restart it.
    pub const BOOT: &[u8] = b"boot";
    /// The version of the protocol this program speaks.
    pub const VERSION: u16 = 1;
    /// It worked.
    pub const GOOD: &[u8] = b"ok  ";
}

/// Where this program maps the framebuffer.
const FRAMEBUFFER_AT: usize = 0x0000_0000_2000_0000;
/// Where it maps the first client surface; the second goes a stride further on.
// Eight windows plus desktop/wallpaper must remain clear of the user heap at
// 0x40000000. The old four-window range crossed it when the limit grew.
const SURFACES_AT: usize = 0x0000_0000_5000_0000;
/// Address space set aside per surface.
///
/// Twice what one surface may be, because a resize has the old and the new
/// mapped at once for the length of the copy between them.
///
/// Thirty-two megabytes. It was one, which was ample while this program owned a
/// rectangle in the corner of the screen and nowhere near enough the moment it
/// owned the screen: a window filling 1920 by 1200 is nine megabytes of pixels,
/// and what a limit that is too small looks like is a program that will not
/// start with no hint as to why.
///
/// Address space, not memory. Six of these is a hundred and ninety-two
/// megabytes of *addresses* reserved in a space that has terabytes of them; the
/// pages behind a surface are allocated when the surface is made and are as
/// large as the window actually is.
const SURFACE_STRIDE: usize = 0x0200_0000;
/// The largest a surface may be, which is what bounds how large a window is.
const MAX_SURFACE: usize = SURFACE_STRIDE / 2;

/// The colour this machine picks things out in.
///
/// Set once, from the message that hands over the framebuffer. A static rather
/// than a field because the three places that draw chrome are free functions --
/// they take a tile and a rectangle, not the whole of this program's state --
/// and threading one colour through all of them would be threading it for the
/// sake of avoiding a word.
static ACCENT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x0038_8BE8);

/// The handle the framebuffer was lent as.
///
/// Kept because finishing a repaint means telling the display that the pixels
/// are ready, and on this system saying so needs the same authority as drawing
/// -- which is this handle. A static for the same reason as [`ACCENT`]: the
/// repaint path is free functions taking a rectangle, and threading one number
/// through all of them would be threading it for the sake of avoiding a word.
///
/// Zero until the framebuffer arrives, which is not a handle any process holds.
static SCREEN_HANDLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// What that colour is, and shades of it.
///
/// Every piece of chrome is the same hue at a different weight, so a machine
/// with a green accent has a green title bar and a green focus ring rather than
/// a green button on a blue window.
fn accent(weight: u8) -> u32 {
    let colour = ACCENT.load(core::sync::atomic::Ordering::Relaxed);
    let (red, green, blue) = ((colour >> 16) & 0xFF, (colour >> 8) & 0xFF, colour & 0xFF);
    let weight = u32::from(weight);
    ((red * weight / 255) << 16) | ((green * weight / 255) << 8) | (blue * weight / 255)
}

/// The interface language the kernel last announced, or `NO_LANGUAGE`.
///
/// Remembered because it is a fact about the machine and it is announced as an
/// event. A program that starts after the announcement -- the desktop, on a
/// machine that has just been through its first-run setup -- would otherwise
/// never hear it: the wizard was running when the kernel said it, and the
/// wizard is not the desktop. So the last one said is kept and passed on to
/// whoever starts next.
static LANGUAGE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(NO_LANGUAGE);

/// What [`LANGUAGE`] holds before anything has been announced.
const NO_LANGUAGE: u32 = u32::MAX;

/// The text face the machine is set to: `crisp` (0) or `smooth` (1).
///
/// Remembered so that every client started this boot draws with the same
/// face, and so that a settings change can be broadcast to all of them.
static FONT_FACE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

/// Note what the kernel said the interface language is now.
fn remember_language(message: &[u8]) {
    if message.len() >= 5 && message[0] == key::LANGUAGE {
        LANGUAGE.store(read_u32(message, 1), core::sync::atomic::Ordering::Relaxed);
    }
}

/// Note the font face from a `fnt ` announcement.
fn remember_font(message: &[u8]) {
    if message.len() >= 5 && message[0] == key::FONT {
        FONT_FACE.store(read_u32(message, 1), core::sync::atomic::Ordering::Relaxed);
    }
}

/// Tell a client the interface language, if one has been announced.
fn tell_language(channel: Handle) {
    let index = LANGUAGE.load(core::sync::atomic::Ordering::Relaxed);
    if index == NO_LANGUAGE {
        return;
    }
    let mut forward = [0u8; desk::LANGUAGE.len() + 4];
    forward[..desk::LANGUAGE.len()].copy_from_slice(desk::LANGUAGE);
    forward[desk::LANGUAGE.len()..].copy_from_slice(&index.to_le_bytes());
    nexus_user::send(channel, &forward, &[]).ok();
}

/// Tell a client the text face, if one has been set.
fn tell_font(channel: Handle) {
    let face = FONT_FACE.load(core::sync::atomic::Ordering::Relaxed);
    let mut forward = [0u8; desk::FONT.len() + 4];
    forward[..desk::FONT.len()].copy_from_slice(desk::FONT);
    forward[desk::FONT.len()..].copy_from_slice(&face.to_le_bytes());
    nexus_user::send(channel, &forward, &[]).ok();
}

/// The input script the machine is on now: `Direct` (0), `Hiragana` (1),
/// `Katakana` (2). One value for every window, remembered so that a client
/// started mid-session draws its prompt and its indicator in the same script.
static IME_SCRIPT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Tell a client the input script, so its typing and its indicator agree.
fn tell_ime(channel: Handle) {
    let script = IME_SCRIPT.load(core::sync::atomic::Ordering::Relaxed);
    let mut forward = [0u8; desk::IME.len() + 4];
    forward[..desk::IME.len()].copy_from_slice(desk::IME);
    forward[desk::IME.len()..].copy_from_slice(&script.to_le_bytes());
    nexus_user::send(channel, &forward, &[]).ok();
}

static LAST_SETTINGS_HASH: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Screen brightness in percent, from `display.brightness`.
static BRIGHTNESS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(100);
/// Whether the frame is warmed, from `display.night_shift`.
static NIGHT_SHIFT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static KEYBOARD_JP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Check whether the settings file changed, and tell every client about it
/// if something they draw depends on it did.
///
/// Returns whether the screen as a whole needs repainting (a colour or
/// brightness the background reads), whether or not anything was told.
fn poll_compositor_settings(
    tiles: &[Option<Tile>; CLIENTS],
    shell: &Option<Tile>,
) -> bool {
    let Ok(file) = nexus_user::open(SETTINGS, "settings.txt") else {
        return false;
    };
    let Ok(size) = nexus_user::size(file) else {
        nexus_user::close(file).ok();
        return false;
    };
    if size == 0 || size > 8192 {
        nexus_user::close(file).ok();
        return false;
    }
    let mut buf = alloc::vec![0u8; size];
    let read = nexus_user::read_at(file, 0, &mut buf).unwrap_or(0);
    nexus_user::close(file).ok();
    buf.truncate(read);

    let mut hash = 0xcbf29ce484222325u64;
    for &b in &buf {
        hash = (hash ^ (b as u64)).wrapping_mul(0x100000001b3);
    }
    if LAST_SETTINGS_HASH.swap(hash, core::sync::atomic::Ordering::Relaxed) == hash {
        return false;
    }

    let Ok(text) = core::str::from_utf8(&buf) else {
        return false;
    };
    let settings = nexus_config::Settings::parse(text);
    let mut changed = false;

    if let Some(accent_hex) = settings.get("look.accent") {
        if let Some(col) = nexus_look::Colour::parse(accent_hex) {
            let packed = col.packed();
            if ACCENT.swap(packed, core::sync::atomic::Ordering::Relaxed) != packed {
                changed = true;
            }
        }
    }

    if let Some(autohide) = settings.get("desktop.dock_autohide") {
        let want_autohide = autohide == "yes";
        if wm::is_dock_autohide_enabled() != want_autohide {
            wm::set_dock_autohide(want_autohide);
            changed = true;
        }
    }

    let brightness = settings
        .get_number(nexus_config::key::BRIGHTNESS)
        .map_or(100, |value| value.clamp(30, 100) as u32);
    if BRIGHTNESS.swap(brightness, core::sync::atomic::Ordering::Relaxed) != brightness {
        changed = true;
    }
    let night = settings.is_yes(nexus_config::key::NIGHT_SHIFT);
    if NIGHT_SHIFT.swap(night, core::sync::atomic::Ordering::Relaxed) != night {
        changed = true;
    }

    if let Some(kb) = settings.get(nexus_config::key::KEYBOARD) {
        let is_jp = kb.starts_with("ja");
        KEYBOARD_JP.store(is_jp, core::sync::atomic::Ordering::Relaxed);
    }

    if let Some(face) = settings.get(nexus_config::key::FONT_FACE) {
        let want_smooth = face == "smooth";
        let want = if want_smooth { 1 } else { 0 };
        if FONT_FACE.swap(want, core::sync::atomic::Ordering::Relaxed) != want {
            changed = true;
            // Broadcast the new face to every client so the whole screen
            // switches at once instead of half in the old face.
            let face_bytes = want.to_le_bytes();
            let mut forward = [0u8; desk::FONT.len() + 4];
            forward[..desk::FONT.len()].copy_from_slice(desk::FONT);
            forward[desk::FONT.len()..].copy_from_slice(&face_bytes);
            for tile in tiles.iter().flatten() {
                nexus_user::send(tile.channel, &forward, &[]).ok();
            }
            if let Some(shell) = shell {
                nexus_user::send(shell.channel, &forward, &[]).ok();
            }
        }
    }

    changed
}

/// Apply the language the machine was set up with, taken from the persisted
/// settings, so the compositor and every client it starts draw in the chosen
/// language from the first frame -- instead of waiting for the kernel's
/// `lng` announcement, which a client started before it arrives would miss.
///
/// Both this program's own lookups (`nexus_i18n::set_locale`) and the index
/// broadcast to clients (`LANGUAGE`) are set, so a client announced to before
/// the announcement arrives is not left in en-US.
fn apply_persisted_language() {
    let Some(settings) = read_settings() else {
        return;
    };
    let Some(tag) = settings.get(nexus_config::key::LANGUAGE) else {
        return;
    };
    if nexus_i18n::set_locale(tag) {
        LANGUAGE.store(
            nexus_i18n::current_index() as u32,
            core::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// Apply the text face the machine was set up with, taken from the persisted
/// settings, so the compositor and every client it starts draw in the chosen
/// face from the first frame.
fn apply_persisted_font() {
    let Some(settings) = read_settings() else {
        return;
    };
    let Some(face) = settings.get(nexus_config::key::FONT_FACE) else {
        return;
    };
    let want = if face == "smooth" { 1u32 } else { 0u32 };
    FONT_FACE.store(want, core::sync::atomic::Ordering::Relaxed);
}

/// Which function key ends the session.
///
/// F10, because F1 is already the language. There is no modifier here to hang
/// it off -- the keyboard decoder reports the key and not the shift state --
/// so it is a key nothing else uses rather than a chord.
const LEAVE_KEY: u32 = 10;

/// Which function key opens the launcher.
///
/// F3. F1 is the interface language and F2 is the input script, both handled by
/// the kernel before this program ever sees them, so F3 is the first one free.
/// The same reasoning as `LEAVE_KEY`: the keyboard decoder reports the key and
/// not the shift state, so a chord is not available to bind.
const LAUNCH_KEY: u32 = 3;

/// Which function key opens a window for a program built for Linux.
///
/// F4, the next one free after the launcher. A key rather than an entry in the
/// launcher, deliberately: this is not something to offer somebody using the
/// machine, it is a way to start the one translated program on this disk so
/// that the compatibility layer can be exercised with a window on screen.
const LINUX_KEY: u32 = 4;

/// Which function key starts a Wayland compositor for Linux programs.
///
/// F5, and F6 starts a client for it. Two keys rather than one because the two
/// are separate programs that find each other through a socket, and starting
/// them together would hide the thing worth seeing: the client connects to a
/// name, and would connect to any program that had bound it.
const WAYLAND_SERVER_KEY: u32 = 5;
const WAYLAND_CLIENT_KEY: u32 = 6;

/// Which function key runs a SPIR-V shader.
///
/// F7. The program is built for Linux and is given a window like any other
/// client; what is different about it is what it puts in the window, which is
/// the output of a shader of the kind a graphics driver is handed. See
/// `docs/shaders.md`.
const SHADER_KEY: u32 = 7;

/// The program this one gives surfaces to.
const CLIENT: &[u8] = b"BIN/CLIENT.ELF";
/// The one it runs instead, once, on a machine nobody has set up.
const SETUP: &[u8] = b"BIN/SETUP.ELF";
/// And the one that fetches a page, which is the only client given the network.
const BROWSER: &[u8] = b"BIN/BROWSE.ELF";
/// And the one with a prompt in it, which is the only client given the disk.
const TERMINAL: &[u8] = b"BIN/TERM.ELF";
/// And the one that draws what is behind everything else.
const WALLPAPER: &[u8] = b"BIN/WALL.ELF";
/// And the one that changes the file the other two read.
const SETTINGS_WINDOW: &[u8] = b"BIN/SET.ELF";
/// And the one somebody types a name into.
const LAUNCHER: &[u8] = b"BIN/LAUNCH.ELF";
/// And the Control Center, which is lent the settings and nothing else.
const CONTROL: &[u8] = b"BIN/CTRL.ELF";
/// And the one that shows what is installed and installs more.
const STORE: &[u8] = b"BIN/STORE.ELF";
/// And the one that unpacks what was downloaded, which has no window at all.
const UNPACK: &[u8] = b"BIN/UNPACK.ELF";
/// And the one that shows pictures.
const VIEWER: &[u8] = b"BIN/VIEW.ELF";
/// The editor.
const EDITOR: &[u8] = b"BIN/EDIT.ELF";
/// The file manager.
const FILES: &[u8] = b"BIN/FILES.ELF";
/// And the agent, which is given less than any of them.
const ASSISTANT: &[u8] = b"BIN/ASSIST.ELF";
/// The one that draws in three dimensions, a pixel at a time.
///
/// Given a surface and a channel and nothing else, which is the whole of what
/// drawing needs. There is no graphics interface here to lend it: every pixel
/// it puts on that surface was worked out by the processor. See
/// `docs/three-d.md`.
const SOLID: &[u8] = b"BIN/SOLID.ELF";
/// The local game demo; it is not a Valve or Steam client.
const GAME: &[u8] = b"BIN/GAME.ELF";
/// The signed-out Steam integration preview.
const STEAM: &[u8] = b"BIN/STEAM.ELF";
const TASKMGR: &[u8] = b"BIN/TASKMGR.ELF";
const CALC: &[u8] = b"BIN/CALC.ELF";
const CUBE: &[u8] = b"BIN/CUBE.ELF";
const DEVMGR: &[u8] = b"BIN/DEVMGR.ELF";
const MUSIC: &[u8] = b"BIN/MUSIC.ELF";
const PAINT: &[u8] = b"BIN/PAINT.ELF";
const ARCHIVE: &[u8] = b"BIN/ARCHIVE.ELF";
/// The one that says what is on the network.
///
/// Lent the network and nothing else -- no disk, no folder, nowhere to write.
/// A tool that finds out what is listening has no business keeping a record of
/// it, and one that could would be one bug away from writing that record
/// somewhere it could be read.
const NETOOL: &[u8] = b"BIN/NETOOL.ELF";
/// A program built for Linux, given a window like any other client.
///
/// `linux:` in front of the path is the whole of what makes it different, and
/// it is the same prefix `init` uses: it tells the spawn service which
/// system-call interface the program speaks, because nothing in the file says.
/// The path is an absolute one because the program is in the *Linux* root --
/// `linux/` in the store -- rather than staged on the EFI partition with this
/// system's own programs.
///
/// What it is given is a surface and a channel, which is exactly what every
/// other client here gets. It reaches them through `/dev/nexus/display`, which
/// is the compatibility layer turning this program's protocol into something a
/// program that has never heard of it can use.
const LINUX_WINDOW: &[u8] = b"linux:/usr/bin/draw";

/// A program built for Linux that asks which calls this machine does not have.
///
/// No window and nothing lent: it makes a system call, looks at whether the
/// answer is `ENOSYS`, and writes a line. What it needs is to be started at
/// all, and what it produces goes to the log like any other program's output.
///
/// The point of it is that the gap between this machine and the Linux ABI stops
/// being a list somebody remembered and becomes a list the machine printed.
const LINUX_PROBE: &[u8] = b"linux:/usr/bin/probe";

/// A program built for Linux that moves a file and checks where it went.
///
/// Separate from the probe because the probe promises to change nothing, and
/// this one creates a file, writes to it, moves it and deletes it.
const LINUX_FILEPROBE: &[u8] = b"linux:/usr/bin/fileprobe";

/// A Wayland compositor, and a Wayland client for it.
///
/// Both are programs built for Linux. The first is given a window like any
/// other client here and puts a Wayland socket at `/tmp/wayland-0`; the second
/// connects to that name, hands the first a buffer in shared memory, and asks
/// for it to be shown. What ends up on this machine's screen is a picture that
/// went client -> Wayland compositor -> this compositor -> the display.
///
/// The second is started with **no window at all**, which is not a saving but
/// the truth about it: a Wayland client's window is its `wl_surface`, and that
/// lives in the Wayland compositor. Giving it a surface here would be a second
/// window, blank, on top of the one worth looking at -- and, because starting a
/// window moves the focus, it would take the keyboard away from the program
/// that has to forward the keys.
const WAYLAND_SERVER: &[u8] = b"linux:/usr/bin/wayland-server";
const WAYLAND_CLIENT: &[u8] = b"linux:/usr/bin/wayland-client";

/// A program built for Linux that fills its window by running a SPIR-V module.
///
/// Given a surface and a channel, like every other client. There is no graphics
/// interface to lend it and none is asked for: every pixel in that window came
/// out of an interpreter running the shader once per fragment.
const SHADER_WINDOW: &[u8] = b"linux:/usr/bin/shader";

/// The program that draws the strip along the bottom and says what a click in
/// it means.
const SHELL: &[u8] = b"BIN/SHELL.ELF";
/// How many windows there can be at once.
///
/// A fixed number of slots rather than a list, because every one of them is a
/// megabyte of address space set aside for a surface and an entry in a wait
/// set: a compositor that grew both without a bound would be a compositor a
/// client could exhaust by asking for windows.
const CLIENTS: usize = 8;
/// How many are started at boot.
///
/// The rest are empty until somebody presses the button on the desktop. Two,
/// because two is what it takes to show that keys reach one window and not the
/// other, and a machine that filled its screen before anyone touched it would
/// have nothing left to launch into.
const STARTED: usize = 2;
/// Pixels between two tiles, and around them.
const GAP: u32 = 8;
/// How tall a window's title bar is.
///
/// Painted over the client surface. Native applications use the shared UI
/// constant to reserve room for the title and window controls.
const TITLE: u32 = nexus_ui::TITLE_BAR;
/// How large the corner is that resizes a window.
///
/// Twenty and not twelve. Twelve was chosen when this program owned a fifth of
/// the display and every window was a few hundred pixels across; on a screen
/// nineteen hundred wide it is a target a hand has to be told about to find,
/// and the test that drives the pointer into it was the first thing to notice.
const GRIP: u32 = 20;
/// How tall the strip along the bottom is.
///
/// Reserved: windows are laid out and clamped above it, so the one place that
/// brings a minimised window back cannot be covered by another window. Tall
/// enough for a line of text, because what is in it is drawn by a program with
/// a font and not by this one with rectangles.
///
/// Thirty-six and not twenty-four, for the same reason the grip grew: the
/// strip was sized when it lived at the bottom of a fifth of the display, and
/// on a screen twelve hundred tall a twenty-four-pixel bar with twenty-pixel
/// tabs in it is a row of targets a hand has to aim at.
const TASKBAR: u32 = 98;
/// The first rows of the desktop's strip are the floating top bar, shown this
/// far below the top of the screen; the rest is the dock, at the bottom.
const TOP_BAR: u32 = 30;
const TOP_BAR_AT: u32 = 6;

/// The smallest a window may be made.
///
/// Small enough to be a real constraint and large enough that a window can
/// still be grabbed: below the height of a title bar plus a grip there would be
/// nothing left to take hold of, and a window that cannot be picked up cannot
/// be made bigger again.
const MIN_SIZE: u32 = 48;

/// The background of the rectangle this program owns.
///
/// Its own, not the kernel's. What is behind the windows is the compositor's
/// business, and matching the kernel's gradient exactly would mean knowing how
/// the kernel draws -- which is the coupling this whole arrangement removes.
const BACKGROUND: u32 = 0x0009_1428;
const BLUR_RADIUS: u32 = 8;
/// The most pixels blurred at once, which is what the copy and the scratch
/// buffer it takes may be. A larger pane is clear glass, whoever paints it.
const BLUR_LIMIT: u32 = 1024 * 1024;

fn glass_window(tile: &Tile) -> bool {
    matches!(tile.title, "Command bar" | "Appearance" | "Control Center")
}

struct Backdrop {
    area: Region,
    pixels: alloc::vec::Vec<u32>,
}

impl Backdrop {
    fn capture(screen: &Screen, area: Region) -> Option<Self> {
        let area = area.halo(screen);
        let width = (area.right - area.left) as usize;
        let height = (area.bottom - area.top) as usize;
        let count = width.checked_mul(height)?;
        if count == 0 || count > BLUR_LIMIT as usize {
            return None;
        }
        let mut pixels = alloc::vec::Vec::new();
        pixels.try_reserve_exact(count).ok()?;
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let at = screen.at + (y as usize * screen.stride as usize + x as usize) * 4;
                pixels.push(unsafe { core::ptr::read_volatile(at as *const u32) });
            }
        }
        if !nexus_ui::glass::blur(&mut pixels, width, height, BLUR_RADIUS as usize) {
            return None;
        }
        static REPORTED: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        if !REPORTED.swap(true, core::sync::atomic::Ordering::Relaxed) {
            nexus_user::log("compositor: backdrop blur active (CPU)").ok();
        }
        Some(Self { area, pixels })
    }

    fn pixel(&self, x: u32, y: u32) -> u32 {
        self.pixels[((y - self.area.top) * (self.area.right - self.area.left) + x - self.area.left)
            as usize]
    }
}

/// A rectangle of the display, in screen coordinates.
///
/// Held as edges rather than as a position and a size, because every operation
/// on it is a comparison of edges and an origin-plus-extent form spends its
/// life adding the two back together.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Region {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Region {
    fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    fn halo(self, screen: &Screen) -> Self {
        Self {
            left: self.left.saturating_sub(BLUR_RADIUS),
            top: self.top.saturating_sub(BLUR_RADIUS),
            right: self
                .right
                .saturating_add(BLUR_RADIUS)
                .min(screen.screen_width),
            bottom: self
                .bottom
                .saturating_add(BLUR_RADIUS)
                .min(screen.screen_height),
        }
    }
    /// Nothing.
    const fn nothing() -> Self {
        Self {
            left: u32::MAX,
            top: u32::MAX,
            right: 0,
            bottom: 0,
        }
    }

    /// A rectangle from a corner and a size.
    const fn of(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        }
    }

    /// Whether there is anything in it.
    const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    /// The smallest rectangle holding both.
    ///
    /// A union of rectangles is not a rectangle, and this is the bounding box
    /// rather than the union: two windows at opposite corners give a damage
    /// region covering the whole screen. That is the approximation this
    /// compositor makes, and it is worth naming -- a list of disjoint
    /// rectangles would repaint less and is a great deal more arithmetic to get
    /// right. What it buys as it stands is the common case: one window
    /// redrawing while nothing else moves.
    const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: if self.left < other.left {
                self.left
            } else {
                other.left
            },
            top: if self.top < other.top {
                self.top
            } else {
                other.top
            },
            right: if self.right > other.right {
                self.right
            } else {
                other.right
            },
            bottom: if self.bottom > other.bottom {
                self.bottom
            } else {
                other.bottom
            },
        }
    }

    /// How many pixels it covers.
    const fn area(self) -> u32 {
        if self.is_empty() {
            0
        } else {
            (self.right - self.left) * (self.bottom - self.top)
        }
    }
}

/// The whole of the rectangle this program owns.
fn everything(screen: &Screen) -> Region {
    Region::of(screen.x, screen.y, screen.width, screen.height)
}

/// Where the wallpaper is: everything above the strip.
fn region_of_wallpaper(screen: &Screen) -> Region {
    Region::of(screen.x, screen.y, screen.width, screen.height)
}

/// The strip along the bottom.
fn strip(screen: &Screen) -> Region {
    Region::of(screen.x, screen.taskbar_y(), screen.width, TASKBAR)
}

/// Where a window is.
fn region_of(tile: &Tile) -> Region {
    Region {
        left: tile.x.saturating_sub(12),
        top: tile.y.saturating_sub(12),
        right: tile.x + tile.width + 12,
        bottom: tile.y + tile.height + 12,
    }
}

/// What part of its own surface a client says it changed.
///
/// A `damaged` message may carry four little-endian `u32`s -- x, y, width,
/// height, in the client's own coordinates. One that carries nothing means the
/// whole surface, which is what every client used to mean and still may.
///
/// # Why the clamping is not optional
///
/// The numbers come from another process. A rectangle reaching past the
/// surface would have this program compositing from memory the client does not
/// own, so it is intersected with the tile and anything left over is dropped.
/// A client cannot enlarge its own window by claiming a bigger rectangle, and
/// it cannot reach another window's pixels by claiming a negative one -- the
/// values are unsigned and the intersection is with its own tile.
///
/// A client that lies *small* only cheats itself: the compositor will not
/// repaint what it did not declare, so the parts it drew and did not mention
/// are the parts that will look stale. That asymmetry is the right way round.
fn damaged_region(tile: &Tile, message: &[u8]) -> Region {
    if message.len() < wire::DAMAGED.len() + 16 {
        return region_of(tile);
    }
    let at = wire::DAMAGED.len();
    let x = read_u32(message, at);
    let y = read_u32(message, at + 4);
    let width = read_u32(message, at + 8);
    let height = read_u32(message, at + 12);

    // Saturating, so that a width near `u32::MAX` becomes the tile's edge
    // rather than wrapping round to a tiny rectangle.
    let left = tile.x.saturating_add(x.min(tile.width));
    let top = tile.y.saturating_add(y.min(tile.height));
    let right = left
        .saturating_add(width)
        .min(tile.x.saturating_add(tile.width));
    let bottom = top
        .saturating_add(height)
        .min(tile.y.saturating_add(tile.height));
    if right <= left || bottom <= top {
        return Region::nothing();
    }
    Region {
        left,
        top,
        right,
        bottom,
    }
}

/// Repaints performed, and how many pixels they were asked to cover.
///
/// The second is what damage tracking is about: before it, every repaint was
/// the whole rectangle whatever had changed.
static REPAINTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DAMAGED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The rectangle drawing is currently confined to.
///
/// A property of the repaint in progress, and there is exactly one at a time
/// because there is one thread. Kept here rather than threaded through every
/// drawing call because the alternative is an extra parameter on `fill`,
/// `composite`, and every decoration that calls them -- which is a lot of
/// places to get right for something that is the same value in all of them.
mod clip {
    use core::sync::atomic::{AtomicU32, Ordering};

    static LEFT: AtomicU32 = AtomicU32::new(0);
    static TOP: AtomicU32 = AtomicU32::new(0);
    static RIGHT: AtomicU32 = AtomicU32::new(u32::MAX);
    static BOTTOM: AtomicU32 = AtomicU32::new(u32::MAX);
    /// Pixels actually written, which is what damage tracking is for.
    static WRITTEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    /// Confine drawing to this rectangle until the next call.
    pub fn set(region: super::Region) {
        LEFT.store(region.left, Ordering::Relaxed);
        TOP.store(region.top, Ordering::Relaxed);
        RIGHT.store(region.right, Ordering::Relaxed);
        BOTTOM.store(region.bottom, Ordering::Relaxed);
    }

    /// What it is now.
    pub fn current() -> (u32, u32, u32, u32) {
        (
            LEFT.load(Ordering::Relaxed),
            TOP.load(Ordering::Relaxed),
            RIGHT.load(Ordering::Relaxed),
            BOTTOM.load(Ordering::Relaxed),
        )
    }

    /// Note pixels written.
    pub fn wrote(count: u64) {
        WRITTEN.fetch_add(count, Ordering::Relaxed);
    }

    /// How many have been written altogether.
    pub fn written() -> u64 {
        WRITTEN.load(Ordering::Relaxed)
    }
}

/// What the kernel says about the display.
struct Screen {
    /// Where its pixels are mapped. The framebuffer, except when a title bar is
    /// being painted for the GPU to use as a texture.
    at: usize,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// Pixels per scanline, which is not always the width.
    stride: u32,
    bytes_per_pixel: u32,
    screen_width: u32,
    screen_height: u32,
    /// Whether this machine has been through its first-run setup.
    configured: bool,
}

impl Screen {
    /// The part windows may occupy: everything but the strip of tabs.
    fn usable_height(&self) -> u32 {
        self.height.saturating_sub(TASKBAR)
    }

    /// Where the strip of tabs begins.
    fn taskbar_y(&self) -> u32 {
        self.y + self.usable_height()
    }
}

/// One client, and everything this program knows about it.
#[derive(Clone)]
struct Tile {
    /// The channel it talks on, and the process, so its ending can be heard.
    channel: Handle,
    process: Handle,
    /// The memory both this program and the client map.
    surface: Handle,
    /// Where this program mapped it.
    mapped_at: usize,
    /// Where it goes on the display, and how large it is.
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// Still worth listening to.
    live: bool,
    /// Frames composited from it, for the report at the end.
    frames: u32,
    /// Release the submitted shared buffer only after this batch is composited.
    acknowledge: bool,
    /// A replacement surface needs a new full-size client frame before its
    /// presentation can be reported as complete.
    resized: bool,
    resize_ready: bool,
    /// Keys forwarded to it, likewise.
    keys: u32,
    /// Put away, and reachable only by its tab.
    minimised: bool,
    restored: Option<(u32, u32, u32, u32)>,
    title: &'static str,
    workspace: u8,
    /// What the client has changed since the GPU was last given this surface,
    /// in the surface's own coordinates. Set aside rather than sent at once,
    /// because a hidden window's changes are not worth sending until it shows.
    stale: core::cell::Cell<Region>,
    /// Asked to close, and not gone yet.
    leaving: core::cell::Cell<bool>,
}

impl Tile {
    /// Note what a `damaged` message says changed.
    fn note_damage(&self, message: &[u8]) {
        let whole = Region::of(0, 0, self.width, self.height);
        let part = damaged_region(self, message);
        let part = if message.len() < wire::DAMAGED.len() + 16 {
            whole
        } else if part.is_empty() {
            return;
        } else {
            // From the screen's coordinates to the surface's.
            Region {
                left: part.left - self.x,
                top: part.top - self.y,
                right: part.right - self.x,
                bottom: part.bottom - self.y,
            }
        };
        self.stale.set(self.stale.get().union(part));
    }

    /// Whether a point is inside this window.
    fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    /// Whether a point is in the strip that can be taken hold of.
    fn title_contains(&self, x: u32, y: u32) -> bool {
        self.contains(x, y) && y < self.y + TITLE
    }

    /// Whether a point is in the close button (right Windows close button).
    fn close_contains(&self, x: u32, y: u32) -> bool {
        self.contains(x, y)
            && y < self.y + TITLE
            && x >= self.x + self.width.saturating_sub(32)
            && x <= self.x + self.width.saturating_sub(4)
    }

    /// Whether a point is in the minimize button (right Windows minimize button).
    fn minimize_contains(&self, x: u32, y: u32) -> bool {
        self.contains(x, y)
            && y < self.y + TITLE
            && x >= self.x + self.width.saturating_sub(84)
            && x <= self.x + self.width.saturating_sub(58)
    }

    /// Whether a point is in the maximize / restore button (right Windows maximize button).
    fn maximize_contains(&self, x: u32, y: u32) -> bool {
        self.contains(x, y)
            && y < self.y + TITLE
            && x >= self.x + self.width.saturating_sub(58)
            && x <= self.x + self.width.saturating_sub(32)
    }

    /// What to tell the desktop about this window.
    fn state(&self, focused: bool) -> u8 {
        if !self.live {
            desk::GONE
        } else if self.workspace != wm::current_workspace() || self.minimised {
            desk::AWAY
        } else if focused {
            desk::FOCUSED
        } else {
            desk::SHOWN
        }
    }

    /// Whether a point is in the corner that resizes.
    ///
    /// Checked before the title bar is, because on a window small enough for
    /// the two to overlap the grip is the one that has to win: a window can
    /// always be moved by the rest of its bar, and a window too small to resize
    /// is a window that can never be made bigger.
    fn grip_contains(&self, x: u32, y: u32) -> bool {
        self.contains(x, y) && x + GRIP >= self.x + self.width && y + GRIP >= self.y + self.height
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
    // Before anything allocates, which here is only the report at the end.
    // Backdrop snapshots and the blur's scratch buffer are bounded separately;
    // they need more than the small default application heap.
    if !nexus_user::heap::init(16 * 1024 * 1024) {
        failed("compositor: FAILED: could not get a heap");
        finish();
    }

    let Some(screen) = take_the_display() else {
        finish();
    };

    // Everything, once, before anything else draws. What was on the display a
    // moment ago is whatever the kernel last painted, and it is not this
    // program's -- leaving it visible under the parts nothing has covered yet
    // is a screen showing two systems at once.
    fill(
        &screen,
        screen.x,
        screen.y,
        screen.width,
        screen.height,
        BACKGROUND,
    );

    // The persisted language, if any, so the strip, the wallpaper and every
    // client started this boot draw in it from the first frame -- before the
    // kernel's `lng` announcement could reach them.
    apply_persisted_language();
    // The persisted text face, if any, so every client started this boot draws
    // in it from the first frame.
    apply_persisted_font();

    // A machine nobody has set up gets one window and one program, filling the
    // rectangle this owns. Nothing else is started until it has finished: there
    // is no desktop to put anything on until somebody has said what language it
    // is in and who it belongs to.
    if !screen.configured {
        run_setup(&screen);
    } else {
        run_login(&screen);
    }

    // Two tiles side by side, with a gap around and between them. Laid out
    // before any client exists, because a client is told the size of its
    // surface and cannot be told twice.
    let tile_width = (screen.width * 2 / 5).min(700);
    let tile_height = (screen.usable_height() * 3 / 5).min(600);
    if tile_width == 0 || tile_height == 0 {
        failed("compositor: FAILED: the rectangle it was given is too small to divide");
        finish();
    }

    // What is behind the windows. Started first, so that the first frame
    // anything draws already has something under it -- and given a surface the
    // size of the area windows may occupy, because a wallpaper that included
    // the strip would be a wallpaper drawn over by the desktop every minute.
    let mut wallpaper = start_wallpaper(&screen);

    let mut tiles: [Option<Tile>; CLIENTS] = [const { None }; CLIENTS];
    for (index, slot) in tiles.iter_mut().enumerate().take(STARTED) {
        let x = screen.x + screen.width / 12 + (tile_width / 2) * index as u32;
        let y = screen.y + screen.usable_height() / 8 + 70 * index as u32;
        match start_client(index, x, y, tile_width, tile_height) {
            Some(tile) => *slot = Some(tile),
            None => finish(),
        }
    }

    // And the desktop, which gets the strip. Started last, so that the first
    // list of windows it is sent describes something that already exists --
    // a dock drawn before there was anything to put in it would show an empty
    // machine for as long as it took the first client to appear.
    //
    // Given the settings directory too, read-only: the strip shows a clock and
    // whose machine this is, and both are in that file. Read and transfer, not
    // write -- a dock that could rewrite the machine's settings is a dock that
    // can lock somebody out of it, and drawing a clock does not need that.
    let for_shell = nexus_user::duplicate(
        SETTINGS,
        nexus_user::rights::READ | nexus_user::rights::TRANSFER,
    );
    let for_shell = match for_shell {
        Ok(handle) => [handle],
        Err(_) => {
            failed("compositor: FAILED: could not pass the settings on to the desktop");
            finish();
        }
    };
    let shell = start_program(
        SHELL,
        Placement {
            index: CLIENTS,
            x: screen.x,
            y: screen.taskbar_y(),
            width: screen.width,
            height: TASKBAR,
        },
        CLIENTS as u32,
        &for_shell,
    );
    if let Some(shell) = &shell {
        tell_language(shell.channel);
    }
    let mut shell = match shell {
        Some(shell) => Some(shell),
        None => {
            failed("compositor: FAILED: the desktop would not start");
            finish();
        }
    };

    // Start the browser at boot so it is always available -- no hunt through
    // the dock or the command bar needed. It starts minimised: present in the
    // strip, but not in the way until somebody clicks its tab.
    let Ok(theirs) = nexus_user::duplicate(
        NETWORK,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    ) else {
        failed("compositor: FAILED: could not lend the network to the browser");
        finish();
    };
    let roots = open_roots();
    let downloads = open_downloads().ok();
    let mut lent = alloc::vec::Vec::with_capacity(3);
    lent.push(theirs);
    if let Some(roots) = roots {
        lent.push(roots);
    }
    if let Some(downloads) = downloads {
        lent.push(downloads);
    }
    let carrying = u32::from(roots.is_some()) | (u32::from(downloads.is_some()) << 1);

    let browser_slot = tiles.iter().position(Option::is_none).unwrap_or(CLIENTS);
    if let Some(mut browser) = start_program(
        BROWSER,
        Placement {
            index: browser_slot,
            x: screen.x,
            y: screen.taskbar_y(),
            width: screen.width,
            height: TASKBAR,
        },
        carrying,
        &lent,
    ) {
        browser.minimised = true;
        tiles[browser_slot] = Some(browser);
        nexus_user::log("compositor: started the browser at boot, minimised").ok();
    }

    serve(&screen, &mut tiles, &mut shell, &mut wallpaper);
    finish()
}

/// Start the program that draws the background.
///
/// Not fatal if it will not start. A machine with no wallpaper is a machine
/// with a plain background, which is what this program painted before there was
/// one; a machine that refused to show a desktop because a decoration failed
/// would be trading everything for nothing.
fn start_wallpaper(screen: &Screen) -> Option<Tile> {
    let reading = nexus_user::rights::READ | nexus_user::rights::TRANSFER;
    let Ok(theirs) = nexus_user::duplicate(SETTINGS, reading) else {
        nexus_user::log("compositor: no settings to lend the wallpaper; it will draw the default")
            .ok();
        return None;
    };

    // And the disk, **read-only**, so that a picture or a recording can be put
    // behind everything. Read and transfer, and neither write nor close: a
    // wallpaper that could write to the disk would be the program with the
    // least reason to and the most time in which to.
    //
    // It is given the root rather than PICTURES because opening a named child
    // is what a directory handle is for, and narrowing it here would mean this
    // program deciding that a wallpaper can only ever come from one place --
    // which is true today and is the wallpaper's own rule, written in its own
    // file, where somebody changing it can see it.
    let lent: alloc::vec::Vec<Handle> = match nexus_user::duplicate(FILESYSTEM, reading) {
        Ok(files) => alloc::vec![theirs, files],
        Err(_) => {
            // Not fatal. Without it the wallpaper draws a pattern, which is
            // what it did before it could draw anything else.
            nexus_user::log("compositor: no disk to lend the wallpaper; it can draw patterns only")
                .ok();
            alloc::vec![theirs]
        }
    };

    let tile = start_program(
        WALLPAPER,
        Placement {
            // Past every window and past the desktop, so its surface does not
            // sit where one of theirs will go.
            index: CLIENTS + 2,
            x: screen.x,
            y: screen.y,
            width: screen.width,
            height: screen.height,
        },
        0,
        &lent,
    );
    if tile.is_none() {
        nexus_user::log("compositor: the wallpaper would not start; the background stays plain")
            .ok();
    }
    tile
}

/// Run the first-run wizard, and wait for it.
///
/// One client, the whole rectangle, and nothing else running. It is given the
/// settings directory as well as its surface, with write on it -- one of the
/// two programs that get it that way, the other being the settings window, and
/// between them the reason this program holds that handle at all.
fn run_setup(screen: &Screen) {
    let Ok(theirs) = nexus_user::duplicate(
        SETTINGS,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    ) else {
        failed("compositor: FAILED: could not pass on the settings directory");
        return;
    };

    let Some(tile) = start_program(
        SETUP,
        Placement {
            // The slot after every window, so its surface does not sit where a
            // client's will go: the wizard finishes and the windows start, and
            // two mappings at one address would be one writing over the other.
            index: CLIENTS + 1,
            x: screen.x + GAP,
            y: screen.y + GAP,
            width: screen.width - GAP * 2,
            height: screen.usable_height() - GAP * 2,
        },
        0,
        &[theirs],
    ) else {
        failed("compositor: FAILED: the setup program would not start");
        return;
    };

    nexus_user::log("compositor: this machine has not been set up; showing the wizard").ok();

    // Its own little event loop, because none of the rest of this program's
    // machinery exists yet: no desktop, no other windows, no order to keep. Two
    // things are watched, its channel and its process, so that a wizard that
    // stops is noticed as readily as one that draws.
    let Ok(set) = nexus_user::wait_set() else {
        failed("compositor: FAILED: could not make a wait set");
        return;
    };
    const DREW: u64 = 1;
    const ENDED: u64 = 2;
    const TYPED: u64 = 3;
    if nexus_user::watch(set, tile.channel, DREW).is_err()
        || nexus_user::watch(set, tile.process, ENDED).is_err()
        || nexus_user::watch(set, KEYS, TYPED).is_err()
    {
        failed("compositor: FAILED: could not watch the wizard");
        return;
    }

    let mut keys = [0u64; 3];
    let mut frames = 0u32;
    // Generous: somebody is typing, and reading. Bounded all the same, because
    // a wizard that stopped drawing without ending would otherwise hold the
    // machine before anything else has started.
    for _ in 0..65_536 {
        let Ok(count) = nexus_user::wait_any(set, &mut keys) else {
            break;
        };
        if count == 0 {
            break;
        }
        let mut finished = false;
        for key in &keys[..count] {
            match *key {
                ENDED => finished = true,
                // Whatever the keyboard sent, straight to the wizard: it is the
                // only thing running, so there is no routing decision to make.
                //
                // Taken from the set rather than read on spec. A plain receive
                // here blocks until a key arrives, and the wizard finishing is
                // not a key -- so this loop would sit waiting for a keystroke
                // for a program that had already gone, and the desktop would
                // never start. It did exactly that.
                TYPED => {
                    let mut message = [0u8; 32];
                    let mut none = [Handle(0); 1];
                    match nexus_user::receive(KEYS, &mut message, &mut none) {
                        Ok(received) if received.bytes > 0 => {
                            remember_language(&message[..received.bytes]);
                            if nexus_user::send(tile.channel, &message[..received.bytes], &[])
                                .is_err()
                            {
                                finished = true;
                            }
                        }
                        // The kernel has stopped sending. Not a failure: it
                        // means there is no keyboard, and the wizard can still
                        // be finished from one that appears later.
                        _ => {
                            nexus_user::unwatch(set, TYPED).ok();
                        }
                    }
                }
                _ => {
                    let mut message = [0u8; 32];
                    let mut none = [Handle(0); 1];
                    match nexus_user::receive(tile.channel, &mut message, &mut none) {
                        Ok(_) => {
                            frames += 1;
                            composite(screen, &tile, false, false);
                            if nexus_user::send(tile.channel, b"shown", &[]).is_err() {
                                finished = true;
                            }
                        }
                        Err(_) => finished = true,
                    }
                }
            }
        }
        if finished {
            break;
        }
    }

    nexus_user::log(&alloc::format!(
        "compositor: the wizard drew {frames} frames and finished"
    ))
    .ok();

    // Everything it had goes back, including the address space its surface was
    // mapped at -- the windows that come next need it.
    nexus_user::memory_unmap(tile.surface, tile.mapped_at).ok();
    nexus_user::close(tile.surface).ok();
    nexus_user::close(tile.channel).ok();
    nexus_user::close(tile.process).ok();
    nexus_user::close(set).ok();
}

fn read_configured_user() -> alloc::string::String {
    let Ok(file) = nexus_user::open(SETTINGS, "settings.txt") else {
        return alloc::string::String::from("nexus");
    };
    let Ok(size) = nexus_user::size(file) else {
        nexus_user::close(file).ok();
        return alloc::string::String::from("nexus");
    };
    if size == 0 || size > 8192 {
        nexus_user::close(file).ok();
        return alloc::string::String::from("nexus");
    }
    let mut buf = alloc::vec![0u8; size];
    let read = nexus_user::read_at(file, 0, &mut buf).unwrap_or(0);
    nexus_user::close(file).ok();
    buf.truncate(read);
    if let Ok(text) = core::str::from_utf8(&buf) {
        let settings = nexus_config::Settings::parse(text);
        if let Some(user) = settings
            .get(nexus_config::key::USER_NAME)
            .or_else(|| settings.get("account.user"))
            .or_else(|| settings.get("owner"))
        {
            return alloc::string::String::from(user);
        }
    }
    alloc::string::String::from("nexus")
}

/// What the line under the password field says.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Note {
    /// Locked, nothing typed wrong yet.
    Ask,
    /// The last attempt was not the password.
    Wrong,
    /// The account has no password, so Enter is enough.
    NoPassword,
    /// The greeting at boot, which continues on its own.
    Welcome,
}

/// The lock screen and the boot greeting: the time, large, over the desktop's
/// own picture, with the account and a field for its password.
///
/// Drawn straight into the framebuffer through a canvas, so it uses the same
/// anti-aliased shapes and text as every window. `wallpaper` is the desktop's
/// picture when there is one; at boot there is not yet, and a soft gradient in
/// the default colours stands in for it.
fn draw_lock_scene(
    screen: &Screen,
    wallpaper: Option<&Tile>,
    user: &str,
    typed: usize,
    note: Note,
) {
    use nexus_ui::{Colour, Rect};
    clip::set(everything(screen));
    fill(
        screen,
        screen.x,
        screen.y,
        screen.width,
        screen.height,
        BACKGROUND,
    );
    let (width, height) = (screen.width, screen.height);
    let base = screen.at + ((screen.y as usize * screen.stride as usize) + screen.x as usize) * 4;
    // SAFETY: the framebuffer is mapped writable, and this rectangle is the
    // one the kernel handed over, at the stride it said.
    let mut canvas = unsafe { nexus_ui::Canvas::strided(base, width, height, screen.stride) };
    match wallpaper {
        Some(wallpaper) => composite(screen, wallpaper, false, false),
        None => {
            let look = nexus_look::Look::default();
            canvas.gradient(
                canvas.bounds(),
                Colour(look.top.packed()),
                Colour(look.bottom.packed()),
            );
        }
    }
    canvas.set_layer(true);
    let face = if FONT_FACE.load(core::sync::atomic::Ordering::Relaxed) == 1 {
        nexus_ui::font::Face::Smooth
    } else {
        nexus_ui::font::Face::Crisp
    };
    canvas.set_text_style(face, true);
    if wallpaper.is_none() {
        // Two soft discs of light for depth, in the accent's direction.
        canvas.fill_circle_aa(
            (width / 5) as i32,
            (height * 4 / 5) as i32,
            height / 2,
            Colour(0x30ff_ffff),
        );
        canvas.fill_circle_aa(
            (width * 4 / 5) as i32,
            (height / 6) as i32,
            height / 3,
            Colour(0x24b8_a8f0),
        );
    }
    // A veil, so white text reads over a pale picture.
    canvas.fill_rounded(canvas.bounds(), 0, Colour(0x4a1a_2140));

    let white = Colour(0x00ff_ffff);
    let soft = Colour(0x00dc_e0f4);
    let (clock, date) = local_clock_and_date();
    if !clock.is_empty() {
        let scale = if height >= 900 { 7 } else { 5 };
        let clock_width = nexus_ui::measure_scaled(&clock, scale);
        let clock_y = height * 18 / 100;
        canvas.text_scaled(
            width.saturating_sub(clock_width) / 2,
            clock_y,
            &clock,
            white,
            scale,
        );
        let date_width = nexus_ui::measure_scaled(&date, 2);
        canvas.text_scaled(
            width.saturating_sub(date_width) / 2,
            clock_y + nexus_ui::LINE_HEIGHT * scale + 14,
            &date,
            soft,
            2,
        );
    }

    // The account: a disc in the accent with the name's first letter.
    let accent = Colour(ACCENT.load(core::sync::atomic::Ordering::Relaxed));
    let centre_x = (width / 2) as i32;
    let avatar_y = (height * 56 / 100) as i32;
    canvas.fill_circle_aa(centre_x, avatar_y, 38, Colour(0x60ff_ffff));
    canvas.fill_circle_aa(centre_x, avatar_y, 35, accent);
    let initial: alloc::string::String =
        user.chars().take(1).flat_map(char::to_uppercase).collect();
    let initial_width = nexus_ui::measure_scaled(&initial, 3);
    canvas.text_scaled(
        (centre_x as u32).saturating_sub(initial_width / 2),
        (avatar_y as u32).saturating_sub(nexus_ui::LINE_HEIGHT * 3 / 2),
        &initial,
        white,
        3,
    );
    let name_width = nexus_ui::measure(user);
    let name_y = avatar_y as u32 + 50;
    canvas.text(width.saturating_sub(name_width) / 2, name_y, user, white);

    // The field: a glass pill with a dot for each character typed.
    let pill = Rect::new(
        width.saturating_sub(300) / 2,
        name_y + 30,
        300.min(width),
        44,
    );
    canvas.fill_rounded(pill, 22, Colour(0x80ff_ffff));
    canvas.fill_rounded(pill.inset(1), 21, Colour(0x5a14_1a34));
    if typed > 0 {
        let shown = typed.min(20) as u32;
        let span = shown * 16;
        let left = pill.x + pill.width.saturating_sub(span) / 2 + 8;
        for index in 0..shown {
            canvas.fill_circle_aa(
                (left + index * 16) as i32,
                (pill.y + pill.height / 2) as i32,
                4,
                white,
            );
        }
    } else {
        let placeholder = nexus_i18n::text(match note {
            Note::Welcome => "lock.welcome",
            Note::NoPassword => "lock.nopassword",
            _ => "lock.enter",
        });
        let placeholder_width = nexus_ui::measure(placeholder);
        canvas.text(
            pill.x + pill.width.saturating_sub(placeholder_width) / 2,
            pill.y + (pill.height - nexus_ui::LINE_HEIGHT) / 2,
            placeholder,
            soft,
        );
    }
    if note == Note::Wrong {
        let wrong = nexus_i18n::text("lock.wrong");
        let wrong_width = nexus_ui::measure(wrong);
        canvas.text(
            width.saturating_sub(wrong_width) / 2,
            pill.y + pill.height + 14,
            wrong,
            Colour(0x00ff_d0da),
        );
    }
}

/// The time and today's date, as the lock screen shows them, in the
/// machine's timezone and language. Empty when there is no clock.
fn local_clock_and_date() -> (alloc::string::String, alloc::string::String) {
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
    let settings = read_settings();
    if let Some(language) = settings
        .as_ref()
        .and_then(|s| s.get(nexus_config::key::LANGUAGE))
    {
        nexus_i18n::set_locale(language);
    }
    let zone = settings
        .as_ref()
        .and_then(|s| s.get(nexus_config::key::TIMEZONE))
        .and_then(nexus_time::zone_by_name)
        .unwrap_or(&nexus_time::ZONES[0]);
    let Ok(seconds) = nexus_user::now() else {
        return (alloc::string::String::new(), alloc::string::String::new());
    };
    let local = nexus_time::local(seconds as i64, zone);
    let days = local.unix_seconds().div_euclid(86_400);
    let weekday = (days + 4).rem_euclid(7) as usize;
    let month = usize::from(local.month.clamp(1, 12)) - 1;
    let date = nexus_i18n::format(
        "shell.date",
        &[
            ("weekday", &nexus_i18n::text(WEEKDAYS[weekday])),
            ("month", &nexus_i18n::text(MONTHS[month])),
            ("day", &local.day),
        ],
    );
    (
        alloc::format!("{:02}:{:02}", local.hour, local.minute),
        date,
    )
}

/// The settings file, parsed, if it reads.
fn read_settings() -> Option<nexus_config::Settings> {
    let file = nexus_user::open(SETTINGS, "settings.txt").ok()?;
    let text = (|| {
        let size = nexus_user::size(file).ok()?;
        if size == 0 || size > 64 * 1024 {
            return None;
        }
        let mut bytes = alloc::vec![0u8; size];
        let read = nexus_user::read_at(file, 0, &mut bytes).ok()?;
        bytes.truncate(read);
        alloc::string::String::from_utf8(bytes).ok()
    })();
    nexus_user::close(file).ok();
    text.map(|text| nexus_config::Settings::parse(&text))
}

/// What checking a typed password against the account found.
#[derive(PartialEq, Eq)]
enum Password {
    Matches,
    Wrong,
    /// The account was set up without one.
    NotSet,
}

/// Check a password against the salted PBKDF2 hash the setup wizard stored.
///
/// Fails closed: settings that will not read, or a hash that will not decode,
/// is a wrong password rather than an open door.
fn check_password(typed: &str) -> Password {
    use nexus_crypto::password;
    let Some(settings) = read_settings() else {
        return Password::Wrong;
    };
    let Some(stored_hex) = settings.get(nexus_config::key::USER_HASH) else {
        return Password::NotSet;
    };
    let mut salt = [0u8; password::SALT];
    let mut stored = [0u8; password::HASH];
    let salt_hex = settings.get(nexus_config::key::USER_SALT).unwrap_or("");
    if nexus_config::from_hex(salt_hex, &mut salt) != password::SALT
        || nexus_config::from_hex(stored_hex, &mut stored) != password::HASH
    {
        return Password::Wrong;
    }
    // Bounded, so a mangled settings file cannot make the lock spin for an
    // hour; the wizard writes 4,096.
    let rounds = settings
        .get_number(nexus_config::key::USER_ROUNDS)
        .map_or(password::ITERATIONS, |rounds| {
            rounds.clamp(1, 1 << 20) as u32
        });
    if password::matches(typed.as_bytes(), &salt, rounds, &stored) {
        Password::Matches
    } else {
        Password::Wrong
    }
}

/// The screen is locked; this is what has been typed towards the password.
#[derive(Default)]
struct Lock {
    typed: alloc::string::String,
    wrong: bool,
}

/// Take one key while locked. Returns whether the screen unlocked.
fn lock_key(state: &mut Lock) -> bool {
    let mut message = [0u8; 32];
    let mut none = [Handle(0); 1];
    let Ok(received) = nexus_user::receive(KEYS, &mut message, &mut none) else {
        return false;
    };
    if received.bytes < key::SIZE {
        return false;
    }
    remember_language(&message[..received.bytes]);
    match message[0] {
        key::CHARACTER => {
            if let Some(letter) = char::from_u32(read_u32(&message, 1)) {
                if !letter.is_control() && state.typed.chars().count() < 128 {
                    state.typed.push(letter);
                    state.wrong = false;
                }
            }
            false
        }
        key::BACKSPACE => {
            state.typed.pop();
            false
        }
        key::ESCAPE => {
            forget(&mut state.typed);
            false
        }
        key::ENTER => {
            let verdict = check_password(&state.typed);
            forget(&mut state.typed);
            match verdict {
                Password::Matches => true,
                Password::NotSet => {
                    nexus_user::log("compositor: the account has no password; unlocking").ok();
                    true
                }
                Password::Wrong => {
                    state.wrong = true;
                    nexus_user::log("compositor: lock: wrong password").ok();
                    false
                }
            }
        }
        _ => false,
    }
}

/// Clear typed secret text, overwriting it first so it does not linger in
/// freed memory.
fn forget(text: &mut alloc::string::String) {
    // SAFETY: zero bytes are valid UTF-8, so the string stays well-formed.
    unsafe { text.as_bytes_mut().fill(0) };
    text.clear();
}

/// Draw the lock screen for this state.
fn draw_lock(screen: &Screen, wallpaper: Option<&Tile>, state: &Lock) {
    let user = read_configured_user();
    let note = if state.wrong {
        Note::Wrong
    } else if read_settings()
        .as_ref()
        .is_some_and(|settings| settings.get(nexus_config::key::USER_HASH).is_none())
    {
        Note::NoPassword
    } else {
        Note::Ask
    };
    draw_lock_scene(screen, wallpaper, &user, state.typed.chars().count(), note);
}

/// Whether this window speaks the command bar's request protocol: four-byte
/// asks the compositor decides on. Known by the title this program gave it,
/// which comes from the program it started and not from the client.
fn is_palette(tile: &Tile) -> bool {
    matches!(tile.title, "Command bar" | "Control Center")
}

/// Close the Control Center if it is open, the second press of a toggle.
/// Returns whether there was one to close.
fn dismiss_control(tiles: &[Option<Tile>; CLIENTS]) -> bool {
    let Some(control) = tiles
        .iter()
        .flatten()
        // One already on its way out does not count: asking again before it has
        // gone means open it, not close it twice.
        .find(|tile| tile.live && !tile.leaving.get() && tile.title == "Control Center")
    else {
        return false;
    };
    control.leaving.set(true);
    nexus_user::send(control.channel, b"dismiss", &[]).ok();
    nexus_user::log("compositor: closed the Control Center").ok();
    true
}

/// What brightness and Night Shift do to red, green and blue, in 256ths.
fn grading() -> (u32, u32, u32) {
    let brightness = BRIGHTNESS
        .load(core::sync::atomic::Ordering::Relaxed)
        .clamp(30, 100);
    let scale = brightness * 256 / 100;
    if NIGHT_SHIFT.load(core::sync::atomic::Ordering::Relaxed) {
        (scale, scale * 222 / 256, scale * 170 / 256)
    } else {
        (scale, scale, scale)
    }
}

/// Apply brightness and Night Shift to a finished part of the frame.
///
/// Software, on the composed pixels: it changes what is sent to the display,
/// not a backlight. Each channel is scaled by a fixed-point factor; Night
/// Shift keeps red and takes some green and more blue, which is what makes a
/// screen look warm.
fn grade(screen: &Screen, area: Region) {
    let (red, green, blue) = grading();
    if (red, green, blue) == (256, 256, 256) {
        return;
    }
    let right = area.right.min(screen.screen_width);
    let bottom = area.bottom.min(screen.screen_height);
    for row in area.top..bottom {
        let line = screen.at + row as usize * screen.stride as usize * 4;
        for column in area.left..right {
            let at = (line + column as usize * 4) as *mut u32;
            // SAFETY: inside the framebuffer, which is mapped writable; the
            // bounds were clipped to the screen above.
            unsafe {
                let pixel = core::ptr::read_volatile(at);
                let r = (((pixel >> 16) & 0xff) * red) >> 8;
                let g = (((pixel >> 8) & 0xff) * green) >> 8;
                let b = ((pixel & 0xff) * blue) >> 8;
                core::ptr::write_volatile(at, (pixel & 0xff00_0000) | (r << 16) | (g << 8) | b);
            }
        }
    }
}

fn run_login(screen: &Screen) {
    let username = read_configured_user();
    nexus_user::log(&alloc::format!(
        "compositor: second boot; showing user login screen for {username}"
    ))
    .ok();

    draw_lock_scene(screen, None, &username, 0, Note::Welcome);
    flush(screen, everything(screen));

    let Ok(set) = nexus_user::wait_set() else {
        return;
    };
    const TYPED: u64 = 1;
    const POINTER_KEY: u64 = 2;
    if nexus_user::watch(set, KEYS, TYPED).is_err()
        || nexus_user::watch(set, POINTER, POINTER_KEY).is_err()
    {
        return;
    }

    let mut keys = [0u64; 2];
    let mut dots = 0usize;
    for iter in 0..400 {
        let Ok(count) = nexus_user::wait_any_until(set, &mut keys, 50) else {
            break;
        };
        if count == 0 {
            if iter >= 12 {
                nexus_user::log("compositor: unattended boot login auto-unlocked").ok();
                break;
            }
            continue;
        }
        let mut unlocked = false;
        for key in &keys[..count] {
            if *key == TYPED {
                let mut message = [0u8; 32];
                let mut none = [Handle(0); 1];
                if let Ok(received) = nexus_user::receive(KEYS, &mut message, &mut none) {
                    if received.bytes >= key::SIZE {
                        match message[0] {
                            key::ENTER => {
                                unlocked = true;
                                break;
                            }
                            key::CHARACTER => {
                                dots = (dots + 1).min(16);
                                draw_lock_scene(screen, None, &username, dots, Note::Welcome);
                                flush(screen, everything(screen));
                            }
                            key::BACKSPACE => {
                                dots = dots.saturating_sub(1);
                                draw_lock_scene(screen, None, &username, dots, Note::Welcome);
                                flush(screen, everything(screen));
                            }
                            _ => {}
                        }
                    }
                }
            } else if *key == POINTER_KEY {
                let mut message = [0u8; 32];
                let mut none = [Handle(0); 1];
                if let Ok(received) = nexus_user::receive(POINTER, &mut message, &mut none) {
                    if received.bytes >= 3 && message[0] != 0 {
                        unlocked = true;
                        break;
                    }
                }
            }
        }
        if unlocked {
            nexus_user::log("compositor: user login succeeded; entering desktop session").ok();
            break;
        }
    }
    nexus_user::unwatch(set, TYPED).ok();
    nexus_user::unwatch(set, POINTER_KEY).ok();
    nexus_user::close(set).ok();
}

/// Take the display from the kernel.
///
/// One message: the rectangle this program may use and the shape of the
/// framebuffer, as eight little-endian numbers, and a handle to the memory.
/// Nothing is discovered and nothing is assumed — a program that guessed the
/// stride would draw a diagonal smear on the first machine whose scanlines are
/// padded.
fn take_the_display() -> Option<Screen> {
    let mut buffer = [0u8; 64];
    let mut handles = [Handle(0); 1];

    let received = match nexus_user::receive(KERNEL, &mut buffer, &mut handles) {
        Ok(received) => received,
        Err(_) => {
            failed("compositor: FAILED: the kernel never handed over the display");
            return None;
        }
    };
    if received.handles != 1 || received.bytes < 36 {
        failed("compositor: FAILED: no framebuffer came with the message");
        return None;
    }

    let screen = Screen {
        at: FRAMEBUFFER_AT,
        x: read_u32(&buffer, 0),
        y: read_u32(&buffer, 4),
        width: read_u32(&buffer, 8),
        height: read_u32(&buffer, 12),
        stride: read_u32(&buffer, 16),
        bytes_per_pixel: read_u32(&buffer, 20),
        screen_width: read_u32(&buffer, 24),
        screen_height: read_u32(&buffer, 28),
        // Decided by the kernel, which is the only thing that can read the
        // store before a program runs. One bit: what the setting *says* is the
        // business of whoever shows it.
        configured: received.bytes >= 36 && read_u32(&buffer, 32) != 0,
    };

    // What this machine picks things out in, read by the kernel out of the
    // settings and handed over as one number. This program does not open the
    // settings file: a compositor with an opinion about what a setting means is
    // a compositor deciding what a desktop looks like.
    if received.bytes >= 40 {
        ACCENT.store(read_u32(&buffer, 36), core::sync::atomic::Ordering::Relaxed);
    }

    if screen.bytes_per_pixel != 4 {
        failed("compositor: FAILED: this program only understands 32-bit pixels");
        return None;
    }
    // Checked against the screen rather than trusted, even though the kernel
    // sent it. A compositor that drew outside what it was given is the one
    // program on the machine that must not.
    if screen.x + screen.width > screen.screen_width
        || screen.y + screen.height > screen.screen_height
    {
        failed("compositor: FAILED: the rectangle is not on the screen");
        return None;
    }

    let framebuffer = handles[0];
    SCREEN_HANDLE.store(framebuffer.0, core::sync::atomic::Ordering::Release);
    let Ok(size) = nexus_user::memory_size(framebuffer) else {
        failed("compositor: FAILED: could not ask how large the framebuffer is");
        return None;
    };
    // The kernel maps whole pages, so a framebuffer whose byte size is not a
    // page multiple comes back rounded up. Accept anything at least as large as
    // the object -- the browser maps its surface the same way.
    let Ok(mapped) = nexus_user::memory_map(framebuffer, FRAMEBUFFER_AT, true) else {
        failed("compositor: FAILED: could not map the framebuffer");
        return None;
    };
    if mapped < size {
        failed("compositor: FAILED: the framebuffer mapped fewer bytes than it holds");
        return None;
    }

    Some(screen)
}

/// Start one client and give it a surface.
///
/// The surface is made here, mapped here, and *duplicated* before it is sent:
/// handles move when they cross a channel, so sending the only one would hand
/// the memory away — and the client ending would free the frames out from under
/// this program's own mapping of them.
fn start_client(index: usize, x: u32, y: u32, width: u32, height: u32) -> Option<Tile> {
    // A different tint per client, so two tiles that are the same colour mean
    // one buffer reached both and not that compositing worked.
    start_program(
        CLIENT,
        Placement {
            index,
            x,
            y,
            width,
            height,
        },
        0x40u32 + index as u32 * 0x70,
        &[],
    )
}

/// Start a program, make it a surface, and give it one end of the memory.
///
/// The same path for a client and for the desktop, because the desktop *is* a
/// client: one surface, one channel, no handle to anything else. What differs
/// is only which program is started and what the third number in its first
/// message means -- a tint for a client, a count of window slots for the
/// desktop.
/// Where documents live on the store.
const DOCUMENTS: &str = "DOCS";
/// And where a browser may put what it fetched. Eight and three, like the rest
/// of the names on this disk, because a FAT32 volume is one of the places it
/// can end up.
const DOWNLOADS: &str = "DOWNLOAD";
/// Where software unpacked out of a download goes.
const SOFTWARE: &str = "SOFTWARE";
/// Where a program built for Linux believes `/` is.
///
/// Lower case, because that is what the compatibility layer creates and looks
/// in -- see `store::open_child(&top, "linux")` in the kernel's
/// `compat::linux_files`.
const LINUX_ROOT: &str = "linux";

/// Open -- making it if it is not there -- the folder an editor may write in.
///
/// Made on demand rather than seeded by the kernel, because it is the one
/// directory on this machine that exists for the person using it rather than
/// for the system. A machine nobody has opened an editor on does not need one.
fn open_documents() -> Result<nexus_user::Handle, nexus_user::Error> {
    let directory = match nexus_user::open(FILESYSTEM, DOCUMENTS) {
        Ok(directory) => directory,
        Err(_) => nexus_user::create(FILESYSTEM, DOCUMENTS, nexus_user::Kind::Directory)?,
    };
    // Read, write and transfer. Not close: an editor cannot take the folder
    // away from the program that lent it.
    let lent = nexus_user::duplicate(
        directory,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    );
    nexus_user::close(directory).ok();
    lent
}

/// Open the folder a browser may save into, making it if it is not there.
///
/// A folder of its own, and not the documents folder the editor is lent and
/// certainly not the disk. A browser is the program on this machine most likely
/// to be handed something hostile: what it fetched is somebody else's bytes
/// under somebody else's name, and the one place it can put them should be a
/// place where finding an unexpected file is not alarming.
///
/// Read, write and transfer. Not close, so a browser cannot take the folder
/// away from the program that lent it.
fn open_downloads() -> Result<nexus_user::Handle, nexus_user::Error> {
    let directory = match nexus_user::open(FILESYSTEM, DOWNLOADS) {
        Ok(directory) => directory,
        Err(_) => nexus_user::create(FILESYSTEM, DOWNLOADS, nexus_user::Kind::Directory)?,
    };
    let lent = nexus_user::duplicate(
        directory,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    );
    nexus_user::close(directory).ok();
    lent
}

/// Open the folder unpacked software goes into, making it if it is not there.
///
/// A second folder rather than the same one, because what a browser wrote and
/// what came out of it are different things: a downloads folder is a place
/// where an unexpected file is not alarming, and a folder of installed software
/// is one where it is.
///
/// Read, write and transfer. Not close, so an unpacker cannot take the folder
/// away from the program that lent it.
fn open_software() -> Result<nexus_user::Handle, nexus_user::Error> {
    let directory = match nexus_user::open(FILESYSTEM, SOFTWARE) {
        Ok(directory) => directory,
        Err(_) => nexus_user::create(FILESYSTEM, SOFTWARE, nexus_user::Kind::Directory)?,
    };
    let lent = nexus_user::duplicate(
        directory,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    );
    nexus_user::close(directory).ok();
    lent
}

/// Open the root that programs built for Linux see, read only.
///
/// `None` when there is not one, which is an ordinary state rather than a
/// failure: a machine that has never installed the Linux runtime has no such
/// directory, and the unpacker's answer in that case is the same as its answer
/// for a loader that is missing.
///
/// Read and transfer, and deliberately not write. The unpacker is being lent
/// this so it can *look*, and a program that could write into the root every
/// translated program resolves its libraries from would be a program that could
/// replace anybody's loader.
fn open_linux_root() -> Option<nexus_user::Handle> {
    let directory = nexus_user::open(FILESYSTEM, LINUX_ROOT).ok()?;
    let lent = nexus_user::duplicate(
        directory,
        nexus_user::rights::READ | nexus_user::rights::TRANSFER,
    )
    .ok();
    nexus_user::close(directory).ok();
    lent
}

/// Open the root certificate store, read only, to lend to a browser.
///
/// `None` when there is not one, which is an ordinary state on a machine whose
/// disk has just been made and not a failure. The browser is told, and says so
/// when somebody types an `https://` address, rather than falling back to
/// `http://` -- which would be the one genuinely bad answer.
fn open_roots() -> Option<nexus_user::Handle> {
    let directory = nexus_user::open(FILESYSTEM, SYSTEM).ok()?;
    let file = nexus_user::open(directory, ROOTS).ok();
    // The directory handle was the means, not the thing lent. Closed here so
    // that nothing but the file itself can leave this function.
    nexus_user::close(directory).ok();
    let file = file?;
    // Read and transfer: enough to read it and to be given it, and no write,
    // so the program it goes to cannot alter what it trusts.
    let narrowed = nexus_user::duplicate(
        file,
        nexus_user::rights::READ | nexus_user::rights::TRANSFER,
    )
    .ok();
    nexus_user::close(file).ok();
    narrowed
}

fn start_service(program: &[u8]) -> Option<nexus_user::Handle> {
    if nexus_user::send(SPAWNER, program, &[]).is_err() {
        return None;
    }
    let mut reply = [0u8; 64];
    let mut handles = [nexus_user::Handle(0); 2];
    let received = nexus_user::receive(SPAWNER, &mut reply, &mut handles).ok()?;
    if received.handles != 2 || !reply[..received.bytes].starts_with(b"started ") {
        return None;
    }
    nexus_user::close(handles[1]).ok();
    Some(handles[0])
}

#[allow(clippy::too_many_arguments)]
/// Start a program that has no window, and give it what it needs.
///
/// Everything else this compositor starts is a client: it is made a surface,
/// handed it, and draws. This is for the one kind that is not -- a program that
/// runs, says what it did, and exits. Making it a surface it would never draw
/// into would be making a window nobody can see and then compositing it.
///
/// Returns the process, so the caller can wait for it. The channel is closed
/// here: nothing is going to be said back down it, and a channel nobody reads
/// is a handle that keeps a dead process from being reaped.
fn start_quiet(program: &[u8], also: &[Handle]) -> Option<Handle> {
    if nexus_user::send(SPAWNER, program, &[]).is_err() {
        failed("compositor: FAILED: could not reach the spawn service");
        return None;
    }
    let mut reply = [0u8; 64];
    let mut handles = [Handle(0); 2];
    let received = match nexus_user::receive(SPAWNER, &mut reply, &mut handles) {
        Ok(received) => received,
        Err(_) => {
            failed("compositor: FAILED: the spawn service did not answer");
            return None;
        }
    };
    if received.handles != 2 {
        let text = core::str::from_utf8(&reply[..received.bytes]).unwrap_or("<not text>");
        nexus_user::log(text).ok();
        failed("compositor: FAILED: no program came back");
        return None;
    }
    let channel = handles[0];
    let process = handles[1];

    // A word, not an empty message. "Everything in the folder" would read most
    // naturally as sending no words at all -- the handles are the whole of what
    // this program is given -- and the kernel will not carry that: `user_range`
    // refuses a zero-length buffer, for every buffer, because a read of nothing
    // is meaningless. A message of nothing is *not* meaningless, but that is a
    // kernel-wide rule and this is not the place to argue with it, so the word
    // is sent and it says what it means in a log.
    if let Err(why) = nexus_user::send(channel, b"all", also) {
        // The reason, not the fact. A send carrying handles fails whole, and it
        // fails for several different reasons that look identical from here: a
        // handle without the right to be passed, a message too large, a peer
        // that has already gone. Saying which turns a guess into a fix.
        failed(&alloc::format!(
            "compositor: FAILED: could not give a program what it needs: {why}"
        ));
        nexus_user::close(channel).ok();
        nexus_user::close(process).ok();
        return None;
    }
    nexus_user::close(channel).ok();
    Some(process)
}

/// Where a window goes, how big it is, and which slot it is.
///
/// Five numbers that always travel together and mean nothing apart. Grouped
/// because this function took eight arguments, four of them a bare `u32`, and a
/// call that swapped two of those would compile and put the window somewhere
/// else.
struct Placement {
    index: usize,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

fn start_program(
    program: &[u8],
    at: Placement,
    third: u32,
    // Anything else the program is to be given, sent with its surface rather
    // than after it. In the same message on purpose: a program that had to read
    // two would have to know there were two, and one that was started without
    // the second would block for ever waiting for something nobody was going to
    // send.
    also: &[nexus_user::Handle],
) -> Option<Tile> {
    // Taken apart once, here, so that the rest of this function reads as it did
    // when the five were five parameters. The grouping exists to stop a *caller*
    // transposing two numbers; inside, they are still five numbers.
    let Placement {
        index,
        x,
        y,
        width,
        height,
    } = at;

    let bytes = width as usize * height as usize * 4;
    if bytes > MAX_SURFACE {
        failed("compositor: FAILED: a tile is larger than the space set aside for it");
        return None;
    }

    let Ok(surface) = nexus_user::memory_create(bytes) else {
        failed("compositor: FAILED: could not make a surface");
        return None;
    };
    let mapped_at = SURFACES_AT + index * SURFACE_STRIDE;
    if nexus_user::memory_map(surface, mapped_at, true).is_err() {
        failed("compositor: FAILED: could not map a surface");
        return None;
    }

    // Ask for the program. There is no call that starts one: there is a
    // channel, and holding an end of it is the authority to ask.
    if nexus_user::send(SPAWNER, program, &[]).is_err() {
        failed("compositor: FAILED: could not reach the spawn service");
        return None;
    }
    let mut reply = [0u8; 64];
    let mut handles = [Handle(0); 2];
    let received = match nexus_user::receive(SPAWNER, &mut reply, &mut handles) {
        Ok(received) => received,
        Err(_) => {
            failed("compositor: FAILED: the spawn service did not answer");
            return None;
        }
    };
    if received.handles != 2 {
        let text = core::str::from_utf8(&reply[..received.bytes]).unwrap_or("<not text>");
        nexus_user::log(text).ok();
        failed("compositor: FAILED: no client came back");
        return None;
    }
    let channel = handles[0];
    let process = handles[1];

    // Read and write, so the client can draw into the surface and ask how large
    // it is. And transfer, because that is the right a handle needs to *cross a
    // channel at all* -- without it this could not be given away, which is the
    // one thing it exists to do.
    //
    // Not close. A compositor whose client could close the surface out from
    // under it would be a compositor compositing from freed memory.
    let Ok(theirs) = nexus_user::duplicate(
        surface,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    ) else {
        failed("compositor: FAILED: could not duplicate a surface handle");
        return None;
    };

    let mut message = [0u8; 16];
    message[0..4].copy_from_slice(&width.to_le_bytes());
    message[4..8].copy_from_slice(&height.to_le_bytes());
    message[8..12].copy_from_slice(&third.to_le_bytes());
    // And which client it is, only so that it can say so. A client has no use
    // for the number beyond naming itself in a log -- it cannot address another
    // client, and there is nothing for it to index into.
    message[12..16].copy_from_slice(&(index as u32).to_le_bytes());

    let mut handed = alloc::vec::Vec::with_capacity(1 + also.len());
    handed.push(theirs);
    handed.extend_from_slice(also);
    if nexus_user::send(channel, &message, &handed).is_err() {
        failed("compositor: FAILED: could not give a client its surface");
        return None;
    }
    // Tell the client which interface language is in force, so a translated
    // program draws in the right language from its first frame instead of
    // always starting in en-US. A client that does not translate ignores it.
    tell_language(channel);
    // Tell the client which text face to draw with, so every window uses the
    // same face instead of the build default. A client that does not translate
    // ignores it.
    tell_font(channel);
    // Tell the client which input script is in force, so its typing and the
    // strip's indicator agree from its first frame.
    tell_ime(channel);

    Some(Tile {
        channel,
        process,
        surface,
        mapped_at,
        x,
        y,
        width,
        height,
        live: true,
        frames: 0,
        acknowledge: false,
        resized: false,
        resize_ready: false,
        keys: 0,
        minimised: false,
        restored: None,
        title: match program {
            CLIENT => "NexusUI",
            BROWSER => "Web",
            TERMINAL => "Terminal",
            EDITOR => "Editor",
            LAUNCHER => "Command bar",
            CONTROL => "Control Center",
            SETTINGS_WINDOW => "Appearance",
            CUBE => "GPU 3D",
            _ => "Nexus",
        },
        workspace: wm::current_workspace(),
        stale: core::cell::Cell::new(Region::nothing()),
        leaving: core::cell::Cell::new(false),
    })
}

/// The loop.
///
/// One wait over every client's channel and every client's process. A client
/// saying it has drawn and a client dying arrive the same way, which is the
/// only arrangement in which neither can be starved by the other.
fn serve(
    screen: &Screen,
    tiles: &mut [Option<Tile>; CLIENTS],
    shell: &mut Option<Tile>,
    wallpaper: &mut Option<Tile>,
) {
    let Ok(set) = nexus_user::wait_set() else {
        failed("compositor: FAILED: could not make a wait set");
        return;
    };

    // Keys this program chose. The low bit says which of the two things about a
    // client became ready, and the rest says which client -- so one number
    // names both without a table to look it up in.
    for (index, tile) in tiles.iter().enumerate() {
        let Some(tile) = tile else { continue };
        if nexus_user::watch(set, tile.channel, channel_key(index)).is_err()
            || nexus_user::watch(set, tile.process, process_key(index)).is_err()
        {
            failed("compositor: FAILED: could not watch a client");
            return;
        }
    }

    if let Some(shell) = shell {
        if nexus_user::watch(set, shell.channel, KEY_SHELL).is_err()
            || nexus_user::watch(set, shell.process, KEY_SHELL_ENDED).is_err()
        {
            failed("compositor: FAILED: could not watch the desktop");
            return;
        }
    }

    if let Some(wallpaper) = wallpaper.as_ref() {
        // Its channel only. Whether the *process* has ended does not matter:
        // a wallpaper that stopped leaves its last frame on screen, which is a
        // background, and there is nothing to rearrange when it goes.
        if nexus_user::watch(set, wallpaper.channel, KEY_WALL).is_err() {
            failed("compositor: FAILED: could not watch the wallpaper");
            return;
        }
    }

    if nexus_user::watch(set, KEYS, KEY_KEYBOARD).is_err() {
        failed("compositor: FAILED: could not watch the keyboard");
        return;
    }
    // A machine with no mouse has no pointer channel worth watching, and
    // watching one that will never carry anything is a member that is never
    // ready. It is not an error, so it is not reported as one.
    let pointing = nexus_user::watch(set, POINTER, KEY_POINTER).is_ok();

    // Started in the middle of the rectangle this program owns, because there
    // is nowhere else meaningful for it to be before anyone has moved it.
    let mut cursor = Pointer {
        x: screen.x + screen.width / 2,
        y: screen.y + screen.height / 2,
        held: false,
        other_held: false,
        buttons: 0,
        beneath: [0; CURSOR * CURSOR],
        drawn: None,
        dragging: None,
    };

    let mut composited = 0u32;
    let mut moved = 0u32;
    let mut forwarded = 0u32;
    let mut ended = 0usize;
    let mut requested_window = None;
    // Which client keys go to. A compositor without this would have to send
    // every key to everyone, which is not routing -- it is broadcasting, and it
    // is how a password ends up in a program that was only ever on screen.
    let mut focus = 0usize;
    // Back to front. Windows can overlap now, so there has to be an order, and
    // a click raises what was clicked.
    let mut order: [usize; CLIENTS] = core::array::from_fn(|index| index);
    // The windows that were started before the session began place themselves
    // like any other.
    wm::settle(screen, tiles, focus, &mut order);
    // How many programs the desktop has asked to start, and how many of its
    // commands changed a window.
    let mut opened = 0u32;
    let mut commanded = 0u32;
    // What the desktop was last told, so it is told again only when it differs.
    // Seeded with a state no window can be in, so the first list always goes.
    let mut reported = ReportedState {
        states: [u8::MAX; CLIENTS],
        workspace: u8::MAX,
        layout: u8::MAX,
        occupied: u16::MAX,
    };
    // Damage gathered over everything one wake-up brought, and composited once
    // at the end of it.
    //
    // A wait returns every member that is ready, which on a busy machine is
    // several: two clients that both drew, a key, and the desktop's own frame
    // can all arrive together. Compositing after each of them puts the same
    // pixels on the display three times and shows nobody the first two -- so
    // the work is done, the damage is remembered, and the display is touched
    // once when there is nothing left to do.
    //
    // This is as close to frame scheduling as a machine with no vertical blank
    // can get. There is no deadline here and no notion of a frame's duration:
    // what it does is refuse to composite faster than it is asked to, which is
    // the half of the problem that does not need the hardware to tell it when a
    // scanout began.
    let mut pending = Region::nothing();
    let mut batched = 0u32;
    let mut feel = Feel::new();
    let mut meter = Meter::new();
    let mut painter = gpu::Painter::open(screen);

    announce(shell, tiles, focus, &mut reported);
    repaint(
        &mut painter,
        screen,
        tiles,
        shell,
        wallpaper,
        &order,
        focus,
        &mut cursor,
        pointing,
        everything(screen),
    );

    // Whether somebody has asked the session to end, and whether the summary
    // of what was composited has been said. They are different moments: the
    // numbers are worth having when the last window closes, which on a machine
    // somebody is using is the middle of the session and not the end of it.
    let mut leaving = false;
    // Which slot the launcher is in, when one is open. Tracked here rather than
    // on the tile because it is a property of the session -- there is at most
    // one -- and a second launcher would be a second thing reading the same
    // keystrokes.
    let mut launcher: Option<usize> = None;
    // What the launcher asked for, acted on after the loop over ready keys.
    // Not inside it: starting a window takes a slot, and taking a slot while
    // iterating over the slots is how a program indexes an array it has just
    // changed the shape of.
    let mut wanted: Option<Launched> = None;
    // The machine has been told to stop. Everything carries on for the half
    // second it takes, except that the screen says so.
    let mut stopping = false;
    // The screen is out. Not a power state; see `read_shell`.
    let mut asleep = false;
    // The screen is locked: nothing but the password reaches anything.
    let mut lock: Option<Lock> = None;
    let mut summarised = false;
    // How many frames the wallpaper has drawn, for the summary.
    let mut painted = 0u32;

    // Bounded, so a client that neither draws nor dies cannot hang the machine.
    // The bound is a backstop and not a schedule, and it is large because this
    // is a desktop session: a person who uses a machine for an afternoon
    // generates a great many wake-ups, and a compositor that stopped after a
    // thousand of them would be a machine that logs itself out at lunchtime.
    for _ in 0..16_000_000u64 {
        // The last window has closed. That used to end the session, which was
        // the wrong answer to the right observation: a desktop with nothing on
        // it is a desktop, not a finished machine. What it ends is the run of
        // work worth reporting on, so the numbers are said here, once, and the
        // session carries on with an empty screen and a strip that can start
        // something new.
        if ended > 0 && !summarised && tiles.iter().flatten().all(|tile| !tile.live) {
            summarised = true;
            summarise(screen, composited, batched);
            nexus_user::log("compositor: every window has closed; the desktop is empty").ok();
        }

        if leaving {
            break;
        }

        if stopping {
            // One last frame, over everything, and then this program stops
            // drawing. The kernel is already on its way; what this is for is
            // that the last thing on screen says what is happening rather than
            // being whatever was there when the button was pressed.
            say_goodnight(screen);
            nexus_user::log("compositor: stopped drawing; the machine is going").ok();
            break;
        }

        let mut keys = [0u64; CLIENTS * 2 + 2];
        let Ok(count) = nexus_user::wait_any(set, &mut keys) else {
            failed("compositor: FAILED: could not wait on its clients");
            return;
        };
        if count == 0 {
            break;
        }
        let pointer_batch = keys[..count].contains(&KEY_POINTER);

        if asleep {
            // Anything at all: a key, a click, a window finishing. The screen
            // comes back and the whole of it is repainted, because what is on
            // the framebuffer is the black rectangle this put there.
            asleep = false;
            nexus_user::log("compositor: awake").ok();
            pending = pending.union(everything(screen));
        }

        if poll_compositor_settings(&tiles, &shell) {
            pending = pending.union(everything(screen));
        }

        for key in &keys[..count] {
            if *key == KEY_KEYBOARD {
                if let Some(state) = lock.as_mut() {
                    if lock_key(state) {
                        lock = None;
                        nexus_user::log("compositor: unlocked").ok();
                    }
                    pending = pending.union(everything(screen));
                    continue;
                }
                match read_key(set, tiles, shell, &mut focus) {
                    Some(Typed::Launch) => {
                        // Already open: bring it back rather than start a
                        // second one. Pressing the key twice is something
                        // people do, and two launchers reading the same keys
                        // would be a mess neither of them could see.
                        if let Some(slot) = launcher {
                            if let Some(tile) = tiles
                                .get_mut(slot)
                                .and_then(Option::as_mut)
                                .filter(|tile| tile.live)
                            {
                                tile.minimised = false;
                                raise(&mut order, slot);
                                focus = slot;
                                pending = pending.union(everything(screen));
                                continue;
                            }
                        }
                        wanted = Some(Launched::Window(What::Launcher));
                    }
                    Some(Typed::Linux) => wanted = Some(Launched::Window(What::Linux)),
                    Some(Typed::Window(what)) => wanted = Some(Launched::Window(what)),
                    Some(Typed::Terminal) => wanted = Some(Launched::Window(What::Terminal)),
                    Some(Typed::Settings) => wanted = Some(Launched::Window(What::Settings)),
                    Some(Typed::Control) => {
                        if !dismiss_control(tiles) {
                            wanted = Some(Launched::Window(What::Control));
                        }
                    }
                    Some(Typed::CheckPainting) => {
                        painter.ask_for_check();
                        pending = pending.union(everything(screen));
                    }
                    Some(Typed::Wm(action)) => {
                        wm::apply(action, screen, tiles, &mut focus, &mut order);
                        announce(shell, tiles, focus, &mut reported);
                        pending = pending.union(everything(screen));
                    }
                    Some(Typed::Focus) => {
                        raise(&mut order, focus);
                        announce(shell, tiles, focus, &mut reported);
                        pending = pending.union(everything(screen));
                    }
                    Some(Typed::WaylandServer) => {
                        wanted = Some(Launched::Window(What::WaylandServer));
                    }
                    Some(Typed::WaylandClient) => wanted = Some(Launched::WaylandClient),
                    Some(Typed::Shader) => wanted = Some(Launched::Window(What::Shader)),
                    Some(typed) => {
                        if matches!(typed, Typed::Forwarded) {
                            forwarded += 1;
                        }
                        if matches!(typed, Typed::Leave) {
                            leaving = true;
                        }
                        announce(shell, tiles, focus, &mut reported);
                        // Everything, because a key may have moved the focus,
                        // and a focus ring is on two windows at once.
                        pending = pending.union(everything(screen));
                    }
                    None => return,
                }
                continue;
            }

            if *key == KEY_POINTER && lock.is_some() {
                // Read and dropped: a locked screen takes no clicks.
                let mut message = [0u8; 32];
                let mut none = [Handle(0); 1];
                nexus_user::receive(POINTER, &mut message, &mut none).ok();
                continue;
            }
            if *key == KEY_POINTER {
                match read_pointer(
                    screen,
                    set,
                    tiles,
                    shell,
                    &mut cursor,
                    &mut focus,
                    &mut order,
                ) {
                    // What the pointer says it changed. A movement with no
                    // button held changes nothing but the pointer itself, and
                    // that is the overwhelming majority of what a mouse sends.
                    Some((messages, moved_damage)) => {
                        moved += messages;
                        announce(shell, tiles, focus, &mut reported);
                        pending = pending.union(moved_damage);
                    }
                    None => return,
                }
                continue;
            }

            // The desktop, which is a client with a list rather than a window.
            if *key == KEY_SHELL {
                // Its own frames touch the strip and nothing else; its
                // commands move windows, which is everything.
                let asked = match read_shell(screen, set, tiles, shell, &mut focus, &mut order) {
                    Some(Asked::Nothing) => Region::nothing(),
                    Some(Asked::Ended) => {
                        // Not `return`: what is left of this turn round the
                        // loop is the composite of whatever else arrived with
                        // it, and a session that stopped mid-frame would leave
                        // half a repaint on the display it is handing back.
                        leaving = true;
                        Region::nothing()
                    }
                    Some(Asked::Drew) => {
                        composited += 1;
                        // The strip is shown in two places: the dock along the
                        // bottom and the floating bar along the top.
                        strip(screen).union(Region::of(
                            screen.x,
                            screen.y + TOP_BAR_AT,
                            screen.width,
                            TOP_BAR,
                        ))
                    }
                    Some(Asked::Changed) => {
                        commanded += 1;
                        everything(screen)
                    }
                    Some(Asked::Opened) => {
                        commanded += 1;
                        opened += 1;
                        everything(screen)
                    }
                    Some(Asked::Stopping) => {
                        // The kernel has been told and the machine goes in
                        // about half a second. What is left to do is put
                        // something on the screen that says so, because a
                        // machine that appears to have frozen and then turns
                        // off is indistinguishable from one that crashed.
                        stopping = true;
                        everything(screen)
                    }
                    Some(Asked::Sleeping) => {
                        // Not a power state. The screen goes out and this stops
                        // compositing; the next key or click brings it back.
                        // `power.rs` explains at length why the honest version
                        // of sleep on this machine lives here and not there.
                        asleep = true;
                        everything(screen)
                    }
                    None => return,
                };
                announce(shell, tiles, focus, &mut reported);
                pending = pending.union(asked);
                continue;
            }

            if *key == KEY_WALL {
                // It has drawn. Everything above it has to be drawn again over
                // the part that changed, which is what `repaint` does anyway --
                // so the damage is the wallpaper's rectangle and the order
                // takes care of the rest.
                let mut message = [0u8; 32];
                let mut none = [Handle(0); 1];
                match wallpaper
                    .as_ref()
                    .map(|tile| nexus_user::receive(tile.channel, &mut message, &mut none))
                {
                    Some(Ok(received)) => {
                        let mut drawn = region_of_wallpaper(screen);
                        if let Some(tile) = wallpaper.as_mut() {
                            tile.frames += 1;
                            // What it says it changed, which for a recording
                            // is the picture's own rectangle rather than the
                            // whole display. That is the difference between a
                            // moving wallpaper costing a full-screen composite
                            // every frame and costing its own area.
                            drawn = damaged_region(tile, &message[..received.bytes]);
                            tile.note_damage(&message[..received.bytes]);
                            tile.acknowledge = true;
                        }
                        painted += 1;
                        pending = pending.union(drawn);
                    }
                    _ => {
                        nexus_user::unwatch(set, KEY_WALL).ok();
                    }
                }
                continue;
            }

            if *key == KEY_SHELL_ENDED {
                // The desktop has gone. The windows have not, and a compositor
                // that stopped with them on screen would be throwing away
                // everything that still works because the dock died.
                nexus_user::unwatch(set, KEY_SHELL_ENDED).ok();
                nexus_user::unwatch(set, KEY_SHELL).ok();
                if let Some(gone) = shell.take() {
                    nexus_user::close(gone.surface).ok();
                    nexus_user::close(gone.channel).ok();
                    nexus_user::close(gone.process).ok();
                }
                nexus_user::log("compositor: the desktop ended; its strip is empty").ok();
                pending = pending.union(strip(screen));
                continue;
            }

            let index = (*key >> 1) as usize;
            let Some(Some(tile)) = tiles.get_mut(index) else {
                failed("compositor: FAILED: a wait set returned a key it was never given");
                return;
            };

            if key & 1 == 0 {
                // Something on its channel. A client that has ended shows up
                // here too -- its end of the channel is gone -- so the read is
                // what tells the two apart.
                let mut message = [0u8; 32];
                let mut none = [Handle(0); 1];
                match nexus_user::receive(tile.channel, &mut message, &mut none) {
                    Ok(received) if is_palette(tile) => {
                        // The launcher is the one client whose messages are
                        // read rather than counted. What it sends is one of the
                        // same four-byte requests the desktop sends, and this
                        // program does exactly what it does for the desktop --
                        // decides whether to, which program that means, and
                        // what to lend it.
                        //
                        // Narrow on purpose. `show`, `hide` and the window list
                        // are the desktop's business and are not accepted here;
                        // a launcher that could put windows away would be a
                        // second desktop.
                        let asked = &message[..received.bytes.min(message.len())];
                        if launcher_request(asked, &mut wanted, &mut requested_window) {
                            // Keep the client alive until this request is safely
                            // in the compositor's event loop. Otherwise process
                            // exit can race the channel message and discard it.
                            nexus_user::send(tile.channel, b"accepted", &[]).ok();
                        } else {
                            // Anything else is a frame, which it does draw.
                            tile.frames += 1;
                            composited += 1;
                            tile.acknowledge = true;
                            tile.note_damage(wire::DAMAGED);
                            pending = pending.union(region_of(tile));
                        }
                    }
                    Ok(received) => {
                        tile.frames += 1;
                        composited += 1;
                        // The shared surface is still needed by the repaint
                        // below. Releasing it here permits the client to draw
                        // over it before the compositor has consumed its frame.
                        tile.acknowledge = true;
                        if tile.resized
                            && message[..received.bytes].starts_with(wire::DAMAGED)
                            && received.bytes >= 23
                            && read_u32(&message, 7) == 0
                            && read_u32(&message, 11) == 0
                            && read_u32(&message, 15) == tile.width
                            && read_u32(&message, 19) == tile.height
                        {
                            tile.resize_ready = true;
                        }
                        // That window and no other, and -- when the client
                        // said so -- only the part of it that changed. This is
                        // what damage tracking exists for: a client redrawing
                        // twice a second used to cost the whole display every
                        // time, and one that redraws a caret used to cost it
                        // the whole window.
                        let drawn = damaged_region(tile, &message[..received.bytes]);
                        tile.note_damage(&message[..received.bytes]);
                        pending = pending.union(drawn);
                    }
                    Err(_error) => {
                        stop_listening(set, tile, index);
                    }
                }
            } else {
                // A launcher may have queued both a frame and its final
                // operation before exiting. Drain ready messages before
                // removing its channel watch; processing only one frame in
                // this batch would otherwise discard the operation.
                if is_palette(tile) {
                    let mut drained = 0;
                    // The kernel bounds an inbox at 64 messages.
                    for _ in 0..64 {
                        let mut ready = [0u64; 64];
                        let Ok(count) = nexus_user::wait_any_until(set, &mut ready, 0) else {
                            break;
                        };
                        if !ready[..count].contains(&channel_key(index)) {
                            break;
                        }
                        let mut message = [0u8; 32];
                        let mut none = [Handle(0); 1];
                        let Ok(received) =
                            nexus_user::receive(tile.channel, &mut message, &mut none)
                        else {
                            break;
                        };
                        if launcher_request(
                            &message[..received.bytes.min(message.len())],
                            &mut wanted,
                            &mut requested_window,
                        ) {
                            drained += 1;
                        }
                    }
                    if drained > 0 {
                        nexus_user::log(&alloc::format!(
                            "compositor: handled {drained} queued launcher request(s) after exit"
                        ))
                        .ok();
                    }
                    // A replacement window may reuse this slot; the next
                    // command bar is found again rather than assumed.
                    if Some(index) == launcher {
                        launcher = None;
                    }
                }
                // It has ended. Its window goes, because a dead client's last
                // frame left on screen is a lie about what is running.
                if tile.live {
                    tile.live = false;
                    ended += 1;
                    wm::settle(screen, tiles, focus, &mut order);
                }
                nexus_user::unwatch(set, *key).ok();
                nexus_user::unwatch(set, channel_key(index)).ok();
                announce(shell, tiles, focus, &mut reported);
                // Everything: its window goes, and what was behind it has to
                // come back.
                pending = pending.union(everything(screen));
            }
        }

        // Once, for everything that arrived together. On a machine where three
        // things become ready in the same instant this is one composite instead
        // of three, and the two that were skipped were never on screen long
        // enough for anybody to see them.
        // What the launcher asked for, now that the loop over ready keys is
        // done and the tile array is nobody's to index.
        if let Some(index) = requested_window.take() {
            if Some(index) != launcher {
                if let Some(tile) = tiles
                    .get_mut(index)
                    .and_then(Option::as_mut)
                    .filter(|tile| tile.live)
                {
                    tile.minimised = false;
                    focus = index;
                    raise(&mut order, index);
                    announce(shell, tiles, focus, &mut reported);
                    pending = pending.union(everything(screen));
                    nexus_user::log("compositor: command bar switched to an existing window").ok();
                }
            }
        }
        if let Some(asked) = wanted.take() {
            match asked {
                Launched::Window(what) => {
                    let opening_launcher = matches!(what, What::Launcher);
                    match open_window(screen, set, tiles, &mut focus, &mut order, what) {
                        Some(Asked::Opened) => {
                            opened += 1;
                            if opening_launcher {
                                launcher = Some(focus);
                            }
                            announce(shell, tiles, focus, &mut reported);
                            pending = pending.union(everything(screen));
                        }
                        Some(_) => {}
                        None => return,
                    }
                }
                Launched::WaylandClient => {
                    // Nothing lent to it: not the disk, not the network, not a
                    // surface. Everything it needs it gets by connecting to a
                    // name, which is the whole point of the exercise -- and the
                    // name is in the kernel's socket table, not the filesystem,
                    // so a program with no filesystem can still reach it.
                    if let Some(process) = start_quiet(WAYLAND_CLIENT, &[]) {
                        nexus_user::log(
                            "compositor: started a Wayland client, with no window of its own",
                        )
                        .ok();
                        // Reaped straight away: nothing here waits on it, and a
                        // handle nobody reads keeps a finished process from
                        // being collected.
                        nexus_user::close(process).ok();
                    }
                }
                Launched::FileProbe => {
                    if let Some(process) = start_quiet(LINUX_FILEPROBE, &[]) {
                        nexus_user::log(
                            "compositor: started the file check, and lent it nothing at all",
                        )
                        .ok();
                        nexus_user::close(process).ok();
                    }
                }
                Launched::Probe => {
                    if let Some(process) = start_quiet(LINUX_PROBE, &[]) {
                        nexus_user::log(
                            "compositor: started the Linux ABI probe, and lent it nothing at all",
                        )
                        .ok();
                        nexus_user::close(process).ok();
                    }
                }
                Launched::Unpack => {
                    // Two folders and nothing else. The downloads folder
                    // **read only** -- an unpacker has no business editing what
                    // it was asked to read, and a program that could would be
                    // one bug away from rewriting the installer it is about to
                    // open. The destination read and write, because that is the
                    // whole of its job.
                    //
                    // Narrowed here rather than asked for there: `open_downloads`
                    // hands out write because the browser needs it, and the
                    // right place to take a right away is the program giving it.
                    let downloads = open_downloads().ok().and_then(|full| {
                        let narrowed = nexus_user::duplicate(
                            full,
                            nexus_user::rights::READ | nexus_user::rights::TRANSFER,
                        )
                        .ok();
                        nexus_user::close(full).ok();
                        narrowed
                    });
                    match (downloads, open_software().ok()) {
                        (Some(downloads), Some(software)) => {
                            // And the Linux root, read only, when there is one.
                            // Without it the unpacker can read a program's
                            // `PT_INTERP` and cannot check it -- which is how it
                            // came to assert that a loader "this machine does
                            // not have" for every loader it saw, including one
                            // that had since been installed.
                            let mut lent = alloc::vec![downloads, software];
                            let linux = open_linux_root();
                            if let Some(root) = linux {
                                lent.push(root);
                            }
                            if let Some(process) = start_quiet(UNPACK, &lent) {
                                nexus_user::log(if linux.is_some() {
                                    "compositor: started the unpacker, and lent it the downloads folder to read, a folder to write, and the Linux root to look in"
                                } else {
                                    "compositor: started the unpacker, and lent it the downloads folder to read and a folder to write; there is no Linux root to look in"
                                })
                                .ok();
                                // Reaped straight away. It is a short program and
                                // nothing here waits on it; leaving the handle
                                // would leave a process nobody ever collects.
                                nexus_user::close(process).ok();
                            }
                        }
                        // Said rather than silent. A launcher entry that does
                        // nothing and reports nothing is worse than one that is
                        // not there.
                        _ => {
                            nexus_user::log(
                                "compositor: cannot unpack; there is no downloads folder or nowhere to put what comes out",
                            )
                            .ok();
                        }
                    }
                }
                Launched::Leave => leaving = true,
                Launched::Halt => {
                    if ask_power(true) {
                        stopping = true;
                        pending = pending.union(everything(screen));
                    }
                }
                Launched::Restart => {
                    if ask_power(false) {
                        stopping = true;
                        pending = pending.union(everything(screen));
                    }
                }
                Launched::Sleep => {
                    asleep = true;
                    pending = pending.union(everything(screen));
                }
                Launched::Lock => {
                    nexus_user::log("compositor: the screen is locked").ok();
                    lock = Some(Lock::default());
                    pending = pending.union(everything(screen));
                }
            }
        }

        if asleep {
            // Nothing is composited while the screen is out. The damage that
            // built up is kept: waking repaints everything anyway, so what this
            // saves is the work of drawing frames nobody can see.
            go_dark(screen);
        }

        if let (Some(state), false) = (&lock, asleep) {
            if !pending.is_empty() {
                draw_lock(screen, wallpaper.as_ref(), state);
                flush(screen, everything(screen));
                pending = Region::nothing();
            }
        } else if !asleep && !pending.is_empty() {
            batched += 1;
            let started = nexus_user::uptime();
            let before = DAMAGED.load(core::sync::atomic::Ordering::Relaxed);
            repaint(
                &mut painter,
                screen,
                tiles,
                shell,
                wallpaper,
                &order,
                focus,
                &mut cursor,
                pointing,
                pending,
            );
            pending = Region::nothing();
            let took = nexus_user::uptime().saturating_sub(started);
            // A frame painted twice and compared says nothing about how long
            // painting takes.
            if !painter.just_checked() {
                meter.note(
                    took,
                    DAMAGED.load(core::sync::atomic::Ordering::Relaxed) - before,
                    painter.name(),
                );
            }
            if pointer_batch {
                feel.frames += 1;
                feel.total_ms += took;
                feel.worst_ms = feel.worst_ms.max(took);
            }
        } else if !asleep && pointing && cursor.drawn != Some((cursor.x, cursor.y)) {
            // Only the pointer moved, which is nearly everything a mouse
            // does. What it covered is put back and it is drawn again where it
            // now is -- two hundred pixels, where a repaint would redraw every
            // window, title and shadow under it and blur a whole glass bar.
            let started = nexus_user::uptime();
            move_cursor(screen, &mut cursor);
            let took = nexus_user::uptime().saturating_sub(started);
            feel.frames += 1;
            feel.total_ms += took;
            feel.worst_ms = feel.worst_ms.max(took);
        }
        feel.report(moved);
        // A shown reply promises that this batch has finished reading the
        // shared surface. It must follow repaint, including for Wayland frame
        // callbacks layered on the native display protocol. Hidden/asleep
        // frames are released without reading them so clients can keep running.
        for (index, tile) in tiles.iter_mut().enumerate() {
            if let Some(tile) = tile.as_mut() {
                if tile.resize_ready && !asleep && !tile.minimised {
                    // Where as well as how large: windows place themselves,
                    // so this is how a test driving the pointer from outside
                    // finds a title bar or a corner.
                    nexus_user::log(&alloc::format!(
                        "compositor: resized frame presented for client {index}: {}x{} at {},{}",
                        tile.width,
                        tile.height,
                        tile.x,
                        tile.y
                    ))
                    .ok();
                    tile.resize_ready = false;
                    tile.resized = false;
                }
                if core::mem::take(&mut tile.acknowledge)
                    && nexus_user::send(tile.channel, b"shown", &[]).is_err()
                {
                    stop_listening(set, tile, index);
                }
            }
        }
        if let Some(tile) = shell.as_mut() {
            if core::mem::take(&mut tile.acknowledge)
                && nexus_user::send(tile.channel, b"shown", &[]).is_err()
            {
                nexus_user::unwatch(set, KEY_SHELL).ok();
            }
        }
        if let Some(tile) = wallpaper.as_mut() {
            if core::mem::take(&mut tile.acknowledge)
                && nexus_user::send(tile.channel, b"shown", &[]).is_err()
            {
                nexus_user::unwatch(set, KEY_WALL).ok();
            }
        }
    }

    for tile in tiles
        .iter()
        .flatten()
        .chain(shell.iter())
        .chain(wallpaper.iter())
    {
        nexus_user::close(tile.surface).ok();
        nexus_user::close(tile.channel).ok();
        nexus_user::close(tile.process).ok();
    }
    nexus_user::close(set).ok();

    if composited == 0 {
        failed("compositor: FAILED: no client ever drew anything");
        return;
    }

    // Unless the desktop emptied first and it was said there. Once either way:
    // a summary printed twice is two sets of numbers for one session, and
    // whoever reads the log has to work out which is which.
    if !summarised {
        summarise(screen, composited, batched);
    }
    if moved > 0 {
        nexus_user::log("compositor: moved a pointer of its own across the display").ok();
    }
    if forwarded > 0 {
        nexus_user::log("compositor: routed keys to the client that had focus").ok();
    }
    if commanded > 0 {
        nexus_user::log("compositor: did what the desktop asked of a window").ok();
    }
    if opened > 0 {
        nexus_user::log("compositor: started a program because the desktop asked").ok();
    }
    if painted > 0 {
        nexus_user::log(&alloc::format!(
            "compositor: composited {painted} frames of wallpaper from a program it does not read"
        ))
        .ok();
    }
    nexus_user::log("compositor: the session ended").ok();
}

/// Say what compositing cost, in the only terms that mean anything.
///
/// How many pixels were actually repainted, against how many repainting the
/// whole rectangle every time would have cost. That ratio is the whole case for
/// damage tracking, and a number nobody prints is a number nobody checks.
fn summarise(screen: &Screen, composited: u32, batched: u32) {
    let repaints = REPAINTS.load(core::sync::atomic::Ordering::Relaxed);
    let damaged = DAMAGED.load(core::sync::atomic::Ordering::Relaxed);
    let whole = u64::from(screen.width) * u64::from(screen.height) * repaints.max(1);
    nexus_user::log(&alloc::format!(
        "compositor: {repaints} repaints covered {damaged} pixels of a possible {whole},          {} written",
        clip::written()
    ))
    .ok();
    nexus_user::log(&alloc::format!(
        "compositor: {batched} composites for {composited} things that changed"
    ))
    .ok();
    nexus_user::log("compositor: composited every frame its clients drew").ok();
}

/// Which program a new window is for.
///
/// Not a path, because the caller is the desktop and the desktop must not be
/// able to name a program: a dock that could ask for any executable on the disk
/// would be a dock that can run anything, through a compositor that would hand
/// it the network.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    /// The demonstration client.
    Client,
    /// The browser, which is given the network.
    Browser,
    /// The terminal, which is given the filesystem and a way to start programs.
    Terminal,
    /// The settings window, which is given the settings directory to write.
    Settings,
    /// The package window, which is given both the filesystem and the record of
    /// what is installed.
    Packages,
    /// The picture window, which is given the filesystem to read from.
    Pictures,
    /// The file manager, which is given the disk and the removable drives.
    ///
    /// The widest thing lent to a window that is not a terminal, and worth
    /// naming: it can read and write the store, and read and write anything
    /// plugged in. That is what a file manager *is*, and the alternative is a
    /// file manager that cannot move a file, which is not one.
    Files,
    /// The editor, which is given one directory to read *and write*.
    ///
    /// The only window on this machine lent a directory it may change. Not the
    /// filesystem: a program that can write is a program that can destroy, and
    /// the difference between "it can edit your documents" and "it can edit
    /// anything" is one `open` here.
    Editor,
    /// The agent, which is given the filesystem to read and the machine
    /// snapshot, and nothing that can change anything.
    Assistant,
    /// The launcher, which is given nothing at all.
    ///
    /// It has no spawner, no filesystem and no directory. What it does is ask
    /// this program for one of the things the desktop's own buttons ask for --
    /// so the authority it needs is the authority to *ask*, which every client
    /// already has, and not the authority to start anything.
    Launcher,
    /// The Control Center: the settings directory, to switch Night Shift and
    /// brightness, and the same session requests the command bar may make.
    Control,
    /// A window that says what is on the network.
    ///
    /// Given the network and nothing else. Read, write and transfer on the
    /// service, and not close: a client that could close the network would be
    /// a client that can take it away from the program that lent it.
    Netool,
    /// A solid turning in three dimensions, drawn by the processor.
    ///
    /// A surface and a channel, like every other client. Nothing is lent to it
    /// because there is nothing to lend: this system has no graphics interface
    /// to hand out, and the program's whole claim is that it does not need one.
    Solid,
    /// A local game demo unrelated to a Steam account.
    Game,
    /// The signed-out Steam integration preview.
    Steam,
    /// Task Manager & Resource Monitor.
    TaskMgr,
    /// Calculator & Programmer Tool.
    Calc,
    /// A cube drawn by the host's GPU, lent nothing: the GPU is reached
    /// through the kernel, like the clock.
    Cube,
    /// Device Manager.
    DevMgr,
    /// Synthesizer & Music Studio.
    Music,
    /// Paint & Pixel Art Studio.
    Paint,
    /// Archive & Package Manager.
    Archive,
    /// A program built for Linux, given a surface and a channel like any other
    /// client and nothing else.
    ///
    /// Worth saying what it is *not* given, because the answer is the point: no
    /// filesystem, no network, no spawner. A translated program is a client
    /// here, not a guest with its own rules, and what it can reach is what this
    /// program handed it.
    Linux,
    /// A Wayland compositor for Linux programs. The client for it is not here:
    /// it is started with no window, because its window is a surface inside
    /// this one.
    WaylandServer,
    /// A window whose every pixel is the output of a SPIR-V shader.
    Shader,
}

/// What reading from the keyboard turned out to be.
enum Typed {
    Wm(wm::Action),
    Focus,
    Terminal,
    Settings,
    /// Super+C: the Control Center, opened or closed.
    Control,
    /// Super+Shift+G: paint the screen on the GPU and on the processor, and
    /// say in the log whether they agree.
    CheckPainting,
    /// Nothing a client has to see: a language change, a focus move, a key for
    /// a window that has gone.
    Nothing,
    /// Sent on to whoever has focus.
    Forwarded,
    /// The key that ends the session.
    Leave,
    /// The key that opens the launcher.
    Launch,
    /// The key that opens a window for a program built for Linux.
    Linux,
    /// The keys that start a Wayland compositor and a client for it.
    WaylandServer,
    WaylandClient,
    /// The key that runs a SPIR-V shader into a window.
    Shader,
    /// Open a specific system window by its capability.
    Window(What),
}

/// What reading from the desktop turned out to be.
enum Asked {
    /// Nothing this program has to act on.
    Nothing,
    /// It asked for the session to end.
    Ended,
    /// It drew its strip.
    Drew,
    /// It asked for something and a window changed.
    Changed,
    /// It asked for a program and one was started.
    Opened,
    /// It asked for the machine to stop, and the kernel has been told. The
    /// machine goes shortly; what is left to do here is put something on the
    /// screen that says so and then stop drawing.
    Stopping,
    /// It asked for the screen to go out until somebody touches the machine.
    Sleeping,
}

/// Consume control messages in both the ordinary frame path and exit drain.
fn launcher_request(
    asked: &[u8],
    wanted: &mut Option<Launched>,
    picked: &mut Option<usize>,
) -> bool {
    if asked.len() == 8 && asked.starts_with(b"pick") {
        *picked = Some(read_u32(asked, 4) as usize);
        true
    } else if let Some(what) = launched(asked) {
        nexus_user::log(&alloc::format!(
            "compositor: the launcher asked for {}",
            core::str::from_utf8(&asked[..4]).unwrap_or("<not text>")
        ))
        .ok();
        *wanted = Some(what);
        true
    } else {
        false
    }
}

/// What the launcher asked for, if it asked for anything.
///
/// The same tags the desktop uses, and deliberately the same set: the launcher
/// is a keyboard for a menu that already existed, so there is nothing here the
/// strip does not already offer. `quit`, `halt`, `rest` and `slep` are included
/// because they are on the strip too -- and a launcher that could start any
/// program but not turn the machine off would be a launcher people stopped
/// using for half of what they wanted.
fn launched(asked: &[u8]) -> Option<Launched> {
    if asked.len() < 4 {
        return None;
    }
    Some(match &asked[..4] {
        tag if tag == desk::OPEN => Launched::Window(What::Client),
        tag if tag == desk::BROWSE => Launched::Window(What::Browser),
        tag if tag == desk::TERMINAL => Launched::Window(What::Terminal),
        tag if tag == desk::SETTINGS => Launched::Window(What::Settings),
        tag if tag == desk::PACKAGES => Launched::Window(What::Packages),
        tag if tag == desk::PICTURES => Launched::Window(What::Pictures),
        tag if tag == desk::EDITOR => Launched::Window(What::Editor),
        tag if tag == desk::FILES => Launched::Window(What::Files),
        tag if tag == desk::ASSIST => Launched::Window(What::Assistant),
        tag if tag == desk::UNPACK => Launched::Unpack,
        tag if tag == desk::SOLID => Launched::Window(What::Solid),
        tag if tag == desk::GAME => Launched::Window(What::Game),
        tag if tag == desk::STEAM => Launched::Window(What::Steam),
        tag if tag == desk::TASKMGR => Launched::Window(What::TaskMgr),
        tag if tag == desk::CALC => Launched::Window(What::Calc),
        tag if tag == desk::CUBE => Launched::Window(What::Cube),
        tag if tag == desk::DEVMGR => Launched::Window(What::DevMgr),
        tag if tag == desk::MUSIC => Launched::Window(What::Music),
        tag if tag == desk::PAINT => Launched::Window(What::Paint),
        tag if tag == desk::ARCHIVE => Launched::Window(What::Archive),
        tag if tag == desk::NETOOL => Launched::Window(What::Netool),
        tag if tag == desk::PROBE => Launched::Probe,
        tag if tag == desk::FILEPROBE => Launched::FileProbe,
        tag if tag == desk::QUIT => Launched::Leave,
        tag if tag == desk::HALT => Launched::Halt,
        tag if tag == desk::RESTART => Launched::Restart,
        tag if tag == desk::SLEEP => Launched::Sleep,
        tag if tag == desk::LOCK => Launched::Lock,
        _ => return None,
    })
}

/// One of the things the launcher may ask for.
enum Launched {
    /// Start a window of this kind.
    Window(What),
    /// End the session.
    Leave,
    /// Turn the machine off.
    Halt,
    /// Restart it.
    Restart,
    /// Put the screen out.
    Sleep,
    /// Lock the screen.
    Lock,
    /// Ask the machine which Linux calls it does not have. Not a window: it
    /// asks, writes a list, and ends.
    Probe,
    /// Move a file and check where it went. Not a window either.
    FileProbe,
    /// Unpack what was downloaded. Not a window: it runs, says what it did,
    /// and exits.
    Unpack,
    /// Start a Wayland client. Not a window either, and for a better reason
    /// than the unpacker's: it *has* a window, and the window is not this
    /// program's to give. It is a `wl_surface` in the Wayland compositor next
    /// door, which is itself a window here.
    WaylandClient,
}

/// Ask the kernel to stop the machine. Says whether it was accepted.
///
/// The reply is read. The kernel refuses a shutdown on a machine whose firmware
/// gave it no way to do one -- and the whole reason it refuses rather than
/// accepting and quietly failing is so that this can tell a person.
fn ask_power(off: bool) -> bool {
    let tag = if off { power::OFF } else { power::BOOT };
    let mut request = [0u8; 6];
    request[..4].copy_from_slice(tag);
    request[4..].copy_from_slice(&power::VERSION.to_le_bytes());

    if nexus_user::send(POWER, &request, &[]).is_err() {
        nexus_user::log("compositor: FAILED: the power service could not be asked").ok();
        return false;
    }

    let mut reply = [0u8; 64];
    let mut lent = [Handle(0); 1];
    let Ok(received) = nexus_user::receive(POWER, &mut reply, &mut lent) else {
        nexus_user::log("compositor: FAILED: the power service did not answer").ok();
        return false;
    };
    // Every handle the service sent back is closed, whatever it was. A service
    // that started lending things would otherwise leak them into this program
    // one reply at a time.
    for handle in lent.iter().take(received.handles) {
        nexus_user::close(*handle).ok();
    }

    if reply.get(..4) == Some(power::GOOD) {
        nexus_user::log(if off {
            "compositor: the machine is being turned off"
        } else {
            "compositor: the machine is being restarted"
        })
        .ok();
        return true;
    }

    // The two-byte reason, said rather than swallowed.
    let why = if received.bytes >= 6 {
        u16::from_le_bytes([reply[4], reply[5]])
    } else {
        0
    };
    nexus_user::log(&alloc::format!(
        "compositor: the machine will not stop from software (reason {why})"
    ))
    .ok();
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReportedState {
    states: [u8; CLIENTS],
    workspace: u8,
    layout: u8,
    occupied: u16,
}

/// Tell the desktop which windows exist and what state each is in.
///
/// Sent on every change rather than asked for, because the desktop has no way
/// to ask: it holds one channel and no handle to a window. It is also what
/// keeps the strip honest -- a dock that drew what it last *asked* for would
/// show a window it wanted raised as raised whether or not it was.
fn announce(
    shell: &mut Option<Tile>,
    tiles: &[Option<Tile>; CLIENTS],
    focus: usize,
    last: &mut ReportedState,
) {
    let cur_ws = wm::current_workspace();
    let mut states = [desk::GONE; CLIENTS];
    for (index, tile) in tiles.iter().enumerate() {
        states[index] = match tile {
            Some(tile) => tile.state(index == focus),
            None => desk::GONE,
        };
    }
    // Only when it has changed. Every pointer movement passes through here, and
    // a desktop told the same thing sixty times a second would redraw its strip
    // sixty times a second to show something that did not move -- which is the
    // cost this whole arrangement is supposed to avoid, moved one process along.
    let current_state = ReportedState {
        states,
        workspace: cur_ws,
        layout: wm::layout(cur_ws).byte(),
        occupied: wm::occupied(tiles),
    };
    if current_state == *last {
        return;
    }
    *last = current_state;

    // The palette gets names and slot identifiers, never handles to windows.
    // This list follows process exit/minimise as well as window creation.
    for (launcher_index, launcher) in tiles.iter().enumerate().filter_map(|(index, tile)| {
        tile.as_ref()
            .filter(|tile| tile.live && tile.title == "Command bar")
            .map(|tile| (index, tile))
    }) {
        nexus_user::send(launcher.channel, b"wclr", &[]).ok();
        for (index, tile) in tiles.iter().enumerate().filter_map(|(index, tile)| {
            tile.as_ref()
                .filter(|tile| tile.live)
                .map(|tile| (index, tile))
        }) {
            if index == launcher_index {
                continue;
            }
            let mut message = [0u8; 41];
            message[..4].copy_from_slice(b"wrow");
            message[4..8].copy_from_slice(&(index as u32).to_le_bytes());
            message[8] = u8::from(tile.minimised);
            let name = tile.title.as_bytes();
            let length = name.len().min(32);
            message[9..9 + length].copy_from_slice(&name[..length]);
            nexus_user::send(launcher.channel, &message[..9 + length], &[]).ok();
        }
    }

    let Some(shell) = shell else { return };
    // The window states, then the desk on screen, its layout, and one bit per
    // desk that has a window on it -- what the top bar's desk dots show.
    let mut message = [0u8; desk::WINDOWS.len() + CLIENTS + 4];
    message[..desk::WINDOWS.len()].copy_from_slice(desk::WINDOWS);
    message[desk::WINDOWS.len()..desk::WINDOWS.len() + CLIENTS].copy_from_slice(&states);
    let tail = desk::WINDOWS.len() + CLIENTS;
    message[tail] = cur_ws;
    message[tail + 1] = current_state.layout;
    message[tail + 2..tail + 4].copy_from_slice(&current_state.occupied.to_le_bytes());
    // A failure means the desktop has gone, which its process key will say.
    nexus_user::send(shell.channel, &message, &[]).ok();
}

/// Read whatever the desktop said, and do it.
///
/// This is the one place a program other than this one decides what happens to
/// a window. It is deliberately narrow: three commands, each naming a slot this
/// program already has, and every one of them checked here. The desktop cannot
/// name a window that does not exist, cannot reach one it was not told about,
/// and cannot ask for anything but these three things.
fn read_shell(
    screen: &Screen,
    set: Handle,
    tiles: &mut [Option<Tile>; CLIENTS],
    shell: &mut Option<Tile>,
    focus: &mut usize,
    order: &mut [usize; CLIENTS],
) -> Option<Asked> {
    let Some(desktop) = shell else {
        return Some(Asked::Nothing);
    };

    let mut message = [0u8; 32];
    let mut none = [Handle(0); 1];
    let Ok(received) = nexus_user::receive(desktop.channel, &mut message, &mut none) else {
        nexus_user::unwatch(set, KEY_SHELL).ok();
        return Some(Asked::Nothing);
    };
    let message = &message[..received.bytes];

    if message == b"damaged" {
        desktop.frames += 1;
        desktop.acknowledge = true;
        desktop.note_damage(message);
        return Some(Asked::Drew);
    }

    // The desktop clicked the input-script indicator: cycle the machine-wide
    // script and broadcast it to every client, including the strip itself.
    if message.starts_with(desk::IME) {
        let script = IME_SCRIPT
            .try_update(
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
                |script| Some((script + 1) % 3),
            )
            .unwrap();
        let next = (script + 1) % 3;
        let mut forward = [0u8; desk::IME.len() + 4];
        forward[..desk::IME.len()].copy_from_slice(desk::IME);
        forward[desk::IME.len()..].copy_from_slice(&next.to_le_bytes());
        for tile in tiles.iter().flatten() {
            nexus_user::send(tile.channel, &forward, &[]).ok();
        }
        nexus_user::send(desktop.channel, &forward, &[]).ok();
        nexus_user::log(&alloc::format!(
            "compositor: input script is now {}",
            match next {
                0 => "A",
                1 => "あ",
                2 => "ア",
                _ => "?",
            }
        ))
        .ok();
        return Some(Asked::Nothing);
    }

    if message == desk::OPEN {
        return open_window(screen, set, tiles, focus, order, What::Client);
    }

    if message == desk::BROWSE {
        return open_window(screen, set, tiles, focus, order, What::Browser);
    }

    if message == desk::TERMINAL {
        return open_window(screen, set, tiles, focus, order, What::Terminal);
    }

    if message == desk::SETTINGS {
        return open_window(screen, set, tiles, focus, order, What::Settings);
    }

    if message == desk::CONTROL {
        if dismiss_control(tiles) {
            return Some(Asked::Nothing);
        }
        return open_window(screen, set, tiles, focus, order, What::Control);
    }

    if message == desk::PACKAGES {
        return open_window(screen, set, tiles, focus, order, What::Packages);
    }

    if message == desk::EDITOR {
        return open_window(screen, set, tiles, focus, order, What::Editor);
    }

    if message == desk::FILES {
        return open_window(screen, set, tiles, focus, order, What::Files);
    }

    if message == desk::PICTURES {
        return open_window(screen, set, tiles, focus, order, What::Pictures);
    }

    if message == desk::ASSIST {
        return open_window(screen, set, tiles, focus, order, What::Assistant);
    }

    if message == desk::CALC {
        return open_window(screen, set, tiles, focus, order, What::Calc);
    }
    if message == desk::CUBE {
        return open_window(screen, set, tiles, focus, order, What::Cube);
    }
    if message == desk::NETOOL {
        return open_window(screen, set, tiles, focus, order, What::Netool);
    }
    if message == desk::STEAM {
        return open_window(screen, set, tiles, focus, order, What::Steam);
    }
    if message == desk::TASKMGR {
        return open_window(screen, set, tiles, focus, order, What::TaskMgr);
    }
    if message == desk::MUSIC {
        return open_window(screen, set, tiles, focus, order, What::Music);
    }
    if message == desk::PAINT {
        return open_window(screen, set, tiles, focus, order, What::Paint);
    }
    if message == desk::ARCHIVE {
        return open_window(screen, set, tiles, focus, order, What::Archive);
    }
    if message == desk::DEVMGR {
        return open_window(screen, set, tiles, focus, order, What::DevMgr);
    }

    if message == desk::QUIT {
        nexus_user::log("compositor: the desktop asked to end the session").ok();
        return Some(Asked::Ended);
    }

    if message == desk::HALT || message == desk::RESTART {
        let off = message == desk::HALT;
        return Some(if ask_power(off) {
            Asked::Stopping
        } else {
            // The kernel refused, or the channel has gone. Nothing happens and
            // the log says what. A desktop that showed "shutting down" over a
            // machine that was not would be lying to the person looking at it.
            Asked::Nothing
        });
    }

    if message == desk::SLEEP {
        nexus_user::log("compositor: the desktop asked for the screen to go out").ok();
        return Some(Asked::Sleeping);
    }

    // A desk dot in the top bar: go to that desk.
    if message.len() >= 8 && message.starts_with(desk::DESK) {
        let target = read_u32(message, 4);
        if target >= u32::from(wm::DESKS) {
            return Some(Asked::Nothing);
        }
        wm::apply(
            wm::Action::SwitchWorkspace(target as u8),
            screen,
            tiles,
            focus,
            order,
        );
        return Some(Asked::Changed);
    }

    if message.starts_with(desk::CYCLE_WORKSPACE) {
        let cur = wm::current_workspace();
        let next = (cur + 1) % wm::DESKS;
        wm::apply(
            wm::Action::SwitchWorkspace(next),
            screen,
            tiles,
            focus,
            order,
        );
        return Some(Asked::Changed);
    }

    if message.len() >= 8 && (message.starts_with(desk::SHOW) || message.starts_with(desk::HIDE)) {
        let slot = read_u32(message, 4) as usize;
        let show = message.starts_with(desk::SHOW);
        // Checked rather than trusted. The desktop is a program like any other,
        // and one that named a slot out of range would be indexing this
        // program's array from outside it.
        let Some(Some(tile)) = tiles.get_mut(slot) else {
            return Some(Asked::Nothing);
        };
        if !tile.live {
            return Some(Asked::Nothing);
        }
        tile.minimised = !show;
        if show {
            wm::set_workspace(tile.workspace);
            raise(order, slot);
            *focus = slot;
            nexus_user::log("compositor: brought a window back because the desktop asked").ok();
        } else {
            nexus_user::log("compositor: put a window away because the desktop asked").ok();
        }
        return Some(Asked::Changed);
    }

    Some(Asked::Nothing)
}

/// Start a program into an empty slot, because the desktop asked.
///
/// A slot whose client has ended is not reused: its surface is still mapped
/// where the new one would go, and unmapping it to make room is work with
/// nothing behind it while there are slots that were never used at all.
fn open_window(
    screen: &Screen,
    set: Handle,
    tiles: &mut [Option<Tile>; CLIENTS],
    focus: &mut usize,
    order: &mut [usize; CLIENTS],
    what: What,
) -> Option<Asked> {
    // A slot nothing has ever used, or failing that the one that has been
    // dead longest.
    //
    // A window that ends keeps its slot, on purpose: its tab stays drawn,
    // because a gap where a tab was is a strip that reshuffles under the
    // pointer. But *only* looking for an unused slot made the window limit a
    // limit on how many windows a session could ever open rather than on how
    // many it could have at once, and then nothing would start. Found
    // by the launcher, which is the fifth window somebody opens on a machine
    // that boots with three.
    let slot = match tiles.iter().position(Option::is_none) {
        Some(slot) => slot,
        None => {
            let Some(slot) = tiles
                .iter()
                .position(|tile| matches!(tile, Some(tile) if !tile.live))
            else {
                nexus_user::log(
                    "compositor: something asked for a window and every slot is in use",
                )
                .ok();
                return Some(Asked::Nothing);
            };
            // Its handles go back before the slot is taken. A dead tile still
            // holds a channel, a process and a page of shared memory, and a
            // compositor that reused the slot without closing them would leak
            // three handles per window for the life of the session.
            if let Some(dead) = tiles[slot].take() {
                nexus_user::memory_unmap(dead.surface, dead.mapped_at).ok();
                nexus_user::close(dead.surface).ok();
                nexus_user::close(dead.process).ok();
                nexus_user::close(dead.channel).ok();
                nexus_user::unwatch(set, channel_key(slot)).ok();
                nexus_user::unwatch(set, process_key(slot)).ok();
                nexus_user::log("compositor: reused the slot of a window that had ended").ok();
            }
            slot
        }
    };

    // Offset from the ones before it, so a new window is visibly a new window
    // and not one exactly covering another.
    let step = slot as u32 * 12;
    let mut x = screen.x + GAP + step;
    let mut y = screen.y + GAP + step;
    let mut width = (screen.width / 2).min(screen.width.saturating_sub(step + GAP * 2));
    let mut height =
        (screen.usable_height() / 2).min(screen.usable_height().saturating_sub(step + GAP * 2));
    if matches!(&what, What::Settings) {
        // Settings is a dense, frequently used control surface. Give it room
        // for readable type and a real navigation rail instead of the generic
        // half-screen utility-window size.
        width = (screen.width.saturating_mul(3) / 5).min(screen.width.saturating_sub(GAP * 2));
        height = (screen.usable_height().saturating_mul(3) / 5)
            .min(screen.usable_height().saturating_sub(GAP * 2));
        x = screen.x + screen.width.saturating_sub(width) / 2;
        y = screen.y + screen.usable_height().saturating_sub(height) / 2;
    }
    if width < MIN_SIZE || height < MIN_SIZE {
        return Some(Asked::Nothing);
    }
    if width < MIN_SIZE || height < MIN_SIZE {
        return Some(Asked::Nothing);
    }

    // Reported by `start_client` if it fails; a compositor that stopped because
    // a program would not start would be a compositor a missing file could take
    // the screen away with.
    let tile = match what {
        What::Client => start_client(
            slot,
            screen.x + GAP + step,
            screen.y + GAP + step,
            width,
            height,
        )?,
        What::Netool => {
            let Ok(theirs) = nexus_user::duplicate(
                NETWORK,
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
            ) else {
                failed("compositor: FAILED: could not lend the network to the network tool");
                return Some(Asked::Nothing);
            };
            start_program(
                NETOOL,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[theirs],
            )?
        }
        // The same call as an ordinary client, and that is the point: a
        // renderer that needed anything more from the compositor would be a
        // renderer with a graphics stack underneath it, and there is none.
        What::Solid => start_program(
            SOLID,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::Game => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let sound = nexus_user::duplicate(SOUND, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(s) = sound {
                lent.push(s);
            }
            start_program(
                GAME,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        What::Steam => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let sound = nexus_user::duplicate(SOUND, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(s) = sound {
                lent.push(s);
            }
            start_program(
                STEAM,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        What::TaskMgr => {
            let lending = nexus_user::rights::READ | nexus_user::rights::TRANSFER;
            let machine = nexus_user::duplicate(MACHINE, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(m) = machine {
                lent.push(m);
            }
            start_program(
                TASKMGR,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        What::Calc => start_program(
            CALC,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::Cube => start_program(
            CUBE,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::DevMgr => start_program(
            DEVMGR,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::Music => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let sound = nexus_user::duplicate(SOUND, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(s) = sound {
                lent.push(s);
            }
            start_program(
                MUSIC,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        What::Paint => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let files = nexus_user::duplicate(FILESYSTEM, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(f) = files {
                lent.push(f);
            }
            start_program(
                PAINT,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        What::Archive => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let files = nexus_user::duplicate(FILESYSTEM, lending).ok();
            let mut lent = alloc::vec![];
            if let Some(f) = files {
                lent.push(f);
            }
            start_program(
                ARCHIVE,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &lent,
            )?
        }
        // A window for a program built for Linux. The same call as every other
        // client and the same endowments -- one surface, one channel -- which
        // is what makes the claim worth anything: if this needed a different
        // path through the compositor, the compatibility layer would be a
        // second kind of client rather than a translation.
        What::Linux => start_program(
            LINUX_WINDOW,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::Shader => start_program(
            SHADER_WINDOW,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::WaylandServer => start_program(
            WAYLAND_SERVER,
            Placement {
                index: slot,
                x: screen.x + GAP + step,
                y: screen.y + GAP + step,
                width,
                height,
            },
            0,
            &[],
        )?,
        What::Browser => {
            // The network goes with the surface, in the same message. Read and
            // write and transfer, because it has to ask and be answered and be
            // given the handle at all -- and not close, so that a browser
            // cannot take the network away from the program that lent it.
            let Ok(theirs) = nexus_user::duplicate(
                NETWORK,
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
            ) else {
                failed("compositor: FAILED: could not lend the network to a browser");
                return Some(Asked::Nothing);
            };
            // And the root certificate store, which is what makes `https://`
            // mean anything. The *file*, opened here, and not the directory it
            // is in and certainly not the disk: a browser is the program on
            // this machine most likely to be handed something hostile, and the
            // whole of what it can reach on the store should be the one file it
            // needs to check a certificate with.
            //
            // Read only, so it cannot rewrite the list of authorities its own
            // security rests on. A browser that could edit its root store is a
            // browser one bug away from trusting anybody.
            let roots = open_roots();
            if roots.is_none() {
                // Not fatal. The browser starts, `http://` works, and `https://`
                // says there is no root store rather than pretending.
                nexus_user::log(
                    "compositor: no root certificate store; this browser cannot verify https",
                )
                .ok();
            }
            // And somewhere to save what it fetched. A folder of its own,
            // because a browser is the program most likely to be handed
            // somebody else's bytes under somebody else's name, and the place
            // it puts them should be one where an unexpected file is not
            // alarming. Not fatal either: a browser without it says it cannot
            // save rather than failing to start.
            let downloads = open_downloads().ok();
            if downloads.is_none() {
                nexus_user::log("compositor: no downloads folder; this browser cannot save").ok();
            }

            // Which of the two optional handles are actually here, said in the
            // message rather than left to be counted. Counting is what breaks:
            // a machine with no root store but a downloads folder would hand
            // the folder over in the slot where the browser expects
            // certificates, and the browser would try to verify a connection
            // against a directory.
            let mut lent = alloc::vec::Vec::with_capacity(3);
            lent.push(theirs);
            if let Some(roots) = roots {
                lent.push(roots);
            }
            if let Some(downloads) = downloads {
                lent.push(downloads);
            }
            let carrying = u32::from(roots.is_some()) | (u32::from(downloads.is_some()) << 1);

            start_program(
                BROWSER,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                carrying,
                &lent,
            )?
        }
        What::Terminal => {
            // The filesystem and a way to start programs. Read, write and
            // transfer on the first; not close, so a terminal cannot take the
            // disk away from the program that lent it.
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            // And the network, because a shell is where network tools live on
            // every system anybody has used. It is the widest thing a terminal
            // is given and it is worth naming: a shell with the disk, the
            // spawner and the network can do most of what this machine can do,
            // which is what a shell is for -- and it is still a decision made
            // here, by the program that holds those handles, rather than
            // something the terminal could have helped itself to.
            let (Ok(files), Ok(spawner), Ok(sound), Ok(machine), Ok(network), Ok(removable)) = (
                nexus_user::duplicate(FILESYSTEM, lending),
                nexus_user::duplicate(SPAWNER, lending),
                nexus_user::duplicate(SOUND, lending),
                nexus_user::duplicate(MACHINE, lending),
                nexus_user::duplicate(NETWORK, lending),
                // And removable drives, because a shell is where somebody looks
                // at what is on a stick. Last in the list so that adding it does
                // not move the numbers of the handles before it.
                nexus_user::duplicate(REMOVABLE, lending),
            ) else {
                failed("compositor: FAILED: could not lend a terminal what it needs");
                return Some(Asked::Nothing);
            };
            start_program(
                TERMINAL,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[files, spawner, sound, machine, network, removable],
            )?
        }
        What::Settings => {
            // The settings directory, and this time with write on it. The
            // wizard is the only other program that gets it that way, and for
            // the same reason: changing the machine is what it is for. Not
            // close, so that a settings window cannot take the directory away
            // from the compositor that lent it.
            let Ok(theirs) = nexus_user::duplicate(
                SETTINGS,
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
            ) else {
                failed("compositor: FAILED: could not lend the settings to a settings window");
                return Some(Asked::Nothing);
            };
            start_program(
                SETTINGS_WINDOW,
                Placement {
                    index: slot,
                    x,
                    y,
                    width,
                    height,
                },
                0,
                &[theirs],
            )?
        }
        What::Packages => {
            // The filesystem, because installing writes files, and the settings
            // directory, because the record of what is installed lives there
            // and an install that did not update it would be an install the
            // updater would do again. Two handles and no spawner: this window
            // installs software and cannot start any.
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let (Ok(files), Ok(record)) = (
                nexus_user::duplicate(FILESYSTEM, lending),
                nexus_user::duplicate(SETTINGS, lending),
            ) else {
                failed("compositor: FAILED: could not lend a package window what it needs");
                return Some(Asked::Nothing);
            };
            start_program(
                STORE,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[files, record],
            )?
        }
        What::Files => {
            let lending =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let (Ok(files), Ok(drives)) = (
                nexus_user::duplicate(FILESYSTEM, lending),
                nexus_user::duplicate(REMOVABLE, lending),
            ) else {
                failed("compositor: FAILED: could not lend a file manager what it needs");
                return Some(Asked::Nothing);
            };
            start_program(
                FILES,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[files, drives],
            )?
        }
        What::Editor => {
            // One directory, opened here, read and write. The viewer above is
            // lent the filesystem read-only because a picture viewer that could
            // write could delete a photograph; an editor has to write, so what
            // it is lent is narrowed the other way -- to a single directory
            // rather than to a single right.
            let Ok(documents) = open_documents() else {
                failed("compositor: FAILED: could not make a folder for the editor");
                return Some(Asked::Nothing);
            };
            start_program(
                EDITOR,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[documents],
            )?
        }
        What::Pictures => {
            // The filesystem, and read-only: a picture viewer that could write
            // is a picture viewer that can delete a photograph. Transfer as
            // well, because that is the right a handle needs to cross a channel
            // at all.
            let Ok(files) = nexus_user::duplicate(
                FILESYSTEM,
                nexus_user::rights::READ | nexus_user::rights::TRANSFER,
            ) else {
                failed("compositor: FAILED: could not lend the disk to a picture window");
                return Some(Asked::Nothing);
            };
            start_program(
                VIEWER,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                &[files],
            )?
        }
        What::Assistant => {
            // The narrowest set anything here is given, and deliberately so.
            // An agent decides for itself what to do, which is what makes it an
            // agent and what makes the question "what can it do to my machine"
            // worth answering exactly: it can read files in the directory it
            // was handed, and it can ask how busy the machine is.
            //
            // Not write. Not the spawner. Not the network. Everything else it
            // might be asked to do is refused by name, with the permission it
            // would have needed, which is more useful than being unable to ask.
            let reading = nexus_user::rights::READ | nexus_user::rights::TRANSFER;
            let talking =
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER;
            let (Ok(files), Ok(machine), Ok(network)) = (
                nexus_user::duplicate(FILESYSTEM, reading),
                nexus_user::duplicate(MACHINE, talking),
                nexus_user::duplicate(NETWORK, talking),
            ) else {
                failed("compositor: FAILED: could not lend the agent what it may have");
                return Some(Asked::Nothing);
            };
            let roots = open_roots();
            let mut lent = alloc::vec::Vec::new();
            lent.push(files);
            lent.push(machine);
            lent.push(network);
            if let Some(r) = roots {
                lent.push(r);
            } else {
                lent.push(nexus_user::Handle(0));
            }
            let Some(ai_channel) = start_service(b"BIN/AI.ELF") else {
                failed("compositor: FAILED: could not start the AI service");
                return Some(Asked::Nothing);
            };
            lent.push(ai_channel);
            let Some(gemini_channel) = start_service(b"BIN/GEMINI.ELF") else {
                failed("compositor: FAILED: could not start the Gemini agent");
                return Some(Asked::Nothing);
            };
            lent.push(gemini_channel);
            let lent_slice = lent.leak();
            start_program(
                ASSISTANT,
                Placement {
                    index: slot,
                    x: screen.x + GAP + step,
                    y: screen.y + GAP + step,
                    width,
                    height,
                },
                0,
                lent_slice,
            )?
        }
        What::Control => {
            // The settings directory, read and write, as the settings window
            // has it: Night Shift and brightness are lines in that file.
            let Ok(theirs) = nexus_user::duplicate(
                SETTINGS,
                nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
            ) else {
                failed("compositor: FAILED: could not lend the settings to the Control Center");
                return Some(Asked::Nothing);
            };
            // Under the right-hand end of the top bar, where a person looks
            // for it, and a fixed size: it is a panel, not a document.
            let wide = 380u32.min(screen.width.saturating_sub(GAP * 2));
            let tall = 452u32.min(screen.usable_height().saturating_sub(GAP * 2));
            start_program(
                CONTROL,
                Placement {
                    index: slot,
                    x: screen.x + screen.width.saturating_sub(wide + 12),
                    y: screen.y + wm::TOP_RESERVED + 4,
                    width: wide,
                    height: tall,
                },
                0,
                &[theirs],
            )?
        }
        What::Launcher => {
            // Nothing lent. Not a narrow set -- none.
            //
            // And placed in the middle rather than offset like the others: a
            // launcher is a thing somebody is looking straight at for two
            // seconds, and having it appear wherever the next free slot happens
            // to put it would mean hunting for it every time.
            let wide = 620u32.clamp(MIN_SIZE, screen.width.saturating_sub(GAP * 2));
            let tall = 360u32.clamp(MIN_SIZE, screen.usable_height().saturating_sub(GAP * 2));
            start_program(
                LAUNCHER,
                Placement {
                    index: slot,
                    x: screen.x + (screen.width.saturating_sub(wide)) / 2,
                    y: screen.y + (screen.usable_height().saturating_sub(tall)) / 3,
                    width: wide,
                    height: tall,
                },
                0,
                &[],
            )?
        }
    };
    if nexus_user::watch(set, tile.channel, channel_key(slot)).is_err()
        || nexus_user::watch(set, tile.process, process_key(slot)).is_err()
    {
        failed("compositor: FAILED: could not watch a window it had just started");
        return None;
    }
    tiles[slot] = Some(tile);
    raise(order, slot);
    *focus = slot;
    // Windows place themselves: the desk's layout makes room for this one.
    wm::settle(screen, tiles, *focus, order);
    nexus_user::log(&alloc::format!(
        "{} in slot {slot}, {width}x{height}",
        match what {
            What::Client => "compositor: started a window because someone pressed the desktop",
            What::Browser => "compositor: started a browser, and lent it the network",
            What::Terminal => {
                "compositor: started a terminal, and lent it the filesystem and the network"
            }
            What::Settings => "compositor: started the settings, and lent them the settings",
            What::Packages => "compositor: started the packages, and lent them the disk",
            What::Pictures => "compositor: started a picture window, and lent it the disk to read",
            What::Editor => "compositor: started an editor, and lent it the documents folder",
            What::Files => {
                "compositor: started a file manager, and lent it the disk and the drives"
            }
            What::Solid => {
                "compositor: started the three-dimensional drawing, and gave it a surface"
            }
            What::Game => {
                "compositor: started the local game demo"
            }
            What::Steam => {
                "compositor: started the Steam integration preview"
            }
            What::TaskMgr => {
                "compositor: started the task manager and performance monitor"
            }
            What::Calc => {
                "compositor: started the graphical calculator"
            }
            What::Cube => {
                "compositor: started the GPU cube, which draws through virgl into its own surface"
            }
            What::DevMgr => {
                "compositor: started the hardware device manager"
            }
            What::Music => {
                "compositor: started the synthesizer and music studio"
            }
            What::Paint => {
                "compositor: started the paint and pixel art studio"
            }
            What::Archive => {
                "compositor: started the archive and package manager"
            }
            What::Netool => {
                "compositor: started the network tool, and lent it the network and nothing else"
            }
            What::Linux => {
                "compositor: started a program built for Linux, and gave it a surface"
            }
            What::WaylandServer => {
                "compositor: started a Wayland compositor for Linux programs"
            }
            What::Shader => {
                "compositor: started a program that fills its window with a SPIR-V shader"
            }
            What::Assistant => {
                "compositor: started the agent, and lent it the disk to read and nothing to write"
            }
            What::Launcher => "compositor: started the launcher, and lent it nothing at all",
            What::Control => "compositor: opened the Control Center, and lent it the settings",
        }
    ))
    .ok();
    Some(Asked::Opened)
}

/// Read whatever the keyboard sent and decide who it is for.
///
/// Tab moves the focus and is not passed on, which is the first piece of policy
/// this program owns rather than the kernel: the kernel knows a key was pressed
/// and has no idea what a window is. Everything else goes to the focused
/// client, and to nobody else -- a compositor that sent every key to every
/// client would be broadcasting, not routing, and that is how what someone
/// types into one window ends up in another.
///
/// Returns how many keys were passed on, or `None` if something went wrong
/// badly enough to stop.
fn read_key(
    set: Handle,
    tiles: &mut [Option<Tile>; CLIENTS],
    shell: &mut Option<Tile>,
    focus: &mut usize,
) -> Option<Typed> {
    let mut message = [0u8; 32];
    let mut none = [Handle(0); 1];
    let Ok(received) = nexus_user::receive(KEYS, &mut message, &mut none) else {
        // The kernel has stopped sending. Not a failure: it means there is no
        // keyboard any more, and there is still a screen to composite.
        nexus_user::unwatch(set, KEY_KEYBOARD).ok();
        return Some(Typed::Nothing);
    };
    if received.bytes < key::SIZE {
        failed("compositor: FAILED: a key arrived in the wrong shape");
        return None;
    }

    // Super chords are desktop actions; ordinary typed text stays private to
    // the focused client.
    if message[0] == key::SUPER {
        let chord = read_u32(&message, 1);
        if let Some(action) = wm::chord(chord) {
            return Some(Typed::Wm(action));
        }
        match chord & 0xffff {
            0x20 => {
                nexus_user::log("compositor: Super+Space opens the command bar").ok();
                return Some(Typed::Launch);
            }
            0x100 => {
                // Super+Enter makes the focused window the main one. With no
                // window to promote it is the quickest way to a terminal.
                if wm::can_make_main(tiles, *focus) {
                    nexus_user::log("compositor: Super+Enter makes the focused window main").ok();
                    return Some(Typed::Wm(wm::Action::MakeMain));
                }
                nexus_user::log("compositor: Super+Enter opens a terminal").ok();
                return Some(Typed::Terminal);
            }
            0x63 => {
                nexus_user::log("compositor: Super+C toggles the Control Center").ok();
                return Some(Typed::Control);
            }
            // Super+comma: the full Settings, for what the Control Center
            // does not hold.
            0x2c => return Some(Typed::Settings),
            0x72 => return Some(Typed::Launch),
            0x65 => return Some(Typed::Window(What::Files)),
            0x62 => return Some(Typed::Window(What::Browser)),
            0x74 => {
                nexus_user::log("compositor: Super+T opens a terminal").ok();
                return Some(Typed::Terminal);
            }
            0x61 => return Some(Typed::Window(What::Assistant)),
            0x6d => return Some(Typed::Window(What::Music)),
            0x70 => return Some(Typed::Window(What::Paint)),
            0x73 => return Some(Typed::Window(What::Steam)),
            0x78 => return Some(Typed::Window(What::TaskMgr)),
            0x6b => return Some(Typed::Window(What::Calc)),
            0x67 if chord & 0x10000 != 0 => return Some(Typed::CheckPainting),
            0x71 if chord & 0x10000 != 0 => {
                if let Some(tile) = tiles
                    .get(*focus)
                    .and_then(Option::as_ref)
                    .filter(|tile| tile.live && !tile.minimised)
                {
                    nexus_user::send(tile.channel, b"close", &[]).ok();
                    nexus_user::log("compositor: Super+Shift+Q requested closing").ok();
                }
                return Some(Typed::Nothing);
            }
            0x110..=0x113 => {
                let cur_ws = wm::current_workspace();
                let backwards = matches!(chord & 0xffff, 0x110 | 0x112);
                for step in 1..=CLIENTS {
                    let candidate = if backwards {
                        (*focus + CLIENTS - step) % CLIENTS
                    } else {
                        (*focus + step) % CLIENTS
                    };
                    if matches!(tiles.get(candidate), Some(Some(tile)) if tile.live && !tile.minimised && tile.workspace == cur_ws)
                    {
                        *focus = candidate;
                        nexus_user::log("compositor: Super+arrow moved focus").ok();
                        return Some(Typed::Focus);
                    }
                }
                return Some(Typed::Nothing);
            }
            _ => return Some(Typed::Nothing),
        }
    }
    // Not a key: the kernel saying which interface language is now selected.
    // Every client that draws translated text switches with it, so a language
    // chosen in settings or with F1 changes the whole screen at once instead of
    // leaving half of it in the old language.
    if message[0] == key::LANGUAGE {
        remember_language(&message[..key::SIZE]);
        let index = u32::from_le_bytes([message[1], message[2], message[3], message[4]]);
        let mut forward = [0u8; desk::LANGUAGE.len() + 4];
        forward[..desk::LANGUAGE.len()].copy_from_slice(desk::LANGUAGE);
        forward[desk::LANGUAGE.len()..].copy_from_slice(&index.to_le_bytes());
        for tile in tiles.iter().flatten() {
            nexus_user::send(tile.channel, &forward, &[]).ok();
        }
        if let Some(shell) = shell {
            nexus_user::send(shell.channel, &forward, &[]).ok();
        }
        return Some(Typed::Nothing);
    }

    // Not a key: the text face is now this. Every client that draws text
    // switches with it, so a face chosen in settings changes the whole screen
    // at once instead of leaving half of it in the old face.
    if message[0] == key::FONT {
        remember_font(&message[..key::SIZE]);
        let face = u32::from_le_bytes([message[1], message[2], message[3], message[4]]);
        let mut forward = [0u8; desk::FONT.len() + 4];
        forward[..desk::FONT.len()].copy_from_slice(desk::FONT);
        forward[desk::FONT.len()..].copy_from_slice(&face.to_le_bytes());
        for tile in tiles.iter().flatten() {
            nexus_user::send(tile.channel, &forward, &[]).ok();
        }
        if let Some(shell) = shell {
            nexus_user::send(shell.channel, &forward, &[]).ok();
        }
        return Some(Typed::Nothing);
    }

    // F2 toggles the input script: Direct → Hiragana → Katakana → Direct.
    // The compositor owns the one machine-wide script: cycling it here means
    // every typing window and the strip's indicator agree, and no client
    // cycles its own copy behind the others' backs.
    if message[0] == key::FUNCTION && read_u32(&message, 1) == 2 {
        let script = IME_SCRIPT
            .try_update(
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
                |script| Some((script + 1) % 3),
            )
            .unwrap();
        let next = (script + 1) % 3;
        let mut forward = [0u8; desk::IME.len() + 4];
        forward[..desk::IME.len()].copy_from_slice(desk::IME);
        forward[desk::IME.len()..].copy_from_slice(&next.to_le_bytes());
        for tile in tiles.iter().flatten() {
            nexus_user::send(tile.channel, &forward, &[]).ok();
        }
        if let Some(shell) = shell {
            nexus_user::send(shell.channel, &forward, &[]).ok();
        }
        nexus_user::log(&alloc::format!(
            "compositor: input script is now {}",
            match next {
                0 => "A",
                1 => "あ",
                2 => "ア",
                _ => "?",
            }
        ))
        .ok();
        return Some(Typed::Nothing);
    }

    // The way out from a keyboard.
    //
    // A machine with no pointer still has to be able to finish, and a session
    // that could only be ended by clicking is a session somebody with a broken
    // mouse cannot leave. Not forwarded to whoever has focus: it is addressed
    // to the session, and a client that saw it would be a client that could be
    // confused into thinking it was typed at it.
    if message[0] == key::FUNCTION && read_u32(&message, 1) == LEAVE_KEY {
        nexus_user::log("compositor: somebody asked to end the session").ok();
        return Some(Typed::Leave);
    }

    // Not forwarded either, and for the same reason: it is addressed to the
    // session rather than to whatever happens to have focus. A window that saw
    // it would be a window that could be confused into thinking F3 was typed
    // at it.
    if message[0] == key::FUNCTION && read_u32(&message, 1) == LAUNCH_KEY {
        nexus_user::log("compositor: somebody asked for the launcher").ok();
        return Some(Typed::Launch);
    }

    // And the same for the Linux window, for the same reason: it is addressed
    // to the session rather than to whatever has focus.
    if message[0] == key::FUNCTION && read_u32(&message, 1) == LINUX_KEY {
        nexus_user::log("compositor: somebody asked for a window for a Linux program").ok();
        return Some(Typed::Linux);
    }

    if message[0] == key::FUNCTION && read_u32(&message, 1) == WAYLAND_SERVER_KEY {
        nexus_user::log("compositor: somebody asked for a Wayland compositor").ok();
        return Some(Typed::WaylandServer);
    }
    if message[0] == key::FUNCTION && read_u32(&message, 1) == WAYLAND_CLIENT_KEY {
        nexus_user::log("compositor: somebody asked for a Wayland client").ok();
        return Some(Typed::WaylandClient);
    }
    if message[0] == key::FUNCTION && read_u32(&message, 1) == SHADER_KEY {
        nexus_user::log("compositor: somebody asked for a window drawn by a shader").ok();
        return Some(Typed::Shader);
    }

    if message[0] == key::TAB {
        // Round-robin over the clients that are still alive on the current workspace.
        let cur_ws = wm::current_workspace();
        for step in 1..=CLIENTS {
            let candidate = (*focus + step) % CLIENTS;
            if matches!(tiles.get(candidate), Some(Some(tile)) if tile.live && !tile.minimised && tile.workspace == cur_ws)
            {
                *focus = candidate;
                break;
            }
        }
        nexus_user::log(if *focus == 0 {
            "compositor: focus moved to the first client"
        } else {
            "compositor: focus moved to the second client"
        })
        .ok();
        // The caller repaints; the ring follows the focus rather than waiting
        // for a client to draw.
        return Some(Typed::Nothing);
    }

    let Some(Some(tile)) = tiles.get_mut(*focus) else {
        return Some(Typed::Nothing);
    };
    if !tile.live {
        return Some(Typed::Nothing);
    }
    if nexus_user::send(tile.channel, &message[..key::SIZE], &[]).is_err() {
        // It has gone. Ordinary, and the process key will say so.
        return Some(Typed::Nothing);
    }
    tile.keys += 1;
    Some(Typed::Forwarded)
}

/// Read whatever the mouse sent, and act on it.
///
/// Movement is relative and arrives with no idea of where anything is. Turning
/// it into a position is this program's job, because a position only means
/// something against a screen and a set of windows -- and the kernel has
/// neither.
///
/// A press in a window raises it and gives it focus; a press in its *title bar*
/// also picks it up. Both are policy this program owns: the kernel knows a
/// button went down and has no idea what it went down on.
///
/// Returns what changed on screen, or `None` to stop. The pointer's own
/// rectangle is not included: the pointer is put back and drawn again on its
/// own, without repainting the scene, whenever it is the only thing that
/// moved.
///
/// Everything queued is taken, not one movement. A mouse reports a hundred
/// times a second or more, and a frame here can take longer than a report --
/// so a compositor that read one movement per frame fell further behind the
/// hand with every frame, until the queue was full and the kernel had to hold
/// movements back. The pointer then trailed the hand by seconds. What is
/// queued is now read in one go, the pointer follows every step of it, and
/// what the movement *does* -- a window carried, a corner dragged -- happens
/// once for the lot, at where the pointer ended up.
///
/// Presses and releases are never folded together: a movement whose buttons
/// differ from the last is acted on where it happened, after whatever was
/// owed with the old buttons, so a click is never moved and never lost.
fn read_pointer(
    screen: &Screen,
    set: Handle,
    tiles: &mut [Option<Tile>; CLIENTS],
    shell: &mut Option<Tile>,
    cursor: &mut Pointer,
    focus: &mut usize,
    order: &mut [usize; CLIENTS],
) -> Option<(u32, Region)> {
    let mut damage = Region::nothing();
    let mut messages = 0u32;
    // Movement read with unchanged buttons and not yet acted on.
    let mut owed = false;
    // The kernel bounds an inbox at 64 messages; anything that arrives while
    // these are read is for the next turn round the loop.
    for _ in 0..64 {
        if messages > 0 && !pointer_ready(set) {
            break;
        }
        let mut message = [0u8; 32];
        let mut none = [Handle(0); 1];
        let Ok(received) = nexus_user::receive(POINTER, &mut message, &mut none) else {
            // The kernel has stopped sending; there is still a screen to
            // composite.
            nexus_user::unwatch(set, KEY_POINTER).ok();
            break;
        };
        if received.bytes < pointer::SIZE {
            failed("compositor: FAILED: a pointer movement arrived in the wrong shape");
            return None;
        }
        messages += 1;
        nudge(screen, cursor, read_i32(&message, 0), read_i32(&message, 4));
        let buttons = read_u32(&message, 8);
        if buttons == cursor.buttons {
            owed = true;
            continue;
        }
        if owed {
            damage = damage.union(act_on_pointer(
                screen,
                tiles,
                shell,
                cursor,
                focus,
                order,
                cursor.buttons,
            )?);
            owed = false;
        }
        damage = damage.union(act_on_pointer(
            screen, tiles, shell, cursor, focus, order, buttons,
        )?);
    }
    if owed {
        damage = damage.union(act_on_pointer(
            screen,
            tiles,
            shell,
            cursor,
            focus,
            order,
            cursor.buttons,
        )?);
    }
    Some((messages, damage))
}

/// Whether another pointer movement is already queued.
fn pointer_ready(set: Handle) -> bool {
    let mut ready = [0u64; 64];
    matches!(
        nexus_user::wait_any_until(set, &mut ready, 0),
        Ok(count) if ready[..count].contains(&KEY_POINTER)
    )
}

/// Move the pointer by one report's worth.
///
/// One report at a time, clamped each time, rather than summed and clamped
/// once: a pointer pushed into an edge stops there, and coming back from it
/// has to start at the edge rather than from wherever the sum had gone.
fn nudge(screen: &Screen, cursor: &mut Pointer, dx: i32, dy: i32) {
    // Clamped to the rectangle this program owns. A pointer that could leave it
    // would be drawn over the kernel's panel, which this program does not own
    // and must not touch.
    cursor.x = clamp(
        i64::from(cursor.x) + i64::from(dx),
        screen.x,
        screen.x + screen.width - CURSOR as u32,
    );
    // The mouse reports Y increasing upwards and the screen has it increasing
    // downwards, so this is where the two are reconciled -- not in the kernel,
    // which has no screen to be upside down with respect to.
    cursor.y = clamp(
        i64::from(cursor.y) - i64::from(dy),
        screen.y,
        screen.y + screen.height - CURSOR as u32,
    );
}

/// Do what the buttons say, with the pointer where it now is.
///
/// Returns what changed on screen besides the pointer itself, or `None` to
/// stop.
fn act_on_pointer(
    screen: &Screen,
    tiles: &mut [Option<Tile>; CLIENTS],
    shell: &mut Option<Tile>,
    cursor: &mut Pointer,
    focus: &mut usize,
    order: &mut [usize; CLIENTS],
    buttons: u32,
) -> Option<Region> {
    cursor.buttons = buttons;
    let pressed = buttons & pointer::LEFT != 0;
    let put_away = buttons & pointer::RIGHT != 0;
    let mut damage = Region::nothing();

    let cur_ws = wm::current_workspace();
    // The right button on a title bar puts a window away. Checked before the
    // left button's business, because the two are different acts and a window
    // being minimised is not a window being raised.
    if put_away && !cursor.other_held {
        for &index in order.iter().rev() {
            let Some(Some(tile)) = tiles.get_mut(index) else {
                continue;
            };
            if tile.live
                && !tile.minimised
                && tile.workspace == cur_ws
                && tile.title_contains(cursor.x, cursor.y)
            {
                tile.minimised = true;
                cursor.dragging = None;
                // Where it was, so that what was behind it comes back.
                damage = damage.union(region_of(tile));
                nexus_user::log("compositor: put a window away, leaving its tab").ok();
                break;
            }
        }
    }
    cursor.other_held = put_away;

    // A press in the strip belongs to the desktop, and this program does not
    // decide what it means. It passes on where the press landed, in coordinates
    // inside the strip -- because that is the only rectangle the desktop knows
    // about, and telling it a screen position would be telling it where its own
    // surface is, which is exactly what a client must not be able to learn.
    //
    // Checked before the windows are: windows are clamped above the strip, so
    // nothing else can be there.
    let in_top_bar =
        cursor.y >= screen.y + TOP_BAR_AT && cursor.y < screen.y + TOP_BAR_AT + TOP_BAR;
    let dock_visible = !wm::is_dock_autohide_enabled() || cursor.y >= screen.taskbar_y();
    if pressed
        && !cursor.held
        && ((dock_visible && cursor.y >= screen.taskbar_y() + TOP_BAR) || in_top_bar)
    {
        cursor.held = true;
        if let Some(shell) = shell {
            let mut message = [0u8; desk::CLICK.len() + 8];
            message[..desk::CLICK.len()].copy_from_slice(desk::CLICK);
            let local_x = cursor.x - screen.x;
            let local_y = if in_top_bar {
                cursor.y - screen.y - TOP_BAR_AT
            } else {
                cursor.y - screen.taskbar_y()
            };
            message[3..7].copy_from_slice(&local_x.to_le_bytes());
            message[7..11].copy_from_slice(&local_y.to_le_bytes());
            if nexus_user::send(shell.channel, &message, &[]).is_ok() {
                nexus_user::log("compositor: a press in the strip went to the desktop").ok();
            }
        }
        // Nothing yet: what a press in the strip changes is decided by the
        // desktop, and arrives as a command.
        return Some(Region::nothing());
    }

    if pressed && !cursor.held {
        // Front to back, so a press lands on what is visible rather than on
        // whatever happens to be first in the array. A compositor that searched
        // the other way would give focus to the window *under* the one that was
        // clicked, which looks like the click going through it.
        for &index in order.iter().rev() {
            let Some(tile) = tiles.get_mut(index).and_then(Option::as_mut) else {
                continue;
            };
            if !tile.live
                || tile.minimised
                || tile.workspace != cur_ws
                || !tile.contains(cursor.x, cursor.y)
            {
                continue;
            }

            if tile.close_contains(cursor.x, cursor.y) {
                nexus_user::send(tile.channel, b"close", &[]).ok();
                tile.live = false;
                tile.minimised = true;
                damage = damage.union(region_of(tile));
                nexus_user::log("compositor: window closed via button").ok();
                break;
            } else if tile.minimize_contains(cursor.x, cursor.y) {
                tile.minimised = true;
                cursor.dragging = None;
                damage = damage.union(region_of(tile));
                nexus_user::log("compositor: window minimized via button").ok();
                break;
            } else if tile.maximize_contains(cursor.x, cursor.y) {
                wm::apply(wm::Action::Maximize, screen, tiles, focus, order);
                damage = everything(screen);
                nexus_user::log("compositor: window maximized via button").ok();
                break;
            } else if tile.grip_contains(cursor.x, cursor.y) {
                cursor.dragging = Some(Drag {
                    tile: index,
                    doing: Doing::Resizing,
                    // How far the pointer is from the corner it is dragging, so
                    // the corner follows the pointer rather than jumping to it.
                    grab_x: (tile.x + tile.width).saturating_sub(cursor.x),
                    grab_y: (tile.y + tile.height).saturating_sub(cursor.y),
                    announced: false,
                });
            } else if tile.title_contains(cursor.x, cursor.y) {
                cursor.dragging = Some(Drag {
                    tile: index,
                    doing: Doing::Moving,
                    grab_x: cursor.x - tile.x,
                    grab_y: cursor.y - tile.y,
                    announced: false,
                });
            } else {
                // Client content click: forward to application
                let local_x = cursor.x.saturating_sub(tile.x);
                let local_y = cursor.y.saturating_sub(tile.y);
                if local_y >= TITLE {
                    let content_y = local_y - TITLE;
                    let mut click_msg = [0u8; 12];
                    click_msg[..4].copy_from_slice(b"mclk");
                    click_msg[4..8].copy_from_slice(&local_x.to_le_bytes());
                    click_msg[8..12].copy_from_slice(&content_y.to_le_bytes());
                    nexus_user::send(tile.channel, &click_msg, &[]).ok();
                }
            }

            // Raising changes what covers what, and the ring moves off
            // whatever had it. Both are everything.
            damage = everything(screen);
            raise(order, index);
            if *focus != index {
                *focus = index;
                nexus_user::log(if index == 0 {
                    "compositor: the pointer gave focus to the first client"
                } else {
                    "compositor: the pointer gave focus to the second client"
                })
                .ok();
            }
            break;
        }
    }

    if !pressed {
        cursor.dragging = None;
    }

    if let Some(drag) = &mut cursor.dragging {
        let index = drag.tile;
        let doing = drag.doing;
        let (grab_x, grab_y) = (drag.grab_x, drag.grab_y);
        let announced = drag.announced;
        let mut announce = None;

        if let Some(Some(tile)) = tiles.get_mut(index) {
            match doing {
                Doing::Moving => {
                    // Where the window would go if the point that was grabbed
                    // stayed under the pointer -- clamped so no part of it
                    // leaves the rectangle this program owns.
                    let wanted_x = i64::from(cursor.x) - i64::from(grab_x);
                    let wanted_y = i64::from(cursor.y) - i64::from(grab_y);
                    let moved_x = clamp(wanted_x, screen.x, screen.x + screen.width - tile.width);
                    let moved_y = clamp(
                        wanted_y,
                        screen.y + wm::TOP_RESERVED,
                        screen.taskbar_y().saturating_sub(tile.height),
                    );
                    if moved_x != tile.x || moved_y != tile.y {
                        // Where it was and where it went. Not the whole screen:
                        // a window being dragged across a display is the one
                        // case where the difference is worth having.
                        damage = damage.union(region_of(tile));
                        tile.x = moved_x;
                        tile.y = moved_y;
                        damage = damage.union(region_of(tile));
                        if !announced {
                            announce = Some("compositor: carried a window by its title bar");
                        }
                    }
                }
                Doing::Resizing => {
                    // The far corner follows the pointer; the near one stays.
                    let corner_x = i64::from(cursor.x) + i64::from(grab_x);
                    let corner_y = i64::from(cursor.y) + i64::from(grab_y);
                    let wanted_width = clamp(
                        corner_x - i64::from(tile.x),
                        MIN_SIZE,
                        screen.x + screen.width - tile.x,
                    );
                    let wanted_height = clamp(
                        corner_y - i64::from(tile.y),
                        MIN_SIZE,
                        screen.taskbar_y().saturating_sub(tile.y),
                    );

                    if wanted_width != tile.width || wanted_height != tile.height {
                        let before = region_of(tile);
                        match resize(index, tile, wanted_width, wanted_height) {
                            Ok(()) => {
                                damage = damage.union(before).union(region_of(tile));
                                if !announced {
                                    announce = Some("compositor: resized a window by its corner");
                                }
                            }
                            // A resize that could not be done leaves the window
                            // as it was, which is what a client that is still
                            // drawing into its old surface needs.
                            Err(()) => return None,
                        }
                    }
                }
            }
        }

        if let Some(text) = announce {
            drag.announced = true;
            nexus_user::log(text).ok();
        }
    }

    cursor.held = pressed;
    Some(damage)
}

/// Give a window a new surface of a new size.
///
/// A surface is tightly packed, so its size *is* its shape: there is no
/// changing one without replacing the other. So a new memory object is made,
/// what still fits is copied across, the client is handed a handle to it, and
/// the old one is unmapped and dropped.
///
/// The copy is not necessary and it is what keeps a resize from flashing.
/// Without it the window is blank until the client's next frame, which at two
/// frames a second is half a second of black.
///
/// `Err` means the client has gone or the memory could not be had, and the
/// window is left exactly as it was -- which is what a client still drawing
/// into its old surface needs.
fn resize(index: usize, tile: &mut Tile, width: u32, height: u32) -> Result<(), ()> {
    let bytes = width as usize * height as usize * 4;
    if bytes > MAX_SURFACE {
        // Larger than the space set aside per surface. Refused rather than
        // clamped, because a window that quietly stopped growing would be a
        // window whose size did not match what its client was told.
        return Ok(());
    }

    let Ok(fresh) = nexus_user::memory_create(bytes) else {
        return Ok(());
    };
    // Two surfaces are mapped at once for the length of the copy, which is why
    // the space set aside per surface is twice what one needs.
    let staging = SURFACES_AT + index * SURFACE_STRIDE + SURFACE_STRIDE / 2;
    if nexus_user::memory_map(fresh, staging, true).is_err() {
        nexus_user::close(fresh).ok();
        return Ok(());
    }

    // Keep a complete filtered preview until the client submits its new size.
    // Copying only the old overlap left black strips on a growing window.
    for row in 0..height as usize {
        let to = staging + row * width as usize * 4;
        for column in 0..width as usize {
            let pixel = nexus_ui::resample_pixel(
                tile.width,
                tile.height,
                width,
                height,
                column as u32,
                row as u32,
                |x, y| {
                    // SAFETY: sampled coordinates are bounded to the old surface.
                    unsafe {
                        core::ptr::read_volatile(
                            (tile.mapped_at + (y as usize * tile.width as usize + x as usize) * 4)
                                as *const u32,
                        )
                    }
                },
            );
            // SAFETY: the new surface is mapped, exclusively initialized here,
            // and these coordinates are bounded to its requested dimensions.
            unsafe {
                core::ptr::write_volatile((to + column * 4) as *mut u32, pixel);
            }
        }
    }

    // The client's copy, before the old one goes: a handle moves when it
    // crosses a channel, so this has to be a duplicate, and it needs transfer
    // because crossing is the one thing it is for.
    let Ok(theirs) = nexus_user::duplicate(
        fresh,
        nexus_user::rights::READ | nexus_user::rights::WRITE | nexus_user::rights::TRANSFER,
    ) else {
        nexus_user::memory_unmap(fresh, staging).ok();
        nexus_user::close(fresh).ok();
        return Ok(());
    };

    let mut message = [0u8; 12];
    message[0..4].copy_from_slice(b"size");
    message[4..8].copy_from_slice(&width.to_le_bytes());
    message[8..12].copy_from_slice(&height.to_le_bytes());
    if nexus_user::send(tile.channel, &message, &[theirs]).is_err() {
        // The client has gone. Its window goes with it, and the surface just
        // made goes back rather than being left mapped.
        nexus_user::memory_unmap(fresh, staging).ok();
        nexus_user::close(fresh).ok();
        return Err(());
    }

    // And out with the old. Unmapped from both places and closed, so the object
    // dies with the last handle to it -- which is this one, since the client
    // closes its own on the way past.
    nexus_user::memory_unmap(tile.surface, tile.mapped_at).ok();
    nexus_user::close(tile.surface).ok();

    // The new one moves to where the old one was, so that every other part of
    // this program goes on reading a surface from one place.
    nexus_user::memory_unmap(fresh, staging).ok();
    if nexus_user::memory_map(fresh, tile.mapped_at, true).is_err() {
        nexus_user::close(fresh).ok();
        return Err(());
    }

    tile.surface = fresh;
    tile.width = width;
    tile.height = height;
    tile.resized = true;
    tile.resize_ready = false;
    Ok(())
}

/// Bring a window to the front of the order.
fn raise(order: &mut [usize; CLIENTS], index: usize) {
    let Some(at) = order.iter().position(|&which| which == index) else {
        return;
    };
    // Rotate rather than swap. Swapping with the last would put whatever was in
    // front behind everything, which is not raising one window -- it is
    // exchanging two.
    order[at..].rotate_left(1);
}

/// Keep a number inside a range, from a wider one that may have gone outside it.
fn clamp(value: i64, low: u32, high: u32) -> u32 {
    if value < i64::from(low) {
        low
    } else if value > i64::from(high) {
        high
    } else {
        value as u32
    }
}

/// Draw the whole of the rectangle this program owns.
///
/// Clear it, then every window back to front, then the pointer on top. More
/// work than repainting what changed, and it is what makes overlap simply work:
/// a compositor that repainted only the damaged window would leave a hole in
/// whatever was above it, and getting that right needs damage arithmetic this
/// does not have and does not yet need.
/// Put the screen out.
///
/// Every pixel, because what is wanted is a dark screen and not a dark desktop:
/// a person who asks for sleep and gets the wallpaper dimmed has not got what
/// they asked for.
///
/// Nothing is saved first. Waking repaints the whole screen from the windows
/// themselves, which is what a compositor does anyway, and is why this can
/// throw the framebuffer away rather than keep a copy of it.
fn go_dark(screen: &Screen) {
    fill(screen, 0, 0, screen.screen_width, screen.screen_height, 0);
}

/// The last thing on the screen before the machine stops.
///
/// Everything above the strip goes dark; the strip is left alone. The desktop
/// has already written what is happening into it, and this program draws no
/// text -- it fills rectangles and copies other people's pixels, and a font in
/// here would be a font in the one program that has no business having an
/// opinion about words.
///
/// So the division is: the thing that can draw text says what is happening, and
/// the thing that owns the screen makes sure it is the only thing left on it.
fn say_goodnight(screen: &Screen) {
    let above = screen.taskbar_y();
    fill(screen, 0, 0, screen.screen_width, above, 0x0004_0814);
}

#[allow(clippy::too_many_arguments)]
fn repaint(
    painter: &mut gpu::Painter,
    screen: &Screen,
    tiles: &[Option<Tile>; CLIENTS],
    shell: &Option<Tile>,
    wallpaper: &Option<Tile>,
    order: &[usize; CLIENTS],
    focus: usize,
    cursor: &mut Pointer,
    pointing: bool,
    damage: Region,
) {
    // Everything still happens -- the background, every window back to front,
    // the decorations, the strip -- and every one of them is clipped to the
    // damage. That is what makes this correct rather than merely fast: a
    // compositor that repainted only the window that changed would leave a hole
    // in whatever was above it, and getting *that* right needs the arithmetic
    // this deliberately does not have. Drawing the whole scene into a small
    // rectangle costs the rectangle, not the scene.
    //
    // The pointer's rectangle is always part of the damage, so the pixels it
    // covers are freshly painted before it is drawn again. Without that, the
    // saved pixels underneath it would be saved from a framebuffer that already
    // had a pointer in it, and the pointer would smear.
    //
    // And before anything is drawn, the pointer comes off the screen: what it
    // covered goes back where it was. A glass pane samples the framebuffer
    // around what it repaints, and a pointer left there would be blurred into
    // the glass; a pointer that has moved since would otherwise be left behind
    // wherever the damage does not reach.
    let uncovered = restore_cursor(screen, cursor);
    let mut damage = damage.union(Region::of(cursor.x, cursor.y, CURSOR as u32, CURSOR as u32));
    let scene = gpu::Scene {
        screen,
        tiles,
        shell,
        wallpaper,
        order,
        focus,
        dock: !wm::is_dock_autohide_enabled() || cursor.y >= screen.taskbar_y(),
    };
    // A frame the GPU is checked on is the whole screen, from both painters.
    let checking = painter.due(&scene);
    if checking {
        damage = everything(screen);
    }
    // The desktop owns one surface, projected to two places. Its former top
    // strip is now the screen's top bar, so its damage must follow it too.
    if shell.is_some()
        && damage.intersects(Region::of(
            screen.x,
            screen.taskbar_y(),
            screen.width,
            TOP_BAR,
        ))
    {
        damage = damage.union(Region::of(
            screen.x,
            screen.y + TOP_BAR_AT,
            screen.width,
            TOP_BAR,
        ));
    }
    // Refresh the entire lower scene and sampling halo of every affected
    // glass pane before capturing it. Iterate to a fixed point when panes
    // overlap; sampling last frame's glass would accumulate blur on every key.
    let cur_ws = wm::current_workspace();
    let mut panes = alloc::vec::Vec::new();
    for tile in tiles.iter().flatten().filter(|tile| {
        tile.live && !tile.minimised && tile.workspace == cur_ws && glass_window(tile)
    }) {
        panes.push(Region::of(tile.x, tile.y, tile.width, tile.height).halo(screen));
    }
    if shell.is_some() {
        panes.push(Region::of(screen.x, screen.y + 8, screen.width, 22).halo(screen));
        panes.push(
            Region::of(
                screen.x,
                screen.taskbar_y() + 22,
                screen.width,
                TASKBAR - 22,
            )
            .halo(screen),
        );
    }
    loop {
        let previous = damage;
        for pane in &panes {
            if damage.intersects(*pane) {
                damage = damage.union(*pane);
            }
        }
        if damage == previous {
            break;
        }
    }
    // Shadows and the pointer can extend past the last display pixel. Both
    // memory writes and the GPU transfer rectangle must use clipped bounds.
    let damage = Region {
        left: damage.left.min(screen.screen_width),
        top: damage.top.min(screen.screen_height),
        right: damage.right.min(screen.screen_width),
        bottom: damage.bottom.min(screen.screen_height),
    };
    if damage.is_empty() {
        if pointing {
            draw_cursor(screen, cursor);
        }
        flush(screen, uncovered);
        return;
    }
    REPAINTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    DAMAGED.fetch_add(
        u64::from(damage.area()),
        core::sync::atomic::Ordering::Relaxed,
    );

    if checking {
        painter.check(&scene);
    } else if !painter.paint(&scene, damage) {
        paint_by_hand(&scene, damage);
    }

    if pointing {
        draw_cursor(screen, cursor);
    }

    // And say that it is drawn.
    //
    // On a machine whose framebuffer came from the firmware this costs a system
    // call that returns immediately, because those pixels are already the
    // screen. On a machine whose display is a device the kernel drives, this is
    // what makes the screen match what was just composited -- and it sends the
    // damage rectangle, not the screen, which is the whole reason the damage
    // was computed.
    //
    // Unconditional on purpose. A compositor that asked first whether it was on
    // a GPU would be a compositor that has to know, and the branch would be
    // wrong on whichever machine nobody tested.
    flush(screen, damage);
    // Where the pointer was, if the damage did not cover it: it has moved,
    // and what it left behind has to reach the screen too.
    if damage.union(uncovered) != damage {
        flush(screen, uncovered);
    }
}

/// Paint the damaged part of the scene on the processor, everything but the
/// pointer.
///
/// `gpu.rs` paints the same scene with shaders. The two have to agree, and are
/// compared when a GPU is first used, so a change to what a window looks like
/// is a change to both.
fn paint_by_hand(scene: &gpu::Scene, damage: Region) {
    let &gpu::Scene {
        screen,
        tiles,
        shell,
        wallpaper,
        order,
        focus,
        dock,
    } = scene;
    let cur_ws = wm::current_workspace();
    clip::set(damage);

    // The background. A colour underneath in case the wallpaper has not drawn
    // yet, and then the wallpaper over it -- which is one program's surface
    // composited exactly as a window's is, by a compositor that has no idea
    // what is in it.
    fill(
        screen,
        screen.x,
        screen.y,
        screen.width,
        screen.height,
        BACKGROUND,
    );
    if let Some(wallpaper) = wallpaper {
        composite(screen, wallpaper, false, false);
    }

    for &index in order {
        let Some(tile) = tiles.get(index).and_then(Option::as_ref) else {
            continue;
        };
        if !tile.live || tile.minimised || tile.workspace != cur_ws {
            continue;
        }
        shadow(screen, tile);
        composite(screen, tile, true, glass_window(tile));
        title_bar(screen, tile, index == focus);
        grip(screen, tile, index == focus);
        outline(screen, tile, index == focus);
    }

    // The strip, last of the windows and before the pointer. Composited from
    // the desktop's surface, exactly as a window is: this program does not know
    // what is drawn in there, and the moment it did it would be a compositor
    // deciding what a dock looks like.
    match shell {
        Some(shell) => {
            composite_slice(
                screen,
                shell,
                false,
                true,
                0,
                TOP_BAR,
                screen.y + TOP_BAR_AT,
            );
            if dock {
                composite_slice(
                    screen,
                    shell,
                    false,
                    true,
                    TOP_BAR,
                    shell.height.saturating_sub(TOP_BAR),
                    shell.y + TOP_BAR,
                );
            }
        }
        // Nothing has it. Filled rather than left as it was, because the strip
        // is reserved space and the last thing drawn in it is not the truth
        // about a machine whose desktop has ended.
        None => fill(
            screen,
            screen.x,
            screen.taskbar_y(),
            screen.width,
            TASKBAR,
            0x0006_0D1A,
        ),
    }

    // Brightness and Night Shift, over the finished frame and under the
    // pointer. Everything inside `damage` was drawn afresh above, so each
    // pixel is graded exactly once.
    grade(screen, damage);
}

/// Tell the display that a rectangle of the framebuffer has changed.
fn flush(screen: &Screen, area: Region) {
    let area = Region {
        left: area.left.min(screen.screen_width),
        top: area.top.min(screen.screen_height),
        right: area.right.min(screen.screen_width),
        bottom: area.bottom.min(screen.screen_height),
    };
    if area.is_empty() {
        return;
    }
    let handle = nexus_user::Handle(SCREEN_HANDLE.load(core::sync::atomic::Ordering::Acquire));
    nexus_user::display_flush(
        handle,
        area.left,
        area.top,
        area.right - area.left,
        area.bottom - area.top,
    )
    .ok();
}

/// Draw the corner that resizes a window.
///
/// Three short diagonals, which is what a grip has looked like for thirty
/// years. Visible for the same reason the title bar is: a corner that resizes
/// and does not say so is a corner nobody grabs, and one that is grabbed by
/// accident is worse.
fn grip(screen: &Screen, tile: &Tile, focused: bool) {
    let colour = if focused { accent(220) } else { accent(90) };
    for line in 1..4u32 {
        let inset = line * 3;
        if inset + 1 >= tile.width || inset + 1 >= tile.height {
            break;
        }
        for step in 0..inset {
            let x = tile.x + tile.width - 1 - step;
            let y = tile.y + tile.height - 1 - (inset - 1 - step);
            fill(screen, x, y, 1, 1, colour);
        }
    }
}

/// Fill a rectangle with one colour.
fn fill(screen: &Screen, x: u32, y: u32, width: u32, height: u32, colour: u32) {
    // Clipped here rather than at every call site. Every decoration this
    // program draws goes through this function, so one comparison here is what
    // makes the whole of a repaint respect the damage rectangle.
    let (left, top, right, bottom) = clip::current();
    let x0 = x.max(left);
    let y0 = y.max(top);
    let x1 = (x + width).min(right).min(screen.screen_width);
    let y1 = (y + height).min(bottom).min(screen.screen_height);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    for row in y0..y1 {
        let destination = screen.at + ((row as usize * screen.stride as usize) + x0 as usize) * 4;
        for column in 0..(x1 - x0) as usize {
            // SAFETY: the framebuffer is mapped writable, and the rectangle was
            // checked against the screen when the display was taken.
            unsafe {
                core::ptr::write_volatile((destination + column * 4) as *mut u32, colour);
            }
        }
    }
    clip::wrote(u64::from(x1 - x0) * u64::from(y1 - y0));
}

/// Draw a window's title bar.
///
/// A decoration: over the client's own pixels, after its surface has been
/// copied out, so a client can neither draw one nor remove the one it has. It
/// is also what there is to take hold of -- a window with no bar is a window
/// that cannot be picked up without picking up whatever is inside it.
fn title_bar(screen: &Screen, tile: &Tile, focused: bool) {
    let colour = title_colour(focused);
    let (left, top, right, bottom) = clip::current();
    for y in top.saturating_sub(tile.y).min(TITLE.min(tile.height))
        ..bottom.saturating_sub(tile.y).min(TITLE.min(tile.height))
    {
        for x in left.saturating_sub(tile.x).min(tile.width)
            ..right.saturating_sub(tile.x).min(tile.width)
        {
            let coverage = nexus_ui::rounded_coverage(x, y, tile.width, tile.height, 14);
            paint_pixel(screen, tile.x + x, tile.y + y, colour, coverage);
        }
    }
    title_contents(screen, tile.x, tile.y, tile.width, tile.title, focused);
}

/// What a title bar is painted in.
fn title_colour(focused: bool) -> u32 {
    if focused {
        0x00ed_f0f7
    } else {
        0x00db_e1ec
    }
}

/// The title and the window controls, over a title bar that is already there.
///
/// Apart from the bar because the GPU rounds the bar's corners itself and
/// wants only what is written on it.
fn title_contents(
    screen: &Screen,
    bar_x: u32,
    bar_y: u32,
    bar_width: u32,
    title: &str,
    focused: bool,
) {
    let colour = title_colour(focused);
    let (left, top, right, bottom) = clip::current();
    // Render the title to a packed canvas, left-aligned with clean spacing
    let width = nexus_ui::measure(title);
    let title_x = bar_x + 16;
    if title_x + width + 88 <= bar_x + bar_width {
        let mut pixels = alloc::vec![colour; width as usize * 16];
        let mut canvas =
            unsafe { nexus_ui::Canvas::packed(pixels.as_mut_ptr() as usize, width, 16) };
        let face = if FONT_FACE.load(core::sync::atomic::Ordering::Relaxed) == 1 {
            nexus_ui::font::Face::Smooth
        } else {
            nexus_ui::font::Face::Crisp
        };
        canvas.set_text_style(face, true);
        canvas.text(
            0,
            0,
            title,
            if focused {
                nexus_ui::Colour(0x001e293b)
            } else {
                nexus_ui::Colour(0x0064748b)
            },
        );
        for y in 0..16 {
            for x in 0..width {
                fill(
                    screen,
                    title_x + x,
                    bar_y + 8 + y,
                    1,
                    1,
                    pixels[(y * width + x) as usize],
                );
            }
        }
    }

    // Window controls (Standard Windows-style controls on the right: Minimize, Maximize, Close)
    if bar_width >= 120 {
        let btn_col = if focused { 0x00475569 } else { 0x0094a3b8 };
        let cy = bar_y + 16;

        // Minimize: horizontal line (-)
        let min_x = bar_x + bar_width - 70;
        for dx in 0..10u32 {
            let px = min_x.saturating_sub(5) + dx;
            if px >= left && px < right && cy >= top && cy < bottom {
                paint_pixel(screen, px, cy, btn_col, 255);
                paint_pixel(screen, px, cy + 1, btn_col, 255);
            }
        }

        // Maximize: square outline (□)
        let max_x = bar_x + bar_width - 45;
        for step in 0..10u32 {
            let px = max_x.saturating_sub(5) + step;
            let py0 = cy.saturating_sub(5);
            let py1 = cy + 4;
            if px >= left && px < right {
                if py0 >= top && py0 < bottom {
                    paint_pixel(screen, px, py0, btn_col, 255);
                }
                if py1 >= top && py1 < bottom {
                    paint_pixel(screen, px, py1, btn_col, 255);
                }
            }
            let py = cy.saturating_sub(5) + step;
            let px0 = max_x.saturating_sub(5);
            let px1 = max_x + 4;
            if py >= top && py < bottom {
                if px0 >= left && px0 < right {
                    paint_pixel(screen, px0, py, btn_col, 255);
                }
                if px1 >= left && px1 < right {
                    paint_pixel(screen, px1, py, btn_col, 255);
                }
            }
        }

        // Close: diagonal cross (✕)
        let cls_x = bar_x + bar_width - 18;
        let cls_col = if focused { 0x00e11d48 } else { 0x0094a3b8 };
        for d in 0..10u32 {
            let dx = d as i32 - 5;
            let px1 = (cls_x as i32 + dx) as u32;
            let py1 = (cy as i32 + dx) as u32;
            let px2 = (cls_x as i32 + dx) as u32;
            let py2 = (cy as i32 - dx) as u32;
            if px1 >= left && px1 < right && py1 >= top && py1 < bottom {
                paint_pixel(screen, px1, py1, cls_col, 255);
                paint_pixel(screen, px1 + 1, py1, cls_col, 255);
            }
            if px2 >= left && px2 < right && py2 >= top && py2 < bottom {
                paint_pixel(screen, px2, py2, cls_col, 255);
                paint_pixel(screen, px2 + 1, py2, cls_col, 255);
            }
        }
    }
}

/// Read a little-endian signed `i32` out of a message.
fn read_i32(buffer: &[u8], offset: usize) -> i32 {
    read_u32(buffer, offset) as i32
}

/// Draw a ring around a tile saying whether it has focus.
///
/// Drawn by this program, over the client's own pixels, after its surface has
/// been copied out. That is what a decoration is: something the client did not
/// draw, cannot draw, and cannot remove -- a client that could paint its own
/// focus ring could claim focus it does not have.
fn outline(screen: &Screen, tile: &Tile, focused: bool) {
    let colour = if focused { 0x00c3cddd } else { 0x00a3afc2 };
    let (left, top, right, bottom) = clip::current();
    let x0 = left.saturating_sub(tile.x).min(tile.width);
    let x1 = right.saturating_sub(tile.x).min(tile.width);
    let border = 14.min(tile.width / 2).min(tile.height / 2).max(1);
    for y in
        top.saturating_sub(tile.y).min(tile.height)..bottom.saturating_sub(tile.y).min(tile.height)
    {
        let paint = |x| {
            let outer = nexus_ui::rounded_coverage(x, y, tile.width, tile.height, 14);
            let inner = if x == 0 || y == 0 {
                0
            } else {
                nexus_ui::rounded_coverage(
                    x - 1,
                    y - 1,
                    tile.width.saturating_sub(2),
                    tile.height.saturating_sub(2),
                    13,
                )
            };
            paint_pixel(
                screen,
                tile.x + x,
                tile.y + y,
                colour,
                outer.saturating_sub(inner),
            );
        };
        if y >= border && y + border < tile.height {
            // Only the two edge bands can contribute. Do not evaluate every
            // interior pixel when a small pointer damage crosses a large window.
            for x in x0..x1.min(border) {
                paint(x);
            }
            for x in x0.max(tile.width - border)..x1 {
                paint(x);
            }
        } else {
            for x in x0..x1 {
                paint(x);
            }
        }
    }
}

fn paint_pixel(screen: &Screen, x: u32, y: u32, colour: u32, coverage: u8) {
    if coverage == 0 {
        return;
    }
    if coverage == 255 {
        fill(screen, x, y, 1, 1, colour);
        return;
    }
    let (left, top, right, bottom) = clip::current();
    if x < left
        || x >= right
        || y < top
        || y >= bottom
        || x >= screen.screen_width
        || y >= screen.screen_height
    {
        return;
    }
    let at = screen.at + (y as usize * screen.stride as usize + x as usize) * 4;
    let under = unsafe { core::ptr::read_volatile(at as *const u32) };
    fill(
        screen,
        x,
        y,
        1,
        1,
        mix_pixel(under, colour, u32::from(coverage)),
    );
}

fn mix_pixel(a: u32, b: u32, opacity: u32) -> u32 {
    let mut result = 0;
    for shift in [0, 8, 16] {
        result |= ((((a >> shift) & 255) * (255 - opacity) + ((b >> shift) & 255) * opacity) / 255)
            << shift;
    }
    result
}

fn shadow(screen: &Screen, tile: &Tile) {
    let (left, top, right, bottom) = clip::current();
    for y in tile.y.saturating_sub(12).max(top)
        ..(tile.y + tile.height + 12)
            .min(bottom)
            .min(screen.screen_height)
    {
        for x in tile.x.saturating_sub(12).max(left)
            ..(tile.x + tile.width + 12)
                .min(right)
                .min(screen.screen_width)
        {
            let dx = tile
                .x
                .saturating_sub(x)
                .max(x.saturating_sub(tile.x + tile.width - 1));
            let dy = tile
                .y
                .saturating_sub(y)
                .max(y.saturating_sub(tile.y + tile.height - 1));
            let distance = dx.max(dy);
            if distance == 0 || distance >= 12 {
                continue;
            }
            let at = screen.at + (y as usize * screen.stride as usize + x as usize) * 4;
            unsafe {
                let under = core::ptr::read_volatile(at as *const u32);
                core::ptr::write_volatile(
                    at as *mut u32,
                    mix_pixel(under, 0x00171e38, (12 - distance) * 4),
                );
            }
        }
    }
}

/// Stop hearing from a client's channel, without deciding it has ended.
///
/// A channel can close before its process does. Forgetting the channel and
/// waiting for the process is what keeps the two facts separate.
fn stop_listening(set: Handle, tile: &Tile, index: usize) {
    let _ = tile;
    nexus_user::unwatch(set, channel_key(index)).ok();
}

/// The key naming a client's channel, and its process.
fn channel_key(index: usize) -> u64 {
    (index as u64) << 1
}
fn process_key(index: usize) -> u64 {
    ((index as u64) << 1) | 1
}

/// Copy a client's surface onto the display.
///
/// Row by row, because the surface is tightly packed and the framebuffer is
/// not: the display's scanlines are as long as the hardware says, which is not
/// always as long as the picture.
fn composite(screen: &Screen, tile: &Tile, rounded: bool, glass: bool) {
    composite_slice(screen, tile, rounded, glass, 0, tile.height, tile.y);
}

#[allow(clippy::too_many_arguments)]
fn composite_slice(
    screen: &Screen,
    tile: &Tile,
    rounded: bool,
    glass: bool,
    source_y: u32,
    height: u32,
    destination_y: u32,
) {
    // The same clip, applied to the copy. What is not damaged is not copied,
    // which is where nearly all of the saving is: a window is tens of thousands
    // of pixels and the thing that changed is usually one of them.
    let (left, top, right, bottom) = clip::current();
    let x0 = tile.x.max(left);
    let y0 = destination_y.max(top);
    let x1 = (tile.x + tile.width).min(right).min(screen.screen_width);
    let y1 = (destination_y + height)
        .min(bottom)
        .min(screen.screen_height);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let backdrop = if glass {
        Backdrop::capture(
            screen,
            Region {
                left: x0,
                top: y0,
                right: x1,
                bottom: y1,
            },
        )
    } else {
        None
    };
    for row in y0..y1 {
        let source = tile.mapped_at
            + (((row - destination_y + source_y) as usize * tile.width as usize)
                + (x0 - tile.x) as usize)
                * 4;
        let destination = screen.at + ((row as usize * screen.stride as usize) + x0 as usize) * 4;

        let local_y = row - destination_y + source_y;
        // Decorations own this band; blend their edge only once.
        if rounded && local_y < TITLE {
            continue;
        }
        let in_corner_y = rounded && (local_y < 14 || local_y >= tile.height.saturating_sub(14));
        if !glass && !in_corner_y {
            let count = (x1 - x0) as usize;
            unsafe {
                let src_ptr = source as *const u32;
                let dst_ptr = destination as *mut u32;
                for i in 0..count {
                    core::ptr::write_volatile(
                        dst_ptr.add(i),
                        core::ptr::read_volatile(src_ptr.add(i)),
                    );
                }
            }
            continue;
        }

        for column in 0..(x1 - x0) as usize {
            let coverage = if rounded {
                nexus_ui::rounded_coverage(
                    x0 - tile.x + column as u32,
                    local_y,
                    tile.width,
                    tile.height,
                    14,
                )
            } else {
                255
            };
            if coverage == 0 {
                continue;
            }
            // SAFETY: both mappings are live and writable, the source offset is
            // inside a surface of `width * height * 4` bytes, and the
            // destination was checked against the screen when the display was
            // taken and is bounded by this tile's own rectangle.
            unsafe {
                let pixel = core::ptr::read_volatile((source + column * 4) as *const u32);
                if glass && pixel == 0 {
                    continue;
                }
                let target = (destination + column * 4) as *mut u32;
                let result = if glass && pixel >> 24 != 0 {
                    let under = backdrop.as_ref().map_or_else(
                        || core::ptr::read_volatile(target),
                        |backdrop| backdrop.pixel(x0 + column as u32, row),
                    );
                    mix_pixel(under, pixel, pixel >> 24)
                } else {
                    pixel
                };
                let result = if coverage == 255 {
                    result
                } else {
                    mix_pixel(
                        core::ptr::read_volatile(target),
                        result,
                        u32::from(coverage),
                    )
                };
                core::ptr::write_volatile(target, result);
            }
        }
    }
    clip::wrote(u64::from(x1 - x0) * u64::from(y1 - y0));
}

/// Draw the pointer, saving what it covers.
///
/// An arrow, of a sort: a triangle with a light edge, so that it shows over a
/// client's gradient and over the background alike. There is no second buffer
/// to composite from, so the pixels it covers have nowhere to be kept but here
/// -- and a repaint discards them, because pixels saved before a repaint mean
/// nothing after one.
fn draw_cursor(screen: &Screen, cursor: &mut Pointer) {
    for row in 0..CURSOR {
        for column in 0..CURSOR {
            // The arrow: filled where the column is inside the row, edged on
            // the diagonal, and nothing outside it.
            if column > row {
                continue;
            }
            let colour = if column == row || column == 0 || row == CURSOR - 1 {
                0x00F2_F6FF
            } else {
                0x0012_1A2A
            };

            let offset =
                (((cursor.y as usize + row) * screen.stride as usize) + cursor.x as usize + column)
                    * 4;
            // SAFETY: the framebuffer is mapped writable and this address is
            // inside the rectangle this program owns, which the cursor is
            // clamped to.
            unsafe {
                let under = core::ptr::read_volatile((screen.at + offset) as *const u32);
                cursor.beneath[row * CURSOR + column] = under;
                core::ptr::write_volatile((screen.at + offset) as *mut u32, colour);
            }
        }
    }
    cursor.drawn = Some((cursor.x, cursor.y));
}

/// Take the pointer off the screen, putting back what it covered.
///
/// Returns where it was, or nothing if it was not drawn. The saved pixels are
/// the scene as the last frame left it -- every repaint covers the pointer's
/// rectangle before drawing it again -- so putting them back leaves exactly
/// the screen there would have been without a pointer.
fn restore_cursor(screen: &Screen, cursor: &mut Pointer) -> Region {
    let Some((x, y)) = cursor.drawn.take() else {
        return Region::nothing();
    };
    for row in 0..CURSOR {
        // The same pixels `draw_cursor` covered and no others.
        for column in 0..=row {
            let offset = (((y as usize + row) * screen.stride as usize) + x as usize + column) * 4;
            // SAFETY: the framebuffer is mapped writable and this is a pixel
            // the cursor was drawn over, inside the rectangle this program
            // owns.
            unsafe {
                core::ptr::write_volatile(
                    (screen.at + offset) as *mut u32,
                    cursor.beneath[row * CURSOR + column],
                );
            }
        }
    }
    Region::of(x, y, CURSOR as u32, CURSOR as u32)
}

/// Move the pointer without repainting anything else.
fn move_cursor(screen: &Screen, cursor: &mut Pointer) {
    let before = restore_cursor(screen, cursor);
    draw_cursor(screen, cursor);
    let after = Region::of(cursor.x, cursor.y, CURSOR as u32, CURSOR as u32);
    // One rectangle when the two are close, which is nearly always; two when
    // they are not, so a flick across the screen does not send the screen.
    let both = before.union(after);
    if both.area() <= 4 * after.area() {
        flush(screen, both);
    } else {
        flush(screen, before);
        flush(screen, after);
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
    nexus_user::log("compositor: PANIC").ok();
    nexus_user::exit_with(2)
}
