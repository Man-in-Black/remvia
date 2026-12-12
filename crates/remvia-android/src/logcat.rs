//! `tracing`-Ausgaben ins Android-Log (logcat, Tag „remvia“).

use std::{
    ffi::CString,
    io::{self, Write},
    os::raw::{c_char, c_int},
};

#[link(name = "log")]
extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const ANDROID_LOG_INFO: c_int = 4;

/// Sammelt eine Zeile und schreibt sie beim Drop ins Log.
pub struct LogLine(Vec<u8>);

impl Write for LogLine {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LogLine {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.0).replace('\0', " ");
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        if let (Ok(tag), Ok(msg)) = (CString::new("remvia"), CString::new(text)) {
            unsafe {
                __android_log_write(ANDROID_LOG_INFO, tag.as_ptr(), msg.as_ptr());
            }
        }
    }
}

pub fn init() {
    use tracing_subscriber::EnvFilter;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new("info,webrtc=warn,rtc=warn,rtc_dtls=error,rtc_mdns=error"))
            .with_ansi(false)
            .without_time()
            .with_writer(|| LogLine(Vec::new()))
            .try_init();
        // TLS-Anbieter für rustls (ring), wie in Agent und Desktop-Client.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::panic::set_hook(Box::new(|info| {
            tracing::error!("Panic: {info}");
        }));
    });
}
