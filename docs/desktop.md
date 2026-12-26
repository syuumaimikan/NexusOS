# Native desktop

The desktop's layout ideas follow the Nava OS references supplied by the user
(own artwork and wording; no Nava branding or assets are used):
[trailer](https://www.youtube.com/watch?v=v2MOPr2SoD0),
[command bar](https://www.youtube.com/watch?v=HyYjPYj4nKA), and
[personalization](https://www.youtube.com/watch?v=E7nGN03tvKI).
It uses NexusOS's native compositor and applications.

- The default landscape wallpaper has overlapping pastel hills, crest
  highlights and depth shading. Existing explicit wallpaper styles and pictures
  still apply. Appearance offers `landscape` alongside the other styles.
- A floating glass top bar sits in the middle of the screen's top edge: a
  network glyph (opens the network tool), a speaker (opens settings), the input
  language (click switches it), nine desk dots, the time and a localized date,
  and a power glyph. The session buttons are a small pill at the right edge.
  The icons are drawn with vector primitives rather than emoji glyphs. The bar
  and the floating Dock are projected from the desktop's one shared surface;
  clicks are translated back into its local coordinates.
- The command bar searches application names and existing windows. Enter
  starts an application, or restores/focuses the selected existing window.
  Up/Down choose, Escape dismisses. Long lists scroll to keep selection visible.
- Appearance uses light translucent panels, a category sidebar, colour swatches
  and existing persistent settings. Its list scrolls on smaller windows.
- The Detected devices section shows boot-time Wi-Fi, Bluetooth and graphics
  identities with the current driver/acceleration status. QEMU captures show the
  virtual graphics adapter; they do not verify physical RTX 5060 rendering.
- Super+Space opens the command bar; Super+T opens a terminal; Super+C
  toggles the Control Center and Super+comma opens Appearance. Super+Enter makes the focused window main, Super+L changes
  the desk's layout and Super+1…9 / Super+Shift+1…9 open desks and send windows
  to them — see [window manager](wm.md). Super+Shift+Q requests closing;
  applications can decline a close request for unsaved work. Existing
  function-key shortcuts remain available.

## Control Center

Super+C, or the power glyph at the right of the top bar, opens a glass pane
under the top bar; pressing either again closes it, as does Escape. Arrow keys
move between controls and Enter chooses. It is a separate program
(`BIN/CTRL.ELF`) lent only the settings directory; everything it shows is read
from the machine:

- **Network** shows `network.mode` and the last address; it opens the network
  tool.
- **Night Shift** writes `display.night_shift`; **Brightness** writes
  `display.brightness` (30–100%). The compositor applies both to every
  presented frame in software, after composition and under the pointer. This
  dims and warms pixels; it does not control a backlight.
- **Bluetooth** names whether the kernel found an adapter (`hardware.txt`) and
  says that no driver runs it. There is no radio switch, no volume slider (the
  AC97 driver has no volume control yet) and no battery readout.
- **Appearance** opens the settings window.
- **Lock, Log out, Sleep, Restart, Off** send the same requests as the
  desktop's own buttons, which remain in a small pill at the right edge.

## Lock screen

Lock in the Control Center replaces the desktop with the time, the date, the
account and a password field over the wallpaper. Keys and clicks reach no
application while locked. Enter checks the typed text against the salted
PBKDF2-HMAC-SHA512 hash the setup wizard stored (`user.salt`, `user.hash`,
`user.rounds`); a wrong password stays locked, and the typed text is
overwritten in memory after each attempt. An account set up without a password
unlocks on Enter, and says so. The boot greeting uses the same design but still
continues on its own after a moment, so a restart is not protected by the lock.

On a machine with a 3D device (`run.ps1 -Gpu3D`) the desktop is painted by the
host's GPU, after its picture has been compared with the processor's; see "The
desktop is composed with it" in [the GPU driver](gpu.md). Everywhere else, and
whenever the two disagree, the processor paints it as described here.

Backdrop blur is a bounded **CPU** box blur, not RTX acceleration. A pane copies
the lower scene before blending; damage expands to its whole sampling region
and halo so repeated redraws never sample the previous blurred pane. Overlapping
panes expand damage to a fixed point. A capture and its scratch buffer are each
limited to one million pixels; allocation failure uses ordinary transparency.
Rounded edges and text preserve their coverage in an alpha layer. Opaque clients
keep their existing pixel format. Eight window slots and their auxiliary
surfaces are mapped separately from the application heap.

Text starts with the smooth face and coverage blending enabled. Programs which
read appearance settings keep explicit saved font/smoothing choices. Window corners, borders and coloured title
controls use sixteen sample centres per edge pixel. Native 3D cubes use **4x
MSAA**: each sample has independent depth and colour; samples resolve against
the real background after all faces. The top-left rule avoids shared-edge seams.
The multisample attachment is bounded to one million pixels (24 bytes each)
with fallible allocation. This is CPU rendering, not hardware acceleration.

Build with `scripts/build.ps1`, configure the disk if needed, and boot with
`scripts/run.ps1`. `scripts/test-desktop.ps1` drives the real default boot through
QEMU's monitor, checks shortcut/application/window-switch markers and saves PNG
frames and serial evidence under `build/desktop-check-*`. It does not change user
settings. `scripts/test-desktop.ps1 -Gpu3D` does the same on a GPU-painted
desktop and compares the two painters throughout. Host blur/alpha tests run with `cargo test -p nexus-ui -p nexus-look`.
The wider window-control and Wayland checks are in
`scripts/test-posix-runtime.ps1 -WithWayland -WithUIControls -SkipRuntimeBuild`.
These captures wait for the actual pointer position while startup frames or a
resize are still rendering. Pointer movement damages its previous and current
positions even when the applications are idle; decoration drawing respects the
clipped damage and skips flat window interiors.

Steam sign-in and a native driver for the physical RTX 5060 remain incomplete;
desktop appearance, CPU effects and painting through the host's GPU do not
establish either capability.
