# Infeasible capabilities — honest status

This document lists capabilities that are sometimes asked for and are **not**
implemented in NexusOS, with reasons, what exists instead, and the acceptance
work that remains. It exists so nobody mistakes a partial or preview piece for a
finished capability, per AGENTS.md ("do not report ... until demonstrated on the
requested platform") and docs/nex.md ("no fake stubs").

Nothing here is a stub pretending to work. Where a preview exists it is named as
a preview, and where nothing exists at all, that is said plainly.

---

## 1. Java JVM

**What it is.** A Java Virtual Machine: a JVM bytecode interpreter or JIT, a
garbage collector, a class loader, Java threads, and the Java standard library,
running Java programs (`.class` files / jars) on this machine.

**Why it is infeasible now.** None of it exists. The kernel and userspace are
`no_std`, there is no C toolchain port for x86_64-nexus-user, there is no libc,
no dynamic loader, no threads userspace contract of the kind a JVM needs, and no
memory manager with garbage collection. Building even a toy JVM from scratch
here would be a large, unrelated project, and a partial JVM under the name "Java"
would break every Java program brought to it in unpredictable ways — the same
reason this project has `nex` instead of a fake Python (see docs/nex.md).

**What exists instead.** Nothing JVM-related. There is no Java toolchain, no
`.class` runner, and no `shared/nexus-java`. C itself has no toolchain port here
(e.g. `shared/nexus-c` is a small C *subset* compiler, not a hosted C toolchain),
so there is no host-side path to JVM bytecode either.

**Acceptance work remaining.** This is revisited only via one of two large
projects, neither started:

1. A micro-JVM port: bytecode interpreter, GC, class loader, threads, core
   standard-library subset, plus a host-side `javac` path or an on-device
   compiler — a year-plus of work.
2. JVM-bytecode-to-Nexus-ELF translation: a static translator that turns `.class`
   files into NexusOS user ELFs with ahead-of-time memory and threading mapped to
   NexusOS primitives.

Acceptance (whichever path is chosen): a standard, unmodified Java program of the
requester's choice compiles/runs and produces the same output as on a reference
JVM, including garbage collection and threads. Until then: **Java does not run on
NexusOS.**

---

## 2. Steam sign-in

**What it is.** Genuine Valve Steam: the official bootstrap/download, full update
extraction, client launch, X11/Wayland UI integration, user sign-in with
password and Steam Guard, and restart into a signed-in client with a library.

**Why it is infeasible now.** The chain stops at the bootstrap. The genuine
Valve ELF32 bootstrap can start under i386 glibc in QEMU (diagnostics only — see
`docs/posix-runtime.md`, "Genuine Steam bootstrap diagnostics"): it reads
`/proc/cpuinfo`, passes its `statvfs64` free-space check, resolves
`client-update.steamstatic.com` via DNS, opens parallel nonblocking HTTPS
connections to `:443`, and downloads part of the 504,927 KB update package
before the diagnostic ends it. What remains is not small: full update download
and extraction, graphical client startup, X11/Wayland UI integration, audio,
network services, the shell/bootstrap environment around it, and genuine
sign-in with Steam Guard. None of these are implemented or verified. Internet
sockets and the online update path remain incomplete; the latest diagnostic run
exits after reporting it needs an online update (`4294967294`).

**What exists instead.** Two bounded, honestly-labelled pieces:

- The opt-in `build.ps1 -WithSteamRuntime` stages Valve's SHA256-pinned i386
  bootstrap and update archive, and `steam launch` starts the genuine bootstrap
  ELF so it can attempt its own official update. It does not run Valve's bash
  launcher, does not extract updates, does not start a graphical client, and
  does not provide Steam sign-in. It is intentionally opt-in because it downloads
  Valve's package during the build.
- The bundled "Steam window" (`user/nexus-steam`) is an integration preview, not
  Valve's Steam client. Its ABI shim fails closed: it reports no running Steam
  process, no logged-in user, no SteamID, and no AppID/DLC ownership. It shows a
  signed-out notice and accepts no passwords or Steam Guard codes
  (`scripts/test-steam.ps1` checks this QEMU state). This prevents a local demo
  persona from being mistaken for a real Steam session.

**Acceptance work remaining.**

1. Complete the Steam runtime dependencies: full i386 signal-frame delivery,
   kernel-raised signals, `O_CLOEXEC` enforcement, filesystem permissions,
   broader socket options, complete process interfaces, audio.
2. Full Steam update download and extraction to completion.
3. Genuine client launch and X11/Wayland UI integration (Xwayland included).
4. Genuine Steam sign-in: password entry, Steam Guard code flow, login success,
   and restart into a signed-in session with a library.
5. Acceptance: download the official installer in the Nexus browser, install,
   launch the genuine client, reach sign-in, and restart — until then **Steam
   sign-in does not work on NexusOS.**

---

## 3. Physical RTX 5060 acceleration

**What it is.** NexusOS driving the host's physical GeForce RTX 5060
(PCI `10de:2d05`): native PCI resource ownership, interrupt routing, DMA/IOMMU
mapping, signed GSP firmware boot, authenticated microcode, host RPC transport,
VRAM/GPU VA spaces, fences, interrupts, command submission, and a native Vulkan
ICD — with GPU-generated pixels reaching the display on the physical machine.

**Why it is infeasible now.** Windows currently owns the physical card, so
register reads on it have not been tested. The native driver
(`kernel/nexus-kernel/src/drivers/nvidia.rs`) participates in boot discovery,
reads one BAR0 page and the Blackwell identity registers (`NV_PMC_BOOT_0`,
`NV_PMC_BOOT_42`), and verifies pinned RM/microcode files — but it never resets
engines, enables bus mastering, or starts firmware. All buffers are CPU-owned
and unpublished: no device DMA, no GPU virtual address mapping, no GSP boot,
no authenticated microcode, no host RPC transport, no VRAM/GPU VA spaces, no
fences, no interrupts, no command submission, no native Vulkan ICD. AMD-Vi
discovery and DMA page tables exist and are tested through QEMU's EDU device,
but controller activation stays with `amdvi-dma-test` until GPU reset and
ownership are ready. QEMU virgl paravirtual 3D *does* work — the host RTX 5060
really renders through QEMU/ANGLE/Direct3D 11 — but that is paravirtual 3D,
not a native NexusOS driver owning the card (see docs/gpu.md and
docs/rtx-5060.md).

**What exists instead.**

- Read-only native bootstrap: PCI identity, BAR0 mapping, Blackwell register
  reads, pinned bootstrap/RM/microcode verification (SHA256 against NVIDIA's
  release checksum 615.78.08), contiguous/scatter buffers, three-level GSP radix
  tables, GB206 boot ABI frames, MCTP/NVDM FSP transport primitive validated on
  the CPU only.
- QEMU AMD-Vi DMA tests (`scripts/test-amdvi.ps1`) with the pinned QEMU build
  (`54e84cdc7a`), verifying >4 GiB nonidentity read/write DMA, I/O page faults,
  command-ring wrap, completion stores, and reclamation — EDU/QEMU evidence, not
  RTX execution.
- virgl paravirtual 3D through QEMU: the RTX 5060 renders the test triangle and
  the desktop is composed on it via ANGLE over Direct3D 11 on the host — not
  native acceleration.
- Firmware framebuffer scanout exists, but the docs are explicit that it is not
  GPU command submission.

**Acceptance work remaining** (from docs/rtx-5060.md):

1. Native PCI resource ownership, interrupt routing, device DMA/IOMMU mapping.
2. Signed GSP firmware boot, authenticated microcode, host RPC transport.
3. VRAM allocations, GPU virtual address spaces, channels, completion fences.
4. A coherent userspace driver ABI and a real Vulkan ICD for the card.
5. GPU render and presentation tests on physical hardware, including recovery
   from failed submissions and window resize.
6. (Dependent on Steam work) Steam's 32-bit runtime, network/process services,
   desktop integration, browser download/install, genuine sign-in and restart.

Until NexusOS boots on the physical card and GPU-generated pixels reach the
display: **physical RTX 5060 acceleration is not implemented.**

---

## 4. Full C++ compiler

**What it is.** A hosted C++ compiler for x86_64-nexus-user: templates, name
mangling, exception unwinding, RTTI, the STL, plus libc/libc++ and a linker
target producing x86_64-nexus-user ELF.

**Why it is infeasible now.** C itself has no toolchain port here
(`shared/nexus-c` is a small C *subset* compiler — lexer, parser, codegen, smoke
tests only — not a hosted C compiler targeting NexusOS). There is no libc, no
libc++, no linker target for x86_64-nexus-user producing user ELF with a C
runtime, and no exception-unwinding or RTTI machinery. A C++ frontend is a
large project, and no plausible C++ subset is worth building given the host C
toolchain is absent: it would not compile existing C++ code, so it would be a
broken promise under a familiar name.

**What exists instead.** `shared/nexus-c` — a small C subset compiler for
NexusOS (untracked in this checkout; see `shared/nexus-c/Cargo.toml`). Rust user
programs are the real hosted-language story: host rustc cross-compiles them to
`x86_64-nexus-user` ELF (see `.cargo/config.toml`, the `user` alias and
`targets/x86_64-nexus-user.json`).

**Acceptance work remaining.** This is revisited only if a C toolchain port is
undertaken first: a hosted C compiler targeting x86_64-nexus-user, libc, and a
linker. On top of that, a C++ frontend with templates, mangling, unwinding, RTTI
and libc++. Acceptance: an unmodified C++ program of the requester's choice
compiles and runs with the same behavior as on a reference toolchain. Until
then: **no full C++ compiler exists for NexusOS.**

---

## 5. Full rustc

**What it is.** rustc self-hosting on the device: building rustc and its
standard library on NexusOS itself, so Rust programs can be compiled on-device.

**Why it is infeasible now.** rustc is far too large to build here: it requires
a hosted Rust toolchain, LLVM, a C compiler/linker chain for its runtime and
build scripts, and a std that targets this kernel — none of which exist. There is
no `std` for x86_64-nexus-user, no libc, and no on-device compiler host
environment. Building rustc on-device would be a port of a multi-million-line
compiler, unrelated to this system's design.

**What exists instead.** Rust *is* feasible, just not self-hosted: host rustc
cross-compiles all NexusOS user programs to `x86_64-nexus-user` ELF with
`-Zbuild-std=core,compiler_builtins,alloc` (see `.cargo/config.toml`, the
`user` alias). The kernel targets `targets/x86_64-nexus.json`, the bootloader
`x86_64-unknown-uefi`, and Linux guest programs target `x86_64-unknown-linux-gnu`
and `i686-unknown-linux-gnu`. This is how every user program in the tree is
built today.

**Acceptance work remaining.** None planned — the cross-compilation path is the
supported one. "Full rustc on-device" would be accepted only if someone ports a
hosted Rust toolchain (rustc + LLVM + std + libc) to x86_64-nexus-user and
compiles a real Rust program entirely on the machine. Until then: **rustc runs
on the host, not on NexusOS.**

---

## 6. Full CPython

**What it is.** CPython: the ~600,000-line C interpreter with bytecode compiler,
reference counting plus cyclic GC, threads, and a massive standard library,
running `.py` programs on this machine.

**Why it is infeasible now.** CPython needs a C library, dynamic linking,
reference counting/GC, threads, and its standard library — x86_64-nexus-user has
no libc, no dynamic loader, and the kernel has no floating point. GCC is
millions of lines and needs an assembler, linker and target description. Either
is a year of work and neither would be this system's. A partial CPython under
the name "Python" would fail unpredictably for every existing Python program —
a broken promise with a familiar name on it (see docs/nex.md).

**What exists instead.** `shared/nexus-python` — a tree-walking Python-syntax
subset interpreter (committed be8d14e, 31/31 host tests). Integers, strings,
booleans and `nil`; variables, assignment, `if`/`else if`/`else`, `while`,
functions with recursion; `and`, `or`, `not`, six comparisons, five arithmetic
operators; six built-ins (`print`, `len`, `str`, `int`). No bytecode, no
optimiser, no garbage collector, no floating point, no lists, maps, closures,
modules, `for`, or standard library beyond the built-ins. It is deliberately
named `nex` so nobody arrives expecting their existing Python programs to run.
On-device evidence: `BIN/NEX.ELF` starts from a process, writes its output,
exits with status 0, and reports errors with line numbers.

**Acceptance work remaining.** None planned — the subset is intentionally
complete as itself, not as Python. "Full CPython" would be accepted only via a C
toolchain port plus CPython port, with an unmodified Python program of the
requester's choice producing the same output as on reference CPython. Until
then: **CPython does not run on NexusOS; `nex` is a different, smaller language.**

---

## Summary

| Capability | Status | Closest thing that exists |
|---|---|---|
| Java JVM | Not implemented | None |
| Steam sign-in | Not implemented | Opt-in Valve bootstrap staging; signed-out "Steam window" preview |
| Physical RTX 5060 acceleration | Not implemented | Read-only native bootstrap; QEMU virgl paravirtual 3D |
| Full C++ compiler | Not implemented | `shared/nexus-c` C subset; host cross-compiled Rust |
| Full rustc (self-hosted on-device) | Not implemented | Host rustc cross-compiles to `x86_64-nexus-user` |
| Full CPython | Not implemented | `shared/nexus-python` tree-walking subset (`nex`) |

All six items are "not implemented, with reasons," not stubs. Revisit only when
the listed acceptance work is done and demonstrated on the requested platform.