//! A GPU driver: virtio-gpu, in two dimensions.
//!
//! # What this is, and what it is not
//!
//! "GPU driver" covers two very different things, and running them together is
//! what kept this box unticked for too long.
//!
//! One is a **display driver**: find the device, negotiate with it, allocate a
//! framebuffer, tell the device that framebuffer is a scanout, and hand it
//! rectangles that have changed. That is a driver, it is what this file is, and
//! there was never a good reason not to have one.
//!
//! The other is **3D**: shaders, a command stream in the device's own
//! instruction set, a memory manager, and an implementation of OpenGL or Vulkan
//! above it. On real hardware that is a per-vendor instruction set and a
//! firmware blob; on virtio it is `virgl`, which is a full GL implementation on
//! the guest side. Either is millions of lines and neither is close. Saying
//! "GPU driver" for the first and meaning the second is how one honest "no"
//! turned into a wrong one.
//!
//! So: this displays. It does not accelerate anything, and nothing here will
//! ever make a Vulkan call go faster, because there is nothing here that knows
//! what one is.
//!
//! # The modern transport
//!
//! The block and network drivers on this machine use virtio's *legacy*
//! transport: a window of I/O ports at a fixed layout. virtio-gpu has no legacy
//! form -- it was defined after the 1.0 specification -- so this is the first
//! driver here to speak the modern one, and most of the length of this file is
//! that rather than graphics.
//!
//! Modern virtio puts nothing at a fixed place. The device's registers are
//! described by *capabilities* in its PCI configuration space: each says which
//! base address register a structure lives in, at what offset, and how long it
//! is. There are four that matter -- the common configuration, the notify
//! window, the interrupt status, and the device's own configuration -- and
//! finding them is the first thing below.
//!
//! # How it is known to work
//!
//! Every command is answered by the device, and the answer is a type code the
//! driver did not write. `VIRTIO_GPU_RESP_OK_NODATA` coming back from a scanout
//! that was never set is not something this code can produce on its own, and
//! `GET_DISPLAY_INFO` returns a width and a height that came from the host.
//! A driver that sent nothing and reported success would have to invent those,
//! and would get them wrong.

use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use nexus_abi::layout;

use crate::drivers::pci::{BaseAddress, Device};
use crate::kprintln;
use crate::memory;
use crate::sync::IrqSpinLock;

/// virtio's vendor, and the GPU's device identifier.
///
/// Modern virtio numbers its PCI devices 0x1040 plus the virtio device type,
/// and the GPU is type 16.
const VIRTIO_VENDOR: u16 = 0x1AF4;
const GPU_DEVICE: u16 = 0x1040 + 16;

/// The capability identifier every virtio structure uses: vendor specific.
const PCI_CAP_VENDOR: u8 = 0x09;

/// Which structure a virtio capability describes.
mod structure {
    pub const COMMON: u8 = 1;
    pub const NOTIFY: u8 = 2;
    pub const ISR: u8 = 3;
    pub const DEVICE: u8 = 4;
}

/// Offsets inside the common configuration structure.
mod common {
    pub const DEVICE_FEATURE_SELECT: u64 = 0x00;
    pub const DEVICE_FEATURE: u64 = 0x04;
    pub const DRIVER_FEATURE_SELECT: u64 = 0x08;
    pub const DRIVER_FEATURE: u64 = 0x0C;
    pub const NUM_QUEUES: u64 = 0x12;
    pub const DEVICE_STATUS: u64 = 0x14;
    pub const QUEUE_SELECT: u64 = 0x16;
    pub const QUEUE_SIZE: u64 = 0x18;
    pub const QUEUE_ENABLE: u64 = 0x1C;
    pub const QUEUE_NOTIFY_OFF: u64 = 0x1E;
    pub const QUEUE_DESCRIPTORS: u64 = 0x20;
    pub const QUEUE_AVAILABLE: u64 = 0x28;
    pub const QUEUE_USED: u64 = 0x30;
}

/// The status ladder, which is a protocol and not a set of flags.
mod status {
    pub const ACKNOWLEDGE: u8 = 1;
    pub const DRIVER: u8 = 2;
    pub const DRIVER_OK: u8 = 4;
    pub const FEATURES_OK: u8 = 8;
    pub const FAILED: u8 = 128;
}

/// Bit 32: "this device speaks the 1.0 specification". Not optional here --
/// a device that does not offer it is one this driver cannot talk to at all.
const VERSION_1: u32 = 1; // bit 0 of the second word of features

/// Bit 0 of the first word: the device runs a 3D renderer behind its control
/// queue -- virgl, which turns Gallium command streams into OpenGL calls on
/// the host's GPU. QEMU offers it only on `virtio-gpu-gl-pci` with a display
/// that has an OpenGL context.
const VIRGL: u32 = 1;

/// What the control queue carries.
mod command {
    pub const GET_DISPLAY_INFO: u32 = 0x0100;
    pub const RESOURCE_CREATE_2D: u32 = 0x0101;
    pub const SET_SCANOUT: u32 = 0x0103;
    pub const RESOURCE_FLUSH: u32 = 0x0104;
    pub const TRANSFER_TO_HOST_2D: u32 = 0x0105;
    pub const RESOURCE_UNREF: u32 = 0x0102;
    pub const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
    pub const RESOURCE_DETACH_BACKING: u32 = 0x0107;
    pub const GET_CAPSET_INFO: u32 = 0x0108;
    pub const GET_CAPSET: u32 = 0x0109;
    pub const CTX_CREATE: u32 = 0x0200;
    pub const CTX_DESTROY: u32 = 0x0201;
    pub const CTX_ATTACH_RESOURCE: u32 = 0x0202;
    pub const CTX_DETACH_RESOURCE: u32 = 0x0203;
    pub const RESOURCE_CREATE_3D: u32 = 0x0204;
    pub const TRANSFER_TO_HOST_3D: u32 = 0x0205;
    pub const TRANSFER_FROM_HOST_3D: u32 = 0x0206;
    pub const SUBMIT_3D: u32 = 0x0207;
}

/// What comes back.
mod answer {
    pub const OK_NODATA: u32 = 0x1100;
    pub const OK_DISPLAY_INFO: u32 = 0x1101;
    pub const OK_CAPSET_INFO: u32 = 0x1102;
    pub const OK_CAPSET: u32 = 0x1103;
}

/// Eight-bit blue, green, red and an ignored byte -- the order the framebuffer
/// on this machine is already in, so nothing has to be swizzled on the way.
const FORMAT_BGRX: u32 = 2;

/// Flags in the first field of an available ring.
mod available_flag {
    /// The driver does not want an interrupt when this queue is used.
    ///
    /// Advice rather than a command -- the specification lets a device ignore
    /// it -- but QEMU honours it, and a device that ignores it leaves a driver
    /// no worse off than not setting it at all.
    pub const NO_INTERRUPT: u16 = 1;
}

/// Bytes in a control header: type, flags, fence, context, padding.
const HEADER: usize = 24;
/// The one resource this driver makes.
const SCREEN: u32 = 1;

/// Descriptors in the control queue.
///
/// Three at a time are used -- the command, the response, and nothing else --
/// so this is generous. It has to be a power of two and no larger than what the
/// device offers, both of which are checked at bring-up.
const QUEUE_SIZE: u16 = 64;

/// Flags on a descriptor.
mod descriptor {
    pub const NEXT: u16 = 1;
    pub const WRITE: u16 = 2;
}

/// One descriptor, as the device reads it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

/// Where everything is, once the device has been brought up.
#[derive(Clone, Copy)]
struct Gpu {
    /// The common configuration structure, mapped.
    common: u64,
    /// Where to write to tell the device a queue has something in it.
    notify: u64,
    /// Descriptor table, available ring and used ring, as this kernel sees
    /// them. Their physical addresses are given to the device once, at
    /// bring-up, and never wanted again -- so they are not kept.
    queue: u64,
    available: u64,
    used: u64,
    /// One page for a command and its answer.
    scratch: u64,
    scratch_physical: u64,
    /// The framebuffer the device scans out of.
    frame: u64,
    frame_physical: u64,
    width: u32,
    height: u32,
    /// The last used-ring index this driver saw.
    seen: u16,
    /// The interrupt status register, read only to acknowledge.
    isr: Option<u64>,
    /// Whether the device agreed to the 3D feature.
    virgl: bool,
    /// Which PCI function it is.
    function: crate::drivers::pci::Address,
}

// SAFETY: every field is a plain number, and all access goes through the lock
// below; the device is driven from one place at a time on purpose.
unsafe impl Send for Gpu {}

static GPU: IrqSpinLock<Option<Gpu>> = IrqSpinLock::new(None);
/// Whether a flush is in progress, so two callers cannot share the queue.
static BUSY: AtomicBool = AtomicBool::new(false);
/// Commands sent and rectangles flushed, for the monitor.
static COMMANDS: AtomicU64 = AtomicU64::new(0);
static FLUSHES: AtomicU64 = AtomicU64::new(0);

/// Whether a GPU is present, and whether the device still says it is running.
///
/// Asked of the device rather than remembered. A device that has faulted sets
/// `NEEDS_RESET` in its own status register, and a driver that only remembered
/// having brought one up would go on reporting a working display.
#[must_use]
pub fn is_present() -> bool {
    let Some(gpu) = *GPU.lock() else {
        return false;
    };
    /// Bit 6: the device has had a failure and wants resetting.
    const NEEDS_RESET: u8 = 64;
    // SAFETY: the common structure was mapped at bring-up and this reads one
    // byte of it.
    let state = unsafe { get8(gpu.common + common::DEVICE_STATUS) };
    state & status::DRIVER_OK != 0 && state & NEEDS_RESET == 0
}

/// Commands the device answered, and rectangles flushed.
#[must_use]
pub fn statistics() -> (u64, u64) {
    (
        COMMANDS.load(Ordering::Relaxed),
        FLUSHES.load(Ordering::Relaxed),
    )
}

/// Read and write a mapped register.
///
/// Volatile, because these are not memory: a read has a side effect on the
/// device and the compiler must not decide it already knows the answer.
///
/// # Safety
///
/// `at` must be inside a structure this driver has mapped.
unsafe fn get8(at: u64) -> u8 {
    unsafe { core::ptr::read_volatile(at as *const u8) }
}
unsafe fn put8(at: u64, value: u8) {
    unsafe { core::ptr::write_volatile(at as *mut u8, value) }
}
unsafe fn get16(at: u64) -> u16 {
    unsafe { core::ptr::read_volatile(at as *const u16) }
}
unsafe fn put16(at: u64, value: u16) {
    unsafe { core::ptr::write_volatile(at as *mut u16, value) }
}
unsafe fn get32(at: u64) -> u32 {
    unsafe { core::ptr::read_volatile(at as *const u32) }
}
unsafe fn put32(at: u64, value: u32) {
    unsafe { core::ptr::write_volatile(at as *mut u32, value) }
}
unsafe fn put64(at: u64, value: u64) {
    // In two halves, low first. The specification requires it: a device may
    // latch the high half when the low one is written, and one 64-bit store is
    // not guaranteed to reach the device as two ordered 32-bit ones.
    unsafe {
        put32(at, value as u32);
        put32(at + 4, (value >> 32) as u32);
    }
}

/// Where one of the four structures lives, from its capability.
#[derive(Clone, Copy)]
struct Window {
    bar: u8,
    offset: u32,
    length: u32,
    /// Only the notify capability has this: how far apart two queues' notify
    /// addresses are.
    multiplier: u32,
}

/// Find the GPU, bring it up, and give it a screen to scan out of.
///
/// Returns whether one was found and started.
///
/// # Safety
///
/// Call once, after PCI enumeration, with the frame allocator and the kernel's
/// page tables running.
pub unsafe fn init(devices: &[Device]) -> bool {
    // Every virtio GPU, up to two: one for the display and one for 3D. A
    // machine may have a plain one that scans out and a virgl one that only
    // renders -- which is how this machine runs with -Gpu3D, because on that
    // host a virgl device's scanout cannot be shown (see `RENDER`).
    let mut found: alloc::vec::Vec<(Gpu, &Device)> = alloc::vec::Vec::new();
    for device in devices
        .iter()
        .filter(|device| device.vendor == VIRTIO_VENDOR && device.device == GPU_DEVICE)
        .take(2)
    {
        // SAFETY: upheld by the caller.
        if let Some(gpu) = unsafe { start(device) } {
            found.push((gpu, device));
        }
    }
    if found.is_empty() {
        return false;
    }
    // The display: the first without 3D, so that the 3D device is left to
    // render; or the only one there is.
    let display = found.iter().position(|(gpu, _)| !gpu.virgl).unwrap_or(0);
    let (mut gpu, device) = found.remove(display);
    if let Some(at) = found.iter().position(|(gpu, _)| gpu.virgl) {
        let (render, where_) = found.remove(at);
        kprintln!(
            "[gpu ] 3D render device at {}: virgl, no scanout",
            where_.address
        );
        *RENDER.lock() = Some(render);
    }

    // SAFETY: the queue is live and the device answered.
    if !unsafe { make_screen(&mut gpu) } {
        kprintln!("[gpu ] the virtio GPU would not take a scanout");
        // A virgl device whose scanout the host cannot show can still render:
        // keep it for that, if there is not another already.
        if gpu.virgl && RENDER.lock().is_none() {
            kprintln!("[gpu ] keeping it as a 3D render device without a scanout");
            gpu.frame = 0;
            gpu.width = 0;
            gpu.height = 0;
            *RENDER.lock() = Some(gpu);
        }
        return false;
    }

    kprintln!(
        "[gpu ] virtio GPU at {}: {}x{} scanout, {} KiB framebuffer, resource {SCREEN} attached",
        device.address,
        gpu.width,
        gpu.height,
        (gpu.width as usize * gpu.height as usize * 4) / 1024
    );
    *GPU.lock() = Some(gpu);
    true
}

/// Find one GPU's registers and bring it up, without a screen.
///
/// # Safety
///
/// As [`init`], for this one device.
unsafe fn start(device: &Device) -> Option<Gpu> {
    // SAFETY: the device answered enumeration, so its configuration space is
    // readable, and this is the only driver touching it. `enable` turns on bus
    // mastering, without which the device cannot read the rings.
    unsafe { device.enable() };
    // And do not take its interrupt.
    //
    // This driver polls its control queue. `NO_INTERRUPT` in the available ring
    // asks the device not to interrupt and the specification lets it decline;
    // this does not ask.
    //
    // SAFETY: this is that device's driver, and nothing here waits on its
    // interrupt.
    unsafe { device.disable_interrupts() };

    // The four structures, from the capability list. Modern virtio puts nothing
    // at a fixed place, so a device whose capabilities are missing one of these
    // is one this cannot drive -- said rather than guessed at.
    let mut common = None;
    let mut notify = None;
    let mut isr = None;
    let mut config = None;
    // SAFETY: as above.
    unsafe {
        device.capabilities::<()>(|at, identifier| {
            if identifier != PCI_CAP_VENDOR {
                return None;
            }
            let kind = (crate::drivers::pci::read_config(device.address, at) >> 24) as u8;
            let bar = (crate::drivers::pci::read_config(device.address, at + 4) & 0xFF) as u8;
            let offset = crate::drivers::pci::read_config(device.address, at + 8);
            let length = crate::drivers::pci::read_config(device.address, at + 12);
            let multiplier = if kind == structure::NOTIFY {
                crate::drivers::pci::read_config(device.address, at + 16)
            } else {
                0
            };
            let window = Window {
                bar,
                offset,
                length,
                multiplier,
            };
            match kind {
                structure::COMMON => common = Some(window),
                structure::NOTIFY => notify = Some(window),
                structure::ISR => isr = Some(window),
                structure::DEVICE => config = Some(window),
                _ => {}
            }
            // Never stops early: all four are wanted, and the list is short.
            None
        });
    }
    let (Some(common_window), Some(notify_window)) = (common, notify) else {
        kprintln!("[gpu ] the virtio GPU has no common or notify capability; not driving it");
        return None;
    };
    let _ = config;

    // The interrupt status register, which this driver needs for one reason
    // only: to acknowledge.
    //
    // Nothing here waits on an interrupt -- the control queue is polled. But a
    // device that raises one on a level-triggered pin holds that pin until
    // somebody reads this register, and the driver sharing the pin reads its
    // *own* device's register, not this one's, so the line is never released.
    // Telling the device not to interrupt (`NO_INTERRUPT`, at the queue) stops
    // new causes; it cannot clear a cause that is already there, and a
    // configuration change at bring-up is one.
    //
    // Optional, because a device without this capability cannot raise an
    // interrupt through it either.
    let isr = isr.and_then(|window| {
        // SAFETY: the window named belongs to this device.
        unsafe { map_window(device, window) }
    });
    if isr.is_none() {
        // Worth saying out loud rather than carrying on quietly. Without this
        // register the driver cannot release the interrupt line, and if the
        // device ever raises one the machine will take it for ever.
        kprintln!("[gpu ] no interrupt status register; the GPU cannot release its line");
    }

    // SAFETY: as above; the windows named belong to this device.
    let Some(common) = (unsafe { map_window(device, common_window) }) else {
        kprintln!("[gpu ] could not map the virtio GPU's common configuration");
        return None;
    };
    let Some(notify) = (unsafe { map_window(device, notify_window) }) else {
        kprintln!("[gpu ] could not map the virtio GPU's notify window");
        return None;
    };

    // SAFETY: the structures are mapped and this driver is the only thing
    // touching the device.
    let started = unsafe { bring_up(device, common, notify, notify_window.multiplier, isr) };
    if started.is_none() {
        // SAFETY: as above. Telling the device the driver gave up is the last
        // thing the protocol asks for, and a device left half-configured is one
        // the next boot may find in a state it does not expect.
        unsafe { put8(common + common::DEVICE_STATUS, status::FAILED) };
    }
    started
}

/// Map one capability's window, and say where it landed.
///
/// # Safety
///
/// The device must be one enumeration found, and the window must be its own.
unsafe fn map_window(device: &Device, window: Window) -> Option<u64> {
    // SAFETY: upheld by the caller.
    let base = match unsafe { device.base_address(window.bar) } {
        BaseAddress::Memory { base, .. } => base,
        // A virtio structure in an I/O window is legal in the specification and
        // is not what QEMU produces. Refused by name rather than mapped as
        // though it were memory, which would read rubbish.
        BaseAddress::Port(port) => {
            kprintln!("[gpu ] bar {} is an I/O window at {port:#x}", window.bar);
            return None;
        }
    };
    let at = base.checked_add(u64::from(window.offset))?;
    // SAFETY: the window belongs to this device, which nothing else drives.
    unsafe { memory::map_device_registers(at, u64::from(window.length).max(4096)) }
}

/// Walk the status ladder, negotiate, and set up the control queue.
///
/// # Safety
///
/// `common` and `notify` must be mapped structures of `device`, a virtio device
/// nothing else is driving.
unsafe fn bring_up(
    device: &Device,
    common: u64,
    notify: u64,
    multiplier: u32,
    isr: Option<u64>,
) -> Option<Gpu> {
    // SAFETY: upheld by the caller. The order below is the protocol: a driver
    // may not read features before saying DRIVER, may not touch a queue before
    // FEATURES_OK, and may not expect the device to work before DRIVER_OK.
    unsafe {
        put8(common + common::DEVICE_STATUS, 0);
        // Reset is complete when the status reads back as zero. Bounded,
        // because a device that never finishes resetting must be reported
        // rather than waited on for ever.
        let mut reset = false;
        for _ in 0..100_000 {
            if get8(common + common::DEVICE_STATUS) == 0 {
                reset = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !reset {
            kprintln!("[gpu ] the virtio GPU never came out of reset");
            return None;
        }

        put8(common + common::DEVICE_STATUS, status::ACKNOWLEDGE);
        put8(
            common + common::DEVICE_STATUS,
            status::ACKNOWLEDGE | status::DRIVER,
        );

        // Features come in 32-bit words chosen by a selector. Word one holds
        // bit 32, which is VERSION_1 -- the only feature this driver claims,
        // and the one without which a modern device refuses to work at all.
        put32(common + common::DEVICE_FEATURE_SELECT, 1);
        let offered = get32(common + common::DEVICE_FEATURE);
        if offered & VERSION_1 == 0 {
            kprintln!("[gpu ] the virtio GPU does not offer VERSION_1, so this cannot drive it");
            return None;
        }
        // Word nought: only VIRGL, and only when offered. It adds commands
        // and changes nothing about the 2D ones, so the screen works the same
        // either way. Every other optional feature changes the layout or the
        // meaning of something this driver does not implement.
        put32(common + common::DEVICE_FEATURE_SELECT, 0);
        let virgl = get32(common + common::DEVICE_FEATURE) & VIRGL != 0;
        put32(common + common::DRIVER_FEATURE_SELECT, 0);
        put32(
            common + common::DRIVER_FEATURE,
            if virgl { VIRGL } else { 0 },
        );
        put32(common + common::DRIVER_FEATURE_SELECT, 1);
        put32(common + common::DRIVER_FEATURE, VERSION_1);

        put8(
            common + common::DEVICE_STATUS,
            status::ACKNOWLEDGE | status::DRIVER | status::FEATURES_OK,
        );
        // Read back, because the device may refuse. This check is the whole
        // reason FEATURES_OK exists as a separate step.
        if get8(common + common::DEVICE_STATUS) & status::FEATURES_OK == 0 {
            kprintln!("[gpu ] the virtio GPU would not accept the features asked for");
            return None;
        }

        if get16(common + common::NUM_QUEUES) < 1 {
            kprintln!("[gpu ] the virtio GPU has no queues");
            return None;
        }

        // The control queue, which is queue nought.
        put16(common + common::QUEUE_SELECT, 0);
        let offered_size = get16(common + common::QUEUE_SIZE);
        if offered_size == 0 {
            kprintln!("[gpu ] the virtio GPU's control queue has no room");
            return None;
        }
        let size = offered_size.min(QUEUE_SIZE);

        // Three regions, because the modern transport addresses them
        // separately -- which is the one simplification it makes over the
        // legacy layout's single block with padding rules.
        let (queue_physical, queue) = frame_pair()?;
        let (available_physical, available) = frame_pair()?;
        let (used_physical, used) = frame_pair()?;
        let (scratch_physical, scratch) = frame_pair()?;

        put64(common + common::QUEUE_DESCRIPTORS, queue_physical);
        put64(common + common::QUEUE_AVAILABLE, available_physical);
        put64(common + common::QUEUE_USED, used_physical);
        put16(common + common::QUEUE_SIZE, size);

        // Tell the device not to interrupt on this queue, before enabling it.
        //
        // This driver polls: a control command is answered in microseconds and
        // waiting for an interrupt to say so would cost more than the command.
        // Polling is the right choice here and it is not the whole choice --
        // **a driver that does not take a device's interrupt has to say so**,
        // and this one did not.
        //
        // What that cost: the line stays asserted, because nothing reads the
        // device's status register to acknowledge it, and a level-triggered pin
        // that is never acknowledged raises again immediately. Whichever
        // *other* driver shares that pin then takes the interrupt over and over
        // for a device it does not own.
        //
        // It was invisible while a VGA device sat in the first PCI slot, which
        // pushed the GPU onto a line nothing else used. Take the VGA away --
        // which is exactly what moving the desktop onto this GPU requires --
        // and every device moves up a slot, the GPU lands on the disk's line,
        // and a machine that was formatting a filesystem in three seconds does
        // not finish in four hundred. Measured: 883 interrupts from ring three
        // without the GPU on the bus, 141204 with it.
        //
        // SAFETY: the available ring was allocated above and this is its first
        // field. Written before `QUEUE_ENABLE`, so the device cannot have
        // looked at the ring yet. (The enclosing block is already unsafe.)
        (available as *mut u16).write_volatile(available_flag::NO_INTERRUPT);
        fence(Ordering::SeqCst);

        put16(common + common::QUEUE_ENABLE, 1);

        // Where to poke for this queue. The offset is in units the device
        // chooses, which is what the multiplier is for -- a driver that assumed
        // one unit was one byte would notify the wrong queue on a device with
        // more than one.
        let slot = u64::from(get16(common + common::QUEUE_NOTIFY_OFF));
        let notify = notify + slot * u64::from(multiplier);

        put8(
            common + common::DEVICE_STATUS,
            status::ACKNOWLEDGE | status::DRIVER | status::FEATURES_OK | status::DRIVER_OK,
        );

        Some(Gpu {
            common,
            notify,
            queue,
            available,
            used,
            scratch,
            scratch_physical,
            isr,
            virgl,
            function: device.address,
            frame: 0,
            frame_physical: 0,
            width: 0,
            height: 0,
            seen: 0,
        })
    }
}

/// A zeroed frame, as both addresses.
fn frame_pair() -> Option<(u64, u64)> {
    let physical = memory::allocate_frame()?;
    let virt = layout::phys_to_virt(physical);
    // SAFETY: the frame was just allocated to this driver and nothing else
    // holds it. A ring the device reads must not start as whatever was there.
    unsafe { core::ptr::write_bytes(virt as *mut u8, 0, 4096) };
    Some((physical, virt))
}

/// Ask the device how big the display is, make a resource that size, give it
/// memory, and make it the scanout.
///
/// # Safety
///
/// The queue must be live and the device must have been told `DRIVER_OK`.
unsafe fn make_screen(gpu: &mut Gpu) -> bool {
    // What the host says the display is. This number is the first thing in this
    // file that this driver could not have invented.
    //
    // The buffer has to be the *whole* answer even though only the first
    // display is read from it. A device is entitled to refuse a response
    // descriptor shorter than the structure it is answering with, and QEMU says
    // so out loud -- `response size incorrect 64 vs 408` -- while filling in
    // what fits. That worked only because the display this reads is the first
    // one in the array; a driver that wanted the second would have been reading
    // whatever was in the scratch page.
    //
    // 24 bytes of header, then sixteen displays of a rectangle, an enabled flag
    // and some flags: 24 + 16 * 24.
    const DISPLAY_INFO: usize = 24 + 16 * 24;
    let mut reply = [0u8; DISPLAY_INFO];
    // SAFETY: upheld by the caller.
    let Some(kind) = (unsafe { ask(gpu, &header(command::GET_DISPLAY_INFO), &mut reply) }) else {
        return false;
    };
    if kind != answer::OK_DISPLAY_INFO {
        kprintln!("[gpu ] the GPU answered {kind:#x} to a request for the display size");
        return false;
    }
    // `virtio_gpu_resp_display_info`: the header, then sixteen displays of a
    // rectangle, an enabled flag and some flags. The first one is the screen.
    let width = u32::from_le_bytes([reply[32], reply[33], reply[34], reply[35]]);
    let height = u32::from_le_bytes([reply[36], reply[37], reply[38], reply[39]]);
    let enabled = u32::from_le_bytes([reply[40], reply[41], reply[42], reply[43]]);
    if width == 0 || height == 0 || enabled == 0 {
        kprintln!("[gpu ] the GPU reports no enabled display ({width}x{height})");
        return false;
    }
    gpu.width = width;
    gpu.height = height;

    // Memory for the pixels, contiguous because the device is given one address
    // and a length. Four bytes a pixel.
    let bytes = width as usize * height as usize * 4;
    let order = order_for(bytes);
    let Some(frame_physical) = memory::allocate_block(order) else {
        kprintln!("[gpu ] no memory for a {width}x{height} framebuffer");
        return false;
    };
    gpu.frame_physical = frame_physical;
    gpu.frame = layout::phys_to_virt(frame_physical);
    // SAFETY: the block was just allocated to this driver.
    unsafe { core::ptr::write_bytes(gpu.frame as *mut u8, 0, 4096 << order) };

    // A resource of that size, in the format the framebuffer is already in.
    let mut create = header(command::RESOURCE_CREATE_2D);
    create.extend_from_slice(&SCREEN.to_le_bytes());
    create.extend_from_slice(&FORMAT_BGRX.to_le_bytes());
    create.extend_from_slice(&width.to_le_bytes());
    create.extend_from_slice(&height.to_le_bytes());
    // SAFETY: as above.
    if !unsafe { expect_ok(gpu, &create, "creating the screen resource") } {
        return false;
    }

    // And the memory behind it: one entry, because the block is contiguous.
    let mut attach = header(command::RESOURCE_ATTACH_BACKING);
    attach.extend_from_slice(&SCREEN.to_le_bytes());
    attach.extend_from_slice(&1u32.to_le_bytes());
    attach.extend_from_slice(&frame_physical.to_le_bytes());
    attach.extend_from_slice(&(bytes as u32).to_le_bytes());
    attach.extend_from_slice(&0u32.to_le_bytes());
    // SAFETY: as above.
    if !unsafe { expect_ok(gpu, &attach, "attaching memory to the screen resource") } {
        return false;
    }

    // Then make it the thing the display shows.
    let mut scanout = header(command::SET_SCANOUT);
    scanout.extend_from_slice(&rectangle(0, 0, width, height));
    scanout.extend_from_slice(&0u32.to_le_bytes()); // the first display
    scanout.extend_from_slice(&SCREEN.to_le_bytes());
    // SAFETY: as above.
    unsafe { expect_ok(gpu, &scanout, "setting the scanout") }
}

/// Send everything in a rectangle to the display.
///
/// Two commands, and both are needed: the transfer copies the guest's memory
/// into the host's copy of the resource, and the flush tells the host that copy
/// has changed. A driver that sent only the first writes into a buffer nobody
/// looks at; one that sent only the second shows the previous frame again.
///
/// Returns whether the device took both.
/// Let go of the interrupt line.
///
/// Reading the interrupt status register is what acknowledges at the device.
/// This driver never wants the interrupt -- it polls -- but a level-triggered
/// pin that nobody reads stays asserted, and then whichever driver shares that
/// pin takes the same interrupt for ever. Measured before this existed: a
/// hundred and sixteen thousand interrupts a second on a machine whose timer
/// ticks a thousand times a second.
///
/// The value is discarded. There is no question to ask it: nothing here is
/// waiting for anything, and the read is the entire point.
///
/// # Safety
///
/// Call only from an interrupt handler for a vector this device's line is
/// routed to.
pub unsafe fn acknowledge() {
    let display = GPU.lock().as_ref().and_then(|gpu| gpu.isr);
    let render = RENDER.lock().as_ref().and_then(|gpu| gpu.isr);
    for isr in [display, render].into_iter().flatten() {
        // SAFETY: the window belongs to this device and was mapped at bring-up;
        // reading this register is how the protocol says to acknowledge.
        unsafe {
            core::ptr::read_volatile(isr as *const u8);
        }
    }
}

/// The GPU's scanout, described the way the firmware describes its own.
///
/// So that nothing above this has to know which it got. `display::init` takes a
/// [`FramebufferInfo`](nexus_abi::boot::FramebufferInfo) and paints into it;
/// the compositor is handed the same description and maps the same memory.
/// Neither of them has ever heard of virtio.
///
/// The stride is the width, because this driver allocated the memory and chose
/// not to pad it. A firmware framebuffer often is padded, which is why the
/// field exists at all.
#[must_use]
pub fn framebuffer() -> Option<nexus_abi::boot::FramebufferInfo> {
    let gpu = (*GPU.lock())?;
    Some(nexus_abi::boot::FramebufferInfo {
        phys_addr: gpu.frame_physical,
        size: u64::from(gpu.width) * u64::from(gpu.height) * 4,
        width: gpu.width,
        height: gpu.height,
        stride: gpu.width,
        bytes_per_pixel: 4,
        // What the resource was created with, and what everything on this
        // machine already draws in, so nothing is swizzled on the way.
        format: nexus_abi::boot::PixelFormat::Bgrx8888,
        _reserved: 0,
    })
}

pub fn flush(x: u32, y: u32, width: u32, height: u32) -> bool {
    let Some(mut gpu) = *GPU.lock() else {
        return false;
    };
    if width == 0 || height == 0 {
        return false;
    }
    // One at a time: there is one queue and one scratch page.
    if BUSY.swap(true, Ordering::Acquire) {
        return false;
    }

    let offset = (u64::from(y) * u64::from(gpu.width) + u64::from(x)) * 4;
    let mut transfer = header(command::TRANSFER_TO_HOST_2D);
    transfer.extend_from_slice(&rectangle(x, y, width, height));
    transfer.extend_from_slice(&offset.to_le_bytes());
    transfer.extend_from_slice(&SCREEN.to_le_bytes());
    transfer.extend_from_slice(&0u32.to_le_bytes());

    let mut show = header(command::RESOURCE_FLUSH);
    show.extend_from_slice(&rectangle(x, y, width, height));
    show.extend_from_slice(&SCREEN.to_le_bytes());
    show.extend_from_slice(&0u32.to_le_bytes());

    // SAFETY: the queue is live, the gate above is held, and both commands are
    // built here with the lengths the specification gives.
    let done = unsafe {
        expect_ok(&mut gpu, &transfer, "transferring a rectangle")
            && expect_ok(&mut gpu, &show, "flushing a rectangle")
    };

    // The index this driver has seen moves, so it has to go back.
    if let Some(held) = GPU.lock().as_mut() {
        held.seen = gpu.seen;
    }
    BUSY.store(false, Ordering::Release);
    if done {
        FLUSHES.fetch_add(1, Ordering::Relaxed);
    }
    done
}

/// A control header with nothing else in it.
fn header(kind: u32) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::with_capacity(HEADER);
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // flags: no fence wanted
    out.extend_from_slice(&0u64.to_le_bytes()); // fence identifier
    out.extend_from_slice(&0u32.to_le_bytes()); // context, which 2D does not use
    out.extend_from_slice(&0u32.to_le_bytes()); // padding
    debug_assert_eq!(out.len(), HEADER);
    out
}

/// `virtio_gpu_rect`: four little-endian words.
fn rectangle(x: u32, y: u32, width: u32, height: u32) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&x.to_le_bytes());
    out[4..8].copy_from_slice(&y.to_le_bytes());
    out[8..12].copy_from_slice(&width.to_le_bytes());
    out[12..16].copy_from_slice(&height.to_le_bytes());
    out
}

/// Send a command and require the device to answer that it worked.
///
/// # Safety
///
/// As [`ask`].
unsafe fn expect_ok(gpu: &mut Gpu, request: &[u8], what: &str) -> bool {
    let mut reply = [0u8; 64];
    // SAFETY: upheld by the caller.
    match unsafe { ask(gpu, request, &mut reply) } {
        Some(answer::OK_NODATA) => true,
        Some(other) => {
            kprintln!("[gpu ] the GPU answered {other:#x} to {what}");
            false
        }
        None => {
            kprintln!("[gpu ] the GPU never answered {what}");
            false
        }
    }
}

/// Put one command on the queue, wait for the answer, and say what kind it was.
///
/// # Safety
///
/// The queue must be live, the device must have been told `DRIVER_OK`, and the
/// caller must hold the gate so that nothing else is using the scratch page.
unsafe fn ask(gpu: &mut Gpu, request: &[u8], reply: &mut [u8]) -> Option<u32> {
    // SAFETY: upheld by the caller.
    unsafe { ask_with(gpu, request, None, reply) }
}

/// [`ask`], with a second buffer the device reads after the request: a 3D
/// command stream, which is too long for the scratch page.
///
/// # Safety
///
/// As [`ask`], and `extra`, if given, must be physical memory this driver owns
/// and has filled, at least as long as it says.
unsafe fn ask_with(
    gpu: &mut Gpu,
    request: &[u8],
    extra: Option<(u64, u32)>,
    reply: &mut [u8],
) -> Option<u32> {
    /// Where in the scratch page the answer goes. The command is at the start,
    /// and nothing this driver sends is anywhere near this long.
    const ANSWER_AT: u64 = 2048;

    if request.len() > ANSWER_AT as usize || reply.len() < 4 || reply.len() > 2048 {
        return None;
    }

    // SAFETY: upheld by the caller. The scratch page is this driver's and the
    // gate means nobody else has started with it.
    unsafe {
        core::ptr::copy_nonoverlapping(request.as_ptr(), gpu.scratch as *mut u8, request.len());
        core::ptr::write_bytes((gpu.scratch + ANSWER_AT) as *mut u8, 0, reply.len());

        // Two descriptors: what to do, and where to put the answer. Chained,
        // because the device reads the first and writes the second. Three
        // when there is a command stream, which goes between them.
        let descriptors = gpu.queue as *mut Descriptor;
        descriptors.write_volatile(Descriptor {
            address: gpu.scratch_physical,
            length: request.len() as u32,
            flags: descriptor::NEXT,
            next: 1,
        });
        let mut last = 1u16;
        if let Some((address, length)) = extra {
            descriptors.add(1).write_volatile(Descriptor {
                address,
                length,
                flags: descriptor::NEXT,
                next: 2,
            });
            last = 2;
        }
        descriptors
            .add(usize::from(last))
            .write_volatile(Descriptor {
                address: gpu.scratch_physical + ANSWER_AT,
                length: reply.len() as u32,
                flags: descriptor::WRITE,
                next: 0,
            });

        // The available ring: flags, index, then the ring itself.
        let available = gpu.available as *mut u16;
        let index = available.add(1).read_volatile();
        available
            .add(2 + (index as usize % QUEUE_SIZE as usize))
            .write_volatile(0);

        // The device must see the descriptors and the ring entry before it sees
        // the new index, or it will follow a chain that is not there yet.
        fence(Ordering::SeqCst);
        available.add(1).write_volatile(index.wrapping_add(1));
        fence(Ordering::SeqCst);

        // And tell it. The queue number goes in the notify window, which for
        // this device and this queue is the address worked out at bring-up.
        put16(gpu.notify, 0);

        // Wait for the used ring's index to move past what was last seen.
        // Spun rather than blocked: this is a display command to an emulated
        // device and it answers in microseconds, and the first one of these
        // happens before there is a scheduler to block under.
        let used = gpu.used as *const u16;
        let mut answered = false;
        for _ in 0..50_000_000u32 {
            if used.add(1).read_volatile() != gpu.seen {
                answered = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !answered {
            return None;
        }
        gpu.seen = used.add(1).read_volatile();
        fence(Ordering::SeqCst);

        core::ptr::copy_nonoverlapping(
            (gpu.scratch + ANSWER_AT) as *const u8,
            reply.as_mut_ptr(),
            reply.len(),
        );
    }

    COMMANDS.fetch_add(1, Ordering::Relaxed);
    Some(u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]))
}

/// Draw a pattern into the scanout and show it.
///
/// Three bands of known colour, in the order red, green, blue from the top.
/// Known because that is what makes this checkable: the host can be asked for a
/// picture of what the GPU is displaying, and those three colours at those
/// three heights are not something that appears by accident. A driver that
/// created the resource, set the scanout and never transferred anything shows
/// black, and black is what an unconfigured display shows too -- so a blank
/// screen proves nothing and a red band proves the whole path.
///
/// Returns whether the device took the flush.
pub fn self_test() -> bool {
    let Some(gpu) = *GPU.lock() else {
        return false;
    };

    /// Opaque, in the format the resource was created with: blue, green, red,
    /// and a byte the device ignores. Written as one word, so the order in the
    /// literal is the reverse of the order in memory.
    const RED: u32 = 0x00FF_0000;
    const GREEN: u32 = 0x0000_FF00;
    const BLUE: u32 = 0x0000_00FF;

    let band = gpu.height / 3;
    // SAFETY: the framebuffer was allocated to this driver at bring-up and is
    // width * height * 4 bytes long; every index below is inside it.
    unsafe {
        let pixels = gpu.frame as *mut u32;
        for y in 0..gpu.height {
            let colour = if y < band {
                RED
            } else if y < band * 2 {
                GREEN
            } else {
                BLUE
            };
            for x in 0..gpu.width {
                pixels
                    .add((y as usize) * (gpu.width as usize) + x as usize)
                    .write_volatile(colour);
            }
        }
    }

    let shown = flush(0, 0, gpu.width, gpu.height);
    if shown {
        kprintln!(
            "[gpu ] drew three bands into the scanout and the GPU took them: {}x{}, band {band}",
            gpu.width,
            gpu.height
        );
    } else {
        kprintln!("[gpu ] the GPU would not show what was drawn into the scanout");
    }
    shown
}

/// The smallest order of pages that holds `bytes`.
fn order_for(bytes: usize) -> usize {
    let pages = bytes.div_ceil(4096).max(1);
    // `ceil(log2(pages))`, which for a power of two is its trailing zeros and
    // for anything else is one more than the highest bit set.
    usize::BITS as usize - (pages - 1).leading_zeros() as usize
}

/// A virgl device used only to render: no scanout. Either a second GPU beside
/// the display, or the only one, when the host cannot show its scanout.
///
/// Measured on QEMU 11.0.50 for Windows with egl-headless (virglrenderer on
/// ANGLE over Direct3D 11): a virgl device refuses RESOURCE_CREATE_2D
/// resources as scanouts (ERR_INVALID_RESOURCE_ID, the firmware's included);
/// one bound as a scanout is accepted but refuses uploads from guest memory
/// (GL_INVALID_OPERATION); and a texture scanout is visible to neither
/// QEMU's screendump nor its VNC server. The windowed OpenGL displays crash
/// in the host's driver before the kernel starts. So the display stays on a
/// plain device, and this one renders.
static RENDER: IrqSpinLock<Option<Gpu>> = IrqSpinLock::new(None);

/// The render device's own gate. Not [`BUSY`]: that one guards the display's
/// queue, and a flush that found it held by a long readback on the other
/// device would give up and leave the screen a frame behind.
static RENDER_BUSY: AtomicBool = AtomicBool::new(false);

/// What the 3D self-test found, for the monitor and for programs to ask.
static VIRGL_RESULT: IrqSpinLock<Option<alloc::string::String>> = IrqSpinLock::new(None);

/// What the 3D self-test found: the host renderer's name if it drew and read
/// back correctly, or `None` if there is no 3D or it failed.
#[must_use]
pub fn renderer() -> Option<alloc::string::String> {
    VIRGL_RESULT.lock().clone()
}

/// The PCI function that renders, if one does.
#[must_use]
pub fn render_function() -> Option<crate::drivers::pci::Address> {
    let render = *RENDER.lock();
    render
        .or_else(|| (*GPU.lock()).filter(|gpu| gpu.virgl))
        .map(|gpu| gpu.function)
}

/// The virgl command stream: Gallium state, objects and draws, as the host's
/// virglrenderer decodes them. Numbers from `virgl_protocol.h`.
mod virgl {
    pub const CREATE_OBJECT: u32 = 1;
    pub const BIND_OBJECT: u32 = 2;
    pub const SET_VIEWPORT_STATE: u32 = 4;
    pub const SET_FRAMEBUFFER_STATE: u32 = 5;
    pub const SET_VERTEX_BUFFERS: u32 = 6;
    pub const CLEAR: u32 = 7;
    pub const DRAW_VBO: u32 = 8;
    pub const RESOURCE_INLINE_WRITE: u32 = 9;
    pub const RESOURCE_COPY_REGION: u32 = 17;
    pub const BIND_SHADER: u32 = 31;

    pub const OBJECT_BLEND: u32 = 1;
    pub const OBJECT_RASTERIZER: u32 = 2;
    pub const OBJECT_DSA: u32 = 3;
    pub const OBJECT_SHADER: u32 = 4;
    pub const OBJECT_VERTEX_ELEMENTS: u32 = 5;
    pub const OBJECT_SURFACE: u32 = 8;

    /// `pipe_format`, which virgl shares.
    pub const FORMAT_B8G8R8X8_UNORM: u32 = 2;
    pub const FORMAT_R32G32B32A32_FLOAT: u32 = 31;
    pub const FORMAT_R8_UNORM: u32 = 64;

    pub const TARGET_BUFFER: u32 = 0;
    pub const TARGET_TEXTURE_2D: u32 = 2;

    pub const BIND_RENDER_TARGET: u32 = 1 << 1;
    pub const BIND_VERTEX_BUFFER: u32 = 1 << 4;

    pub const SHADER_VERTEX: u32 = 0;
    pub const SHADER_FRAGMENT: u32 = 1;

    pub const PRIM_TRIANGLES: u32 = 4;
    pub const CLEAR_COLOR0: u32 = 1 << 2;

    /// A command's first word: what, on what kind of object, and how many
    /// words follow.
    pub const fn header(command: u32, object: u32, length: u32) -> u32 {
        command | (object << 8) | (length << 16)
    }
}

/// The capability set kinds.
const CAPSET_VIRGL: u32 = 1;
const CAPSET_VIRGL2: u32 = 2;

/// The 3D context this driver makes, and its resources. The screen is 1.
const CONTEXT: u32 = 1;
const TARGET: u32 = 2;
const VERTICES: u32 = 3;
/// The render target is small: the point is to prove the path, not to fill
/// the screen with it.
const SIDE: u32 = 64;

/// IEEE 754 single-precision constants, as their bits. The kernel is built
/// without floating point, so none is computed here.
mod float {
    pub const ZERO: u32 = 0;
    pub const ONE: u32 = 0x3f80_0000;
    pub const HALF: u32 = 0x3f00_0000;
    pub const THIRTY_TWO: u32 = 0x4200_0000;
    pub const POINT_EIGHT: u32 = 0x3f4c_cccd;
    pub const MINUS_POINT_EIGHT: u32 = 0xbf4c_cccd;
    pub const POINT_ONE: u32 = 0x3dcc_cccd;
    pub const POINT_TWO: u32 = 0x3e4c_cccd;
    pub const POINT_SIX: u32 = 0x3f19_999a;
    /// 1.0 as a double, high word; the low word is zero.
    pub const ONE_DOUBLE_HIGH: u32 = 0x3ff0_0000;
}

/// A control header naming a 3D context.
fn header_in(kind: u32, context: u32) -> alloc::vec::Vec<u8> {
    let mut out = header(kind);
    out[16..20].copy_from_slice(&context.to_le_bytes());
    out
}

/// Append little-endian words.
fn words(out: &mut alloc::vec::Vec<u8>, values: &[u32]) {
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

/// A TGSI shader as text, padded to whole words, with its length in bytes
/// (counting the terminating nul, which the host requires).
fn shader_words(text: &str) -> (alloc::vec::Vec<u32>, u32) {
    let mut bytes = alloc::vec::Vec::from(text.as_bytes());
    bytes.push(0);
    let length = bytes.len() as u32;
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    let packed = bytes
        .chunks(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    (packed, length)
}

/// The command stream: clear a 64-pixel square to a known blue, then draw a
/// triangle with a red, a green and a blue corner through a vertex and a
/// fragment shader. What comes back is checked against arithmetic, so a host
/// that ignored the draw, or a guest that sent rubbish, cannot pass.
fn triangle_commands() -> alloc::vec::Vec<u32> {
    use virgl::*;
    const VERTEX_SHADER: &str = "VERT\n\
        DCL IN[0]\n\
        DCL IN[1]\n\
        DCL OUT[0], POSITION\n\
        DCL OUT[1], COLOR\n\
        \x20 0: MOV OUT[0], IN[0]\n\
        \x20 1: MOV OUT[1], IN[1]\n\
        \x20 2: END\n";
    const FRAGMENT_SHADER: &str = "FRAG\n\
        PROPERTY FS_COLOR0_WRITES_ALL_CBUFS 1\n\
        DCL IN[0], COLOR, COLOR\n\
        DCL OUT[0], COLOR\n\
        \x20 0: MOV OUT[0], IN[0]\n\
        \x20 1: END\n";
    const SURFACE: u32 = 1;
    const BLEND: u32 = 2;
    const RASTERIZER: u32 = 3;
    const DEPTH: u32 = 4;
    const VS: u32 = 5;
    const FS: u32 = 6;
    const ELEMENTS: u32 = 7;

    let mut out = alloc::vec::Vec::new();
    // The target, as a surface, and the only colour buffer.
    out.extend_from_slice(&[
        header(CREATE_OBJECT, OBJECT_SURFACE, 5),
        SURFACE,
        TARGET,
        FORMAT_B8G8R8X8_UNORM,
        0,
        0,
    ]);
    out.extend_from_slice(&[header(SET_FRAMEBUFFER_STATE, 0, 3), 1, 0, SURFACE]);
    // A viewport covering it: scale and translate by half the side.
    out.extend_from_slice(&[
        header(SET_VIEWPORT_STATE, 0, 7),
        0,
        float::THIRTY_TWO,
        float::THIRTY_TWO,
        float::HALF,
        float::THIRTY_TWO,
        float::THIRTY_TWO,
        float::HALF,
    ]);
    // Clear to (0.1, 0.2, 0.6).
    out.extend_from_slice(&[
        header(CLEAR, 0, 8),
        CLEAR_COLOR0,
        float::POINT_ONE,
        float::POINT_TWO,
        float::POINT_SIX,
        float::ONE,
        0,
        float::ONE_DOUBLE_HIGH,
        0,
    ]);
    // Blending off, every channel written.
    out.extend_from_slice(&[header(CREATE_OBJECT, OBJECT_BLEND, 11), BLEND, 0, 0]);
    out.extend_from_slice(&[0xf << 27; 8]);
    out.extend_from_slice(&[header(BIND_OBJECT, OBJECT_BLEND, 1), BLEND]);
    // Filled, no culling, depth clipping on, pixel centres at half.
    out.extend_from_slice(&[
        header(CREATE_OBJECT, OBJECT_RASTERIZER, 9),
        RASTERIZER,
        (1 << 1) | (1 << 29),
        float::ONE,
        0,
        0,
        float::ONE,
        0,
        0,
        0,
    ]);
    out.extend_from_slice(&[header(BIND_OBJECT, OBJECT_RASTERIZER, 1), RASTERIZER]);
    // No depth or stencil test.
    out.extend_from_slice(&[header(CREATE_OBJECT, OBJECT_DSA, 5), DEPTH, 0, 0, 0, 0]);
    out.extend_from_slice(&[header(BIND_OBJECT, OBJECT_DSA, 1), DEPTH]);
    // The two shaders.
    for (handle, kind, text) in [
        (VS, SHADER_VERTEX, VERTEX_SHADER),
        (FS, SHADER_FRAGMENT, FRAGMENT_SHADER),
    ] {
        let (packed, length) = shader_words(text);
        out.extend_from_slice(&[
            header(CREATE_OBJECT, OBJECT_SHADER, 5 + packed.len() as u32),
            handle,
            kind,
            length,
            300,
            0,
        ]);
        out.extend_from_slice(&packed);
        out.extend_from_slice(&[header(BIND_SHADER, 0, 2), handle, kind]);
    }
    // Two attributes per vertex, position then colour, each four floats.
    out.extend_from_slice(&[
        header(CREATE_OBJECT, OBJECT_VERTEX_ELEMENTS, 9),
        ELEMENTS,
        0,
        0,
        0,
        FORMAT_R32G32B32A32_FLOAT,
        16,
        0,
        0,
        FORMAT_R32G32B32A32_FLOAT,
    ]);
    out.extend_from_slice(&[header(BIND_OBJECT, OBJECT_VERTEX_ELEMENTS, 1), ELEMENTS]);
    // The vertices, written straight into the buffer.
    let vertices: [u32; 24] = [
        float::MINUS_POINT_EIGHT,
        float::MINUS_POINT_EIGHT,
        float::ZERO,
        float::ONE,
        float::ONE,
        float::ZERO,
        float::ZERO,
        float::ONE,
        float::POINT_EIGHT,
        float::MINUS_POINT_EIGHT,
        float::ZERO,
        float::ONE,
        float::ZERO,
        float::ONE,
        float::ZERO,
        float::ONE,
        float::ZERO,
        float::POINT_EIGHT,
        float::ZERO,
        float::ONE,
        float::ZERO,
        float::ZERO,
        float::ONE,
        float::ONE,
    ];
    out.extend_from_slice(&[
        header(RESOURCE_INLINE_WRITE, 0, 11 + vertices.len() as u32),
        VERTICES,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        (vertices.len() * 4) as u32,
        1,
        1,
    ]);
    out.extend_from_slice(&vertices);
    out.extend_from_slice(&[header(SET_VERTEX_BUFFERS, 0, 3), 32, 0, VERTICES]);
    out.extend_from_slice(&[
        header(DRAW_VBO, 0, 12),
        0,
        3,
        PRIM_TRIANGLES,
        0,
        1,
        0,
        0,
        0,
        0,
        0,
        2,
        0,
    ]);
    out
}

/// Prove the 3D path: render a shaded triangle on the host's GPU through
/// virgl, read the pixels back, and check them against arithmetic.
///
/// The centre of the triangle is a quarter red, a quarter green and half blue
/// -- what interpolating three corner colours gives at that point -- and a
/// corner of the square is the colour it was cleared to. Both have to be right.
/// A device without the 3D feature says so and changes nothing.
///
/// Returns whether the triangle came back right.
pub fn virgl_self_test() -> bool {
    // The render device if there is one, else the display if it has 3D.
    let render = RENDER.lock().is_some();
    let chosen = if render { *RENDER.lock() } else { *GPU.lock() };
    let Some(mut gpu) = chosen else {
        kprintln!("[gpu ] 3D: unavailable: there is no virtio GPU");
        return false;
    };
    if !gpu.virgl {
        kprintln!(
            "[gpu ] 3D: unavailable: not offered by this device (QEMU needs virtio-gpu-gl-pci and an OpenGL display)"
        );
        return false;
    }
    let gate = if render { &RENDER_BUSY } else { &BUSY };
    if gate.swap(true, Ordering::Acquire) {
        return false;
    }
    // SAFETY: the queue is live, the gate is held, and every command is built
    // below with the lengths the specification gives.
    let outcome = unsafe { draw_and_check(&mut gpu) };
    let home = if render { &RENDER } else { &GPU };
    if let Some(held) = home.lock().as_mut() {
        held.seen = gpu.seen;
    }
    gate.store(false, Ordering::Release);
    match outcome {
        Ok(renderer) => {
            *VIRGL_RESULT.lock() = Some(renderer);
            true
        }
        Err(why) => {
            kprintln!("[gpu ] 3D: unavailable: {why}");
            false
        }
    }
}

/// The body of [`virgl_self_test`].
///
/// # Safety
///
/// The queue must be live and the caller must hold the gate.
unsafe fn draw_and_check(gpu: &mut Gpu) -> Result<alloc::string::String, &'static str> {
    // Which capability sets there are; the newest virgl one is asked for.
    let mut chosen = None;
    for index in 0..2u32 {
        let mut request = header(command::GET_CAPSET_INFO);
        words(&mut request, &[index, 0]);
        let mut reply = [0u8; 40];
        // SAFETY: upheld by the caller.
        if unsafe { ask(gpu, &request, &mut reply) } != Some(answer::OK_CAPSET_INFO) {
            break;
        }
        let word = |at: usize| {
            u32::from_le_bytes([reply[at], reply[at + 1], reply[at + 2], reply[at + 3]])
        };
        let (id, version, size) = (word(24), word(28), word(32));
        if (id == CAPSET_VIRGL || id == CAPSET_VIRGL2)
            && chosen.is_none_or(|(best, _, _)| id > best)
        {
            chosen = Some((id, version, size));
        }
    }
    let Some((capset, version, size)) = chosen else {
        return Err("the device offers no virgl capability set");
    };

    // The capability set carries the host renderer's name. Read for that and
    // for nothing else; it is too long for the scratch page beyond 2 KiB.
    let mut renderer = alloc::string::String::from("unnamed renderer");
    if size as usize + HEADER <= 2048 {
        let mut request = header(command::GET_CAPSET);
        words(&mut request, &[capset, version]);
        let mut reply = alloc::vec![0u8; size as usize + HEADER];
        // SAFETY: upheld by the caller.
        if unsafe { ask(gpu, &request, &mut reply) } == Some(answer::OK_CAPSET) {
            if let Some(name) = longest_text(&reply[HEADER..]) {
                renderer = name;
            }
        }
    }
    kprintln!("[gpu ] 3D: virgl capability set {capset} v{version}, {size} bytes; host renderer \"{renderer}\"");

    // SAFETY: upheld by the caller.
    if !unsafe { create_context(gpu, CONTEXT, b"nexus-kernel") } {
        return Err("the host would not create a 3D context");
    }

    // The render target, with memory behind it to read the pixels back into.
    let bytes = (SIDE * SIDE * 4) as usize;
    let order = order_for(bytes);
    let Some(target_physical) = memory::allocate_block(order) else {
        return Err("no memory for the render target");
    };
    let target_virtual = layout::phys_to_virt(target_physical);
    // SAFETY: the block was just allocated to this driver.
    unsafe { core::ptr::write_bytes(target_virtual as *mut u8, 0, 4096 << order) };

    for (resource, target, format, bind, width) in [
        (
            TARGET,
            virgl::TARGET_TEXTURE_2D,
            virgl::FORMAT_B8G8R8X8_UNORM,
            virgl::BIND_RENDER_TARGET,
            SIDE,
        ),
        (
            VERTICES,
            virgl::TARGET_BUFFER,
            virgl::FORMAT_R8_UNORM,
            virgl::BIND_VERTEX_BUFFER,
            96,
        ),
    ] {
        let height = if target == virgl::TARGET_BUFFER {
            1
        } else {
            SIDE
        };
        let mut create = header(command::RESOURCE_CREATE_3D);
        // id, target, format, bind, width, height, depth, array size, last
        // level, samples, flags, padding.
        words(
            &mut create,
            &[
                resource, target, format, bind, width, height, 1, 1, 0, 0, 0, 0,
            ],
        );
        // SAFETY: upheld by the caller.
        if !unsafe { expect_ok(gpu, &create, "creating a 3D resource") } {
            return Err("the host would not create a 3D resource");
        }
        let mut attach = header_in(command::CTX_ATTACH_RESOURCE, CONTEXT);
        words(&mut attach, &[resource, 0]);
        // SAFETY: upheld by the caller.
        if !unsafe { expect_ok(gpu, &attach, "attaching a resource to the 3D context") } {
            return Err("the host would not attach a resource to the context");
        }
    }
    let mut backing = header(command::RESOURCE_ATTACH_BACKING);
    words(&mut backing, &[TARGET, 1]);
    backing.extend_from_slice(&target_physical.to_le_bytes());
    words(&mut backing, &[bytes as u32, 0]);
    // SAFETY: upheld by the caller.
    if !unsafe { expect_ok(gpu, &backing, "attaching memory to the render target") } {
        return Err("the host would not take memory for the render target");
    }

    // The command stream, in memory of its own: it is longer than the
    // scratch page leaves room for.
    let stream = triangle_commands();
    let stream_bytes = stream.len() * 4;
    let stream_order = order_for(stream_bytes);
    let Some(stream_physical) = memory::allocate_block(stream_order) else {
        return Err("no memory for the command stream");
    };
    let stream_virtual = layout::phys_to_virt(stream_physical);
    // SAFETY: the block was just allocated, and is at least `stream_bytes`.
    unsafe {
        core::ptr::copy_nonoverlapping(
            stream.as_ptr().cast::<u8>(),
            stream_virtual as *mut u8,
            stream_bytes,
        );
    }
    let mut submit = header_in(command::SUBMIT_3D, CONTEXT);
    words(&mut submit, &[stream_bytes as u32, 0]);
    let mut reply = [0u8; 64];
    // SAFETY: upheld by the caller; the stream memory is this driver's.
    let submitted = unsafe {
        ask_with(
            gpu,
            &submit,
            Some((stream_physical, stream_bytes as u32)),
            &mut reply,
        )
    };
    // SAFETY: the device has answered, so it has finished reading the stream,
    // and nothing else holds this block.
    unsafe { memory::free_block(stream_physical, stream_order) };
    if submitted != Some(answer::OK_NODATA) {
        return Err("the host refused the command stream");
    }

    // And back: the rendered square into guest memory.
    let mut read = header_in(command::TRANSFER_FROM_HOST_3D, CONTEXT);
    words(&mut read, &[0, 0, 0, SIDE, SIDE, 1]);
    read.extend_from_slice(&0u64.to_le_bytes());
    words(&mut read, &[TARGET, 0, 0, 0]);
    // SAFETY: upheld by the caller.
    if !unsafe { expect_ok(gpu, &read, "reading the render target back") } {
        return Err("the host would not read the render target back");
    }

    let pixel = |x: u32, y: u32| -> (u32, u32, u32) {
        // SAFETY: inside the block allocated above, which is SIDE * SIDE * 4.
        let value = unsafe {
            ((target_virtual as *const u32).add((y * SIDE + x) as usize)).read_volatile()
        };
        ((value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff)
    };
    let near = |got: u32, want: u32, slack: u32| got.abs_diff(want) <= slack;
    let centre = pixel(SIDE / 2, SIDE / 2);
    let corner = pixel(1, 1);
    let drawn = near(centre.0, 64, 14) && near(centre.1, 64, 14) && near(centre.2, 128, 14);
    let cleared = near(corner.0, 26, 3) && near(corner.1, 51, 3) && near(corner.2, 153, 3);
    kprintln!(
        "[gpu ] 3D: read back centre #{:02x}{:02x}{:02x} (want ~#404080), corner #{:02x}{:02x}{:02x} (want #1a3399)",
        centre.0,
        centre.1,
        centre.2,
        corner.0,
        corner.1,
        corner.2
    );
    if !(drawn && cleared) {
        return Err("the triangle did not come back as drawn");
    }
    kprintln!("[gpu ] 3D: the host GPU drew a shaded triangle through virgl and it read back correctly ({renderer})");

    // When this device is also the display: whether what the CPU drew
    // reached its scanout resource on the host. The GPU copies a square of
    // the screen into the render target, which is read back like the
    // triangle. A render-only device has no screen, so nothing to check.
    if gpu.width > 0 && gpu.frame != 0 {
        let (x, y) = (gpu.width / 2, gpu.height / 6);
        // SAFETY: inside the framebuffer.
        let drawn = unsafe {
            ((gpu.frame as *const u32).add((y * gpu.width + x) as usize)).read_volatile()
        } & 0x00ff_ffff;
        let mut attach = header_in(command::CTX_ATTACH_RESOURCE, CONTEXT);
        words(&mut attach, &[SCREEN, 0]);
        let mut submit = header_in(command::SUBMIT_3D, CONTEXT);
        let copy = copy_region(TARGET, SCREEN, 0, 0, x, y, SIDE, SIDE);
        words(&mut submit, &[(copy.len() * 4) as u32, 0]);
        words(&mut submit, &copy);
        // SAFETY: upheld by the caller.
        let copied = unsafe {
            expect_ok(gpu, &attach, "attaching the screen to the test context")
                && expect_ok(gpu, &submit, "copying the screen into the render target")
                && expect_ok(gpu, &read, "reading the copy back")
        };
        let shown = pixel(0, 0);
        let shown = (shown.0 << 16) | (shown.1 << 8) | shown.2;
        if copied && shown == drawn {
            kprintln!(
                "[gpu ] 3D: the scanout holds what the CPU drew: #{shown:06x} at ({x},{y}), copied on the GPU"
            );
        } else {
            kprintln!(
                "[gpu ] 3D: the scanout does NOT hold what was drawn: #{shown:06x} at ({x},{y}), drawn #{drawn:06x}"
            );
        }
    }
    Ok(renderer)
}

/// Make a 3D context, named for whoever reads the host's log.
///
/// # Safety
///
/// As [`ask`].
unsafe fn create_context(gpu: &mut Gpu, id: u32, name: &[u8]) -> bool {
    let mut create = header_in(command::CTX_CREATE, id);
    words(&mut create, &[name.len() as u32, 0]);
    let mut debug_name = [0u8; 64];
    debug_name[..name.len()].copy_from_slice(name);
    create.extend_from_slice(&debug_name);
    // SAFETY: upheld by the caller.
    unsafe { expect_ok(gpu, &create, "creating a 3D context") }
}

/// `RESOURCE_COPY_REGION`: a rectangle from one texture to another, on the
/// host's GPU.
#[allow(clippy::too_many_arguments)]
fn copy_region(
    destination: u32,
    source: u32,
    to_x: u32,
    to_y: u32,
    from_x: u32,
    from_y: u32,
    width: u32,
    height: u32,
) -> [u32; 14] {
    [
        virgl::header(virgl::RESOURCE_COPY_REGION, 0, 13),
        destination,
        0,
        to_x,
        to_y,
        0,
        source,
        0,
        from_x,
        from_y,
        0,
        width,
        height,
        1,
    ]
}

/// The longest run of printable text in a capability set: the renderer's name,
/// which virgl puts there as a nul-terminated string.
fn longest_text(bytes: &[u8]) -> Option<alloc::string::String> {
    let mut best: &[u8] = &[];
    for run in bytes.split(|byte| !(0x20..0x7f).contains(byte)) {
        if run.len() > best.len() {
            best = run;
        }
    }
    // The field is 64 bytes, so a long name arrives cut short, sometimes
    // mid-word; trailing spaces are all that is tidied.
    (best.len() >= 6).then(|| {
        alloc::string::String::from_utf8_lossy(best)
            .trim_end()
            .into()
    })
}

// -- 3D for programs -----------------------------------------------------------
//
// What a program gets is what Linux's virtio-gpu driver gives one: a virgl
// context of its own, resources attached to it, and a pipe for command streams.
// The streams are passed through unread. That is safe for the same reason it is
// on Linux: the host's virglrenderer decodes every stream against the context
// it arrived in, and a context can name only the resources attached to it --
// which only this driver attaches. What the kernel does check is everything
// that touches guest memory: which pages back a resource, and which rectangle of
// them a transfer may write.

/// Context identifiers for programs start here; 1 is the self-test's.
static NEXT_CONTEXT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(2);

/// Resource identifiers on the render device; the self-test holds 2 and 3.
static NEXT_RESOURCE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(16);

/// The most resources one context may hold.
const MAX_RESOURCES: usize = 256;

/// The longest command stream one submission may carry. Mesa fills a buffer of
/// 256 KiB and then adds to it before it submits.
pub const MAX_STREAM: usize = 512 * 1024;

/// The largest side of a texture a program may ask for.
const MAX_SIDE: u32 = 8192;

/// Why a program's 3D request was not carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// There is no working virgl device.
    NoDevice,
    /// The request does not describe anything this driver allows.
    Invalid,
    /// A limit: too many resources, too long a stream, no memory to stage it.
    Limit,
    /// The host refused it, or never answered.
    Host,
}

/// One program's 3D context and what is attached to it.
///
/// Held through a handle. When the last handle goes -- closed, or the process
/// ends -- the context and every resource in it are destroyed on the host, and
/// only then are the pages that backed them let go.
pub struct Context3d {
    id: u32,
    resources: IrqSpinLock<alloc::vec::Vec<Resource3d>>,
}

/// A resource, and what is needed to check transfers against it.
struct Resource3d {
    id: u32,
    target: u32,
    width: u32,
    height: u32,
    bytes_per_pixel: u32,
    /// The pages the host reads and writes, kept alive for as long as the
    /// host may touch them.
    backing: Option<alloc::sync::Arc<crate::ipc::MemoryObject>>,
}

/// What something that went away left behind, for whoever next holds the
/// gate: a handle can be dropped while a lock is held, and the gate is not
/// something to wait for there.
enum Leftover {
    /// A context, and the resources only it had.
    Context(u32, alloc::vec::Vec<Resource3d>),
    /// A resource that was not any one context's, and the memory behind it --
    /// never looked at, only kept until the host has been told to let go.
    Resource(
        u32,
        #[expect(dead_code)] alloc::sync::Arc<crate::ipc::MemoryObject>,
    ),
}

static LEFTOVERS: IrqSpinLock<alloc::vec::Vec<Leftover>> = IrqSpinLock::new(alloc::vec::Vec::new());

/// The device programs' 3D goes to, and its gate.
fn render_device() -> Option<(&'static IrqSpinLock<Option<Gpu>>, &'static AtomicBool)> {
    if RENDER.lock().is_some() {
        return Some((&RENDER, &RENDER_BUSY));
    }
    if GPU.lock().is_some_and(|gpu| gpu.virgl) {
        return Some((&GPU, &BUSY));
    }
    None
}

/// Run `work` with the render device to itself.
///
/// `wait` says whether to yield until the gate is free or to give up at once.
/// Leftovers are cleared on the way in and on the way out, so a context dropped
/// while somebody else held the gate is torn down by the next one through.
fn with_render<R>(wait: bool, work: impl FnOnce(&mut Gpu) -> R) -> Option<R> {
    let (home, gate) = render_device()?;
    while gate.swap(true, Ordering::Acquire) {
        if !wait {
            return None;
        }
        crate::sched::yield_now();
    }
    let Some(mut gpu) = *home.lock() else {
        gate.store(false, Ordering::Release);
        return None;
    };
    clear_leftovers(&mut gpu);
    let answer = work(&mut gpu);
    clear_leftovers(&mut gpu);
    if let Some(held) = home.lock().as_mut() {
        held.seen = gpu.seen;
    }
    gate.store(false, Ordering::Release);
    Some(answer)
}

fn clear_leftovers(gpu: &mut Gpu) {
    loop {
        let next = LEFTOVERS.lock().pop();
        let Some(leftover) = next else {
            return;
        };
        match &leftover {
            Leftover::Context(context, resources) => {
                for resource in resources {
                    // SAFETY: the caller holds the gate for this device.
                    unsafe { destroy_resource(gpu, *context, resource) };
                }
                let destroy = header_in(command::CTX_DESTROY, *context);
                // SAFETY: as above.
                if unsafe { expect_ok(gpu, &destroy, "destroying a program's 3D context") } {
                    kprintln!(
                        "[gpu ] destroyed 3D context {context} and the {} resource(s) in it",
                        resources.len()
                    );
                }
            }
            Leftover::Resource(id, _) => {
                // SAFETY: as above.
                unsafe { release_resource(gpu, *id, true) };
            }
        }
        // The backing pages go here, after the host has let go of them.
        drop(leftover);
    }
}

/// Take a resource off its context and out of the host.
///
/// # Safety
///
/// The caller must hold the device's gate.
unsafe fn destroy_resource(gpu: &mut Gpu, context: u32, resource: &Resource3d) {
    let mut detach = header_in(command::CTX_DETACH_RESOURCE, context);
    words(&mut detach, &[resource.id, 0]);
    // SAFETY: upheld by the caller.
    unsafe { expect_ok(gpu, &detach, "detaching a resource from a 3D context") };
    // SAFETY: upheld by the caller.
    unsafe { release_resource(gpu, resource.id, resource.backing.is_some()) };
}

/// Take a resource that is on no context out of the host, and its memory back
/// first if it has any.
///
/// # Safety
///
/// The caller must hold the device's gate.
unsafe fn release_resource(gpu: &mut Gpu, resource: u32, backed: bool) {
    if backed {
        let mut detach = header(command::RESOURCE_DETACH_BACKING);
        words(&mut detach, &[resource, 0]);
        // SAFETY: upheld by the caller.
        unsafe { expect_ok(gpu, &detach, "taking a resource's memory back") };
    }
    let mut unref = header(command::RESOURCE_UNREF);
    words(&mut unref, &[resource, 0]);
    // SAFETY: upheld by the caller.
    unsafe { expect_ok(gpu, &unref, "releasing a 3D resource") };
}

/// Bytes per pixel of the formats a program may create, or `None` for the
/// rest. A short list on purpose: each entry is a size this driver trusts
/// when it works out how much memory a transfer may write.
fn bytes_per_pixel(format: u32) -> Option<u32> {
    match format {
        // B8G8R8A8, B8G8R8X8, Z32_FLOAT, the three 24-bit depth formats
        // (Z24_UNORM_S8_UINT, S8_UINT_Z24_UNORM, Z24X8_UNORM), R32_FLOAT,
        // R8G8B8A8.
        1 | 2 | 18 | 19 | 20 | 21 | 28 | 67 => Some(4),
        // Z16_UNORM.
        16 => Some(2),
        // R32G32B32A32_FLOAT.
        31 => Some(16),
        // R8_UNORM, which is what a buffer is.
        64 => Some(1),
        _ => None,
    }
}

/// Bind flags a program may ask for: depth/stencil, render target, sampler
/// view, vertex, index and constant buffer.
const ALLOWED_BINDS: u32 = (1 << 0) | (1 << 1) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

impl Context3d {
    /// Make a context for a program, named after it on the host.
    pub fn open(name: &str) -> Result<alloc::sync::Arc<Self>, Refusal> {
        if renderer().is_none() {
            return Err(Refusal::NoDevice);
        }
        let id = NEXT_CONTEXT.fetch_add(1, Ordering::Relaxed);
        let bytes = name.as_bytes();
        let bytes = &bytes[..bytes.len().min(63)];
        // SAFETY: `with_render` holds the gate.
        let made = with_render(true, |gpu| unsafe { create_context(gpu, id, bytes) })
            .ok_or(Refusal::NoDevice)?;
        if !made {
            return Err(Refusal::Host);
        }
        Ok(alloc::sync::Arc::new(Self {
            id,
            resources: IrqSpinLock::new(alloc::vec::Vec::new()),
        }))
    }

    /// Create a resource in this context, optionally backed by `backing`, and
    /// return the identifier a command stream names it by.
    ///
    /// Only 2D textures and buffers, with one level, one layer and one sample:
    /// enough to draw with, and every size below can be checked.
    pub fn create(
        &self,
        target: u32,
        format: u32,
        bind: u32,
        width: u32,
        height: u32,
        backing: Option<alloc::sync::Arc<crate::ipc::MemoryObject>>,
    ) -> Result<u32, Refusal> {
        let bytes_per_pixel = bytes_per_pixel(format).ok_or(Refusal::Invalid)?;
        if bind & !ALLOWED_BINDS != 0 || width == 0 || height == 0 {
            return Err(Refusal::Invalid);
        }
        match target {
            virgl::TARGET_BUFFER => {
                if format != virgl::FORMAT_R8_UNORM
                    || height != 1
                    || width as usize > crate::ipc::MAX_MEMORY_OBJECT
                {
                    return Err(Refusal::Invalid);
                }
            }
            virgl::TARGET_TEXTURE_2D => {
                if width > MAX_SIDE || height > MAX_SIDE {
                    return Err(Refusal::Invalid);
                }
            }
            _ => return Err(Refusal::Invalid),
        }
        let needed = u64::from(width) * u64::from(height) * u64::from(bytes_per_pixel);
        if let Some(memory) = &backing {
            if (memory.size() as u64) < needed {
                return Err(Refusal::Invalid);
            }
        }
        if self.resources.lock().len() >= MAX_RESOURCES {
            return Err(Refusal::Limit);
        }

        let id = NEXT_RESOURCE.fetch_add(1, Ordering::Relaxed);
        let context = self.id;
        let resource = Resource3d {
            id,
            target,
            width,
            height,
            bytes_per_pixel,
            backing,
        };
        let outcome = with_render(true, |gpu| {
            let mut create = header(command::RESOURCE_CREATE_3D);
            words(
                &mut create,
                &[id, target, format, bind, width, height, 1, 1, 0, 0, 0, 0],
            );
            // SAFETY: `with_render` holds the gate.
            if !unsafe { expect_ok(gpu, &create, "creating a program's 3D resource") } {
                return Err(Refusal::Host);
            }
            let mut attach = header_in(command::CTX_ATTACH_RESOURCE, context);
            words(&mut attach, &[id, 0]);
            // SAFETY: as above.
            let attached = unsafe { expect_ok(gpu, &attach, "attaching a program's resource") };
            let backed = match &resource.backing {
                // SAFETY: as above, and the object outlives the resource.
                Some(memory) if attached => unsafe { attach_memory(gpu, id, memory, needed) },
                _ => attached,
            };
            if !backed {
                let mut unref = header(command::RESOURCE_UNREF);
                words(&mut unref, &[id, 0]);
                // SAFETY: as above.
                unsafe { expect_ok(gpu, &unref, "releasing a resource that failed") };
                return Err(Refusal::Host);
            }
            Ok(())
        })
        .ok_or(Refusal::NoDevice)?;
        outcome?;
        self.resources.lock().push(resource);
        Ok(id)
    }

    /// Run a command stream in this context.
    ///
    /// Returns when the host has taken all of it, which is not when the host's
    /// GPU has finished with it: see [`Self::settle`].
    pub fn submit(&self, stream: &[u8]) -> Result<(), Refusal> {
        self.send(stream, None)
    }

    /// Wait until the host's GPU has done everything sent to it so far.
    ///
    /// A read of what was drawn waits for that by itself. What a *query* counted
    /// does not: the host looks for the answers when a fence has passed, and
    /// writes them to the program's memory then.
    pub fn settle(&self) -> Result<(), Refusal> {
        /// Numbered from one in the order they are sent, because the host
        /// answers every one up to the number that has passed.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        /// `VIRGL_CCMD_NOP`, with nothing after it.
        const NOTHING: [u8; 4] = [0; 4];
        self.send(&NOTHING, Some(&NEXT))
    }

    fn send(&self, stream: &[u8], fences: Option<&AtomicU64>) -> Result<(), Refusal> {
        if stream.is_empty() || stream.len() > MAX_STREAM || !stream.len().is_multiple_of(4) {
            return Err(Refusal::Invalid);
        }
        let order = order_for(stream.len());
        let physical = memory::allocate_block(order).ok_or(Refusal::Limit)?;
        // SAFETY: the block was just allocated and is at least this long.
        unsafe {
            core::ptr::copy_nonoverlapping(
                stream.as_ptr(),
                layout::phys_to_virt(physical) as *mut u8,
                stream.len(),
            );
        }
        let context = self.id;
        let answered = with_render(true, |gpu| {
            let mut submit = header_in(command::SUBMIT_3D, context);
            words(&mut submit, &[stream.len() as u32, 0]);
            // Numbered with the gate held, so that they are sent in order.
            if let Some(fences) = fences {
                /// `VIRTIO_GPU_FLAG_FENCE`: answer when it is *done*.
                const FENCE: u32 = 1;
                let number = fences.fetch_add(1, Ordering::Relaxed);
                submit[4..8].copy_from_slice(&FENCE.to_le_bytes());
                submit[8..16].copy_from_slice(&number.to_le_bytes());
            }
            let mut reply = [0u8; 64];
            // SAFETY: the gate is held and the stream memory is this driver's.
            unsafe {
                ask_with(
                    gpu,
                    &submit,
                    Some((physical, stream.len() as u32)),
                    &mut reply,
                )
            }
        });
        // SAFETY: the device has answered, or there was no device to read it.
        unsafe { memory::free_block(physical, order) };
        match answered {
            None => Err(Refusal::NoDevice),
            Some(Some(answer::OK_NODATA)) => Ok(()),
            Some(_) => Err(Refusal::Host),
        }
    }

    /// Copy a rectangle between a resource and the memory behind it: from the
    /// host when `to_host` is false, which is how rendered pixels arrive.
    pub fn transfer(
        &self,
        resource: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        to_host: bool,
    ) -> Result<(), Refusal> {
        let context = self.id;
        with_render(true, |gpu| {
            // Looked up under the gate, so a resource freed by another thread
            // of the same program cannot go between the check and the copy.
            let (offset, stride, id) = {
                let resources = self.resources.lock();
                let found = resources
                    .iter()
                    .find(|candidate| candidate.id == resource)
                    .ok_or(Refusal::Invalid)?;
                if found.backing.is_none()
                    || width == 0
                    || height == 0
                    || x.checked_add(width).is_none_or(|end| end > found.width)
                    || y.checked_add(height).is_none_or(|end| end > found.height)
                {
                    return Err(Refusal::Invalid);
                }
                let stride = found.width * found.bytes_per_pixel;
                let offset = u64::from(y) * u64::from(stride)
                    + u64::from(x) * u64::from(found.bytes_per_pixel);
                let stride = if found.target == virgl::TARGET_BUFFER {
                    0
                } else {
                    stride
                };
                (offset, stride, found.id)
            };
            let kind = if to_host {
                command::TRANSFER_TO_HOST_3D
            } else {
                command::TRANSFER_FROM_HOST_3D
            };
            let mut transfer = header_in(kind, context);
            words(&mut transfer, &[x, y, 0, width, height, 1]);
            transfer.extend_from_slice(&offset.to_le_bytes());
            words(&mut transfer, &[id, 0, stride, 0]);
            // SAFETY: the gate is held, and the rectangle was checked to lie
            // inside memory the resource owns.
            if unsafe { expect_ok(gpu, &transfer, "a program's 3D transfer") } {
                Ok(())
            } else {
                Err(Refusal::Host)
            }
        })
        .ok_or(Refusal::NoDevice)?
    }

    /// Destroy one resource.
    pub fn free(&self, resource: u32) -> Result<(), Refusal> {
        let context = self.id;
        with_render(true, |gpu| {
            let taken = {
                let mut resources = self.resources.lock();
                let at = resources
                    .iter()
                    .position(|candidate| candidate.id == resource)
                    .ok_or(Refusal::Invalid)?;
                resources.swap_remove(at)
            };
            // SAFETY: the gate is held.
            unsafe { destroy_resource(gpu, context, &taken) };
            Ok(())
        })
        .ok_or(Refusal::NoDevice)?
    }
}

impl Drop for Context3d {
    fn drop(&mut self) {
        let resources = core::mem::take(&mut *self.resources.lock());
        LEFTOVERS.lock().push(Leftover::Context(self.id, resources));
        // Torn down now if the device is free, and by the next caller if not.
        with_render(false, |_| ());
    }
}

/// Everything the host is told about a resource when it is made.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub layers: u32,
    pub last_level: u32,
    pub samples: u32,
    pub flags: u32,
}

/// A piece of a resource: of one level of it, in three dimensions.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub level: u32,
}

/// A resource that belongs to no one context: any number may draw to it and
/// read from it, and it lasts until the last holder lets go.
///
/// Unlike [`Context3d::create`], the shape is not looked at here. It is Mesa's
/// to choose, from more formats and layouts than this driver knows the sizes
/// of, and nothing on this side depends on it: the host checks every shape
/// against what its GPU can do, and every transfer against the list of pages it
/// was given -- which is this resource's memory and nothing else. A program
/// that asks for nonsense gets an error, a copy that did not happen (QEMU does
/// not pass on that its renderer refused one), or its own memory scribbled on.
pub struct Shared3d {
    id: u32,
    memory: alloc::sync::Arc<crate::ipc::MemoryObject>,
}

impl Shared3d {
    /// Make one, with `memory` behind all of it.
    pub fn create(
        shape: &Shape,
        memory: alloc::sync::Arc<crate::ipc::MemoryObject>,
    ) -> Result<alloc::sync::Arc<Self>, Refusal> {
        let id = NEXT_RESOURCE.fetch_add(1, Ordering::Relaxed);
        let made = with_render(true, |gpu| {
            let mut create = header(command::RESOURCE_CREATE_3D);
            words(
                &mut create,
                &[
                    id,
                    shape.target,
                    shape.format,
                    shape.bind,
                    shape.width,
                    shape.height,
                    shape.depth,
                    shape.layers,
                    shape.last_level,
                    shape.samples,
                    shape.flags,
                    0,
                ],
            );
            // SAFETY: `with_render` holds the gate.
            if !unsafe { expect_ok(gpu, &create, "creating a shared 3D resource") } {
                return false;
            }
            // SAFETY: as above, and the memory is kept for as long as the
            // resource is.
            if unsafe { attach_memory(gpu, id, &memory, memory.size() as u64) } {
                return true;
            }
            // SAFETY: as above.
            unsafe { release_resource(gpu, id, false) };
            false
        })
        .ok_or(Refusal::NoDevice)?;
        if made {
            Ok(alloc::sync::Arc::new(Self { id, memory }))
        } else {
            Err(Refusal::Host)
        }
    }

    /// The number command streams name it by.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The memory behind it.
    #[must_use]
    pub fn memory(&self) -> &alloc::sync::Arc<crate::ipc::MemoryObject> {
        &self.memory
    }
}

impl Drop for Shared3d {
    fn drop(&mut self) {
        LEFTOVERS.lock().push(Leftover::Resource(
            self.id,
            alloc::sync::Arc::clone(&self.memory),
        ));
        with_render(false, |_| ());
    }
}

impl Context3d {
    /// Let this context's command streams name `resource`, or stop letting it.
    pub fn attach(&self, resource: &Shared3d, on: bool) -> Result<(), Refusal> {
        let kind = if on {
            command::CTX_ATTACH_RESOURCE
        } else {
            command::CTX_DETACH_RESOURCE
        };
        let mut request = header_in(kind, self.id);
        words(&mut request, &[resource.id, 0]);
        // SAFETY: `with_render` holds the gate.
        let done = with_render(true, |gpu| unsafe {
            expect_ok(gpu, &request, "a context's use of a shared resource")
        })
        .ok_or(Refusal::NoDevice)?;
        if done {
            Ok(())
        } else {
            Err(Refusal::Host)
        }
    }

    /// Copy `piece` of a shared resource to the host or from it, `offset` bytes
    /// into the memory behind it.
    pub fn transfer_shared(
        &self,
        resource: &Shared3d,
        piece: &Piece,
        offset: u64,
        to_host: bool,
    ) -> Result<(), Refusal> {
        let kind = if to_host {
            command::TRANSFER_TO_HOST_3D
        } else {
            command::TRANSFER_FROM_HOST_3D
        };
        let mut transfer = header_in(kind, self.id);
        words(
            &mut transfer,
            &[
                piece.x,
                piece.y,
                piece.z,
                piece.width,
                piece.height,
                piece.depth,
            ],
        );
        transfer.extend_from_slice(&offset.to_le_bytes());
        // The strides are zero: rows and layers follow one another.
        words(&mut transfer, &[resource.id, piece.level, 0, 0]);
        // SAFETY: `with_render` holds the gate, and the host keeps every copy
        // inside the pages it was given for this resource.
        let done = with_render(true, |gpu| unsafe {
            expect_ok(gpu, &transfer, "a transfer of a shared resource")
        })
        .ok_or(Refusal::NoDevice)?;
        if done {
            Ok(())
        } else {
            Err(Refusal::Host)
        }
    }
}

/// One of the host's descriptions of what its renderer can do, as bytes for
/// whoever writes command streams. `None` if there is no such set or version.
#[must_use]
pub fn capability_set(set: u32, version: u32) -> Option<alloc::vec::Vec<u8>> {
    with_render(true, |gpu| {
        for index in 0..4u32 {
            let mut request = header(command::GET_CAPSET_INFO);
            words(&mut request, &[index, 0]);
            let mut reply = [0u8; 40];
            // SAFETY: `with_render` holds the gate.
            if unsafe { ask(gpu, &request, &mut reply) } != Some(answer::OK_CAPSET_INFO) {
                return None;
            }
            let word = |at: usize| {
                u32::from_le_bytes([reply[at], reply[at + 1], reply[at + 2], reply[at + 3]])
            };
            let (id, newest, size) = (word(24), word(28), word(32) as usize);
            if id != set {
                continue;
            }
            if version > newest || size == 0 || size + HEADER > 2048 {
                return None;
            }
            let mut request = header(command::GET_CAPSET);
            words(&mut request, &[set, version]);
            let mut reply = alloc::vec![0u8; size + HEADER];
            // SAFETY: as above.
            if unsafe { ask(gpu, &request, &mut reply) } != Some(answer::OK_CAPSET) {
                return None;
            }
            return Some(reply.split_off(HEADER));
        }
        None
    })?
}

/// Give the host the pages of `memory` as a resource's backing, `needed` bytes
/// of them, as a list of runs of contiguous frames.
///
/// The list goes in a block of its own after the request: a surface of a few
/// megabytes is hundreds of runs, far past what the scratch page holds.
///
/// # Safety
///
/// The caller must hold the gate, and `memory` must outlive the resource.
unsafe fn attach_memory(
    gpu: &mut Gpu,
    resource: u32,
    memory: &crate::ipc::MemoryObject,
    needed: u64,
) -> bool {
    let mut runs: alloc::vec::Vec<(u64, u64)> = alloc::vec::Vec::new();
    let mut left = needed;
    let mut index = 0;
    while left > 0 {
        let Some(frame) = memory.frame(index) else {
            return false;
        };
        let length = left.min(4096);
        match runs.last_mut() {
            Some((start, run)) if *start + *run == frame => *run += length,
            _ => runs.push((frame, length)),
        }
        left -= length;
        index += 1;
    }
    let bytes = runs.len() * 16;
    let order = order_for(bytes);
    let Some(physical) = memory::allocate_block(order) else {
        return false;
    };
    let list = layout::phys_to_virt(physical) as *mut u8;
    for (number, (start, length)) in runs.iter().enumerate() {
        let mut entry = [0u8; 16];
        entry[0..8].copy_from_slice(&start.to_le_bytes());
        entry[8..12].copy_from_slice(&(*length as u32).to_le_bytes());
        // SAFETY: the block holds `bytes`, and this entry is inside it.
        unsafe { core::ptr::copy_nonoverlapping(entry.as_ptr(), list.add(number * 16), 16) };
    }
    let mut attach = header(command::RESOURCE_ATTACH_BACKING);
    words(&mut attach, &[resource, runs.len() as u32]);
    let mut reply = [0u8; 64];
    // SAFETY: upheld by the caller; the list is this driver's memory.
    let got = unsafe { ask_with(gpu, &attach, Some((physical, bytes as u32)), &mut reply) };
    // SAFETY: the device has answered, so it has read the list.
    unsafe { memory::free_block(physical, order) };
    if got == Some(answer::OK_NODATA) {
        true
    } else {
        kprintln!(
            "[gpu ] the GPU answered {got:?} to a program's backing of {} runs",
            runs.len()
        );
        false
    }
}
