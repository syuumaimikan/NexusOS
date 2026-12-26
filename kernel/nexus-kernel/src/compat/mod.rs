//! Running programs that were not built for this system.
//!
//! Every layer here sits *above* the Nexus system-call interface and turns a
//! foreign interface into it. Nothing below knows they exist, and nothing here
//! may reach past the interface a Nexus program has: the moment a foreign call
//! needs something Nexus does not offer, the answer is to add it to Nexus --
//! for everybody -- and then translate.
//!
//! That rule is the difference between a compatibility layer and a fork. A
//! system that grew a Linux-shaped hole in its kernel to make Linux programs
//! work would be a system whose own interface is now the second-class one.

pub mod linux;
pub mod linux32;
pub mod linux_devices;
pub mod linux_display;
pub mod linux_drm;
pub mod linux_eventfd;
pub mod linux_exec;
pub mod linux_files;
pub mod linux_fork;
pub mod linux_memory;
pub mod linux_more;
pub mod linux_paths;
pub mod linux_poll;
pub mod linux_proc;
pub mod linux_random;
pub mod linux_semaphore;
pub mod linux_signal;
pub mod linux_socket;
pub mod linux_sys;
pub mod linux_threads;
pub mod win32;
