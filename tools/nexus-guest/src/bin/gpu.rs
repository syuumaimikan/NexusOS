//! A program built for Linux that draws on the GPU through `/dev/dri`.
//!
//! What Mesa's virgl driver does, without Mesa: it opens the render node, asks
//! what the driver is and what the renderer behind it can do, makes a texture
//! to draw into and a buffer of vertices, maps the buffer and writes the
//! vertices through the mapping, sends a command stream, asks for the pixels
//! back, and reads them out of the texture's own memory.
//!
//! Then it hands the texture to a second open node the way a client hands a
//! frame to a compositor, as a descriptor, and reads the same pixels there.
//!
//! On a machine with no virgl device there is no such node, and saying so is
//! the right answer: it exits zero with a different message.
//!
//! | 300 | the render node exists and would not open |
//! | 301 | `DRM_IOCTL_VERSION`, or it is not `virtio_gpu` |
//! | 302 | `GETPARAM` said there is no 3D |
//! | 303 | `GET_CAPS` |
//! | 304 | making the texture |
//! | 305 | making the vertex buffer |
//! | 306 | mapping a buffer |
//! | 307 | copying the vertices to the host |
//! | 308 | the command stream |
//! | 309 | copying the pixels back |
//! | 310 | the pixels are not the triangle |
//! | 311 | making a descriptor for the texture |
//! | 312 | a mapping of that descriptor is not the same memory |
//! | 313 | the descriptor came back in under a different handle |
//! | 314 | another open node could not use it |
//! | 315 | something that should have been refused was not |
//! | 316 | closing |
//! | 317 | `/dev/dri` does not list the node |

#![no_std]
#![no_main]

extern crate alloc;

use nexus_guest::{call, exit_group, expect, say, syscall1, syscall2, syscall3, syscall6};
use nexus_virgl::{format, object, stage, Commands, Cull};

#[global_allocator]
static HEAP: nexus_guest::heap::Arena = nexus_guest::heap::Arena;

nexus_guest::guest_main!(run);

const SIDE: u32 = 64;
const PAGE: usize = 4096;

const ENOENT: i64 = -2;
const EINVAL: i64 = -22;

/// `_IOWR('d', number, size)`.
const fn request(number: u64, size: usize) -> u64 {
    0xC000_0000 | ((size as u64) << 16) | ((b'd' as u64) << 8) | number
}

/// Ask the driver something about a structure of ours.
fn ask<T>(node: u64, number: u64, about: &mut T) -> i64 {
    syscall3(
        call::IOCTL,
        node,
        request(number, core::mem::size_of::<T>()),
        core::ptr::from_mut(about) as u64,
    )
}

#[repr(C)]
#[derive(Default)]
struct Version {
    numbers: [i32; 3],
    pad: u32,
    name_length: u64,
    name: u64,
    date_length: u64,
    date: u64,
    description_length: u64,
    description: u64,
}

#[repr(C)]
struct Parameter {
    which: u64,
    value: u64,
}

#[repr(C)]
struct Capabilities {
    set: u32,
    version: u32,
    address: u64,
    size: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct Create {
    target: u32,
    format: u32,
    bind: u32,
    width: u32,
    height: u32,
    depth: u32,
    layers: u32,
    last_level: u32,
    samples: u32,
    flags: u32,
    handle: u32,
    resource: u32,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Default)]
struct Map {
    offset: u64,
    handle: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct Execute {
    flags: u32,
    size: u32,
    stream: u64,
    handles: u64,
    count: u32,
    fence: i32,
    later: [u64; 4],
}

#[repr(C)]
#[derive(Default)]
struct Transfer {
    handle: u32,
    corner: [u32; 3],
    extent: [u32; 3],
    level: u32,
    offset: u32,
    stride: u32,
    layer_stride: u32,
}

#[repr(C)]
#[derive(Default)]
struct Prime {
    handle: u32,
    flags: u32,
    descriptor: i32,
}

const VERSION: u64 = 0x00;
const GEM_CLOSE: u64 = 0x09;
const PRIME_HANDLE_TO_FD: u64 = 0x2D;
const PRIME_FD_TO_HANDLE: u64 = 0x2E;
const MAP: u64 = 0x41;
const EXECBUFFER: u64 = 0x42;
const GETPARAM: u64 = 0x43;
const RESOURCE_CREATE: u64 = 0x44;
const TRANSFER_FROM_HOST: u64 = 0x46;
const TRANSFER_TO_HOST: u64 = 0x47;
const WAIT: u64 = 0x48;
const GET_CAPS: u64 = 0x49;

const O_RDWR: u64 = 2;
const O_CLOEXEC: u32 = 0o2000000;

const VERTEX: &str = "VERT\n\
DCL IN[0]\n\
DCL OUT[0], POSITION\n\
\x20 0: MOV OUT[0], IN[0]\n\
\x20 1: END\n";

const FRAGMENT: &str = "FRAG\n\
PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1\n\
DCL OUT[0], COLOR\n\
IMM[0] FLT32 { 1.0000, 0.5000, 0.0000, 1.0000}\n\
\x20 0: MOV OUT[0], IMM[0]\n\
\x20 1: END\n";

/// Shared, readable and writable, `bytes` of what `offset` names.
fn map(descriptor: u64, offset: u64, bytes: usize) -> *mut u8 {
    let at = syscall6(call::MMAP, 0, bytes as u64, 3, 1, descriptor, offset);
    expect(at > 0, 306);
    at as *mut u8
}

fn create(node: u64, shape: Create, step: u64) -> Create {
    let mut shape = shape;
    expect(ask(node, RESOURCE_CREATE, &mut shape) == 0, step);
    expect(shape.handle != 0 && shape.resource != 0, step);
    shape
}

fn map_handle(node: u64, handle: u32, bytes: usize) -> *mut u8 {
    let mut wanted = Map {
        handle,
        ..Map::default()
    };
    expect(ask(node, MAP, &mut wanted) == 0, 306);
    map(node, wanted.offset, bytes)
}

fn open_node() -> i64 {
    syscall3(
        call::OPEN,
        c"/dev/dri/renderD128".as_ptr() as u64,
        O_RDWR | u64::from(O_CLOEXEC),
        0,
    )
}

/// The colour of a pixel in the texture's memory, as `0xRRGGBB`.
fn pixel(memory: *const u8, x: u32, y: u32) -> u32 {
    // SAFETY: the mapping is `SIDE * SIDE * 4` bytes and both are below `SIDE`.
    let value = unsafe {
        memory
            .cast::<u32>()
            .add((y * SIDE + x) as usize)
            .read_volatile()
    };
    value & 0x00FF_FFFF
}

fn near(got: u32, want: u32) -> bool {
    [16, 8, 0]
        .iter()
        .all(|shift| ((got >> shift) & 0xFF).abs_diff((want >> shift) & 0xFF) <= 2)
}

/// The triangle covers the corner the first row and column meet in; the clear
/// colour is what is left opposite it.
fn is_the_triangle(memory: *const u8) -> bool {
    near(pixel(memory, 4, 4), 0x00FF_8000) && near(pixel(memory, SIDE - 5, SIDE - 5), 0x0000_00FF)
}

fn run() -> ! {
    expect(nexus_guest::heap::start(1 << 20), 304);
    let node = open_node();
    if node == ENOENT {
        say("guest: there is no GPU for programs on this machine");
        exit_group(0);
    }
    expect(node >= 0, 300);
    let node = node as u64;
    listed();

    // Asked the way libdrm asks: once for the lengths, once for the text.
    let mut version = Version::default();
    expect(ask(node, VERSION, &mut version) == 0, 301);
    let mut name = [0u8; 32];
    expect(version.name_length == 10, 301);
    version.name = name.as_mut_ptr() as u64;
    version.date_length = 0;
    version.description_length = 0;
    expect(ask(node, VERSION, &mut version) == 0, 301);
    expect(&name[..10] == b"virtio_gpu", 301);

    let mut answer = 0u32;
    let mut parameter = Parameter {
        which: 1,
        value: core::ptr::from_mut(&mut answer) as u64,
    };
    expect(ask(node, GETPARAM, &mut parameter) == 0 && answer == 1, 302);

    let mut set = [0u8; 2048];
    let mut capabilities = Capabilities {
        set: 2,
        version: 2,
        address: set.as_mut_ptr() as u64,
        size: set.len() as u32,
        pad: 0,
    };
    expect(ask(node, GET_CAPS, &mut capabilities) == 0, 303);
    // The set begins with the newest version it describes.
    expect(set[0] >= 1 && set[4..].iter().any(|byte| *byte != 0), 303);

    // ---- what to draw into, and what to draw -----------------------------
    let bytes = (SIDE * SIDE * 4) as usize;
    let target = create(
        node,
        Create {
            target: 2,
            format: format::B8G8R8X8_UNORM,
            // A render target, and something a shader can sample.
            bind: (1 << 1) | (1 << 3),
            width: SIDE,
            height: SIDE,
            depth: 1,
            layers: 1,
            size: bytes as u32,
            ..Create::default()
        },
        304,
    );
    let vertices = create(
        node,
        Create {
            target: 0,
            // R8_UNORM, which is what a buffer is.
            format: 64,
            bind: 1 << 4,
            width: PAGE as u32,
            height: 1,
            depth: 1,
            layers: 1,
            size: PAGE as u32,
            ..Create::default()
        },
        305,
    );

    let corners: [[f32; 4]; 3] = [
        [-1.0, 1.0, 0.0, 1.0],
        [-1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
    ];
    let written = map_handle(node, vertices.handle, PAGE);
    // SAFETY: a page was mapped there, and this is forty-eight bytes.
    unsafe { written.cast::<[[f32; 4]; 3]>().write_volatile(corners) };
    let mut transfer = Transfer {
        handle: vertices.handle,
        extent: [48, 1, 1],
        ..Transfer::default()
    };
    expect(ask(node, TRANSFER_TO_HOST, &mut transfer) == 0, 307);

    // ---- drawing ---------------------------------------------------------
    const SURFACE: u32 = 1;
    const BLEND: u32 = 2;
    const RASTERIZER: u32 = 3;
    const DEPTH: u32 = 4;
    const VERTEX_SHADER: u32 = 5;
    const FRAGMENT_SHADER: u32 = 6;
    const ELEMENTS: u32 = 7;
    let mut commands = Commands::new();
    commands.create_surface(SURFACE, target.resource, format::B8G8R8X8_UNORM);
    commands.set_framebuffer(&[SURFACE], None);
    commands.create_opaque_blend(BLEND);
    commands.bind(object::BLEND, BLEND);
    commands.create_rasterizer(RASTERIZER, Cull::None, true);
    commands.bind(object::RASTERIZER, RASTERIZER);
    commands.create_depth_state(DEPTH, false);
    commands.bind(object::DSA, DEPTH);
    commands.create_shader(VERTEX_SHADER, stage::VERTEX, VERTEX);
    commands.bind_shader(VERTEX_SHADER, stage::VERTEX);
    commands.create_shader(FRAGMENT_SHADER, stage::FRAGMENT, FRAGMENT);
    commands.bind_shader(FRAGMENT_SHADER, stage::FRAGMENT);
    commands.create_vertex_elements(ELEMENTS, &[(0, format::R32G32B32A32_FLOAT)]);
    commands.bind(object::VERTEX_ELEMENTS, ELEMENTS);
    commands.set_vertex_buffer(16, 0, vertices.resource);
    commands.set_viewport(SIDE, SIDE, true);
    commands.clear([0.0, 0.0, 1.0, 1.0], None);
    commands.draw_triangles(0, 3);

    let handles = [target.handle, vertices.handle];
    let mut execute = Execute {
        size: (commands.words().len() * 4) as u32,
        stream: commands.words().as_ptr() as u64,
        handles: handles.as_ptr() as u64,
        count: handles.len() as u32,
        fence: -1,
        ..Execute::default()
    };
    expect(ask(node, EXECBUFFER, &mut execute) == 0, 308);

    let mut transfer = Transfer {
        handle: target.handle,
        extent: [SIDE, SIDE, 1],
        ..Transfer::default()
    };
    expect(ask(node, TRANSFER_FROM_HOST, &mut transfer) == 0, 309);
    let mut wait = [target.handle, 0u32];
    expect(ask(node, WAIT, &mut wait) == 0, 309);
    let pixels = map_handle(node, target.handle, bytes);
    expect(is_the_triangle(pixels), 310);
    say("guest: drew a triangle on the GPU through /dev/dri and read it back");

    // ---- giving it to somebody else --------------------------------------
    let mut exported = Prime {
        handle: target.handle,
        flags: O_CLOEXEC | 2,
        descriptor: -1,
    };
    expect(ask(node, PRIME_HANDLE_TO_FD, &mut exported) == 0, 311);
    expect(exported.descriptor > 2, 311);
    let through = map(exported.descriptor as u64, 0, bytes);
    expect(is_the_triangle(through), 312);
    // SAFETY: both mappings are `bytes` long and nothing else is using them.
    unsafe {
        through.write_volatile(0x5A);
        expect(pixels.read_volatile() == 0x5A, 312);
    }
    let mut back = Prime {
        descriptor: exported.descriptor,
        ..Prime::default()
    };
    expect(ask(node, PRIME_FD_TO_HANDLE, &mut back) == 0, 313);
    expect(back.handle == target.handle, 313);

    let other = open_node();
    expect(other >= 0, 314);
    let other = other as u64;
    let mut there = Prime {
        descriptor: exported.descriptor,
        ..Prime::default()
    };
    expect(ask(other, PRIME_FD_TO_HANDLE, &mut there) == 0, 314);
    expect(
        syscall1(call::CLOSE, exported.descriptor as u64) == 0
            && ask(node, GEM_CLOSE, &mut [target.handle, 0u32]) == 0,
        316,
    );
    // The first node has let go of it and so has the descriptor. The pixels are
    // on the host, and the other node can still have them copied back.
    // SAFETY: as above.
    unsafe { core::ptr::write_bytes(pixels, 0, bytes) };
    let mut transfer = Transfer {
        handle: there.handle,
        extent: [SIDE, SIDE, 1],
        ..Transfer::default()
    };
    expect(ask(other, TRANSFER_FROM_HOST, &mut transfer) == 0, 314);
    let theirs = map_handle(other, there.handle, bytes);
    expect(is_the_triangle(theirs), 314);

    // ---- what must be refused --------------------------------------------
    // On the second node, because a host context that has been sent nonsense
    // takes nothing more.
    let mut gone = Map {
        handle: 999,
        ..Map::default()
    };
    expect(ask(other, MAP, &mut gone) == ENOENT, 315);
    transfer.offset = bytes as u32;
    expect(ask(other, TRANSFER_FROM_HOST, &mut transfer) == EINVAL, 315);
    // Rows that begin inside the memory and end outside it: the host's to
    // notice, since it is the host that knows how long they are. It copies
    // nothing, and QEMU does not pass on that it refused, so what there is to
    // look at is the memory.
    // SAFETY: the mapping is `bytes` long and nothing else is using it.
    unsafe { core::ptr::write_bytes(theirs, 0x33, bytes) };
    transfer.offset = (bytes / 2) as u32;
    let _ = ask(other, TRANSFER_FROM_HOST, &mut transfer);
    expect(
        (0..SIDE).all(|y| (0..SIDE).all(|x| pixel(theirs, x, y) == 0x0033_3333)),
        315,
    );
    execute.count = 1;
    let unknown = [77u32];
    execute.handles = unknown.as_ptr() as u64;
    expect(ask(other, EXECBUFFER, &mut execute) == ENOENT, 315);
    execute.count = 0;
    execute.stream = 0x10;
    expect(ask(other, EXECBUFFER, &mut execute) < 0, 315);

    expect(syscall1(call::CLOSE, other) == 0, 316);
    expect(syscall1(call::CLOSE, node) == 0, 316);
    say("guest: shared a texture between two contexts, and was refused what it should be");
    exit_group(0)
}

/// `/dev/dri` is a folder with the node in it, which is how libdrm finds it.
fn listed() {
    const O_DIRECTORY: u64 = 0o200000;
    let folder = syscall2(call::OPEN, c"/dev/dri".as_ptr() as u64, O_DIRECTORY);
    expect(folder >= 0, 317);
    let mut entries = [0u8; 512];
    let got = syscall3(
        call::GETDENTS64,
        folder as u64,
        entries.as_mut_ptr() as u64,
        entries.len() as u64,
    );
    expect(got > 0, 317);
    let wanted = b"renderD128\0";
    expect(
        entries[..got as usize]
            .windows(wanted.len())
            .any(|window| window == wanted),
        317,
    );
    expect(syscall1(call::CLOSE, folder as u64) == 0, 317);
}
