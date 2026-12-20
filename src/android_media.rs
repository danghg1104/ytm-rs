use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crossbeam_channel::Sender;
use jni::JavaVM;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jint, jlong};

use crate::ui::Repeat;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekDirection {
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaPosition(pub Duration);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopStatus {
    None,
    Track,
    Playlist,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaControlEvent {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    Seek(SeekDirection),
    SeekBy(SeekDirection, Duration),
    SetPosition(MediaPosition),
    SetVolume(f64),
    Raise,
    Quit,
    SetShuffle(bool),
    SetLoopStatus(LoopStatus),
}

struct JniState {
    vm: JavaVM,
    context: GlobalRef,
    service_class: GlobalRef,
    activity_class: GlobalRef,
    login_class: GlobalRef,
}

static JNI_STATE: OnceLock<JniState> = OnceLock::new();

type EventSink = (Sender<MediaControlEvent>, Arc<dyn Fn() + Send + Sync>);
static EVENT_SINK: OnceLock<Mutex<EventSink>> = OnceLock::new();
static IME_QUEUE: Mutex<Vec<egui::Event>> = Mutex::new(Vec::new());
static WAS_WANTS_IME: AtomicBool = AtomicBool::new(false);
static LAST_FOCUS_ID: Mutex<Option<egui::Id>> = Mutex::new(None);
static FORCE_CLEAR_IME: AtomicBool = AtomicBool::new(false);
static DIRECT_AUDIO: OnceLock<Mutex<crate::audio::AudioHandle>> = OnceLock::new();
static POINTER_UP: AtomicBool = AtomicBool::new(false);
static BACK_PRESSED: AtomicBool = AtomicBool::new(false);
static BACK_CAN_CONSUME: AtomicBool = AtomicBool::new(false);
static DIRECT_OPEN: AtomicBool = AtomicBool::new(false);
static IME_BOTTOM_PX: AtomicI32 = AtomicI32::new(0);
static NET_METERED: AtomicBool = AtomicBool::new(false);
static POWER_SAVE: AtomicBool = AtomicBool::new(false);
type LoginCallback = Box<dyn FnOnce(crate::login::Outcome) + Send>;
static LOGIN_CB: Mutex<Option<LoginCallback>> = Mutex::new(None);
type PickCallback = Box<dyn FnOnce(Vec<PathBuf>) + Send>;
static PICK_CB: Mutex<Option<(jint, PickCallback)>> = Mutex::new(None);
static SAVE_STATUS: Mutex<Option<Result<String, String>>> = Mutex::new(None);

pub fn init_android(app: &winit::platform::android::activity::AndroidApp) {
    if JNI_STATE.get().is_some() {
        return;
    }
    let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }) else {
        log::warn!("android_media: failed to get JavaVM");
        return;
    };
    let (context, service_class, activity_class, login_class) = {
        let Ok(mut env) = vm.attach_current_thread() else {
            log::warn!("android_media: failed to attach JNI thread");
            return;
        };
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        if activity.is_null() {
            return;
        }
        let Ok(context) = env.new_global_ref(&activity) else {
            return;
        };
        let Ok(act_cls) = env.get_object_class(&activity) else {
            return;
        };
        let Ok(activity_class) = env.new_global_ref(&act_cls) else {
            return;
        };
        let Ok(loader) = env.call_method(&activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[]) else {
            return;
        };
        let Ok(loader_obj) = loader.l() else {
            return;
        };
        let Ok(class_name) = env.new_string("com.grapedjuice.ytmrs.MediaPlaybackService") else {
            return;
        };
        let Ok(cls) = env.call_method(
            &loader_obj,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&class_name)],
        ) else {
            log::warn!("android_media: MediaPlaybackService class not found");
            return;
        };
        let Ok(cls_obj) = cls.l() else {
            return;
        };
        let Ok(service_class) = env.new_global_ref(&cls_obj) else {
            return;
        };
        let Ok(login_name) = env.new_string("com.grapedjuice.ytmrs.LoginActivity") else {
            return;
        };
        let Ok(login_cls) = env.call_method(
            &loader_obj,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&login_name)],
        ) else {
            log::warn!("android_media: LoginActivity class not found");
            return;
        };
        let Ok(login_obj) = login_cls.l() else {
            return;
        };
        let Ok(login_class) = env.new_global_ref(&login_obj) else {
            return;
        };
        (context, service_class, activity_class, login_class)
    };
    let _ = JNI_STATE.set(JniState { vm, context, service_class, activity_class, login_class });
}

fn push_ime_event(ev: egui::Event) {
    if let Ok(mut q) = IME_QUEUE.lock() {
        q.push(ev);
    }
    if let Some(sink) = EVENT_SINK.get()
        && let Ok(guard) = sink.lock()
    {
        (guard.1)();
    }
}

pub fn on_ime_text(mut env: jni::JNIEnv<'_>, text: JString<'_>) {
    if let Ok(s) = env.get_string(&text) {
        let text: String = s.into();
        if !text.is_empty() {
            push_ime_event(egui::Event::Text(text));
        }
    }
}

pub fn on_login_done(mut env: jni::JNIEnv<'_>, ok: jni::sys::jboolean, value: JString<'_>) {
    let text: String = env.get_string(&value).map(Into::into).unwrap_or_default();
    let outcome = if ok != 0 && !text.is_empty() {
        crate::login::Outcome::Cookie(text)
    } else if !text.is_empty() {
        crate::login::Outcome::Failed(text)
    } else {
        crate::login::Outcome::Cancelled
    };
    if let Ok(mut slot) = LOGIN_CB.lock()
        && let Some(cb) = slot.take()
    {
        cb(outcome);
    }
}

pub fn start_login(site: crate::login::Site, done: impl FnOnce(crate::login::Outcome) + Send + 'static) {
    let Some(jni) = JNI_STATE.get() else {
        done(crate::login::Outcome::Failed("Android activity unavailable".into()));
        return;
    };
    if let Ok(mut slot) = LOGIN_CB.lock() {
        *slot = Some(Box::new(done));
    }
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        if let Ok(mut slot) = LOGIN_CB.lock()
            && let Some(cb) = slot.take()
        {
            cb(crate::login::Outcome::Failed("JNI attach failed".into()));
        }
        return;
    };
    let site_str = match site {
        crate::login::Site::Google => "google",
        crate::login::Site::Spotify => "spotify",
    };
    let Ok(jsite) = env.new_string(site_str) else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.login_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    if let Err(e) = env.call_static_method(
        &cls,
        "launch",
        "(Landroid/app/Activity;Ljava/lang/String;)V",
        &[JValue::Object(jni.context.as_obj()), JValue::Object(&jsite)],
    ) {
        log::warn!("android_media: LoginActivity.launch failed: {e}");
        if let Ok(mut slot) = LOGIN_CB.lock()
            && let Some(cb) = slot.take()
        {
            cb(crate::login::Outcome::Failed(format!("could not open sign-in: {e}")));
        }
    }
}

pub fn forget_login() {
    let Some(jni) = JNI_STATE.get() else {
        return;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.login_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    let _ = env.call_static_method(&cls, "forgetAll", "()V", &[]);
}

fn wake_ui() {
    if let Some(sink) = EVENT_SINK.get()
        && let Ok(guard) = sink.lock()
    {
        (guard.1)();
    }
}

pub fn on_ime_height(bottom_px: jint) {
    IME_BOTTOM_PX.store(bottom_px.max(0), Ordering::Relaxed);
    wake_ui();
}

pub fn ime_bottom_dp(pixels_per_point: f32) -> f32 {
    (IME_BOTTOM_PX.load(Ordering::Relaxed).max(0) as f32) / pixels_per_point.max(1.0)
}

pub fn open_url(url: &str) -> bool {
    let Some(jni) = JNI_STATE.get() else {
        return false;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return false;
    };
    let Ok(jurl) = env.new_string(url) else {
        return false;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return false;
    };
    let cls = JClass::from(cls_obj);
    env.call_static_method(
        &cls,
        "openUrl",
        "(Landroid/app/Activity;Ljava/lang/String;)Z",
        &[JValue::Object(jni.context.as_obj()), JValue::Object(&jurl)],
    )
    .and_then(|v| v.z())
    .unwrap_or(false)
}

pub fn set_keep_screen_on(on: bool) {
    let Some(jni) = JNI_STATE.get() else {
        return;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    let _ = env.call_static_method(
        &cls,
        "setKeepScreenOn",
        "(Landroid/app/Activity;Z)V",
        &[JValue::Object(jni.context.as_obj()), JValue::Bool(u8::from(on))],
    );
}

pub fn restart_app() {
    let Some(jni) = JNI_STATE.get() else {
        return;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    let _ = env.call_static_method(
        &cls,
        "restartApp",
        "(Landroid/app/Activity;)V",
        &[JValue::Object(jni.context.as_obj())],
    );
}

pub fn pick_files(kind: jint, multiple: bool, mime: &str, done: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
    let Some(jni) = JNI_STATE.get() else {
        done(Vec::new());
        return;
    };
    if let Ok(mut slot) = PICK_CB.lock() {
        *slot = Some((kind, Box::new(done)));
    }
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        if let Ok(mut slot) = PICK_CB.lock()
            && let Some((_, cb)) = slot.take()
        {
            cb(Vec::new());
        }
        return;
    };
    let Ok(jmime) = env.new_string(mime) else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    if let Err(e) = env.call_static_method(
        &cls,
        "pickFiles",
        "(Landroid/app/Activity;IZLjava/lang/String;)V",
        &[
            JValue::Object(jni.context.as_obj()),
            JValue::Int(kind),
            JValue::Bool(u8::from(multiple)),
            JValue::Object(&jmime),
        ],
    ) {
        log::warn!("android_media: pickFiles failed: {e}");
        if let Ok(mut slot) = PICK_CB.lock()
            && let Some((_, cb)) = slot.take()
        {
            cb(Vec::new());
        }
    }
}

pub fn on_files_picked(mut env: jni::JNIEnv<'_>, kind: jint, joined_paths: JString<'_>) {
    let raw: String = env.get_string(&joined_paths).map(Into::into).unwrap_or_default();
    let paths: Vec<PathBuf> = raw.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
    if let Ok(mut slot) = PICK_CB.lock()
        && slot.as_ref().is_some_and(|(k, _)| *k == kind)
        && let Some((_, cb)) = slot.take()
    {
        cb(paths);
    }
    wake_ui();
}

pub fn save_document(kind: jint, mime: &str, file_name: &str, src_path: &Path) -> bool {
    let Some(jni) = JNI_STATE.get() else {
        return false;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return false;
    };
    let Ok(jmime) = env.new_string(mime) else {
        return false;
    };
    let Ok(jname) = env.new_string(file_name) else {
        return false;
    };
    let Ok(jsrc) = env.new_string(src_path.to_string_lossy().as_ref()) else {
        return false;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return false;
    };
    let cls = JClass::from(cls_obj);
    env.call_static_method(
        &cls,
        "saveDocument",
        "(Landroid/app/Activity;ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
        &[
            JValue::Object(jni.context.as_obj()),
            JValue::Int(kind),
            JValue::Object(&jmime),
            JValue::Object(&jname),
            JValue::Object(&jsrc),
        ],
    )
    .is_ok()
}

pub fn on_save_done(mut env: jni::JNIEnv<'_>, kind: jint, ok: jni::sys::jboolean, label: JString<'_>) {
    if ok != 0 {
        let name: String = env.get_string(&label).map(Into::into).unwrap_or_default();
        if let Ok(mut slot) = SAVE_STATUS.lock() {
            *slot = Some(Ok(name));
        }
        wake_ui();
    } else if kind >= 2 {
        if let Ok(mut slot) = SAVE_STATUS.lock() {
            *slot = Some(Err("Không thể xuất nhạc ra Music/Dansic".to_owned()));
        }
        wake_ui();
    }
}

pub fn mime_for_audio(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("m4a" | "mp4") => "audio/mp4",
        Some("opus" | "ogg") => "audio/ogg",
        Some("webm") => "audio/webm",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        _ => "audio/*",
    }
}

pub fn encode_export_batch(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let clean_name = name.replace(['\t', '\r', '\n'], " ");
        let clean_path = path.to_string_lossy().replace(['\t', '\r', '\n'], "");
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(mime_for_audio(path));
        out.push('\t');
        out.push_str(&clean_name);
        out.push('\t');
        out.push_str(&clean_path);
    }
    out
}

pub fn export_audio(path: &Path) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else { return };
    let Some(jni) = JNI_STATE.get() else { return };
    let Ok(mut env) = jni.vm.attach_current_thread() else { return };
    let Ok(jmime) = env.new_string(mime_for_audio(path)) else { return };
    let Ok(jname) = env.new_string(file_name) else { return };
    let Ok(jsrc) = env.new_string(path.to_string_lossy().as_ref()) else { return };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else { return };
    let cls = JClass::from(cls_obj);
    let _ = env.call_static_method(
        &cls,
        "exportAudio",
        "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
        &[
            JValue::Object(jni.context.as_obj()),
            JValue::Object(&jmime),
            JValue::Object(&jname),
            JValue::Object(&jsrc),
        ],
    );
}

pub fn export_all_audio(paths: &[PathBuf]) {
    let spec = encode_export_batch(paths);
    if spec.is_empty() {
        return;
    }
    let Some(jni) = JNI_STATE.get() else { return };
    let Ok(mut env) = jni.vm.attach_current_thread() else { return };
    let Ok(jspec) = env.new_string(spec) else { return };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else { return };
    let cls = JClass::from(cls_obj);
    let _ = env.call_static_method(
        &cls,
        "exportAllAudio",
        "(Landroid/app/Activity;Ljava/lang/String;)V",
        &[JValue::Object(jni.context.as_obj()), JValue::Object(&jspec)],
    );
}

pub fn on_deep_link(mut env: jni::JNIEnv<'_>, url: JString<'_>) {
    let raw: String = env.get_string(&url).map(Into::into).unwrap_or_default();
    if let Some(link) = crate::link::parse(raw.trim()) {
        crate::deeplink::push(link);
        wake_ui();
    }
}

pub fn pcm16le_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
        .collect()
}

pub fn record_mic(
    stop: &AtomicBool,
    tx: &tokio::sync::mpsc::UnboundedSender<crate::recognize::capture::Event>,
) -> Result<(), crate::recognize::Problem> {
    use crate::recognize::{Problem, capture::Event};
    let Some(jni) = JNI_STATE.get() else {
        return Err(Problem::Unsupported);
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return Err(Problem::Unsupported);
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return Err(Problem::Unsupported);
    };
    let cls = JClass::from(cls_obj);
    let rec_local = env
        .call_static_method(
            &cls,
            "openMic",
            "(Landroid/app/Activity;)Landroid/media/AudioRecord;",
            &[JValue::Object(jni.context.as_obj())],
        )
        .ok()
        .and_then(|v| v.l().ok())
        .ok_or(Problem::NoDevice)?;
    if rec_local.is_null() {
        return Err(Problem::NoDevice);
    }
    let Ok(rec_ref) = env.new_global_ref(&rec_local) else {
        let _ = env.call_static_method(
            &cls,
            "closeMic",
            "(Landroid/media/AudioRecord;)V",
            &[JValue::Object(&rec_local)],
        );
        return Err(Problem::NoDevice);
    };
    let _ = env.delete_local_ref(rec_local);
    let _ = tx.send(Event::Rate(16_000, 1));

    let mut result = Ok(());
    while !stop.load(Ordering::Relaxed) {
        let chunk = env.with_local_frame(8, |env| -> Result<Option<Vec<u8>>, jni::errors::Error> {
            let res = env.call_static_method(
                &cls,
                "readMicChunk",
                "(Landroid/media/AudioRecord;I)[B",
                &[JValue::Object(rec_ref.as_obj()), JValue::Int(1600)],
            )?;
            let obj = res.l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let bytes = env.convert_byte_array(JByteArray::from(obj))?;
            Ok(Some(bytes))
        });
        match chunk {
            Ok(Some(bytes)) if !bytes.is_empty() => {
                let _ = tx.send(Event::Audio(pcm16le_to_f32(&bytes)));
            }
            Ok(Some(_)) => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) | Err(_) => {
                result = Err(Problem::DeviceChanged);
                break;
            }
        }
    }
    let _ = env.call_static_method(
        &cls,
        "closeMic",
        "(Landroid/media/AudioRecord;)V",
        &[JValue::Object(rec_ref.as_obj())],
    );
    result
}

pub fn share_lyric_card(
    title: &str,
    artist: &str,
    quote: &str,
    cover_url: Option<&str>,
    cover_bytes: Option<&[u8]>,
    accent: egui::Color32,
) -> bool {
    let cover_path = cover_bytes.and_then(|bytes| {
        let path = std::env::temp_dir().join("dan_lyric_cover.bin");
        std::fs::write(&path, bytes).ok().map(|()| path)
    });
    let Some(jni) = JNI_STATE.get() else { return false };
    let Ok(mut env) = jni.vm.attach_current_thread() else { return false };
    let Ok(jtitle) = env.new_string(title) else { return false };
    let Ok(jartist) = env.new_string(artist) else { return false };
    let Ok(jquote) = env.new_string(quote) else { return false };
    let Ok(jcpath) = env.new_string(cover_path.as_ref().map_or("", |p| p.to_str().unwrap_or(""))) else { return false };
    let Ok(jcurl) = env.new_string(cover_url.unwrap_or("")) else { return false };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else { return false };
    let cls = JClass::from(cls_obj);
    let argb = ((i32::from(accent.a())) << 24)
        | ((i32::from(accent.r())) << 16)
        | ((i32::from(accent.g())) << 8)
        | i32::from(accent.b());
    env.call_static_method(
        &cls,
        "shareLyricCard",
        "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)V",
        &[
            JValue::Object(jni.context.as_obj()),
            JValue::Object(&jtitle),
            JValue::Object(&jartist),
            JValue::Object(&jquote),
            JValue::Object(&jcpath),
            JValue::Object(&jcurl),
            JValue::Int(argb),
        ],
    )
    .is_ok()
}

pub fn on_environment_state(metered: bool, power_save: bool) {
    let prev_m = NET_METERED.swap(metered, Ordering::Relaxed);
    let prev_p = POWER_SAVE.swap(power_save, Ordering::Relaxed);
    if prev_m != metered || prev_p != power_save {
        log::info!("android_env: metered={metered} power_save={power_save}");
        wake_ui();
    }
}

pub fn is_metered() -> bool {
    NET_METERED.load(Ordering::Relaxed)
}

static MANUAL_POWER_SAVE: AtomicBool = AtomicBool::new(false);

pub fn set_manual_power_save(on: bool) {
    MANUAL_POWER_SAVE.store(on, Ordering::Relaxed);
}

pub fn is_power_save() -> bool {
    POWER_SAVE.load(Ordering::Relaxed) || MANUAL_POWER_SAVE.load(Ordering::Relaxed)
}

pub fn take_save_status() -> Option<Result<String, String>> {
    SAVE_STATUS.lock().ok().and_then(|mut s| s.take())
}

fn call_vault_transform(method: &str, input: &[u8]) -> anyhow::Result<Vec<u8>> {
    let jni = JNI_STATE.get().ok_or_else(|| anyhow::anyhow!("Android activity unavailable"))?;
    let mut env = jni.vm.attach_current_thread().map_err(|e| anyhow::anyhow!("JNI attach failed: {e}"))?;
    let jinput = env.byte_array_from_slice(input).map_err(|e| anyhow::anyhow!("JNI byte array alloc failed: {e}"))?;
    let jinput_obj = JObject::from(jinput);
    let cls_obj = env.new_local_ref(jni.activity_class.as_obj()).map_err(|e| anyhow::anyhow!("JNI class ref failed: {e}"))?;
    let cls = JClass::from(cls_obj);
    let res = env
        .call_static_method(&cls, method, "([B)[B", &[JValue::Object(&jinput_obj)])
        .map_err(|e| anyhow::anyhow!("{method} failed: {e}"))?
        .l()
        .map_err(|e| anyhow::anyhow!("{method} return invalid: {e}"))?;
    anyhow::ensure!(!res.is_null(), "{method} returned null");
    let arr = JByteArray::from(res);
    env.convert_byte_array(arr).map_err(|e| anyhow::anyhow!("{method} read failed: {e}"))
}

pub fn seal_secret(plain: &[u8]) -> anyhow::Result<Vec<u8>> {
    call_vault_transform("sealSecret", plain)
}

pub fn unseal_secret(blob: &[u8]) -> anyhow::Result<Vec<u8>> {
    call_vault_transform("unsealSecret", blob)
}

pub fn on_back() -> bool {
    if BACK_CAN_CONSUME.load(Ordering::Relaxed) {
        BACK_PRESSED.store(true, Ordering::Relaxed);
        if let Some(sink) = EVENT_SINK.get()
            && let Ok(guard) = sink.lock()
        {
            (guard.1)();
        }
        true
    } else {
        false
    }
}

pub fn handle_back(app: &mut crate::ui::App, ctx: &egui::Context) {
    if BACK_PRESSED.swap(false, Ordering::Relaxed) {
        app.android_go_back(ctx);
    }
    BACK_CAN_CONSUME.store(app.android_can_go_back(), Ordering::Relaxed);
}

pub fn on_ime_key(key_code: jint) {
    let key = match key_code {
        1 => egui::Key::Backspace,
        2 => egui::Key::Enter,
        3 => egui::Key::Tab,
        4 => egui::Key::Escape,
        _ => return,
    };
    push_ime_event(egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    push_ime_event(egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: false,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
}

pub fn drain_ime_events(raw: &mut egui::RawInput) {
    if raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: false, .. })) {
        POINTER_UP.store(true, Ordering::Relaxed);
    }
    if let Ok(mut q) = IME_QUEUE.lock()
        && !q.is_empty()
    {
        raw.events.append(&mut *q);
    }
}

pub fn reset_ime_buffer(ctx: &egui::Context) {
    FORCE_CLEAR_IME.store(true, Ordering::Relaxed);
    ctx.request_repaint();
}

fn soft_input_action(wants: bool, prev: bool, tapped: bool, focus_changed: bool, forced_clear: bool) -> Option<(bool, bool)> {
    if !wants && prev {
        return Some((false, false));
    }
    let clear_buffer = !prev || focus_changed || forced_clear;
    (wants && (tapped || clear_buffer)).then_some((true, clear_buffer))
}

pub fn sync_soft_input(ctx: &egui::Context) {
    let wants = ctx.egui_wants_keyboard_input();
    let focus = wants.then(|| ctx.memory(|m| m.focused())).flatten();
    let focus_changed = LAST_FOCUS_ID
        .lock()
        .map(|mut last| {
            let changed = *last != focus;
            *last = focus;
            changed
        })
        .unwrap_or(false);
    let prev = WAS_WANTS_IME.swap(wants, Ordering::Relaxed);
    let tapped = POINTER_UP.swap(false, Ordering::Relaxed);
    let forced_clear = FORCE_CLEAR_IME.swap(false, Ordering::Relaxed);

    if let Some((show, clear_buffer)) = soft_input_action(wants, prev, tapped, focus_changed, forced_clear) {
        if show {
            log::info!("ime: show wants={wants} prev={prev} tapped={tapped} clear={clear_buffer}");
        } else {
            log::info!("ime: hide wants={wants} prev={prev} ime_px={}", IME_BOTTOM_PX.load(Ordering::Relaxed));
        }
        call_set_soft_input(show, clear_buffer);
    }
}

fn call_set_soft_input(show: bool, clear_buffer: bool) {
    let Some(jni) = JNI_STATE.get() else {
        return;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.activity_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    if let Err(e) = env.call_static_method(
        &cls,
        "setSoftInput",
        "(Landroid/app/Activity;ZZ)V",
        &[
            JValue::Object(jni.context.as_obj()),
            JValue::Bool(u8::from(show)),
            JValue::Bool(u8::from(clear_buffer)),
        ],
    ) {
        log::warn!("android_media: setSoftInput failed: {e}");
    }
}

fn direct_target_playing(ev: &MediaControlEvent, direct_open: bool, actively_playing: bool) -> Option<bool> {
    if !direct_open {
        return None;
    }
    match ev {
        MediaControlEvent::Pause | MediaControlEvent::Stop => Some(false),
        MediaControlEvent::Play => Some(true),
        MediaControlEvent::Toggle => Some(!actively_playing),
        _ => None,
    }
}

fn push_direct_playback_state(playing: bool, pos_ms: i64) {
    let Some(jni) = JNI_STATE.get() else {
        return;
    };
    let Ok(mut env) = jni.vm.attach_current_thread() else {
        return;
    };
    let Ok(cls_obj) = env.new_local_ref(jni.service_class.as_obj()) else {
        return;
    };
    let cls = JClass::from(cls_obj);
    if let Err(e) = env.call_static_method(
        &cls,
        "updateDirectPlaybackState",
        "(ZJ)V",
        &[JValue::Bool(u8::from(playing)), JValue::Long(pos_ms)],
    ) {
        log::warn!("android_media: updateDirectPlaybackState failed: {e}");
    }
}

pub fn on_media_event(code: jint, arg: jlong) {
    if code == 8 {
        if let Some(guard) = DIRECT_AUDIO.get().and_then(|m| m.lock().ok()) {
            guard.set_ducked(arg != 0);
        }
        return;
    }
    let ev = match code {
        1 => MediaControlEvent::Play,
        2 => MediaControlEvent::Pause,
        3 => MediaControlEvent::Toggle,
        4 => MediaControlEvent::Next,
        5 => MediaControlEvent::Previous,
        6 => MediaControlEvent::Stop,
        7 => MediaControlEvent::SetPosition(MediaPosition(Duration::from_millis(arg.max(0) as u64))),
        _ => return,
    };
    let direct_audio = DIRECT_AUDIO.get().and_then(|m| m.lock().ok()).map(|g| g.clone());
    if let Some(audio) = direct_audio
        && let Some(target_playing) = direct_target_playing(&ev, DIRECT_OPEN.load(Ordering::Relaxed), audio.status.is_actively_playing())
    {
        let cmd = if target_playing {
            crate::audio::AudioCmd::Resume
        } else {
            crate::audio::AudioCmd::Pause
        };
        audio.send(cmd);
        let pos_ms = audio.status.position().as_millis() as i64;
        push_direct_playback_state(target_playing, pos_ms);
        wake_ui();
        return;
    }
    if let Some(sink) = EVENT_SINK.get()
        && let Ok(guard) = sink.lock()
    {
        let _ = guard.0.send(ev);
        (guard.1)();
    }
}

#[derive(Clone)]
pub struct Direct;

impl Direct {
    pub fn new(audio: crate::audio::AudioHandle) -> Self {
        if let Some(existing) = DIRECT_AUDIO.get() {
            if let Ok(mut guard) = existing.lock() {
                *guard = audio;
            }
        } else {
            let _ = DIRECT_AUDIO.set(Mutex::new(audio));
        }
        Self
    }

    pub fn set_open(&self, open: bool) {
        DIRECT_OPEN.store(open, Ordering::Relaxed);
    }
}

pub struct Media {
    enabled: bool,
    title: String,
    artist: String,
    album: String,
    cover: String,
    duration_ms: i64,
    playing: bool,
    last_pos_ms: i64,
    dirty: bool,
}

impl Media {
    pub fn new(
        _hwnd: Option<*mut std::ffi::c_void>,
        tx: Sender<MediaControlEvent>,
        _direct: Direct,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        if let Some(existing) = EVENT_SINK.get() {
            if let Ok(mut guard) = existing.lock() {
                *guard = (tx, wake);
            }
        } else {
            let _ = EVENT_SINK.set(Mutex::new((tx, wake)));
        }
        Self {
            enabled: true,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            cover: String::new(),
            duration_ms: 0,
            playing: false,
            last_pos_ms: 0,
            dirty: false,
        }
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    pub fn set_direct(&self, open: bool) {
        DIRECT_OPEN.store(open, Ordering::Relaxed);
    }

    pub fn set_track(&mut self, title: &str, artist: &str, album: Option<&str>, cover: Option<&str>, secs: Option<u32>) {
        self.title = title.to_owned();
        self.artist = artist.to_owned();
        self.album = album.unwrap_or_default().to_owned();
        self.cover = cover.unwrap_or_default().to_owned();
        self.duration_ms = secs.map_or(0, |s| i64::from(s) * 1000);
        self.dirty = true;
        self.push_state();
    }

    pub fn set_cover(&mut self, file: &str) {
        if !file.is_empty() && file != self.cover {
            self.cover = file.to_owned();
            self.dirty = true;
            self.push_state();
        }
    }

    pub fn sync_length(&mut self, len: Option<Duration>) {
        let ms = len.map_or(0, |d| d.as_millis() as i64);
        if ms > 0 && ms != self.duration_ms {
            self.duration_ms = ms;
            self.dirty = true;
            self.push_state();
        }
    }

    pub fn start(&mut self, at: Duration) {
        self.playing = true;
        self.last_pos_ms = at.as_millis() as i64;
        self.dirty = true;
        self.push_state();
    }

    pub fn sync(&mut self, playing: bool, _loading: bool, pos: Duration) {
        let pos_ms = pos.as_millis() as i64;
        let jumped = (pos_ms - self.last_pos_ms).abs() > 1500;
        if playing != self.playing || jumped || self.dirty {
            self.playing = playing;
            self.last_pos_ms = pos_ms;
            self.push_state();
        }
    }

    pub fn sync_volume(&mut self, _volume: f32) -> Option<Duration> {
        None
    }

    pub fn sync_modes(&mut self, _shuffle: bool, _repeat: Repeat) {}
    pub fn resend_shuffle(&mut self) {}
    pub fn resend_repeat(&mut self) {}

    fn push_state(&mut self) {
        if !self.enabled || self.title.is_empty() {
            return;
        }
        let Some(jni) = JNI_STATE.get() else {
            return;
        };
        let Ok(mut env) = jni.vm.attach_current_thread() else {
            return;
        };
        let Ok(jtitle) = env.new_string(&self.title) else {
            return;
        };
        let Ok(jartist) = env.new_string(&self.artist) else {
            return;
        };
        let Ok(jalbum) = env.new_string(&self.album) else {
            return;
        };
        let Ok(jcover) = env.new_string(&self.cover) else {
            return;
        };
        let Ok(cls_obj) = env.new_local_ref(jni.service_class.as_obj()) else {
            return;
        };
        let cls = JClass::from(cls_obj);
        let res = env.call_static_method(
            &cls,
            "updateState",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZJJ)V",
            &[
                JValue::Object(jni.context.as_obj()),
                JValue::Object(&jtitle),
                JValue::Object(&jartist),
                JValue::Object(&jalbum),
                JValue::Object(&jcover),
                JValue::Bool(u8::from(self.playing)),
                JValue::Long(self.last_pos_ms),
                JValue::Long(self.duration_ms),
            ],
        );
        if let Err(e) = res {
            log::warn!("android_media: updateState failed: {e}");
        } else {
            self.dirty = false;
        }
    }
}

pub fn repeat_from_os(status: LoopStatus) -> Repeat {
    match status {
        LoopStatus::None => Repeat::Off,
        LoopStatus::Track => Repeat::One,
        LoopStatus::Playlist => Repeat::All,
    }
}

pub fn seek_target(ev: &MediaControlEvent, _pos: Duration, len: Duration) -> Option<Duration> {
    match ev {
        MediaControlEvent::SetPosition(MediaPosition(target)) => Some((*target).min(len)),
        _ => None,
    }
}

pub fn volume_from_os(v: f64) -> Option<f32> {
    v.is_finite().then(|| v.clamp(0.0, 1.0) as f32)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{MediaControlEvent, direct_target_playing, encode_export_batch, is_metered, is_power_save, mime_for_audio, on_environment_state, pcm16le_to_f32, soft_input_action};

    #[test]
    fn direct_media_resolves_pause_play_toggle_only_when_open() {
        assert_eq!(direct_target_playing(&MediaControlEvent::Pause, false, true), None);
        assert_eq!(direct_target_playing(&MediaControlEvent::Pause, true, true), Some(false));
        assert_eq!(direct_target_playing(&MediaControlEvent::Stop, true, true), Some(false));
        assert_eq!(direct_target_playing(&MediaControlEvent::Play, true, false), Some(true));
        assert_eq!(direct_target_playing(&MediaControlEvent::Toggle, true, true), Some(false));
        assert_eq!(direct_target_playing(&MediaControlEvent::Toggle, true, false), Some(true));
        assert_eq!(direct_target_playing(&MediaControlEvent::Next, true, true), None);
    }

    #[test]
    fn soft_input_action_resets_only_on_open_focus_switch_or_clear() {
        assert_eq!(soft_input_action(true, false, false, true, false), Some((true, true)));
        assert_eq!(soft_input_action(true, true, true, false, false), Some((true, false)));
        assert_eq!(soft_input_action(true, true, false, false, true), Some((true, true)));
        assert_eq!(soft_input_action(true, true, true, true, false), Some((true, true)));
        assert_eq!(soft_input_action(true, true, false, false, false), None);
        assert_eq!(soft_input_action(false, true, false, true, false), Some((false, false)));
    }

    #[test]
    fn audio_export_mime_and_batch_encoding() {
        assert_eq!(mime_for_audio(Path::new("/tmp/a.m4a")), "audio/mp4");
        assert_eq!(mime_for_audio(Path::new("/tmp/a.opus")), "audio/ogg");
        assert_eq!(mime_for_audio(Path::new("/tmp/a.webm")), "audio/webm");
        let batch = encode_export_batch(&[PathBuf::from("/dl/Song One.m4a"), PathBuf::from("/dl/Two.opus")]);
        assert_eq!(batch, "audio/mp4\tSong One.m4a\t/dl/Song One.m4a\naudio/ogg\tTwo.opus\t/dl/Two.opus");
    }

    #[test]
    fn environment_state_tracks_metered_and_power_save() {
        on_environment_state(true, false);
        assert!(is_metered());
        assert!(!is_power_save());
        on_environment_state(false, true);
        assert!(!is_metered());
        assert!(is_power_save());
        on_environment_state(false, false);
    }

    #[test]
    fn pcm16_le_conversion_maps_extremes_and_silence() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0i16.to_le_bytes());
        bytes.extend_from_slice(&i16::MAX.to_le_bytes());
        bytes.extend_from_slice(&i16::MIN.to_le_bytes());
        bytes.push(0xAA); // trailing odd byte ignored cleanly
        let out = pcm16le_to_f32(&bytes);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], 0.0);
        assert!(out[1] > 0.999 && out[1] < 1.0);
        assert_eq!(out[2], -1.0);
    }
}
