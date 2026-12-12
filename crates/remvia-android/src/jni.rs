//! JNI-Einstiegspunkte der Klasse `org.remvia.app.Native`.

use std::{
    collections::HashMap,
    ptr,
    sync::{atomic::AtomicI64, atomic::Ordering, Arc, LazyLock, Mutex},
    time::Duration,
};

use jni_sys::{jboolean, jint, jlong, jobject, jstring, JNIEnv, JNI_FALSE, JNI_TRUE};

use crate::{
    logcat,
    render::SurfaceSink,
    viewer::{OpenParams, Viewer},
};

/// Java-String → Rust (über UTF-16, damit auch Emojis stimmen).
unsafe fn get_string(env: *mut JNIEnv, s: jstring) -> String {
    if s.is_null() {
        return String::new();
    }
    let f = &**env;
    let len = (f.GetStringLength.unwrap())(env, s) as usize;
    let chars = (f.GetStringChars.unwrap())(env, s, ptr::null_mut());
    if chars.is_null() {
        return String::new();
    }
    let out = String::from_utf16_lossy(std::slice::from_raw_parts(chars, len));
    (f.ReleaseStringChars.unwrap())(env, s, chars);
    out
}

unsafe fn new_string(env: *mut JNIEnv, s: &str) -> jstring {
    let units: Vec<u16> = s.encode_utf16().collect();
    ((**env).NewString.unwrap())(env, units.as_ptr(), units.len() as i32)
}

unsafe fn opt_string(env: *mut JNIEnv, s: Option<String>) -> jstring {
    match s {
        Some(s) => new_string(env, &s),
        None => ptr::null_mut(),
    }
}

fn timeout(ms: jint) -> Duration {
    Duration::from_millis(ms.clamp(0, 60_000) as u64)
}

// ------------------------------------------------------------------ Agent

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_agentStart(env: *mut JNIEnv, _: jobject, json: jstring) {
    logcat::init();
    let json = get_string(env, json);
    match serde_json::from_str::<remvia_agent::android::StartOptions>(&json) {
        Ok(opts) => remvia_agent::android::start(opts),
        Err(e) => tracing::error!("agentStart: {e}"),
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_agentPoll(env: *mut JNIEnv, _: jobject, ms: jint) -> jstring {
    opt_string(env, remvia_agent::android::poll(timeout(ms)))
}

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_agentSend(env: *mut JNIEnv, _: jobject, json: jstring) {
    remvia_agent::android::send(&get_string(env, json));
}

/// Bild aus einem direkten `ByteBuffer` (RGBA). `false` = gerade kein Abnehmer.
#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_agentFrame(
    env: *mut JNIEnv,
    _: jobject,
    buffer: jobject,
    width: jint,
    height: jint,
    stride: jint,
) -> jboolean {
    let f = &**env;
    let addr = (f.GetDirectBufferAddress.unwrap())(env, buffer) as *const u8;
    let cap = (f.GetDirectBufferCapacity.unwrap())(env, buffer);
    if addr.is_null() || cap <= 0 || width <= 0 || height <= 0 || stride <= 0 {
        return JNI_TRUE;
    }
    let data = std::slice::from_raw_parts(addr, cap as usize);
    if remvia_agent::android::push_frame(data, width as usize, height as usize, stride as usize) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

// ------------------------------------------------------------------ Viewer

/// Offene Viewer; der Handle ist ein Schlüssel, kein Zeiger. So bleibt ein
/// Viewer gültig, solange noch ein `viewerPoll` auf ihm wartet.
static VIEWERS: LazyLock<Mutex<HashMap<jlong, Arc<Viewer>>>> = LazyLock::new(Default::default);
static NEXT: AtomicI64 = AtomicI64::new(1);

fn viewer(handle: jlong) -> Option<Arc<Viewer>> {
    VIEWERS.lock().unwrap().get(&handle).cloned()
}

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_viewerOpen(env: *mut JNIEnv, _: jobject, json: jstring) -> jlong {
    logcat::init();
    let json = get_string(env, json);
    match serde_json::from_str::<OpenParams>(&json) {
        Ok(p) => {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            VIEWERS.lock().unwrap().insert(id, Arc::new(Viewer::open(p)));
            id
        }
        Err(e) => {
            tracing::error!("viewerOpen: {e}");
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_viewerPoll(
    env: *mut JNIEnv,
    _: jobject,
    handle: jlong,
    ms: jint,
) -> jstring {
    match viewer(handle) {
        Some(v) => opt_string(env, v.poll(timeout(ms))),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_viewerSend(env: *mut JNIEnv, _: jobject, handle: jlong, json: jstring) {
    if let Some(v) = viewer(handle) {
        v.send(&get_string(env, json));
    }
}

/// Ausgabe-Surface setzen (`null` = keine).
#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_viewerSurface(
    env: *mut JNIEnv,
    _: jobject,
    handle: jlong,
    surface: jobject,
) {
    if let Some(v) = viewer(handle) {
        let sink = SurfaceSink::from_surface(env, surface).map(|s| Box::new(s) as Box<dyn crate::viewer::FrameSink>);
        v.set_sink(sink);
    }
}

/// Beendet die Sitzung und gibt den Handle frei.
#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_viewerClose(_: *mut JNIEnv, _: jobject, handle: jlong) {
    if let Some(v) = VIEWERS.lock().unwrap().remove(&handle) {
        v.close();
    }
}

// ------------------------------------------------------------------ Sonstiges

#[no_mangle]
pub unsafe extern "system" fn Java_org_remvia_app_Native_discoverLan(env: *mut JNIEnv, _: jobject, ms: jint) -> jstring {
    new_string(env, &crate::discover_lan(timeout(ms)))
}
