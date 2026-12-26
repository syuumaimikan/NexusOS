//! Window-management policy: nine desks, and windows that place themselves.
//!
//! Every desk has its own layout. Three of them, one key (Super+L) to step
//! through them:
//!
//! * **Main and stack** -- one large window on the left, the rest stacked
//!   down the right. Super+Enter makes the focused window the main one.
//! * **Columns** -- equal columns side by side.
//! * **Monocle** -- every window takes the whole work area, and focus decides
//!   which one is in front.
//!
//! Tiling is automatic: opening, closing, hiding and moving windows between
//! desks re-tiles the desks involved. Super+Shift+T turns it off for a
//! floating desktop and on again. Transient glass panes -- the command bar,
//! Control Center and Appearance -- are never tiled.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use super::{clamp, glass_window, raise, resize, Screen, Tile, CLIENTS, MIN_SIZE};

/// Pixels above the work area kept for the floating top bar.
pub const TOP_RESERVED: u32 = 40;

/// How many desks there are. Super+1 to Super+9 reach them.
pub const DESKS: u8 = 9;

/// Pixels between tiled windows, and between them and the edges.
const GAP: u32 = 12;

/// No window has been made main on a desk.
const NO_MAIN: u8 = u8::MAX;

/// The ways a desk can arrange its windows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    MainStack,
    Columns,
    Monocle,
}

impl Layout {
    const fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::Columns,
            2 => Self::Monocle,
            _ => Self::MainStack,
        }
    }

    pub const fn byte(self) -> u8 {
        match self {
            Self::MainStack => 0,
            Self::Columns => 1,
            Self::Monocle => 2,
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::MainStack => Self::Columns,
            Self::Columns => Self::Monocle,
            Self::Monocle => Self::MainStack,
        }
    }

    /// What the layout is called, in logs and on screen.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MainStack => "Main and stack",
            Self::Columns => "Columns",
            Self::Monocle => "Monocle",
        }
    }
}

static AUTO_TILE: AtomicBool = AtomicBool::new(true);
static CURRENT_WORKSPACE: AtomicU8 = AtomicU8::new(0);
static DOCK_AUTOHIDE: AtomicBool = AtomicBool::new(false);
static LAYOUTS: [AtomicU8; DESKS as usize] = [const { AtomicU8::new(0) }; DESKS as usize];
static MAIN: [AtomicU8; DESKS as usize] = [const { AtomicU8::new(NO_MAIN) }; DESKS as usize];

/// The desk on screen, `0..DESKS`.
pub fn current_workspace() -> u8 {
    CURRENT_WORKSPACE.load(Ordering::Relaxed)
}

/// Put a desk on screen. Out-of-range numbers land on the last desk.
pub fn set_workspace(ws: u8) {
    CURRENT_WORKSPACE.store(ws.min(DESKS - 1), Ordering::Relaxed);
}

/// The layout a desk uses.
pub fn layout(desk: u8) -> Layout {
    LAYOUTS
        .get(desk as usize)
        .map_or(Layout::MainStack, |slot| {
            Layout::from_byte(slot.load(Ordering::Relaxed))
        })
}

/// Whether dock auto-hide is enabled.
pub fn is_dock_autohide_enabled() -> bool {
    DOCK_AUTOHIDE.load(Ordering::Relaxed)
}

/// Set dock auto-hide mode explicitly.
pub fn set_dock_autohide(enabled: bool) {
    DOCK_AUTOHIDE.store(enabled, Ordering::Relaxed);
}

/// Toggle dock auto-hide mode and return new state.
pub fn toggle_dock_autohide() -> bool {
    let next = !DOCK_AUTOHIDE.load(Ordering::Relaxed);
    DOCK_AUTOHIDE.store(next, Ordering::Relaxed);
    next
}

/// Whether windows place themselves.
pub fn is_auto_tile_enabled() -> bool {
    AUTO_TILE.load(Ordering::Relaxed)
}

/// Turn automatic tiling on or off, without tiling anything.
pub fn set_auto_tile(enabled: bool) {
    AUTO_TILE.store(enabled, Ordering::Relaxed);
}

/// A window that a desk's layout arranges: alive, shown, on that desk, and not
/// a transient glass pane.
fn tileable(tile: &Tile, desk: u8) -> bool {
    tile.live && !tile.minimised && tile.workspace == desk && !glass_window(tile)
}

/// Which desks have at least one live window, one bit per desk.
pub fn occupied(tiles: &[Option<Tile>; CLIENTS]) -> u16 {
    tiles
        .iter()
        .flatten()
        .filter(|tile| tile.live && !glass_window(tile))
        .fold(0u16, |bits, tile| {
            bits | (1u16 << tile.workspace.min(DESKS - 1))
        })
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum Action {
    Maximize,
    Minimize,
    Restore,
    Tile,
    ToggleAutoTile,
    NextLayout,
    MakeMain,
    Swap,
    SnapLeft,
    SnapRight,
    Center,
    Close,
    ShowDesktop,
    Move(i32, i32),
    Resize(i32, i32),
    Focus(bool),
    SwitchWorkspace(u8),
    SendToWorkspace(u8),
    ToggleDockAutoHide,
}

/// The window-management meaning of a Super chord, if it has one.
///
/// Super+Enter, Super+T and Super+C are not here: whether Super+Enter makes a
/// window main or opens a terminal depends on whether there is a window to
/// make main, which only the compositor knows.
pub fn chord(chord: u32) -> Option<Action> {
    let shifted = chord & 0x10000 != 0;
    let key = chord & 0xffff;
    Some(match (key, shifted) {
        (0x66, _) => Action::Maximize,              // Super+F
        (0x6d, false) => Action::Minimize,          // Super+M
        (0x6d, true) => Action::Restore,            // Super+Shift+M
        (0x74, true) => Action::ToggleAutoTile,     // Super+Shift+T
        (0x6c, false) => Action::NextLayout,        // Super+L
        (0x77, _) | (0x71, false) => Action::Close, // Super+W / Super+Q
        (0x64, _) => Action::ShowDesktop,           // Super+D
        (0x63, true) => Action::Center,             // Super+Shift+C
        (0x31..=0x39, false) => Action::SwitchWorkspace((key - 0x31) as u8), // Super+1..9
        (0x31..=0x39, true) => Action::SendToWorkspace((key - 0x31) as u8), // Super+Shift+1..9
        (0x110, false) => Action::Maximize,         // Super+Up
        (0x111, false) => Action::Minimize,         // Super+Down
        (0x112, false) => Action::SnapLeft,         // Super+Left
        (0x113, false) => Action::SnapRight,        // Super+Right
        (0x110, true) => Action::Move(0, -32),      // Super+Shift+Up
        (0x111, true) => Action::Move(0, 32),       // Super+Shift+Down
        (0x112, true) => Action::Move(-32, 0),      // Super+Shift+Left
        (0x113, true) => Action::Move(32, 0),       // Super+Shift+Right
        (0x68, true) => Action::Resize(-32, 0),     // Super+Shift+H
        (0x6c, true) => Action::Resize(32, 0),      // Super+Shift+L
        (0x6b, true) => Action::Resize(0, -32),     // Super+Shift+K
        (0x6a, true) => Action::Resize(0, 32),      // Super+Shift+J
        (0x09, false) => Action::Focus(false),      // Super+Tab
        (0x09, true) => Action::Focus(true),        // Super+Shift+Tab
        (0x68 | 0x6b, false) => Action::Focus(true), // Super+H / Super+K
        (0x6a, false) => Action::Focus(false),      // Super+J
        _ => return None,
    })
}

/// Whether the focused window is one Super+Enter could make main.
pub fn can_make_main(tiles: &[Option<Tile>; CLIENTS], focus: usize) -> bool {
    tiles
        .get(focus)
        .and_then(Option::as_ref)
        .is_some_and(|tile| tileable(tile, current_workspace()))
}

fn fit(index: usize, tile: &mut Tile, x: u32, y: u32, width: u32, height: u32) -> bool {
    if resize(index, tile, width, height).is_err() || tile.width != width || tile.height != height {
        return false;
    }
    tile.x = x;
    tile.y = y;
    true
}

/// Focus the front-most visible window on a desk, if it has one.
fn focus_front(
    desk: u8,
    tiles: &[Option<Tile>; CLIENTS],
    focus: &mut usize,
    order: &[usize; CLIENTS],
) {
    for &idx in order.iter().rev() {
        if let Some(Some(t)) = tiles.get(idx) {
            if t.live && !t.minimised && t.workspace == desk {
                *focus = idx;
                return;
            }
        }
    }
}

/// Arrange one desk's windows in its layout.
///
/// Returns whether every window took the size it was given. The main window
/// goes first when it is on this desk; the others follow in slot order, so a
/// window does not jump about when an unrelated one opens.
pub fn tile_desk(
    desk: u8,
    screen: &Screen,
    tiles: &mut [Option<Tile>; CLIENTS],
    focus: usize,
    order: &mut [usize; CLIENTS],
) -> bool {
    let work_y = screen.y + TOP_RESERVED;
    let work_height = screen.usable_height().saturating_sub(TOP_RESERVED);

    let mut slots = [0usize; CLIENTS];
    let mut count = 0;
    let main = MAIN
        .get(desk as usize)
        .map_or(NO_MAIN, |slot| slot.load(Ordering::Relaxed)) as usize;
    if tiles
        .get(main)
        .and_then(Option::as_ref)
        .is_some_and(|tile| tileable(tile, desk))
    {
        slots[0] = main;
        count = 1;
    }
    for (index, tile) in tiles.iter().enumerate() {
        if index != main && tile.as_ref().is_some_and(|tile| tileable(tile, desk)) {
            slots[count] = index;
            count += 1;
        }
    }
    if count == 0 {
        return true;
    }

    let full_width = screen.width.saturating_sub(GAP * 2);
    let full_height = work_height.saturating_sub(GAP * 2);
    let mut layout = layout(desk);
    if layout == Layout::Columns {
        let width = screen.width.saturating_sub(GAP * (count as u32 + 1)) / count as u32;
        if width < MIN_SIZE * 3 {
            // Too many for columns to be readable; stack them instead.
            layout = Layout::MainStack;
        }
    }

    let mut complete = true;
    match layout {
        Layout::Monocle => {
            for &idx in &slots[..count] {
                if let Some(tile) = tiles[idx].as_mut() {
                    complete &= fit(
                        idx,
                        tile,
                        screen.x + GAP,
                        work_y + GAP,
                        full_width,
                        full_height,
                    );
                    tile.restored = None;
                }
            }
            // The focused window is the one in front.
            if slots[..count].contains(&focus) {
                raise(order, focus);
            }
        }
        Layout::Columns => {
            let width = screen.width.saturating_sub(GAP * (count as u32 + 1)) / count as u32;
            for (pos, &idx) in slots[..count].iter().enumerate() {
                if let Some(tile) = tiles[idx].as_mut() {
                    let x = screen.x + GAP + pos as u32 * (width + GAP);
                    complete &= fit(idx, tile, x, work_y + GAP, width, full_height);
                    tile.restored = None;
                }
            }
        }
        Layout::MainStack => {
            if count == 1 {
                if let Some(tile) = tiles[slots[0]].as_mut() {
                    complete &= fit(
                        slots[0],
                        tile,
                        screen.x + GAP,
                        work_y + GAP,
                        full_width,
                        full_height,
                    );
                    tile.restored = None;
                }
            } else {
                let inner = screen.width.saturating_sub(GAP * 3);
                let main_width = inner * 58 / 100;
                let stack_width = inner.saturating_sub(main_width);
                let stack_count = (count - 1) as u32;
                let stack_height =
                    work_height.saturating_sub(GAP * (stack_count + 1)) / stack_count;
                if let Some(tile) = tiles[slots[0]].as_mut() {
                    complete &= fit(
                        slots[0],
                        tile,
                        screen.x + GAP,
                        work_y + GAP,
                        main_width,
                        full_height,
                    );
                    tile.restored = None;
                }
                for (pos, &idx) in slots[1..count].iter().enumerate() {
                    if let Some(tile) = tiles[idx].as_mut() {
                        let x = screen.x + GAP * 2 + main_width;
                        let y = work_y + GAP + pos as u32 * (stack_height + GAP);
                        complete &= fit(idx, tile, x, y, stack_width, stack_height);
                        tile.restored = None;
                    }
                }
            }
        }
    }
    complete
}

/// Re-tile the desk on screen if windows place themselves.
pub fn settle(
    screen: &Screen,
    tiles: &mut [Option<Tile>; CLIENTS],
    focus: usize,
    order: &mut [usize; CLIENTS],
) {
    if is_auto_tile_enabled() {
        tile_desk(current_workspace(), screen, tiles, focus, order);
    }
}

pub fn apply(
    action: Action,
    screen: &Screen,
    tiles: &mut [Option<Tile>; CLIENTS],
    focus: &mut usize,
    order: &mut [usize; CLIENTS],
) {
    let work_y = screen.y + TOP_RESERVED;
    let work_height = screen.usable_height().saturating_sub(TOP_RESERVED);
    let cur_ws = current_workspace();
    match action {
        Action::ToggleDockAutoHide => {
            let enabled = toggle_dock_autohide();
            if enabled {
                nexus_user::log("wm: dock auto-hide enabled").ok();
            } else {
                nexus_user::log("wm: dock auto-hide disabled").ok();
            }
        }
        Action::SwitchWorkspace(ws) => {
            let target = ws.min(DESKS - 1);
            set_workspace(target);
            focus_front(target, tiles, focus, order);
            // Windows sent here while the desk was hidden kept the size they
            // had where they came from.
            settle(screen, tiles, *focus, order);
            nexus_user::log(&alloc::format!("wm: switched to desk {}", target + 1)).ok();
        }
        Action::SendToWorkspace(ws) => {
            let target = ws.min(DESKS - 1);
            let Some(tile) = tiles
                .get_mut(*focus)
                .and_then(Option::as_mut)
                .filter(|t| t.live && !glass_window(t))
            else {
                return;
            };
            if tile.workspace == target {
                return;
            }
            tile.workspace = target;
            nexus_user::log(&alloc::format!("wm: sent a window to desk {}", target + 1)).ok();
            if is_auto_tile_enabled() {
                tile_desk(target, screen, tiles, *focus, order);
            }
            focus_front(cur_ws, tiles, focus, order);
            settle(screen, tiles, *focus, order);
        }
        Action::NextLayout => {
            let next = layout(cur_ws).next();
            if let Some(slot) = LAYOUTS.get(cur_ws as usize) {
                slot.store(next.byte(), Ordering::Relaxed);
            }
            // Choosing a layout is asking for one, so a floating desk tiles.
            set_auto_tile(true);
            let complete = tile_desk(cur_ws, screen, tiles, *focus, order);
            nexus_user::log(&alloc::format!(
                "wm: desk {} layout is now {}",
                cur_ws + 1,
                next.name()
            ))
            .ok();
            if complete {
                nexus_user::log("wm: tiled visible windows").ok();
            }
        }
        Action::MakeMain => {
            if !can_make_main(tiles, *focus) {
                return;
            }
            if let Some(slot) = MAIN.get(cur_ws as usize) {
                slot.store(*focus as u8, Ordering::Relaxed);
            }
            set_auto_tile(true);
            tile_desk(cur_ws, screen, tiles, *focus, order);
            nexus_user::log("wm: made the focused window main").ok();
        }
        Action::Focus(backwards) => {
            for step in 1..=CLIENTS {
                let next = if backwards {
                    (*focus + CLIENTS - step) % CLIENTS
                } else {
                    (*focus + step) % CLIENTS
                };
                if tiles[next]
                    .as_ref()
                    .is_some_and(|tile| tile.live && !tile.minimised && tile.workspace == cur_ws)
                {
                    *focus = next;
                    raise(order, next);
                    nexus_user::log("wm: keyboard focus changed").ok();
                    break;
                }
            }
        }
        Action::Restore => {
            for tile in tiles
                .iter_mut()
                .flatten()
                .filter(|tile| tile.live && tile.workspace == cur_ws)
            {
                tile.minimised = false;
            }
            settle(screen, tiles, *focus, order);
            nexus_user::log("wm: restored hidden windows").ok();
        }
        Action::ToggleAutoTile => {
            let next = !is_auto_tile_enabled();
            set_auto_tile(next);
            if next {
                nexus_user::log("wm: automatic tiling enabled").ok();
                if tile_desk(cur_ws, screen, tiles, *focus, order) {
                    nexus_user::log("wm: tiled visible windows").ok();
                }
            } else {
                nexus_user::log("wm: automatic tiling disabled").ok();
            }
        }
        Action::Swap => {
            let current = *focus;
            let other = tiles.iter().enumerate().position(|(idx, tile)| {
                idx != current && tile.as_ref().is_some_and(|t| tileable(t, cur_ws))
            });
            if let Some(other_idx) = other {
                if let (Some(t1), Some(t2)) = (&tiles[current], &tiles[other_idx]) {
                    let (x1, y1, w1, h1) = (t1.x, t1.y, t1.width, t1.height);
                    let (x2, y2, w2, h2) = (t2.x, t2.y, t2.width, t2.height);
                    if let Some(t1) = tiles[current].as_mut() {
                        fit(current, t1, x2, y2, w2, h2);
                    }
                    if let Some(t2) = tiles[other_idx].as_mut() {
                        fit(other_idx, t2, x1, y1, w1, h1);
                    }
                    nexus_user::log("wm: swapped window positions").ok();
                }
            }
        }
        Action::Tile => {
            if tile_desk(cur_ws, screen, tiles, *focus, order) {
                nexus_user::log("wm: tiled visible windows").ok();
            }
        }
        Action::ShowDesktop => {
            let any_visible = tiles
                .iter()
                .flatten()
                .any(|t| t.live && !t.minimised && t.workspace == cur_ws);
            for tile in tiles
                .iter_mut()
                .flatten()
                .filter(|t| t.live && t.workspace == cur_ws)
            {
                tile.minimised = any_visible;
            }
            if !any_visible {
                settle(screen, tiles, *focus, order);
            }
            nexus_user::log(if any_visible {
                "wm: showed desktop"
            } else {
                "wm: restored windows from desktop"
            })
            .ok();
        }
        Action::Minimize => {
            let Some(tile) = tiles
                .get_mut(*focus)
                .and_then(Option::as_mut)
                .filter(|tile| tile.live && !tile.minimised)
            else {
                return;
            };
            tile.minimised = true;
            nexus_user::log("wm: minimized focused window").ok();
            focus_front(cur_ws, tiles, focus, order);
            settle(screen, tiles, *focus, order);
        }
        action => {
            let Some(tile) = tiles
                .get_mut(*focus)
                .and_then(Option::as_mut)
                .filter(|tile| tile.live && !tile.minimised)
            else {
                return;
            };
            match action {
                Action::Close => {
                    nexus_user::send(tile.channel, b"close", &[]).ok();
                    nexus_user::log("wm: closed active window via keyboard").ok();
                }
                Action::SnapLeft => {
                    let width = (screen.width / 2).saturating_sub(12).max(MIN_SIZE);
                    let height = work_height.saturating_sub(16).max(MIN_SIZE);
                    if fit(*focus, tile, screen.x + 8, work_y + 8, width, height) {
                        tile.restored = None;
                        nexus_user::log("wm: snapped window to left half").ok();
                    }
                }
                Action::SnapRight => {
                    let width = (screen.width / 2).saturating_sub(12).max(MIN_SIZE);
                    let height = work_height.saturating_sub(16).max(MIN_SIZE);
                    if fit(
                        *focus,
                        tile,
                        screen.x + screen.width / 2 + 4,
                        work_y + 8,
                        width,
                        height,
                    ) {
                        tile.restored = None;
                        nexus_user::log("wm: snapped window to right half").ok();
                    }
                }
                Action::Center => {
                    tile.x = screen.x + (screen.width.saturating_sub(tile.width)) / 2;
                    tile.y = work_y + (work_height.saturating_sub(tile.height)) / 2;
                    tile.restored = None;
                    nexus_user::log("wm: centered focused window").ok();
                }
                Action::Maximize => {
                    if let Some((x, y, w, h)) = tile.restored {
                        if fit(*focus, tile, x, y, w, h) {
                            tile.restored = None;
                            nexus_user::log("wm: restored window size").ok();
                        }
                    } else {
                        let previous = (tile.x, tile.y, tile.width, tile.height);
                        if fit(
                            *focus,
                            tile,
                            screen.x + 12,
                            work_y + 12,
                            screen.width.saturating_sub(24),
                            work_height.saturating_sub(24),
                        ) {
                            tile.restored = Some(previous);
                            nexus_user::log("wm: maximized focused window").ok();
                        }
                    }
                }
                Action::Move(dx, dy) => {
                    tile.x = clamp(
                        tile.x as i64 + dx as i64,
                        screen.x,
                        screen.x + screen.width.saturating_sub(tile.width),
                    );
                    tile.y = clamp(
                        tile.y as i64 + dy as i64,
                        work_y,
                        work_y + work_height.saturating_sub(tile.height),
                    );
                    tile.restored = None;
                    nexus_user::log("wm: moved focused window").ok();
                }
                Action::Resize(dx, dy) => {
                    let width = clamp(
                        tile.width as i64 + dx as i64,
                        MIN_SIZE,
                        screen.width.saturating_sub(tile.x - screen.x).max(MIN_SIZE),
                    );
                    let height = clamp(
                        tile.height as i64 + dy as i64,
                        MIN_SIZE,
                        screen
                            .usable_height()
                            .saturating_sub(tile.y - screen.y)
                            .max(MIN_SIZE),
                    );
                    if fit(*focus, tile, tile.x, tile.y, width, height) {
                        tile.restored = None;
                        nexus_user::log("wm: resized focused window").ok();
                    }
                }
                _ => {}
            }
        }
    }
}
