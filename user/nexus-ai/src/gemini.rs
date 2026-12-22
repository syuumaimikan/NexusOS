#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use core::panic::PanicInfo;
use nexus_user::Handle;

#[global_allocator]
static ALLOCATOR: nexus_user::heap::Allocator = nexus_user::heap::Allocator;

const PARENT: Handle = Handle(1);

#[unsafe(naked)]
#[no_mangle]
#[link_section = ".text.entry"]
pub extern "C" fn _start() -> ! {
    core::arch::naked_asm!("xor rbp, rbp", "call {main}", "ud2", main = sym main);
}

extern "C" fn main() -> ! {
    if !nexus_user::heap::init(nexus_user::heap::DEFAULT_SIZE) {
        nexus_user::exit_with(1);
    }
    nexus_user::log("gemini: agent started").ok();

    let Ok(set) = nexus_user::wait_set() else {
        nexus_user::exit_with(1)
    };
    if nexus_user::watch(set, PARENT, 1).is_err() {
        nexus_user::exit_with(1);
    }

    let mut _network = None;
    let mut _roots = None;

    // Wait for init
    let mut keys = [0; 1];
    if matches!(nexus_user::wait_any_until(set, &mut keys, 5_000), Ok(1)) {
        let mut bytes = [0; nexus_user::MAX_MESSAGE];
        let mut handles = [Handle(0); 2];
        if let Ok(received) = nexus_user::receive(PARENT, &mut bytes, &mut handles) {
            if received.bytes == 4 && &bytes[..4] == b"init" {
                if received.handles >= 1 {
                    _network = Some(handles[0]);
                }
                if received.handles >= 2 && handles[1].0 != 0 {
                    _roots = Some(handles[1]);
                }
            }
        }
    }

    // Main loop
    loop {
        let mut keys = [0; 1];
        if !matches!(nexus_user::wait_any_until(set, &mut keys, 60_000), Ok(1)) {
            continue;
        }
        let mut bytes = [0; nexus_user::MAX_MESSAGE];
        let mut handles = [Handle(0); nexus_user::MAX_HANDLES];
        let Ok(received) = nexus_user::receive(PARENT, &mut bytes, &mut handles) else {
            break;
        };
        for handle in &handles[..received.handles] {
            nexus_user::close(*handle).ok();
        }

        if let Ok(text) = core::str::from_utf8(&bytes[..received.bytes]) {
            let response = format!("Gemini Agent Echo: {}", text);
            nexus_user::send(PARENT, response.as_bytes(), &[]).ok();
        }
    }

    nexus_user::exit_with(0);
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    nexus_user::exit_with(2)
}
