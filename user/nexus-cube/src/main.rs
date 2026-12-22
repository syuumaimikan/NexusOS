//! A cube, turning, drawn by the host's GPU.
//!
//! The first program on NexusOS that draws with a GPU. It opens a 3D context
//! (`nexus_user::gpu3d`), gives the GPU its window's own surface as a render
//! target, and every frame submits a command stream (`nexus_virgl`) that the
//! host's virglrenderer runs: the transform, the lighting and the rasterising
//! all happen on the GPU, and the finished frame is transferred straight into
//! the surface the compositor shows. The processor computes one matrix a frame
//! and draws the line of text on top.
//!
//! # What this is not
//!
//! The GPU is the *host's*, reached through QEMU's paravirtual virtio-gpu.
//! There is no driver here for a physical card. On a machine with no 3D device
//! it says so and draws the cube with the processor instead.
//!
//! # What it checks
//!
//! Before the first frame it draws a red triangle in the top half of a blue
//! screen and reads two pixels of its own window back: red at the top and blue
//! at the bottom means the GPU's pixels arrived in the window's memory, in the
//! right format and the right way up. Then the first frame of the cube must
//! have the cube in the middle and the background in the corners.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::panic::PanicInfo;

use nexus_ui::{Canvas, Colour};
use nexus_user::gpu3d;
use nexus_user::Handle;
use nexus_virgl::math::Matrix;
use nexus_virgl::{format as vformat, object, stage, Commands, Cull};
use nexus_window::{App, Window};

#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

const COMPOSITOR: Handle = Handle(1);
const SURFACE_AT: usize = 0x0000_0000_3000_0000;

/// Four megabytes: the CPU fallback's anti-aliasing buffer is the largest
/// thing here, at most 256 by 256 pixels of 24 bytes.
const HEAP: usize = 4 * 1024 * 1024;

/// How many frames before the program says how it went.
const REPORT_AFTER: u32 = 120;

/// Frames are asked for this often. The compositor's acknowledgement is what
/// actually paces them.
const TICK_MS: u64 = 16;

/// Object handles in this program's context. Its own namespace, so small
/// numbers are fine.
const COLOUR_SURFACE: u32 = 1;
const DEPTH_SURFACE: u32 = 2;
const BLEND: u32 = 3;
const RASTERIZER: u32 = 4;
const DEPTH_STATE: u32 = 5;
const VERTEX_SHADER: u32 = 6;
const FRAGMENT_SHADER: u32 = 7;
const ELEMENTS: u32 = 8;

/// Position, normal and colour: four floats each.
const STRIDE: u32 = 48;
const FLOATS_PER_VERTEX: usize = 12;

/// The cube's thirty-six vertices, then the three of the test triangle.
const CUBE_VERTICES: u32 = 36;
const PROBE_FIRST: u32 = 36;
const ALL_VERTICES: usize = 39;

/// The host's GL keeps its first row at the bottom; a window's is at the top.
const TOP_FIRST: bool = true;

/// The rows of a `height`-row surface the user can see: the compositor draws
/// its title bar over the first `nexus_ui::TITLE_BAR` of them. Returns the
/// first visible row and how many there are.
fn visible(height: u32) -> (u32, u32) {
    let top = nexus_ui::TITLE_BAR.min(height / 2);
    (top, height - top)
}

const BACKGROUND: [f32; 4] = [0.035, 0.05, 0.10, 1.0];

/// Transform with CONST[0..3] (the matrix, by columns), light with CONST[4]
/// (towards the light, in the cube's own space) and CONST[5] (ambient,
/// diffuse, zero).
const VERTEX_TGSI: &str = "VERT\n\
DCL IN[0]\n\
DCL IN[1]\n\
DCL IN[2]\n\
DCL OUT[0], POSITION\n\
DCL OUT[1], COLOR\n\
DCL CONST[0..5]\n\
DCL TEMP[0..1]\n\
\x20 0: MUL TEMP[0], CONST[0], IN[0].xxxx\n\
\x20 1: MAD TEMP[0], CONST[1], IN[0].yyyy, TEMP[0]\n\
\x20 2: MAD TEMP[0], CONST[2], IN[0].zzzz, TEMP[0]\n\
\x20 3: MAD OUT[0], CONST[3], IN[0].wwww, TEMP[0]\n\
\x20 4: DP3 TEMP[1].x, IN[1], CONST[4]\n\
\x20 5: MAX TEMP[1].x, TEMP[1].xxxx, CONST[5].zzzz\n\
\x20 6: MAD TEMP[1].x, TEMP[1].xxxx, CONST[5].yyyy, CONST[5].xxxx\n\
\x20 7: MUL OUT[1].xyz, IN[2], TEMP[1].xxxx\n\
\x20 8: MOV OUT[1].w, IN[2].wwww\n\
\x20 9: END\n";

const FRAGMENT_TGSI: &str = "FRAG\n\
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1\n\
DCL IN[0], COLOR, COLOR\n\
DCL OUT[0], COLOR\n\
\x20 0: MOV OUT[0], IN[0]\n\
\x20 1: END\n";

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    nexus_user::log(&format!("cube: PANIC: {info}")).ok();
    nexus_user::exit_with(101)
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

fn log(message: &str) {
    nexus_user::log(message).ok();
}

/// The vertex data: six faces of two triangles, each face its own colour and
/// normal, then the test triangle.
fn vertices() -> [f32; ALL_VERTICES * FLOATS_PER_VERTEX] {
    /// A face: its normal, two axes in its plane, and a colour.
    type Face = ([f32; 3], [f32; 3], [f32; 3], [f32; 3]);
    const FACES: [Face; 6] = [
        (
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.27, 0.63, 0.94],
        ),
        (
            [0.0, 0.0, -1.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.86, 0.39, 0.31],
        ),
        (
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
            [0.94, 0.73, 0.27],
        ),
        (
            [-1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
            [0.43, 0.86, 0.75],
        ),
        (
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.71, 0.43, 0.86],
        ),
        (
            [0.0, -1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.36, 0.45, 0.70],
        ),
    ];
    let mut out = [0.0f32; ALL_VERTICES * FLOATS_PER_VERTEX];
    let mut at = 0;
    let mut push = |position: [f32; 3], normal: [f32; 3], colour: [f32; 3]| {
        out[at..at + FLOATS_PER_VERTEX].copy_from_slice(&[
            position[0],
            position[1],
            position[2],
            1.0,
            normal[0],
            normal[1],
            normal[2],
            0.0,
            colour[0],
            colour[1],
            colour[2],
            1.0,
        ]);
        at += FLOATS_PER_VERTEX;
    };
    for (normal, u, v, colour) in FACES {
        let corner = |a: f32, b: f32| {
            [
                normal[0] + u[0] * a + v[0] * b,
                normal[1] + u[1] * a + v[1] * b,
                normal[2] + u[2] * a + v[2] * b,
            ]
        };
        let (p0, p1, p2, p3) = (
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        );
        for position in [p0, p1, p2, p0, p2, p3] {
            push(position, normal, colour);
        }
    }
    // The test triangle, already in clip space: across the top, down to a
    // point a little above the middle. Pure red, lit by ambient alone.
    for position in [[-1.0, 1.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.2, 0.0]] {
        push(position, [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
    }
    out
}

/// The six constants the vertex shader reads.
fn constants(matrix: &Matrix, light: [f32; 3], ambient: f32, diffuse: f32) -> [f32; 24] {
    let mut out = [0.0f32; 24];
    out[..16].copy_from_slice(&matrix.flat());
    out[16..19].copy_from_slice(&light);
    out[20] = ambient;
    out[21] = diffuse;
    out
}

/// Red, green and blue of a surface pixel.
fn channels(colour: Colour) -> (u32, u32, u32) {
    let value = colour.0;
    ((value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff)
}

fn near(got: (u32, u32, u32), want: (u32, u32, u32), slack: u32) -> bool {
    got.0.abs_diff(want.0) <= slack
        && got.1.abs_diff(want.1) <= slack
        && got.2.abs_diff(want.2) <= slack
}

/// What this program holds on the GPU.
struct Gpu {
    context: Handle,
    renderer: String,
    /// The render target over the window's surface, and the depth buffer,
    /// both remade when the window is.
    target: Option<u32>,
    depth: Option<u32>,
    commands: Commands,
    /// Whether the surfaces in the context name the current resources.
    surfaces_made: bool,
    probed: bool,
}

impl Gpu {
    /// Open a context and set up everything that does not depend on the
    /// window's size.
    fn open() -> Result<Self, String> {
        let mut name = [0u8; 96];
        let context = gpu3d::open(&mut name).map_err(|error| format!("{error}"))?;
        let length = name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name.len());
        let renderer = String::from(core::str::from_utf8(&name[..length]).unwrap_or("?"));

        let data = vertices();
        let bytes = (data.len() * 4) as u32;
        let vertices = gpu3d::resource(
            context,
            gpu3d::TARGET_BUFFER,
            gpu3d::FORMAT_R8_UNORM,
            gpu3d::BIND_VERTEX_BUFFER,
            bytes,
            1,
            None,
        )
        .map_err(|error| format!("no vertex buffer: {error}"))?;

        let mut commands = Commands::new();
        commands.create_opaque_blend(BLEND);
        commands.bind(object::BLEND, BLEND);
        commands.create_rasterizer(RASTERIZER, Cull::None, true);
        commands.bind(object::RASTERIZER, RASTERIZER);
        commands.create_depth_state(DEPTH_STATE, true);
        commands.bind(object::DSA, DEPTH_STATE);
        commands.create_shader(VERTEX_SHADER, stage::VERTEX, VERTEX_TGSI);
        commands.bind_shader(VERTEX_SHADER, stage::VERTEX);
        commands.create_shader(FRAGMENT_SHADER, stage::FRAGMENT, FRAGMENT_TGSI);
        commands.bind_shader(FRAGMENT_SHADER, stage::FRAGMENT);
        commands.create_vertex_elements(
            ELEMENTS,
            &[
                (0, vformat::R32G32B32A32_FLOAT),
                (16, vformat::R32G32B32A32_FLOAT),
                (32, vformat::R32G32B32A32_FLOAT),
            ],
        );
        commands.bind(object::VERTEX_ELEMENTS, ELEMENTS);
        let words: alloc::vec::Vec<u32> = data.iter().map(|value| value.to_bits()).collect();
        commands.write_buffer(vertices, 0, &words);
        commands.set_vertex_buffer(STRIDE, 0, vertices);
        gpu3d::submit(context, commands.words())
            .map_err(|error| format!("the host refused the set-up: {error}"))?;

        Ok(Self {
            context,
            renderer,
            target: None,
            depth: None,
            commands,
            surfaces_made: false,
            probed: false,
        })
    }

    /// Make the render target over `surface`, and a depth buffer to match.
    fn attach(&mut self, surface: Handle, width: u32, height: u32) -> Result<(), String> {
        for old in [self.target.take(), self.depth.take()]
            .into_iter()
            .flatten()
        {
            gpu3d::free(self.context, old).ok();
        }
        self.target = Some(
            gpu3d::resource(
                self.context,
                gpu3d::TARGET_TEXTURE_2D,
                gpu3d::FORMAT_B8G8R8X8_UNORM,
                gpu3d::BIND_RENDER_TARGET,
                width,
                height,
                Some(surface),
            )
            .map_err(|error| format!("no render target over the window: {error}"))?,
        );
        self.depth = Some(
            gpu3d::resource(
                self.context,
                gpu3d::TARGET_TEXTURE_2D,
                gpu3d::FORMAT_S8_UINT_Z24_UNORM,
                gpu3d::BIND_DEPTH_STENCIL,
                width,
                height,
                None,
            )
            .map_err(|error| format!("no depth buffer: {error}"))?,
        );
        // The surfaces in the context still name the old resources; the next
        // frame replaces them.
        self.commands.reset();
        if self.surfaces_made {
            self.commands.destroy(object::SURFACE, COLOUR_SURFACE);
            self.commands.destroy(object::SURFACE, DEPTH_SURFACE);
        }
        self.surfaces_made = false;
        Ok(())
    }

    /// Draw one frame on the GPU and bring it into the window's memory.
    ///
    /// `matrix` and `light` are this frame's; `first` and `count` say which
    /// vertices; `ambient` and `diffuse` how they are lit.
    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        width: u32,
        height: u32,
        clear: [f32; 4],
        matrix: &Matrix,
        light: [f32; 3],
        lighting: (f32, f32),
        vertices: (u32, u32),
    ) -> Result<(), String> {
        let (Some(target), Some(depth)) = (self.target, self.depth) else {
            return Err(String::from("there is no render target yet"));
        };
        if !self.surfaces_made {
            // `attach` may have left the old surfaces' destruction in here.
            self.commands
                .create_surface(COLOUR_SURFACE, target, vformat::B8G8R8X8_UNORM);
            self.commands
                .create_surface(DEPTH_SURFACE, depth, vformat::S8_UINT_Z24_UNORM);
            self.surfaces_made = true;
        } else {
            self.commands.reset();
        }
        self.commands
            .set_framebuffer(&[COLOUR_SURFACE], Some(DEPTH_SURFACE));
        let (top, rows) = visible(height);
        self.commands
            .set_viewport_area(0, top, width, rows, TOP_FIRST);
        self.commands.clear(clear, Some(1.0));
        self.commands.set_constants(
            stage::VERTEX,
            &constants(matrix, light, lighting.0, lighting.1),
        );
        self.commands.draw_triangles(vertices.0, vertices.1);
        gpu3d::submit(self.context, self.commands.words())
            .map_err(|error| format!("the host refused a frame: {error}"))?;
        self.commands.reset();
        gpu3d::read(self.context, target, (0, 0, width, height))
            .map_err(|error| format!("the frame would not come back: {error}"))
    }
}

struct Cube {
    gpu: Option<Gpu>,
    /// Why there is no GPU, when there is not.
    why_not: Option<String>,
    surface: Option<(Handle, u32, u32)>,
    surface_changed: bool,
    frames: u32,
    started_at: u64,
    gpu_ms: u64,
    last_ms: u64,
    checked_first: bool,
    reported: bool,
}

impl Cube {
    fn give_up_on_gpu(&mut self, why: String) {
        log(&format!(
            "cube: FAILED: {why}; drawing with the processor instead"
        ));
        self.gpu = None;
        self.why_not = Some(why);
    }

    /// The test triangle. Returns what was found, or why it is wrong.
    fn probe(&mut self, canvas: &Canvas, width: u32, height: u32) -> Result<String, String> {
        let gpu = self.gpu.as_mut().ok_or_else(|| String::from("no GPU"))?;
        gpu.frame(
            width,
            height,
            [0.0, 0.0, 1.0, 1.0],
            &Matrix::identity(),
            [0.0, 0.0, 1.0],
            (1.0, 0.0),
            (PROBE_FIRST, 3),
        )?;
        let (first, rows) = visible(height);
        let top = canvas.get(width / 2, first + rows / 20).map(channels);
        let bottom = canvas.get(width / 2, height - rows / 20 - 1).map(channels);
        let (Some(top), Some(bottom)) = (top, bottom) else {
            return Err(String::from("the window is too small to check"));
        };
        let said = format!(
            "top #{:02x}{:02x}{:02x}, bottom #{:02x}{:02x}{:02x}",
            top.0, top.1, top.2, bottom.0, bottom.1, bottom.2
        );
        if near(top, (255, 0, 0), 2) && near(bottom, (0, 0, 255), 2) {
            Ok(said)
        } else if near(top, (0, 0, 255), 2) && near(bottom, (255, 0, 0), 2) {
            Err(format!("the frame came back upside down ({said})"))
        } else {
            Err(format!("the frame did not come back as drawn ({said})"))
        }
    }

    fn draw_on_gpu(&mut self, canvas: &mut Canvas) -> Result<(), String> {
        let (width, height) = (canvas.width(), canvas.height());
        if self.surface_changed {
            let Some((surface, surface_width, surface_height)) = self.surface else {
                return Err(String::from("the window gave no surface"));
            };
            if (surface_width, surface_height) != (width, height) {
                return Err(String::from("the surface and the canvas disagree"));
            }
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.attach(surface, width, height)?;
            }
            self.surface_changed = false;
        }

        if !self.gpu.as_ref().is_some_and(|gpu| gpu.probed) {
            let said = self.probe(canvas, width, height)?;
            log(&format!(
                "cube: the GPU drew a test triangle into the window's own memory, the right way up ({said})"
            ));
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.probed = true;
            }
        }

        let now = nexus_user::uptime();
        if self.frames == 0 {
            self.started_at = now;
        }
        let seconds = now.saturating_sub(self.started_at) as f32 / 1000.0;
        let model = Matrix::turn_x(seconds * 0.7).then_after(&Matrix::turn_y(seconds * 1.1));
        let view = Matrix::translation(0.0, 0.0, -4.5);
        let (first, rows) = visible(height);
        let aspect = width as f32 / rows.max(1) as f32;
        let projection = Matrix::perspective(1.73, aspect, 0.5, 20.0);
        let matrix = projection.then_after(&view.then_after(&model));
        let light = model.unrotate([0.40, 0.60, 0.69]);

        let before = nexus_user::uptime();
        let gpu = self.gpu.as_mut().ok_or_else(|| String::from("no GPU"))?;
        gpu.frame(
            width,
            height,
            BACKGROUND,
            &matrix,
            light,
            (0.35, 0.65),
            (0, CUBE_VERTICES),
        )?;
        let spent = nexus_user::uptime().saturating_sub(before);
        self.gpu_ms += spent;
        self.last_ms = spent;

        if !self.checked_first {
            self.checked_first = true;
            let background = (
                (BACKGROUND[0] * 255.0 + 0.5) as u32,
                (BACKGROUND[1] * 255.0 + 0.5) as u32,
                (BACKGROUND[2] * 255.0 + 0.5) as u32,
            );
            let centre = canvas.get(width / 2, first + rows / 2).map(channels);
            let corner = canvas.get(2, height - 3).map(channels);
            match (centre, corner) {
                (Some(centre), Some(corner))
                    if !near(centre, background, 6) && near(corner, background, 2) =>
                {
                    log(&format!(
                        "cube: the first frame has the cube in the middle (#{:02x}{:02x}{:02x}) and the background in the corners",
                        centre.0, centre.1, centre.2
                    ));
                }
                _ => {
                    return Err(format!(
                        "the first frame is not a cube on a background (centre {centre:?}, corner {corner:?})"
                    ))
                }
            }
        }
        Ok(())
    }

    fn draw_on_cpu(&mut self, canvas: &mut Canvas) {
        canvas.fill(canvas.bounds(), Colour::rgb(9, 13, 26));
        let (first, rows) = visible(canvas.height());
        let side = canvas.width().min(rows).min(256) * 4 / 5;
        if side < 16 {
            return;
        }
        let x = (canvas.width() - side) / 2;
        let y = first + (rows - side) / 2;
        let stride = canvas.width();
        // SAFETY: the square is inside the window's surface, which is mapped
        // at SURFACE_AT for width * height pixels, rows `stride` apart.
        let mut view = unsafe {
            Canvas::strided(
                SURFACE_AT + (y as usize * stride as usize + x as usize) * 4,
                side,
                side,
                stride,
            )
        };
        nexus_ui::raster3d::cube(&mut view, self.frames);
    }
}

impl App for Cube {
    fn draw(&mut self, canvas: &mut Canvas) {
        if self.gpu.is_some() {
            if let Err(why) = self.draw_on_gpu(canvas) {
                self.give_up_on_gpu(why);
            }
        }
        if self.gpu.is_none() {
            self.draw_on_cpu(canvas);
        }
        self.frames += 1;

        let ink = Colour::rgb(230, 237, 245);
        let line = match (&self.gpu, &self.why_not) {
            (Some(gpu), _) => nexus_i18n::format(
                "cube.gpu",
                &[("renderer", &gpu.renderer), ("ms", &self.last_ms)],
            ),
            (None, Some(why)) => nexus_i18n::format("cube.cpu", &[("why", why)]),
            (None, None) => String::new(),
        };
        canvas.text(12, nexus_ui::TITLE_BAR + 8, &line, ink);

        if self.frames == REPORT_AFTER && !self.reported {
            self.reported = true;
            let elapsed = nexus_user::uptime().saturating_sub(self.started_at).max(1);
            match &self.gpu {
                Some(gpu) => log(&format!(
                    "cube: {REPORT_AFTER} frames on the GPU ({}), {} ms each to draw and read back, {} frames a second, window {}x{}",
                    gpu.renderer,
                    self.gpu_ms / u64::from(REPORT_AFTER),
                    u64::from(REPORT_AFTER) * 1000 / elapsed,
                    canvas.width(),
                    canvas.height()
                )),
                None => log(&format!(
                    "cube: {REPORT_AFTER} frames with the processor, window {}x{}",
                    canvas.width(),
                    canvas.height()
                )),
            }
        }
    }

    fn surface(&mut self, handle: Handle, width: u32, height: u32) {
        self.surface = Some((handle, width, height));
        self.surface_changed = true;
    }

    fn tick_ms(&mut self) -> Option<u64> {
        Some(TICK_MS)
    }

    fn ticked(&mut self) -> bool {
        true
    }
}

extern "C" fn main() -> ! {
    if !nexus_user::heap::init(HEAP) {
        log("cube: FAILED: could not get a heap");
        nexus_user::exit_with(1);
    }
    let (gpu, why_not) = match Gpu::open() {
        Ok(gpu) => {
            log(&format!(
                "cube: opened a 3D context on the host's GPU through virgl ({})",
                gpu.renderer
            ));
            (Some(gpu), None)
        }
        Err(why) => {
            log(&format!(
                "cube: no 3D on this machine ({why}); drawing with the processor instead"
            ));
            (None, Some(why))
        }
    };
    let mut app = Cube {
        gpu,
        why_not,
        surface: None,
        surface_changed: false,
        frames: 0,
        started_at: 0,
        gpu_ms: 0,
        last_ms: 0,
        checked_first: false,
        reported: false,
    };
    let mut lent = [Handle(0); 1];
    match Window::open(COMPOSITOR, SURFACE_AT, &mut lent) {
        Ok((window, _)) => {
            let outcome = window.run(&mut app);
            log(&format!(
                "cube: finished after {} frames: {}",
                outcome.frames, outcome.ended
            ));
        }
        Err(trouble) => log(&format!("cube: FAILED: {trouble}")),
    }
    nexus_user::exit_with(0)
}
