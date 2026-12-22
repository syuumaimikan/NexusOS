//! Devices a Linux program opens by name.
//!
//! On Linux a device is a file: a program opens `/dev/null` or a sound card the
//! same way it opens a document, and what comes back is read, written, polled,
//! mapped and asked things with `ioctl` like any other descriptor. This is the
//! one place all of that arrives. A device is a type implementing [`Device`], a
//! [`Driver`] that says which names lead to it, and one line in [`DRIVERS`];
//! nothing in the file, poll, memory or `ioctl` code has to hear about it.
//!
//! A driver is asked for its names every time rather than registering them once,
//! because a device can arrive after the machine has started and leave before it
//! stops.
//!
//! What is here does not include the disk. `/dev` itself is an ordinary
//! directory of the Linux root, and names in it that no driver answers for are
//! ordinary files there. Folders *below* it that a driver puts devices in --
//! `/dev/dri`, `/dev/snd` -- exist because the devices do, and are listed from
//! the drivers' answers.

use super::linux::error;
use super::linux_files::Metadata;
use crate::ipc::{MemoryObject, Object, Rights};
use crate::process::{Personality, Process};
use crate::waitset::WaitSet;
use alloc::{
    boxed::Box,
    string::{String, ToString},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const EEXIST: u64 = (-17i64) as u64;
const ENODEV: u64 = (-19i64) as u64;
const ENOTDIR: u64 = (-20i64) as u64;
const EISDIR: u64 = (-21i64) as u64;
const ENOSPC: u64 = (-28i64) as u64;
const ESPIPE: u64 = (-29i64) as u64;

/// Most bytes one `read` or `write` of a device moves. Short transfers are
/// something every caller has to handle, and this is what bounds the copy the
/// kernel keeps of them.
const MAX_TRANSFER: u64 = 64 * 1024;

/// Every driver there is. **Adding a device to Linux programs is adding a line
/// here.**
static DRIVERS: &[&dyn Driver] = &[&Plain, &super::linux_drm::RenderNode];

/// The numbers a program recognises a device by, and who may use it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Identity {
    pub major: u32,
    pub minor: u32,
    /// Permission bits only; that it is a character device is added here.
    pub mode: u32,
}

impl Identity {
    /// Linux's `dev_t`, as `stat` reports it.
    fn number(self) -> u64 {
        let (major, minor) = (u64::from(self.major), u64::from(self.minor));
        (minor & 0xFF) | ((major & 0xFFF) << 8) | ((minor & !0xFF) << 12) | ((major & !0xFFF) << 32)
    }

    fn metadata(self) -> Metadata {
        Metadata {
            device: 3,
            rdevice: self.number(),
            // Unique within the device numbers above, which is all an inode
            // number has to be.
            inode: (1 << 32) | self.number(),
            mode: 0o020000 | self.mode,
            links: 1,
            size: 0,
            blocks: 0,
        }
    }
}

/// A name a driver answers for.
pub(crate) struct Name {
    /// The whole path, `/dev/dri/renderD128`.
    pub path: String,
    pub identity: Identity,
}

/// What a program asked to do with a device when it opened it.
#[derive(Clone, Copy)]
pub(crate) struct Access {
    pub reading: bool,
    pub writing: bool,
}

/// Somebody who knows some devices.
pub(crate) trait Driver: Sync {
    /// The names it answers for *now*.
    fn names(&self) -> Vec<Name>;

    /// Open one of them. The error is Linux's, as every error here is.
    fn open(&self, path: &str, access: Access) -> Result<Box<dyn Device>, u64>;
}

/// An open device. Dropped when the last descriptor for it is closed.
///
/// Every method has the answer Linux gives for a device that does not do that.
pub(crate) trait Device: Send + Sync {
    /// Take what there is, waiting for something if there is nothing and the
    /// descriptor may wait. A device that waits must stop, with `EINTR`, when
    /// [`crate::sched::cancelled`] says so.
    fn read(&self, _out: &mut [u8], _nonblocking: bool) -> Result<usize, u64> {
        Err(error::EINVAL)
    }

    fn write(&self, _bytes: &[u8], _nonblocking: bool) -> Result<usize, u64> {
        Err(error::EINVAL)
    }

    fn ioctl(&self, _call: &Call<'_>) -> Result<u64, u64> {
        Err(error::ENOTTY)
    }

    /// The memory a mapping at `offset` shows, and where in it that is.
    fn map(&self, _offset: u64, _length: u64) -> Result<(Arc<MemoryObject>, u64), u64> {
        Err(ENODEV)
    }

    /// Whether a read, and a write, would return without waiting.
    fn ready(&self) -> (bool, bool) {
        (true, true)
    }

    /// Tell `set` when [`Device::ready`] may have changed. A device that is
    /// always ready has nothing to say.
    fn watch(&self, _set: Weak<WaitSet>) {}

    /// Itself, for a driver handed a descriptor that may be one of its own.
    fn any(&self) -> Option<&dyn core::any::Any> {
        None
    }
}

/// One `ioctl`, and the memory of the program that made it.
pub(crate) struct Call<'a> {
    process: &'a Process,
    /// The low thirty-two bits, which is all of a request there is.
    pub request: u32,
    pub argument: u64,
}

impl Call<'_> {
    /// Whether the caller is an i386 program. The numbers are the same for both
    /// and a structure with a pointer or a `long` in it is not.
    pub fn thirty_two_bit(&self) -> bool {
        self.process.personality == Personality::Linux32
    }

    /// What kind of `ioctl` this is: `_IOC_TYPE` and `_IOC_NR`.
    pub fn kind(&self) -> (u8, u8) {
        ((self.request >> 8) as u8, self.request as u8)
    }

    /// How large the caller says its structure is: `_IOC_SIZE`.
    pub fn size(&self) -> usize {
        (self.request >> 16) as usize & 0x3FFF
    }

    /// `length` bytes of the program's memory at `address`.
    pub fn take(&self, address: u64, length: usize, limit: usize) -> Result<Vec<u8>, u64> {
        if length == 0 {
            return Ok(Vec::new());
        }
        let (from, length) = crate::arch::syscall::user_range_for(
            self.process,
            address,
            length as u64,
            limit as u64,
            false,
        )
        .ok_or(error::EFAULT)?;
        let mut bytes = alloc::vec![0u8; length];
        // SAFETY: the range was just checked to be mapped for this process,
        // which is the one running.
        unsafe { core::ptr::copy_nonoverlapping(from as *const u8, bytes.as_mut_ptr(), length) };
        Ok(bytes)
    }

    /// Write `bytes` into the program's memory at `address`.
    pub fn give(&self, address: u64, bytes: &[u8]) -> Result<(), u64> {
        if bytes.is_empty() {
            return Ok(());
        }
        let length = bytes.len() as u64;
        let (to, length) =
            crate::arch::syscall::user_range_for(self.process, address, length, length, true)
                .ok_or(error::EFAULT)?;
        // SAFETY: as above, and checked to be writable.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, length) };
        Ok(())
    }

    /// The structure `argument` points at, `N` bytes of it. A caller built
    /// against an older header passes a shorter one; what it left out is zero.
    pub fn structure<const N: usize>(&self) -> Result<[u8; N], u64> {
        let given = self.size().min(N);
        let mut whole = [0u8; N];
        whole[..given].copy_from_slice(&self.take(self.argument, given, N)?);
        Ok(whole)
    }

    /// Give that structure back, no longer than the caller's is.
    pub fn answer(&self, bytes: &[u8]) -> Result<(), u64> {
        self.give(self.argument, &bytes[..bytes.len().min(self.size())])
    }
}

/// What a descriptor for a device, or for a folder of them, leads to.
pub struct Open {
    what: What,
    nonblocking: AtomicBool,
}

enum What {
    Device {
        device: Box<dyn Device>,
        identity: Identity,
    },
    Folder {
        path: String,
        entries: Vec<Entry>,
        /// The next one `getdents64` returns.
        at: AtomicUsize,
    },
}

/// Something in a folder of devices.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    pub folder: bool,
    pub inode: u64,
}

impl Open {
    pub(super) fn nonblocking(&self) -> bool {
        self.nonblocking.load(Ordering::Relaxed)
    }

    pub(super) fn set_nonblocking(&self, on: bool) {
        self.nonblocking.store(on, Ordering::Relaxed);
    }

    pub(super) fn metadata(&self) -> Metadata {
        match &self.what {
            What::Device { identity, .. } => identity.metadata(),
            What::Folder { path, entries, .. } => folder_metadata(path, entries),
        }
    }

    /// Whether a read, and a write, would return without waiting.
    pub fn ready(&self) -> (bool, bool) {
        match &self.what {
            What::Device { device, .. } => device.ready(),
            What::Folder { .. } => (true, false),
        }
    }

    pub fn watch(&self, set: Weak<WaitSet>) {
        if let What::Device { device, .. } = &self.what {
            device.watch(set);
        }
    }

    pub(super) fn map(&self, offset: u64, length: u64) -> Result<(Arc<MemoryObject>, u64), u64> {
        match &self.what {
            What::Device { device, .. } => device.map(offset, length),
            What::Folder { .. } => Err(ENODEV),
        }
    }

    pub(super) fn ioctl(&self, process: &Process, request: u64, argument: u64) -> Result<u64, u64> {
        match &self.what {
            What::Device { device, .. } => device.ioctl(&Call {
                process,
                request: request as u32,
                argument,
            }),
            What::Folder { .. } => Err(error::ENOTTY),
        }
    }

    /// `lseek`. A folder can be read again from the start, or from an entry it
    /// was told about; a device has no positions.
    pub(super) fn seek(&self, offset: u64, whence: u64) -> u64 {
        const SET: u64 = 0;
        match &self.what {
            What::Folder { at, entries, .. } if whence == SET => {
                let Ok(to) = usize::try_from(offset) else {
                    return error::EINVAL;
                };
                at.store(to.min(entries.len()), Ordering::Relaxed);
                offset
            }
            What::Folder { .. } => error::EINVAL,
            What::Device { .. } => ESPIPE,
        }
    }

    /// The entries `getdents64` has not returned yet, and where they start.
    /// `None` for something that is not a folder.
    pub(super) fn remaining(&self) -> Option<(&[Entry], &AtomicUsize)> {
        match &self.what {
            What::Folder { entries, at, .. } => {
                let start = at.load(Ordering::Relaxed).min(entries.len());
                Some((&entries[start..], at))
            }
            What::Device { .. } => None,
        }
    }
}

/// A new descriptor for the calling program, of a device that has no name.
pub(super) fn hand_out(
    device: Box<dyn Device>,
    identity: Identity,
    writable: bool,
    close_on_exec: bool,
) -> Result<u64, u64> {
    let process = crate::sched::current_process().ok_or(error::EBADF)?;
    let mut rights = Rights::READ | Rights::CLOSE | Rights::TRANSFER;
    if writable {
        rights = rights | Rights::WRITE;
    }
    let descriptor = u64::from(process.handles.insert(
        Object::Device(Arc::new(Open {
            what: What::Device { device, identity },
            nonblocking: AtomicBool::new(false),
        })),
        rights,
    ));
    super::linux_more::remember_cloexec(process.id.0, descriptor, close_on_exec);
    Ok(descriptor)
}

/// Do something with the device behind a descriptor of the calling program, if
/// it is one of type `T`.
pub(super) fn with_device<T: 'static, R>(descriptor: u64, work: impl FnOnce(&T) -> R) -> Option<R> {
    let (_, open) = opened(descriptor, Rights::NONE).ok()?;
    match &open.what {
        What::Device { device, .. } => device.any()?.downcast_ref::<T>().map(work),
        What::Folder { .. } => None,
    }
}

/// The driver that answers for `path`, and what it said about it.
fn find(path: &str) -> Option<(&'static dyn Driver, Identity)> {
    DRIVERS.iter().find_map(|driver| {
        driver
            .names()
            .into_iter()
            .find(|name| name.path == path)
            .map(|name| (*driver, name.identity))
    })
}

/// What is directly inside `path`, if drivers put anything there.
fn folder(path: &str) -> Option<Vec<Entry>> {
    let path = path.strip_suffix('/').unwrap_or(path);
    // `/dev` is the disk's. See the top of the file.
    if !path.starts_with("/dev/") {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::new();
    for name in DRIVERS.iter().flat_map(|driver| driver.names()) {
        let Some(below) = name
            .path
            .strip_prefix(path)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            continue;
        };
        let (first, folder) = match below.split_once('/') {
            Some((first, _)) => (first, true),
            None => (below, false),
        };
        let entry = Entry {
            name: first.to_string(),
            folder,
            inode: if folder {
                folder_inode(&alloc::format!("{path}/{first}"))
            } else {
                name.identity.metadata().inode
            },
        };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    (!entries.is_empty()).then_some(entries)
}

/// A number that is the same every time for one folder and is no device's.
fn folder_inode(path: &str) -> u64 {
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    (2 << 32) | (hash >> 32)
}

fn folder_metadata(path: &str, entries: &[Entry]) -> Metadata {
    Metadata {
        device: 3,
        rdevice: 0,
        inode: folder_inode(path.strip_suffix('/').unwrap_or(path)),
        mode: 0o040755,
        links: 2 + entries.iter().filter(|entry| entry.folder).count() as u64,
        size: 0,
        blocks: 0,
    }
}

/// Whether anything here answers for `path`.
pub(super) fn known(path: &str) -> bool {
    path.starts_with("/dev/") && (find(path).is_some() || folder(path).is_some())
}

/// What `stat` says about `path`, if it is one of these.
pub(super) fn metadata(path: &str) -> Option<Metadata> {
    if !path.starts_with("/dev/") {
        return None;
    }
    find(path)
        .map(|(_, identity)| identity.metadata())
        .or_else(|| folder(path).map(|entries| folder_metadata(path, &entries)))
}

/// Open `path`. `None` when it is nothing to do with devices.
pub(super) fn open(path: &str, flags: u64) -> Option<u64> {
    const CREAT_EXCL: u64 = 0o100 | 0o200;
    const DIRECTORY: u64 = 0o200000;
    const NONBLOCK: u64 = 0o4000;
    const CLOEXEC: u64 = 0o2000000;

    if !path.starts_with("/dev/") {
        return None;
    }
    let access = Access {
        reading: flags & 3 != 1,
        writing: flags & 3 != 0,
    };
    let what = if let Some((driver, identity)) = find(path) {
        if flags & CREAT_EXCL == CREAT_EXCL {
            return Some(EEXIST);
        }
        if flags & DIRECTORY != 0 {
            return Some(ENOTDIR);
        }
        match driver.open(path, access) {
            Ok(device) => What::Device { device, identity },
            Err(reason) => return Some(reason),
        }
    } else {
        let entries = folder(path)?;
        if access.writing {
            return Some(EISDIR);
        }
        What::Folder {
            path: path.to_string(),
            entries,
            at: AtomicUsize::new(0),
        }
    };
    let Some(process) = crate::sched::current_process() else {
        return Some(error::EBADF);
    };
    let mut rights = Rights::CLOSE | Rights::TRANSFER;
    if access.reading {
        rights = rights | Rights::READ;
    }
    if access.writing {
        rights = rights | Rights::WRITE;
    }
    let descriptor = u64::from(process.handles.insert(
        Object::Device(Arc::new(Open {
            what,
            nonblocking: AtomicBool::new(flags & NONBLOCK != 0),
        })),
        rights,
    ));
    super::linux_more::remember_cloexec(process.id.0, descriptor, flags & CLOEXEC != 0);
    Some(descriptor)
}

/// The device behind a descriptor, if the descriptor may be used that way.
fn opened(descriptor: u64, needed: Rights) -> Result<(Arc<Process>, Arc<Open>), u64> {
    let process = crate::sched::current_process().ok_or(error::EBADF)?;
    let id = u32::try_from(descriptor).map_err(|_| error::EBADF)?;
    match process.handles.object(id, needed) {
        Ok(Object::Device(open)) => Ok((process, open)),
        _ => Err(error::EBADF),
    }
}

/// `read`.
pub(super) fn read(descriptor: u64, buffer: u64, count: u64) -> u64 {
    let (process, open) = match opened(descriptor, Rights::READ) {
        Ok(found) => found,
        Err(reason) => return reason,
    };
    let What::Device { device, .. } = &open.what else {
        return EISDIR;
    };
    let count = count.min(MAX_TRANSFER);
    if count == 0 {
        return 0;
    }
    let Some((to, length)) =
        crate::arch::syscall::user_range_for(&process, buffer, count, MAX_TRANSFER, true)
    else {
        return error::EFAULT;
    };
    let mut held = alloc::vec![0u8; length];
    match device.read(&mut held, open.nonblocking()) {
        Ok(taken) => {
            let taken = taken.min(length);
            // A read may have waited, and another thread may have unmapped the
            // buffer while it did.
            if taken > 0
                && crate::arch::syscall::user_range_for(
                    &process,
                    buffer,
                    taken as u64,
                    MAX_TRANSFER,
                    true,
                )
                .is_none()
            {
                return error::EFAULT;
            }
            // SAFETY: just checked to be mapped and writable, for the process
            // that is running.
            unsafe { core::ptr::copy_nonoverlapping(held.as_ptr(), to as *mut u8, taken) };
            taken as u64
        }
        Err(reason) => reason,
    }
}

/// `write`.
pub(super) fn write(descriptor: u64, buffer: u64, count: u64) -> u64 {
    let (process, open) = match opened(descriptor, Rights::WRITE) {
        Ok(found) => found,
        Err(reason) => return reason,
    };
    let What::Device { device, .. } = &open.what else {
        return error::EBADF;
    };
    let count = count.min(MAX_TRANSFER);
    if count == 0 {
        return 0;
    }
    let call = Call {
        process: &process,
        request: 0,
        argument: 0,
    };
    let bytes = match call.take(buffer, count as usize, MAX_TRANSFER as usize) {
        Ok(bytes) => bytes,
        Err(reason) => return reason,
    };
    match device.write(&bytes, open.nonblocking()) {
        Ok(taken) => taken.min(bytes.len()) as u64,
        Err(reason) => reason,
    }
}

// ---------------------------------------------------------------------------
// The ones with no hardware behind them
// ---------------------------------------------------------------------------

/// `/dev/null`, `/dev/zero` and `/dev/full`: what programs send output they do
/// not want to, and read nothing or zeros from.
struct Plain;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endless {
    Null,
    Zero,
    Full,
}

const PLAIN: [(&str, u32, Endless); 3] = [
    ("/dev/null", 3, Endless::Null),
    ("/dev/zero", 5, Endless::Zero),
    ("/dev/full", 7, Endless::Full),
];

impl Driver for Plain {
    fn names(&self) -> Vec<Name> {
        PLAIN
            .iter()
            .map(|(path, minor, _)| Name {
                path: (*path).to_string(),
                identity: Identity {
                    major: 1,
                    minor: *minor,
                    mode: 0o666,
                },
            })
            .collect()
    }

    fn open(&self, path: &str, _access: Access) -> Result<Box<dyn Device>, u64> {
        PLAIN
            .iter()
            .find(|(name, _, _)| *name == path)
            .map(|(_, _, which)| Box::new(*which) as Box<dyn Device>)
            .ok_or(ENODEV)
    }
}

impl Device for Endless {
    fn read(&self, out: &mut [u8], _nonblocking: bool) -> Result<usize, u64> {
        if *self == Self::Null {
            return Ok(0);
        }
        out.fill(0);
        Ok(out.len())
    }

    fn write(&self, bytes: &[u8], _nonblocking: bool) -> Result<usize, u64> {
        if *self == Self::Full {
            return Err(ENOSPC);
        }
        Ok(bytes.len())
    }

    /// Mapping `/dev/zero` is how memory was asked for before there was a flag
    /// for it, and some programs still do.
    fn map(&self, _offset: u64, length: u64) -> Result<(Arc<MemoryObject>, u64), u64> {
        if *self != Self::Zero {
            return Err(ENODEV);
        }
        let length = usize::try_from(length).map_err(|_| error::ENOMEM)?;
        MemoryObject::new(length)
            .map(|memory| (memory, 0))
            .ok_or(error::ENOMEM)
    }
}
