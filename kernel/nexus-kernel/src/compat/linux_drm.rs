//! `/dev/dri/renderD128`: the host's GPU, for programs built for Linux.
//!
//! This is the interface Linux's own `virtio_gpu` driver has, so that Mesa's
//! virgl driver -- which turns OpenGL into the command streams the host's
//! virglrenderer reads -- can use it unchanged. A program that opens the node
//! gets a context of its own on the host. It makes buffers and textures, each
//! with memory it can map; sends streams that draw with them; and asks for the
//! results to be copied back.
//!
//! What is here is the *render* half. There is no `card0` and no mode setting:
//! the screen is the compositor's, and a program shows what it drew by giving
//! the pixels to a window.
//!
//! **It is paravirtual.** The GPU doing the drawing is the host's, through QEMU;
//! a machine without a virgl device has no such node at all, rather than one
//! that fails.
//!
//! What a request does to a buffer has been done when it returns, because the
//! device answers each command after it has carried it out. That is why waiting
//! for a buffer returns at once, and why the version reported is the one before
//! fences could be asked for. The exception is what a query counted, which the
//! host writes when its GPU has got that far: waiting for the buffer that goes in
//! is waiting for the GPU.

use super::linux::error;
use super::linux_devices::{Access, Call, Device, Driver, Identity, Name};
use super::linux_sys::{Inner, Place};
use crate::drivers::virtio_gpu::{self, Context3d, Piece, Refusal, Shape, Shared3d};
use crate::ipc::MemoryObject;
use crate::sync::IrqSpinLock;
use alloc::{boxed::Box, collections::BTreeMap, string::ToString, sync::Arc, vec::Vec};

const PATH: &str = "/dev/dri/renderD128";

/// The driver's name, which is how Mesa decides which of its own to load.
const NAME: &[u8] = b"virtio_gpu";
const DATE: &[u8] = b"0";
const DESCRIPTION: &[u8] = b"virtio GPU";

const ENOENT: u64 = (-2i64) as u64;
const EIO: u64 = (-5i64) as u64;
const EACCES: u64 = (-13i64) as u64;
const EINTR: u64 = (-4i64) as u64;
const EBUSY: u64 = (-16i64) as u64;
const ENODEV: u64 = (-19i64) as u64;
const EOPNOTSUPP: u64 = (-95i64) as u64;

/// The largest single buffer: a four-thousand line screen, eight bytes a pixel.
const MAX_BUFFER: usize = 128 << 20;
/// The most memory the buffers of one open node may have between them, and the
/// most of them. Every page of it is the machine's, and is given out at once.
const MAX_HELD: u64 = 1 << 30;
const MAX_BUFFERS: usize = 16384;

const PAGE: u64 = 4096;

/// Where the numbers a mapping is asked for by begin. Not addresses and not
/// places in a file, only names; they start here because Linux's do, clear of
/// anything that would look like an offset into something small.
const FIRST_OFFSET: u64 = 1 << 32;

/// DRM's own requests, `ioctl` type `d`.
mod request {
    pub const VERSION: u8 = 0x00;
    pub const GEM_CLOSE: u8 = 0x09;
    pub const GET_CAP: u8 = 0x0C;
    pub const SET_CLIENT_CAP: u8 = 0x0D;
    pub const PRIME_HANDLE_TO_FD: u8 = 0x2D;
    pub const PRIME_FD_TO_HANDLE: u8 = 0x2E;

    // And the ones that are `virtio_gpu`'s, which begin at 0x40.
    pub const MAP: u8 = 0x41;
    pub const EXECBUFFER: u8 = 0x42;
    pub const GETPARAM: u8 = 0x43;
    pub const RESOURCE_CREATE: u8 = 0x44;
    pub const RESOURCE_INFO: u8 = 0x45;
    pub const TRANSFER_FROM_HOST: u8 = 0x46;
    pub const TRANSFER_TO_HOST: u8 = 0x47;
    pub const WAIT: u8 = 0x48;
    pub const GET_CAPS: u8 = 0x49;
}

pub(super) struct RenderNode;

impl Driver for RenderNode {
    fn names(&self) -> Vec<Name> {
        // Only a renderer that drew the self-test's triangle and read it back.
        if virtio_gpu::renderer().is_none() {
            return Vec::new();
        }
        alloc::vec![Name {
            path: PATH.to_string(),
            identity: Identity {
                major: 226,
                minor: 128,
                mode: 0o666,
            },
        }]
    }

    fn place(&self, _name: &Name) -> Option<Place> {
        Some(Place {
            function: virtio_gpu::render_function()?,
            function_driver: "virtio-pci",
            inner: Some(Inner {
                bus: "virtio",
                name: "virtio0".to_string(),
                driver: "virtio_gpu",
            }),
            class: "drm",
            kind: "drm_minor",
        })
    }

    fn open(&self, _path: &str, _access: Access) -> Result<Box<dyn Device>, u64> {
        let process = crate::sched::current_process().ok_or(ENODEV)?;
        let context = Context3d::open(process.name.as_str()).map_err(refused)?;
        crate::kprintln!(
            "[drm ] {} \"{}\" opened {PATH}",
            process.id,
            process.name.as_str()
        );
        Ok(Box::new(Render {
            context,
            buffers: IrqSpinLock::new(Buffers {
                held: BTreeMap::new(),
                next_handle: 1,
                next_offset: FIRST_OFFSET,
                bytes: 0,
            }),
        }))
    }
}

fn refused(why: Refusal) -> u64 {
    match why {
        Refusal::NoDevice => ENODEV,
        Refusal::Invalid => error::EINVAL,
        Refusal::Limit => error::ENOMEM,
        Refusal::Host => EIO,
    }
}

/// An open render node.
struct Render {
    context: Arc<Context3d>,
    buffers: IrqSpinLock<Buffers>,
}

struct Buffers {
    held: BTreeMap<u32, Buffer>,
    next_handle: u32,
    next_offset: u64,
    bytes: u64,
}

#[derive(Clone)]
struct Buffer {
    resource: Arc<Shared3d>,
    /// What a mapping of it is asked for by, and how much of it there is.
    offset: u64,
    size: u64,
    /// Whether it was made for a query's answer.
    answer: bool,
}

impl Buffer {
    /// Whether it is waiting for what a query counted. Mesa writes that it is
    /// before it asks, and the host that it no longer is, with the answer.
    fn unanswered(&self) -> bool {
        /// `VIRGL_QUERY_STATE_WAIT_HOST`, the first word of
        /// `virgl_host_query_state`.
        const WAITING: u32 = 2;
        self.answer
            && self.resource.memory().frame(0).is_some_and(|frame| {
                let at = nexus_abi::layout::phys_to_virt(frame) as *const u32;
                // SAFETY: a page of the buffer's own, which the direct map
                // reaches. The program and the host write it meanwhile, which is
                // what volatile is for.
                unsafe { at.read_volatile() == WAITING }
            })
    }
}

impl Buffers {
    fn get(&self, handle: u32) -> Result<Buffer, u64> {
        self.held.get(&handle).cloned().ok_or(ENOENT)
    }

    fn insert(&mut self, resource: Arc<Shared3d>, answer: bool) -> u32 {
        let size = resource.memory().size() as u64;
        let handle = self.next_handle;
        self.next_handle += 1;
        let offset = self.next_offset;
        self.next_offset += size.next_multiple_of(PAGE);
        self.bytes += size;
        self.held.insert(
            handle,
            Buffer {
                resource,
                offset,
                size,
                answer,
            },
        );
        handle
    }
}

/// Little-endian fields of the structure a request carries.
struct Fields<const N: usize>([u8; N]);

impl<const N: usize> Fields<N> {
    fn take(call: &Call<'_>) -> Result<Self, u64> {
        call.structure::<N>().map(Self)
    }

    fn word(&self, at: usize) -> u32 {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&self.0[at..at + 4]);
        u32::from_le_bytes(bytes)
    }

    fn long(&self, at: usize) -> u64 {
        u64::from(self.word(at)) | (u64::from(self.word(at + 4)) << 32)
    }

    fn set_word(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn set_long(&mut self, at: usize, value: u64) {
        self.0[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn answer(&self, call: &Call<'_>) -> Result<u64, u64> {
        call.answer(&self.0).map(|()| 0)
    }
}

impl Device for Render {
    /// Nothing is ever waiting to be read: events are a display's.
    fn ready(&self) -> (bool, bool) {
        (false, false)
    }

    fn map(&self, offset: u64, length: u64) -> Result<(Arc<MemoryObject>, u64), u64> {
        let buffers = self.buffers.lock();
        let buffer = buffers
            .held
            .values()
            .find(|buffer| buffer.offset == offset)
            .ok_or(error::EINVAL)?;
        if length.next_multiple_of(PAGE) > buffer.size.next_multiple_of(PAGE) {
            return Err(error::EINVAL);
        }
        Ok((Arc::clone(buffer.resource.memory()), 0))
    }

    fn ioctl(&self, call: &Call<'_>) -> Result<u64, u64> {
        let (kind, number) = call.kind();
        if kind != b'd' {
            return Err(error::ENOTTY);
        }
        match number {
            request::VERSION => version(call),
            request::GET_CAP => {
                const PRIME: u64 = 5;
                const TIMESTAMP_MONOTONIC: u64 = 6;
                const SYNCOBJ: u64 = 0x13;
                const SYNCOBJ_TIMELINE: u64 = 0x14;
                let mut fields = Fields::<16>::take(call)?;
                let value = match fields.long(0) {
                    // Both ways: out as a descriptor, and in from one.
                    PRIME => 3,
                    TIMESTAMP_MONOTONIC => 1,
                    SYNCOBJ | SYNCOBJ_TIMELINE => 0,
                    // The rest are about a display.
                    _ => return Err(EOPNOTSUPP),
                };
                fields.set_long(8, value);
                fields.answer(call)
            }
            request::SET_CLIENT_CAP => Err(EOPNOTSUPP),
            request::GEM_CLOSE => self.close(Fields::<8>::take(call)?.word(0)),
            request::PRIME_HANDLE_TO_FD => self.export(call),
            request::PRIME_FD_TO_HANDLE => self.import(call),
            request::MAP => {
                let mut fields = Fields::<16>::take(call)?;
                let buffer = self.buffers.lock().get(fields.word(8))?;
                fields.set_long(0, buffer.offset);
                fields.answer(call)
            }
            request::EXECBUFFER => self.execute(call),
            request::GETPARAM => parameter(call),
            request::RESOURCE_CREATE => self.create(call),
            request::RESOURCE_INFO => {
                let mut fields = Fields::<16>::take(call)?;
                let buffer = self.buffers.lock().get(fields.word(0))?;
                fields.set_word(4, buffer.resource.id());
                fields.set_word(8, buffer.size as u32);
                fields.set_word(12, 0);
                fields.answer(call)
            }
            request::TRANSFER_FROM_HOST => self.transfer(call, false),
            request::TRANSFER_TO_HOST => self.transfer(call, true),
            request::WAIT => self.wait(call),
            request::GET_CAPS => capabilities(call),
            // A request that exists and is a display server's, or one from a
            // newer driver than this says it is.
            _ if number < 0x40 => Err(EACCES),
            _ => Err(error::EINVAL),
        }
    }
}

impl Render {
    fn create(&self, call: &Call<'_>) -> Result<u64, u64> {
        let mut fields = Fields::<56>::take(call)?;
        let shape = Shape {
            target: fields.word(0),
            format: fields.word(4),
            bind: fields.word(8),
            width: fields.word(12),
            height: fields.word(16),
            depth: fields.word(20),
            layers: fields.word(24),
            last_level: fields.word(28),
            samples: fields.word(32),
            flags: fields.word(36),
        };
        let size = u64::from(fields.word(48)).max(1).next_multiple_of(PAGE);
        {
            let buffers = self.buffers.lock();
            if buffers.held.len() >= MAX_BUFFERS || buffers.bytes.saturating_add(size) > MAX_HELD {
                return Err(error::ENOMEM);
            }
        }
        let memory = MemoryObject::up_to(size as usize, MAX_BUFFER).ok_or(error::ENOMEM)?;
        let resource = Shared3d::create(&shape, memory).map_err(refused)?;
        self.context.attach(&resource, true).map_err(refused)?;
        let number = resource.id();
        // `VIRGL_BIND_CUSTOM`, and as long as a `virgl_host_query_state`.
        let answer = shape.bind == 1 << 17 && shape.width == 16;
        let handle = self.buffers.lock().insert(resource, answer);
        fields.set_word(40, handle);
        fields.set_word(44, number);
        fields.answer(call)
    }

    fn close(&self, handle: u32) -> Result<u64, u64> {
        let buffer = {
            let mut buffers = self.buffers.lock();
            let buffer = buffers.held.remove(&handle).ok_or(error::EINVAL)?;
            buffers.bytes = buffers.bytes.saturating_sub(buffer.size);
            buffer
        };
        // Another handle here may be for the same resource, imported again, and
        // the context goes on using it through that one.
        let still_here = self
            .buffers
            .lock()
            .held
            .values()
            .any(|other| Arc::ptr_eq(&other.resource, &buffer.resource));
        if !still_here {
            let _ = self.context.attach(&buffer.resource, false);
        }
        Ok(0)
    }

    fn execute(&self, call: &Call<'_>) -> Result<u64, u64> {
        let fields = Fields::<64>::take(call)?;
        let (flags, size) = (fields.word(0), fields.word(4) as usize);
        let (stream, handles) = (fields.long(8), fields.long(16));
        let count = fields.word(24) as usize;
        // The flags ask for fences and for rings, neither of which the version
        // reported here has.
        if flags != 0 || size == 0 || count > MAX_BUFFERS {
            return Err(error::EINVAL);
        }
        let named = call.take(handles, count * 4, MAX_BUFFERS * 4)?;
        {
            let buffers = self.buffers.lock();
            for handle in named.as_chunks::<4>().0 {
                buffers.get(u32::from_le_bytes(*handle))?;
            }
        }
        let stream = call.take(stream, size, virtio_gpu::MAX_STREAM)?;
        self.context.submit(&stream).map_err(refused)?;
        Ok(0)
    }

    /// Wait for a buffer. See the top of the file: whatever was asked for has
    /// already happened to it, unless it is where a query's answer goes.
    fn wait(&self, call: &Call<'_>) -> Result<u64, u64> {
        const NOWAIT: u32 = 1;
        /// Long enough for any draw, and an end to it if the host has lost the
        /// query. Mesa looks for itself then, and asks again.
        const LONGEST_MS: u64 = 1000;
        let fields = Fields::<8>::take(call)?;
        let buffer = self.buffers.lock().get(fields.word(0))?;
        let since = crate::arch::time::uptime_ms();
        // The host looks for answers as a fence passes, and the GPU can be a
        // moment later with one than with the fence.
        while buffer.unanswered() {
            if crate::sched::cancelled() {
                return Err(EINTR);
            }
            if crate::arch::time::uptime_ms() - since > LONGEST_MS {
                break;
            }
            self.context.settle().map_err(refused)?;
            if fields.word(4) & NOWAIT != 0 && buffer.unanswered() {
                return Err(EBUSY);
            }
        }
        Ok(0)
    }

    fn transfer(&self, call: &Call<'_>, to_host: bool) -> Result<u64, u64> {
        let fields = Fields::<44>::take(call)?;
        let buffer = self.buffers.lock().get(fields.word(0))?;
        let piece = Piece {
            x: fields.word(4),
            y: fields.word(8),
            z: fields.word(12),
            width: fields.word(16),
            height: fields.word(20),
            depth: fields.word(24),
            level: fields.word(28),
        };
        let offset = u64::from(fields.word(32));
        // Strides of the caller's own are for memory the host made, and there
        // is none of that here.
        if fields.word(36) != 0 || fields.word(40) != 0 || offset >= buffer.size {
            return Err(error::EINVAL);
        }
        self.context
            .transfer_shared(&buffer.resource, &piece, offset, to_host)
            .map_err(refused)?;
        Ok(0)
    }

    /// A descriptor for a buffer, to be given to another program or to another
    /// open node.
    fn export(&self, call: &Call<'_>) -> Result<u64, u64> {
        const CLOEXEC: u32 = 0o2000000;
        const READ_WRITE: u32 = 2;
        let mut fields = Fields::<12>::take(call)?;
        let flags = fields.word(4);
        if flags & !(CLOEXEC | READ_WRITE) != 0 {
            return Err(error::EINVAL);
        }
        let buffer = self.buffers.lock().get(fields.word(0))?;
        let descriptor = super::linux_devices::hand_out(
            Box::new(Exported(buffer.resource)),
            Identity {
                major: 0,
                minor: 0,
                mode: 0o600,
            },
            flags & READ_WRITE != 0,
            flags & CLOEXEC != 0,
        )?;
        fields.set_word(8, descriptor as u32);
        fields.answer(call)
    }

    fn import(&self, call: &Call<'_>) -> Result<u64, u64> {
        let mut fields = Fields::<12>::take(call)?;
        let resource = super::linux_devices::with_device::<Exported, _>(
            u64::from(fields.word(8)),
            |exported| Arc::clone(&exported.0),
        )
        .ok_or(error::EBADF)?;
        // One resource has one handle in a node, however often it comes in:
        // Mesa finds what it already has by comparing them.
        let known = self
            .buffers
            .lock()
            .held
            .iter()
            .find(|(_, buffer)| Arc::ptr_eq(&buffer.resource, &resource))
            .map(|(handle, _)| *handle);
        let handle = match known {
            Some(handle) => handle,
            None => {
                self.context.attach(&resource, true).map_err(refused)?;
                self.buffers.lock().insert(resource, false)
            }
        };
        fields.set_word(0, handle);
        fields.answer(call)
    }
}

/// A buffer outside any node, as a descriptor: what Linux calls a dma-buf.
struct Exported(Arc<Shared3d>);

impl Device for Exported {
    fn map(&self, offset: u64, length: u64) -> Result<(Arc<MemoryObject>, u64), u64> {
        let memory = self.0.memory();
        if offset
            .checked_add(length)
            .is_none_or(|end| end > (memory.size() as u64).next_multiple_of(PAGE))
        {
            return Err(error::EINVAL);
        }
        Ok((Arc::clone(memory), offset))
    }

    /// `DMA_BUF_IOCTL_SYNC`, which brackets a program's use of the memory. The
    /// host copies when it is asked to and at no other time, so there is
    /// nothing to hold off.
    fn ioctl(&self, call: &Call<'_>) -> Result<u64, u64> {
        match call.kind() {
            (b'b', 0) => Ok(0),
            _ => Err(error::ENOTTY),
        }
    }

    fn any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}

/// `DRM_IOCTL_VERSION`: three numbers and three strings, each copied into as
/// much room as the caller says it has and answered with its real length.
///
/// Asked twice: once with no room, to find out how much, and once with it.
fn version(call: &Call<'_>) -> Result<u64, u64> {
    let texts = [NAME, DATE, DESCRIPTION];
    // Lengths and pointers are the program's own width.
    if call.thirty_two_bit() {
        let mut fields = Fields::<36>::take(call)?;
        for (index, text) in texts.iter().enumerate() {
            let at = 12 + index * 8;
            let room = fields.word(at) as usize;
            call.give(
                u64::from(fields.word(at + 4)),
                &text[..text.len().min(room)],
            )?;
            fields.set_word(at, text.len() as u32);
        }
        for (at, number) in [0, 1, 2].into_iter().zip(VERSION) {
            fields.set_word(at * 4, number);
        }
        return fields.answer(call);
    }
    let mut fields = Fields::<64>::take(call)?;
    for (index, text) in texts.iter().enumerate() {
        let at = 16 + index * 16;
        let room = fields.long(at).min(text.len() as u64) as usize;
        call.give(fields.long(at + 8), &text[..room])?;
        fields.set_long(at, text.len() as u64);
    }
    for (at, number) in [0, 1, 2].into_iter().zip(VERSION) {
        fields.set_word(at * 4, number);
    }
    fields.answer(call)
}

/// 0.0.1 is `virtio_gpu` as it was before submissions could carry fences.
const VERSION: [u32; 3] = [0, 0, 1];

/// `VIRTGPU_GETPARAM`: whether the driver has this or that.
fn parameter(call: &Call<'_>) -> Result<u64, u64> {
    const FEATURES_3D: u64 = 1;
    /// That asking for capabilities says how large the set is, rather than
    /// refusing a caller whose idea of it is older or newer.
    const CAPSET_QUERY_FIX: u64 = 2;
    /// Memory the host makes, resources shared between devices, contexts of
    /// other kinds: later additions, and not here.
    const LATER: core::ops::RangeInclusive<u64> = 3..=8;
    let fields = Fields::<16>::take(call)?;
    let value: u32 = match fields.long(0) {
        FEATURES_3D | CAPSET_QUERY_FIX => 1,
        which if LATER.contains(&which) => 0,
        _ => return Err(error::EINVAL),
    };
    call.give(fields.long(8), &value.to_le_bytes())?;
    Ok(0)
}

/// `VIRTGPU_GET_CAPS`: what the host's renderer can do.
fn capabilities(call: &Call<'_>) -> Result<u64, u64> {
    let fields = Fields::<24>::take(call)?;
    let (set, version) = (fields.word(0), fields.word(4));
    let room = fields.word(16) as usize;
    if room == 0 {
        return Err(error::EINVAL);
    }
    let caps = virtio_gpu::capability_set(set, version).ok_or(error::EINVAL)?;
    call.give(fields.long(8), &caps[..caps.len().min(room)])?;
    Ok(0)
}
