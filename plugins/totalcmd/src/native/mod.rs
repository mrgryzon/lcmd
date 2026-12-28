//! Everything that needs `unsafe`: loading a packer plugin ([`wcx`]), a file system plugin
//! ([`wfx`]) or a content plugin ([`wdx`]) and calling it, and a few functions of the
//! system ([`system`]). What it offers to the rest of the adapter is safe to call.
//!
//! "Safe" has a limit nobody can remove: a plugin is machine code in this
//! process and may do anything. The code here keeps its own side of the interface,
//! and takes nothing a plugin returns for granted.
#![allow(unsafe_code)]

mod abi;
mod library;
pub mod system;
pub mod wcx;
pub mod wdx;
mod wdx_abi;
pub mod wfx;
mod wfx_abi;
