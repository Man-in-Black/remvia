//! Remvia Agent als Bibliothek: wird vom Programm `remvia-agent` (Windows,
//! Linux, macOS) und von der Android-App (`remvia-android`) benutzt.

pub mod access;
pub mod audio;
pub mod auth;
pub mod autostart;
mod capture;
mod clipboard;
pub mod config;
mod convert;
pub mod encoder;
mod files;
#[cfg(not(target_os = "android"))]
pub mod helper;
#[cfg(not(target_os = "android"))]
pub mod instance;
#[cfg(target_os = "linux")]
use remvia_input::keymap;
mod ipc;
mod lan;
mod link;
mod remote;
pub mod service;
mod session;
mod ui;
pub mod video;
#[cfg(windows)]
pub mod winsvc;

#[cfg(target_os = "android")]
pub mod android;
