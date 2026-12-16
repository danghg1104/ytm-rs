// First: its tr! is used everywhere after.
#[macro_use]
mod i18n;
mod appicon;
mod autostart;
mod fullscreen;
mod hls;
mod proxy;
mod renderer;
mod rtss;
mod airplay;
mod chromecast;
mod art;
mod audio;
mod awake;
mod backdrop;
mod backend;
mod bidi;
mod cache;
mod canvas;
mod deeplink;
mod destination;
mod discord;
#[cfg(target_os = "macos")]
mod dock_icon;
mod downloads;
#[cfg(not(target_os = "android"))]
mod hotkeys;
#[cfg(target_os = "android")]
mod hotkeys {
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Cmd {
        TogglePlay,
        Next,
        Prev,
        VolumeUp,
        VolumeDown,
        Recognize,
        ToggleWindow,
        SwitchDevice,
        OpenSettings,
    }
}
mod images;
mod jam;
mod innertube;
mod jsc;
mod lastfm;
mod scrobble_store;
#[cfg(test)]
mod scrobble_tests;
#[cfg(not(target_os = "android"))]
mod login;
#[cfg(target_os = "android")]
mod login {
    use std::path::{Path, PathBuf};

    #[derive(Clone, Copy)]
    pub enum Site {
        Google,
        Spotify,
    }

    pub enum Outcome {
        Cookie(String),
        Cancelled,
        Failed(String),
    }

    pub const FLAG: &str = "--login";
    pub const SPOTIFY_FLAG: &str = "--login-spotify";

    pub fn spawn(site: Site, _profile_dir: PathBuf, done: impl FnOnce(Outcome) + Send + 'static) {
        crate::media::start_login(site, done);
    }

    pub fn forget(_profile_dir: &Path) {
        crate::media::forget_login();
    }
}
mod link;
mod listenbrainz;
mod local_stats;
mod locale;
mod lyrics;
mod lyrics_cache;
#[cfg(target_os = "macos")]
mod macos;
mod m4a;
#[cfg(not(target_os = "android"))]
mod media;
#[cfg(target_os = "android")]
#[path = "android_media.rs"]
mod media;
mod model;
mod node;
mod notify;
mod occluded;
mod open;
mod opus;
mod playlist_export;
mod preset;
mod qr;
mod recognize;
mod remote;
mod shader;
mod sponsorblock;
mod stream;
mod theme;
mod transfer;
mod translate;
#[cfg(not(target_os = "android"))]
mod tray;
#[cfg(target_os = "android")]
mod tray {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Cmd {
        Click,
        Toggle,
        PlayPause,
        Next,
        Prev,
        Recognize,
        Quit,
    }

    #[derive(Debug)]
    pub struct Unsupported(pub String);

    impl std::fmt::Display for Unsupported {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for Unsupported {}

    pub struct Tray;

    impl Tray {
        pub fn new(_icon: &crate::appicon::Variant, _wake: impl Fn() + Send + Sync + Clone + 'static) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!(Unsupported("System tray is not supported on Android".into())))
        }

        pub fn set_shown(&mut self, _shown: bool) {}
        pub fn set_now(&mut self, _song: Option<(&str, &str)>, _playing: bool) {}
    }

    pub fn double_click_time() -> std::time::Duration {
        std::time::Duration::from_millis(500)
    }

    pub fn take() -> Vec<Cmd> {
        Vec::new()
    }

    pub fn interacting() -> bool {
        false
    }

    pub fn finish_interaction() {}
}
mod trim;
#[cfg(not(target_os = "android"))]
mod turnstile;
#[cfg(target_os = "android")]
mod turnstile {
    use std::path::PathBuf;

    pub const FLAG: &str = "--turnstile";

    pub fn obtain(_profile: PathBuf) -> anyhow::Result<String> {
        anyhow::bail!("Turnstile verification is not supported on Android")
    }
}
mod ui;
mod update;
mod video;
mod webmusic;
mod ytdlp;
mod ytm;
mod vault;
mod ytmapi;

use std::sync::{Arc, OnceLock};

use crossbeam_channel::unbounded;

/// Window size on first launch, and the smallest it may be (points).
pub const DEFAULT_SIZE: [f32; 2] = [1200.0, 780.0];
pub const MIN_SIZE: [f32; 2] = [760.0, 480.0];

fn create_ui_app(cc: &eframe::CreationContext<'_>) -> Result<Box<dyn eframe::App>, Box<dyn std::error::Error + Send + Sync>> {
    if renderer::retry() == Some(renderer::Renderer::Wgpu) && cc.wgpu_render_state.is_some() {
        log::info!("renderer: {} works where OpenGL didn't; keeping it", renderer::api_name());
        let _ = renderer::save(&data_dir(), renderer::Renderer::Wgpu);
    }
    let language = cc.storage.and_then(|storage| storage.get_string("language")).filter(|l| !l.is_empty());
    i18n::init(language.as_deref());

    let ctx = cc.egui_ctx.clone();
    theme::install_style(&ctx);
    #[cfg(target_os = "android")]
    ctx.all_styles_mut(|style| {
        style.spacing.interact_size.y = style.spacing.interact_size.y.max(40.0);
        style.spacing.button_padding = egui::vec2(12.0, 8.0);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
    });
    theme::install_fonts(&ctx, "inter", &[]);
    theme::warm_fonts(&ctx);

    static CTX: OnceLock<egui::Context> = OnceLock::new();
    let _ = CTX.set(ctx.clone());
    let wake = || {
        if let Some(c) = CTX.get() {
            c.request_repaint();
        }
    };

    #[cfg(not(target_os = "android"))]
    {
        deeplink::listen(wake);
        #[cfg(target_os = "linux")]
        theme::follow_system_scheme(wake);
        notify::look_up();
        if update::installed() && !cfg!(debug_assertions) {
            deeplink::register_protocol();
        }
    }

    let volume = cc
        .storage
        .and_then(|s| s.get_string("volume"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.8f32);
    let log_setting = cc.storage.and_then(|s| s.get_string("log_volume"));
    let log_volume = log_setting.as_deref().is_none_or(|v| v == "1");
    let volume = if log_setting.is_none() { volume.cbrt() } else { volume };
    let volume = if std::env::var_os("YTM_MUTE").is_some() { 0.0 } else { volume };

    let device = destination::Destination::parse(&cc.storage.and_then(|s| s.get_string("output_device")).unwrap_or_default());
    destination::set_allowed(cc.storage.and_then(|s| s.get_string("local_network")).is_some_and(|v| v == "1"));

    let (audio_tx, audio_rx) = unbounded();
    let audio = audio::spawn(volume, log_volume, device, audio_tx, wake);

    let data_dir = data_dir();
    let (resp_tx, resp_rx) = unbounded();
    let backend = backend::Backend::new(data_dir, resp_tx, audio.clone(), Arc::new(wake))?;

    egui_extras::install_image_loaders(&ctx);
    ctx.add_bytes_loader(Arc::new(images::HttpImages::new(backend.clone())));

    let gl_vendor = cc.gl.as_ref().map(|gl| {
        use eframe::glow::HasContext;
        let (vendor, renderer, version) =
            unsafe { (gl.get_parameter_string(eframe::glow::VENDOR), gl.get_parameter_string(eframe::glow::RENDERER), gl.get_parameter_string(eframe::glow::VERSION)) };
        log::info!("gl: {renderer} ({version}, {vendor})");
        format!("{renderer} ({vendor})")
    });
    #[cfg(target_os = "android")]
    let _ = gl_vendor;

    let (media_tx, media_rx) = unbounded();
    #[cfg(not(target_os = "android"))]
    if let Some(h) = hwnd(cc) {
        appicon::set_hwnd(h);
        fullscreen::set_hwnd(h);
        if let Some(window) = cc.winit_window().map(Arc::downgrade) {
            fullscreen::set_drag(move || window.upgrade().is_some_and(|w| w.has_focus() && w.drag_window().is_ok()));
        }
        ui::set_titlebar_hwnd(h, gl_vendor.as_deref());
        ui::set_mini_hwnd(h);
        backdrop::prepare(h);
        appicon::set_window_icon(appicon::get(appicon::load(backend.data_dir())));
    }
    #[cfg(target_os = "macos")]
    if let Ok(h) = raw_window_handle::HasWindowHandle::window_handle(cc)
        && let raw_window_handle::RawWindowHandle::AppKit(h) = h.as_raw()
    {
        ui::set_titlebar_view(h.ns_view.as_ptr());
    }
    #[cfg(target_os = "macos")]
    macos::install(wake);

    let media = Some(media::Media::new(hwnd(cc), media_tx, media::Direct::new(audio.clone()), wake));

    if let Some(rs) = &cc.wgpu_render_state {
        let info = rs.adapter.get_info();
        log::info!("wgpu: {} ({:?}, driver {} {})", info.name, info.backend, info.driver, info.driver_info);
    }
    let shader = std::env::var_os("YTM_NO_SHADER").is_none();
    if let Some(gl) = &cc.gl {
        shader::install_glass(gl);
    }
    let bg = match (&cc.gl, &cc.wgpu_render_state) {
        (Some(gl), _) if shader => shader::Background::new(gl).map_err(|e| log::warn!("background shader unavailable: {e:#}")).ok(),
        (_, Some(rs)) if shader => Some(shader::Background::new_wgpu(rs)),
        _ => None,
    };

    Ok(Box::new(ui::App::new(
        backend,
        audio,
        ui::Channels { resp_rx, audio_rx, media_rx },
        media,
        bg,
        cc.storage,
        language,
    )))
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnImeText(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    text: jni::objects::JString<'_>,
) {
    media::on_ime_text(env, text);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnImeKey(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    key_code: jni::sys::jint,
) {
    media::on_ime_key(key_code);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnImeHeight(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    bottom_px: jni::sys::jint,
) {
    media::on_ime_height(bottom_px);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnBack(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) -> jni::sys::jboolean {
    u8::from(media::on_back())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnFilesPicked(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    kind: jni::sys::jint,
    joined_paths: jni::objects::JString<'_>,
) {
    media::on_files_picked(env, kind, joined_paths);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnSaveDone(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    kind: jni::sys::jint,
    ok: jni::sys::jboolean,
    label: jni::objects::JString<'_>,
) {
    media::on_save_done(env, kind, ok, label);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnDeepLink(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    url: jni::objects::JString<'_>,
) {
    media::on_deep_link(env, url);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_YtmActivity_nativeOnEnvironmentState(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    metered: jni::sys::jboolean,
    power_save: jni::sys::jboolean,
) {
    media::on_environment_state(metered != 0, power_save != 0);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_LoginActivity_nativeOnLoginDone(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    ok: jni::sys::jboolean,
    value: jni::objects::JString<'_>,
) {
    media::on_login_done(env, ok, value);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_grapedjuice_ytmrs_MediaPlaybackService_nativeOnMediaEvent(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    code: jni::sys::jint,
    arg: jni::sys::jlong,
) {
    media::on_media_event(code, arg);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn android_main(app: winit::platform::android::activity::AndroidApp) {
    media::init_android(&app);
    if let Some(path) = app.internal_data_path() {
        let _ = std::fs::create_dir_all(&path);
        // SAFETY: runs on the main thread before any background threads start.
        unsafe { std::env::set_var("YTM_DATA_DIR", path) };
    }
    init_logging();
    stream::init_dev_hooks();
    proxy::init(&data_dir());

    let mut options = eframe::NativeOptions {
        android_app: Some(app),
        renderer: eframe::Renderer::Glow,
        persistence_path: Some(data_dir().join("app.ron")),
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };
    options.viewport = egui::ViewportBuilder::default().with_title("Dan Music");

    if let Err(err) = eframe::run_native(
        "ytm-rs",
        options,
        Box::new(|cc| create_ui_app(cc)),
    ) {
        log::error!("android eframe failed: {err}");
    }
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> eframe::Result {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
        }
        if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
            unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) };
        }
    }
    if update::apply_main() {
        return Ok(());
    }
    update::wait_for_predecessor();
    let mut args = std::env::args_os().skip(1);
    if let (Some(flag), Some(dir)) = (args.next(), args.next()) {
        if flag == login::FLAG || flag == login::SPOTIFY_FLAG || flag == turnstile::FLAG {
            proxy::init(std::path::Path::new(""));
            let language = args.next().and_then(|arg| arg.into_string().ok());
            i18n::init(language.as_deref());
        }
        if flag == login::FLAG {
            login::child_main(login::Site::Google, dir.into());
            return Ok(());
        }
        if flag == login::SPOTIFY_FLAG {
            login::child_main(login::Site::Spotify, dir.into());
            return Ok(());
        }
        if flag == turnstile::FLAG {
            turnstile::child_main(dir.into());
            return Ok(());
        }
    }
    if let Some((link, msg)) = deeplink::from_args() {
        if deeplink::forward_to_running(&msg) {
            return Ok(());
        }
        deeplink::push(link);
    } else if deeplink::forward_show() {
        return Ok(());
    }
    init_logging();
    settle_window_system();
    trim_heap_periodically();
    update::clean_portable();
    stream::init_dev_hooks();
    proxy::init(&data_dir());
    rtss::init(&data_dir());

    let background = std::env::var_os("YTM_BACKGROUND").is_some();
    ui::init_titlebar(&data_dir());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("YT Music")
        .with_app_id("ytm-rs")
        .with_inner_size(DEFAULT_SIZE)
        .with_min_inner_size(MIN_SIZE)
        .with_decorations(!ui::custom_titlebar())
        .with_fullsize_content_view(ui::titlebar_inset())
        .with_titlebar_shown(!ui::titlebar_inset())
        .with_title_shown(!ui::titlebar_inset())
        .with_icon(appicon::get(appicon::load(&data_dir())).icon_data().expect("bundled icons are valid PNGs"));
    if background {
        viewport = viewport.with_position([-4000.0, 0.0]).with_inner_size([1920.0, 1057.0]).with_active(false).with_taskbar(false);
    }
    if autostart::launched() {
        viewport = viewport.with_active(false);
    }
    let renderer = renderer::init(&data_dir());
    if backdrop::init(&data_dir(), renderer) | ui::init_pill(&data_dir(), renderer) {
        viewport = viewport.with_transparent(true);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: match renderer {
            renderer::Renderer::OpenGl => eframe::Renderer::Glow,
            renderer::Renderer::Wgpu => eframe::Renderer::Wgpu,
        },
        persist_window: !background,
        persistence_path: Some(data_dir().join("app.ron")),
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: std::env::var_os("YTM_FPS").is_none() && std::env::var_os("YTM_NO_VSYNC").is_none(),
            ..Default::default()
        },
        wgpu_options: renderer::wgpu_options(),
        ..Default::default()
    };

    let started = std::cell::Cell::new(false);
    let run = eframe::run_native(
        "ytm-rs",
        options,
        Box::new(|cc| {
            started.set(true);
            create_ui_app(cc)
        }),
    );
    let relaunch_on = |on| {
        let args = renderer::retry_args(std::env::args_os().skip(1), on);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        std::env::current_exe().is_ok_and(|exe| update::start_after_exit_with_args(&exe, &args))
    };
    if let Err(error) = &run {
        match renderer {
            renderer::Renderer::Wgpu if renderer::retry().is_some() => {
                log::error!("renderer: {} fallback failed: {error}", renderer::api_name());
            }
            renderer::Renderer::Wgpu if !started.get() && matches!(error, eframe::Error::Wgpu(_)) => {
                log::error!("renderer: {} failed to start ({error}); switching back to OpenGL", renderer::api_name());
                let _ = renderer::save(&data_dir(), renderer::Renderer::OpenGl);
                if relaunch_on(renderer::Renderer::OpenGl) {
                    return Ok(());
                }
            }
            renderer::Renderer::OpenGl if renderer::retry().is_some() => {
                log::error!("renderer: OpenGL fallback failed: {error}");
            }
            renderer::Renderer::OpenGl if !started.get()
                && renderer::retry().is_none()
                && matches!(error, eframe::Error::Glutin(_) | eframe::Error::NoGlutinConfigs(..) | eframe::Error::OpenGL(_))
                && renderer::available() =>
            {
                log::warn!("renderer: OpenGL failed to start ({error}); trying {}", renderer::api_name());
                if relaunch_on(renderer::Renderer::Wgpu) {
                    return Ok(());
                }
            }
            _ => log::error!("failed to start: {error}"),
        }
        log::logger().flush();
        if !started.get() {
            show_startup_error(&error.to_string(), background);
        }
    }
    run
}

fn should_show_startup_dialog(background: bool, display: bool) -> bool {
    !background && display
}

fn has_display() -> bool {
    #[cfg(target_os = "linux")]
    {
        ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY", "YTM_WAYLAND_DISPLAY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn startup_error_description(error: &str, log: Option<&std::path::Path>) -> String {
    match log {
        Some(path) => format!("{error}\n\n{}", tr!("window-startup-error-log", path = path.display().to_string())),
        None => error.to_owned(),
    }
}

#[cfg(not(target_os = "android"))]
fn show_startup_error(error: &str, background: bool) {
    if !should_show_startup_dialog(background, has_display()) {
        return;
    }
    i18n::init(None);
    let log = log_file_path().filter(|path| path.exists());
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(tr!("window-startup-error-title"))
        .set_description(startup_error_description(error, log.as_deref()))
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn log_file_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("YTM_LOG").filter(|p| !p.is_empty()) {
        return Some(path.into());
    }
    if cfg!(debug_assertions) {
        return None;
    }
    Some(data_dir().join("ytm-rs.log"))
}

#[cfg(windows)]
fn hwnd(cc: &eframe::CreationContext) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(not(windows))]
fn hwnd(_: &eframe::CreationContext) -> Option<*mut std::ffi::c_void> {
    None
}

fn init_logging() {
    #[cfg(target_os = "android")]
    {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("ytm-rs"),
        );
    }
    #[cfg(not(target_os = "android"))]
    {
        let mut builder = env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or(option_env!("YTM_DEFAULT_LOG").unwrap_or("warn,ytm_rs=info")),
        );
        if let Some(path) = log_file_path() {
            if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::env::var_os("YTM_LOG").is_none_or(|v| v.is_empty()) {
                let _ = std::fs::rename(data_dir().join("ytm-rs.log"), data_dir().join("ytm-rs.prev.log"));
            }
            if let Ok(file) = std::fs::File::create(&path) {
                builder.target(env_logger::Target::Pipe(Box::new(file)));
            }
        }
        builder.init();
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("thread '{}' {info}", std::thread::current().name().unwrap_or("<unnamed>"));
        default(info);
    }));
    #[cfg(windows)]
    log_native_crashes();
}

#[cfg(windows)]
fn log_native_crashes() {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
    use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
    unsafe extern "system" fn crashed(info: *const EXCEPTION_POINTERS) -> i32 {
        unsafe {
            if let Some(rec) = info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) {
                let at = rec.ExceptionAddress as usize;
                let mut module = HMODULE::default();
                let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
                let (dll, offset) = if GetModuleHandleExW(flags, windows::core::PCWSTR(at as *const u16), &mut module).is_ok() {
                    let mut name = [0u16; 260];
                    let n = GetModuleFileNameW(Some(module), &mut name) as usize;
                    (String::from_utf16_lossy(&name[..n]), at - module.0 as usize)
                } else {
                    ("unknown module".to_owned(), at)
                };
                log::error!("crash: exception {:#010x} in {dll} at +{offset:#x}", rec.ExceptionCode.0 as u32);
                log::logger().flush();
            }
        }
        0
    }
    unsafe { SetUnhandledExceptionFilter(Some(crashed)) };
}

static WAYLAND: OnceLock<(bool, bool)> = OnceLock::new();

pub fn wayland_session() -> bool {
    WAYLAND.get().is_some_and(|w| w.0)
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn unix_secs() -> u64 {
    unix_ms() / 1000
}

pub fn wayland_window() -> bool {
    WAYLAND.get().is_some_and(|w| w.1)
}

#[cfg(not(target_os = "android"))]
fn use_x11(wayland: bool, x11: bool, wanted: bool, keep_wayland: bool) -> bool {
    wayland && x11 && wanted && !keep_wayland
}

#[cfg(not(target_os = "android"))]
fn saved_on(app_ron: &str, key: &str) -> bool {
    app_ron.split_whitespace().collect::<String>().contains(&format!("\"{key}\":\"1\""))
}

#[cfg(not(target_os = "android"))]
fn trim_heap_periodically() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    std::thread::Builder::new()
        .name("heap-trim".into())
        .spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(180));
            unsafe { libc::malloc_trim(0) };
        })
        .ok();
}

#[cfg(not(target_os = "android"))]
fn settle_window_system() {
    if !cfg!(target_os = "linux") {
        return;
    }
    if let Some(d) = std::env::var_os("YTM_WAYLAND_DISPLAY") {
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", d);
            match std::env::var_os(open::ORIG_XDG_SESSION_TYPE) {
                Some(v) => std::env::set_var("XDG_SESSION_TYPE", v),
                None => std::env::set_var("XDG_SESSION_TYPE", "wayland"),
            }
            match std::env::var_os(open::ORIG_GDK_BACKEND) {
                Some(v) => std::env::set_var("GDK_BACKEND", v),
                None => std::env::remove_var("GDK_BACKEND"),
            }
            std::env::remove_var("YTM_WAYLAND_DISPLAY");
            std::env::remove_var(open::ORIG_XDG_SESSION_TYPE);
            std::env::remove_var(open::ORIG_GDK_BACKEND);
        }
    }
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let wayland = set("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
    let saved = std::fs::read_to_string(data_dir().join("app.ron")).unwrap_or_default();
    let wanted = saved_on(&saved, "close_to_tray") || saved_on(&saved, "mini_x11");
    let x11 = use_x11(wayland, set("DISPLAY"), wanted, set("YTM_WAYLAND"));
    if x11 {
        log::info!("window: X11 (XWayland), for Close to tray or Keep on top on Wayland");
        unsafe {
            if let Some(d) = std::env::var_os("WAYLAND_DISPLAY") {
                std::env::set_var("YTM_WAYLAND_DISPLAY", d);
            }
            for (key, kept) in [("XDG_SESSION_TYPE", open::ORIG_XDG_SESSION_TYPE), ("GDK_BACKEND", open::ORIG_GDK_BACKEND)] {
                match std::env::var_os(key) {
                    Some(v) => std::env::set_var(kept, v),
                    None => std::env::remove_var(kept),
                }
            }
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
            std::env::set_var("XDG_SESSION_TYPE", "x11");
            std::env::set_var("GDK_BACKEND", "x11");
        }
    }
    let _ = WAYLAND.set((wayland, wayland && !x11));
}

pub fn data_dir() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("YTM_DATA_DIR") {
        return d.into();
    }
    #[cfg(target_os = "android")]
    {
        return std::path::PathBuf::from("/data/data/com.grapedjuice.ytmrs/files");
    }
    #[cfg(not(target_os = "android"))]
    {
        if let Some(dir) = update::portable_dir() {
            return dir.join("data");
        }
        directories::ProjectDirs::from("", "", "ytm-rs").expect("no home directory").data_dir().to_path_buf()
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::{saved_on, should_show_startup_dialog, startup_error_description, use_x11};
    use std::path::Path;

    #[test]
    fn an_x11_window_on_wayland_only_when_wanted() {
        assert!(use_x11(true, true, true, false));
        assert!(!use_x11(true, true, false, false));
        assert!(!use_x11(true, false, true, false));
        assert!(!use_x11(false, true, true, false));
        assert!(!use_x11(true, true, true, true));
    }

    #[test]
    fn the_saved_settings_are_read_from_the_settings_file() {
        let ron = "{\n    \"play_songs\": \"1\",\n    \"close_to_tray\": \"1\",\n    \"mini_x11\": \"0\",\n}";
        assert!(saved_on(ron, "close_to_tray"));
        assert!(!saved_on(ron, "mini_x11"));
        assert!(saved_on("{\n    \"mini_x11\": \"1\",\n}", "mini_x11"));
        assert!(!saved_on("", "close_to_tray"));
    }

    #[test]
    fn startup_dialog_skips_background_and_headless_launches() {
        assert!(should_show_startup_dialog(false, true));
        assert!(!should_show_startup_dialog(true, true));
        assert!(!should_show_startup_dialog(false, false));
    }

    #[test]
    fn startup_error_description_includes_log_path_only_when_present() {
        assert_eq!(startup_error_description("OpenGL 2.0 required", None), "OpenGL 2.0 required");
        let with_log = startup_error_description("OpenGL 2.0 required", Some(Path::new("/tmp/ytm-rs.log")));
        assert!(with_log.contains("OpenGL 2.0 required"));
        assert!(with_log.contains("/tmp/ytm-rs.log"));
    }
}
