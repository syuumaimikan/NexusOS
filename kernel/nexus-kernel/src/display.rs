//! The boot display.
//!
//! Owns the framebuffer and paints the screen NexusOS shows while it is coming
//! up. This is not the compositor — there are no surfaces, no damage tracking
//! and no windows, and every repaint redraws whole regions. It exists to make
//! the running system visible, and to be the thing the Nexus Compositor
//! replaces rather than the thing it is built on.
//!
//! The status panel is redrawn by a thread rather than written once at boot,
//! which is the point: a screen that keeps updating is direct evidence that the
//! scheduler, the timer, the heap and the framebuffer are all working together
//! long after boot has finished.
//!
//! Every user-visible string here comes from [`crate::i18n`]. Nothing a person
//! reads is written literally in this file.

use alloc::string::String;

use nexus_abi::FramebufferInfo;

use crate::framebuffer::{font, Color, Framebuffer, Gradient};
use crate::sync::IrqSpinLock;
use crate::{arch, fs, i18n, input, kprintln, memory, sched};

/// The framebuffer, once the kernel has adopted it.
static DISPLAY: IrqSpinLock<Option<Framebuffer>> = IrqSpinLock::new(None);

/// What the firmware said about the framebuffer, kept so that a process can be
/// handed it.
///
/// A compositor is a process holding a handle to the display's memory, not a
/// thing inside the kernel. This is the kernel's half of that: it knows where
/// the pixels are, and something above it decides what to put in them.
static GEOMETRY: IrqSpinLock<Option<FramebufferInfo>> = IrqSpinLock::new(None);

/// Where the framebuffer is and what shape it has, if there is one.
#[must_use]
pub fn geometry() -> Option<FramebufferInfo> {
    *GEOMETRY.lock()
}

/// The region of the screen the kernel's own chrome never touches.
///
/// Returned as `(x, y, width, height)` in pixels. It is not a window and it is
/// not owned: it is a rectangle the kernel promises to leave alone, until there
/// is a compositor to ask instead of a promise to keep.
///
/// Above the panel band, and that is the whole of why it is where it is. The
/// panel is redrawn twice a second, and clearing it means clearing *whole
/// rows* -- a translated line is a different length from the one it replaces,
/// so anything narrower would leave the tail of the previous language on
/// screen. A rectangle beside the panel is therefore not beside it at all; it
/// is inside the rows the panel wipes, which is what happened to the first
/// version of this and showed up as a fifteen-pixel sliver of somebody's
/// gradient.
#[must_use]
pub fn unclaimed_region() -> Option<(u32, u32, u32, u32)> {
    let info = geometry()?;

    // The whole of it.
    //
    // It used to be a rectangle in a corner, because the kernel was still
    // drawing the rest and two things painting one screen is two things
    // fighting. What changed is that the kernel *stops*: the moment the
    // compositor has the framebuffer, the display thread stops repainting and
    // the screen belongs to a process.
    //
    // That is the whole point of having a compositor. A machine where the
    // kernel keeps four fifths of the display is a machine whose windows live
    // in a box in the corner, and no amount of work on the windows fixes it.
    Some((0, 0, info.width, info.height))
}

/// Whether a process has taken the display over.
///
/// Once this is set the kernel draws nothing. It is not a lock and does not
/// need to be: it goes from false to true exactly once, from the thread that
/// hands the framebuffer over, and the only reader is a loop that checks it
/// twice a second.
static HANDED_OVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Give up the screen.
///
/// Called when the framebuffer is handed to a process. Everything the kernel
/// had drawn stays on the display until that process draws over it, which is
/// the right behaviour: a screen that went black between the last kernel frame
/// and the first composited one would look like a machine that had crashed at
/// exactly the moment it started working.
pub fn hand_over() {
    HANDED_OVER.store(true, core::sync::atomic::Ordering::Release);
    kprintln!("[disp] the display now belongs to a process; the kernel has stopped drawing");
}

/// Whether the kernel still owns the screen.
#[must_use]
pub fn is_ours() -> bool {
    !HANDED_OVER.load(core::sync::atomic::Ordering::Acquire)
}

/// Background at the top of the gradient.
const BACKGROUND_TOP: Color = Color(0x000B_1220);
/// Background at the bottom of the gradient.
const BACKGROUND_BOTTOM: Color = Color(0x0014_2A4A);
/// Panel fill.
const PANEL: Color = Color(0x0010_1C33);
/// Panel border and accents.
const ACCENT: Color = Color(0x0021_8AFF);
/// Primary text.
const TEXT: Color = Color(0x00E6_EDF5);
/// Secondary text.
const MUTED: Color = Color(0x0084_9AB8);
/// The bar along the bottom.
const BAR: Color = Color(0x0008_0E18);
/// The height of the boot progress bar's track, in pixels.
const BAR_TRACK_HEIGHT: u32 = 14;

/// Whether the adopted framebuffer belongs to the GPU driver rather than the
/// firmware.
static ON_THE_GPU: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Send a rectangle of the framebuffer to the screen.
///
/// Nothing at all when the firmware gave the framebuffer, and that is not an
/// oversight to be tidied away later: those pixels *are* the screen, already,
/// and there is nowhere to send them to. The call is still made, by the same
/// code, on both kinds of machine -- because the alternative is every drawing
/// path asking which kind it is on, and one of them eventually getting it
/// wrong on the machine nobody tested.
///
/// A rectangle with no area is ignored rather than refused. "I drew nothing"
/// is a thing a compositor legitimately has to say, and making it an error
/// would put a branch at every call site to avoid saying it.
pub fn flush(x: u32, y: u32, width: u32, height: u32) {
    if !ON_THE_GPU.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }
    if width == 0 || height == 0 {
        return;
    }
    crate::drivers::virtio_gpu::flush(x, y, width, height);
}

/// Adopt the framebuffer and paint the initial screen.
///
/// # Safety
///
/// `info` must describe a framebuffer mapped writable through the direct map,
/// and this must be called once.
pub unsafe fn init(info: &FramebufferInfo) -> bool {
    // SAFETY: upheld by the caller; this is the only `Framebuffer` constructed.
    let Some(framebuffer) = (unsafe { Framebuffer::new(info) }) else {
        kprintln!("[disp] no usable framebuffer; running headless");
        return false;
    };

    kprintln!(
        "[disp] {}x{} display adopted",
        framebuffer.width(),
        framebuffer.height()
    );
    // Whether what is drawn has to be sent anywhere afterwards. A firmware
    // framebuffer *is* the screen; a GPU's scanout is the guest's copy of it.
    ON_THE_GPU.store(
        crate::drivers::virtio_gpu::framebuffer()
            .is_some_and(|gpu| gpu.phys_addr == info.phys_addr),
        core::sync::atomic::Ordering::Release,
    );
    if font::has_generated_face() {
        kprintln!(
            "[disp] {} glyphs available, including CJK, from {}",
            font::generated_glyph_count(),
            font::generated_source()
        );
    } else {
        // Worth saying plainly: if this line appears, Japanese labels will be
        // placeholder boxes, and the cause is the build rather than the
        // renderer.
        kprintln!("[disp] no generated glyphs; falling back to the built-in ASCII face");
    }

    *DISPLAY.lock() = Some(framebuffer);
    *GEOMETRY.lock() = Some(*info);
    // The logo first, and the diagnostics panel when the display thread's first
    // pass comes round. Between the two is the whole of bring-up -- the memory
    // map, the processors, the disk, the card -- so the mark is on screen for
    // as long as the machine is actually starting, which is what a boot logo is
    // for. It is not a timed splash and there is no timer behind it.
    paint_logo();
    true
}

/// The mark this machine shows while it is starting.
///
/// Drawn from primitives rather than loaded from a file, because at this point
/// in the boot there is no filesystem: the disk has not been found, the block
/// cache does not exist and the heap is the only thing that works. A logo that
/// needed a file would be a logo that could only appear after the machine was
/// already up, which is the one moment it is not wanted.
///
/// What it draws is a nexus: lines converging on a point from every side, which
/// is what the name means and what the system is -- a kernel everything else
/// reaches through one interface.
fn paint_logo() {
    let name = i18n::text("os.name");
    let version = i18n::format("os.subtitle", &[("version", &env!("CARGO_PKG_VERSION"))]);

    with(|fb| {
        let width = fb.width();
        let height = fb.height();
        fb.vertical_gradient(BACKGROUND_TOP, LOGO_BOTTOM);

        let centre_x = width / 2;
        let centre_y = height * 2 / 5;
        // Sized against the smaller side, so the mark is the same shape on a
        // wide screen and a tall one.
        let radius = (width.min(height) / 6).max(40);

        // Twelve spokes, converging on the node rather than crossing in a
        // smear. Drawn as points along each line rather than with a line
        // routine, because there is no line routine here and twelve of these
        // is less code than one that is general.
        for spoke in 0..12u32 {
            // A twelfth of a turn each, as sixteenths of a right angle in a
            // fixed-point table: there is no floating point in the kernel and
            // a table of twelve directions is smaller than the arithmetic that
            // would avoid it.
            const DIRECTIONS: [(i32, i32); 12] = [
                (1000, 0),
                (866, 500),
                (500, 866),
                (0, 1000),
                (-500, 866),
                (-866, 500),
                (-1000, 0),
                (-866, -500),
                (-500, -866),
                (0, -1000),
                (500, -866),
                (866, -500),
            ];
            let (dx, dy) = DIRECTIONS[spoke as usize];
            // The inner end is short of the middle, so the lines converge on a
            // node rather than crossing in a smear.
            let inner = radius / 4;
            for step in inner..radius {
                let x = centre_x as i32 + dx * step as i32 / 1000;
                let y = centre_y as i32 + dy * step as i32 / 1000;
                if x < 0 || y < 0 {
                    continue;
                }
                // Brighter towards the middle, which is where the eye goes.
                let fade = 255 - (step - inner) * 200 / radius.max(1);
                let colour = Color::BLACK.blend(ACCENT, fade as u8);
                // A two-by-two block at each step makes the spoke a solid line
                // even on diagonal directions where individual pixels would
                // otherwise skip and read as a dotted stitch.
                let from_x = x.saturating_sub(1) as u32;
                let from_y = y.saturating_sub(1) as u32;
                fb.fill_rect(from_x, from_y, 2, 2, colour);
            }
        }

        // The node: a filled disc with a halo that fades into the gradient
        // behind it, painted on top of the spokes so it always reads as the
        // centre of the mark.
        paint_glow_node(fb, centre_x, centre_y, radius);

        let scale = (width / 240).clamp(3, 10);
        let name_y = centre_y + radius + radius / 3;
        fb.draw_text_centered(name_y, name, TEXT, scale);
        let version_y = name_y + Framebuffer::line_height(scale) + 10;
        fb.draw_text_centered(version_y, &version, MUTED, (scale / 2).max(2));

        // The track the progress bar fills as bring-up passes each stage: a
        // capsule rather than a hairline, so the bar reads as something
        // substantial instead of a scratch on the screen.
        let place = BootGeometry::of(width, height);
        debug_assert_eq!(
            place.bar_y,
            version_y + Framebuffer::line_height(2) + radius / 2
        );
        paint_bar_track(fb, &place);

        // And the stages under it, of which the firmware's is already done.
        draw_timeline(fb, &place, 0);
    });
    LOGO_SHOWING.store(true, core::sync::atomic::Ordering::Release);
}

/// A filled white node with a halo, composited over the gradient background.
///
/// The halo has no alpha channel: at each pixel it blends the accent colour
/// with the background colour the gradient already put there, at an opacity
/// that falls off with the squared distance from the centre. That background
/// colour is recomputed row by row exactly as `vertical_gradient` computes it,
/// so the halo matches what is on screen whatever the row -- and no floating
/// point is needed, only squared distances and 255-step blending.
fn paint_glow_node(fb: &mut Framebuffer, centre_x: u32, centre_y: u32, radius: u32) {
    let width = fb.width();
    let height = fb.height();
    // The bright core: larger than before so the mark has a clear focal point
    // instead of a lost pixel in the middle of the spokes.
    let node = (radius / 6).max(8);
    // The halo's radius: big enough to read as a glow, capped so a large
    // surface does not turn the boot screen into a per-pixel exercise.
    let halo = (radius / 3).min(120).max(node * 2);
    let radius2 = (halo as i64) * (halo as i64);
    let centre_x = centre_x as i32;
    let centre_y = centre_y as i32;

    for dy in -(halo as i32)..=(halo as i32) {
        let row = centre_y + dy;
        if row < 0 || row >= height as i32 {
            continue;
        }
        // The background colour at this row: the same ramp `vertical_gradient`
        // painted, row for row.
        let amount = ((row as u64) * 255 / (height as u64).max(1)) as u8;
        let background = BACKGROUND_TOP.blend(LOGO_BOTTOM, amount);
        let dy2 = (dy as i64) * (dy as i64);
        let mut half = 0i64;
        while (half + 1) * (half + 1) + dy2 <= radius2 {
            half += 1;
        }
        for dx in -half..=half {
            let distance2 = dx * dx + dy2;
            let alpha = (255 * (radius2 - distance2) / radius2) as u32;
            if alpha < 24 {
                continue;
            }
            let x = centre_x + dx as i32;
            if x < 0 || x >= width as i32 {
                continue;
            }
            let colour = background.blend(ACCENT, alpha as u8);
            fb.put_pixel(x as u32, row as u32, colour);
        }
    }

    // The bright core in the middle of the halo.
    disc(fb, centre_x as u32, centre_y as u32, node, TEXT);
}

/// The track the progress bar fills: a rounded capsule above the timeline.
fn paint_bar_track(fb: &mut Framebuffer, place: &BootGeometry) {
    let bar_x = place.centre_x.saturating_sub(place.bar_width / 2);
    let radius = place.bar_height / 2;
    fb.fill_rect(bar_x, place.bar_y, place.bar_width, place.bar_height, PANEL);
    // Semicircular ends turn the rectangle into a capsule.
    if place.bar_width >= radius * 2 {
        disc(fb, bar_x, place.bar_y + radius, radius, PANEL);
        disc(fb, bar_x + place.bar_width, place.bar_y + radius, radius, PANEL);
    }
}

/// Where the boot screen's moving parts are, worked out from the surface size
/// the same way every time, so that the progress pass draws over exactly what
/// the first pass drew.
struct BootGeometry {
    centre_x: u32,
    bar_y: u32,
    bar_width: u32,
    /// The height of the progress bar's track.
    bar_height: u32,
    /// The row of stage nodes, and the width of the row.
    nodes_y: u32,
    span: u32,
    /// The labels' scale: 2 where they fit, 1 on a narrow screen.
    label_scale: u32,
}

impl BootGeometry {
    fn of(width: u32, height: u32) -> Self {
        let centre_x = width / 2;
        let centre_y = height * 2 / 5;
        let radius = (width.min(height) / 6).max(40);
        let scale = (width / 240).clamp(3, 10);
        let name_y = centre_y + radius + radius / 3;
        let version_y = name_y + Framebuffer::line_height(scale) + 10;
        let bar_width = radius * 3;
        let bar_y = version_y + Framebuffer::line_height(2) + radius / 2;
        let span = (width * 3 / 5).min(1120).max(bar_width);
        let slot = span / BOOT_STAGES.len() as u32;
        let widest = BOOT_STAGES
            .iter()
            .map(|key| Framebuffer::text_width(i18n::text(key), 2))
            .max()
            .unwrap_or(0);
        Self {
            centre_x,
            bar_y,
            bar_width,
            bar_height: BAR_TRACK_HEIGHT,
            nodes_y: bar_y + radius / 4 + 12,
            span,
            label_scale: if widest + 8 <= slot { 2 } else { 1 },
        }
    }
}

/// The stages of bring-up the timeline names, in order, as locale keys. The
/// firmware's is done before the kernel draws anything; each of the others is
/// one step of [`progress`], counted by `main` as it passes them.
/// The colour the boot screen's gradient ends at, darker than the panel's.
const LOGO_BOTTOM: Color = Color(0x0002_0610);

/// Whether the logo, and so the timeline, is what is on screen. The status
/// panel replaces it, and the timeline is not drawn over the panel.
static LOGO_SHOWING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether bring-up has passed its last step. The panel waits for it, so the
/// timeline is on screen for the whole of the boot rather than its first
/// third.
static BOOT_FINISHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

const BOOT_STAGES: [&str; 7] = [
    "boot.stage.firmware",
    "boot.stage.kernel",
    "boot.stage.selftest",
    "boot.stage.clock",
    "boot.stage.input",
    "boot.stage.services",
    "boot.stage.desktop",
];

/// The row of stages under the bar: a node per stage on a thin line, done ones
/// in the accent colour, the one under way in white with a ring, the rest
/// dim; a name under each. Redrawn whole, over its own rows, each time.
fn draw_timeline(fb: &mut Framebuffer, place: &BootGeometry, done: usize) {
    let count = BOOT_STAGES.len() as u32;
    let slot = place.span / count;
    let left = place.centre_x.saturating_sub(place.span / 2);
    let label_y = place.nodes_y + 14;
    // Cleared to the height of the larger labels whichever are drawn, so a
    // language change between two steps leaves nothing of the last ones.
    let bottom = label_y + Framebuffer::line_height(2) + 4;
    // Its own rows repainted with the logo's gradient, not through
    // `clear_rows`: that one leaves alone the rectangle a process may own,
    // which is the whole screen, and the stage that was under way a moment
    // ago would keep its ring.
    fb.vertical_gradient_region(
        place.nodes_y.saturating_sub(10),
        bottom,
        Gradient {
            top: BACKGROUND_TOP,
            bottom: LOGO_BOTTOM,
            surface_height: fb.height(),
        },
    );

    let node_x = |index: u32| left + slot * index + slot / 2;
    // The line through them: thicker than a hairline, lit as far as the last
    // stage done.
    let line_y = place.nodes_y.saturating_sub(2);
    let first = node_x(0);
    let last = node_x(count - 1);
    fb.fill_rect(first, line_y, last - first, 4, PANEL);
    let lit = node_x((done as u32).min(count - 1));
    fb.fill_rect(first, line_y, lit - first, 4, ACCENT);

    for (index, key) in BOOT_STAGES.iter().enumerate() {
        let x = node_x(index as u32);
        let (fill, ring, ink) = if index <= done {
            (ACCENT, None, TEXT)
        } else if index == done + 1 {
            (TEXT, Some(ACCENT), TEXT)
        } else {
            (PANEL, None, MUTED)
        };
        if let Some(ring) = ring {
            disc(fb, x, place.nodes_y, 11, ring);
        }
        disc(fb, x, place.nodes_y, 8, fill);
        let label = i18n::text(key);
        let width = Framebuffer::text_width(label, place.label_scale);
        fb.draw_text(
            x.saturating_sub(width / 2),
            label_y,
            label,
            ink,
            place.label_scale,
        );
    }
}

/// A filled disc, from rows of a rectangle, there being no circle routine.
fn disc(fb: &mut Framebuffer, x: u32, y: u32, radius: u32, colour: Color) {
    let r = radius as i32;
    for dy in -r..=r {
        // The half-width of this row: the largest dx with dx^2 + dy^2 <= r^2.
        let mut half = 0;
        while (half + 1) * (half + 1) + dy * dy <= r * r {
            half += 1;
        }
        let row = y as i32 + dy;
        if row < 0 {
            continue;
        }
        let from = (x as i32 - half).max(0) as u32;
        fb.fill_rect(from, row as u32, (half * 2 + 1) as u32, 1, colour);
    }
}

/// Move the line under the logo along.
///
/// `done` and `total` are steps of bring-up, not time. A progress bar driven by
/// a timer is a decoration; this one is the machine saying what it has got
/// through, so a machine that is slow because its disk is slow shows a bar that
/// is slow in the same place every time.
pub fn progress(done: u32, total: u32) {
    if done >= total {
        BOOT_FINISHED.store(true, core::sync::atomic::Ordering::Release);
    }
    if !is_ours() || !LOGO_SHOWING.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }
    with(|fb| {
        let place = BootGeometry::of(fb.width(), fb.height());
        // The filled part of the track: bar height, with a rounded leading
        // edge while it is still filling.
        let filled = place.bar_width * done.min(total) / total.max(1);
        let bar_x = place.centre_x.saturating_sub(place.bar_width / 2);
        let radius = place.bar_height / 2;
        if filled > 0 {
            // A slightly brighter edge at the leading rim, so the bar looks
            // like it is being drawn in rather than just filled.
            let rim = ACCENT.blend(TEXT, 120);
            fb.fill_rect(bar_x, place.bar_y, filled.saturating_sub(radius), place.bar_height, rim);
            fb.fill_rect(bar_x, place.bar_y, radius, place.bar_height, ACCENT);
            disc(fb, bar_x + filled, place.bar_y + radius, radius, rim);
            // A soft glow just past the leading edge, fading into the track.
            let glow_x = bar_x + filled + radius;
            if glow_x < bar_x + place.bar_width {
                let glow = ACCENT.blend(PANEL, 160);
                fb.fill_rect(glow_x, place.bar_y, radius, place.bar_height, glow);
            }
        }
        // The stage after the firmware's is the first step, so step `done`
        // has finished stage `done`.
        draw_timeline(fb, &place, done.min(total) as usize);
    });
    if let Some(key) = BOOT_STAGES.get(done as usize) {
        kprintln!("[disp] boot timeline: {key} done ({done} of {total})");
    }
}

/// Whether a display is available.
#[must_use]
pub fn is_available() -> bool {
    DISPLAY.lock().is_some()
}

/// Repaint the background across rows `start_y..end_y`, leaving the rectangle
/// that belongs to a process alone.
///
/// Every clear in this module goes through here. A clear that ran from edge to
/// edge would take back the rectangle the kernel gave away, twice a second and
/// again on every language change -- which it did, and looked exactly like a
/// user program that had failed to draw.
fn clear_rows(fb: &mut Framebuffer, start_y: u32, end_y: u32) {
    let background = Gradient {
        top: BACKGROUND_TOP,
        bottom: BACKGROUND_BOTTOM,
        surface_height: fb.height(),
    };
    let Some((x, y, width, height)) = unclaimed_region() else {
        fb.vertical_gradient_region(start_y, end_y, background);
        return;
    };

    // Rows above and below the reserved rectangle: the whole width.
    let above = end_y.min(y);
    if above > start_y {
        fb.vertical_gradient_region(start_y, above, background);
    }
    let below = start_y.max(y + height);
    if end_y > below {
        fb.vertical_gradient_region(below, end_y, background);
    }

    // And the rows beside it: everything but the rectangle itself.
    let overlap_start = start_y.max(y);
    let overlap_end = end_y.min(y + height);
    if overlap_end > overlap_start {
        fb.vertical_gradient_span(0, x, overlap_start, overlap_end, background);
        fb.vertical_gradient_span(
            x + width,
            fb.width(),
            overlap_start,
            overlap_end,
            background,
        );
    }
}

/// Run `f` with the framebuffer, if there is one.
fn with<R>(f: impl FnOnce(&mut Framebuffer) -> R) -> Option<R> {
    let (answer, damage) = {
        let mut guard = DISPLAY.lock();
        let framebuffer = guard.as_mut()?;
        let answer = f(framebuffer);
        (answer, framebuffer.take_damage())
    };

    // Sent after the lock is dropped, because sending means talking to a device
    // and waiting for it to answer, and holding the display's lock across that
    // would make every other painter wait for the screen rather than for the
    // paint.
    //
    // This is the whole of the kernel's side of putting pixels on a GPU: the
    // surface remembers what was written to it, and the one place that hands
    // the surface out sends exactly that much. No drawing routine above here
    // knows about it, and none of them can forget to say so.
    if let Some((left, top, right, bottom)) = damage {
        flush(left, top, right - left, bottom - top);
    }
    Some(answer)
}

/// Paint the title block and the bar along the bottom.
///
/// Repainted whenever the language changes, not only at boot: these strings are
/// translated too, and a locale switch has to redraw them or the screen ends up
/// half in each language.
fn paint_chrome() {
    let title = i18n::text("os.name");
    let subtitle = i18n::format("os.subtitle", &[("version", &env!("CARGO_PKG_VERSION"))]);
    let tagline = i18n::text("os.tagline");
    let status = i18n::text("bar.status");

    LOGO_SHOWING.store(false, core::sync::atomic::Ordering::Release);
    with(|fb| {
        let width = fb.width();
        let height = fb.height();
        let bar_height = (height / 22).max(28);

        // Clear the whole chrome area before redrawing. A translation is a
        // different length from the one it replaces, so anything left over from
        // the previous language would still be on screen underneath.
        clear_rows(fb, 0, height - bar_height);

        // Sized as a fraction of the surface, so the layout is proportionate at
        // whatever mode the firmware gave us.
        let title_scale = (width / 240).clamp(3, 10);
        let subtitle_scale = (title_scale / 2).max(2);

        let title_y = height / 7;
        fb.draw_text_centered(title_y, title, TEXT, title_scale);

        let subtitle_y = title_y + Framebuffer::line_height(title_scale) + 12;
        fb.draw_text_centered(subtitle_y, &subtitle, ACCENT, subtitle_scale);

        let tagline_y = subtitle_y + Framebuffer::line_height(subtitle_scale) + 8;
        fb.draw_text_centered(tagline_y, tagline, MUTED, (subtitle_scale / 2).max(1));

        // The bar along the bottom, where the Nexus Desktop's dock will go.
        let bar_y = height - bar_height;
        let corner = (bar_height / 2).max(2);
        // The background under the whole bar first, so the rounded corners
        // reveal the gradient behind the bar instead of whatever happened to
        // be on screen before.
        let background = Gradient {
            top: BACKGROUND_TOP,
            bottom: BACKGROUND_BOTTOM,
            surface_height: height,
        };
        fb.vertical_gradient_region(bar_y, height, background);

        // The straight middle of the bar.
        fb.fill_rect(0, bar_y, width, bar_height.saturating_sub(corner), BAR);

        // The bottom rows: a semicircle at each corner rounds the bottom edge
        // into the background. Row by row, since there is no rounded-rectangle
        // primitive and no floating point for one -- just squared distances.
        let centre_row = bar_y + bar_height - corner;
        let corner2 = corner as i64 * corner as i64;
        for row in centre_row..height {
            let dy = (row as i64) - (centre_row as i64);
            let mut half = 0i64;
            while (half + 1) * (half + 1) + dy * dy <= corner2 {
                half += 1;
            }
            let from = (corner as i64 - half).max(0) as u32;
            let to = (width as i64 - corner as i64 + half).min(width as i64) as u32;
            if to > from {
                fb.fill_rect(from, row, to - from, 1, BAR);
            }
        }

        fb.fill_rect(0, bar_y, width, 2, ACCENT);

        let label_scale = (bar_height / 22).clamp(1, 2);
        let label_y = bar_y + (bar_height - Framebuffer::line_height(label_scale)) / 2;
        let cursor = fb.draw_text(24, label_y, "Nexus", ACCENT, label_scale);
        fb.draw_text(
            cursor + Framebuffer::text_width("  ", label_scale),
            label_y,
            status,
            MUTED,
            label_scale,
        );
    });
}

/// Geometry of the status panel, in pixels.
struct PanelLayout {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    padding: u32,
    value_offset: u32,
    text_scale: u32,
    line_spacing: u32,
}

/// One labelled row of the status panel.
struct StatusRow {
    label: String,
    value: String,
}

/// Lay the panel out around the text it actually has to hold.
///
/// Everything is measured in pixels rather than characters. That is not a
/// refinement, it is required: a Japanese label is full-width and an English one
/// half-width, so the same character count is a different number of pixels.
/// Sizing by character count would draw Japanese values outside the rectangle
/// the next refresh clears, and consecutive frames would overlap into
/// unreadable text.
fn panel_layout(surface_width: u32, surface_height: u32, rows: &[StatusRow]) -> PanelLayout {
    let label_units = rows
        .iter()
        .map(|row| font::measure(&row.label))
        .max()
        .unwrap_or(0);
    let value_units = rows
        .iter()
        .map(|row| font::measure(&row.value))
        .max()
        .unwrap_or(0);
    let gap_units = font::measure("  ");
    let content_units = label_units + gap_units + value_units;

    // The band the panel has to live in: below the title block and above the
    // bar along the bottom.
    let bar_height = (surface_height / 22).max(28);
    let band_top = surface_height * 2 / 5;
    let band_bottom = surface_height - bar_height - 16;
    let band_height = band_bottom.saturating_sub(band_top);

    // Step the scale down until the panel fits the band in *both* directions.
    //
    // Both constraints matter and neither is hypothetical. Japanese lines are
    // wider than their English equivalents, so the horizontal limit binds in
    // one language and not the other; and seven rows at the largest scale is
    // taller than the band, which is how an earlier version ran its panel off
    // the bottom of the screen.
    let margin = surface_width / 12;
    let mut text_scale = (surface_width / 480).clamp(1, 4);
    let (mut padding, mut line_spacing, mut width, mut height);
    loop {
        padding = 12 * text_scale;
        line_spacing = Framebuffer::line_height(text_scale) + text_scale * 3;
        width = content_units * text_scale + padding * 2;
        height = rows.len() as u32 * line_spacing + padding * 2;

        let fits = width + margin <= surface_width && height <= band_height;
        if fits || text_scale == 1 {
            break;
        }
        text_scale -= 1;
    }

    let width = width.min(surface_width);
    // Centre the panel in the band, and never start it above the band.
    let y = band_top + band_height.saturating_sub(height) / 2;

    PanelLayout {
        x: (surface_width - width) / 2,
        y,
        width,
        height,
        padding,
        value_offset: (label_units + gap_units) * text_scale,
        text_scale,
        line_spacing,
    }
}

/// The tallest panel painted so far, so the cleared band never shrinks below
/// what a previous frame drew.
///
/// A locale switch changes every string at once, and the layout with them.
/// Without this, switching to a language that needs a shorter panel would clear
/// less than the last frame painted and leave the old panel's lower edge behind.
static PAINTED_HEIGHT: IrqSpinLock<u32> = IrqSpinLock::new(0);

/// The language last painted, so a switch can be noticed.
static PAINTED_LOCALE: IrqSpinLock<usize> = IrqSpinLock::new(usize::MAX);

/// Gather the current system state as translated label and value pairs.
fn status_rows() -> [StatusRow; 10] {
    let uptime_ms = arch::time::uptime_ms();
    let scheduler = sched::stats();
    let heap = memory::heap::stats();
    let frames = memory::stats();

    let memory_value = match frames {
        Some(frames) => i18n::format(
            "value.memory",
            &[
                ("free", &(frames.free_frames * 4096 / (1024 * 1024))),
                ("total", &(frames.managed_frames * 4096 / (1024 * 1024))),
            ],
        ),
        None => String::from(i18n::text("value.unavailable")),
    };

    [
        StatusRow {
            label: String::from(i18n::text("status.uptime")),
            value: i18n::format(
                "value.uptime",
                &[
                    ("seconds", &(uptime_ms / 1000)),
                    ("millis", &format_args!("{:03}", uptime_ms % 1000)),
                ],
            ),
        },
        StatusRow {
            label: String::from(i18n::text("status.memory")),
            value: memory_value,
        },
        StatusRow {
            label: String::from(i18n::text("status.heap")),
            value: i18n::format(
                "value.heap",
                &[
                    ("used", &(heap.used / 1024)),
                    ("total", &(heap.total / 1024)),
                ],
            ),
        },
        StatusRow {
            label: String::from(i18n::text("status.threads")),
            value: i18n::format(
                "value.threads",
                &[
                    ("total", &scheduler.threads),
                    ("running", &scheduler.running),
                    ("ready", &scheduler.ready),
                    ("sleeping", &scheduler.sleeping),
                ],
            ),
        },
        // On screen because it is the visible difference between a system that
        // brought its processors up and one that is scheduling on all of them.
        StatusRow {
            label: String::from(i18n::text("status.processors")),
            value: i18n::format(
                "value.processors",
                &[("online", &arch::smp::processor_count())],
            ),
        },
        StatusRow {
            label: String::from(i18n::text("status.switches")),
            value: i18n::format("value.switches", &[("count", &scheduler.context_switches)]),
        },
        StatusRow {
            label: String::from(i18n::text("status.timer")),
            value: i18n::format(
                "value.timer",
                &[
                    ("hz", &arch::time::frequency_hz()),
                    ("ticks", &arch::time::ticks()),
                    (
                        "source",
                        &match arch::time::source() {
                            arch::time::TimerSource::LocalApic => "APIC",
                            arch::time::TimerSource::Pit => "PIT",
                            arch::time::TimerSource::None => "-",
                        },
                    ),
                ],
            ),
        },
        // The filesystem the system keeps its own things in, which is on
        // screen for the same reason memory is: it is a resource that runs out,
        // and a number nobody can see is a number nobody notices moving.
        StatusRow {
            label: String::from(i18n::text("status.storage")),
            value: match fs::store::space() {
                Some((total, free)) => i18n::format(
                    "value.storage",
                    &[
                        ("free", &(free / (1024 * 1024))),
                        ("total", &(total / (1024 * 1024))),
                    ],
                ),
                None => String::from(i18n::text("value.unavailable")),
            },
        },
        StatusRow {
            label: String::from(i18n::text("status.language")),
            value: String::from(i18n::current().name),
        },
        StatusRow {
            label: String::from(i18n::text("status.input")),
            value: {
                let typed = input::line();
                if typed.is_empty() {
                    String::from(i18n::text("value.input_empty"))
                } else {
                    i18n::format("value.input", &[("text", &typed)])
                }
            },
        },
    ]
}

/// Redraw the status panel with current system state.
pub fn refresh_status() {
    let rows = status_rows();

    with(|fb| {
        let layout = panel_layout(fb.width(), fb.height(), &rows);

        let clear_height = {
            let mut painted = PAINTED_HEIGHT.lock();
            *painted = (*painted).max(layout.height);
            *painted
        };
        clear_rows(fb, layout.y, layout.y + clear_height);

        fb.fill_rect(layout.x, layout.y, layout.width, layout.height, PANEL);
        fb.fill_rect(layout.x, layout.y, layout.width, 2, ACCENT);
        fb.fill_rect(
            layout.x,
            layout.y + layout.height - 2,
            layout.width,
            2,
            ACCENT,
        );
        fb.fill_rect(layout.x, layout.y, 2, layout.height, ACCENT);
        fb.fill_rect(
            layout.x + layout.width - 2,
            layout.y,
            2,
            layout.height,
            ACCENT,
        );

        let label_x = layout.x + layout.padding;
        let value_x = label_x + layout.value_offset;

        for (index, row) in rows.iter().enumerate() {
            let y = layout.y + layout.padding + index as u32 * layout.line_spacing;
            fb.draw_text(label_x, y, &row.label, MUTED, layout.text_scale);
            fb.draw_text(value_x, y, &row.value, TEXT, layout.text_scale);
        }
    });
}

/// The thread that keeps the status panel current.
///
/// Two updates a second: fast enough that the screen is visibly alive, slow
/// enough to cost nothing measurable.
fn display_thread(_argument: usize) {
    // The logo and its timeline stay until bring-up is through, or for half
    // a minute if it never gets there -- a machine stuck in its boot should
    // still end up showing the panel.
    for _ in 0..60 {
        if BOOT_FINISHED.load(core::sync::atomic::Ordering::Acquire) || !is_ours() {
            break;
        }
        sched::sleep_ms(500);
    }
    loop {
        // The screen may have been handed to a process. Nothing after this
        // point may touch the framebuffer, and the thread stops rather than
        // spinning: there is no other reason for it to exist.
        if !is_ours() {
            kprintln!("[disp] display thread retiring; the screen is somebody else's");
            return;
        }

        let locale = i18n::current_index();
        let changed = {
            let mut painted = PAINTED_LOCALE.lock();
            let changed = *painted != locale;
            *painted = locale;
            changed
        };
        if changed {
            paint_chrome();
        }

        refresh_status();
        sched::sleep_ms(500);
    }
}

/// Start the display threads. Does nothing when there is no framebuffer.
pub fn start_thread() {
    if !is_available() {
        return;
    }

    match sched::spawn(
        "display",
        sched::thread::Priority::Interactive,
        display_thread,
        0,
    ) {
        Ok(id) => kprintln!("[disp] display thread {id} started"),
        Err(error) => kprintln!("[disp] could not start the display thread: {error}"),
    }
}
