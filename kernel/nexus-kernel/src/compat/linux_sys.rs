//! `/sys`, as far as it describes the devices a program can open.
//!
//! A library that has opened a device asks here what the device *is*: libdrm
//! follows `/sys/dev/char/226:128` to the PCI function behind a render node, and
//! Mesa will not make a display out of a node it cannot describe that way. So
//! every folder, file and link here comes from an answer a driver gave, to
//! [`Driver::place`](super::linux_devices::Driver::place), and from the device's
//! own configuration space. A device whose driver says nothing about where it is
//! has nothing here, and a machine with no such devices has no `/sys`.
//!
//! The layout is Linux's, because the paths are what programs know: the device
//! under `/sys/devices`, and links to it from `/sys/dev`, `/sys/class` and
//! `/sys/bus`. Bridges are left out, so a function on another bus than the first
//! is directly under the root rather than under the bridge that leads to it.

use super::linux_devices::{self, Entry, Identity, Name};
use super::linux_files::Metadata;
use crate::drivers::pci;
use alloc::{
    collections::{BTreeMap, VecDeque},
    format,
    string::{String, ToString},
    vec::Vec,
};

/// Where a device is in the machine.
pub(crate) struct Place {
    /// The PCI function it is, or is behind.
    pub function: pci::Address,
    /// The driver of that function, by the name Linux has for it.
    pub function_driver: &'static str,
    /// A device on a bus of its own that the function provides, as a virtio
    /// device is.
    pub inner: Option<Inner>,
    /// `drm`, `input`, `sound`: what the device is to a program.
    pub class: &'static str,
    /// What kind of node of that class: `drm_minor`.
    pub kind: &'static str,
}

/// See [`Place::inner`].
pub(crate) struct Inner {
    /// `virtio`.
    pub bus: &'static str,
    /// `virtio0`.
    pub name: String,
    /// The driver, by Linux's name.
    pub driver: &'static str,
}

#[derive(Clone)]
enum Item {
    Folder,
    File(Vec<u8>),
    Link(String),
}

type Tree = BTreeMap<String, Item>;

/// Everything there is, by whole path.
fn tree() -> Tree {
    let mut tree = Tree::new();
    linux_devices::each(|driver, name| {
        if let Some(place) = driver.place(name) {
            describe(&mut tree, name, &place);
        }
    });
    tree
}

fn add(tree: &mut Tree, path: &str, item: Item) {
    let mut folder = path;
    while let Some((above, _)) = folder.rsplit_once('/') {
        if above.is_empty() || tree.contains_key(above) {
            break;
        }
        tree.insert(above.to_string(), Item::Folder);
        folder = above;
    }
    tree.insert(path.to_string(), item);
}

fn text(tree: &mut Tree, folder: &str, name: &str, text: String) {
    add(
        tree,
        &format!("{folder}/{name}"),
        Item::File(text.into_bytes()),
    );
}

/// A link at `path`, written the way Linux writes these: from where it is.
fn link(tree: &mut Tree, path: &str, to: &str) {
    let above = path.rsplit_once('/').map_or("", |(above, _)| above);
    let (from, target): (Vec<&str>, Vec<&str>) =
        (above.split('/').collect(), to.split('/').collect());
    let same = from
        .iter()
        .zip(&target)
        .take_while(|(one, other)| one == other)
        .count();
    let mut steps = alloc::vec![".."; from.len() - same];
    steps.extend(&target[same..]);
    add(tree, path, Item::Link(steps.join("/")));
}

fn describe(tree: &mut Tree, name: &Name, place: &Place) {
    // The first sixty-four bytes, which is what anybody may read on Linux.
    let mut config = Vec::with_capacity(64);
    for offset in (0..64u8).step_by(4) {
        // SAFETY: reading configuration space changes nothing in a device; this
        // is one a driver of this kernel found there.
        let word = unsafe { pci::read_config(place.function, offset) };
        config.extend_from_slice(&word.to_le_bytes());
    }
    let half = |at: usize| u16::from_le_bytes([config[at], config[at + 1]]);
    let class = u32::from(config[11]) << 16 | u32::from(config[10]) << 8 | u32::from(config[9]);
    let slot = format!("0000:{}", place.function);
    let function = format!("/sys/devices/pci0000:{:02x}/{slot}", place.function.bus);
    text(
        tree,
        &function,
        "uevent",
        format!(
            "DRIVER={}\nPCI_CLASS={class:X}\nPCI_ID={:04X}:{:04X}\nPCI_SUBSYS_ID={:04X}:{:04X}\nPCI_SLOT_NAME={slot}\n",
            place.function_driver,
            half(0),
            half(2),
            half(0x2C),
            half(0x2E),
        ),
    );
    text(tree, &function, "vendor", format!("{:#06x}\n", half(0)));
    text(tree, &function, "device", format!("{:#06x}\n", half(2)));
    text(tree, &function, "revision", format!("{:#04x}\n", config[8]));
    text(tree, &function, "class", format!("{class:#08x}\n"));
    text(
        tree,
        &function,
        "subsystem_vendor",
        format!("{:#06x}\n", half(0x2C)),
    );
    text(
        tree,
        &function,
        "subsystem_device",
        format!("{:#06x}\n", half(0x2E)),
    );
    add(tree, &format!("{function}/config"), Item::File(config));
    on_bus(tree, "pci", &slot, &function);

    let parent = match &place.inner {
        Some(inner) => {
            let parent = format!("{function}/{}", inner.name);
            text(
                tree,
                &parent,
                "uevent",
                format!("DRIVER={}\n", inner.driver),
            );
            on_bus(tree, inner.bus, &inner.name, &parent);
            parent
        }
        None => function,
    };

    let Identity { major, minor, .. } = name.identity;
    let below = name.path.strip_prefix("/dev/").unwrap_or(&name.path);
    let short = below.rsplit('/').next().unwrap_or(below);
    let node = format!("{parent}/{}/{short}", place.class);
    text(
        tree,
        &node,
        "uevent",
        format!(
            "MAJOR={major}\nMINOR={minor}\nDEVNAME={below}\nDEVTYPE={}\n",
            place.kind
        ),
    );
    text(tree, &node, "dev", format!("{major}:{minor}\n"));
    link(tree, &format!("{node}/device"), &parent);
    let class = format!("/sys/class/{}", place.class);
    link(tree, &format!("{node}/subsystem"), &class);
    link(tree, &format!("{class}/{short}"), &node);
    link(tree, &format!("/sys/dev/char/{major}:{minor}"), &node);
}

fn on_bus(tree: &mut Tree, bus: &str, name: &str, device: &str) {
    let bus = format!("/sys/bus/{bus}");
    link(tree, &format!("{device}/subsystem"), &bus);
    link(tree, &format!("{bus}/devices/{name}"), device);
}

/// The path `path` leads to with its links followed, or `None` if it leads
/// nowhere here. `follow` is whether the last name's own link is followed.
pub(super) fn resolve(path: &str, follow: bool) -> Option<String> {
    let tree = tree();
    let folder = path.ends_with('/');
    let mut parts: VecDeque<String> = split(path).collect();
    let mut at = String::new();
    let mut followed = 0;
    while let Some(part) = parts.pop_front() {
        if part == ".." {
            // Above `/sys` is the disk's, and nothing here leads there.
            at.truncate(at.rfind('/').filter(|end| *end > 0)?);
            continue;
        }
        let next = format!("{at}/{part}");
        match tree.get(&next)? {
            Item::Link(target) if follow || folder || !parts.is_empty() => {
                followed += 1;
                if followed > 40 {
                    return None;
                }
                for step in split(target).rev() {
                    parts.push_front(step);
                }
            }
            Item::File(_) if folder || !parts.is_empty() => return None,
            _ => at = next,
        }
    }
    (!at.is_empty()).then_some(at)
}

fn split(path: &str) -> impl DoubleEndedIterator<Item = String> + '_ {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(String::from)
}

/// What the link at `path` says. `None` when it is not one.
pub(super) fn link_at(path: &str) -> Option<String> {
    match tree().remove(path)? {
        Item::Link(target) => Some(target),
        _ => None,
    }
}

pub(super) fn known(path: &str) -> bool {
    within(path) && tree().contains_key(path)
}

/// Whether `path` could be one of these at all, which costs nothing to ask.
fn within(path: &str) -> bool {
    path == "/sys" || path.starts_with("/sys/")
}

pub(super) fn metadata(path: &str) -> Option<Metadata> {
    if !within(path) {
        return None;
    }
    let tree = tree();
    let item = tree.get(path)?;
    Some(metadata_of(path, item, &tree))
}

fn metadata_of(path: &str, item: &Item, tree: &Tree) -> Metadata {
    let (mode, links, size) = match item {
        Item::Folder => (
            0o040755,
            2 + inside(path, tree)
                .filter(|entry| entry.kind == Entry::FOLDER)
                .count() as u64,
            0,
        ),
        // Linux says a page for every one, whatever is in it.
        Item::File(_) => (0o100444, 1, 4096),
        Item::Link(_) => (0o120777, 1, 0),
    };
    Metadata {
        device: 4,
        rdevice: 0,
        inode: linux_devices::path_inode(path),
        mode,
        links,
        size,
        blocks: 0,
    }
}

/// What is directly inside the folder `path`.
fn inside<'a>(path: &'a str, tree: &'a Tree) -> impl Iterator<Item = Entry> + 'a {
    tree.iter().filter_map(move |(whole, item)| {
        let name = whole.strip_prefix(path)?.strip_prefix('/')?;
        (!name.contains('/')).then(|| Entry {
            name: name.to_string(),
            kind: match item {
                Item::Folder => Entry::FOLDER,
                Item::File(_) => Entry::FILE,
                Item::Link(_) => Entry::LINK,
            },
            inode: linux_devices::path_inode(whole),
        })
    })
}

/// Open `path`, whose links have been followed unless the caller asked for them
/// not to be. `None` when it is nothing here.
pub(super) fn open(path: &str, flags: u64) -> Option<u64> {
    const CREAT_EXCL: u64 = 0o100 | 0o200;
    const TRUNCATE: u64 = 0o1000;
    const DIRECTORY: u64 = 0o200000;
    const EACCES: u64 = (-13i64) as u64;
    const EEXIST: u64 = (-17i64) as u64;
    const ENOTDIR: u64 = (-20i64) as u64;
    const EISDIR: u64 = (-21i64) as u64;
    const ELOOP: u64 = (-40i64) as u64;

    if !within(path) {
        return None;
    }
    let tree = tree();
    let item = tree.get(path)?;
    if flags & CREAT_EXCL == CREAT_EXCL {
        return Some(EEXIST);
    }
    let writing = flags & 3 != 0 || flags & TRUNCATE != 0;
    let metadata = metadata_of(path, item, &tree);
    Some(match item {
        Item::Link(_) => ELOOP,
        Item::Folder if writing => EISDIR,
        Item::Folder => linux_devices::open_folder(path, inside(path, &tree).collect(), flags),
        Item::File(_) if flags & DIRECTORY != 0 => ENOTDIR,
        // Nothing here changes a device.
        Item::File(_) if writing => EACCES,
        Item::File(bytes) => linux_devices::open_text(bytes.clone(), metadata, flags),
    })
}
