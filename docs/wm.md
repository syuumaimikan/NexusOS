# Native window manager

Nexus's compositor owns window placement, focus and surface resizing. Title
bars contain the title only; there are no close/minimize/maximize buttons or
invisible control hit areas. Keyboard commands are consumed by the compositor
and are not sent as text to another application.

| Keys | Operation |
| --- | --- |
| Super+T | Open terminal |
| Super+Enter | Make the focused window main (opens a terminal when nothing can be main) |
| Super+L | Next layout on this desk: main and stack, columns, monocle |
| Super+1 … Super+9 | Open desk 1 … 9 |
| Super+Shift+1 … Super+Shift+9 | Send the focused window to desk 1 … 9 |
| Super+Space | Open command bar |
| Super+Shift+G | Check the GPU's painting of the screen against the CPU's, and log the result |
| Super+C | Open / close the Control Center |
| Super+comma | Open Appearance |
| Super+Shift+Q, Super+Q, Super+W | Close focused window |
| Super+F | Maximize / restore focused window |
| Super+M | Minimize focused window |
| Super+Shift+M | Restore hidden windows |
| Super+Shift+T | Turn automatic tiling off / on |
| Super+D | Show the desktop |
| Super+Left / Super+Right | Snap focused window to a half |
| Super+Up / Super+Down | Maximize / minimize focused window |
| Super+Tab, Super+H/J/K | Move focus |
| Super+Shift+arrows | Move focused window |
| Super+Shift+H/J/K/L | Resize focused window |

There are nine desks. Each has its own layout and main window; windows on other
desks are neither drawn nor sent input. With automatic tiling on (the default)
the current desk is rearranged whenever a window opens, closes, is minimized or
restored, changes desk, or the layout changes:

- **Main and stack** — the main window takes 58% of the width; the others share
  the rest in a column. A new desk's first window is main.
- **Columns** — equal columns, falling back to main and stack when the screen is
  too narrow for three minimum-width columns.
- **Monocle** — the focused window fills the work area; the rest stay behind it.

Mouse title dragging, corner resizing and dock restoration also remain usable;
dragging or resizing a window by hand does not turn tiling off, the next event
that tiles the desk puts it back. Command bar and Appearance are transient panes
and are never tiled. Per-application placement rules are not implemented.

The floating top bar shows one dot per desk: the current desk is a long accent
pill, desks with windows are dark and empty desks faint. Clicking a dot opens
that desk. The compositor reports the current desk, its layout and the occupied
desks to the desktop shell with each window-state update.

Smooth enlarged glyphs use bilinear coverage sampling. Rounded windows/panels
use 64 coverage samples per corner pixel, with wide arithmetic for large radii.
These are CPU rendering changes; they do not demonstrate RTX acceleration.

The work area excludes the top bar and dock, with 12-pixel gaps between tiles. Resizing initializes a filtered
full-window preview; the demo clients then report complete-frame dimensions so
the native test waits for their replacement surfaces to be composited. Terminal
text starts below the shared title-bar height. The keyboard test exercises real
surface replacement and captures the resulting QEMU screen, rather than only
checking key dispatch. Run `scripts/test-desktop.ps1` after staging and refreshing
the FAT program partition. The native UI unit suite also checks large-radius
arithmetic, glyph clipping, image interpolation and existing MSAA/blur behavior.

The signed native package manager installs Linux and Windows payloads, but its
runtime support differs by format. The tested Linux ELF runs through the current
compatibility layer; Windows PE files are stored and identified, while Win32
execution is unavailable. See [package manager](packages.md).

Settings now displays PCI/USB Wi-Fi, Bluetooth and graphics devices discovered
at boot. The host's MediaTek RZ616 is identified by its bus IDs. Wi-Fi drivers,
network scanning/association and Bluetooth drivers/pairing remain unfinished;
the inventory reports presence and support status only.
