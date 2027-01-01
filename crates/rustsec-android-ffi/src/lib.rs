//! The bridge between the Android app and Rust. What needs no Java is in `phone`, and tested there.

mod phone;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use phone::{account, from_card, look, App, Log, Visit};
use rustsec_net::link::Reach;
use rustsec_protocol::account::sign_in;
use rustsec_protocol::wire::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, Once};
use tokio::runtime::Runtime;

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().expect("Android gives no threads"));
static LOG: LazyLock<Log> = LazyLock::new(Log::default);
/// The app only gets a number, because it may still use it after the end.
static VISITS: Mutex<BTreeMap<jlong, Visit>> = Mutex::new(BTreeMap::new());

struct Kotlin {
    vm: JavaVM,
    app: GlobalRef,
}

impl Kotlin {
    /// None if the app failed.
    fn call<T>(&self, run: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
        let mut env = self.vm.attach_current_thread_permanently().ok()?;
        let done = env.with_local_frame(4, |env| run(env, self.app.as_obj()));
        if let Err(e) = &done {
            // While Java still has the error, every other call ends the app.
            let _ = (env.exception_describe(), env.exception_clear());
            tracing::error!("the app could not take something: {e}");
        }
        done.ok()
    }

    fn say(&self, method: &str, text: &str) {
        self.call(|env, app| {
            let text = env.new_string(text)?;
            env.call_method(app, method, "(Ljava/lang/String;)V", &[JValue::Object(&text)]).map(drop)
        });
    }
}

impl App for Kotlin {
    fn video(&self, id: u32, codec: Codec, key: bool, (width, height): (u16, u16), data: &[u8]) -> bool {
        let taken = self.call(|env, app| {
            let data = env.byte_array_from_slice(data)?;
            let (id, hevc, key) = (JValue::Int(id as jint), JValue::Bool((codec == Codec::Hevc).into()), JValue::Bool(key.into()));
            let args = [id, hevc, key, JValue::Int(width.into()), JValue::Int(height.into()), JValue::Object(&data)];
            env.call_method(app, "onVideoFrame", "(IZZII[B)Z", &args)?.z()
        });
        taken.unwrap_or(false)
    }

    fn sound(&self, pcm: &[i16]) {
        let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        self.call(|env, app| {
            let bytes = env.byte_array_from_slice(&bytes)?;
            env.call_method(app, "onAudioPcm", "([B)V", &[JValue::Object(&bytes)]).map(drop)
        });
    }

    fn rumble(&self, large: u8, small: u8) {
        let motors = [JValue::Int(large.into()), JValue::Int(small.into())];
        self.call(|env, app| env.call_method(app, "onGamepadRumble", "(II)V", &motors).map(drop));
    }

    fn status(&self, text: &str) {
        self.say("onStatus", text);
    }

    fn stats(&self, line: &str) {
        self.say("onStats", line);
    }

    fn ended(&self, why: &str) {
        self.say("onDisconnected", why);
    }
}

fn text(env: &mut JNIEnv, java: &JString) -> String {
    env.get_string(java).map(Into::into).unwrap_or_default()
}

fn answer(env: &JNIEnv, text: &str) -> jstring {
    env.new_string(text).map_or(std::ptr::null_mut(), |java| java.into_raw())
}

/// Does nothing if the visit is over.
fn visit(handle: jlong, act: impl FnOnce(&Visit)) {
    if let Some(visit) = VISITS.lock().unwrap().get(&handle) {
        act(visit);
    }
}

/// Before anything else. `context` is how the network code asks for the phone's own DNS servers.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStart(env: JNIEnv, _: JClass, context: JObject) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let levels = "warn,rustsec_net=info,rustsec_android=info";
        let _ = tracing_subscriber::fmt().with_writer(|| LOG.clone()).with_ansi(false).with_env_filter(levels).try_init();
        if let (Ok(vm), Ok(context)) = (env.get_java_vm(), env.new_global_ref(context)) {
            unsafe { ndk_context::initialize_android_context(vm.get_java_vm_pointer().cast(), context.as_obj().as_raw().cast()) };
            // It has to stay valid for as long as the app runs.
            std::mem::forget(context);
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeLog(env: JNIEnv, _: JClass) -> jstring {
    answer(&env, &LOG.text())
}

/// {"secret"} to keep, or {"error"} to show.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSignIn(mut env: JNIEnv, _: JClass, name: JString, password: JString) -> jstring {
    let done = match sign_in(&text(&mut env, &name), &text(&mut env, &password)) {
        Ok(secret) => json!({ "secret": secret }),
        Err(why) => json!({ "error": why }),
    };
    answer(&env, &done.to_string())
}

/// {"code", "pcs", "trouble"}. Takes a few seconds.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeFindPcs(mut env: JNIEnv, _: JClass, secret: JString, known: JString) -> jstring {
    let (secret, known) = (text(&mut env, &secret), text(&mut env, &known));
    let found = RUNTIME.block_on(look(account(&secret), Reach::Internet, &known));
    answer(&env, &found.to_string())
}

/// `pc` is one of the "pcs". Zero if it is not.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStartSession(
    mut env: JNIEnv, _: JClass, secret: JString, pc: JString, name: JString, hz: jint, hevc: jboolean, smooth_first: jboolean, app: JObject,
) -> jlong {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let (secret, pc, name) = (text(&mut env, &secret), text(&mut env, &pc), text(&mut env, &name));
    let pc = serde_json::from_str(&pc).ok().and_then(|pc| from_card(&pc));
    let (Some(pc), Ok(vm), Ok(app)) = (pc, env.get_java_vm(), env.new_global_ref(app)) else { return 0 };
    let codec = if hevc != 0 { Codec::Hevc } else { Codec::H264 };
    let settings = Settings { codec, max_kbps: 30_000, size: None, smooth_first: smooth_first != 0, lock_bitrate: false, sound: true, clipboard: false };
    let hello = Hello { name, hz: hz.clamp(30, 240) as u16, tiles: false, settings };
    let _inside = RUNTIME.enter();
    let visit = Visit::start(Reach::Internet, move || account(&secret), pc, hello, Arc::new(Kotlin { vm, app }));
    let handle = LAST.fetch_add(1, Relaxed) + 1;
    VISITS.lock().unwrap().insert(handle, visit);
    handle
}

/// `x` and `y` go from 0 to 65535, `buttons` has a bit for each one that is down.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendMouse(_: JNIEnv, _: JClass, handle: jlong, x: jint, y: jint, buttons: jint, wheel: jint) {
    let place = |v: jint| v.clamp(0, u16::MAX.into()) as u16;
    visit(handle, |v| v.mouse(place(x), place(y), buttons as u8, wheel as i16));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendKey(_: JNIEnv, _: JClass, handle: jlong, vk: jint, pressed: jboolean, extended: jboolean) {
    let key = InputKeyEvent { vk_code: vk as u16, scan_code: 0, pressed: pressed != 0, extended: extended != 0 };
    visit(handle, |v| v.act(ToHost::Key(key)));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendGamepad(
    _: JNIEnv, _: JClass, handle: jlong, buttons: jint, lt: jint, rt: jint, lx: jint, ly: jint, rx: jint, ry: jint,
) {
    let pad = InputGamepadEvent {
        controller_index: 0,
        buttons: buttons as u16,
        left_trigger: lt as u8,
        right_trigger: rt as u8,
        thumb_lx: lx as i16,
        thumb_ly: ly as i16,
        thumb_rx: rx as i16,
        thumb_ry: ry as i16,
    };
    visit(handle, |v| v.act(ToHost::Gamepad(pad)));
}

/// The picture with this number is on the screen.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeShown(_: JNIEnv, _: JClass, handle: jlong, id: jint) {
    visit(handle, |v| v.shown(id as u32));
}

/// Something for the log of the PC.
#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeReport(mut env: JNIEnv, _: JClass, handle: jlong, line: JString) {
    let line = text(&mut env, &line);
    visit(handle, |v| v.act(ToHost::Report(line)));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeNetworkChanged(_: JNIEnv, _: JClass, handle: jlong) {
    visit(handle, Visit::network_changed);
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStopSession(_: JNIEnv, _: JClass, handle: jlong) {
    VISITS.lock().unwrap().remove(&handle);
}
