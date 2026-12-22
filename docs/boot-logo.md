# The boot logo

Drawn from primitives rather than loaded from a file.

At the moment it appears there is no filesystem: the disk has not been found, the
block cache does not exist, and the heap is the only thing that works. A logo
that needed a file would be a logo that could only appear after the machine was
already up, which is the one moment it is not wanted.

## What it draws

A nexus: twelve lines converging on a node, brighter towards the middle, with
the name under them and the version under that. Twelve fixed directions from a
table, because there is no floating point in the kernel and a table of twelve is
smaller than the arithmetic that would avoid it.

Sized against the smaller side of the display, so it is the same shape on a wide
screen and a tall one.

## The line underneath

It moves with bring-up, not with time. Six steps — the scheduler, the self-test,
the clock, the keyboard, the network, and the first program that is not the
kernel's — and the bar is filled to whichever it has reached.

A progress bar driven by a timer is a decoration. This one is the machine saying
what it has got through, so a machine that is slow because its disk is slow shows
a bar that pauses in the same place every time, which is a thing somebody
debugging can use.

## The stages under it

A row of seven named stages runs under the bar, on a thin line:

    Firmware — Kernel — Self-test — Clock — Input — Services — Desktop

The firmware's stage is done before the kernel draws anything. Each of the
others is one of the six steps above, so the row and the bar always agree. A
finished stage is an accent-coloured dot, the stage under way is white with a
ring, and the stages still to come are dim. The line between the dots is lit as
far as the last finished stage.

The names are locale strings (`boot.stage.*`), so a Japanese build shows
ファームウェア, カーネル, 自己診断 and so on. When the widest name will not fit
in its slot at the normal size, as with the Japanese names on a 1920-pixel
screen, every label drops to the small size together instead of overlapping.

Each step redraws the whole row over its own rows, using the logo's own
gradient, so a stage that was under way does not keep its ring once it is done.
The serial log records each step as it passes:

    [disp] boot timeline: boot.stage.selftest done (2 of 6)

## How long it is up

As long as bring-up takes. It is painted the moment the framebuffer is adopted.
The display thread then waits for the last step before it replaces the logo with
the diagnostics panel, so the timeline is on screen for the whole boot and not
just its first part. If bring-up never reaches its last step, the panel takes
over after thirty seconds anyway, so a machine stuck in its boot still ends up
showing its diagnostics. Once the compositor takes the screen, the kernel draws
nothing more. There is no minimum duration: a machine that starts quickly shows
it briefly.
