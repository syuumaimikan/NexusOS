//! Painting the desktop with the host's GPU.
//!
//! `repaint` in `main.rs` composes the desktop one pixel at a time on the
//! processor. This does the same scene on the GPU when the machine has one that
//! can draw (`nexus_user::gpu3d`): every window's surface, the wallpaper and
//! the desktop's strip are textures, and shadows, rounded corners, title bars,
//! the blur behind glass, brightness and Night Shift are shaders.
//!
//! # Where the pixels go
//!
//! A client's surface is already memory this program holds, so it backs its
//! texture directly and only the rectangle the client said it changed is sent.
//! The whole scene is then drawn into a texture -- for a GPU that costs less
//! than working out what could be skipped -- and only the damaged rectangle is
//! brought back, straight into the framebuffer. From there everything is as it
//! was: the pointer is drawn over it by the processor, and `flush` tells the
//! display.
//!
//! # Why the processor still knows how
//!
//! Most machines have no 3D device, and this must not be the reason a desktop
//! is missing. It is also how the GPU is *checked*: the first complete desktop
//! is painted by both, the two are compared pixel by pixel, and only a GPU that
//! painted the same picture is used after that. The first glass window is
//! checked again, because blur is the part a renderer is likeliest to get
//! wrong, and Super+Shift+G checks whatever is on the screen at the time. A
//! picture that is not the same, or any refusal by the host, hands the painting
//! back to the processor for good.
//!
//! Clients go on drawing while that happens, so both painters are given the
//! same frozen copy of every surface. Comparing against the live ones would
//! turn away a good GPU for being asked at the wrong moment.
//!
//! # What this is not
//!
//! A driver for the physical card. The GPU is the host's, through virgl.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use nexus_user::{gpu3d, Error, Handle};
use nexus_virgl::{format as vformat, object, stage, Commands, Cull};

use super::{
    accent, everything, fill, glass_window, paint_by_hand, title_colour, title_contents, wm,
    Region, Screen, Tile, BACKGROUND, BLUR_LIMIT, BLUR_RADIUS, CLIENTS, TASKBAR, TITLE, TOP_BAR,
    TOP_BAR_AT,
};

/// Title bars are painted by the processor when they change, into memory a
/// texture is made over. One strip per window slot, this far apart.
const STRIPS_AT: usize = 0x0000_0000_7000_0000;
const STRIP_STRIDE: usize = 0x0010_0000;
/// The table of corner coverage.
const CORNER_AT: usize = 0x0000_0000_7700_0000;
const CORNER_SIDE: u32 = 16;
/// Where a painting is brought to be compared rather than shown.
const PROOF_AT: usize = 0x0000_0000_7800_0000;
/// Where surfaces are copied to while two paintings of them are compared.
const FROZEN_AT: usize = 0x0000_0000_8000_0000;
const FROZEN_STRIDE: usize = super::MAX_SURFACE;

/// How far a channel may be from the processor's before the pixel counts as
/// different. The two round differently, by one in each layer.
const SLACK: u32 = 3;
/// How many pixels in a million may differ. Not none, because a line one pixel
/// wide may fall either side of an edge on another GPU; far fewer than the
/// smallest thing anybody could see wrong.
const DIFFERENT_PER_MILLION: u64 = 50;

/// How far a window's shadow reaches.
const SHADOW: u32 = 12;

/// Texture slots: the windows, then the desktop's strip, then the wallpaper.
const SHELL_SLOT: usize = CLIENTS;
const WALL_SLOT: usize = CLIENTS + 1;
const SLOTS: usize = CLIENTS + 2;

// Object handles in this program's context.
const SCENE: Target = Target {
    surface: 1,
    view: 2,
};
const BLUR_ACROSS: Target = Target {
    surface: 3,
    view: 4,
};
const BLUR_DOWN: Target = Target {
    surface: 5,
    view: 6,
};
const OUT_SURFACE: u32 = 7;
const PROOF_SURFACE: u32 = 8;
const OPAQUE: u32 = 9;
const OVER: u32 = 10;
const RASTERIZER: u32 = 11;
const NO_DEPTH: u32 = 12;
const ELEMENTS: u32 = 13;
const SAMPLER: u32 = 14;
const CORNER_VIEW: u32 = 15;
const VERTEX: u32 = 20;
const COPY: u32 = 21;
const SOLID: u32 = 22;
const SHADE: u32 = 23;
const BLUR: u32 = 24;
const WINDOW: u32 = 25;
const GLASS: u32 = 26;
const PANE: u32 = 27;
/// Views of the texture and the title strip in each slot.
const TEXTURE_VIEWS: u32 = 40;
const STRIP_VIEWS: u32 = 60;

/// A texture that is drawn into and then read.
#[derive(Clone, Copy)]
struct Target {
    surface: u32,
    view: u32,
}

/// Everything a frame shows.
pub struct Scene<'a> {
    pub screen: &'a Screen,
    pub tiles: &'a [Option<Tile>; CLIENTS],
    pub shell: &'a Option<Tile>,
    pub wallpaper: &'a Option<Tile>,
    pub order: &'a [usize; CLIENTS],
    pub focus: usize,
    /// Whether the dock is out, or hidden until the pointer reaches it.
    pub dock: bool,
}

impl Scene<'_> {
    /// The windows on show, back to front, with their slots.
    fn windows(&self) -> impl Iterator<Item = (usize, &Tile)> {
        let workspace = wm::current_workspace();
        self.order.iter().filter_map(move |&index| {
            let tile = self.tiles.get(index)?.as_ref()?;
            (tile.live && !tile.minimised && tile.workspace == workspace).then_some((index, tile))
        })
    }
}

/// A client's surface as a texture.
struct Texture {
    /// The handle it was made over. Handles are never used twice, so this says
    /// whether the window has been given another surface since.
    surface: Handle,
    resource: u32,
    width: u32,
    height: u32,
}

/// A window's title bar as a texture.
struct Strip {
    resource: u32,
    /// What is painted in it: a width, whether it has focus, and the title.
    painted: Option<(u32, bool, &'static str)>,
}

/// The surfaces a scene shows, copied so that nobody can draw in them.
struct Frozen {
    tiles: [Option<Tile>; CLIENTS],
    shell: Option<Tile>,
    wallpaper: Option<Tile>,
    /// The copies: what holds each, and where it is mapped.
    copies: Vec<(Handle, usize)>,
}

impl Frozen {
    fn of(scene: &Scene) -> Result<Self, Error> {
        let mut frozen = Self {
            tiles: [const { None }; CLIENTS],
            shell: None,
            wallpaper: None,
            copies: Vec::new(),
        };
        for (slot, tile) in scene.windows() {
            frozen.tiles[slot] = Some(frozen.copy(tile)?);
        }
        if let Some(shell) = scene.shell {
            frozen.shell = Some(frozen.copy(shell)?);
        }
        if let Some(wallpaper) = scene.wallpaper {
            frozen.wallpaper = Some(frozen.copy(wallpaper)?);
        }
        Ok(frozen)
    }

    fn copy(&mut self, tile: &Tile) -> Result<Tile, Error> {
        let pixels = tile.width as usize * tile.height as usize;
        let at = FROZEN_AT + self.copies.len() * FROZEN_STRIDE;
        let memory = nexus_user::memory_create(pixels * 4)?;
        self.copies.push((memory, at));
        nexus_user::memory_map(memory, at, true)?;
        for index in 0..pixels {
            // SAFETY: both hold `pixels` pixels and are mapped; the client may
            // be writing the one that is read, which is why it is copied.
            unsafe {
                let pixel = core::ptr::read_volatile((tile.mapped_at + index * 4) as *const u32);
                core::ptr::write_volatile((at + index * 4) as *mut u32, pixel);
            }
        }
        let mut copy = tile.clone();
        copy.surface = memory;
        copy.mapped_at = at;
        Ok(copy)
    }

    /// The same scene, of the copies.
    fn scene<'a>(&'a self, scene: &Scene<'a>) -> Scene<'a> {
        Scene {
            screen: scene.screen,
            tiles: &self.tiles,
            shell: &self.shell,
            wallpaper: &self.wallpaper,
            order: scene.order,
            focus: scene.focus,
            dock: scene.dock,
        }
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        for (memory, at) in &self.copies {
            nexus_user::memory_unmap(*memory, *at).ok();
            nexus_user::close(*memory).ok();
        }
    }
}

/// Which painter is in use, and what the GPU has been checked on.
pub struct Painter {
    gpu: Option<Gpu>,
    proved: bool,
    proved_glass: bool,
    /// Somebody wants the next frame checked.
    asked: bool,
    /// The last frame was.
    checked: bool,
}

impl Painter {
    /// Get ready to paint on the GPU, if there is one.
    pub fn open(screen: &Screen) -> Self {
        let gpu = match Gpu::open(screen) {
            Ok(gpu) => {
                nexus_user::log(&format!(
                    "compositor: a GPU to paint with, once it is checked: {}",
                    gpu.renderer
                ))
                .ok();
                Some(gpu)
            }
            Err(Error::NoDevice) => {
                nexus_user::log("compositor: no 3D device; the CPU paints the desktop").ok();
                None
            }
            Err(error) => {
                nexus_user::log(&format!(
                    "compositor: the GPU cannot paint ({error}); the CPU paints the desktop"
                ))
                .ok();
                None
            }
        };
        Self {
            gpu,
            proved: false,
            proved_glass: false,
            asked: false,
            checked: false,
        }
    }

    /// Check the next frame, whatever is on it.
    pub fn ask_for_check(&mut self) {
        if self.gpu.is_some() {
            self.asked = true;
        } else {
            nexus_user::log("compositor: no GPU is painting, so there is nothing to check").ok();
        }
    }

    /// Whether the last frame was painted by both.
    pub fn just_checked(&self) -> bool {
        self.checked
    }

    /// Who paints, for the log.
    pub fn name(&self) -> &'static str {
        if self.gpu.is_some() && self.proved {
            "GPU"
        } else {
            "CPU"
        }
    }

    /// Whether this frame should be painted by both and compared.
    ///
    /// Not before there is something to compare: a desktop whose wallpaper and
    /// windows have not drawn yet is an empty screen, which proves nothing.
    pub fn due(&self, scene: &Scene) -> bool {
        if self.gpu.is_none() {
            return false;
        }
        if self.asked {
            return true;
        }
        if self.proved {
            return !self.proved_glass
                && scene
                    .windows()
                    .any(|(_, tile)| glass_window(tile) && tile.frames > 0);
        }
        scene.shell.as_ref().is_some_and(|tile| tile.frames > 0)
            && scene.wallpaper.as_ref().is_none_or(|tile| tile.frames > 0)
            && scene.windows().any(|(_, tile)| tile.frames > 0)
    }

    /// Paint the damaged part of the framebuffer. `false` means it was not
    /// done and the processor has to.
    pub fn paint(&mut self, scene: &Scene, damage: Region) -> bool {
        self.checked = false;
        if !self.proved {
            return false;
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return false;
        };
        match gpu.paint(scene, damage) {
            Ok(()) => true,
            Err(error) => {
                self.give_up(&format!("{error}"));
                false
            }
        }
    }

    /// Paint the whole screen on the processor and again on the GPU, and use
    /// the GPU from here on only if the two are the same.
    ///
    /// What is left on the screen is the processor's.
    pub fn check(&mut self, scene: &Scene) {
        self.checked = true;
        let whole = everything(scene.screen);
        let frozen = match Frozen::of(scene) {
            Ok(frozen) => frozen,
            Err(error) => {
                self.give_up(&format!("no memory to check it with: {error}"));
                paint_by_hand(scene, whole);
                return;
            }
        };
        let scene = &frozen.scene(scene);
        paint_by_hand(scene, whole);
        let asked = core::mem::take(&mut self.asked);
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        match gpu.compare(scene) {
            Ok(found) if found.acceptable() => {
                let glass = scene.windows().any(|(_, tile)| glass_window(tile));
                let what = if asked {
                    "the screen, when asked,"
                } else if self.proved {
                    "a glass window"
                } else {
                    "the desktop"
                };
                nexus_user::log(&format!(
                    "compositor: the GPU painted {what} as the CPU did: {} pixels compared, {} differ by more than {SLACK}, largest difference {}",
                    found.pixels, found.different, found.largest,
                ))
                .ok();
                self.proved = true;
                self.proved_glass |= glass;
            }
            Ok(found) => {
                let (x, y, theirs, ours) = found.first;
                self.give_up(&format!(
                    "its picture is not the CPU's: {} of {} pixels differ, by up to {}, the first at {x},{y}: {theirs:06x} and not {ours:06x}",
                    found.different, found.pixels, found.largest,
                ));
            }
            Err(error) => self.give_up(&format!("{error}")),
        }
    }

    /// Hand the painting back to the processor, for good.
    fn give_up(&mut self, why: &str) {
        nexus_user::log(&format!(
            "compositor: the GPU does not paint any more ({why}); the CPU carries on"
        ))
        .ok();
        if let Some(gpu) = self.gpu.take() {
            // Its textures and everything else on the host go with it.
            nexus_user::close(gpu.context).ok();
        }
    }
}

/// How two paintings of the same desktop compare.
struct Found {
    pixels: u64,
    different: u64,
    largest: u32,
    /// The first pixel that differs: where, the GPU's, and the processor's.
    first: (u32, u32, u32, u32),
}

impl Found {
    fn acceptable(&self) -> bool {
        self.different * 1_000_000 <= self.pixels * DIFFERENT_PER_MILLION
    }
}

/// The context on the host and what is in it.
struct Gpu {
    context: Handle,
    renderer: String,
    /// The size of everything drawn into: a scanline by the display's height,
    /// so that rows land where the framebuffer has them.
    width: u32,
    height: u32,
    out: u32,
    textures: [Option<Texture>; SLOTS],
    strips: [Option<Strip>; CLIENTS],
    commands: Commands,
}

/// Red, green, blue and one, from a packed colour.
fn rgb(colour: u32) -> [f32; 4] {
    [
        ((colour >> 16) & 0xff) as f32 / 255.0,
        ((colour >> 8) & 0xff) as f32 / 255.0,
        (colour & 0xff) as f32 / 255.0,
        1.0,
    ]
}

impl Gpu {
    fn open(screen: &Screen) -> Result<Self, Error> {
        let mut name = [0u8; 96];
        let context = gpu3d::open(&mut name)?;
        match Self::fill(context, &name, screen) {
            Ok(gpu) => Ok(gpu),
            Err(error) => {
                nexus_user::close(context).ok();
                Err(error)
            }
        }
    }

    /// Everything that lasts as long as the context does.
    fn fill(context: Handle, name: &[u8], screen: &Screen) -> Result<Self, Error> {
        let length = name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name.len());
        let renderer = String::from(core::str::from_utf8(&name[..length]).unwrap_or("?"));
        let (width, height) = (screen.stride, screen.screen_height);

        let mut commands = Commands::new();
        for target in [SCENE, BLUR_ACROSS, BLUR_DOWN] {
            let resource = gpu3d::resource(
                context,
                gpu3d::TARGET_TEXTURE_2D,
                gpu3d::FORMAT_B8G8R8X8_UNORM,
                gpu3d::BIND_RENDER_TARGET | gpu3d::BIND_SAMPLER_VIEW,
                width,
                height,
                None,
            )?;
            commands.create_surface(target.surface, resource, vformat::B8G8R8X8_UNORM);
            commands.create_sampler_view(target.view, resource, vformat::B8G8R8X8_UNORM);
        }
        let framebuffer = Handle(super::SCREEN_HANDLE.load(core::sync::atomic::Ordering::Acquire));
        let out = gpu3d::resource(
            context,
            gpu3d::TARGET_TEXTURE_2D,
            gpu3d::FORMAT_B8G8R8X8_UNORM,
            gpu3d::BIND_RENDER_TARGET,
            width,
            height,
            Some(framebuffer),
        )?;
        commands.create_surface(OUT_SURFACE, out, vformat::B8G8R8X8_UNORM);

        let corner = Self::corner_table(context)?;
        commands.create_sampler_view(CORNER_VIEW, corner, vformat::B8G8R8X8_UNORM);

        // Two triangles over the unit square; the vertex shader puts them
        // where they are wanted.
        let corners: [f32; 24] = [
            0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 1.0, //
            0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0,
        ];
        let vertices = gpu3d::resource(
            context,
            gpu3d::TARGET_BUFFER,
            gpu3d::FORMAT_R8_UNORM,
            gpu3d::BIND_VERTEX_BUFFER,
            (corners.len() * 4) as u32,
            1,
            None,
        )?;
        commands.write_buffer(vertices, 0, &corners.map(f32::to_bits));
        commands.set_vertex_buffer(16, 0, vertices);
        commands.create_vertex_elements(ELEMENTS, &[(0, vformat::R32G32B32A32_FLOAT)]);
        commands.bind(object::VERTEX_ELEMENTS, ELEMENTS);

        commands.create_opaque_blend(OPAQUE);
        commands.create_premultiplied_blend(OVER);
        commands.create_rasterizer(RASTERIZER, Cull::None, true);
        commands.bind(object::RASTERIZER, RASTERIZER);
        commands.create_depth_state(NO_DEPTH, false);
        commands.bind(object::DSA, NO_DEPTH);
        commands.create_nearest_sampler(SAMPLER);
        commands.bind_samplers(stage::FRAGMENT, &[SAMPLER; 4]);
        commands.create_shader(VERTEX, stage::VERTEX, shaders::VERTEX);
        commands.bind_shader(VERTEX, stage::VERTEX);
        for (handle, text) in [
            (COPY, String::from(shaders::COPY)),
            (SOLID, String::from(shaders::SOLID)),
            (SHADE, String::from(shaders::SHADE)),
            (BLUR, shaders::blur()),
            (WINDOW, shaders::window(false)),
            (GLASS, shaders::window(true)),
            (PANE, String::from(shaders::PANE)),
        ] {
            commands.create_shader(handle, stage::FRAGMENT, &text);
        }
        commands.set_viewport(width, height, true);
        gpu3d::submit(context, commands.words())?;
        commands.reset();

        Ok(Self {
            context,
            renderer,
            width,
            height,
            out,
            textures: [const { None }; SLOTS],
            strips: [const { None }; CLIENTS],
            commands,
        })
    }

    /// How much of each pixel near a corner is inside a window, in red, and
    /// how much of it is the ring around the edge, in green.
    ///
    /// The numbers `nexus_ui::rounded_coverage` gives the processor, looked up
    /// rather than worked out again, so the two edges are the same edge. One
    /// quarter is enough: the others are its reflections, and past the last
    /// row or column nothing changes.
    fn corner_table(context: Handle) -> Result<u32, Error> {
        const VIRTUAL: u32 = 64;
        let memory = nexus_user::memory_create((CORNER_SIDE * CORNER_SIDE * 4) as usize)?;
        nexus_user::memory_map(memory, CORNER_AT, true)?;
        for y in 0..CORNER_SIDE {
            for x in 0..CORNER_SIDE {
                let outer = nexus_ui::rounded_coverage(x, y, VIRTUAL, VIRTUAL, 14);
                let inner = if x == 0 || y == 0 {
                    0
                } else {
                    nexus_ui::rounded_coverage(x - 1, y - 1, VIRTUAL - 2, VIRTUAL - 2, 13)
                };
                let ring = outer.saturating_sub(inner);
                let at = CORNER_AT + ((y * CORNER_SIDE + x) * 4) as usize;
                // SAFETY: inside the object mapped just above.
                unsafe {
                    core::ptr::write_volatile(
                        at as *mut u32,
                        (u32::from(outer) << 16) | (u32::from(ring) << 8),
                    );
                }
            }
        }
        let resource = gpu3d::resource(
            context,
            gpu3d::TARGET_TEXTURE_2D,
            gpu3d::FORMAT_B8G8R8X8_UNORM,
            gpu3d::BIND_SAMPLER_VIEW,
            CORNER_SIDE,
            CORNER_SIDE,
            Some(memory),
        )?;
        gpu3d::write(context, resource, (0, 0, CORNER_SIDE, CORNER_SIDE))?;
        // The kernel keeps the pages for as long as the resource needs them.
        nexus_user::memory_unmap(memory, CORNER_AT).ok();
        nexus_user::close(memory).ok();
        Ok(resource)
    }

    /// Make a slot's texture show what is in the client's surface now.
    fn refresh(&mut self, slot: usize, tile: Option<&Tile>) -> Result<(), Error> {
        let view = TEXTURE_VIEWS + slot as u32;
        let current = self.textures[slot].as_ref().map(|texture| texture.surface);
        if current.is_some() && current != tile.map(|tile| tile.surface) {
            if let Some(old) = self.textures[slot].take() {
                self.commands.destroy(object::SAMPLER_VIEW, view);
                gpu3d::free(self.context, old.resource)?;
            }
        }
        let Some(tile) = tile else {
            return Ok(());
        };
        if self.textures[slot].is_none() {
            let resource = gpu3d::resource(
                self.context,
                gpu3d::TARGET_TEXTURE_2D,
                gpu3d::FORMAT_B8G8R8A8_UNORM,
                gpu3d::BIND_SAMPLER_VIEW,
                tile.width,
                tile.height,
                Some(tile.surface),
            )?;
            self.commands
                .create_sampler_view(view, resource, vformat::B8G8R8A8_UNORM);
            self.textures[slot] = Some(Texture {
                surface: tile.surface,
                resource,
                width: tile.width,
                height: tile.height,
            });
            tile.stale.set(Region::of(0, 0, tile.width, tile.height));
        }
        let Some(texture) = &self.textures[slot] else {
            return Ok(());
        };
        let stale = tile.stale.replace(Region::nothing());
        let right = stale.right.min(texture.width);
        let bottom = stale.bottom.min(texture.height);
        if stale.left < right && stale.top < bottom {
            gpu3d::write(
                self.context,
                texture.resource,
                (
                    stale.left,
                    stale.top,
                    right - stale.left,
                    bottom - stale.top,
                ),
            )?;
        }
        Ok(())
    }

    /// Make a window's title strip show its title and its focus.
    fn retitle(&mut self, slot: usize, tile: &Tile, focused: bool) -> Result<(), Error> {
        let at = STRIPS_AT + slot * STRIP_STRIDE;
        if self.strips[slot].is_none() {
            // On a display too wide for the space set aside this is too small
            // for the texture, which is then refused, and the processor paints.
            let bytes = ((self.width * TITLE * 4) as usize).min(STRIP_STRIDE);
            let memory = nexus_user::memory_create(bytes)?;
            nexus_user::memory_map(memory, at, true)?;
            let resource = gpu3d::resource(
                self.context,
                gpu3d::TARGET_TEXTURE_2D,
                gpu3d::FORMAT_B8G8R8X8_UNORM,
                gpu3d::BIND_SAMPLER_VIEW,
                self.width,
                TITLE,
                Some(memory),
            )?;
            self.commands.create_sampler_view(
                STRIP_VIEWS + slot as u32,
                resource,
                vformat::B8G8R8X8_UNORM,
            );
            self.strips[slot] = Some(Strip {
                resource,
                painted: None,
            });
        }
        let Some(strip) = self.strips[slot].as_mut() else {
            return Ok(());
        };
        let wanted = (tile.width, focused, tile.title);
        if strip.painted == Some(wanted) {
            return Ok(());
        }
        let width = tile.width.min(self.width);
        let canvas = Screen {
            at,
            x: 0,
            y: 0,
            width: self.width,
            height: TITLE,
            stride: self.width,
            bytes_per_pixel: 4,
            screen_width: self.width,
            screen_height: TITLE,
            configured: true,
        };
        super::clip::set(Region::of(0, 0, width, TITLE));
        fill(&canvas, 0, 0, width, TITLE, title_colour(focused));
        title_contents(&canvas, 0, 0, width, tile.title, focused);
        gpu3d::write(self.context, strip.resource, (0, 0, width, TITLE))?;
        strip.painted = Some(wanted);
        Ok(())
    }

    /// Draw a rectangle with a shader.
    ///
    /// `place` is where it goes on the target; `local` is the corner and size
    /// of the same rectangle in whatever coordinates the shader works in.
    fn quad(
        &mut self,
        shader: u32,
        blend: u32,
        views: &[u32],
        place: [f32; 4],
        local: [f32; 4],
        constants: &[f32],
    ) {
        let to_clip = [
            2.0 / self.width as f32,
            -2.0 / self.height as f32,
            -1.0,
            1.0,
        ];
        let mut vertex = [0.0f32; 12];
        vertex[..4].copy_from_slice(&place);
        vertex[4..8].copy_from_slice(&to_clip);
        vertex[8..].copy_from_slice(&local);
        self.commands.bind(object::BLEND, blend);
        self.commands.bind_shader(shader, stage::FRAGMENT);
        if !views.is_empty() {
            self.commands.set_sampler_views(stage::FRAGMENT, views);
        }
        self.commands.set_constants(stage::VERTEX, &vertex);
        self.commands.set_constants(stage::FRAGMENT, constants);
        self.commands.draw_triangles(0, 6);
    }

    /// One over the size of the targets, which turns a pixel into a texture
    /// coordinate.
    fn texel(&self) -> [f32; 2] {
        [1.0 / self.width as f32, 1.0 / self.height as f32]
    }

    /// Blur what is in the scene under a rectangle, into `BLUR_DOWN`, and go
    /// back to drawing into the scene.
    fn blur_behind(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let [across, down] = self.texel();
        // The first pass covers the rows above and below that the second
        // reads.
        let top = y.saturating_sub(BLUR_RADIUS);
        let bottom = (y + height + BLUR_RADIUS).min(self.height);
        let left = x.saturating_sub(BLUR_RADIUS);
        let right = (x + width + BLUR_RADIUS).min(self.width);
        if (right - left) * (bottom - top) > BLUR_LIMIT {
            // More than the processor will blur, so the same clear glass.
            let place = [x as f32, y as f32, width as f32, height as f32];
            self.commands.set_framebuffer(&[BLUR_DOWN.surface], None);
            self.quad(
                COPY,
                OPAQUE,
                &[SCENE.view],
                place,
                place,
                &[across, down, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
            );
            self.commands.set_framebuffer(&[SCENE.surface], None);
            return;
        }
        let passes = [
            (BLUR_ACROSS, SCENE.view, top, bottom - top, [across, 0.0]),
            (BLUR_DOWN, BLUR_ACROSS.view, y, height, [0.0, down]),
        ];
        for (target, source, y, height, step) in passes {
            let place = [x as f32, y as f32, width as f32, height as f32];
            self.commands.set_framebuffer(&[target.surface], None);
            self.quad(
                BLUR,
                OPAQUE,
                &[source],
                place,
                place,
                &[across, down, 0.0, 0.0, step[0], step[1], 0.0, 0.0],
            );
        }
        self.commands.set_framebuffer(&[SCENE.surface], None);
    }

    /// Bring every texture up to date and write the whole scene as commands,
    /// ending in `surface`.
    fn compose(&mut self, scene: &Scene, surface: u32) -> Result<(), Error> {
        self.commands.reset();
        for (slot, tile) in scene.tiles.iter().enumerate() {
            // A window that has gone gives its texture back; one that is only
            // hidden keeps it, and what it draws meanwhile waits.
            match tile.as_ref().filter(|tile| tile.live) {
                None => self.refresh(slot, None)?,
                Some(tile) if scene.windows().any(|(index, _)| index == slot) => {
                    self.refresh(slot, Some(tile))?;
                    self.retitle(slot, tile, slot == scene.focus)?;
                }
                Some(_) => {}
            }
        }
        self.refresh(SHELL_SLOT, scene.shell.as_ref())?;
        self.refresh(WALL_SLOT, scene.wallpaper.as_ref())?;

        let [across, down] = self.texel();
        self.commands.set_framebuffer(&[SCENE.surface], None);
        self.commands.clear(rgb(BACKGROUND), None);
        if let Some(wall) = scene.wallpaper {
            let size = [wall.width as f32, wall.height as f32];
            self.quad(
                COPY,
                OPAQUE,
                &[TEXTURE_VIEWS + WALL_SLOT as u32],
                [wall.x as f32, wall.y as f32, size[0], size[1]],
                [0.0, 0.0, size[0], size[1]],
                &[1.0 / size[0], 1.0 / size[1], 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
            );
        }
        for (slot, tile) in scene.windows() {
            self.compose_window(slot, tile, slot == scene.focus);
        }
        self.compose_strip(scene);

        // Brightness and Night Shift, on the way out, by the factors the
        // processor's `grade` uses.
        let (red, green, blue) = super::grading();
        self.commands.set_framebuffer(&[surface], None);
        let whole = [0.0, 0.0, self.width as f32, self.height as f32];
        self.quad(
            COPY,
            OPAQUE,
            &[SCENE.view],
            whole,
            whole,
            &[
                across,
                down,
                0.0,
                0.0,
                red as f32 / 256.0,
                green as f32 / 256.0,
                blue as f32 / 256.0,
                1.0,
            ],
        );
        Ok(())
    }

    /// One window: its shadow, and then everything inside its edge.
    fn compose_window(&mut self, slot: usize, tile: &Tile, focused: bool) {
        let glass = glass_window(tile);
        let [across, down] = self.texel();
        let (x, y) = (tile.x as f32, tile.y as f32);
        let (width, height) = (tile.width as f32, tile.height as f32);
        let reach = SHADOW as f32;
        let [r, g, b, _] = rgb(0x0017_1e38);
        self.quad(
            SHADE,
            OVER,
            &[],
            [
                x - reach,
                y - reach,
                width + 2.0 * reach,
                height + 2.0 * reach,
            ],
            [-reach, -reach, width + 2.0 * reach, height + 2.0 * reach],
            &[width, height, 0.0, 0.0, r, g, b, 1.0],
        );
        if glass {
            self.blur_behind(tile.x, tile.y, tile.width, tile.height);
        }
        let ring = rgb(if focused { 0x00c3_cddd } else { 0x00a3_afc2 });
        let grip = rgb(accent(if focused { 220 } else { 90 }));
        let mut constants = [0.0f32; 20];
        constants[..4].copy_from_slice(&[width, height, 1.0 / width, 1.0 / height]);
        constants[4..6].copy_from_slice(&[across, 1.0 / TITLE as f32]);
        constants[8..12].copy_from_slice(&ring);
        constants[12..16].copy_from_slice(&grip);
        constants[16..18].copy_from_slice(&[across, down]);
        let views = [
            TEXTURE_VIEWS + slot as u32,
            STRIP_VIEWS + slot as u32,
            CORNER_VIEW,
            BLUR_DOWN.view,
        ];
        self.quad(
            if glass { GLASS } else { WINDOW },
            OVER,
            &views[..if glass { 4 } else { 3 }],
            [x, y, width, height],
            [0.0, 0.0, width, height],
            &constants,
        );
    }

    /// The desktop's surface, in its two places: the bar along the top and the
    /// dock along the bottom.
    fn compose_strip(&mut self, scene: &Scene) {
        let screen = scene.screen;
        let Some(shell) = scene.shell else {
            let place = [
                screen.x as f32,
                screen.taskbar_y() as f32,
                screen.width as f32,
                TASKBAR as f32,
            ];
            self.quad(SOLID, OPAQUE, &[], place, place, &rgb(0x0006_0d1a));
            return;
        };
        let [across, down] = self.texel();
        let mut slices = Vec::with_capacity(2);
        slices.push((0, TOP_BAR, screen.y + TOP_BAR_AT));
        if scene.dock {
            slices.push((
                TOP_BAR,
                shell.height.saturating_sub(TOP_BAR),
                shell.y + TOP_BAR,
            ));
        }
        for (source, height, y) in slices {
            self.blur_behind(shell.x, y, shell.width, height);
            let size = [shell.width as f32, height as f32];
            self.quad(
                PANE,
                OVER,
                &[TEXTURE_VIEWS + SHELL_SLOT as u32, BLUR_DOWN.view],
                [shell.x as f32, y as f32, size[0], size[1]],
                [0.0, source as f32, size[0], size[1]],
                &[
                    1.0 / shell.width as f32,
                    1.0 / shell.height as f32,
                    0.0,
                    0.0,
                    across,
                    down,
                    0.0,
                    0.0,
                ],
            );
        }
    }

    /// Paint the scene and bring the damaged part of it to the framebuffer.
    fn paint(&mut self, scene: &Scene, damage: Region) -> Result<(), Error> {
        self.compose(scene, OUT_SURFACE)?;
        gpu3d::submit(self.context, self.commands.words())?;
        gpu3d::read(
            self.context,
            self.out,
            (
                damage.left,
                damage.top,
                damage.right - damage.left,
                damage.bottom - damage.top,
            ),
        )
    }

    /// Paint into memory of its own and compare that with the framebuffer.
    fn compare(&mut self, scene: &Scene) -> Result<Found, Error> {
        let memory = nexus_user::memory_create((self.width * self.height * 4) as usize)?;
        let found = self.compare_in(scene, memory);
        nexus_user::memory_unmap(memory, PROOF_AT).ok();
        nexus_user::close(memory).ok();
        found
    }

    fn compare_in(&mut self, scene: &Scene, memory: Handle) -> Result<Found, Error> {
        nexus_user::memory_map(memory, PROOF_AT, true)?;
        let proof = gpu3d::resource(
            self.context,
            gpu3d::TARGET_TEXTURE_2D,
            gpu3d::FORMAT_B8G8R8X8_UNORM,
            gpu3d::BIND_RENDER_TARGET,
            self.width,
            self.height,
            Some(memory),
        )?;
        let mut made = Commands::new();
        made.create_surface(PROOF_SURFACE, proof, vformat::B8G8R8X8_UNORM);
        gpu3d::submit(self.context, made.words())?;
        self.compose(scene, PROOF_SURFACE)?;
        self.commands.set_framebuffer(&[SCENE.surface], None);
        self.commands.destroy(object::SURFACE, PROOF_SURFACE);
        gpu3d::submit(self.context, self.commands.words())?;
        gpu3d::read(self.context, proof, (0, 0, self.width, self.height))?;
        gpu3d::free(self.context, proof)?;

        let screen = scene.screen;
        let mut found = Found {
            pixels: 0,
            different: 0,
            largest: 0,
            first: (0, 0, 0, 0),
        };
        for y in screen.y..screen.y + screen.height {
            for x in screen.x..screen.x + screen.width {
                let offset = (y as usize * self.width as usize + x as usize) * 4;
                // SAFETY: both are mapped, `width` pixels a row and at least
                // `height` rows, and the rectangle is inside the screen.
                let (theirs, ours) = unsafe {
                    (
                        core::ptr::read_volatile((PROOF_AT + offset) as *const u32) & 0x00ff_ffff,
                        core::ptr::read_volatile((screen.at + offset) as *const u32) & 0x00ff_ffff,
                    )
                };
                found.pixels += 1;
                if theirs == ours {
                    continue;
                }
                let by = [0, 8, 16].iter().fold(0, |worst: u32, shift| {
                    worst.max(((theirs >> shift) & 0xff).abs_diff((ours >> shift) & 0xff))
                });
                found.largest = found.largest.max(by);
                if by > SLACK {
                    if found.different == 0 {
                        found.first = (x, y, theirs, ours);
                    }
                    found.different += 1;
                }
            }
        }
        Ok(found)
    }
}

/// The shaders, in TGSI, which is what virgl takes.
///
/// All of them share one vertex shader. `IN[0]` is the pixel in the
/// rectangle's own coordinates and `IN[1]` the same pixel on the target, both
/// at pixel centres.
mod shaders {
    use alloc::format;
    use alloc::string::String;

    use super::BLUR_RADIUS;

    /// `CONST[0]` is the rectangle, `CONST[1]` turns pixels into clip space,
    /// and `CONST[2]` is the rectangle in local coordinates.
    pub const VERTEX: &str = "VERT
DCL IN[0]
DCL OUT[0], POSITION
DCL OUT[1], GENERIC[0]
DCL OUT[2], GENERIC[1]
DCL CONST[0..2]
DCL TEMP[0..1]
IMM[0] FLT32 { 0.0, 1.0, 0.0, 0.0 }
  0: MAD TEMP[0].xy, IN[0].xyyy, CONST[0].zwww, CONST[0].xyyy
  1: MAD TEMP[1].xy, TEMP[0].xyyy, CONST[1].xyyy, CONST[1].zwww
  2: MOV TEMP[1].zw, IMM[0].xxxy
  3: MOV OUT[0], TEMP[1]
  4: MAD TEMP[0].zw, IN[0].xxxy, CONST[2].zzzw, CONST[2].xxxy
  5: MOV OUT[1], TEMP[0].zwzw
  6: MOV OUT[2], TEMP[0].xyxy
  7: END
";

    /// A texture, scaled by `CONST[1]`. `CONST[0].xy` is one over its size.
    pub const COPY: &str = "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL IN[0], GENERIC[0], PERSPECTIVE
DCL OUT[0], COLOR
DCL SAMP[0]
DCL SVIEW[0], 2D, FLOAT
DCL CONST[0..1]
DCL TEMP[0]
  0: MUL TEMP[0].xy, IN[0].xyyy, CONST[0].xyyy
  1: TEX TEMP[0], TEMP[0], SAMP[0], 2D
  2: MUL OUT[0].xyz, TEMP[0], CONST[1]
  3: MOV OUT[0].w, CONST[1].wwww
  4: END
";

    /// One colour.
    pub const SOLID: &str = "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL OUT[0], COLOR
DCL CONST[0]
  0: MOV OUT[0], CONST[0]
  1: END
";

    /// The shadow around a window: nothing inside it, and outside, less the
    /// further away, by the larger of the two distances. `CONST[0].xy` is the
    /// window's size and `CONST[1]` the colour.
    pub const SHADE: &str = "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL IN[0], GENERIC[0], PERSPECTIVE
DCL OUT[0], COLOR
DCL CONST[0..1]
DCL TEMP[0..1]
IMM[0] FLT32 { 1.0, 0.0, 12.0, 0.01568627451 }
  0: FLR TEMP[0].xy, IN[0].xyyy
  1: ADD TEMP[0].zw, TEMP[0].xxxy, -CONST[0].xxxy
  2: ADD TEMP[0].zw, TEMP[0].zzzw, IMM[0].xxxx
  3: MAX TEMP[0].xy, -TEMP[0].xyyy, TEMP[0].zwww
  4: MAX TEMP[0].x, TEMP[0].xxxx, TEMP[0].yyyy
  5: SLT TEMP[1].x, IMM[0].yyyy, TEMP[0].xxxx
  6: ADD TEMP[1].y, IMM[0].zzzz, -TEMP[0].xxxx
  7: MAX TEMP[1].y, TEMP[1].yyyy, IMM[0].yyyy
  8: MUL TEMP[1].y, TEMP[1].yyyy, IMM[0].wwww
  9: MUL TEMP[1].x, TEMP[1].xxxx, TEMP[1].yyyy
 10: MUL OUT[0].xyz, CONST[1], TEMP[1].xxxx
 11: MOV OUT[0].w, TEMP[1].xxxx
 12: END
";

    /// A slice of the desktop's strip: glass with no frame around it.
    /// `CONST[0].xy` is one over the strip's size, `CONST[1].xy` one over the
    /// target's. A pixel that is all zeros is not there at all; one with no
    /// alpha is opaque; any other lets the blur through.
    pub const PANE: &str = "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL IN[0], GENERIC[0], PERSPECTIVE
DCL IN[1], GENERIC[1], PERSPECTIVE
DCL OUT[0], COLOR
DCL SAMP[0]
DCL SAMP[1]
DCL SVIEW[0], 2D, FLOAT
DCL SVIEW[1], 2D, FLOAT
DCL CONST[0..1]
DCL TEMP[0..2]
IMM[0] FLT32 { 0.0, 1.0, 0.0, 0.0 }
  0: MUL TEMP[0].xy, IN[0].xyyy, CONST[0].xyyy
  1: TEX TEMP[0], TEMP[0], SAMP[0], 2D
  2: MUL TEMP[1].xy, IN[1].xyyy, CONST[1].xyyy
  3: TEX TEMP[1], TEMP[1], SAMP[1], 2D
  4: SEQ TEMP[2].x, TEMP[0].wwww, IMM[0].xxxx
  5: LRP TEMP[1].xyz, TEMP[0].wwww, TEMP[0], TEMP[1]
  6: DP4 TEMP[2].y, TEMP[0], TEMP[0]
  7: SNE TEMP[2].y, TEMP[2].yyyy, IMM[0].xxxx
  8: LRP TEMP[0].xyz, TEMP[2].xxxx, TEMP[0], TEMP[1]
  9: MUL OUT[0].xyz, TEMP[0], TEMP[2].yyyy
 10: MOV OUT[0].w, TEMP[2].yyyy
 11: END
";

    /// A shader being written, with its instructions numbered.
    struct Text {
        text: String,
        line: u32,
    }

    impl Text {
        fn new(head: String) -> Self {
            Self {
                text: head,
                line: 0,
            }
        }

        fn put(&mut self, instruction: &str) {
            self.text
                .push_str(&format!("{:3}: {instruction}\n", self.line));
            self.line += 1;
        }
    }

    /// One direction of the box blur. `CONST[0].xy` is one over the target's
    /// size and `CONST[1].xy` one texel along the way.
    ///
    /// `nexus_ui::glass::blur` divides whole numbers and drops the remainder,
    /// so this does too: 255 levels over 17 samples is 15, and the floor puts
    /// the sum on the level the processor would have picked.
    pub fn blur() -> String {
        const SAMPLES: u32 = 2 * BLUR_RADIUS + 1;
        let mut shader = Text::new(format!(
            "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL IN[0], GENERIC[0], PERSPECTIVE
DCL OUT[0], COLOR
DCL SAMP[0]
DCL SVIEW[0], 2D, FLOAT
DCL CONST[0..1]
DCL TEMP[0..2]
IMM[0] FLT32 {{ -{BLUR_RADIUS}.0, {}.0, 0.02, 0.003921568627 }}
IMM[1] FLT32 {{ 0.0, 1.0, 0.0, 0.0 }}
",
            255 / SAMPLES
        ));
        shader.put("MUL TEMP[0].xy, IN[0].xyyy, CONST[0].xyyy");
        shader.put("MAD TEMP[0].xy, CONST[1].xyyy, IMM[0].xxxx, TEMP[0].xyyy");
        shader.put("MOV TEMP[2], IMM[1].xxxx");
        for sample in 0..SAMPLES {
            if sample > 0 {
                shader.put("ADD TEMP[0].xy, TEMP[0].xyyy, CONST[1].xyyy");
            }
            shader.put("TEX TEMP[1], TEMP[0], SAMP[0], 2D");
            shader.put("ADD TEMP[2].xyz, TEMP[2], TEMP[1]");
        }
        shader.put("MAD TEMP[2].xyz, TEMP[2], IMM[0].yyyy, IMM[0].zzzz");
        shader.put("FLR TEMP[2].xyz, TEMP[2]");
        shader.put("MUL OUT[0].xyz, TEMP[2], IMM[0].wwww");
        shader.put("MOV OUT[0].w, IMM[1].yyyy");
        shader.put("END");
        shader.text
    }

    /// A window: its contents, its title bar over the top of them, the grip in
    /// its corner, the ring around its edge, and all of it cut to its rounded
    /// shape. With `glass`, the contents lie over the blurred scene.
    ///
    /// `CONST[0]` is the window's size and one over it; `CONST[1].xy` one over
    /// the title strip's size; `CONST[2]` the ring's colour; `CONST[3]` the
    /// grip's; `CONST[4].xy` one over the target's size.
    pub fn window(glass: bool) -> String {
        let mut head = String::from(
            "FRAG
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1
DCL IN[0], GENERIC[0], PERSPECTIVE
DCL IN[1], GENERIC[1], PERSPECTIVE
DCL OUT[0], COLOR
",
        );
        let textures = if glass { 4 } else { 3 };
        for index in 0..textures {
            head.push_str(&format!("DCL SAMP[{index}]\n"));
        }
        for index in 0..textures {
            head.push_str(&format!("DCL SVIEW[{index}], 2D, FLOAT\n"));
        }
        head.push_str(
            "DCL CONST[0..4]
DCL TEMP[0..7]
IMM[0] FLT32 { 0.5, 1.0, 0.0, 0.0625 }
IMM[1] FLT32 { 2.0, 5.0, 8.0, 32.0 }
",
        );
        let mut shader = Text::new(head);
        // TEMP[0].xy: the pixel. TEMP[1].xy: how far it is from the last
        // column and row. TEMP[2]: the corner table, inside and ring.
        shader.put("FLR TEMP[0].xy, IN[0].xyyy");
        shader.put("ADD TEMP[1].xy, CONST[0].xyyy, -TEMP[0].xyyy");
        shader.put("ADD TEMP[1].xy, TEMP[1].xyyy, -IMM[0].yyyy");
        shader.put("MIN TEMP[2].xy, TEMP[0].xyyy, TEMP[1].xyyy");
        shader.put("ADD TEMP[2].xy, TEMP[2].xyyy, IMM[0].xxxx");
        shader.put("MUL TEMP[2].xy, TEMP[2].xyyy, IMM[0].wwww");
        shader.put("TEX TEMP[2], TEMP[2], SAMP[2], 2D");
        // TEMP[3]: the contents. TEMP[4]: the title strip. TEMP[5].x: whether
        // this is the title bar; .z: how much of the pixel is covered.
        shader.put("MUL TEMP[3].xy, IN[0].xyyy, CONST[0].zwww");
        shader.put("TEX TEMP[3], TEMP[3], SAMP[0], 2D");
        shader.put("MUL TEMP[4].xy, IN[0].xyyy, CONST[1].xyyy");
        shader.put("TEX TEMP[4], TEMP[4], SAMP[1], 2D");
        shader.put("SLT TEMP[5].x, TEMP[0].yyyy, IMM[1].wwww");
        if glass {
            shader.put("MUL TEMP[6].xy, IN[1].xyyy, CONST[4].xyyy");
            shader.put("TEX TEMP[6], TEMP[6], SAMP[3], 2D");
            shader.put("SEQ TEMP[7].x, TEMP[3].wwww, IMM[0].zzzz");
            shader.put("LRP TEMP[6].xyz, TEMP[3].wwww, TEMP[3], TEMP[6]");
            shader.put("DP4 TEMP[5].y, TEMP[3], TEMP[3]");
            shader.put("SNE TEMP[5].y, TEMP[5].yyyy, IMM[0].zzzz");
            shader.put("LRP TEMP[3].xyz, TEMP[7].xxxx, TEMP[3], TEMP[6]");
            shader.put("MAX TEMP[5].y, TEMP[5].yyyy, TEMP[5].xxxx");
            shader.put("MUL TEMP[5].z, TEMP[2].xxxx, TEMP[5].yyyy");
        } else {
            shader.put("MOV TEMP[5].z, TEMP[2].xxxx");
        }
        shader.put("LRP TEMP[3].xyz, TEMP[5].xxxx, TEMP[4], TEMP[3]");
        // The grip: three diagonals, where the two distances from the far
        // corner add up to two, five or eight.
        shader.put("ADD TEMP[7].x, TEMP[1].xxxx, TEMP[1].yyyy");
        shader.put("SEQ TEMP[7].yzw, TEMP[7].xxxx, IMM[1].xxyz");
        shader.put("ADD TEMP[7].y, TEMP[7].yyyy, TEMP[7].zzzz");
        shader.put("ADD TEMP[7].y, TEMP[7].yyyy, TEMP[7].wwww");
        shader.put("LRP TEMP[3].xyz, TEMP[7].yyyy, CONST[3], TEMP[3]");
        shader.put("MAX TEMP[5].z, TEMP[5].zzzz, TEMP[7].yyyy");
        // The ring over all of it, as one premultiplied colour and alpha.
        shader.put("ADD TEMP[6].x, IMM[0].yyyy, -TEMP[2].yyyy");
        shader.put("MUL TEMP[6].y, TEMP[5].zzzz, TEMP[6].xxxx");
        shader.put("MUL TEMP[3].xyz, TEMP[3], TEMP[6].yyyy");
        shader.put("MAD OUT[0].xyz, CONST[2], TEMP[2].yyyy, TEMP[3]");
        shader.put("ADD TEMP[6].z, IMM[0].yyyy, -TEMP[5].zzzz");
        shader.put("MAD OUT[0].w, -TEMP[6].zzzz, TEMP[6].xxxx, IMM[0].yyyy");
        shader.put("END");
        shader.text
    }
}
