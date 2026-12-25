//! Ring 3, and the processes that run there.
//!
//! The first code NexusOS runs that the kernel does not trust. The programs are
//! small on purpose: the point of this module is not what they do but that the
//! boundary around them is real. Each has an address space of its own, pages it
//! cannot write, a stack it cannot execute, and one way back into the kernel.
//!
//! # What each program is for
//!
//! `abi` exercises the system-call interface: it makes every call the kernel
//! implements, asks for one it does not, and checks that a callee-saved
//! register survived the round trip.
//!
//! `alpha` and `beta` run the *same* program at the *same* virtual addresses in
//! different address spaces. Each writes its own identifier to one address over
//! and over and reads it back. Two processes that shared a page would clobber
//! one another within the first few iterations, so the check passing is a
//! statement about isolation rather than about two programs being able to run.

use alloc::sync::Arc;

use nexus_abi::layout;

use crate::arch::gdt;
use crate::drivers;
use crate::fs;
use crate::ipc;
use crate::memory::{address_space, paging};
use crate::{kprintln, memory, sched};

/// Where a user program is mapped.
///
/// Four megabytes in: low enough to be obviously user space, high enough that a
/// null dereference in ring 3 is nowhere near it. The same in every process, on
/// purpose -- identical layouts are what make the isolation test mean something.
const CODE_BASE: u64 = 0x0000_0000_0040_0000;

/// The page a program keeps its own data in.
const DATA_BASE: u64 = 0x0000_0000_0060_0000;

/// One page below the top of the user stack region.
const STACK_TOP: u64 = 0x0000_0000_0080_0000;

/// How far below [`STACK_TOP`] a process starts.
///
/// Sixteen rather than eight so the initial stack pointer keeps the alignment
/// compiled code will expect once these programs are written in something other
/// than assembly.
const INITIAL_STACK_OFFSET: u64 = 16;

const _: () = {
    assert!(CODE_BASE < layout::USER_SPACE_END);
    assert!(DATA_BASE < layout::USER_SPACE_END);
    assert!(STACK_TOP < layout::USER_SPACE_END);
};

// AT&T syntax, unusually for this codebase, and for one reason: the program
// needs the *length* of a string as an immediate, and Intel syntax has no way
// to write a difference of two labels that an assembler will not read as a
// memory reference. `$(1b - 0b)` says what is meant; `mov esi, 1f - 0f` does
// not assemble.
#[cfg(not(feature = "inject-user-violation"))]
core::arch::global_asm!(
    r#"
    .section .rodata
    .p2align 4
    .global nexus_user_abi_start
    .global nexus_user_abi_end
nexus_user_abi_start:
    // Greet the kernel across the boundary. The message address is formed with
    // `lea` off `rip` rather than written absolutely: the program is assembled
    // into the kernel image and runs from a different virtual address, so only
    // RIP-relative references survive being copied somewhere else.
    movl $1, %eax                       // Call::Log
    leaq 1f(%rip), %rdi
    movl $(2f - 1f), %esi
    syscall

    // Keep the thread identifier somewhere the ABI promises to preserve, and
    // then make more calls. If `rbx` came back changed, the entry stub would be
    // losing registers it said it would not.
    movl $4, %eax                       // Call::ThreadId
    syscall
    movq %rax, %rbx

    movl $2, %eax                       // Call::Uptime
    syscall

    movl $3, %eax                       // Call::Yield
    syscall

    // Burn a measurable amount of time in ring 3. Not filler: every system
    // call so far is one the kernel could have serviced for code running at
    // any privilege, so nothing yet proves this program is at ring 3 at all.
    // A spin long enough to be preempted forces timer interrupts to arrive
    // *from* user mode, and the kernel counts those.
    movl $30000000, %ecx
7:
    dec %ecx
    jnz 7b

    // A number the kernel does not implement. Ring 3 asking for something that
    // does not exist has to come back as an error, not as a fault.
    movl $0x7fffffff, %eax
    syscall

    // Checked rather than trusted: if `rbx` no longer holds the identifier, say
    // so across the boundary instead of exiting quietly.
    movl $4, %eax
    syscall
    cmpq %rbx, %rax
    jne 8f

    movl $1, %eax
    leaq 2f(%rip), %rdi
    movl $(3f - 2f), %esi
    syscall
    jmp 9f
8:
    movl $1, %eax
    leaq 3f(%rip), %rdi
    movl $(4f - 3f), %esi
    syscall
9:
    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    // Exit does not return. If it ever did, fault here rather than run on into
    // the message data.
    ud2

1:  .ascii "hello from ring 3"
2:  .ascii "made six system calls; callee-saved registers survived"
3:  .ascii "FAILED: a callee-saved register did not survive a system call"
4:
nexus_user_abi_end:
"#,
    options(att_syntax)
);

// A user program that reaches for memory that is not its own.
//
// The ordinary program demonstrates that the boundary can be *crossed*. It
// cannot demonstrate that the boundary is *there*: a kernel that mapped
// everything readable from ring 3 would run it identically. Only an access that
// must fail, and does, says the protection exists -- and the way to find out is
// to make it.
#[cfg(feature = "inject-user-violation")]
core::arch::global_asm!(
    r#"
    .section .rodata
    .p2align 4
    .global nexus_user_abi_start
    .global nexus_user_abi_end
nexus_user_abi_start:
    movl $1, %eax                       // Call::Log
    leaq 1f(%rip), %rdi
    movl $(2f - 1f), %esi
    syscall

    // The base of the kernel image: mapped, present, and without the user bit.
    // Ring 3 reading it must take a page fault.
    movabsq $0xffffffff80000000, %rax
    movq (%rax), %rbx

    // Only reachable if the read succeeded, which would mean the kernel is
    // readable from ring 3.
    movl $1, %eax
    leaq 2f(%rip), %rdi
    movl $(3f - 2f), %esi
    syscall

    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    ud2

1:  .ascii "about to read kernel memory from ring 3"
2:  .ascii "FAILED: ring 3 read kernel memory and was allowed to"
3:
nexus_user_abi_end:
"#,
    options(att_syntax)
);

// The program `alpha` and `beta` both run.
//
// Its data page is an interface with the kernel, and the layout is the whole of
// it: eight bytes of identifier, eight the program writes and reads back, eight
// of message length, then the message. Nothing is passed in registers, because
// nothing needs to be -- a process that can see its own page has everything.
core::arch::global_asm!(
    r#"
    .section .rodata
    .p2align 4
    .global nexus_user_isolation_start
    .global nexus_user_isolation_end
nexus_user_isolation_start:
    // The identifier comes off this process's own stack, which the kernel
    // seeded before entering ring 3. Not from the data page: that is the page
    // under test, and a test whose subject also supplies the expected answer
    // cannot fail -- two processes sharing it would read the same identifier,
    // write the same value, and congratulate each other.
    movq (%rsp), %r12
    movabsq $0x600000, %r13             // the data page
    movl $200, %r14d                    // rounds to run

2:
    movq %r12, 8(%r13)                  // claim the word

    // Spin long enough that the other process is scheduled in between. Without
    // this the two might never interleave, and a test that cannot fail is not
    // a test.
    movl $200000, %ecx
1:
    dec %ecx
    jnz 1b

    movq 8(%r13), %rax                  // and read it back
    cmpq %r12, %rax
    jne 3f
    dec %r14d
    jnz 2b

    // Survived every round. Report using the message from this process's own
    // page, which is how the log shows which process is speaking.
    movl $1, %eax                       // Call::Log
    leaq 24(%r13), %rdi
    movq 16(%r13), %rsi
    syscall
    jmp 4f
3:
    movl $1, %eax
    leaq 5f(%rip), %rdi
    movl $(6f - 5f), %esi
    syscall
4:
    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    ud2

5:  .ascii "FAILED: another process wrote into this one's memory"
6:
nexus_user_isolation_end:
"#,
    options(att_syntax)
);

// The program `ipc` runs: a channel, end to end, from ring 3.
//
// It checks the three things a capability system has to get right and that no
// amount of reading the kernel proves: a message written on one end comes out
// of the other, a handle nobody was given is refused, and an end whose peer has
// been closed reports that rather than swallowing the write.
core::arch::global_asm!(
    r#"
    .section .rodata
    .p2align 4
    .global nexus_user_ipc_start
    .global nexus_user_ipc_end
nexus_user_ipc_start:
    // Two handles come back packed into one word, the first in the high half.
    // A call that returns two values otherwise needs a user buffer, which needs
    // checking, for two integers.
    movl $5, %eax                       // Call::ChannelCreate
    syscall
    movq %rax, %r15
    movq %r15, %r12
    shrq $32, %r12                      // the writing end
    movl %r15d, %r13d                   // the reading end

    // Write on one end. The last two arguments say "no handles"; they are
    // registers like any other, so they are cleared rather than left to hold
    // whatever the previous call did.
    movl $6, %eax                       // Call::ChannelWrite
    movq %r12, %rdi
    leaq 1f(%rip), %rsi
    movq $(2f - 1f), %rdx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    cmpq $(2f - 1f), %rax
    jne 8f

    // And read it out of the other, into this process's data page.
    movl $7, %eax                       // Call::ChannelRead
    movq %r13, %rdi
    movabsq $0x600000, %rsi
    movl $256, %edx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    cmpq $(2f - 1f), %rax
    jne 8f

    // Say what came back, from the buffer rather than from the source, so the
    // log shows what crossed the channel and not what was sent.
    movl $1, %eax                       // Call::Log
    movabsq $0x600000, %rdi
    movq $(2f - 1f), %rsi
    syscall

    // A handle this process was never given must be refused. -3 is EBADF,
    // which is u64::MAX - 2.
    movl $9, %eax                       // Call::HandleRights
    movq $9999, %rdi
    syscall
    cmpq $-3, %rax
    jne 8f

    // Closing the reading end drops the last reference to it, which is what
    // the writing end sees as its peer going away.
    movl $8, %eax                       // Call::HandleClose
    movq %r13, %rdi
    syscall
    testq %rax, %rax
    jnz 8f

    movl $6, %eax                       // Call::ChannelWrite, again
    movq %r12, %rdi
    leaq 1f(%rip), %rsi
    movq $(2f - 1f), %rdx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    cmpq $-5, %rax                      // EPIPE, u64::MAX - 4
    jne 8f

    movl $1, %eax
    leaq 2f(%rip), %rdi
    movl $(3f - 2f), %esi
    syscall
    jmp 9f
8:
    movl $1, %eax
    leaq 3f(%rip), %rdi
    movl $(4f - 3f), %esi
    syscall
9:
    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    ud2

1:  .ascii "hello across a channel"
2:  .ascii "channel round trip, bad handle and closed peer all behaved"
3:  .ascii "FAILED: a channel system call did not behave as documented"
4:
nexus_user_ipc_end:
"#,
    options(att_syntax)
);

// The two programs that talk to each other.
//
// Both are given one end of a channel by the kernel before they start, as
// handle 1 -- the first thing in an empty table. Neither can name the other,
// and neither needs to: the authority to talk is the handle itself.
//
// What they do with it is the point. The client makes a *second* channel and
// sends one end of it down the first, so the conversation continues somewhere
// the kernel never arranged. That is what a handle in a message buys: a process
// can hand on authority it holds, and two processes can end up connected by
// something neither of them was born with.
//
// The handle array lives in the data page rather than in `.rodata`, because the
// kernel has to read the numbers out of writable memory the program filled in.
core::arch::global_asm!(
    r#"
    .section .rodata
    .p2align 4
    .global nexus_user_client_start
    .global nexus_user_client_end
nexus_user_client_start:
    // A channel of its own. The high half of the result is one end, the low
    // half the other.
    movl $5, %eax                       // Call::ChannelCreate
    syscall
    movq %rax, %r15
    movq %r15, %r14
    shrq $32, %r14                      // the end to keep
    movl %r15d, %r13d                   // the end to give away

    // Hand that end to the server, with a note saying what it is.
    movabsq $0x600100, %rbx
    movl %r13d, (%rbx)
    movl $6, %eax                       // Call::ChannelWrite
    movl $1, %edi
    leaq 1f(%rip), %rsi
    movq $(2f - 1f), %rdx
    movq %rbx, %r10                     // the handles to send
    movl $1, %r8d
    syscall
    testq %rax, %rax
    js 8f

    // And now talk on the new channel, which the kernel never introduced.
    movl $6, %eax
    movq %r14, %rdi
    leaq 2f(%rip), %rsi
    movq $(3f - 2f), %rdx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    testq %rax, %rax
    js 8f

    // Blocks until the server answers. The thread is off every run queue while
    // it waits, which is the point of the whole arrangement.
    movl $7, %eax                       // Call::ChannelRead
    movq %r14, %rdi
    movabsq $0x600000, %rsi
    movl $256, %edx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    // Errors come back near the top of the range, so the sign bit separates
    // them from any length a channel will carry.
    testq %rax, %rax
    js 8f
    movq %rax, %r12

    movl $1, %eax                       // Call::Log
    movabsq $0x600000, %rdi
    movq %r12, %rsi
    syscall

    // Closing now, rather than letting the process teardown do it, is what
    // lets the server find out promptly instead of at the next reaping.
    movl $8, %eax                       // Call::HandleClose
    movq %r14, %rdi
    syscall
    movl $8, %eax
    movl $1, %edi
    syscall
    jmp 9f
8:
    movl $1, %eax
    leaq 3f(%rip), %rdi
    movl $(4f - 3f), %esi
    syscall
9:
    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    ud2

1:  .ascii "here is a channel of my own"
2:  .ascii "a request from the client, on the channel it passed over"
3:  .ascii "FAILED: the client could not talk to the server"
4:
nexus_user_client_end:

    .global nexus_user_server_start
    .global nexus_user_server_end
    .p2align 4
nexus_user_server_start:
    movabsq $0x600100, %rbx

    // Wait for an introduction: a message carrying a handle to talk on.
    movl $7, %eax                       // Call::ChannelRead
    movl $1, %edi
    movabsq $0x600000, %rsi
    movl $256, %edx
    movq %rbx, %r10                     // where the handles should land
    movl $4, %r8d
    syscall
    testq %rax, %rax
    js 8f
    movq %rax, %r12
    movl %eax, %r15d                    // the length, in the low half
    shrq $32, %r12                      // the handle count, in the high half
    cmpq $1, %r12
    jne 8f

    movl $1, %eax                       // Call::Log
    movabsq $0x600000, %rdi
    movq %r15, %rsi
    syscall

    movl (%rbx), %r13d                  // the handle that arrived

    // Everything after this happens on a channel the kernel never gave either
    // of them.
2:
    movl $7, %eax
    movq %r13, %rdi
    movabsq $0x600000, %rsi
    movl $256, %edx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    cmpq $-5, %rax                      // EPIPE: the client has gone
    je 7f
    testq %rax, %rax
    js 8f
    movq %rax, %r14

    movl $1, %eax
    movabsq $0x600000, %rdi
    movq %r14, %rsi
    syscall

    movl $6, %eax                       // Call::ChannelWrite
    movq %r13, %rdi
    leaq 1f(%rip), %rsi
    movq $(3f - 1f), %rdx
    xorl %r10d, %r10d
    xorl %r8d, %r8d
    syscall
    testq %rax, %rax
    js 8f
    jmp 2b
7:
    movl $1, %eax
    leaq 3f(%rip), %rdi
    movl $(4f - 3f), %esi
    syscall
    jmp 9f
8:
    movl $1, %eax
    leaq 4f(%rip), %rdi
    movl $(5f - 4f), %esi
    syscall
9:
    // A status of zero, and it has to be written: `Exit` reads `rdi`, and
    // whatever a program happened to leave there would otherwise become
    // what its waiter is told about how it went.
    xorl %edi, %edi
    movl $0, %eax                       // Call::Exit
    syscall
    ud2

1:  .ascii "an answer from the server, on the channel it was handed"
3:  .ascii "server: the passed channel closed, so there is nothing left to answer"
4:  .ascii "FAILED: the server got an error it did not expect"
5:
nexus_user_server_end:
"#,
    options(att_syntax)
);

extern "C" {
    /// First byte of the program that exercises the system-call ABI.
    static nexus_user_abi_start: u8;
    /// One past its last byte.
    static nexus_user_abi_end: u8;
    /// First byte of the program that guards its own memory.
    static nexus_user_isolation_start: u8;
    /// One past its last byte.
    static nexus_user_isolation_end: u8;
    /// First byte of the program that exercises channels and handles.
    static nexus_user_ipc_start: u8;
    /// One past its last byte.
    static nexus_user_ipc_end: u8;
    /// First byte of the program that asks a question of another process.
    static nexus_user_client_start: u8;
    /// One past its last byte.
    static nexus_user_client_end: u8;
    /// First byte of the program that answers one.
    static nexus_user_server_start: u8;
    /// One past its last byte.
    static nexus_user_server_end: u8;
}

/// Why user mode could not be brought up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserError {
    /// No frame for a program, its stack or its data.
    OutOfMemory,
    /// A program does not fit the single page it is given.
    TooLarge(usize),
    /// An address space could not be created.
    Space(address_space::SpaceError),
    /// A mapping could not be created.
    Map(paging::MapError),
    /// The thread could not be started.
    Spawn(sched::SpawnError),
    /// The partition table could not be read.
    PartitionTable(fs::gpt::GptError),
    /// The disk has no filesystem to read a program from.
    NoFilesystem,
    /// The filesystem could not be read.
    Filesystem(fs::fat32::FatError),
    /// The file is not a program this kernel can load.
    Image(nexus_abi::elf::ElfError),
    /// The program names an interpreter, and it is not on this machine.
    ///
    /// Carries the path, because that is the whole of the useful answer: a
    /// program built for Linux almost always names
    /// `/lib64/ld-linux-x86-64.so.2`, and "put that file in the Linux root"
    /// is an instruction somebody can act on where "could not load" is not.
    NoInterpreter(alloc::string::String, u64),
    /// The interpreter is there and is not a loadable image.
    BadInterpreter(nexus_abi::elf::ElfError),
}

impl core::fmt::Display for UserError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::OutOfMemory => f.write_str("out of memory for a user process"),
            Self::TooLarge(size) => write!(f, "the user program is {size} bytes, more than a page"),
            Self::Space(error) => write!(f, "could not create an address space: {error}"),
            Self::Map(error) => write!(f, "could not map user memory: {error:?}"),
            Self::Spawn(error) => write!(f, "could not start the user thread: {error}"),
            Self::PartitionTable(error) => write!(f, "could not read the partition table: {error}"),
            Self::NoFilesystem => f.write_str("the disk has no EFI system partition"),
            Self::Filesystem(error) => write!(f, "could not read the filesystem: {error}"),
            Self::Image(error) => write!(f, "not a program this kernel can load: {error}"),
            Self::NoInterpreter(path, reason) => write!(
                f,
                "the program needs the interpreter {path}, which is not in the Linux root                  (error {})",
                *reason as i64
            ),
            Self::BadInterpreter(error) => {
                write!(f, "the interpreter is not a loadable image: {error}")
            }
        }
    }
}

/// One page of a program, copied out of the kernel image.
///
/// Copied rather than mapped where it lies: the blob is assembled into the
/// kernel image like everything else, and adding a user mapping over the frames
/// it already occupies would hand ring 3 whatever else shares those pages. A
/// frame allocated for it holds nothing else by construction, which is a fact
/// rather than an argument about the linker.
///
/// # Safety
///
/// `start` and `end` must bound a blob inside this image.
unsafe fn copy_program(start: usize, end: usize) -> Result<u64, UserError> {
    let size = end - start;
    if size > layout::PAGE_SIZE as usize {
        return Err(UserError::TooLarge(size));
    }

    let frame = memory::allocate_frame().ok_or(UserError::OutOfMemory)?;
    // SAFETY: the frame was just allocated, so nothing else refers to it, and
    // the source is this image's own read-only data. The rest of the page is
    // zeroed so a program that runs off its own end meets `add [rax], al` and
    // faults, rather than executing whatever the frame held last.
    unsafe {
        let destination = layout::phys_to_virt(frame) as *mut u8;
        core::ptr::write_bytes(destination, 0, layout::PAGE_SIZE as usize);
        core::ptr::copy_nonoverlapping(start as *const u8, destination, size);
    }
    Ok(frame)
}

/// Allocate a zeroed frame for user data.
fn zeroed_frame() -> Result<u64, UserError> {
    let frame = memory::allocate_frame().ok_or(UserError::OutOfMemory)?;
    // SAFETY: just allocated, so nothing else refers to it.
    unsafe {
        core::ptr::write_bytes(
            layout::phys_to_virt(frame) as *mut u8,
            0,
            layout::PAGE_SIZE as usize,
        );
    }
    Ok(frame)
}

/// Build a process around `program` and start its thread.
///
/// `data` is the contents of the page at [`DATA_BASE`], or nothing if the
/// program does not use one.
///
/// # Safety
///
/// Call with the heap, the frame allocator and the scheduler running.
unsafe fn spawn_process(
    name: &str,
    program: (usize, usize),
    identifier: u64,
    data: Option<&[u8]>,
    endowment: Option<(ipc::Object, ipc::Rights)>,
) -> Result<Arc<address_space::AddressSpace>, UserError> {
    let space = address_space::AddressSpace::new().map_err(UserError::Space)?;

    // SAFETY: the bounds come from this image's own symbols.
    let code = unsafe { copy_program(program.0, program.1) }?;
    let stack = zeroed_frame()?;

    // The identifier goes at the very top of the stack, where the program finds
    // it under its initial `rsp`. A stack is the one page a process cannot be
    // sharing with another and still be running at all, which is what makes it
    // the right place for the one value the isolation test must not have in
    // common.
    // SAFETY: the frame was just allocated and is reachable through the direct
    // map; the offset is inside it.
    unsafe {
        let top = layout::phys_to_virt(stack) + layout::PAGE_SIZE;
        core::ptr::write_volatile((top - INITIAL_STACK_OFFSET) as *mut u64, identifier);
    }

    // Read-only and executable. Nothing in ring 3 may write its own code, which
    // is the one protection that costs nothing here and would take work to
    // give up.
    //
    // SAFETY: the frames are owned by this process and the addresses are in the
    // user half, which nothing else maps in this space.
    unsafe {
        space
            .map(CODE_BASE, code, paging::USER)
            .map_err(UserError::Map)?;
        space
            .map(
                STACK_TOP - layout::PAGE_SIZE,
                stack,
                paging::USER | paging::WRITABLE | paging::NO_EXECUTE,
            )
            .map_err(UserError::Map)?;
    }

    if let Some(contents) = data {
        let frame = data_frame(contents)?;
        // SAFETY: as above.
        unsafe {
            space
                .map(
                    DATA_BASE,
                    frame,
                    paging::USER | paging::WRITABLE | paging::NO_EXECUTE,
                )
                .map_err(UserError::Map)?;
        }
    }

    let root = space.root();
    let space = Arc::new(space);
    let process = crate::process::Process::new(name, Arc::clone(&space));
    let id = process.id;

    // Whatever the kernel decided this process may reach, handed over before it
    // runs. A process starts with exactly the authority it was given and no way
    // to ask for more, which is the whole of what a capability system means at
    // the moment a process begins.
    if let Some((object, rights)) = endowment {
        let handle = process.handles.insert(object, rights);
        kprintln!("[user] process {id} \"{name}\" starts holding handle {handle}");
    }

    sched::spawn_user(name, CODE_BASE, STACK_TOP - INITIAL_STACK_OFFSET, process)
        .map_err(UserError::Spawn)?;

    kprintln!("[user] process {id} \"{name}\" in address space {root:#x}");
    Ok(space)
}

/// The one data frame every process gets in the shared-page injection build.
#[cfg(feature = "inject-shared-user-page")]
static SHARED_DATA_FRAME: crate::sync::IrqSpinLock<Option<u64>> =
    crate::sync::IrqSpinLock::new(None);

/// Fill a frame with a program's data page.
///
/// In the shared-page injection build every process is handed the *same* frame,
/// which is what having no address-space separation would look like from inside
/// a program. See the feature's note in Cargo.toml.
#[cfg(feature = "inject-shared-user-page")]
fn data_frame(contents: &[u8]) -> Result<u64, UserError> {
    let mut slot = SHARED_DATA_FRAME.lock();
    let frame = match *slot {
        Some(frame) => frame,
        None => {
            let frame = zeroed_frame()?;
            *slot = Some(frame);
            frame
        }
    };
    // SAFETY: the frame is reachable through the direct map and the length is
    // bounded by the callers that build these.
    unsafe {
        core::ptr::copy_nonoverlapping(
            contents.as_ptr(),
            layout::phys_to_virt(frame) as *mut u8,
            contents.len().min(layout::PAGE_SIZE as usize),
        );
    }
    Ok(frame)
}

/// Fill a frame with a program's data page.
#[cfg(not(feature = "inject-shared-user-page"))]
fn data_frame(contents: &[u8]) -> Result<u64, UserError> {
    let frame = zeroed_frame()?;
    // SAFETY: just allocated, and the length is checked against the page size
    // by the callers that build these.
    unsafe {
        core::ptr::copy_nonoverlapping(
            contents.as_ptr(),
            layout::phys_to_virt(frame) as *mut u8,
            contents.len().min(layout::PAGE_SIZE as usize),
        );
    }
    Ok(frame)
}

/// Lay out the data page the isolation program expects.
///
/// Eight unused bytes, eight of scratch for the program to write into and read
/// back, eight of message length, and then the message. The program never
/// learns any of this from the kernel at run time; the layout *is* the
/// interface. The identifier is deliberately not here — it goes on the stack,
/// so that it stays private even when this page does not.
fn isolation_data(message: &str) -> [u8; 128] {
    let mut page = [0u8; 128];
    page[16..24].copy_from_slice(&(message.len() as u64).to_le_bytes());
    page[24..24 + message.len()].copy_from_slice(message.as_bytes());
    page
}

/// Bring up user mode: one process per program, each in its own address space.
///
/// # Safety
///
/// Call once, with the heap and the scheduler running.
pub unsafe fn start() -> Result<(), UserError> {
    let abi = (
        core::ptr::addr_of!(nexus_user_abi_start) as usize,
        core::ptr::addr_of!(nexus_user_abi_end) as usize,
    );
    let isolation = (
        core::ptr::addr_of!(nexus_user_isolation_start) as usize,
        core::ptr::addr_of!(nexus_user_isolation_end) as usize,
    );
    let channels = (
        core::ptr::addr_of!(nexus_user_ipc_start) as usize,
        core::ptr::addr_of!(nexus_user_ipc_end) as usize,
    );
    let client = (
        core::ptr::addr_of!(nexus_user_client_start) as usize,
        core::ptr::addr_of!(nexus_user_client_end) as usize,
    );
    let server = (
        core::ptr::addr_of!(nexus_user_server_start) as usize,
        core::ptr::addr_of!(nexus_user_server_end) as usize,
    );

    // The first program that is a *file*. Everything else here is assembled
    // into the kernel and copied into a page; this one is read off a
    // filesystem, which is the difference between running user code and running
    // programs. Reported rather than fatal: a machine with no disk still boots.
    //
    // SAFETY: the heap, the scheduler and the block device are all running.
    if drivers::virtio_blk::is_present() {
        // Whatever Linux runtime this disk carries, put where a Linux program
        // will look for it. Before anything is started, because a dynamically
        // linked program that runs before its interpreter is installed does not
        // start.
        install_linux_runtime();

        // SAFETY: the scheduler is running.
        let spawner = unsafe { start_spawn_service() }?;
        // SAFETY: as above, and the block device is up.
        if let Err(error) =
            unsafe { start_from_disk("BIN/INIT.ELF", "init", &init_endowments(spawner)) }
        {
            kprintln!("[user] could not start init from disk: {error}");
        }

        // And the compositor, which is where the display goes. Everything on
        // screen so far was drawn by whoever could reach the framebuffer -- the
        // kernel, because it has it. From here a process has it, and everything
        // else that draws goes through that process.
        //
        // SAFETY: as above, with the display up.
        let compositor_spawner = unsafe { start_spawn_service() }?;
        if let Err(error) = unsafe { start_compositor(compositor_spawner) } {
            kprintln!("[user] could not start the compositor: {error}");
        }
    }

    // SAFETY: the heap, the frame allocator and the scheduler are all running.
    let (alpha, beta) = unsafe {
        spawn_process("abi", abi, 0, None, None)?;

        // A data page it uses as a receive buffer rather than as a message.
        spawn_process("ipc", channels, 0, Some(&[0u8; 128]), None)?;

        // Two processes that can only reach each other, and only through the
        // one thing the kernel handed each of them. Neither can name the
        // other; the handle is the introduction and the authority at once.
        let (to_server, to_client) = ipc::Endpoint::pair();
        spawn_process(
            "server",
            server,
            0,
            Some(&[0u8; 128]),
            Some((ipc::Object::Channel(to_client), ipc::Rights::ALL)),
        )?;
        spawn_process(
            "client",
            client,
            0,
            Some(&[0u8; 128]),
            Some((ipc::Object::Channel(to_server), ipc::Rights::ALL)),
        )?;

        // Two processes with identical virtual layouts and different contents.
        // Both write their own identifier to the same address, over and over,
        // and check it back. If they shared a page the check would fail almost
        // at once, which is what makes this a test of isolation and not of
        // whether two programs can run.
        (
            spawn_process(
                "alpha",
                isolation,
                1,
                Some(&isolation_data("process alpha kept its own memory")),
                None,
            )?,
            spawn_process(
                "beta",
                isolation,
                2,
                Some(&isolation_data("process beta kept its own memory")),
                None,
            )?,
        )
    };

    // The same claim the two programs will make about themselves, checked from
    // the other side of the boundary before either of them has run. The
    // programs can only report what they observe; the page tables can be asked
    // directly, and if these ever agreed the user-side test would be watching
    // for something that had already happened.
    match (alpha.translate(DATA_BASE), beta.translate(DATA_BASE)) {
        (Some(first), Some(second)) if first != second => kprintln!(
            "[user] alpha and beta both map {DATA_BASE:#x}, to {first:#x} and {second:#x}"
        ),
        (Some(first), Some(_)) => kprintln!(
            "[user] FAILED: alpha and beta both map {DATA_BASE:#x} to {first:#x}, the same frame"
        ),
        _ => kprintln!("[user] FAILED: a process has no data page at {DATA_BASE:#x}"),
    }

    let (created, destroyed) = address_space::statistics();
    kprintln!("[user] {created} address spaces created, {destroyed} destroyed");
    Ok(())
}

/// The service end of each spawn channel, held by the thread that answers on it.
///
/// A slot per service rather than one place, because there is more than one
/// now: `init` has a spawner and so does the compositor, and they must not be
/// the same channel -- a compositor that could be asked for programs on
/// `init`'s behalf is a compositor answering for somebody else.
///
/// It was one place, and that was a race with a very confusing shape. Starting
/// the second service overwrote the first before the first thread had read it,
/// so both threads served the *same* endpoint and the other channel had nobody
/// answering on it. Whoever was waiting for a reply waited forever, and which
/// of the two it was depended on how the two threads were scheduled.
static SPAWN_SERVICES: crate::sync::IrqSpinLock<[Option<Arc<ipc::Endpoint>>; MAX_SERVICES]> =
    crate::sync::IrqSpinLock::new([None, None, None, None]);

/// How many spawn services there may be.
const MAX_SERVICES: usize = 4;

/// Which slot the next service takes.
static NEXT_SERVICE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Longest program path the spawn service will accept.
///
/// A bound rather than a trust: the path arrives from a process that need not
/// be cooperating, and every byte of it is used to walk a filesystem.
const MAX_PATH: usize = 64;

/// Answer requests to start a program.
///
/// This is what makes process creation something a *process* can ask for
/// without the kernel trusting it to be allowed. There is no system call to
/// create a process; there is a channel, and holding one end of it is the
/// authority. A process that was never given that handle cannot ask, and there
/// is no name it could use instead — which is the whole argument for handles
/// over a global namespace, made concrete.
///
/// The reply carries a handle to a channel connected to whatever was started,
/// so the asker gets a way to talk to it and not merely a yes.
fn spawn_service(slot: usize) {
    // The slot is this thread's own, given to it when it was started, so no
    // second service can take its endpoint away between the two.
    let endpoint = SPAWN_SERVICES.lock().get(slot).and_then(Clone::clone);
    let Some(endpoint) = endpoint else {
        return;
    };

    loop {
        // Blocks. When this returns nothing, every process that could ask has
        // gone, and so has the reason for this thread to exist.
        let Some(request) = endpoint.receive() else {
            kprintln!("[spawn] no one left to ask; the spawn service is stopping");
            return;
        };

        let (text, handles) = handle_spawn_request(&request.bytes, request.handles);
        if let Err(error) = endpoint.send(text.as_bytes(), handles) {
            kprintln!("[spawn] could not reply: {error}");
        }
    }
}

/// Do one request, and say what happened.
///
/// One reply, carrying both the text and the channel, because they are one
/// answer: a caller that had to read two messages to learn one thing would have
/// to know how many to expect, and a refusal sends fewer than a success.
///
/// The text is what the asker logs, so it is written for someone reading a boot
/// log rather than for a program to parse. A program that needs to know whether
/// it worked has the handle or does not.
///
/// # What `lent` is for
///
/// Whatever the asker attached to its request. Those objects become the new
/// program's, numbered from two in the order they arrived -- handle one is
/// always the channel back to whoever started it.
///
/// This is how a program gets somewhere to write. Until it existed, a program
/// could only reach the boot log, so anything a person was meant to read had to
/// be *inside* the terminal: `ls` was a function in the shell rather than a
/// program, because a program had nowhere to put its output. A caller that
/// attaches one end of a channel as the first lent handle has given the new
/// program a standard output, and one that attaches a second has given it a
/// standard input -- and those two conventions are all a pipe is.
///
/// The kernel does not invent either of them. A program started with nothing
/// attached has nowhere to write, which is the truth and is what `print` says.
fn handle_spawn_request(
    request: &[u8],
    lent: alloc::vec::Vec<ipc::Handle>,
) -> (alloc::string::String, alloc::vec::Vec<ipc::Handle>) {
    use alloc::format;
    use alloc::vec::Vec;

    // A path, and after a zero byte whatever the asker wants the new program to
    // be told. Arguments are not a separate mechanism here: they are the first
    // message on the channel the program is given, sent by the kernel on the
    // asker's behalf because the asker does not have that channel until the
    // reply comes back -- and a program that had to wait for its arguments
    // until after it had started would have started without them.
    let split = request.iter().position(|byte| *byte == 0);
    let (path, arguments) = match split {
        Some(at) => (&request[..at], Some(&request[at + 1..])),
        // No zero byte at all is a caller that is not using arguments, which is
        // not the same as a caller passing none. The difference decides whether
        // a message is sent below, and it matters: a program that reads its
        // arguments first blocks for ever if nothing is sent, and a program that
        // expects its first message to be a *reply* is broken by one that is.
        None => (request, None),
    };

    if path.len() > MAX_PATH {
        return (
            format!("refused: a path of {} bytes is too long", path.len()),
            Vec::new(),
        );
    }
    if arguments.is_some_and(|bytes| bytes.len() > ipc::MAX_MESSAGE) {
        return (
            format!(
                "refused: {} bytes of argument is too much",
                arguments.map_or(0, <[u8]>::len)
            ),
            Vec::new(),
        );
    }
    let Ok(path) = core::str::from_utf8(path) else {
        return (
            alloc::string::String::from("refused: the path is not text"),
            Vec::new(),
        );
    };

    // A program built for something else is asked for by saying so. Nothing in
    // an executable distinguishes a static Linux binary from a NexusOS one --
    // both are ET_EXEC, EM_X86_64, ELFOSABI_SYSV with no interpreter -- so the
    // asker says which, and a caller that says nothing gets this system's own
    // interface. Guessing would mean occasionally reading a program's first
    // system call as a completely different request.
    //
    // `linux32:` is a third answer and not a variant of the second: a
    // thirty-two bit program is a different image format, a different
    // system-call table and a different code segment. Nothing in the file says
    // which interface it speaks -- the *class* byte says how wide it is, and
    // the loader checks that against what was asked for, so a mismatch is
    // refused rather than loaded the wrong way.
    let (personality, path) = match path.strip_prefix("linux32:") {
        Some(rest) => (crate::process::Personality::Linux32, rest),
        None => match path.strip_prefix("linux:") {
            Some(rest) => (crate::process::Personality::Linux, rest),
            None => match path.strip_prefix("win:") {
                Some(rest) => (crate::process::Personality::WinNt, rest),
                None => (crate::process::Personality::Nexus, path),
            },
        },
    };

    // A channel between the asker and whatever is about to run. Both ends are
    // made here because the kernel is the only thing that can hand one to a
    // process that does not exist yet.
    let (to_child, to_parent) = ipc::Endpoint::pair();

    // That channel first, so handle one means the same thing in every program
    // on this machine, and then whatever the asker lent -- with the rights it
    // lent them at, never more. A caller cannot hand on what it does not hold:
    // the rights on a handle it sends are the rights it had, checked when the
    // message was sent rather than here.
    let mut endowments = alloc::vec![(ipc::Object::Channel(to_parent), ipc::Rights::ALL)];
    let lent_count = lent.len();
    for handle in lent {
        endowments.push((handle.object, handle.rights));
    }

    // SAFETY: the heap, the scheduler and the block device are all running;
    // this thread does nothing else while it loads.
    let result = unsafe { start_from_disk_as(path, "spawned", &endowments, personality) };

    match result {
        Ok(completion) => {
            let id = completion.id;

            // The arguments go down the channel before its other end is handed
            // over, so they are already waiting when the program makes its
            // first read -- and before the asker can send anything of its own,
            // so a program can rely on its arguments being the first thing it
            // hears and not merely an early one.
            //
            // Sent even when they are empty, as long as the caller asked for
            // arguments at all. A program whose arguments are optional still
            // reads them first, and if nothing were sent it would block for
            // ever on a message that was never coming -- which is exactly what
            // `ls` did the first time it ran with no arguments.
            if let Some(arguments) = arguments {
                if let Err(error) = to_child.send(arguments, Vec::new()) {
                    kprintln!("[spawn] could not give {id} its arguments: {error}");
                }
            }

            if lent_count == 0 {
                kprintln!("[spawn] started {id} from {path} at a process's request");
            } else {
                kprintln!(
                    "[spawn] started {id} from {path} at a process's request, \
                     and lent it {lent_count} thing{}",
                    if lent_count == 1 { "" } else { "s" }
                );
            }
            // Two handles, in a fixed order: the channel to talk to it, and the
            // process to wait for it. Both go back with the one reply, because
            // they are one answer -- an introduction and an undertaking to say
            // when it is over.
            (
                format!("started {id}"),
                alloc::vec![
                    ipc::Handle {
                        object: ipc::Object::Channel(to_child),
                        rights: ipc::Rights::ALL,
                    },
                    ipc::Handle {
                        object: ipc::Object::Process(completion),
                        rights: ipc::Rights::ALL,
                    },
                ],
            )
        }
        Err(error) => (format!("refused: {error}"), Vec::new()),
    }
}

/// Start the spawn service, and return the end a process should be given.
///
/// # Safety
///
/// Call once, with the scheduler running.
unsafe fn start_spawn_service() -> Result<Arc<ipc::Endpoint>, UserError> {
    let slot = NEXT_SERVICE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    // More services than slots is a mistake in this file rather than a
    // condition to handle, so it is reported and refused rather than made to
    // work by growing something.
    if slot >= MAX_SERVICES {
        kprintln!("[spawn] no slot left for another spawn service");
        return Err(UserError::NoFilesystem);
    }

    let (service, client) = ipc::Endpoint::pair();
    SPAWN_SERVICES.lock()[slot] = Some(service);

    sched::spawn(
        "spawn",
        sched::thread::Priority::Normal,
        spawn_service,
        slot,
    )
    .map_err(UserError::Spawn)?;

    Ok(client)
}

/// Hand the display to a process, and let it hand out surfaces.
///
/// The framebuffer is memory the firmware chose, so it is *described* to a
/// memory object rather than allocated for one, and the object does not free it
/// when the last handle goes: those frames are the display, and handing them
/// back to the page allocator would hand out the display with them.
///
/// The rectangle it may use, and the shape of the framebuffer, go with the
/// handle as eight little-endian numbers. Nothing is left to be discovered: a
/// program that guessed the stride would draw a diagonal smear on the first
/// machine whose scanlines are padded.
///
/// It is also given an end of the spawn service, because a compositor with no
/// way to start a client is a compositor with nothing to composite. That is two
/// pieces of authority and they are separable on purpose -- the display and the
/// right to ask for programs are different things, and a program that needed
/// only one would be given only one.
///
/// # Safety
///
/// Call once, with the display, the scheduler and the block device running.
unsafe fn start_compositor(spawner: Arc<ipc::Endpoint>) -> Result<(), UserError> {
    let Some(info) = crate::display::geometry() else {
        return Ok(());
    };
    let Some((x, y, width, height)) = crate::display::unclaimed_region() else {
        return Ok(());
    };

    // SAFETY: the firmware reported this region and the bootloader mapped it;
    // it stays valid for the life of the system, and handing it to a process is
    // the point.
    let Some(memory) = (unsafe { ipc::MemoryObject::borrowed(info.phys_addr, info.size as usize) })
    else {
        kprintln!("[user] the framebuffer is not shaped like something a process can map");
        return Ok(());
    };

    let (service, client) = ipc::Endpoint::pair();

    // Keys go to it too, so that deciding which program a keystroke is for is
    // its decision and not the kernel's. The kernel goes on showing what was
    // typed on its own panel; what crosses here is a copy.
    let (keys_here, keys_there) = ipc::Endpoint::pair();

    // And the pointer, on a channel of its own rather than mixed in with the
    // keys. Two devices, two streams: a compositor that had to tell them apart
    // by the length of a message would be one format change away from routing a
    // keystroke as a movement.
    let (pointer_here, pointer_there) = ipc::Endpoint::pair();

    // The directory the system's own settings live in. The compositor does not
    // read it: what it does is *pass it on* to the program that does, which is
    // the setup wizard on a machine that has never been configured and the
    // desktop afterwards. A handle that is only ever forwarded is still the
    // authority to forward it, and that is deliberate -- the alternative is
    // every program that wants a setting asking the kernel for the filesystem,
    // which is ambient authority with extra steps.
    let settings = match fs::store::directory("system") {
        Ok(node) => Some(node),
        Err(error) => {
            kprintln!("[user] the compositor gets no settings directory: {error}");
            None
        }
    };

    // And the network, held for the same reason as the settings directory: to
    // pass on. The compositor does not open a connection and has no business
    // doing so; what it has is the authority to give the network to a program
    // whose business it is, which on this machine is the browser. A compositor
    // that could not would be a machine where nothing started from the desktop
    // could ever reach the wire.
    let network = crate::net::service::endpoint();

    // And the filesystem, held for the same reason and read no more than the
    // others: to pass on. The terminal is the program that needs it -- a shell
    // with no files is a prompt and nothing else -- and the compositor is what
    // starts a terminal when somebody presses the button for one.
    //
    // This is the widest authority the compositor is given, and it is worth
    // saying why it is acceptable: a compositor that could not lend the
    // filesystem would be a machine where nothing started from the desktop
    // could open a file, and the alternative -- every program asking the kernel
    // for the filesystem by name -- is ambient authority with more steps.
    // And the speaker, on the same terms as the rest: held to pass on. A
    // compositor that made a noise of its own would be a compositor with an
    // opinion about when a machine should beep, which is a decision for
    // whatever the person is using and not for the thing drawing the windows.
    let sound = crate::sound::endpoint();

    // And what the machine is doing: how much memory there is, how many
    // processors, how many processes. Held to pass on like everything else, and
    // separate from the rest for a reason that is not obvious -- it is the one
    // endowment that says something about the *person* using the machine
    // rather than about what a program may do to it, so it should be possible
    // to lend a program everything else and not this.
    let machine = crate::machine::endpoint();

    // And the one that stops the machine. Last, and held to pass on like the
    // rest: a compositor that could turn the machine off by itself would be a
    // compositor with an opinion about when somebody has finished, which is not
    // a decision anything drawing windows should be making.
    let power = crate::power::endpoint();

    // And removable drives. Held on the same terms as the rest: the compositor
    // reads nothing through it and hands it to whichever window is for looking
    // at files, which is a decision made here by the program that holds it
    // rather than something a window could help itself to.
    let removable = crate::removable::endpoint();

    let filesystem = match fs::store::root() {
        Ok(node) => Some(node),
        Err(error) => {
            kprintln!("[user] the compositor gets no filesystem to lend: {error}");
            None
        }
    };

    // In this order, because the program names them by the numbers they get:
    // the channel the display arrives on, the one it asks for clients on, the
    // two that carry keys and pointer movements, the settings directory, the
    // network, the filesystem, the speaker, what the machine is doing, and what
    // stops it.
    let mut endowments = alloc::vec![
        (ipc::Object::Channel(client), ipc::Rights::ALL),
        (ipc::Object::Channel(spawner), ipc::Rights::ALL),
        (ipc::Object::Channel(keys_there), ipc::Rights::ALL),
        (ipc::Object::Channel(pointer_there), ipc::Rights::ALL),
    ];
    // Pushed before the network so that the numbers do not move when a machine
    // has no settings directory: the settings are always there in practice --
    // `store::directory` makes one -- and a layout that depended on that would
    // be a layout that breaks the first time it is not.
    if let Some(settings) = settings {
        endowments.push((ipc::Object::Node(settings), ipc::Rights::ALL));
    } else {
        // A placeholder with no rights, so that the network keeps its number on
        // a machine whose store could not be read. Everything the compositor
        // tries with it is refused, which is the truth about such a machine.
        endowments.push((
            ipc::Object::Channel(ipc::Endpoint::pair().0),
            ipc::Rights::from_bits(0),
        ));
    }
    endowments.push((ipc::Object::Channel(network), ipc::Rights::ALL));
    if let Some(filesystem) = filesystem {
        endowments.push((ipc::Object::Node(filesystem), ipc::Rights::ALL));
    } else {
        endowments.push((
            ipc::Object::Channel(ipc::Endpoint::pair().0),
            ipc::Rights::from_bits(0),
        ));
    }
    endowments.push((ipc::Object::Channel(sound), ipc::Rights::ALL));
    endowments.push((ipc::Object::Channel(machine), ipc::Rights::ALL));
    endowments.push((ipc::Object::Channel(power), ipc::Rights::ALL));
    // Last, so that adding it does not move the numbers of everything before
    // it -- a program names its handles by position, and inserting one in the
    // middle would silently give every later one a different meaning.
    endowments.push((ipc::Object::Channel(removable), ipc::Rights::ALL));

    // SAFETY: as above.
    unsafe {
        start_from_disk("BIN/COMP.ELF", "compositor", &endowments)?;
    }
    crate::input::route_to(keys_here);
    crate::drivers::mouse::route_to(pointer_here);

    // Whether this machine has ever been set up. Decided here because the
    // kernel is the only thing that can read the store before any program runs,
    // and it is one bit rather than a copy of the settings: what the setting
    // *says* is the business of whoever displays it.
    let configured = is_configured();

    let mut message = [0u8; 40];
    for (index, value) in [
        x,
        y,
        width,
        height,
        info.stride,
        info.bytes_per_pixel,
        info.width,
        info.height,
        u32::from(configured),
        accent_colour(),
    ]
    .iter()
    .enumerate()
    {
        message[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }

    let handle = ipc::Handle {
        object: ipc::Object::Memory(memory),
        rights: ipc::Rights::ALL,
    };
    if let Err(error) = service.send(&message, alloc::vec![handle]) {
        kprintln!("[user] could not hand the screen to the compositor: {error}");
        return Ok(());
    }

    // From here the kernel draws nothing. Said after the message rather than
    // before it, so that the screen is never unowned: the compositor has the
    // framebuffer by the time this stops the thread that was using it.
    crate::display::hand_over();

    kprintln!(
        "[user] handed a {width}x{height} rectangle at ({x}, {y}) to a process, \
         machine {}",
        if configured {
            "already set up"
        } else {
            "not yet set up"
        }
    );

    // Kept so the channel does not close the moment this returns, which the
    // compositor would see as its parent going away before it had drawn.
    *COMPOSITOR.lock() = Some(service);
    Ok(())
}

/// The kernel's end of the compositor's channel, held open for its lifetime.
///
/// Nothing reads from it. It exists so the compositor's end stays open: an
/// endpoint whose peer has gone reports as closed, and a compositor that saw
/// that would conclude the display had been taken back.
static COMPOSITOR: crate::sync::IrqSpinLock<Option<Arc<ipc::Endpoint>>> =
    crate::sync::IrqSpinLock::new(None);

/// Where a program loaded from disk gets its stack.
///
/// Above anything a link script puts an image at, and below the halfway line by
/// a long way. One page, which is enough for a program that does not recurse
/// and is the right amount to notice when one does.
const DISK_STACK_TOP: u64 = 0x0000_0000_0100_0000;

/// How many pages of it.
///
/// Four. One was what a program that draws a gradient needs and is not what a
/// program that indexes a directory needs; the fault it caused was a write just
/// below the stack, which says nothing about what asked for it. Below the lowest
/// page nothing is mapped, so an overflow is still a fault and not a program
/// quietly writing over something else.
const DISK_STACK_PAGES: usize = 4;

/// And how many for a program built for Linux.
///
/// Thirty-two, which is a hundred and twenty-eight kilobytes. A dynamic linker
/// resolves symbols recursively across every library a program names, and does
/// it before the program has had a chance to ask for anything, so its stack use
/// is not something the program can be blamed for or can control. Four pages is
/// what a Nexus program that draws needs; it is not what `ld.so` needs, and the
/// difference is a fault at an address just below the stack with nothing to say
/// which of the two worlds it came from.
const LINUX_STACK_PAGES: usize = 32;

/// The i386 glibc startup and `clone3` path can use more than 128 KiB of stack
/// before the first application thread begins; keep that range mapped too.
const LINUX32_STACK_PAGES: usize = 128;

/// Where a thirty-two bit program's stack goes.
///
/// Just under three gigabytes, which is where Linux puts one on i386 and is as
/// high as a thirty-two bit stack pointer can usefully be. It cannot share
/// [`DISK_STACK_TOP`]: that is sixteen megabytes up, and an i386 executable is
/// linked at `0x08048000` -- a hundred and thirty-four megabytes up -- so a
/// stack there would be *below* the program rather than above it, and the first
/// thing to grow would run into nothing.
const LINUX32_STACK_TOP: u64 = 0xBFFF_F000;

/// Where a position-independent Linux executable is put.
///
/// An `ET_DYN` executable names no addresses of its own, so something has to
/// choose, and the choice is only constrained by not colliding with the stack
/// below it, the interpreter above it, or the region `mmap` hands out. This is
/// the address Linux itself uses when address-space randomisation is off, which
/// makes a program's own reports of where it is comparable with a report from a
/// Linux machine.
const LINUX_EXECUTABLE_BASE: u64 = 0x0000_5555_5555_4000;

/// And where its interpreter is put.
///
/// Above the executable and above everything `mmap` hands out, because the
/// interpreter is the one image whose address the program is *told* -- it
/// arrives as `AT_BASE` -- and a number a program is told should not be one
/// that moves for reasons the program cannot see.
const LINUX_INTERPRETER_BASE: u64 = 0x0000_7F00_0000_0000;

/// Put whatever Linux runtime is staged on the EFI partition into the Linux
/// root, where a translated program will look for it.
///
/// # Why there has to be a step like this at all
///
/// A dynamically linked Linux program names its interpreter by an absolute
/// path -- `/lib64/ld-linux-x86-64.so.2`, almost always -- and that path is
/// resolved in the Linux root, which is `linux/` in this machine's own store.
/// Nothing puts anything there. The build stages programs on the EFI partition,
/// which is a different filesystem that a translated program cannot see and
/// should not be able to: it holds this system's own kernel and programs.
///
/// So the two have to be connected somewhere, and this is the somewhere. It is
/// the smallest form of what a package installer will eventually do, and it is
/// deliberately not a special case for one file: the list is on the disk.
///
/// # The list
///
/// `BIN/LINUX.LST` on the EFI partition, one line per file, each line a source
/// path on that partition and a destination path in the Linux root separated by
/// whitespace. Blank lines and lines beginning `#` are ignored. A file that is
/// already installed is left alone, so this costs one directory lookup per line
/// on every boot after the first rather than rewriting the runtime each time.
///
/// `BIN` rather than the root of the partition because that is the one
/// directory the build stages into, and a list that lived somewhere else would
/// be a second place to remember.
///
/// Nothing here is fatal. A machine with no list has no Linux runtime, which is
/// a machine on which a dynamically linked program will not start and says so
/// by name when one is asked for.
fn ensure_linux_directory(
    path: &str,
) -> Result<alloc::sync::Arc<fs::store::Node>, fs::store::StoreError> {
    let mut current = fs::store::root()?;
    for component in path.split('/').filter(|part| !part.is_empty()) {
        let next = match fs::store::open_child(&current, component) {
            Ok(node) if node.is_directory() => node,
            Ok(_) => return Err(fs::store::StoreError::Fs(fs::nexusfs::FsError::WrongKind)),
            Err(fs::store::StoreError::Fs(fs::nexusfs::FsError::NotFound)) => {
                fs::store::create_child(&current, component, true)?
            }
            Err(error) => return Err(error),
        };
        current = next;
    }
    Ok(current)
}

/// Install Valve's expected persistent bootstrap links without replacing user data.
fn prepare_steam_links() -> Result<(), fs::store::StoreError> {
    for (path, target) in [
        ("/root/.steam/steam", "/usr/lib/steam"),
        ("/root/.steam/root", "/usr/lib/steam"),
        ("/root/.steam/bin32", "/usr/lib/steam/ubuntu12_32"),
        ("/root/.steam/bin64", "/usr/lib/steam/ubuntu12_64"),
        ("/root/.steam/sdk32", "/usr/lib/steam/linux32"),
        ("/root/.steam/sdk64", "/usr/lib/steam/linux64"),
        ("/root/.steam/bin", "/root/.steam/bin32"),
    ] {
        let (parent_path, name) = path.rsplit_once('/').expect("absolute link path");
        let parent = ensure_linux_directory(parent_path)?;
        match fs::store::open_child(&parent, name) {
            Ok(link) if link.is_symlink() && fs::store::read_link(&link)?.as_str() == target => {}
            Ok(_) => return Err(fs::store::StoreError::Fs(fs::nexusfs::FsError::Exists)),
            Err(fs::store::StoreError::Fs(fs::nexusfs::FsError::NotFound)) => {
                fs::store::create_link(&parent, name, target)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn install_linux_runtime() {
    const LIST: &str = "BIN/LINUX.LST";

    let Ok(partitions) = fs::gpt::read() else {
        return;
    };
    let Some(esp) = partitions.iter().find(|partition| partition.is_esp()) else {
        return;
    };
    let Ok(volume) = fs::fat32::Volume::mount(esp.first_lba) else {
        return;
    };
    let Ok(list) = volume.read_file(LIST) else {
        // No list is the ordinary case for a machine that ships no Linux
        // runtime, so it is not worth a line in the log.
        return;
    };
    let Ok(list) = alloc::string::String::from_utf8(list) else {
        kprintln!("[linux] {LIST} is not text; no runtime installed");
        return;
    };

    let mut installed = 0usize;
    if let Err(reason) = crate::compat::linux_files::prepare_root() {
        kprintln!(
            "[linux] cannot prepare temporary directory: error {}",
            reason as i64
        );
        return;
    }
    for line in list.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((from, to)) = line.split_once(char::is_whitespace) else {
            kprintln!("[linux] {LIST}: {line:?} does not name a source and a destination");
            continue;
        };
        let to = to.trim();
        if crate::compat::linux_files::exists(to) {
            continue;
        }
        match crate::compat::linux_files::install_from_fat(&volume, from.trim(), to) {
            Ok(bytes) => {
                kprintln!("[linux] installed {bytes} bytes at {to}");
                installed += 1;
            }
            Err(fs::fat32::CopyError::Read(error)) => {
                kprintln!("[linux] {LIST}: cannot read {from}: {error}");
            }
            Err(fs::fat32::CopyError::Write(reason)) => {
                kprintln!("[linux] cannot install {to}: error {}", reason as i64);
            }
        }
    }
    if installed > 0 {
        kprintln!("[linux] {installed} file(s) of Linux runtime installed into the Linux root");
    }
    if crate::compat::linux_files::exists("/usr/lib/steam/ubuntu12_32/steam") {
        match prepare_steam_links() {
            Ok(()) => {
                kprintln!("[linux] prepared Valve Steam bootstrap data links under /root/.steam")
            }
            Err(error) => {
                kprintln!("[linux] could not prepare Valve Steam bootstrap links: {error:?}")
            }
        }
    }
}

/// Read a program from the filesystem and start it in a process of its own.
///
/// This is the difference between a system that can run user code and one that
/// can run *programs*. Everything in ring 3 before this was assembled into the
/// kernel and copied into a page; this is an ELF file on a disk, built as its
/// own binary, loaded into an address space that did not exist a moment ago.
///
/// # Safety
///
/// Call with the heap, the scheduler and the block device running.
pub unsafe fn start_from_disk(
    path: &str,
    name: &str,
    endowments: &[(ipc::Object, ipc::Rights)],
) -> Result<alloc::sync::Arc<crate::process::Completion>, UserError> {
    // SAFETY: forwarded to the caller's promise.
    unsafe { start_from_disk_as(path, name, endowments, crate::process::Personality::Nexus) }
}

/// The same, for a program built for something other than this system.
///
/// The personality is *given*, never guessed. A static Linux executable and a
/// NexusOS one are both `ET_EXEC`, `EM_X86_64`, `ELFOSABI_SYSV` images with no
/// interpreter: nothing in the file distinguishes them, and a loader that tried
/// would eventually read one as the other -- which is not a failure, it is a
/// program whose first system call means something else entirely.
///
/// # Safety
///
/// As [`start_from_disk`].
pub unsafe fn start_from_disk_as(
    path: &str,
    name: &str,
    endowments: &[(ipc::Object, ipc::Rights)],
    personality: crate::process::Personality,
) -> Result<alloc::sync::Arc<crate::process::Completion>, UserError> {
    use crate::process::Personality;

    // Where the program itself comes from. A Nexus program is on the EFI system
    // partition, which is where the build stages them. A translated program
    // whose path starts with a slash is being named the way Linux names things,
    // so it is looked for in the Linux root -- which is where a program that
    // arrived by being downloaded and unpacked actually is, and is the only
    // place a program could have put one.
    let image = if personality != Personality::Nexus && path.starts_with('/') {
        crate::compat::linux_files::read_file(path)
            .map_err(|reason| UserError::NoInterpreter(alloc::string::String::from(path), reason))?
    } else {
        let partitions = fs::gpt::read().map_err(UserError::PartitionTable)?;
        let esp = partitions
            .iter()
            .find(|partition| partition.is_esp())
            .ok_or(UserError::NoFilesystem)?;
        let volume = fs::fat32::Volume::mount(esp.first_lba).map_err(UserError::Filesystem)?;
        volume.read_file(path).map_err(UserError::Filesystem)?
    };

    let space = Arc::new(address_space::AddressSpace::new().map_err(UserError::Space)?);

    let is_pe = personality == Personality::WinNt
        || nexus_abi::pe::detect_binary_format(&image) == nexus_abi::pe::BinaryFormat::Pe64;

    let (personality, loaded, interpreter) = if is_pe {
        let loaded = unsafe { load_pe_into(&image, 0, &space) }?;
        (Personality::WinNt, loaded, None)
    } else {
        if nexus_abi::elf::elf32::is_thirty_two_bit(&image) != (personality == Personality::Linux32)
        {
            kprintln!(
                "[linux] {path} is {} and was asked for as {}",
                if nexus_abi::elf::elf32::is_thirty_two_bit(&image) {
                    "a thirty-two bit image"
                } else {
                    "a sixty-four bit image"
                },
                if personality == Personality::Linux32 {
                    "thirty-two bit"
                } else {
                    "sixty-four bit"
                }
            );
            return Err(UserError::Image(nexus_abi::elf::ElfError::WrongType));
        }

        let movable = if personality == Personality::Linux32 {
            nexus_abi::elf::elf32::kind(&image)
        } else {
            nexus_abi::elf::kind(&image)
        }
        .map_err(UserError::Image)?
            == nexus_abi::elf::Kind::Movable;
        if movable && personality == Personality::Nexus {
            // This system's own programs are linked at an address. One that was not
            // would need relocating, and nothing in this system relocates its own.
            return Err(UserError::Image(nexus_abi::elf::ElfError::WrongBias));
        }
        let bias = if !movable {
            0
        } else if personality == Personality::Linux32 {
            0x0800_0000
        } else {
            LINUX_EXECUTABLE_BASE
        };

        // SAFETY: the heap and the page allocator are running, and `space` was
        // created a moment ago so nothing else is mapping into it.
        let loaded = if personality == Personality::Linux32 {
            unsafe { load32_into(&image, bias, &space) }
        } else {
            unsafe { load_into(&image, bias, &space) }
        }
        .map_err(UserError::Image)?;

        let interp = match if personality == Personality::Linux32 {
            nexus_abi::elf::elf32::interpreter(&image).map_err(UserError::Image)?
        } else if personality == Personality::Linux {
            nexus_abi::elf::interpreter(&image).map_err(UserError::Image)?
        } else {
            None
        } {
            Some(needed) => {
                let bytes = crate::compat::linux_files::read_file(needed).map_err(|reason| {
                    UserError::NoInterpreter(alloc::string::String::from(needed), reason)
                })?;
                // SAFETY: as above.
                let loaded = if personality == Personality::Linux32 {
                    unsafe { load32_into(&bytes, 0x7000_0000, &space) }
                } else {
                    unsafe { load_into(&bytes, LINUX_INTERPRETER_BASE, &space) }
                }
                .map_err(UserError::BadInterpreter)?;
                kprintln!(
                    "[linux] {name} needs {needed}: {} bytes loaded at {:#x}, entry {:#x}",
                    bytes.len(),
                    loaded.bias,
                    loaded.entry_point
                );
                Some(loaded)
            }
            None => None,
        };

        (personality, loaded, interp)
    };

    // The stack. Several pages rather than one: a program that reads a
    // directory into a buffer, builds a vector for every file in it and sorts
    // the result is a program that overflows four kilobytes -- which it did,
    // and what that looks like is a page fault at an address just below the
    // stack rather than anything that names the cause. A translated program
    // gets more again, because a dynamic linker runs before it does.
    //
    // Nothing is mapped below the lowest page, so an overflow still faults
    // rather than quietly writing over something.
    let stack_pages = match personality {
        Personality::Nexus => DISK_STACK_PAGES,
        Personality::Linux | Personality::Linux32 | Personality::WinNt => LINUX_STACK_PAGES,
    };
    // A thirty-two bit program's stack has to be somewhere a thirty-two bit
    // register can point at, and above its image rather than below it.
    let stack_top = if personality == Personality::Linux32 {
        LINUX32_STACK_TOP
    } else {
        DISK_STACK_TOP
    };
    for page in 1..=stack_pages {
        let frame = zeroed_frame()?;
        // SAFETY: the frame was just allocated and the address is in the user
        // half of a space nothing else has.
        unsafe {
            space
                .map(
                    stack_top - layout::PAGE_SIZE * page as u64,
                    frame,
                    paging::USER | paging::WRITABLE | paging::NO_EXECUTE,
                )
                .map_err(UserError::Map)?;
        }
    }

    let process = crate::process::Process::with_personality(name, Arc::clone(&space), personality);
    let id = process.id;
    // Taken before the process is handed to the scheduler, because after that
    // it may have exited by the time this function returns and the `Arc` in
    // hand is the only thing that will still be able to say so.
    let completion = Arc::clone(&process.completion);

    // Whatever authority the caller decided this program should have, handed
    // over before it runs. A program starts with exactly what it was given, in
    // the order it was given it, so a program can name its endowments by the
    // handle numbers they will have rather than by discovering them.
    for (object, rights) in endowments {
        let kind = object.kind();
        let handle = process.handles.insert(object.clone(), *rights);
        kprintln!("[user] process {id} \"{name}\" starts holding {kind} handle {handle}");
    }

    // Where the program finds its stack pointer, which is not the same question
    // in the two worlds. A Nexus program is handed one number below the top; a
    // program built for Linux expects a whole structure there, and expects it
    // before its first instruction runs.
    let initial_stack = match personality {
        Personality::Nexus => InitialStack {
            pointer: DISK_STACK_TOP - INITIAL_STACK_OFFSET,
            ..InitialStack::default()
        },
        Personality::WinNt => InitialStack {
            pointer: DISK_STACK_TOP - 64, // 32-byte shadow space + 16-byte alignment
            ..InitialStack::default()
        },
        // SAFETY: the stack pages were just mapped into `space`, this kernel is
        // the only thing writing them until the process runs, and everything
        // written lies inside them.
        Personality::Linux => unsafe {
            system_v_stack(
                &space,
                Stack {
                    top: DISK_STACK_TOP,
                    pages: stack_pages,
                    path,
                    arguments: &[],
                    environment: &[],
                },
                &loaded,
                interpreter.as_ref(),
            )?
        },
        // SAFETY: as above.
        Personality::Linux32 => unsafe {
            system_v_stack32(
                &space,
                stack_pages,
                path,
                &[],
                &[],
                &loaded,
                interpreter.as_ref(),
            )?
        },
    };
    initial_stack.record(&process, path);
    let stack_pointer = initial_stack.pointer;

    // A dynamically linked program is entered at its *interpreter*, not at its
    // own entry point. Its own is in the auxiliary vector as `AT_ENTRY`, and
    // reaching it is the last thing the interpreter does.
    let entry = interpreter
        .as_ref()
        .map_or(loaded.entry_point, |interpreter| interpreter.entry_point);

    sched::spawn_user(name, entry, stack_pointer, process).map_err(UserError::Spawn)?;

    kprintln!(
        "[user] process {id} \"{name}\" loaded from {path}: {} bytes, entry {entry:#x}, \
         {} segments at {:#x}",
        image.len(),
        loaded.segment_count,
        loaded.virt_base
    );
    Ok(completion)
}

/// Load one image into an address space, and map every page of it.
///
/// One contiguous span for the whole image, which is what the loader wants: it
/// computes every segment's place as an offset from the base. The pages are
/// handed back individually when the address space is dropped, and the
/// allocator merges them back into the block they came from -- which is why
/// every page of the span is mapped here, gaps included. A page that was
/// allocated and never mapped would never be freed, and the block it came from
/// would stay split for the life of the system.
///
/// Called twice for a dynamically linked program: once for the program and once
/// for its interpreter. Both go into the same space, at different biases, which
/// is what makes them one address space with two images in it rather than two
/// processes.
///
/// # Safety
///
/// The heap and the page allocator must be running, and nothing else may be
/// mapping into `space`.
pub(crate) unsafe fn load_into(
    image: &[u8],
    bias: u64,
    space: &Arc<address_space::AddressSpace>,
) -> Result<nexus_abi::elf::LoadedImage, nexus_abi::elf::ElfError> {
    // SAFETY: the closure returns a block reachable through the direct map,
    // which is what `to_virtual` says.
    let loaded = unsafe {
        nexus_abi::elf::load_at(
            image,
            bias,
            |pages| memory::allocate_block(order_for_pages(pages)),
            layout::phys_to_virt,
        )
    }?;

    // SAFETY: upheld by the caller.
    unsafe { map_image(space, &loaded) }?;
    Ok(loaded)
}

/// Load a PE32+ (Windows 64-bit) image into physical frames and map it into `space`.
pub(crate) unsafe fn load_pe_into(
    image: &[u8],
    bias: u64,
    space: &Arc<address_space::AddressSpace>,
) -> Result<nexus_abi::elf::LoadedImage, UserError> {
    let loaded = unsafe {
        nexus_abi::pe::load_pe_at(
            image,
            bias,
            |pages| memory::allocate_block(order_for_pages(pages)),
            layout::phys_to_virt,
        )
    }
    .map_err(|_| UserError::Image(nexus_abi::elf::ElfError::BadMagic))?;

    unsafe { map_image(space, &loaded) }.map_err(UserError::Image)?;
    Ok(loaded)
}

/// Map every page of a loaded image into `space`.
///
/// Every page of the span, with the permissions of whichever segment covers it.
/// A page in a gap between segments belongs to the image and has to be mapped
/// so that it is freed with it, but nothing should be able to read or run it,
/// so it gets the least of everything.
///
/// # Safety
///
/// As [`load_into`].
unsafe fn map_image(
    space: &Arc<address_space::AddressSpace>,
    loaded: &nexus_abi::elf::LoadedImage,
) -> Result<(), nexus_abi::elf::ElfError> {
    for page in 0..(loaded.image_size / layout::PAGE_SIZE) {
        let virt = loaded.virt_base + page * layout::PAGE_SIZE;
        let phys = loaded.phys_base + page * layout::PAGE_SIZE;

        let segment = loaded.segments[..loaded.segment_count]
            .iter()
            .find(|segment| virt >= segment.virt_start && virt < segment.virt_start + segment.size);

        let mut flags = paging::USER;
        match segment {
            Some(segment) => {
                if segment.flags.writable {
                    flags |= paging::WRITABLE;
                }
                if !segment.flags.executable {
                    flags |= paging::NO_EXECUTE;
                }
            }
            None => flags |= paging::NO_EXECUTE,
        }

        // A movable image is about to be relocated, and relocation is a write
        // into pages the file marked read-only -- `.got`, `.data.rel.ro`, and
        // the text of anything not built position-independent. The dynamic
        // linker asks for the write permission with `mprotect` and gives it back
        // the same way, which it can now do: see `compat::linux_memory`. So the
        // permissions here stay the ones the file asked for.
        //
        // SAFETY: the frame is part of the block just allocated for this image,
        // and the address is in the user half of a space nothing else has.
        unsafe { space.map(virt, phys, flags) }
            .map_err(|_| nexus_abi::elf::ElfError::OutOfMemory)?;
    }

    Ok(())
}

/// Load a program into an address space that already exists, for `execve`.
///
/// Everything [`start_from_disk_as`] does after it has made a space, done to a
/// space it is given instead: the image, its interpreter, the stack, and the
/// structure a System V program starts on. What it does *not* do is make a
/// process, because `execve` does not make one -- the whole of what it means is
/// that this process is now running a different program.
///
/// Returns where to enter and what `rsp` should be.
///
/// # Safety
///
/// `space` must be one whose user half has just been cleared, with nothing
/// running in it: the calling thread in the kernel, and no siblings.
pub unsafe fn load_program_into(
    space: &Arc<address_space::AddressSpace>,
    path: &str,
    image: &[u8],
    arguments: &[alloc::string::String],
    environment: &[alloc::string::String],
) -> Result<(u64, InitialStack), UserError> {
    let movable =
        nexus_abi::elf::kind(image).map_err(UserError::Image)? == nexus_abi::elf::Kind::Movable;
    let bias = if movable { LINUX_EXECUTABLE_BASE } else { 0 };
    // SAFETY: the caller promises the space is empty and that nothing is
    // running in it.
    let loaded = unsafe { load_into(image, bias, space) }.map_err(UserError::Image)?;

    let interpreter = match nexus_abi::elf::interpreter(image).map_err(UserError::Image)? {
        Some(needed) => {
            let bytes = crate::compat::linux_files::read_file(needed).map_err(|reason| {
                UserError::NoInterpreter(alloc::string::String::from(needed), reason)
            })?;
            // SAFETY: as above.
            let loaded = unsafe { load_into(&bytes, LINUX_INTERPRETER_BASE, space) }
                .map_err(UserError::BadInterpreter)?;
            Some(loaded)
        }
        None => None,
    };

    for page in 1..=LINUX_STACK_PAGES {
        let frame = zeroed_frame()?;
        // SAFETY: the frame was just allocated and the address is in the user
        // half of a space the caller promises is empty.
        unsafe {
            space
                .map(
                    DISK_STACK_TOP - layout::PAGE_SIZE * page as u64,
                    frame,
                    paging::USER | paging::WRITABLE | paging::NO_EXECUTE,
                )
                .map_err(UserError::Map)?;
        }
    }

    // SAFETY: the stack pages were just mapped and nothing else is writing
    // them -- the process's only thread is the one running this.
    let stack = unsafe {
        system_v_stack(
            space,
            Stack {
                top: DISK_STACK_TOP,
                pages: LINUX_STACK_PAGES,
                path,
                arguments,
                environment,
            },
            &loaded,
            interpreter.as_ref(),
        )?
    };
    let entry = interpreter
        .as_ref()
        .map_or(loaded.entry_point, |interpreter| interpreter.entry_point);
    Ok((entry, stack))
}

/// Replace the current program with an i386 Linux executable.
///
/// # Safety
///
/// As [`load_program_into`]. The calling process must have Linux32 personality.
pub unsafe fn load_program_into32(
    space: &Arc<address_space::AddressSpace>,
    path: &str,
    image: &[u8],
    arguments: &[alloc::string::String],
    environment: &[alloc::string::String],
) -> Result<(u64, InitialStack), UserError> {
    let movable = nexus_abi::elf::elf32::kind(image).map_err(UserError::Image)?
        == nexus_abi::elf::Kind::Movable;
    let bias = if movable { 0x0800_0000 } else { 0 };
    // SAFETY: the caller promises an empty user half and no running siblings.
    let loaded = unsafe { load32_into(image, bias, space) }.map_err(UserError::Image)?;
    let interpreter = match nexus_abi::elf::elf32::interpreter(image).map_err(UserError::Image)? {
        Some(needed) => {
            let bytes = crate::compat::linux_files::read_file(needed).map_err(|reason| {
                UserError::NoInterpreter(alloc::string::String::from(needed), reason)
            })?;
            // SAFETY: same empty address space as above.
            let loaded = unsafe { load32_into(&bytes, 0x7000_0000, space) }
                .map_err(UserError::BadInterpreter)?;
            Some(loaded)
        }
        None => None,
    };

    for page in 1..=LINUX32_STACK_PAGES {
        let frame = zeroed_frame()?;
        // SAFETY: allocated frame and bounded i386 stack address.
        unsafe {
            space
                .map(
                    LINUX32_STACK_TOP - layout::PAGE_SIZE * page as u64,
                    frame,
                    paging::USER | paging::WRITABLE | paging::NO_EXECUTE,
                )
                .map_err(UserError::Map)?;
        }
    }
    // SAFETY: the new stack is mapped and nothing else writes it yet.
    let stack = unsafe {
        system_v_stack32(
            space,
            LINUX32_STACK_PAGES,
            path,
            arguments,
            environment,
            &loaded,
            interpreter.as_ref(),
        )?
    };
    let entry = interpreter
        .as_ref()
        .map_or(loaded.entry_point, |interpreter| interpreter.entry_point);
    Ok((entry, stack))
}

/// Load a thirty-two bit image, and map every page of it.
///
/// The same shape as [`load_into`] with the other parser behind it. It is a
/// separate function rather than a flag because the two loaders return the same
/// thing and share nothing else: see `nexus_abi::elf::elf32` for why.
///
/// # Safety
///
/// As [`load_into`].
unsafe fn load32_into(
    image: &[u8],
    bias: u64,
    space: &Arc<address_space::AddressSpace>,
) -> Result<nexus_abi::elf::LoadedImage, nexus_abi::elf::ElfError> {
    // SAFETY: the closure returns a block reachable through the direct map.
    let loaded = unsafe {
        nexus_abi::elf::elf32::load_at(
            image,
            bias,
            |pages| memory::allocate_block(order_for_pages(pages)),
            layout::phys_to_virt,
        )
    }?;
    // SAFETY: upheld by the caller.
    unsafe { map_image(space, &loaded) }?;
    Ok(loaded)
}

/// Lay out the stack a thirty-two bit System V program expects.
///
/// The same structure as its sixty-four bit counterpart with every word half
/// the width: `argc`, the argument pointers, a null, the environment, another
/// null, and the auxiliary vector -- all as thirty-two bit values, because a
/// program that reads them with thirty-two bit loads would otherwise find the
/// top half of one word where the next should be.
///
/// AT_BASE identifies the optional i386 interpreter. AT_ENTRY continues to
/// identify the executable that the interpreter must relocate and enter.
///
/// # Safety
///
/// As [`system_v_stack`].
unsafe fn system_v_stack32(
    space: &Arc<address_space::AddressSpace>,
    pages: usize,
    path: &str,
    arguments: &[alloc::string::String],
    environment: &[alloc::string::String],
    program: &nexus_abi::elf::LoadedImage,
    interpreter: Option<&nexus_abi::elf::LoadedImage>,
) -> Result<InitialStack, UserError> {
    /// The auxiliary vector types a thirty-two bit program reads, which are the
    /// same numbers -- only the words they are carried in are narrower.
    mod at {
        pub const PHDR: u32 = 3;
        pub const PHENT: u32 = 4;
        pub const PHNUM: u32 = 5;
        pub const PAGESZ: u32 = 6;
        pub const BASE: u32 = 7;
        pub const ENTRY: u32 = 9;
        pub const UID: u32 = 11;
        pub const EUID: u32 = 12;
        pub const GID: u32 = 13;
        pub const EGID: u32 = 14;
        pub const CLKTCK: u32 = 17;
        pub const SECURE: u32 = 23;
        pub const RANDOM: u32 = 25;
        pub const EXECFN: u32 = 31;
    }

    const ROOM: u64 = layout::PAGE_SIZE;
    const RANDOM_BYTES: usize = 16;
    const ENVIRONMENT: &[&str] = &["NEXUS=1", "PATH=/usr/bin:/bin", "HOME=/root"];

    let top = LINUX32_STACK_TOP;
    let bottom = top - layout::PAGE_SIZE * pages as u64;

    let mut put = top - ROOM;
    let mut place = |bytes: &[u8]| -> Result<u32, UserError> {
        let at = put;
        if at + bytes.len() as u64 >= top {
            return Err(UserError::OutOfMemory);
        }
        // SAFETY: inside the reserved room at the top of a stack the caller
        // promises is mapped and that nothing else is writing.
        if !unsafe { crate::compat::linux_memory::write_into(space, at, bytes) } {
            return Err(UserError::OutOfMemory);
        }
        put += bytes.len() as u64;
        // Every address here is below three gigabytes by construction, so the
        // narrowing cannot lose anything -- and if the constant above ever
        // moved, this is where it would be noticed.
        u32::try_from(at).map_err(|_| UserError::OutOfMemory)
    };

    let mut seed = [0u8; RANDOM_BYTES];
    if !crate::random::bytes(&mut seed) {
        kprintln!("[linux32] no randomness for AT_RANDOM; the stack guard will be a constant");
    }
    let random_at = place(&seed)?;

    let default_arguments = [alloc::string::String::from(path)];
    let arguments = if arguments.is_empty() {
        &default_arguments
    } else {
        arguments
    };
    let mut argument_at = alloc::vec::Vec::with_capacity(arguments.len());
    for argument in arguments {
        let mut bytes = alloc::vec::Vec::from(argument.as_bytes());
        bytes.push(0);
        argument_at.push(place(&bytes)?);
    }

    let mut environment_at = alloc::vec::Vec::new();
    if environment.is_empty() {
        for variable in ENVIRONMENT {
            let mut bytes = alloc::vec::Vec::from(variable.as_bytes());
            bytes.push(0);
            environment_at.push(place(&bytes)?);
        }
    } else {
        for variable in environment {
            let mut bytes = alloc::vec::Vec::from(variable.as_bytes());
            bytes.push(0);
            environment_at.push(place(&bytes)?);
        }
    }

    let mut path_bytes = alloc::vec::Vec::from(path.as_bytes());
    path_bytes.push(0);
    let name_at = place(&path_bytes)?;

    let vector: [(u32, u32); 14] = [
        (at::PHDR, program.program_headers as u32),
        (at::PHENT, u32::from(program.program_header_size)),
        (at::PHNUM, u32::from(program.program_header_count)),
        (at::PAGESZ, layout::PAGE_SIZE as u32),
        (at::BASE, interpreter.map_or(0, |image| image.bias) as u32),
        (at::ENTRY, program.entry_point as u32),
        (at::UID, 0),
        (at::EUID, 0),
        (at::GID, 0),
        (at::EGID, 0),
        (at::SECURE, 0),
        (at::CLKTCK, 100),
        (at::RANDOM, random_at),
        (at::EXECFN, name_at),
    ];

    // argc, argument pointers and their null; the environment and its null;
    // then the pairs and the `AT_NULL` -- in four-byte words this time.
    let words = 1
        + argument_at.len() as u64
        + 1
        + environment_at.len() as u64
        + 1
        + (vector.len() as u64 + 1) * 2;
    let vector_at = ((top - ROOM) - words * 4) & !15;
    if vector_at < bottom {
        return Err(UserError::OutOfMemory);
    }

    let mut words_out: alloc::vec::Vec<u32> = alloc::vec::Vec::with_capacity(words as usize);
    words_out.push(argument_at.len() as u32); // argc
    words_out.extend_from_slice(&argument_at);
    words_out.push(0);
    words_out.extend_from_slice(&environment_at);
    words_out.push(0);
    for (kind, value) in &vector {
        words_out.push(*kind);
        words_out.push(*value);
    }
    words_out.push(0); // AT_NULL
    words_out.push(0);

    let mut bytes = alloc::vec::Vec::with_capacity(words_out.len() * 4);
    for word in &words_out {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    // SAFETY: the run lies between `bottom` -- checked above -- and the strings.
    if !unsafe { crate::compat::linux_memory::write_into(space, vector_at, &bytes) } {
        return Err(UserError::OutOfMemory);
    }

    kprintln!(
        "[linux32] {path}: esp {vector_at:#x}, entry {:#x}, {} environment",
        program.entry_point,
        environment_at.len()
    );
    Ok(InitialStack {
        pointer: vector_at,
        arguments: (
            u64::from(argument_at.first().copied().unwrap_or(name_at)),
            argument_at.last().map_or(u64::from(name_at), |last| {
                u64::from(*last)
                    + arguments
                        .last()
                        .map_or(1, |argument| argument.len() as u64 + 1)
            }),
        ),
        environment: (
            u64::from(environment_at.first().copied().unwrap_or(name_at)),
            environment_at.last().map_or(u64::from(name_at), |last| {
                u64::from(*last)
                    + if environment.is_empty() {
                        ENVIRONMENT
                            .last()
                            .map_or(1, |variable| variable.len() as u64 + 1)
                    } else {
                        environment
                            .last()
                            .map_or(1, |variable| variable.len() as u64 + 1)
                    }
            }),
        ),
    })
}

/// Actual string ranges written by the loader, used by process introspection.
#[derive(Default)]
pub struct InitialStack {
    pub pointer: u64,
    pub arguments: (u64, u64),
    pub environment: (u64, u64),
}

impl InitialStack {
    pub fn record(&self, process: &crate::process::Process, path: &str) {
        let resolved = crate::compat::linux_proc::link(path).and_then(Result::ok);
        let path = resolved.as_deref().unwrap_or(path);
        // A FAT-launched image has no Linux pathname. Do not invent one; the
        // absolute Linux-root launch records and pins its actual executable.
        let file = if path.starts_with('/') {
            crate::compat::linux_files::walk(path).ok()
        } else {
            None
        };
        self.record_image(process, path, file);
    }

    pub fn record_image(
        &self,
        process: &crate::process::Process,
        path: &str,
        file: Option<alloc::sync::Arc<crate::fs::store::Node>>,
    ) {
        let previous = core::mem::replace(
            &mut *process.image.lock(),
            crate::process::Image {
                path: alloc::string::String::from(path),
                file,
                arguments: self.arguments,
                environment: self.environment,
            },
        );
        // An unlinked previous executable can be reclaimed on last close.
        // That filesystem work must happen outside the image's irq lock.
        drop(previous);
    }
}

/// Where a program's stack goes and what is to be on it.
///
/// Five values that travel together: they are one description of one stack, and
/// passing them separately made a function nobody could call without counting
/// arguments.
pub(crate) struct Stack<'a> {
    /// One past the highest address of the stack.
    pub top: u64,
    /// How many pages of it are mapped.
    pub pages: usize,
    /// The path the program was run from, which `AT_EXECFN` points at.
    pub path: &'a str,
    /// `argv`. Empty means "just the path", which is what a program started by
    /// the spawn service gets.
    pub arguments: &'a [alloc::string::String],
    /// `envp`. Empty means this machine's own, which is what everything but
    /// `execve` wants.
    pub environment: &'a [alloc::string::String],
}

/// Lay out the stack a System V program expects, and say where its `rsp` goes.
///
/// At the entry point of a program built for Linux, `rsp` points at `argc`,
/// followed by the argument pointers, a null, the environment pointers, another
/// null, and then the auxiliary vector terminated by `AT_NULL`. That is not a
/// convenience the C library sets up -- it is what the kernel is required to
/// have put there, and a program that reads it finds whatever was in the page
/// if nobody did.
///
/// `rsp` is sixteen-byte aligned, because the ABI says so and because the first
/// `movaps` in any compiled function faults if it is not.
///
/// # What the auxiliary vector has to carry
///
/// It used to be `AT_NULL` straight away. That is a legal thing for a kernel to
/// put there and not a thing any real program survives.
///
/// - `AT_PHDR`, `AT_PHENT`, `AT_PHNUM` are how a C library -- or a dynamic
///   linker -- finds the *program's* own program headers, which is where its
///   `PT_TLS` and `PT_DYNAMIC` are. For a dynamically linked program these
///   describe the program and never the interpreter, which is the distinction
///   that makes the whole thing work.
/// - `AT_RANDOM` points at sixteen bytes a program is entitled to, and is where
///   the stack guard comes from -- so a binary built with `-fstack-protector`,
///   which is every distribution's default, reads that pointer before it
///   reaches `main` and dies on the spot if it is null.
/// - `AT_BASE` is where the interpreter itself was put. It is the one number
///   the interpreter cannot work out for itself before it has relocated
///   itself, because working it out is what it needs to be relocated to do. A
///   dynamically linked program started with `AT_BASE` absent or wrong does not
///   fail in the linker -- it faults somewhere inside it, with no symbol to say
///   where. For a static program it is zero, which is the truth: there is no
///   interpreter.
/// - `AT_ENTRY` is the *program's* entry point, which for a dynamic program is
///   where the interpreter jumps when it has finished. The kernel entered the
///   interpreter instead, so this is the only record of it.
///
/// # Safety
///
/// The top `pages` pages below [`DISK_STACK_TOP`] must be mapped writable in
/// `space`, and nothing else may be writing them.
unsafe fn system_v_stack(
    space: &Arc<address_space::AddressSpace>,
    stack: Stack<'_>,
    program: &nexus_abi::elf::LoadedImage,
    interpreter: Option<&nexus_abi::elf::LoadedImage>,
) -> Result<InitialStack, UserError> {
    let Stack {
        top,
        pages,
        path,
        arguments,
        environment,
    } = stack;
    /// Auxiliary vector types, as `elf.h` numbers them.
    mod at {
        pub const PHDR: u64 = 3;
        pub const PHENT: u64 = 4;
        pub const PHNUM: u64 = 5;
        pub const PAGESZ: u64 = 6;
        pub const BASE: u64 = 7;
        pub const ENTRY: u64 = 9;
        pub const UID: u64 = 11;
        pub const EUID: u64 = 12;
        pub const GID: u64 = 13;
        pub const EGID: u64 = 14;
        pub const CLKTCK: u64 = 17;
        pub const SECURE: u64 = 23;
        pub const RANDOM: u64 = 25;
        pub const EXECFN: u64 = 31;
    }

    /// Bytes set aside at the very top for the strings and the random bytes.
    ///
    /// A page rather than the hundred and twenty-eight bytes this had before,
    /// because the environment a dynamic program is given is no longer one
    /// variable: a dynamic linker reads several of them before it does anything
    /// else, and a program's own path is now in there twice.
    const ROOM: u64 = layout::PAGE_SIZE;
    /// What `AT_RANDOM` points at: sixteen bytes, and the number is the ABI's.
    const RANDOM_BYTES: usize = 16;

    /// The environment this machine offers.
    ///
    /// Short on purpose. A program that looks up a variable and finds nothing
    /// behaves correctly; one that finds an invented value goes looking in a
    /// directory that does not exist. `PATH` names the two directories a
    /// program actually could be in, and `LD_LIBRARY_PATH` names where this
    /// machine's Linux libraries are -- which a dynamic linker reads before it
    /// consults anything on disk, and which is the difference between finding a
    /// library and reporting that it cannot.
    const ENVIRONMENT: &[&str] = &[
        "NEXUS=1",
        "PATH=/usr/bin:/bin",
        "LD_LIBRARY_PATH=/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu:/lib64:/lib:/usr/lib",
        "HOME=/root",
        "TMPDIR=/tmp",
    ];

    // The program's own path, when the caller gave no arguments at all.
    // `argv[0]` is what a program reads to find out where it was installed, so
    // a program started with an empty argument list still gets one -- and
    // `execve` with a real list gets exactly what it passed.
    let default_arguments = [alloc::string::String::from(path)];
    let arguments: &[alloc::string::String] = if arguments.is_empty() {
        &default_arguments
    } else {
        arguments
    };

    let bottom = top - layout::PAGE_SIZE * pages as u64;

    // Everything that is a run of bytes goes into the room at the very top, in
    // one pass, and each piece remembers the address it landed at. A second
    // pass below writes the pointers, because a pointer cannot be written until
    // the thing it points at has an address.
    let mut put = top - ROOM;
    let mut place = |bytes: &[u8]| -> Result<u64, UserError> {
        let at = put;
        if at + bytes.len() as u64 >= top {
            return Err(UserError::OutOfMemory);
        }
        // SAFETY: the range lies inside the reserved room at the top of the
        // stack, which the caller promises is mapped and which nothing else is
        // writing until the process runs.
        if !unsafe { crate::compat::linux_memory::write_into(space, at, bytes) } {
            return Err(UserError::OutOfMemory);
        }
        put += bytes.len() as u64;
        Ok(at)
    };

    let mut seed = [0u8; RANDOM_BYTES];
    // If the generator is not ready this stays zero, which is worse than real
    // randomness and better than a null pointer: the program starts, and its
    // stack guard is a constant. Said in the log rather than hidden.
    if !crate::random::bytes(&mut seed) {
        kprintln!("[linux] no randomness for AT_RANDOM; the stack guard will be a constant");
    }
    let random_at = place(&seed)?;

    // The environment this machine offers, unless the caller brought its own.
    // `execve` does, and a program that set a variable and then replaced itself
    // would be badly served by having it thrown away.
    let mut environment_at = alloc::vec::Vec::new();
    if environment.is_empty() {
        for variable in ENVIRONMENT {
            let mut bytes = alloc::vec::Vec::from(variable.as_bytes());
            bytes.push(0);
            environment_at.push(place(&bytes)?);
        }
    } else {
        for variable in environment {
            let mut bytes = alloc::vec::Vec::from(variable.as_bytes());
            bytes.push(0);
            environment_at.push(place(&bytes)?);
        }
    }

    // The arguments. `argv[0]` is what a program reads to find out where it was
    // installed, and a name would send it looking in the wrong place.
    let mut argument_at = alloc::vec::Vec::with_capacity(arguments.len());
    for argument in arguments {
        let mut bytes = alloc::vec::Vec::from(argument.as_bytes());
        bytes.push(0);
        argument_at.push(place(&bytes)?);
    }
    // `AT_EXECFN` is the path the program was run from, which is not the same
    // as `argv[0]`: a program may be given any argument list its caller likes.
    let mut path_bytes = alloc::vec::Vec::from(path.as_bytes());
    path_bytes.push(0);
    let name_at = place(&path_bytes)?;

    let vector: [(u64, u64); 14] = [
        // The *program's* headers, never the interpreter's. A dynamic linker
        // reads these to find the program's `PT_DYNAMIC`, and pointing them at
        // its own image would have it relocating itself twice and the program
        // not at all.
        (at::PHDR, program.program_headers),
        (at::PHENT, u64::from(program.program_header_size)),
        (at::PHNUM, u64::from(program.program_header_count)),
        (at::PAGESZ, layout::PAGE_SIZE),
        // Where the interpreter was put, and zero when there is not one.
        (
            at::BASE,
            interpreter.map_or(0, |interpreter| interpreter.bias),
        ),
        // And where the program's own code starts, which is where the
        // interpreter jumps when it has finished.
        (at::ENTRY, program.entry_point),
        // One machine, one user, and that user is the one who turned it on.
        (at::UID, 0),
        (at::EUID, 0),
        (at::GID, 0),
        (at::EGID, 0),
        // Not running set-user-id, so a libc need not drop anything.
        (at::SECURE, 0),
        // Ticks a second, which is what `times` is measured in. A hundred is
        // what Linux reports and what a program assumes when it has to.
        (at::CLKTCK, 100),
        (at::RANDOM, random_at),
        (at::EXECFN, name_at),
    ];

    // argc, the argument pointers and the null ending them; the environment
    // pointers and the null ending those; then the pairs and the `AT_NULL`.
    let words = 1
        + argument_at.len() as u64
        + 1
        + environment_at.len() as u64
        + 1
        + (vector.len() as u64 + 1) * 2;
    //
    // Below the *whole* reserved block of strings, not below the last string
    // placed in it. Anchoring on the last one was right for exactly as long as
    // there was one string after the environment: with two -- an argument and
    // the path `AT_EXECFN` points at -- the vector ran up into the argument,
    // and what that looked like was a program reporting that a string it had
    // been passed was not the string it had been passed. The first byte of
    // `argv[0]` was the last word of the auxiliary vector.
    let vector_at = ((top - ROOM) - words * 8) & !15;
    if vector_at < bottom {
        return Err(UserError::OutOfMemory);
    }
    debug_assert!(
        vector_at + words * 8 <= top - ROOM,
        "the argument vector must not reach into the strings above it"
    );
    let _ = put;

    // One flat run of words, built here and written once. Writing it word by
    // word through the page tables would be the same bytes and one translation
    // per word, and this way the layout is visible in one place.
    let mut words_out: alloc::vec::Vec<u64> = alloc::vec::Vec::with_capacity(words as usize);
    words_out.push(argument_at.len() as u64); // argc
    words_out.extend_from_slice(&argument_at);
    words_out.push(0); // argv is null-terminated
    words_out.extend_from_slice(&environment_at);
    words_out.push(0); // and so is the environment
    for (kind, value) in &vector {
        words_out.push(*kind);
        words_out.push(*value);
    }
    words_out.push(0); // AT_NULL
    words_out.push(0); // with a value of nothing

    let mut bytes = alloc::vec::Vec::with_capacity(words_out.len() * 8);
    for word in &words_out {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    // SAFETY: the run lies between `bottom` -- checked above -- and the strings,
    // which is inside the stack the caller promises is mapped.
    if !unsafe { crate::compat::linux_memory::write_into(space, vector_at, &bytes) } {
        return Err(UserError::OutOfMemory);
    }

    // What the program will find at its stack pointer. Said in the log because
    // an argument vector is invisible from everywhere else: a program that got
    // the wrong one reports that a string it was passed is not the string it
    // was passed, and there is nothing to compare that against.
    kprintln!(
        "[linux] {path}: rsp {vector_at:#x}, argc {}, argv[0] {:#x}, {} environment",
        argument_at.len(),
        argument_at.first().copied().unwrap_or(0),
        environment_at.len()
    );

    let argument_start = argument_at[0];
    let environment_start = environment_at[0];
    Ok(InitialStack {
        pointer: vector_at,
        arguments: (argument_start, name_at),
        environment: (environment_start, argument_start),
    })
}

/// Whether the first-run setup has been completed on this machine.
///
/// Read from the store, and false whenever that cannot be answered -- a missing
/// file, an unreadable one, a machine with no disk. Guessing the other way would
/// skip setup on a machine that has never had any, which means no account and no
/// password on something that then carries on as though it were configured.
pub(crate) fn settings_text() -> Option<alloc::string::String> {
    let root = fs::store::root().ok()?;
    let folder = fs::store::open_child(&root, "system").ok()?;
    let file = fs::store::open_child(&folder, "settings.txt").ok()?;
    let bytes = fs::store::read_node(&file).ok()?;
    alloc::string::String::from_utf8(bytes).ok()
}

/// What colour this machine picks things out in.
///
/// Read here because the compositor draws title bars and focus rings and the
/// compositor does not read the settings: it is handed the answer, as one
/// number, in the same message that hands it the framebuffer. A compositor that
/// opened the settings file would be a compositor with an opinion about what a
/// setting means, which is the thing this system keeps out of it.
fn accent_colour() -> u32 {
    settings_text().map_or_else(
        || nexus_look::Look::default().accent.packed(),
        |text| nexus_look::Look::parse(&text).accent.packed(),
    )
}

fn is_configured() -> bool {
    let Ok(root) = fs::store::root() else {
        return false;
    };
    let Ok(folder) = fs::store::open_child(&root, "system") else {
        return false;
    };
    let Ok(file) = fs::store::open_child(&folder, "settings.txt") else {
        return false;
    };
    let Ok(bytes) = fs::store::read_node(&file) else {
        return false;
    };
    let Ok(text) = core::str::from_utf8(&bytes) else {
        return false;
    };
    nexus_config::Settings::parse(text).is_yes(nexus_config::key::CONFIGURED)
}

/// What `init` starts holding.
///
/// Handle 1 is the channel to the spawn service, and handle 2 is the root of
/// the system's filesystem. That is the whole of what `init` can reach: a
/// program has no ambient authority here, so a filesystem it was not handed is
/// a filesystem it cannot name, and the numbers are fixed only because they are
/// issued in this order and `init` has to call them something.
///
/// The directory comes second and may not come at all -- a machine whose disk
/// has no NexusFS on it still starts `init`, which then finds handle 2 is not a
/// handle. That is the honest shape: the program asks and is told no, rather
/// than the kernel inventing an empty filesystem so that the call succeeds.
fn init_endowments(
    spawner: alloc::sync::Arc<ipc::Endpoint>,
) -> alloc::vec::Vec<(ipc::Object, ipc::Rights)> {
    let mut endowments = alloc::vec![(ipc::Object::Channel(spawner), ipc::Rights::ALL)];
    match fs::store::root() {
        Ok(root) => endowments.push((ipc::Object::Node(root), ipc::Rights::ALL)),
        Err(error) => kprintln!("[user] init gets no filesystem: {error}"),
    }
    endowments
}

/// Smallest buddy order whose block holds `pages` pages.
fn order_for_pages(pages: usize) -> usize {
    let mut order = 0;
    while (1usize << order) < pages {
        order += 1;
    }
    order
}

/// Leave the kernel for ring 3 in *compatibility mode*. Never returns.
///
/// The processor is still in long mode; what changes is the code segment. A
/// descriptor with `L` clear and `D` set makes the processor decode thirty-two
/// bit instructions, use thirty-two bit addresses, and truncate the stack
/// pointer to thirty-two bits — which is the whole of what "running a 32-bit
/// program" means on a 64-bit machine. The page tables, the kernel and every
/// other process are untouched.
///
/// `USER_CODE32_SELECTOR` already existed: `sysret` requires the user segments
/// to be laid out with the thirty-two bit code segment first, so the descriptor
/// has been in the table since the system-call boundary was written. Nothing
/// had ever been entered through it.
///
/// `iretq` and not `sysretq`, because `sysret` returns to the *64-bit* code
/// segment unless `REX.W` is omitted, and taking all five values from the stack
/// is clearer than a register dance whose meaning depends on an operand-size
/// prefix.
///
/// # Safety
///
/// `entry` and `stack_top` must be below four gigabytes and mapped `USER` in
/// the active address space, executable and writable respectively. The caller
/// must have set this processor's `rsp0`.
pub unsafe fn enter32(entry: u64, stack_top: u64) -> ! {
    /// Interrupts on, and nothing else. A thirty-two bit program is as
    /// preemptible as any other.
    const USER_FLAGS: u64 = 1 << 9;

    debug_assert!(entry < u64::from(u32::MAX));
    debug_assert!(stack_top < u64::from(u32::MAX));

    // SAFETY: upheld by the caller. `swapgs` puts the user's `GS` base in place
    // and leaves this processor's own in `IA32_KERNEL_GS_BASE`, which is where
    // the `int 0x80` entry expects to find it.
    unsafe {
        core::arch::asm!(
            "cli",
            "mov ax, {data}",
            "mov ds, ax",
            "mov es, ax",
            "xor edx, edx",
            "swapgs",
            "push {ss}",
            "push rsi",
            "push {flags}",
            "push {cs}",
            "push rdi",
            "iretq",
            ss = const gdt::USER_DATA_SELECTOR,
            in("rsi") stack_top,
            flags = const USER_FLAGS,
            cs = const gdt::USER_CODE32_SELECTOR,
            in("rdi") entry,
            data = const gdt::USER_DATA_SELECTOR,
            options(noreturn),
        )
    }
}

/// Leave the kernel for ring 3 with a whole register state. Never returns.
///
/// [`enter`] starts a program: one address, one stack pointer, and nothing else
/// that matters, because a program's first instruction is entitled to nothing.
/// This *resumes* one, and the difference is the whole of what `clone` is.
///
/// A thread made by `clone` does not begin at an entry point. It begins at the
/// instruction after its parent's `syscall`, with a copy of its parent's
/// registers, on a stack the caller nominated, and with a zero in `rax` -- which
/// is the only thing that tells it apart from the parent when both resume. Every
/// C library's thread entry sequence then reads the function it is to call out
/// of a register it set *before* the call: musl and glibc both use `r9`. A
/// kernel that restored a stack pointer and an address would start a thread that
/// jumps to whatever was left in that register.
///
/// `iretq` rather than `sysretq`, for the same reason [`enter`] uses it: the
/// flags and the return address are values here rather than whatever the
/// `syscall` instruction happened to leave, and `iretq` takes all five of its
/// words from memory.
///
/// # Safety
///
/// Every address in `frame` must belong to the address space that is active, and
/// `rip` must be in its user half and executable. The caller must have set this
/// processor's `rsp0` and syscall stack.
pub unsafe fn resume(frame: &crate::arch::syscall::Frame) -> ! {
    let compat = crate::sched::current_process()
        .is_some_and(|process| process.personality == crate::process::Personality::Linux32);
    // What `iretq` pops, laid out in the order it pops it. Built here as a
    // value rather than pushed, because pushing needs a spare register and
    // every register is about to become the user's.
    let iret: [u64; 5] = [
        frame.rip,
        u64::from(if compat {
            gdt::USER_CODE32_SELECTOR
        } else {
            gdt::USER_CODE64_SELECTOR
        }),
        frame.rflags,
        frame.rsp,
        u64::from(gdt::USER_DATA_SELECTOR),
    ];
    let mut registers = *frame;
    // int 0x80 saves ECX in r10; syscall saves its return IP in RCX.
    if compat {
        registers.rip = frame.r10;
    }

    // SAFETY: upheld by the caller. The sequence below never touches memory
    // through `gs` after the `swapgs`, and never returns, so nothing can
    // observe the half-left kernel it walks through.
    unsafe {
        core::arch::asm!(
            // Masked for the whole of the transition. An interrupt taken after
            // `swapgs` would arrive in ring 0 with the user's `GS` installed,
            // and the entry guard would swap the wrong way round.
            "cli",
            "mov ax, {data}",
            "mov ds, ax",
            "mov es, ax",
            // The stack becomes the five words above. Nothing returns from
            // here, so the kernel stack this was standing on is not needed
            // again -- the next entry from ring 3 lands on `rsp0`, which the
            // scheduler set.
            "mov rsp, rsi",
            "swapgs",
            // Every register the caller had, read out of the frame. `rdi` holds
            // the frame and so is loaded from itself, last of all.
            "mov r15, [rdi + 0]",
            "mov r14, [rdi + 8]",
            "mov r13, [rdi + 16]",
            "mov r12, [rdi + 24]",
            "mov rbp, [rdi + 32]",
            "mov rbx, [rdi + 40]",
            "mov r9,  [rdi + 48]",
            "mov r8,  [rdi + 56]",
            "mov r10, [rdi + 64]",
            "mov rdx, [rdi + 72]",
            "mov rcx, [rdi + 112]",
            "mov r11, [rdi + 104]",
            "mov rax, [rdi + 96]",
            "mov rsi, [rdi + 80]",
            "mov rdi, [rdi + 88]",
            "iretq",
            data = const gdt::USER_DATA_SELECTOR,
            in("rdi") core::ptr::from_ref(&registers),
            in("rsi") iret.as_ptr(),
            options(noreturn),
        )
    }
}

/// Leave the kernel for ring 3. Never returns.
///
/// `iretq` rather than `sysretq` for the first entry: `sysretq` insists on
/// taking the target address from `rcx` and the flags from `r11`, which is the
/// right trade for a system-call return and a needless constraint here, where
/// there is no system call to return from. `iretq` takes all five values from
/// the stack, so the transition is a stack layout rather than a register dance.
///
/// # Safety
///
/// `entry` and `stack_top` must be mapped `USER`, executable and writable
/// respectively, in the address space that is active. The caller must have set
/// this processor's `rsp0` and syscall stack, or the first interrupt from ring
/// 3 will have nowhere to land.
pub unsafe fn enter(entry: u64, stack_top: u64) -> ! {
    // Interrupts on in ring 3: a user thread has to be preemptible, and a
    // thread that could not be preempted would be a thread that could hang the
    // system with a loop.
    const USER_FLAGS: u64 = 1 << 9;

    // SAFETY: upheld by the caller. `swapgs` puts the user's `GS` base in place
    // and leaves this processor's own in `IA32_KERNEL_GS_BASE`, which is where
    // every entry back into the kernel expects to find it.
    unsafe {
        core::arch::asm!(
            "swapgs",
            "push {ss}",
            "push {rsp}",
            "push {flags}",
            "push {cs}",
            "push {rip}",
            "iretq",
            ss = in(reg) u64::from(gdt::USER_DATA_SELECTOR),
            rsp = in(reg) stack_top,
            flags = in(reg) USER_FLAGS,
            cs = in(reg) u64::from(gdt::USER_CODE64_SELECTOR),
            rip = in(reg) entry,
            options(noreturn),
        )
    }
}
