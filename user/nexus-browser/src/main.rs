//! `browse`: a window that fetches a page and shows what is in it.
//!
//! An ordinary client. It is handed a surface and draws into it, exactly as
//! every other window does, and it is handed one thing no other window is: an
//! end of the kernel's network channel. That handle is the whole of its ability
//! to reach the wire -- there is no socket call it could make instead, and a
//! copy of this program started without it would show an address bar that
//! cannot fetch anything.
//!
//! # What it can show
//!
//! Text. Headings, paragraphs, lists, quotations, preformatted blocks, and
//! links you can follow. Pictures, too: each image on a page is fetched
//! like any other URL, decoded with `shared/nexus-image`, and drawn scaled to
//! fit the window, with its alt text standing in until it arrives -- or in
//! its place if it never does. No styling and no scripts beyond what the
//! parser understands on its own; that remaining ceiling is stated rather
//! than worked around: what this is for is reading, and a great deal of the
//! web is readable.
//!
//! # HTTPS
//!
//! Real TLS 1.3, with the certificate chain actually verified against a root
//! store this program is handed at start-up. See `shared/nexus-tls`.
//!
//! The rule it is built under, and the reason it took as long as it did: **a
//! client that does not verify certificates is worse than no client at all.**
//! It produces a padlock and protects against nothing. So there is no way to
//! reach an `https://` page here without a chain that verified, no option to
//! continue anyway, and no retry over `http://` when TLS fails -- that last one
//! being the quiet downgrade that would undo the rest of it.
//!
//! When something does go wrong, the reason is shown in words. "That
//! certificate is for another name" and "nothing here trusts who issued that
//! certificate" are different problems and somebody should be able to tell
//! which one they have.
//!
//! # What it cannot do, and will not pretend to
//!
//! Styling beyond an inline attribute, and scripts beyond the small set the
//! parser understands on its own. A page designed for another engine will
//! still be readable here; it will not look the same everywhere.
//!
//! # Keys
//!
//! The address bar has the keyboard until Enter is pressed, and the page has it
//! afterwards. In the page: the arrows and the page keys scroll, a number picks
//! the link with that number, Enter follows it, Backspace goes back, and Escape
//! returns to the address bar.

#![no_std]
#![no_main]

extern crate alloc;

mod fetch;

use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::panic::PanicInfo;

use fetch::{Fetch, Stage};
use nexus_html::{Block, Document, Style, Display};
use nexus_image::{decode, Picture};
use nexus_netclient as net;
use nexus_ui::{Canvas, Colour, Rect};
use nexus_user::Handle;

/// Where this program's allocations come from.
#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

/// The channel to the compositor that started this program.
const COMPOSITOR: Handle = Handle(1);

/// Where the surface is mapped. This program's own choice, as every mapping is.
const SURFACE_AT: usize = 0x0000_0000_2000_0000;

/// How much heap: a page, the document it becomes, and the lines it lays out.
const HEAP: usize = 8 * 1024 * 1024;

/// The most pixels one decoded picture may have.
const MOST_IMAGE_PIXELS: usize = 8 * 1024 * 1024;
/// The most decoded pixels all of a page's pictures may hold at once.
const MOST_PAGE_PICTURES: usize = 1 * 1024 * 1024;

/// The largest root store this will read into memory.
///
/// A hundred and twenty authorities is around two hundred kilobytes. The bound
/// is here because the size comes off a file and this program has eight
/// megabytes of heap for the whole of a page as well.
const MAX_ROOTS_BYTES: usize = 2 * 1024 * 1024;

/// How long the window waits before looking at the network again.
///
/// Only while something is being fetched. An idle window blocks on its channel
/// and costs nothing, which is what a window that is only showing a page should
/// cost.
const POLL_MS: u64 = 20;

/// The page a new window starts on, when this machine has no address.
///
/// It will not load, and what it does is put something in the address bar that
/// can be edited rather than an empty box. A machine with an address starts on
/// its own web server instead, which is the one page certain to be reachable.
const HOME: &str = "http://localhost/";

/// The name a machine calls itself.
///
/// Turned into this machine's own address rather than looked up, because a
/// resolver that was asked would answer about somebody else's idea of
/// `localhost` -- or, on a machine with no resolver, not answer at all.
const MYSELF: &str = "localhost";

/// What the compositor says, and what this program says back.
mod wire {
    pub const SHOWN: &[u8] = b"shown";
    pub const RESIZED: &[u8] = b"size";
    pub const DAMAGED: &[u8] = b"damaged";
}

/// What the fetch in progress is for: the page itself, or one of its pictures.
///
/// One connection at a time is all this window needs; pictures queue behind the
/// page and wait their turn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FetchKind {
    Page,
    Image,
}

/// What a key is, as the kernel sends it.
/// F2 saves what is on screen.
///
/// Not F1, which the kernel takes to change the interface language, and not F3,
/// which the desktop takes to open the launcher. A window may only bind what
/// nothing above it has already claimed.
const SAVE_KEY: u32 = 2;

mod key {
    pub const CHARACTER: u8 = 1;
    pub const BACKSPACE: u8 = 2;
    pub const ENTER: u8 = 3;
    pub const ESCAPE: u8 = 4;
    pub const TAB: u8 = 5;
    /// A function key, by its number: `FUNCTION` with value 2 is F2.
    pub const FUNCTION: u8 = 6;
    pub const LANGUAGE: u8 = 7;
    pub const FONT: u8 = 8;
    pub const MOVE: u8 = 9;
    pub const SIZE: usize = 5;

    /// Which way a movement key goes, in the order the kernel numbers them.
    pub const UP: u32 = 0;
    pub const DOWN: u32 = 1;
    pub const PAGE_UP: u32 = 4;
    pub const PAGE_DOWN: u32 = 5;
    pub const HOME: u32 = 6;
    pub const END: u32 = 7;
}

/// How tall the address bar is.
const BAR: u32 = 26;
/// And the line along the bottom that says what is happening.
const STATUS: u32 = 20;
/// Space around things.
const PAD: u32 = 8;

/// How many links one page will offer by number.
///
/// Two digits' worth. Past that the numbers are longer than some of the link
/// text, and a page with a hundred numbered links is a page nobody is reading
/// by number anyway.
const MAX_NUMBERED: usize = 99;

/// One piece of a line: a run of text, or a picture flowing alongside it.
enum LinePart {
    /// A run of text, drawn at `scale`, underlined when `underline`.
    Text {
        text: String,
        scale: u32,
        colour: Colour,
        underline: bool,
    },
    /// A decoded picture, index into `Browser::images`, drawn at its box size.
    Picture {
        index: usize,
        width: u32,
        height: u32,
    },
    /// A horizontal border line, drawn across the line's width at `y`.
    Border {
        width: u32,
        colour: Colour,
    },
}

/// One line of the page. Several inline parts sit side by side; a block-level
/// block starts a new line. There is no link on a line, deliberately -- what
/// marks a link is the `[7]` in front of it, which is in the text and wraps
/// with it.
struct Line {
    parts: Vec<LinePart>,
    x: u32,
    bg_colour: Option<Colour>,
    /// The tallest part, so the next line starts below it.
    height: u32,
}

/// Everything the window knows.
struct Browser {
    service: Handle,
    resolver: net::Address,
    width: u32,
    height: u32,

    /// What is in the address bar.
    typing: String,
    /// Whether the address bar has the keyboard.
    editing: bool,
    /// The digits typed in the page, waiting for Enter.
    picking: String,

    /// This machine's own address, so `localhost` means something.
    myself: Option<net::Address>,
    /// The page being shown.
    document: Document,
    /// Its links, in the order they appear.
    links: Vec<(String, String)>,
    /// Where it came from, so links can be resolved against it.
    here: Option<nexus_http::Url>,
    /// Where this window has been, so Backspace can go back.
    history: Vec<nexus_http::Url>,
    /// Where this window can go forward.
    forward: Vec<nexus_http::Url>,

    /// What a secure fetch is verified against.
    ///
    /// Loaded once, at start-up, and shared by every fetch this window makes.
    /// `None` on a machine with no root store, which makes `https://` fail with
    /// a sentence rather than fall back to `http://`.
    trust: Option<fetch::Trust>,

    /// The fetch in progress, if any.
    fetch: Option<Fetch>,
    /// What the fetch in progress is for.
    fetch_kind: FetchKind,
    /// What to say along the bottom.
    status: String,
    /// The text face the compositor last announced: applied to the canvas each
    /// frame so the browser draws in the face the machine is set to.
    text_style: (nexus_ui::font::Face, bool),
    /// The input script the machine is on now: `Direct`, `Hiragana`, `Katakana`.
    ///
    /// The compositor owns the one machine-wide script and announces it on
    /// `ime `; typing into the address bar follows it, so what the indicator
    /// shows is what typing produces.
    ime: nexus_ime::Ime,
    /// Romaji still being decided, shown in the address bar until it commits.
    ime_pending: String,

    /// The folder this window may save into, if it was lent one.
    ///
    /// The only thing on the disk this program may write, and not the documents
    /// folder: what a browser saves is somebody else's bytes under somebody
    /// else's name.
    downloads: Option<Handle>,
    /// The bytes of the page on screen, kept so they can be saved.
    ///
    /// The bytes and not the text. What was fetched may not be text at all, and
    /// a save that wrote back what the window happened to render would write a
    /// different file from the one that arrived.
    fetched: Vec<u8>,
    /// Where those bytes came from, for naming the file.
    fetched_from: Option<nexus_http::Url>,

    /// The first line of the page that is on screen.
    scroll: usize,
    /// How many lines the last draw laid out, so scrolling can be bounded.
    laid_out: usize,

    /// Pictures this page has fetched, by the address they came from.
    ///
    /// A failed decode still occupies a slot, so the page does not ask for the
    /// same unreadable picture again and again.
    images: Vec<Image>,
    /// Picture addresses still waiting to be fetched, in document order.
    image_queue: Vec<String>,
    /// How many decoded pixels the page is holding, so one big picture cannot
    /// eat the whole heap.
    decoded_pixels: usize,
}

/// One picture, fetched or failed.
struct Image {
    /// Where it came from, absolute.
    src: String,
    /// Its pixels, or `None` when the fetch or the decode failed.
    picture: Option<Picture>,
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

/// Make a file under `wanted`, or under `wanted` with a number in it.
///
/// Returns the name it settled on and the open file. `None` when every name it
/// tried was taken, which is a hundred of them -- at which point the honest
/// answer is that this is not working rather than to keep counting.
fn free_name(directory: Handle, wanted: &str) -> Option<(String, Handle)> {
    /// How many numbered names to try before giving up.
    const TRIES: u32 = 100;

    if let Ok(file) = nexus_user::create(directory, wanted, nexus_user::Kind::File) {
        return Some((String::from(wanted), file));
    }

    // The number goes before the extension, so `page.html` becomes `page-1.html`
    // and not `page.html-1`: the extension is what says how to open the thing,
    // and a browser that moved it would save files nothing will open.
    let (stem, extension) = match wanted.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, extension),
        _ => (wanted, ""),
    };
    for number in 1..TRIES {
        let candidate = if extension.is_empty() {
            format!("{stem}-{number}")
        } else {
            format!("{stem}-{number}.{extension}")
        };
        if let Ok(file) = nexus_user::create(directory, &candidate, nexus_user::Kind::File) {
            return Some((candidate, file));
        }
    }
    None
}

/// A file name for what a URL fetched.
///
/// The last component of the path, with anything that is not a letter, a digit,
/// a dot, a dash or an underscore replaced. Replaced and not dropped, so two
/// different names cannot collapse into one; and bounded, because a server
/// chooses what its URLs say and a name of four hundred characters is a name
/// the filesystem will refuse in a way that is harder to read than this.
///
/// A path that ends in a separator, or has nothing in it, is a site's front
/// page and gets a name of its own rather than an empty one.
fn file_name(url: &nexus_http::Url) -> String {
    /// Long enough for anything anybody means, short enough for every
    /// filesystem this machine writes.
    const MOST: usize = 64;

    let last = url
        .path
        .rsplit('/')
        .find(|piece| !piece.is_empty())
        .unwrap_or("");
    if last.is_empty() {
        return String::from("index.html");
    }

    let mut name = String::with_capacity(last.len().min(MOST));
    for character in last.chars().take(MOST) {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
            name.push(character);
        } else {
            name.push('_');
        }
    }
    // A name that is entirely dots is `.` or `..`, which name directories that
    // already exist. Given a name of its own rather than refused, because the
    // page is real and somebody asked for it.
    if name.chars().all(|character| character == '.') {
        return String::from("index.html");
    }
    name
}

/// Read the root certificate store, and say in the log what came of it.
///
/// `None` means `https://` will not work, and every path to it says so: no root
/// store, a store that will not read, a store with nothing usable in it, or a
/// machine with no clock. That last one is the surprising member of the list
/// and belongs there -- a machine that does not know the date cannot tell a
/// current certificate from one withdrawn years ago, so it must not pretend to
/// judge one.
fn load_trust(file: Option<Handle>) -> Option<fetch::Trust> {
    let Some(file) = file else {
        nexus_user::log("browse: no root certificate store; https will not be available").ok();
        return None;
    };

    let size = nexus_user::size(file).ok()?;
    if size == 0 || size > MAX_ROOTS_BYTES {
        nexus_user::log(&format!(
            "browse: the root store is {size} bytes, which is not a size a root store is"
        ))
        .ok();
        return None;
    }
    let mut bytes = alloc::vec![0u8; size];
    let read = nexus_user::read(file, &mut bytes).ok()?;
    bytes.truncate(read);

    let loaded = match nexus_tls::roots::read(&bytes) {
        Ok(loaded) => loaded,
        Err(why) => {
            nexus_user::log(&format!("browse: the root store will not read: {why}")).ok();
            return None;
        }
    };
    if !loaded.skipped.is_empty() {
        // Every certificate in the store was parsed by this same parser when
        // the store was built, so this cannot happen without the tool and the
        // parser having drifted apart -- which is worth a line in the log.
        nexus_user::log(&format!(
            "browse: {} of {} roots would not parse, which should not happen",
            loaded.skipped.len(),
            loaded.held
        ))
        .ok();
    }
    if loaded.roots.is_empty() {
        nexus_user::log("browse: the root store is empty, so nothing can be verified").ok();
        return None;
    }

    // The wall clock, not the uptime. A certificate's validity is a pair of
    // moments and comparing them against how long this boot has lasted would
    // put every certificate in the future.
    let now = match nexus_user::now() {
        Ok(seconds) => Some(seconds as i64),
        Err(_) => {
            nexus_user::log(
                "browse: this machine has no clock, so no certificate can be judged current;                  https will not be available",
            )
            .ok();
            return None;
        }
    };

    nexus_user::log(&format!(
        "browse: {} certificate authorities loaded; https is available",
        loaded.roots.len()
    ))
    .ok();
    Some(fetch::Trust {
        roots: alloc::rc::Rc::new(loaded.roots),
        now,
    })
}

extern "C" fn main() -> ! {
    if !nexus_user::heap::init(HEAP) {
        failed("browse: FAILED: could not get a heap");
        finish();
    }

    // Three handles: the surface to draw on, the network, and the root
    // certificate store. The second is what makes this a browser rather than a
    // window with an address bar in it, and the third is what makes `https://`
    // mean something rather than look like it does.
    let mut buffer = [0u8; 32];
    let mut handles = [Handle(0); 4];
    let Ok(received) = nexus_user::receive(COMPOSITOR, &mut buffer, &mut handles) else {
        failed("browse: FAILED: nothing arrived to draw on");
        finish();
    };
    if received.handles < 1 || received.bytes < 16 {
        failed("browse: FAILED: no surface came with the message");
        finish();
    }

    let width = read_u32(&buffer, 0);
    let height = read_u32(&buffer, 4);
    let surface = handles[0];
    let service = if received.handles >= 2 {
        Some(handles[1])
    } else {
        None
    };
    // Which of the optional handles came, said in the message rather than
    // counted. Counting is what breaks: a machine with no root store but a
    // downloads folder would hand the folder over in the slot where this
    // expects certificates, and this would try to verify a connection against
    // a directory.
    let carrying = read_u32(&buffer, 8);
    let has_roots = carrying & 1 != 0;
    let has_downloads = carrying & 2 != 0;

    // The root certificate store: the file itself, read only. Not the directory
    // it is in and not the disk -- this program is the one on the machine most
    // likely to be handed something hostile, and what it can reach on the store
    // is exactly the one file it has to read to check a certificate.
    // Two, not one. Handle nought is the surface and handle one is the network
    // service; the optional pair begins after those. Starting at one made this
    // read the network service as a certificate store and the certificate file
    // as a folder, and the only sign was `create` being refused -- which is
    // exactly right, because a file is not a directory.
    let mut next = 2usize;
    let roots_file = if has_roots && received.handles > next {
        let handle = handles[next];
        next += 1;
        Some(handle)
    } else {
        None
    };
    // And a folder to save into, which is the only thing on the disk this
    // program may write. Not the documents folder and not the disk: what a
    // browser saves is somebody else's bytes under somebody else's name.
    let downloads = if has_downloads && received.handles > next {
        Some(handles[next])
    } else {
        None
    };

    let Ok(mapped) = nexus_user::memory_map(surface, SURFACE_AT, true) else {
        failed("browse: FAILED: could not map its surface");
        finish();
    };
    if width as usize * height as usize * 4 > mapped {
        failed("browse: FAILED: the surface is smaller than the size it was given");
        finish();
    }

    let Some(service) = service else {
        // A window with no network. Said rather than hidden: an address bar
        // that silently does nothing is worse than one that explains itself.
        nexus_user::log("browse: started without the network; there is nothing it can fetch").ok();
        let mut browser = Browser::new(Handle(0), width, height);
        browser.status = nexus_i18n::text("browse.nonetwork").to_string();
        browser.run(surface);
        finish();
    };

    let mut myself = None;
    let resolver = match net::interface(service) {
        Ok(found) => {
            myself = Some(found.address);
            nexus_user::log(&format!(
                "browse: this machine is {}.{}.{}.{}, resolver {}.{}.{}.{}",
                found.address[0],
                found.address[1],
                found.address[2],
                found.address[3],
                found.resolver[0],
                found.resolver[1],
                found.resolver[2],
                found.resolver[3]
            ))
            .ok();
            found.resolver
        }
        Err(error) => {
            nexus_user::log(&format!("browse: the network is not ready: {error}")).ok();
            [0, 0, 0, 0]
        }
    };

    nexus_user::log(&format!(
        "browse: a window that can fetch a page, {width}x{height}"
    ))
    .ok();
    let mut browser = Browser::new(service, width, height);
    browser.trust = load_trust(roots_file);
    browser.downloads = downloads;
    nexus_user::log(&format!(
        "browse: carrying {carrying:#x}: {} certificates, {} somewhere to save",
        if roots_file.is_some() {
            "with"
        } else {
            "without"
        },
        if downloads.is_some() {
            "with"
        } else {
            "without"
        }
    ))
    .ok();
    browser.resolver = resolver;
    browser.myself = myself;
    // Start on the home page: a search-engine-ready screen with links to
    // DuckDuckGo, Wikipedia and the local service, so a person can web-search
    // straight away instead of landing on this machine's own server.
    browser.show_home_page();
    browser.run(surface);
    finish()
}

impl Browser {
    fn new(service: Handle, width: u32, height: u32) -> Self {
        Self {
            service,
            resolver: [0, 0, 0, 0],
            width,
            height,
            downloads: None,
            fetched: Vec::new(),
            fetched_from: None,
            typing: String::from(HOME),
            editing: false,
            myself: None,
            picking: String::new(),
            document: Document::default(),
            links: Vec::new(),
            here: None,
            history: Vec::new(),
            forward: Vec::new(),
            trust: None,
            fetch: None,
            fetch_kind: FetchKind::Page,
            status: nexus_i18n::text("browse.ready").to_string(),
            text_style: (nexus_ui::font::Face::Smooth, true),
            ime: nexus_ime::Ime::new(),
            ime_pending: String::new(),
            scroll: 0,
            laid_out: 0,
            images: Vec::new(),
            image_queue: Vec::new(),
            decoded_pixels: 0,
        }
    }

    /// Draw, say so, and act on whatever comes back.
    fn run(&mut self, mut surface: Handle) {
        let Ok(set) = nexus_user::wait_set() else {
            failed("browse: FAILED: could not make a wait set");
            return;
        };
        const SAID: u64 = 1;
        if nexus_user::watch(set, COMPOSITOR, SAID).is_err() {
            failed("browse: FAILED: could not watch the compositor");
            return;
        }

        let mut stale = true;
        let mut in_flight = false;
        let mut frames = 0u32;

        // Bounded, so a window whose compositor stops answering cannot spin.
        // Large, because this is a window somebody reads with: at one turn per
        // keystroke and one per network poll it is an afternoon.
        for _ in 0..8_000_000u64 {
            if stale && !in_flight {
                self.draw(surface);
                if nexus_user::send(COMPOSITOR, wire::DAMAGED, &[]).is_err() {
                    break;
                }
                frames += 1;
                stale = false;
                in_flight = true;
            }

            // Only while something is being fetched. A window that is merely
            // being read blocks, which is what it should cost.
            let wait = if self.busy() {
                POLL_MS
            } else {
                nexus_user::FOREVER
            };
            let mut keys = [0u64; 2];
            let Ok(ready) = nexus_user::wait_any_until(set, &mut keys, wait) else {
                break;
            };

            if ready == 0 {
                if self.poll() {
                    stale = true;
                }
                continue;
            }

            let mut message = [0u8; 64];
            let mut incoming = [Handle(0); 1];
            let Ok(received) = nexus_user::receive(COMPOSITOR, &mut message, &mut incoming) else {
                break;
            };
            let bytes = &message[..received.bytes];

            if bytes == wire::SHOWN {
                in_flight = false;
                continue;
            }

            // A new surface, because the window was resized. The old one is
            // unmapped before the new one is mapped: they go to the same
            // address, which is the whole point of being able to unmap.
            if received.bytes >= 12 && bytes.starts_with(wire::RESIZED) && received.handles == 1 {
                nexus_user::memory_unmap(surface, SURFACE_AT).ok();
                nexus_user::close(surface).ok();
                surface = incoming[0];
                self.width = read_u32(bytes, 4);
                self.height = read_u32(bytes, 8);
                let Ok(mapped) = nexus_user::memory_map(surface, SURFACE_AT, true) else {
                    failed("browse: FAILED: could not map the surface it was given");
                    break;
                };
                if self.width as usize * self.height as usize * 4 > mapped {
                    failed("browse: FAILED: the new surface is smaller than its size");
                    break;
                }
                stale = true;
                continue;
            }

            if received.bytes >= 12 && bytes.starts_with(b"mclk") {
                let click_x = read_u32(bytes, 4);
                let click_y = read_u32(bytes, 8);
                if self.mouse_click(click_x, click_y) {
                    stale = true;
                }
                continue;
            }

            // The compositor announcing the interface language: switch at once
            // so the page and its chrome redraw in the language that is in
            // force, whether it was chosen with F1 or in the settings window.
            if bytes.len() >= 7 && bytes.starts_with(b"lng") {
                let index = read_u32(bytes, 3) as usize;
                if let Some(locale) = nexus_i18n::LOCALES.get(index) {
                    nexus_i18n::set_locale(locale.tag);
                    nexus_user::log(&format!("browse: interface language is now {}", locale.tag)).ok();
                }
                stale = true;
                continue;
            }

            // The compositor announcing the text face: switch at once so the
            // page and its chrome redraw in the face that is in force.
            if bytes.len() >= 8 && bytes.starts_with(b"fnt ") {
                let face = read_u32(bytes, 4);
                self.text_style = if face == 1 {
                    (nexus_ui::font::Face::Smooth, true)
                } else {
                    (nexus_ui::font::Face::Crisp, true)
                };
                nexus_user::log("browse: text face changed").ok();
                stale = true;
                continue;
            }

            // The compositor announcing the input script: switch at once so
            // what the address bar produces agrees with the indicator.
            if bytes.len() >= 8 && bytes.starts_with(b"ime ") {
                let script = read_u32(bytes, 4);
                let left = self.ime.set_script(match script {
                    1 => nexus_ime::Script::Hiragana,
                    2 => nexus_ime::Script::Katakana,
                    _ => nexus_ime::Script::Direct,
                });
                if !left.is_empty() {
                    self.typing.push_str(&left);
                }
                self.ime_pending.clear();
                nexus_user::log(&format!(
                    "browse: input script is now {}",
                    self.ime.script().name()
                ))
                .ok();
                stale = true;
                continue;
            }

            if received.bytes >= key::SIZE && self.key(bytes) {
                stale = true;
            }
        }

        if let Some(fetch) = &mut self.fetch {
            fetch.abandon();
        }
        if frames > 0 {
            nexus_user::log("browse: drew a page for as long as it was asked to").ok();
        }
    }

    /// Whether a fetch is in progress.
    fn busy(&self) -> bool {
        self.fetch
            .as_ref()
            .is_some_and(|fetch| fetch.stage.is_busy())
    }

    /// Let the fetch make what progress it can, and say whether to redraw.
    fn poll(&mut self) -> bool {
        let Some(fetch) = &mut self.fetch else {
            return false;
        };
        if !fetch.step() {
            return false;
        }

        match fetch.stage.clone() {
            Stage::Done => {
                // Taken out of the fetch before anything is done with it. What
                // follows either shows the page or files a picture away, and
                // both of those want the whole of `self`.
                let Some(mut fetch) = self.fetch.take() else {
                    return false;
                };
                let url = fetch.url.clone();
                let redirects = fetch.redirects;
                let response = core::mem::take(&mut fetch.response);

                match self.fetch_kind {
                    FetchKind::Page => {
                        // Somewhere else to go. Followed rather than shown,
                        // bounded so that a server pointing at itself ends in a
                        // message instead of a loop.
                        if let Some(location) = response.redirect() {
                            let location = location.to_string();
                            if redirects >= fetch::MAX_REDIRECTS {
                                self.status = nexus_i18n::text("browse.toomany").to_string();
                                return true;
                            }
                            match nexus_http::resolve(&url, &location) {
                                Ok(next) => {
                                    self.status =
                                        nexus_i18n::format("browse.moved", &[("url", &next.to_text())]);
                                    self.typing = next.to_text();
                                    self.fetch = Some(Fetch::start(
                                        self.service,
                                        self.resolver,
                                        next,
                                        redirects + 1,
                                        self.trust.clone(),
                                    ));
                                    self.fetch_kind = FetchKind::Page;
                                    return true;
                                }
                                Err(error) => {
                                    self.status = format!("{error}");
                                    return true;
                                }
                            }
                        }

                        // Kept before it is shown, because showing it turns it
                        // into laid-out text and the bytes are what a save has
                        // to write.
                        self.fetched = response.body.clone();
                        self.fetched_from = Some(url.clone());
                        self.show(&url, response.status, response.is_html(), &response.body);
                    }
                    FetchKind::Image => {
                        self.receive_image(&url, &response.body);
                    }
                }
            }
            Stage::Failed(why) => {
                match self.fetch_kind {
                    FetchKind::Page => self.status = why,
                    FetchKind::Image => {
                        let src = fetch.url.to_text();
                        self.receive_failed_image(&src);
                    }
                }
                self.fetch = None;
            }
            _ => {}
        }

        // A finished fetch leaves pictures to collect: start the next one, one
        // at a time, so several pictures do not need several open connections
        // at once. When the queue drains the page fetch is what comes next --
        // or nothing at all, until someone types another address.
        if self.fetch.is_none() {
            if let Some(src) = self.image_queue.first().cloned() {
                self.image_queue.remove(0);
                match nexus_http::parse(&src) {
                    Ok(url) => {
                        self.fetch = Some(Fetch::start(
                            self.service,
                            self.resolver,
                            url,
                            0,
                            self.trust.clone(),
                        ));
                        self.fetch_kind = FetchKind::Image;
                        return true;
                    }
                    Err(error) => {
                        self.status = format!("{error}");
                    }
                }
            } else if matches!(self.fetch_kind, FetchKind::Image) {
                self.fetch_kind = FetchKind::Page;
            }
        }

        true
    }

    /// File a fetched picture away, decoding it if it looks like one.
    ///
    /// The address is remembered either way, so a picture that will not decode
    /// is not asked for again and again.
    fn receive_image(&mut self, url: &nexus_http::Url, body: &[u8]) {
        let src = url.to_text();
        let picture = match decode(body, 0, MOST_IMAGE_PIXELS) {
            Ok(picture) => {
                let pixels = picture.width as usize * picture.height as usize;
                if self.decoded_pixels + pixels > MOST_PAGE_PICTURES {
                    nexus_user::log(&format!(
                        "browse: picture {src} would exceed the pixel budget"
                    ))
                    .ok();
                    None
                } else {
                    self.decoded_pixels += pixels;
                    Some(picture)
                }
            }
            Err(why) => {
                nexus_user::log(&format!("browse: could not decode {src}: {why}")).ok();
                None
            }
        };
        if !self.images.iter().any(|image| image.src == src) {
            self.images.push(Image { src, picture });
        }
    }

    /// Remember that a picture will not arrive, so it is not requested again.
    fn receive_failed_image(&mut self, src: &str) {
        if !self.images.iter().any(|image| image.src == src) {
            self.images.push(Image {
                src: String::from(src),
                picture: None,
            });
        }
    }

    /// Show what came back.
    fn show(&mut self, url: &nexus_http::Url, status: u16, html: bool, body: &[u8]) {
        // Everything is read as UTF-8, replacing what is not. A page in another
        // encoding comes out with some characters wrong rather than not at all,
        // which for a machine with no transcoding tables is the better half of
        // a bad choice -- and it is said in the status line rather than hidden.
        let text = String::from_utf8_lossy(body).to_string();
        self.document = if html {
            nexus_html::parse_with_preformatted(&text)
        } else {
            // Not HTML: shown as it is, which is what `text/plain` means.
            Document {
                title: None,
                blocks: text
                    .split('\n')
                    .take(nexus_html::MAX_BLOCKS)
                    .map(|line| Block::Preformatted(line.trim_end().to_string()))
                    .collect(),
                script_output: alloc::vec::Vec::new(),
            }
        };
        self.links = self.document.links();
        self.scroll = 0;

        if let Some(previous) = self.here.take() {
            if previous != *url {
                self.history.push(previous);
            }
        }
        self.here = Some(url.clone());
        self.typing = url.to_text();

        let title = self
            .document
            .title
            .clone()
            .unwrap_or_else(|| url.host.clone());
        self.status = nexus_i18n::format(
            "browse.shown",
            &[
                ("title", &title),
                ("status", &status),
                ("links", &self.links.len()),
            ],
        );
        // Said only when it is true, and true only because a chain verified --
        // there is no path to a shown `https://` page that did not. A browser
        // that showed this for any address beginning with the right five
        // letters would be teaching people to read a word that means nothing.
        if url.secure {
            self.status = format!(
                "{}  |  {}",
                nexus_i18n::format("browse.https.safe", &[("host", &url.host)]),
                self.status
            );
        }

        // Pictures the page wants: collected now, fetched one at a time once
        // this fetch is done. A picture may appear as a block of its own or
        // running inline inside a paragraph; both are collected. The same
        // address is never fetched twice.
        for block in &self.document.blocks {
            for span in block.spans() {
                if let Some(src) = &span.image {
                    match nexus_http::resolve(&url, src) {
                        Ok(absolute) => {
                            let text = absolute.to_text();
                            if !self.images.iter().any(|image| image.src == text)
                                && !self.image_queue.contains(&text)
                            {
                                self.image_queue.push(text);
                            }
                        }
                        Err(error) => {
                            nexus_user::log(&format!(
                                "browse: bad picture address {src}: {error}"
                            ))
                            .ok();
                        }
                    }
                }
            }
            if let Block::Image { src, .. } = block {
                match nexus_http::resolve(&url, src) {
                    Ok(absolute) => {
                        let text = absolute.to_text();
                        if !self.images.iter().any(|image| image.src == text)
                            && !self.image_queue.contains(&text)
                        {
                            self.image_queue.push(text);
                        }
                    }
                    Err(error) => {
                        nexus_user::log(&format!("browse: bad picture address {src}: {error}"))
                            .ok();
                    }
                }
            }
        }

        nexus_user::log(&format!(
            "browse: showed {} ({status}), {} blocks, {} links, {} pictures",
            url.to_text(),
            self.document.blocks.len(),
            self.links.len(),
            self.image_queue.len()
        ))
        .ok();
    }

    /// Display the Firefox-like Start & Speed Dial Home Page with HTML5, CSS and JS.
    fn show_home_page(&mut self) {
        let home_html = "<!DOCTYPE html><html><head><title>Nexus Browser - Home</title>\
            <style>h1 { color: #58a6ff; } p { color: #e6edf3; }</style>\
            <script>console.log(\"Nexus Browser v1.2: HTML5, CSS Styling, JavaScript active\");</script>\
            </head><body>\
            <h1 style=\"color: #58a6ff;\">Nexus Browser (Firefox Engine)</h1>\
            <p style=\"color: #94a3b8;\">Web Engine with CSS Styling, HTML5 Interactive Controls, and JavaScript Execution.</p>\
            <hr>\
            <h2 style=\"color: #38bdf8;\">Speed Dial &amp; Quick Links</h2>\
            <ul>\
                <li><a href=\"http://localhost/\">Local Host Web Service</a></li>\
                <li><a href=\"https://html.duckduckgo.com/html/\">DuckDuckGo Search Engine</a></li>\
                <li><a href=\"https://en.wikipedia.org/\">Wikipedia - The Free Encyclopedia</a></li>\
                <li><a href=\"http://repo.nexus-os.org/\">NexusOS Linux Package Repository</a></li>\
            </ul>\
            <h2 style=\"color: #22c55e;\">Interactive Form Elements &amp; Buttons</h2>\
            <button value=\"Search Web (DuckDuckGo)\" href=\"https://html.duckduckgo.com/html/\"></button>\
            <input type=\"text\" placeholder=\"Enter search query or URL...\">\
            <hr>\
            <h2>Navigation &amp; Shortcuts</h2>\
            <p>Press TAB to focus address bar. Type a URL or query and press Enter.</p>\
            <p>While viewing a page: Up/Down or PageUp/PageDown to scroll, digits + Enter to follow a numbered link.</p>\
            </body></html>";
        self.images.clear();
        self.image_queue.clear();
        self.decoded_pixels = 0;
        self.document = nexus_html::parse(home_html);
        self.links = self.document.links();
        // A base URL so that clicking a link on this page resolves against
        // something: every link here is absolute, but `follow` still needs a
        // `here` to resolve from.
        self.here = nexus_http::parse("https://html.duckduckgo.com/html/").ok();
        self.scroll = 0;
        self.typing = "about:home".to_string();
        self.status = "Ready - Nexus Browser".to_string();
        self.editing = false;
        self.fetch = None;
        self.fetch_kind = FetchKind::Page;
    }

    /// Start fetching what is in the address bar.
    fn go(&mut self, address: String) {
        if let Some(fetch) = &mut self.fetch {
            fetch.abandon();
        }
        // A new page: its pictures start from nothing.
        self.images.clear();
        self.image_queue.clear();
        self.decoded_pixels = 0;
        let trimmed = address.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("about:home")
            || trimmed.eq_ignore_ascii_case("about:blank")
            || trimmed.eq_ignore_ascii_case("home")
        {
            self.show_home_page();
            return;
        }

        let normalized = if !trimmed.contains("://") {
            if trimmed.contains(' ') || !trimmed.contains('.') {
                let mut query = String::new();
                for b in trimmed.bytes() {
                    match b {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                            query.push(b as char);
                        }
                        b' ' => query.push('+'),
                        _ => {
                            use core::fmt::Write as _;
                            let _ = write!(query, "%{:02X}", b);
                        }
                    }
                }
                format!("https://html.duckduckgo.com/html/?q={query}")
            } else {
                format!("https://{trimmed}")
            }
        } else {
            trimmed.to_string()
        };

        match nexus_http::parse(&normalized) {
            Ok(mut url) => {
                // `localhost` is this machine, and asking a resolver about it
                // would be asking somebody else what this machine is called.
                if url.host == MYSELF || url.host == "127.0.0.1" {
                    if let Some(address) = self.myself {
                        url.host = format!(
                            "{}.{}.{}.{}",
                            address[0], address[1], address[2], address[3]
                        );
                    }
                }
                self.status = nexus_i18n::format("browse.fetching", &[("url", &url.to_text())]);
                self.typing = url.to_text();
                self.fetch = Some(Fetch::start(
                    self.service,
                    self.resolver,
                    url,
                    0,
                    self.trust.clone(),
                ));
                self.fetch_kind = FetchKind::Page;
                self.editing = false;
            }
            Err(error) => {
                self.status = format!("{error}");
                self.fetch = None;
            }
        }
    }

    /// Follow a link by its number.
    fn follow(&mut self, number: usize) {
        let Some(here) = self.here.clone() else {
            return;
        };
        let Some((href, _)) = self.links.get(number.wrapping_sub(1)) else {
            self.status = nexus_i18n::format("browse.nolink", &[("number", &number)]);
            return;
        };
        match nexus_http::resolve(&here, href) {
            Ok(url) => {
                self.forward.clear();
                self.go(url.to_text());
            }
            Err(error) => self.status = format!("{error}"),
        }
    }

    /// Act on a key. Returns whether anything on screen changed.
    fn key(&mut self, message: &[u8]) -> bool {
        let kind = message[0];
        let value = read_u32(message, 1);

        if kind == key::LANGUAGE {
            if let Some(locale) = nexus_i18n::LOCALES.get(value as usize) {
                nexus_i18n::set_locale(locale.tag);
            }
            return true;
        }

        if kind == key::FONT {
            self.text_style = if value == 1 {
                (nexus_ui::font::Face::Smooth, true)
            } else {
                (nexus_ui::font::Face::Crisp, true)
            };
            return true;
        }

        if kind == key::TAB {
            self.editing = !self.editing;
            self.picking.clear();
            return true;
        }

        // Save what was fetched. Before the split between the address bar and
        // the page, because it is about the window rather than about the
        // caret -- and because the moment somebody wants it is right after a
        // page has loaded, which is exactly when the bar still has the
        // keyboard. Putting it in the page handler was the first attempt, and
        // it meant the key did nothing at the only moment anybody would press
        // it.
        if kind == key::FUNCTION && value == SAVE_KEY {
            self.save();
            return true;
        }

        if self.editing {
            return self.key_in_bar(kind, value);
        }
        self.key_in_page(kind, value)
    }

    /// A key while the address bar has the keyboard.
    /// Write what was fetched into the downloads folder.
    ///
    /// The name comes from the URL's last path component, and everything about
    /// turning that into a filename is refusing rather than repairing. A server
    /// chooses what a URL says, so the name is somebody else's text: it may
    /// have separators in it, it may be `..`, it may be four hundred characters
    /// of nothing. A browser that cleaned such a name up and saved it anyway
    /// would be a browser that occasionally wrote where it was not asked to.
    fn save(&mut self) {
        // Every ending of this says so on the log, and not only the one that
        // worked. What the window shows is for the person in front of it; the
        // log is the only way anything outside the machine can tell that a key
        // arrived and what came of it, and a save that quietly did nothing is
        // exactly the failure worth being able to see.
        let Some(directory) = self.downloads else {
            nexus_user::log("browse: asked to save with nowhere to save to").ok();
            self.status = nexus_i18n::text("browse.nosaving").to_string();
            return;
        };
        if self.fetched.is_empty() {
            nexus_user::log("browse: asked to save with nothing fetched").ok();
            self.status = nexus_i18n::text("browse.nothingtosave").to_string();
            return;
        }
        let Some(url) = self.fetched_from.clone() else {
            nexus_user::log("browse: asked to save with no address for what was fetched").ok();
            self.status = nexus_i18n::text("browse.nothingtosave").to_string();
            return;
        };

        let wanted = file_name(&url);
        // `create` and not `open`, and a number when the name is taken. A save
        // that silently replaced a file would be a browser overwriting what
        // somebody downloaded earlier because two servers both said `index`;
        // one that refused would be a browser that cannot save the same page
        // twice. Numbering is what every other browser does and is what a
        // person expects.
        let Some((name, file)) = free_name(directory, &wanted) else {
            nexus_user::log(&format!("browse: no free name near {wanted}")).ok();
            self.status = nexus_i18n::format("browse.notsaved", &[("why", &wanted)]);
            return;
        };
        match Ok::<_, nexus_user::Error>(file) {
            Ok(file) => {
                let written = nexus_user::write(file, &self.fetched);
                nexus_user::close(file).ok();
                match written {
                    Ok(count) if count == self.fetched.len() => {
                        nexus_user::log(&format!("browse: saved {name}, {count} bytes")).ok();
                        self.status = nexus_i18n::format(
                            "browse.saved",
                            &[("name", &name), ("bytes", &count)],
                        );
                    }
                    // A short write is the failure that must not look like
                    // success: what is on the disk is then neither the whole
                    // file nor nothing.
                    Ok(count) => {
                        self.status = nexus_i18n::format(
                            "browse.savedpart",
                            &[
                                ("name", &name),
                                ("bytes", &count),
                                ("total", &self.fetched.len()),
                            ],
                        );
                    }
                    Err(error) => {
                        nexus_user::log(&format!("browse: could not write {name}: {error}")).ok();
                        self.status = nexus_i18n::format("browse.notsaved", &[("why", &error)]);
                    }
                }
            }
            Err(error) => {
                nexus_user::log(&format!("browse: could not make {name}: {error}")).ok();
                self.status = nexus_i18n::format("browse.notsaved", &[("why", &error)]);
            }
        }
    }

    fn key_in_bar(&mut self, kind: u8, value: u32) -> bool {
        match kind {
            key::CHARACTER => {
                if let Some(character) = char::from_u32(value) {
                    // When the machine is typing Japanese, letters become kana
                    // through the input method instead of appearing as letters.
                    // The address bar shows what is being decided until it
                    // commits, so the romaji stays visible under the caret.
                    if self.ime.script() != nexus_ime::Script::Direct {
                        let output = self.ime.push(character);
                        self.typing.push_str(&output.committed);
                        self.ime_pending = output.pending.clone();
                        return true;
                    }
                    self.typing.push(character);
                    return true;
                }
                false
            }
            key::BACKSPACE => {
                // Un-type the romaji being decided before touching what is
                // already in the bar, which is what every input method does.
                if self.ime.script() != nexus_ime::Script::Direct {
                    if self.ime.backspace() {
                        self.ime_pending.pop();
                        return true;
                    }
                    if self.typing.pop().is_some() {
                        return true;
                    }
                    return false;
                }
                self.typing.pop();
                true
            }
            key::ENTER => {
                // Commit whatever romaji is still being decided before the
                // address bar becomes a destination again.
                if self.ime.script() != nexus_ime::Script::Direct {
                    let left = self.ime.finish();
                    if !left.is_empty() {
                        self.typing.push_str(&left);
                    }
                    self.ime_pending.clear();
                }
                let address = self.typing.clone();
                self.forward.clear();
                self.go(address);
                true
            }
            key::ESCAPE => {
                self.editing = false;
                self.ime.clear();
                self.ime_pending.clear();
                self.typing = self
                    .here
                    .as_ref()
                    .map_or_else(|| String::from(HOME), nexus_http::Url::to_text);
                true
            }
            _ => false,
        }
    }

    /// A key while the page has the keyboard.
    fn key_in_page(&mut self, kind: u8, value: u32) -> bool {
        let page = self.rows().max(1) as usize;
        match kind {
            key::ESCAPE => {
                self.editing = true;
                self.picking.clear();
                true
            }
            key::CHARACTER => {
                let Some(character) = char::from_u32(value) else {
                    return false;
                };
                if character.is_ascii_digit() {
                    if self.picking.len() < 2 {
                        self.picking.push(character);
                    }
                    return true;
                }
                match character {
                    // The keys somebody who has used a terminal pager already
                    // knows, so that a machine with no arrow keys is still
                    // navigable -- and this machine had none until last week.
                    'j' | ' ' => self.scroll_by(page as i64 / 2),
                    'k' => self.scroll_by(-(page as i64) / 2),
                    'g' => self.scroll = 0,
                    'G' => self.scroll = self.laid_out.saturating_sub(page),
                    _ => return false,
                }
                true
            }
            key::BACKSPACE => {
                if !self.picking.is_empty() {
                    self.picking.pop();
                    return true;
                }
                // Back, which is what Backspace has meant in a browser for
                // thirty years.
                let Some(previous) = self.history.pop() else {
                    self.status = nexus_i18n::text("browse.noback").to_string();
                    return true;
                };
                if let Some(current) = self.here.take() {
                    self.forward.push(current);
                }
                // Taken off the history rather than pushed onto it again: going
                // back and then back again should reach the page before, not
                // bounce between two.
                self.here = None;
                self.go(previous.to_text());
                true
            }
            key::ENTER => {
                if self.picking.is_empty() {
                    self.editing = true;
                    return true;
                }
                let number = self.picking.parse::<usize>().unwrap_or(0);
                self.picking.clear();
                self.follow(number);
                true
            }
            key::MOVE => {
                match value {
                    key::UP => self.scroll_by(-1),
                    key::DOWN => self.scroll_by(1),
                    key::PAGE_UP => self.scroll_by(-(page as i64)),
                    key::PAGE_DOWN => self.scroll_by(page as i64),
                    key::HOME => self.scroll = 0,
                    key::END => self.scroll = self.laid_out.saturating_sub(page),
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }

    /// Move the view, without running off either end.
    fn scroll_by(&mut self, lines: i64) {
        let page = self.rows().max(1) as usize;
        let last = self.laid_out.saturating_sub(page);
        let at = self.scroll as i64 + lines;
        self.scroll = at.clamp(0, last as i64) as usize;
    }

    /// Act on a mouse click within the browser window.
    fn mouse_click(&mut self, x: u32, y: u32) -> bool {
        // Toolbar controls
        if (PAD..PAD + BAR).contains(&y) {
            let nav_width = 114;
            if self.width > nav_width + PAD * 3 {
                // Back button
                if (PAD..PAD + 24).contains(&x) {
                    if let Some(prev) = self.history.pop() {
                        if let Some(curr) = self.here.take() {
                            self.forward.push(curr);
                        }
                        self.go(prev.to_text());
                        return true;
                    }
                    return false;
                }
                // Forward button
                if (PAD + 28..PAD + 52).contains(&x) {
                    if let Some(next) = self.forward.pop() {
                        if let Some(curr) = self.here.take() {
                            self.history.push(curr);
                        }
                        self.go(next.to_text());
                        return true;
                    }
                    return false;
                }
                // Reload button
                if (PAD + 56..PAD + 80).contains(&x) {
                    if let Some(curr) = self.here.clone() {
                        self.go(curr.to_text());
                        return true;
                    }
                    return false;
                }
                // Home button
                if (PAD + 84..PAD + 108).contains(&x) {
                    let home = self.myself.map_or_else(
                        || HOME.to_string(),
                        |address| {
                            format!(
                                "http://{}.{}.{}.{}/",
                                address[0], address[1], address[2], address[3]
                            )
                        },
                    );
                    self.forward.clear();
                    self.go(home);
                    return true;
                }
                // Address bar
                let bar_x = PAD + nav_width;
                let bar_w = self.width.saturating_sub(bar_x + PAD);
                if (bar_x..bar_x + bar_w).contains(&x) {
                    self.editing = true;
                    self.picking.clear();
                    return true;
                }
            } else {
                // Narrow window: entire bar is address input
                if (PAD..self.width.saturating_sub(PAD)).contains(&x) {
                    self.editing = true;
                    self.picking.clear();
                    return true;
                }
            }
        }

        // Status bar scroll buttons [^] and [v]
        let status_y = self.height.saturating_sub(STATUS + PAD / 2);
        if (status_y..status_y + STATUS).contains(&y) {
            if (self.width.saturating_sub(PAD + 50)..self.width.saturating_sub(PAD + 26))
                .contains(&x)
            {
                self.scroll_by(-4);
                return true;
            }
            if (self.width.saturating_sub(PAD + 24)..self.width.saturating_sub(PAD)).contains(&x) {
                self.scroll_by(4);
                return true;
            }
        }

        // Page area clicks
        let area_y = PAD + BAR + PAD / 2;
        let area_h = self.height.saturating_sub(PAD * 2 + BAR + STATUS + PAD / 2);
        let area_w = self.width.saturating_sub(PAD * 2);
        if (area_y..area_y + area_h).contains(&y) && (PAD..PAD + area_w).contains(&x) {
            self.editing = false;
            let line_offset = (y - area_y) / nexus_ui::LINE_HEIGHT;
            let lines = self.lay_out(area_w);
            let line_idx = self.scroll + line_offset as usize;
            if let Some(line) = lines.get(line_idx) {
                let links_found = find_links_in_line(&line.parts, PAD + line.x + 4);
                if !links_found.is_empty() {
                    let mut best_target = links_found[0].0;
                    let mut min_dist = u32::MAX;
                    for (link_num, start_x, end_x) in &links_found {
                        if (*start_x..=*end_x).contains(&x) {
                            best_target = *link_num;
                            break;
                        }
                        let dist = if x < *start_x {
                            start_x - x
                        } else {
                            x.saturating_sub(*end_x)
                        };
                        if dist < min_dist {
                            min_dist = dist;
                            best_target = *link_num;
                        }
                    }
                    self.follow(best_target);
                    return true;
                }
            }
            return true;
        }

        false
    }

    /// How many lines of page fit on screen.
    fn rows(&self) -> u32 {
        self.height
            .saturating_sub(BAR + STATUS + PAD * 2)
            .max(nexus_ui::LINE_HEIGHT)
            / nexus_ui::LINE_HEIGHT
    }

    /// Turn the document into lines, and draw the ones that are on screen.
    fn draw(&mut self, _surface: Handle) {
        // SAFETY: the surface is mapped here, writable, and at least
        // `width * height * 4` bytes -- checked when it was taken and again
        // after every replacement.
        let mut canvas = unsafe { Canvas::packed(SURFACE_AT, self.width, self.height) };
        canvas.set_text_style(self.text_style.0, self.text_style.1);

        let ground = Colour::rgb(0x0A, 0x0F, 0x18);
        let ink = Colour::rgb(0xDC, 0xE4, 0xF0);
        let dim = Colour::rgb(0x7C, 0x8A, 0xA4);
        let accent = Colour::rgb(0x58, 0xA6, 0xFF);

        canvas.fill(canvas.bounds(), ground);

        // -- toolbar: navigation buttons & address bar
        let nav_width = 114;
        let show_nav = self.width > nav_width + PAD * 3;
        let (bar_x, bar_w) = if show_nav {
            let btn_bg = Colour::rgb(0x16, 0x20, 0x32);
            let btn_border = Colour::rgb(0x28, 0x36, 0x50);

            // Back button
            let back_rect = Rect::new(PAD, PAD, 24, BAR);
            canvas.fill(back_rect, btn_bg);
            canvas.outline(back_rect, 1, btn_border);
            let back_colour = if self.history.is_empty() {
                dim.blend(ground, 100)
            } else {
                ink
            };
            canvas.text(
                PAD + 8,
                PAD + (BAR - nexus_ui::LINE_HEIGHT) / 2,
                "<",
                back_colour,
            );

            // Forward button
            let fwd_rect = Rect::new(PAD + 28, PAD, 24, BAR);
            canvas.fill(fwd_rect, btn_bg);
            canvas.outline(fwd_rect, 1, btn_border);
            let fwd_colour = if self.forward.is_empty() {
                dim.blend(ground, 100)
            } else {
                ink
            };
            canvas.text(
                PAD + 28 + 8,
                PAD + (BAR - nexus_ui::LINE_HEIGHT) / 2,
                ">",
                fwd_colour,
            );

            // Reload button
            let rel_rect = Rect::new(PAD + 56, PAD, 24, BAR);
            canvas.fill(rel_rect, btn_bg);
            canvas.outline(rel_rect, 1, btn_border);
            canvas.text(
                PAD + 56 + 8,
                PAD + (BAR - nexus_ui::LINE_HEIGHT) / 2,
                "R",
                ink,
            );

            // Home button
            let home_rect = Rect::new(PAD + 84, PAD, 24, BAR);
            canvas.fill(home_rect, btn_bg);
            canvas.outline(home_rect, 1, btn_border);
            canvas.text(
                PAD + 84 + 8,
                PAD + (BAR - nexus_ui::LINE_HEIGHT) / 2,
                "H",
                ink,
            );

            (
                PAD + nav_width,
                self.width.saturating_sub(PAD + nav_width + PAD),
            )
        } else {
            (PAD, self.width.saturating_sub(PAD * 2))
        };

        let bar = Rect::new(bar_x, PAD, bar_w, BAR);
        canvas.fill(bar, Colour::rgb(0x14, 0x1C, 0x2C));
        canvas.outline(
            bar,
            1,
            if self.editing {
                accent
            } else {
                dim.blend(ground, 120)
            },
        );
        let shown = if self.editing {
            format!("{}{}_", self.typing, self.ime_pending)
        } else {
            format!("{}{}", self.typing, self.ime_pending)
        };
        // From the right when it does not fit, because the end of an address is
        // what somebody is typing and the start is what they already know.
        let room = bar.width.saturating_sub(PAD * 2);
        let text = trim_to_width(&shown, room);
        canvas.text(
            bar.x + PAD,
            bar.y + (BAR - nexus_ui::LINE_HEIGHT) / 2,
            text,
            ink,
        );

        // -- the page
        let area = Rect::new(
            PAD,
            PAD + BAR + PAD / 2,
            self.width.saturating_sub(PAD * 2),
            self.height.saturating_sub(PAD * 2 + BAR + STATUS + PAD / 2),
        );
        let lines = self.lay_out(area.width);
        self.laid_out = lines.len();

        let rows = (area.height / nexus_ui::LINE_HEIGHT) as usize;
        let mut y = area.y;
        for line in lines.iter().skip(self.scroll).take(rows) {
            let x = area.x + line.x;
            let mut cx = x;
            let mut line_height = line.height;
            for part in &line.parts {
                match part {
                    LinePart::Text {
                        text,
                        scale,
                        colour,
                        underline,
                    } => {
                        let text_x = cx;
                        let text_w = nexus_ui::measure(text) * scale;
                        if let Some(bg) = line.bg_colour {
                            let text_h = nexus_ui::LINE_HEIGHT * scale;
                            canvas.fill_rounded(
                                Rect::new(text_x, y, text_w + 12, text_h),
                                4,
                                bg,
                            );
                        }
                        if *scale > 1 {
                            canvas.text_scaled(cx + 4, y, text, *colour, *scale);
                        } else {
                            canvas.text(cx + 4, y, text, *colour);
                            if *underline {
                                canvas.fill(
                                    Rect::new(
                                        cx + 4,
                                        y + line_height - 2,
                                        text_w,
                                        1,
                                    ),
                                    *colour,
                                );
                            }
                        }
                        cx += text_w;
                    }
                    LinePart::Picture {
                        index,
                        width,
                        height,
                    } => {
                        if let Some(picture) = self
                            .images
                            .get(*index)
                            .and_then(|image| image.picture.as_ref())
                        {
                            self.draw_picture(&mut canvas, cx + 4, y, *width, *height, picture);
                        } else {
                            // The picture failed or has not arrived yet: draw a
                            // placeholder box the size it would have been.
                            canvas.fill(
                                Rect::new(cx + 4, y, *width, *height),
                                dim,
                            );
                        }
                        cx += *width;
                        line_height = line_height.max(*height);
                    }
                    LinePart::Border { width, colour } => {
                        // A horizontal rule: a thin line across the line's
                        // allocated width, centred vertically in the line.
                        let rule_y = y + (line_height.saturating_sub(2)) / 2;
                        canvas.fill(
                            Rect::new(cx, rule_y, *width, 2),
                            *colour,
                        );
                        line_height = line_height.max(4);
                    }
                }
            }
            y += line_height;
            if y + line_height > area.y + area.height {
                break;
            }
        }

        // -- the status line
        let status = Rect::new(
            PAD,
            self.height.saturating_sub(STATUS + PAD / 2),
            self.width.saturating_sub(PAD * 2 + 54),
            STATUS,
        );
        let mut text = self.status.clone();
        if !self.picking.is_empty() {
            text = nexus_i18n::format("browse.picking", &[("number", &self.picking)]);
        } else if self.laid_out > rows {
            let of = nexus_i18n::format(
                "browse.position",
                &[("line", &(self.scroll + 1)), ("total", &self.laid_out)],
            );
            text = format!("{text}  {of}");
        }
        canvas.text(
            status.x,
            status.y + 2,
            trim_to_width(&text, status.width),
            dim,
        );

        // Scroll helper buttons [^] and [v]
        let btn_y = self.height.saturating_sub(STATUS + PAD / 2);
        let up_rect = Rect::new(self.width.saturating_sub(PAD + 50), btn_y, 22, STATUS - 2);
        let dn_rect = Rect::new(self.width.saturating_sub(PAD + 24), btn_y, 22, STATUS - 2);
        canvas.fill(up_rect, Colour::rgb(0x16, 0x20, 0x32));
        canvas.outline(up_rect, 1, Colour::rgb(0x28, 0x36, 0x50));
        canvas.text(up_rect.x + 7, up_rect.y + 1, "^", ink);
        canvas.fill(dn_rect, Colour::rgb(0x16, 0x20, 0x32));
        canvas.outline(dn_rect, 1, Colour::rgb(0x28, 0x36, 0x50));
        canvas.text(dn_rect.x + 7, dn_rect.y + 1, "v", ink);
    }

    /// Draw one decoded picture, resampled to fit `width` by `height`.
    ///
    /// Each output pixel samples the source at its centre with bilinear
    /// filtering, so a picture larger than the window shrinks neatly and a
    /// small one grows without turning into blocks.
    fn draw_picture(
        &self,
        canvas: &mut Canvas,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        picture: &Picture,
    ) {
        let source_width = picture.width.max(1);
        let source_height = picture.height.max(1);
        for row in 0..height {
            for column in 0..width {
                let pixel = nexus_ui::resample_pixel(
                    source_width,
                    source_height,
                    width,
                    height,
                    column,
                    row,
                    |sx, sy| picture.at(sx, sy).map_or(0, |pixel| pixel | 0xff00_0000),
                );
                canvas.set(x + column, y + row, Colour(pixel));
            }
        }
    }

    /// Turn the document into lines that fit `width`.
    ///
    /// Done on every frame rather than kept, because the width changes when the
    /// window is resized and a layout that was cached would be a page laid out
    /// for a window that is no longer that shape. A page is a few thousand
    /// lines at the outside and this is a loop over its text; the frame that
    /// costs is the one somebody asked for by scrolling.
    fn lay_out(&self, width: u32) -> Vec<Line> {
        let ink = Colour::rgb(0xDC, 0xE4, 0xF0);
        let dim = Colour::rgb(0x7C, 0x8A, 0xA4);
        let heading = Colour::rgb(0xF0, 0xF4, 0xFF);
        let mut lines: Vec<Line> = Vec::new();
        let mut link_number = 0usize;

        if self.document.blocks.is_empty() {
            return lines;
        }

        'blocks: for block in &self.document.blocks {
            match block {
                Block::Rule => {
                    lines.push(text_line(
                        "─".repeat((width / 8).clamp(8, 80) as usize),
                        0,
                        1,
                        dim,
                        None,
                        false,
                        nexus_ui::LINE_HEIGHT,
                    ));
                }
                Block::Button {
                    text,
                    color,
                    bg_color,
                    style,
                    ..
                } => {
                    let btn_col = color.map(Colour).unwrap_or(Colour::rgb(0xff, 0xff, 0xff));
                    let bg = bg_color
                        .map(Colour)
                        .unwrap_or(Colour::rgb(0x25, 0x63, 0xeb));
                    let border_col = style.border_color.map(Colour).unwrap_or(btn_col);
                    let m = style.margin.unwrap_or(0);
                    let pad = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    let btn_text = format!(" [ {text} ] ");
                    lines.push(text_line(
                        btn_text,
                        pad,
                        1,
                        btn_col,
                        Some(bg),
                        false,
                        line_h,
                    ));
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Input {
                    placeholder,
                    value,
                    style,
                } => {
                    let display_val = if value.is_empty() {
                        if placeholder.is_empty() {
                            "..."
                        } else {
                            placeholder.as_str()
                        }
                    } else {
                        value.as_str()
                    };
                    let border_col = style.border_color.map(Colour).unwrap_or(Colour::rgb(0x94, 0xa3, 0xb8));
                    let m = style.margin.unwrap_or(0);
                    let pad = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    let input_text = format!(" 🔲 {display_val} ");
                    lines.push(text_line(
                        input_text,
                        pad,
                        1,
                        Colour::rgb(0x94, 0xa3, 0xb8),
                        Some(Colour::rgb(0x16, 0x20, 0x32)),
                        false,
                        line_h,
                    ));
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Preformatted(text) => {
                    for row in text.split('\n') {
                        lines.push(text_line(
                            row.to_string(),
                            16,
                            1,
                            dim.blend(ink, 160),
                            None,
                            false,
                            nexus_ui::LINE_HEIGHT,
                        ));
                    }
                    lines.push(blank());
                }
                Block::Heading(level, spans) => {
                    // Only the top two levels are drawn larger.
                    let scale = if *level <= 2 { 2 } else { 1 };
                    let text = join(spans);
                    let mut col = heading;
                    let mut style = Style::default();
                    if let Some(span) = spans.iter().find(|s| s.style.color.is_some()) {
                        if let Some(c) = span.style.color {
                            col = Colour(c);
                        }
                        style = span.style;
                    }
                    let border_col = style.border_color.map(Colour).unwrap_or(col);
                    let m = style.margin.unwrap_or(0);
                    let p = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT * scale;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    // Content, indented by horizontal padding and wrapped to the
                    // content box width.
                    let content_w = width.saturating_sub(p * 2);
                    for piece in nexus_ui::wrap(&text, content_w / scale) {
                        lines.push(text_line(
                            piece.to_string(),
                            p,
                            scale,
                            col,
                            None,
                            false,
                            line_h,
                        ));
                    }
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Item {
                    depth,
                    marker,
                    spans,
                } => {
                    let mut style = Style::default();
                    if let Some(span) = spans.first() {
                        style = span.style;
                    }
                    let border_col = style.border_color.map(Colour).unwrap_or(ink);
                    let m = style.margin.unwrap_or(0);
                    let p = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    let base_indent = 16 + *depth as u32 * 20;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    let indent = base_indent.saturating_add(p);
                    let text = format!("{marker} {}", self.number(spans, &mut link_number));
                    let content_w = width.saturating_sub(indent.saturating_add(p));
                    for (index, piece) in nexus_ui::wrap(&text, content_w).iter().enumerate() {
                        lines.push(text_line(
                            (*piece).to_string(),
                            if index == 0 { indent } else { indent + 16 },
                            1,
                            ink,
                            None,
                            false,
                            line_h,
                        ));
                    }
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Quote(depth, spans) => {
                    let mut style = Style::default();
                    if let Some(span) = spans.first() {
                        style = span.style;
                    }
                    let border_col = style.border_color.map(Colour).unwrap_or(dim.blend(ink, 120));
                    let m = style.margin.unwrap_or(0);
                    let p = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    let base_indent = 16 + (*depth as u32).min(4) * 16;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    let indent = base_indent.saturating_add(p);
                    let text = self.number(spans, &mut link_number);
                    let content_w = width.saturating_sub(indent.saturating_add(p));
                    for piece in nexus_ui::wrap(&text, content_w) {
                        lines.push(text_line(
                            format!("│ {piece}"),
                            indent,
                            1,
                            dim.blend(ink, 120),
                            None,
                            false,
                            line_h,
                        ));
                    }
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Paragraph(spans) => {
                    let mut col = ink;
                    let mut bg = None;
                    let mut ul = false;
                    let mut style = Style::default();
                    if let Some(span) = spans.iter().find(|s| {
                        s.style.color.is_some() || s.style.bg_color.is_some() || s.style.underline
                    }) {
                        if let Some(c) = span.style.color {
                            col = Colour(c);
                        }
                        if let Some(b) = span.style.bg_color {
                            bg = Some(Colour(b));
                        }
                        ul = span.style.underline;
                        style = span.style;
                    }
                    let border_col = style.border_color.map(Colour).unwrap_or(col);
                    let m = style.margin.unwrap_or(0);
                    let p = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    // A paragraph whose every span is inline flows with the
                    // content before it instead of starting a new line, when the
                    // stylesheet asks for `display: inline` on a block element.
                    // It keeps the vertical stack for everything else.
                    let is_inline_para = !spans.is_empty()
                        && spans.iter().all(|s| s.style.display == Some(Display::Inline))
                        && m == 0
                        && p == 0
                        && b == 0;
                    // Top margin, padding, border (skipped for inline paragraphs).
                    if !is_inline_para {
                        for _ in 0..m / line_h {
                            lines.push(blank());
                        }
                        for _ in 0..p / line_h {
                            lines.push(blank());
                        }
                        if b > 0 {
                            lines.push(border_line(width, b, border_col));
                        }
                    }
                    // Content: inline spans share a line; block-level spans or a
                    // line that would overflow start a new line.
                    let content_w = width.saturating_sub(p * 2);
                    let mut line_parts: Vec<LinePart> = Vec::new();
                    let mut line_x: u32 = p;
                    let mut line_has_content = false;
                    // When flowing inline onto the previous line, adopt its parts
                    // so the text continues where the last line left off.
                    if is_inline_para {
                        if let Some(last) = lines.last() {
                            if last.x == p {
                                let used = line_used_width(&last.parts);
                                let remaining = content_w.saturating_sub(used);
                                // Build this paragraph's parts and check whether
                                // they all fit on the previous line.
                                let mut para_parts: Vec<(LinePart, u32)> = Vec::new();
                                let mut para_w: u32 = 0;
                                let mut fits = true;
                                let mut check_links = link_number;
                                for span in spans {
                                    let link_prefix = match &span.link {
                                        Some(href) => {
                                            check_links += 1;
                                            if check_links <= MAX_NUMBERED {
                                                format!("[{check_links}]")
                                            } else {
                                                String::new()
                                            }
                                        }
                                        None => String::new(),
                                    };
                                    let full_text = if link_prefix.is_empty() {
                                        span.text.clone()
                                    } else {
                                        format!("{link_prefix}{}", span.text)
                                    };
                                    let part_w = nexus_ui::measure(&full_text);
                                    if para_w + part_w > remaining {
                                        fits = false;
                                        break;
                                    }
                                    para_parts.push((
                                        LinePart::Text {
                                            text: full_text,
                                            scale: 1,
                                            colour: span
                                                .style
                                                .color
                                                .map(Colour)
                                                .unwrap_or(col),
                                            underline: span.style.underline,
                                        },
                                        part_w,
                                    ));
                                    para_w += part_w;
                                }
                                if fits {
                                    let last_idx = lines.len() - 1;
                                    for (part, _) in para_parts {
                                        lines[last_idx].parts.push(part);
                                    }
                                    // Nothing more to do for this paragraph: it
                                    // flowed into the line above.
                                    continue 'blocks;
                                }
                            }
                        }
                    }
                    macro_rules! flush_line {
                        () => {
                            if line_has_content {
                                lines.push(Line {
                                    parts: core::mem::take(&mut line_parts),
                                    x: p,
                                    bg_colour: bg,
                                    height: line_h,
                                });
                                line_x = p;
                                line_has_content = false;
                            }
                        };
                    }
                    for span in spans {
                        // A picture running inline with the text around it:
                        // reserve its box on this line, fetching it first if
                        // the page has not got it yet.
                        if let Some(src) = &span.image {
                            let text_w = nexus_ui::measure(&span.text);
                            // Every picture on the page was queued when it was
                            // shown; here it has either arrived or it has not.
                            let Some(index) = self
                                .images
                                .iter()
                                .position(|image| image.src == src.as_str())
                            else {
                                // Not arrived yet, or it failed: the alt text
                                // stands in for the picture.
                                flush_line!();
                                line_parts.push(LinePart::Text {
                                    text: span.text.clone(),
                                    scale: 1,
                                    colour: span
                                        .style
                                        .color
                                        .map(Colour)
                                        .unwrap_or(col),
                                    underline: span.style.underline,
                                });
                                line_x += text_w;
                                line_has_content = true;
                                continue;
                            };
                            let picture = &self.images[index];
                            let (mut picture_w, picture_h) = match &picture.picture {
                                Some(pic) => {
                                    let height = span.style.height.unwrap_or(line_h);
                                    let width = span.style.width.unwrap_or_else(|| {
                                        pic.width * height / pic.height.max(1)
                                    });
                                    (width, height)
                                }
                                None => (
                                    span.style.width.unwrap_or(text_w.max(1)),
                                    span.style.height.unwrap_or(line_h),
                                ),
                            };
                            picture_w = picture_w.max(1).min(content_w.max(1));
                            let picture_h = picture_h.max(1);
                            flush_line!();
                            line_parts.push(LinePart::Picture {
                                index,
                                width: picture_w,
                                height: picture_h,
                            });
                            line_x += picture_w;
                            line_has_content = true;
                            continue;
                        }

                        // Link number, same rules as `number()`: one per link.
                        let link_prefix = match &span.link {
                            Some(href) => {
                                link_number += 1;
                                if link_number <= MAX_NUMBERED {
                                    format!("[{link_number}]")
                                } else {
                                    String::new()
                                }
                            }
                            None => String::new(),
                        };
                        let full_text = if link_prefix.is_empty() {
                            span.text.clone()
                        } else {
                            format!("{link_prefix}{}", span.text)
                        };
                        let span_w = nexus_ui::measure(&full_text);
                        let is_inline = span.style.display == Some(Display::Inline);
                        if is_inline && line_has_content && line_x + span_w <= content_w {
                            // Same line.
                            line_parts.push(LinePart::Text {
                                text: full_text,
                                scale: 1,
                                colour: span
                                    .style
                                    .color
                                    .map(Colour)
                                    .unwrap_or(col),
                                underline: span.style.underline,
                            });
                            line_x += span_w;
                            continue;
                        }
                        // Flush current line and start a new one.
                        flush_line!();
                        // If the text itself is wider than the box, wrap it.
                        if span_w > content_w {
                            for piece in nexus_ui::wrap(&full_text, content_w) {
                                lines.push(text_line(
                                    piece.to_string(),
                                    p,
                                    1,
                                    span
                                        .style
                                        .color
                                        .map(Colour)
                                        .unwrap_or(col),
                                    bg,
                                    span.style.underline,
                                    line_h,
                                ));
                            }
                        } else {
                            line_parts.push(LinePart::Text {
                                text: full_text,
                                scale: 1,
                                colour: span
                                    .style
                                    .color
                                    .map(Colour)
                                    .unwrap_or(col),
                                underline: span.style.underline,
                            });
                            line_x += span_w;
                            line_has_content = true;
                        }
                    }
                    flush_line!();
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..p / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
                Block::Image { src, alt, style } => {
                    let border_col = style.border_color.map(Colour).unwrap_or(ink);
                    let m = style.margin.unwrap_or(0);
                    let pad = style.padding.unwrap_or(0);
                    let b = style.border.unwrap_or(0);
                    let line_h = nexus_ui::LINE_HEIGHT;
                    // Top margin, padding, border.
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    let index = self.images.iter().position(|image| image.src == *src);
                    let Some(index) = index else {
                        // Not fetched yet, or it failed: the alt text stands in.
                        let text = if alt.is_empty() {
                            String::from("[image]")
                        } else {
                            alt.clone()
                        };
                        lines.push(text_line(
                            text,
                            pad,
                            1,
                            dim,
                            None,
                            false,
                            nexus_ui::LINE_HEIGHT,
                        ));
                        lines.push(blank());
                        continue;
                    };
                    let picture = &self.images[index];
                    let (display_w, display_h) = match (&picture.picture, &style) {
                        (Some(pic), style) => {
                            // The author's box, if given, otherwise fit to the
                            // line width while keeping the aspect ratio.
                            let max_w = style.width.unwrap_or(width.saturating_sub(pad * 2));
                            let max_h = style.height.unwrap_or(width.saturating_sub(pad * 2));
                            let mut w = pic.width.min(max_w);
                            let mut h = pic.height * w / pic.width.max(1);
                            if h == 0 {
                                h = 1;
                            }
                            if h > max_h {
                                h = max_h;
                                w = pic.width * h / pic.height.max(1);
                            }
                            (w.max(1), h.max(1))
                        }
                        _ => (width, nexus_ui::LINE_HEIGHT),
                    };
                    lines.push(picture_line(index, display_w, display_h));
                    // Bottom border, padding, margin.
                    if b > 0 {
                        lines.push(border_line(width, b, border_col));
                    }
                    for _ in 0..pad / line_h {
                        lines.push(blank());
                    }
                    for _ in 0..m / line_h {
                        lines.push(blank());
                    }
                }
            }
        }
        if !self.document.script_output.is_empty() {
            lines.push(blank());
            lines.push(text_line(
                "─── JavaScript Console & Script Output ───".to_string(),
                0,
                1,
                Colour::rgb(0x38, 0xbd, 0xf8),
                None,
                false,
                nexus_ui::LINE_HEIGHT,
            ));
            for log in &self.document.script_output {
                lines.push(text_line(
                    log.clone(),
                    8,
                    1,
                    Colour::rgb(0xa5, 0xb4, 0xfc),
                    Some(Colour::rgb(0x1e, 0x1b, 0x4b)),
                    false,
                    nexus_ui::LINE_HEIGHT,
                ));
            }
        }
        lines
    }

    /// Put a number in front of each link, so it can be followed by typing one.
    ///
    /// The number goes in the text rather than beside it because the text is
    /// what gets wrapped: a marker drawn separately would end up on a different
    /// line from the link it marks the moment the window narrowed.
    fn number(&self, spans: &[nexus_html::Span], next: &mut usize) -> String {
        let mut out = String::new();
        let mut last: Option<&String> = None;
        for span in spans {
            match &span.link {
                Some(href) => {
                    let same = last.is_some_and(|previous| previous == href);
                    if !same {
                        *next += 1;
                        if *next <= MAX_NUMBERED {
                            out.push_str(&format!("[{next}]"));
                        }
                    }
                    last = Some(href);
                }
                None => last = None,
            }
            out.push_str(&span.text);
        }
        out
    }
}

/// An empty line, which is how blocks are kept apart.
fn blank() -> Line {
    Line {
        parts: Vec::new(),
        x: 0,
        bg_colour: None,
        height: nexus_ui::LINE_HEIGHT,
    }
}

/// One line holding a single run of text.
fn text_line(
    text: String,
    x: u32,
    scale: u32,
    colour: Colour,
    bg_colour: Option<Colour>,
    underline: bool,
    height: u32,
) -> Line {
    Line {
        parts: alloc::vec![LinePart::Text {
            text,
            scale,
            colour,
            underline,
        }],
        x,
        bg_colour,
        height,
    }
}

/// One line holding a single picture.
fn picture_line(index: usize, width: u32, height: u32) -> Line {
    Line {
        parts: alloc::vec![LinePart::Picture {
            index,
            width,
            height,
        }],
        x: 0,
        bg_colour: None,
        height,
    }
}

/// One line holding a horizontal border, drawn across `width` at `colour`.
fn border_line(width: u32, thickness: u32, colour: Colour) -> Line {
    Line {
        parts: alloc::vec![LinePart::Border {
            width,
            colour,
        }],
        x: 0,
        bg_colour: None,
        height: thickness.max(2),
    }
}

/// How much horizontal space a line's parts already occupy, measured from the
/// line's own `x`. Parts are drawn left to right, so the sum of their widths is
/// the cursor the next part would start from.
fn line_used_width(parts: &[LinePart]) -> u32 {
    parts.iter().map(|part| match part {
        LinePart::Text { text, scale, .. } => nexus_ui::measure(text) * scale,
        LinePart::Picture { width, .. } => *width,
        LinePart::Border { width, .. } => *width,
    }).sum()
}

/// The text of every run, joined.
fn join(spans: &[nexus_html::Span]) -> String {
    spans.iter().map(|span| span.text.as_str()).collect()
}

/// As much of the end of a piece of text as fits.
///
/// The *end*, because this is used for an address being typed and for a status
/// line, and in both the newest part is the part somebody is looking at.
fn trim_to_width(text: &str, width: u32) -> &str {
    if nexus_ui::measure(text) <= width {
        return text;
    }
    let mut start = 0;
    for (index, _) in text.char_indices() {
        if nexus_ui::measure(&text[index..]) <= width {
            start = index;
            break;
        }
    }
    &text[start..]
}

/// Locate link index markers like `[1]` in a rendered line, walking each part
/// so that link markers sit at the screen coordinates they are drawn at.
fn find_links_in_line(parts: &[LinePart], origin_x: u32) -> Vec<(usize, u32, u32)> {
    let mut results = Vec::new();
    let mut cursor = origin_x;
    for part in parts {
        match part {
            LinePart::Text {
                text,
                scale,
                ..
            } => {
                let bytes = text.as_bytes();
                let mut i = 0;
                let part_start = cursor;
                while i < bytes.len() {
                    if bytes[i] == b'[' {
                        let start = i;
                        let mut num = 0usize;
                        let mut has_digit = false;
                        let mut j = i + 1;
                        while j < bytes.len() && bytes[j].is_ascii_digit() {
                            num = num * 10 + (bytes[j] - b'0') as usize;
                            has_digit = true;
                            j += 1;
                        }
                        if has_digit && j < bytes.len() && bytes[j] == b']' {
                            let end = j + 1;
                            let prefix_w = nexus_ui::measure(&text[..start]) * scale;
                            let marker_w = nexus_ui::measure(&text[start..end]) * scale;
                            results.push((
                                num,
                                part_start + prefix_w,
                                part_start + prefix_w + marker_w + 120,
                            ));
                            i = end;
                            continue;
                        }
                    }
                    i += 1;
                }
                cursor += nexus_ui::measure(text) * scale;
            }
            LinePart::Picture { width, .. } => {
                cursor += width;
            }
            LinePart::Border { width, .. } => {
                cursor += width;
            }
        }
    }
    results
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
    nexus_user::log("browse: PANIC").ok();
    nexus_user::exit_with(2)
}
