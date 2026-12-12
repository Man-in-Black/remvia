//! Ausgabe dekodierter Bilder in eine Android-`Surface` (ANativeWindow).

use std::{ffi::c_void, ptr};

use jni_sys::{jobject, JNIEnv};
use remvia_client::decode::Rgba;

use crate::viewer::FrameSink;

#[repr(C)]
struct ANativeWindow {
    _private: [u8; 0],
}

#[repr(C)]
struct ANativeWindowBuffer {
    width: i32,
    height: i32,
    /// Pixel je Zeile.
    stride: i32,
    format: i32,
    bits: *mut c_void,
    reserved: [u32; 6],
}

const WINDOW_FORMAT_RGBA_8888: i32 = 1;

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut JNIEnv, surface: jobject) -> *mut ANativeWindow;
    fn ANativeWindow_release(window: *mut ANativeWindow);
    fn ANativeWindow_setBuffersGeometry(window: *mut ANativeWindow, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(window: *mut ANativeWindow, out: *mut ANativeWindowBuffer, dirty: *mut c_void) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut ANativeWindow) -> i32;
}

pub struct SurfaceSink {
    window: *mut ANativeWindow,
    size: (usize, usize),
}

// SAFETY: ANativeWindow ist referenzgezählt und threadsicher nutzbar; der
// Zugriff erfolgt nur über den Mutex des Viewers.
unsafe impl Send for SurfaceSink {}

impl SurfaceSink {
    /// # Safety
    /// `env` und `surface` müssen gültige JNI-Zeiger des aktuellen Aufrufs sein.
    pub unsafe fn from_surface(env: *mut JNIEnv, surface: jobject) -> Option<Self> {
        if surface.is_null() {
            return None;
        }
        let window = ANativeWindow_fromSurface(env, surface);
        (!window.is_null()).then_some(Self { window, size: (0, 0) })
    }
}

impl FrameSink for SurfaceSink {
    fn show(&mut self, img: &Rgba) {
        unsafe {
            if self.size != (img.width, img.height) {
                ANativeWindow_setBuffersGeometry(self.window, img.width as i32, img.height as i32, WINDOW_FORMAT_RGBA_8888);
                self.size = (img.width, img.height);
            }
            let mut buf = ANativeWindowBuffer {
                width: 0,
                height: 0,
                stride: 0,
                format: 0,
                bits: ptr::null_mut(),
                reserved: [0; 6],
            };
            if ANativeWindow_lock(self.window, &mut buf, ptr::null_mut()) != 0 || buf.bits.is_null() {
                return;
            }
            let rows = img.height.min(buf.height.max(0) as usize);
            let row_bytes = img.width.min(buf.width.max(0) as usize) * 4;
            let dst_stride = buf.stride.max(0) as usize * 4;
            let dst = buf.bits as *mut u8;
            for y in 0..rows {
                ptr::copy_nonoverlapping(img.data.as_ptr().add(y * img.width * 4), dst.add(y * dst_stride), row_bytes);
            }
            ANativeWindow_unlockAndPost(self.window);
        }
    }
}

impl Drop for SurfaceSink {
    fn drop(&mut self) {
        unsafe { ANativeWindow_release(self.window) };
    }
}
