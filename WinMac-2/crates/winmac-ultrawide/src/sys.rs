//! Win32 declarations and small helpers shared by the modules.
#![allow(unsafe_code, non_snake_case, dead_code)]
use std::ffi::c_void;
use std::path::PathBuf;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetSystemMetrics(i: i32) -> i32;
    pub fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    pub fn GetThreadDpiAwarenessContext() -> isize;
    pub fn AreDpiAwarenessContextsEqual(a: isize, b: isize) -> i32;
}

#[cfg(windows)]
unsafe extern "system" {
    pub fn SetEnvironmentVariableW(k: *const u16, v: *const u16) -> i32;
    pub fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut c_void;
    pub fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
}

#[cfg(not(windows))]
pub unsafe fn GetSystemMetrics(_i: i32) -> i32 {
    0
}
#[cfg(not(windows))]
pub unsafe fn SetThreadDpiAwarenessContext(_context: isize) -> isize {
    0
}
#[cfg(not(windows))]
pub unsafe fn GetThreadDpiAwarenessContext() -> isize {
    0
}
#[cfg(not(windows))]
pub unsafe fn AreDpiAwarenessContextsEqual(_a: isize, _b: isize) -> i32 {
    0
}
#[cfg(not(windows))]
pub unsafe fn SetEnvironmentVariableW(_k: *const u16, _v: *const u16) -> i32 {
    0
}
#[cfg(not(windows))]
pub unsafe fn VirtualAlloc(_addr: *mut c_void, _size: usize, _ty: u32, _protect: u32) -> *mut c_void {
    std::ptr::null_mut()
}
#[cfg(not(windows))]
pub unsafe fn VirtualProtect(_addr: *mut c_void, _size: usize, _new: u32, _old: *mut u32) -> i32 {
    0
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folder where `uw-options.ini` lives.
pub static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The options folder.
pub fn dll_dir() -> PathBuf {
    DIR.get().cloned().unwrap_or_default()
}
