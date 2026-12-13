//! Remvia Agent als Bibliothek: wird vom Programm `remvia-agent` (Windows,
//! Linux, macOS) und von der Android-App (`remvia-android`) benutzt.

pub mod access;
pub mod auth;
mod capture;
mod clipboard;
pub mod config;
mod convert;
mod encoder;
mod files;
#[cfg(not(target_os = "android"))]
pub mod instance;
#[cfg(target_os = "linux")]
use remvia_input::keymap;
mod lan;
mod link;
pub mod service;
mod session;
mod ui;
pub mod video;

#[cfg(target_os = "android")]
pub mod android;
