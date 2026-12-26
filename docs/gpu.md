# A GPU driver

```
[pci ]   00:04.0 1af4:1050 class 03.80.00 -- display controller
[gpu ] virtio GPU at 00:04.0: 1280x800 scanout, 4000 KiB framebuffer, resource 1 attached
[gpu ] drew three bands into the scanout and the GPU took them: 1280x800, band 266
```

And from outside the machine, asking the host what that device is displaying:

```
scanout is 1280 x 800
row  133 centre pixel rgb=(255, 0, 0)
row  400 centre pixel rgb=(0, 255, 0)
row  667 centre pixel rgb=(0, 0, 255)
```

## The correction this file exists to make

For a long time the answer to "why is there no GPU driver" was that Phase 16 —
Vulkan, shaders, frame pacing — stands on one, and that a GPU driver is out of
reach. The second half of that was wrong, and it was wrong in a way worth
naming: **"GPU driver" was being used for two different things.**

One is a **display driver**. Find the device, negotiate with it, allocate a
framebuffer, tell the device that framebuffer is a scanout, hand it the
rectangles that have changed. That is an ordinary device driver, of the same
size as the USB stack already here, and there was never a good reason not to
have one.

The other is **3D**: a command stream in the device's own instruction set, a
shader compiler, a memory manager, and an implementation of OpenGL or Vulkan
above all of it. On real hardware that is a per-vendor instruction set and a
firmware blob. On virtio it is `virgl`, which needs a full GL implementation on
the guest side. Either is millions of lines.

The first is done. The second is still out of reach, and saying so remains
honest — but it is a different sentence from the one that was being said.

## What was actually needed

Most of this driver is not graphics. virtio-gpu has no *legacy* form — it was
defined after the 1.0 specification — so it is the first device here that needs
virtio's **modern transport**, and that is the bulk of the work.

Legacy virtio is a window of I/O ports at a fixed layout; the block and network
drivers on this machine use it, and their comments say why: it is a great deal
less code. Modern virtio puts nothing at a fixed place. The device's registers
are described by *capabilities* in its PCI configuration space — each says which
base address register a structure is in, at what offset, and how long — so the
first thing this driver needed was for `pci.rs` to be able to walk a capability
list at all, which it could not.

Then the status ladder, which is a protocol and not a set of flags:
`ACKNOWLEDGE`, then `DRIVER`, then features, then `FEATURES_OK` — and read it
back, because the device may refuse, which is the entire reason that step is
separate — then the queue, then `DRIVER_OK`.

`VIRTIO_F_VERSION_1` is the only feature claimed. Every other one changes the
layout or the meaning of something, and accepting a feature a driver does not
implement is agreeing to a protocol it does not speak.

## The graphics part, which is short

| `GET_DISPLAY_INFO` | how big the display is |
| `RESOURCE_CREATE_2D` | a surface of that size, in `B8G8R8X8` |
| `RESOURCE_ATTACH_BACKING` | guest memory behind it |
| `SET_SCANOUT` | make that surface what the display shows |
| `TRANSFER_TO_HOST_2D` | copy a rectangle of guest memory into the host's copy |
| `RESOURCE_FLUSH` | tell the host that copy changed |

The last two are both needed, and the failure modes differ: a driver that sends
only the transfer writes into a buffer nobody looks at, and one that sends only
the flush shows the previous frame again.

The format is `B8G8R8X8`, which is what the framebuffer on this machine is
already in, so nothing has to be swizzled on the way.

## Why the evidence is what it is

Nothing in this repository can look at a screen, so "the GPU is displaying it"
has to be established some other way — and the usual trick of checking the log
does not work here, because the log is written by the driver whose behaviour is
in question.

So there are three separate claims, each checked differently.

**The device answered.** `GET_DISPLAY_INFO` returns 1280x800, and that number
came from the host. A driver that sent nothing and reported success would have
to invent it and would get it wrong.

**The device accepted.** Every command is answered with a type code the driver
did not write. `VIRTIO_GPU_RESP_OK_NODATA` coming back from a scanout that was
never set is not something this code can produce on its own.

**The pixels arrived.** The kernel fills the scanout with three bands and the
test asks QEMU for a picture of *that display device* — named, because without
the name QEMU captures whichever display it counts as first, which on this
machine is the firmware's, and the test would be looking at the desktop. Black
is what an unconfigured display shows too, so a blank capture would prove
nothing; a red band a third of the way down proves the whole path.

And the test was made to fail, by booting the same kernel with the device
removed: six of eleven checks went red, including "absent: no virtio GPU on this
machine : it appeared".

## Where it sits

Beside the firmware's display, not instead of it. The bootloader is handed a
framebuffer by the firmware's graphics protocol, and everything drawn on this
machine has gone into it since the first boot. `-vga none` would mean the
firmware driving this same device *and* the kernel driving it, which is two
drivers on one device.

So the compositor still draws into the firmware's framebuffer, and the GPU has a
scanout of its own.

## Moving the desktop onto it: tried, measured, not shipped

The obvious next step is for the GPU to *be* the display. It was built and it
works, and it is not in the tree, because of what it costs.

The shape of it is tidier than expected. This firmware has no driver for a
virtio GPU, so a machine given one and `-vga none` is handed **no framebuffer at
all** — `no usable framebuffer` from the bootloader. There is then no handover
and no moment when the firmware and the kernel are both driving one device: the
kernel's own driver is simply the only thing that can put anything on screen.
`display::init` takes the GPU's scanout described as an ordinary
`FramebufferInfo`, and nothing above it — not the boot display, not the
compositor — ever learns which it got.

It boots. The desktop appears. And the machine becomes an order of magnitude
slower:

| | fresh NexusFS format |
| --- | --- |
| no GPU | 33.0 s |
| GPU present, firmware display | 33.4 s |
| GPU as the display | did not finish in 300 s |

The middle row is what makes the measurement worth keeping. The GPU's
*presence* costs nothing measurable — the same driver, the same bring-up, the
same 4 MiB scanout allocated and attached. Only adopting it as the display is
expensive, and it is expensive during a disk format, which happens long before
anything flushes a single rectangle.

So it is not the flush thread, and it is not the driver.

### What it is not, established since

Those two rows were measured when every write on this machine waited for the
host's disk, because the block driver refused `VIRTIO_BLK_F_FLUSH` --
[disk-barriers.md](disk-barriers.md) has that story. The obvious thought was
that the display migration had simply been measured on a machine that was
already thirty times slower than it should be, and that fixing the disk would
fix this too.

It did not. With the barrier in and a fresh format down to three seconds, a
machine given no firmware framebuffer **still does not finish one in four
hundred seconds**, twice running.

Nor is it the change in PCI layout. Removing the VGA moves every device up a
slot, so the disk lands at `00:01.0` on interrupt line 10 instead of `00:02.0`
on 11 -- two variables moving together, which is why the one fast headless log
could never settle anything. They can be separated: `-vga none -device VGA`
puts a display at the *end* of the bus, so the disk keeps slot one and line ten
and the firmware still gets a framebuffer.

| | fresh format |
| --- | --- |
| disk at `00:02.0`, line 11, framebuffer | 3039, 3264, 3076 ms |
| disk at `00:01.0`, line 10, framebuffer | **2210, 2384 ms** |
| disk at `00:01.0`, line 10, **no framebuffer** | did not finish in 400 s |

The middle row is the fastest configuration measured on this machine. So the
slot is innocent, the interrupt line is innocent, and what is left is the
framebuffer's absence itself -- which has no business touching a disk at all.

One more thing is known: a *minimal* headless machine is fine. Booted with no
GPU, no network card, no sound and no USB, on a disk that was already formatted,
`-vga none -display none` reaches the monitor thread and idles at 2.9 CPU
seconds per twenty -- an ordinary idle, not a spin. So it is not headlessness by
itself; it needs the full device set, or the fresh format, or both.

### Found: a driver that polls and never said so

Bisecting the devices off the bus found it. Headless formats in 3034 ms with the
GPU absent and would not finish in 400 seconds with it; nothing else on the bus
mattered.

The GPU driver polls its control queue and never wrote the flag that tells the
device not to interrupt. The line stayed asserted -- nothing read the GPU's
status register to acknowledge it -- and whichever driver shared that pin took
the interrupt over and over for a device it does not own. Invisible while a VGA
sat in the first slot, because that pushed the GPU onto a line nothing else
used. 883 interrupts from ring three without the GPU on the bus, **141204** with
it, 889 after the fix. Fixed in 2868a9e.

## The desktop is on it

`-vga none` in `qemu.ps1`. The firmware has no driver for a virtio GPU, so it
hands the bootloader no framebuffer at all, and the kernel's own driver becomes
the only thing that can put anything on the screen. There is no handover and no
moment when two drivers own one device.

```
[nexus-boot] no usable framebuffer; the kernel will run headless
[pci ] 9 devices told not to raise an interrupt; drivers that want one ask
[disp] the firmware gave no framebuffer; taking the GPU's 1280x800
[disp] 1280x800 display adopted
[mon ] gpu 92 commands answered, 44 rectangles flushed
[user] compositor: the session ended
```

### Damage, all the way down

Nothing flushes on a timer. Whoever draws says what changed:

- The **surface remembers**. `put_pixel` and `fill_rect` are the only two places
  in this kernel that store a pixel, so a bounding box kept there is complete
  without any drawing routine having to remember to say so -- and none of them
  can forget. `display::with` sends exactly that rectangle when it hands the
  surface back, after dropping the lock, because sending means waiting on a
  device and no other painter should wait for that.
- The **compositor** already computed a damage region for its own repaint, and
  now passes it down through a `DisplayFlush` system call. Forty-four rectangles
  in a session, against the 699 that twenty full screens a second produced.
- That call takes the **framebuffer handle**. Saying "I have drawn" needs the
  same authority as drawing, and on this machine drawing is done by having the
  display.

On a machine whose framebuffer came from the firmware every one of those calls
does nothing, because those pixels are already the screen. They are still made.
A compositor that asked first whether it was on a GPU would be one that has to
know, and that branch would be wrong on the machine nobody tested.

### What actually blocked it for a day

Not the flush thread, not the driver, not the disk, not the PCI slot, not the
interrupt line, and not the emulator. All six were measured and eliminated;
[disk-barriers.md](disk-barriers.md) has two of them.

It was that **a PCI interrupt pin is level-triggered and shared, and four slots
apart is the same line.** Removing the firmware's VGA moves every device up a
slot. The USB controller then lands on the disk's line, raises its pin, and
nothing acknowledges it -- the xHCI driver polls, and says so in a comment --
so the pin stays asserted and the *disk's* handler is called for ever, finding
each time that the interrupt is not its own:

```
disk 79513944, disk-returned 79513944   and the disk's own counter: 38124
```

Those two numbers looked like a contradiction and were the whole clue. The
handler ran seventy-nine million times and completed every time; the driver's
counter is incremented only when the device's status register says the interrupt
*was* the disk's. So the disk was answering "not mine" to every one of them.

Turning it off per driver was tried first and is the wrong shape -- it leaves
the default as "interrupt everybody", so the next device added here is a storm
waiting for the day some other device is removed and the slots shift. Four
separate bisections all pointed at "whichever device moves onto the disk's
line", which is not a device at all.

So the default is inverted. `pci::silence` tells every device on the bus not to
assert its pin, once, before any driver runs; the two drivers that genuinely
wait on an interrupt -- the disk and the network card -- ask for theirs back in
their own bring-up, next to the handler that will take it. **Taking an interrupt
is now an act rather than a default.**

```
before   disk 79513944
after    disk 42338      -- the same as the machine with a firmware display
```

### How it is checked

The old test looked for three bands of known colour, because the GPU had a
scanout nothing else drew into. It is the display now, so the bands are painted
over within a second, and a test that insisted on them would be insisting the
machine had no screen.

What it asks instead is harder to pass by accident. Black is what an
unconfigured display shows and so is any other single colour, so the question is
how many *different* colours are in the host's picture of this device, and
whether the top of it differs from the bottom:

```
ok   the host's picture of the GPU is 1280x800
ok   75 distinct colours in it, so the screen is on it
ok   top (11,20,40) and bottom (2,5,12) differ
```

Fifteen checks. And the desktop above it still works: the launcher starts
programs by name, and kanji conversion passes its eight.

## 3D on the host's GPU, through virgl

`.\scripts\run.ps1 -Gpu3D` (also `screenshot.ps1 -Gpu3D` and
`test-gpu.ps1 -Gpu3D`) adds a second GPU, `virtio-gpu-gl-pci`, whose virgl
renderer turns Gallium command streams into OpenGL calls on the host. The
kernel negotiates `VIRTIO_GPU_F_VIRGL` when a device offers it, reads the
capability set (which names the host renderer), creates a 3D context, makes a
64-pixel render target and a vertex buffer, and submits one command stream:
a surface, a framebuffer, a viewport, a clear, blend/rasterizer/depth state,
a TGSI vertex shader and fragment shader, vertex elements, the vertices
written inline, and a draw. It then reads the target back and checks it
against arithmetic -- the centre of a red/green/blue triangle is a quarter red,
a quarter green and half blue, and a corner is the clear colour:

```
[gpu ] 3D render device at 00:04.0: virgl, no scanout
[gpu ] 3D: virgl capability set 2 v2, 1408 bytes; host renderer "ANGLE (NVIDIA, NVIDIA GeForce RTX 5060 (0x00002D05) Direct3D11"
[gpu ] 3D: read back centre #3c4182 (want ~#404080), corner #193399 (want #1a3399)
[gpu ] 3D: the host GPU drew a shaded triangle through virgl and it read back correctly (...)
[hw  ] Graphics: display adapter|1af4:1050; 3D through virgl on the host's ANGLE (...) (paravirtual, not a native driver)
```

The result is written to `system/hardware.txt` as `gpu3d=virgl|<renderer>`
and the Control Center shows it. On the development machine the renderer is
ANGLE over Direct3D 11 on the GeForce RTX 5060: the RTX 5060 does the work,
through QEMU and the host's driver. **This is paravirtual 3D, not a native
NexusOS driver for the RTX 5060** -- see `rtx-5060.md` for that, which remains
unfinished. Programs can draw with it, and the desktop is composed with it
(both below).

### Why the 3D device is a second GPU

Measured on QEMU 11.0.50 for Windows:

- The windowed OpenGL displays (`gtk,gl=on`, `sdl,gl=on`, `gl=core`,
  `gtk,gl=es`) crash QEMU with an access violation in the host's OpenGL
  driver (`nvoglv64.dll`) as the firmware resets the GPU on its way out of boot
  services -- before the kernel runs. `sdl,gl=es` cannot make a context
  ("virgl could not be initialized: 22"). Only `egl-headless` works.
- Under `egl-headless` a virgl device refuses `RESOURCE_CREATE_2D` resources as
  scanouts (`ERR_INVALID_RESOURCE_ID`, the firmware's own attempts included); a
  texture bound as a scanout is accepted but refuses uploads from guest memory
  (the host logs `GL_INVALID_OPERATION`), and a GPU copy into it arrives with
  red and blue swapped; and a texture scanout is visible to neither
  `screendump` ("no surface") nor the VNC server.

So the display stays on the plain `virtio-gpu-pci`, which works everywhere,
and the virgl device only renders -- the same split as a display and a render
node. `run.ps1 -Gpu3D` has no QEMU window; it serves the desktop over VNC at
`127.0.0.1:5905`. A single virgl device is still driven: if its scanout works
(as it should on a Linux host) it is the display and renders too, and if not it
is kept as a render device.

### How it is checked

`test-gpu.ps1 -Gpu3D` boots that machine, requires the capability set, the
renderer, the triangle and the render device in the log, and takes the
picture over VNC -- the path a person uses -- with the same colour checks as the
2D test (23 checks). Without `-Gpu3D` it requires
`3D: unavailable: not offered by this device` instead (19 checks).

### Programs draw with it

A program gets a 3D context of its own and draws into its own window. Five
calls, wrapped by `nexus_user::gpu3d`:

| Call | Number | What it does |
|---|---|---|
| `Gpu3dOpen` | 37 | Make a virgl context for this program; write the host renderer's name. Returns a handle (read and write, not transferable). `ENODEV` with no 3D device. |
| `Gpu3dResource` | 38 | Make a 2D texture or a buffer in the context, optionally backed by a memory handle the program holds -- its window surface, for instance. |
| `Gpu3dSubmit` | 39 | Run a command stream (at most 256 KiB) in the context. |
| `Gpu3dTransfer` | 40 | Copy a rectangle between a resource and its backing memory, either way. |
| `Gpu3dFree` | 41 | Destroy a resource. |

The command stream is passed to the host as Linux's virtio-gpu driver passes
it: virglrenderer decodes and checks it, per context, and a bad stream ruins
only the context that sent it (the host logs `context N failed to dispatch`).
What the kernel checks is everything that touches guest memory: a backing must
be at least `width * height * bytes per pixel` (a short list of formats whose
size the kernel knows), a transfer's rectangle must lie inside its resource,
and a context holds at most 256 resources of at most 8192 pixels a side.
Closing the handle -- or exiting, or crashing -- destroys the context and every
resource in it on the host (`[gpu ] destroyed 3D context N and the M
resource(s) in it`); if the GPU is busy at that moment the clean-up is queued
and done by whoever uses it next. 3D work has its own lock, so a program's
readback never makes the display's flush wait or fail.

`shared/nexus-virgl` builds the streams: surfaces, framebuffer, viewport,
clear, blend/rasterizer/depth state, TGSI shaders, vertex elements, inline
buffer writes, constant buffers and draws, plus the 4x4 matrix arithmetic a
program needs and a processor without a maths library can do. It has host
tests (`cargo test -p nexus-virgl`).

**The GPU cube** (`user/nexus-cube`, "3D on the GPU" in the command bar) is
the program that uses all of it. Its render target is its own window surface,
so the GPU's frame lands in the memory the compositor shows with no copy by
the processor: per frame the processor computes one matrix, submits about a
hundred words, asks for the readback, and draws a line of text on top. The
transform, lighting, depth test and rasterising happen on the host's GPU.
Before the first frame it draws a red triangle into the top half of a blue
screen and reads its own window back -- red at the top, blue at the bottom --
which proves the format and the orientation; then it checks that the first
frame has the cube in the middle and the background in the corners:

```
[gpu ] process p33 "spawned" opened a 3D context
[user] cube: opened a 3D context on the host's GPU through virgl (ANGLE (NVIDIA, NVIDIA GeForce RTX 5060 (0x00002D05) Direct3D11)
[user] cube: the GPU drew a test triangle into the window's own memory, the right way up (top #ff0000, bottom #0000ff)
[user] cube: the first frame has the cube in the middle (#3780bf) and the background in the corners
[user] cube: 120 frames on the GPU (ANGLE (...)), 1 ms each to draw and read back, 14 frames a second, window 792x453
[gpu ] destroyed 3D context 2 and the 3 resource(s) in it
```

Drawing and reading back a 792x453 frame takes about a millisecond. The frame
rate is the compositor's, which acknowledges a frame only after repainting:
3 to 14 a second while the processor composed the desktop, 33 once the GPU did.
On a machine without the 3D device the same program says why and draws its
cube with the processor (`raster3d`), so it is never an empty window.

Two things it took to get there, both now in the code:

- A GLES host -- ANGLE is one -- has no `Z24_UNORM_S8_UINT` (19); the host
  logs `Unknown format is 19`, refuses the resource, and with it the whole
  stream. `S8_UINT_Z24_UNORM` (20) is GL's `DEPTH24_STENCIL8` and every host
  has it.
- The compositor draws its title bar over the top `nexus_ui::TITLE_BAR` (32)
  rows of every window's surface. The cube is drawn into the rows below it
  (`Commands::set_viewport_area`), or its centre and its text sit under the
  title bar.

`scripts/test-gpu3d.ps1` boots with `-Gpu3D`, starts the cube from the
command bar, requires every line above, saves three frames a second apart,
closes the window and requires the context to be destroyed.
`test-gpu3d.ps1 -NoGpu` boots without the device and requires the fallback.

Still missing for programs: fences, and sharing a texture with the compositor,
so a frame is read back into the window's memory and sent to the GPU again.

### Linux programs draw with it, through /dev/dri

`kernel/nexus-kernel/src/compat/linux_drm.rs` is `/dev/dri/renderD128`: the
interface Linux's own `virtio_gpu` driver has, which is the one Mesa's virgl
driver is written against. Each open node is a context on the host. A program

- asks what is there (`VERSION`, `GETPARAM`, `GET_CAPS`),
- makes buffers and textures with memory it can map (`RESOURCE_CREATE`, `MAP`),
- sends command streams that draw with them (`EXECBUFFER`),
- has contents copied each way (`TRANSFER_TO_HOST`, `TRANSFER_FROM_HOST`), and
- hands a buffer to another program as a descriptor (`PRIME_HANDLE_TO_FD`,
  `PRIME_FD_TO_HANDLE`).

The version reported is 0.0.1, from before submissions could carry fences:
every request has finished by the time it returns, because the kernel waits for
the device's answer. `WAIT` therefore returns at once, except on a buffer a
query's answer is still to arrive in: the host writes that only when a fenced
command has passed its GPU, so the kernel sends one. A larger version would
promise a program fence descriptors that are not here.

`kernel/nexus-kernel/src/compat/linux_sys.rs` is the `/sys` libdrm asks what the
device *is*: `/sys/dev/char/226:128`, the PCI function behind it with its
identifiers, and the links between them. A driver says where its device is with
`Driver::place` and the folders follow from that; without one there is no `/sys`.

There is no `card0` and no mode setting, since the screen is the compositor's.
A machine with no 3D device has no `/dev/dri` at all.

The shape of a resource is not checked in the kernel, unlike a native program's:
it is Mesa's to choose from more formats than this driver knows the sizes of.
The host refuses what its GPU cannot do, and keeps every copy inside the pages
it was given, which are that resource's own.

`tools/nexus-guest/src/bin/gpu.rs` is a Linux executable that does all of the
above without Mesa. It draws a triangle, compares the pixels, gives the texture
to a second open node and reads the same pixels there, then checks that a bad
handle, offset, length and pointer are each refused. It runs at every boot;
`scripts/test-linux.ps1 -Gpu3D` requires it to have drawn, and
`scripts/test-linux.ps1` requires it to say there is no GPU.

### Real Mesa on it: OpenGL 3.3

`scripts/test-gl.ps1` runs Mesa 23.3.6 itself there: its EGL, GBM and virgl
driver, cross-built from source by `tools/nexus-runtime/build-gl.py` against
Debian's glibc 2.36, with libdrm 2.4.120. `tools/nexus-runtime/gl.c` asks for an
OpenGL 3.3 core context and reads back what it draws:

```
gl-probe: renderer=virgl (ANGLE (NVIDIA Corporation, NVIDIA GeForce RTX 5060/P...)
gl-probe: version=3.3 (Core Profile) Mesa 23.3.6
gl-probe: PASS GLSL triangles with depth, drawn by the host's GPU
gl-probe: PASS occlusion queries, and draws that depend on them
gl-probe: PASS sRGB targets
gl-probe: PASS a geometry shader
gl-probe: 0 edge pixels blended without anti-aliasing, 907 with 4x of at most 8x
gl-probe: PASS 4x multisample anti-aliasing
gl-probe: 60 frames in 21 ms
```

What the version is depends on the host's OpenGL. QEMU's here is ANGLE, and
ANGLE over Direct3D 11 gives the guest OpenGL 2.1 and no more; over the card's
own OpenGL it gives what is above, so `-Gpu3D` sets `ANGLE_DEFAULT_PLATFORM=gl`
unless it is already set. Over Vulkan this build of QEMU crashes as it starts.
QEMU's windowed displays, which use the desktop's OpenGL directly, crash too.

ANGLE is OpenGL *ES* 3.1, and three differences are made up for in the guest's
driver, each with its reason in `build-gl.py`: conditional rendering, control of
sRGB conversion, and the shading language's number. What is left of them shows
in two places. A query that counts samples says only whether there were any. And
drawing to an sRGB texture with `GL_FRAMEBUFFER_SRGB` off is converted anyway.

There is no window system in it yet: a program draws off the screen. Nothing is
compiled to machine code in the guest, so Mesa is built without LLVM.

### The desktop is composed with it

Measured before anything was changed, the compositor took 148 to 238 ms to
repaint, 585 at worst, and 99% of that was the processor writing pixels: the
background 45%, windows and shadows 33%, the glass bars 15%. (QEMU here emulates
the processor, so each of those pixels is expensive.) Telling the display took
one.

`user/nexus-compositor/src/gpu.rs` paints the same scene with shaders. A
client's surface is memory the compositor already holds, so it backs a texture
directly, and only the rectangle the client said it changed is sent. The
wallpaper, each window with its shadow, rounded edge, title bar and grip, the
17-sample blur behind glass, brightness and Night Shift are then drawn into one
texture, and only the damaged rectangle is brought back -- into the framebuffer,
which backs the last render target. The pointer is still drawn by the
processor, over the finished frame. A title bar's text is too, into a small
texture, when the title, width or focus changes.

| Repaint | Average | Worst | Pixels in an average repaint |
|---|---|---|---|
| CPU | 148-238 ms | 585 ms | 1.1-1.6 million |
| GPU | 2-4 ms | 14 ms | 0.6-1.9 million |

Both are what the compositor logs about itself (`compositor: 120 repaints by
the GPU, 4 ms average, 14 ms worst, ...`), at 1920x1080 on the development
machine: ANGLE over Direct3D 11 on its RTX 5060.

**It is checked before it is used.** The first complete desktop is painted by
the processor and again by the GPU, into memory of its own, and compared pixel
by pixel; so is the first glass window, and so is the screen whenever somebody
presses Super+Shift+G. Clients go on drawing meanwhile, so both painters are
given one frozen copy of every surface. A pixel counts as different when a
channel is off by more than 3 of 255, and more than 50 in a million is a
different picture:

```
[user] compositor: a GPU to paint with, once it is checked: ANGLE (NVIDIA, NVIDIA GeForce RTX 5060 (0x00002D05) Direct3D11
[user] compositor: the GPU painted the desktop as the CPU did: 2073600 pixels compared, 0 differ by more than 3, largest difference 2
[user] compositor: the GPU painted a glass window as the CPU did: 2073600 pixels compared, 0 differ by more than 3, largest difference 3
```

A GPU that paints something else, or a host that refuses a request, is given
up for the rest of the session: its context is destroyed and the processor
carries on (`compositor: the GPU does not paint any more (...)`). With no 3D
device nothing changes from before (`compositor: no 3D device; the CPU paints
the desktop`). Setup, sign-in and the lock screen are always the processor's.

A change to how a window looks is therefore a change in two places,
`paint_by_hand` and the shaders, and the check is what notices when only one of
them was made.

`scripts/test-desktop.ps1 -Gpu3D` runs the whole desktop test this way and
asks for the comparison in fifteen states -- glass, glass too large to blur,
each layout, a window moved and resized over another, another desk, a window put away and brought back,
Night Shift, brightness, after unlocking -- and requires every one to agree.
Without `-Gpu3D` it requires the processor to be painting.

## What is not here

Native programs can use the CPU triangle renderer in
`user/nexus-ui/src/raster3d.rs`: integer perspective projection, flat-shaded
triangles, inverse-depth testing, screen clipping and top-left coverage. The
client window displays a rotating cube through the existing shared surface and
compositor. This is not a Vulkan, OpenGL or Wayland implementation. Geometry
crossing the near plane must be clipped by the caller; the cube stays in front
of it. There are no shaders, textures or blending in this renderer.

No cursor plane, which virtio-gpu has as a second queue. No
multiple scanouts, though the device reports up to sixteen. No mode setting —
the display's size is taken as the host gives it. No interrupt: the control
queue is polled, which is right for a command that answers in microseconds and
wrong for anything that has to wait on a frame.
