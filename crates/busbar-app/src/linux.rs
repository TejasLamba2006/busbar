//! GTK 3 and WebKitGTK 4.1 desktop window, loaded through their C APIs at runtime.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void},
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::LazyLock,
};

use crate::app::{App, CloseAction, Command, Effect, Page};

type Object = *mut c_void;
type GError = *mut c_void;

pub enum Error {
    /// WebKitGTK is not installed.
    NoEngine(String),
    Failed(String),
}

macro_rules! api {
    ($($name:ident: $signature:ty;)*) => {
        struct Api { $($name: $signature,)* }

        impl Api {
            /// The shared libraries remain open for the process lifetime.
            unsafe fn load(library: *mut c_void) -> Result<Self, String> {
                Ok(Self { $($name: {
                    let name = concat!(stringify!($name), "\0");
                    let symbol = unsafe { libc::dlsym(library, name.as_ptr().cast()) };
                    if symbol.is_null() {
                        return Err(format!("WebKitGTK has no {}", stringify!($name)));
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $signature>(symbol) }
                },)* })
            }
        }
    };
}

api! {
    g_set_prgname: unsafe extern "C" fn(*const c_char);
    g_signal_connect_data: unsafe extern "C" fn(Object, *const c_char, *const c_void, *mut c_void, Option<unsafe extern "C" fn(*mut c_void, Object)>, c_uint) -> c_ulong;
    g_app_info_launch_default_for_uri: unsafe extern "C" fn(*const c_char, Object, *mut GError) -> c_int;
    g_free: unsafe extern "C" fn(*mut c_void);
    g_error_free: unsafe extern "C" fn(GError);
    g_get_user_special_dir: unsafe extern "C" fn(c_int) -> *const c_char;
    g_object_unref: unsafe extern "C" fn(Object);
    g_timeout_add: unsafe extern "C" fn(c_uint, Option<unsafe extern "C" fn(*mut c_void) -> c_int>, *mut c_void) -> c_uint;
    g_source_remove: unsafe extern "C" fn(c_uint) -> c_int;
    g_unix_signal_add: unsafe extern "C" fn(c_int, Option<unsafe extern "C" fn(*mut c_void) -> c_int>, *mut c_void) -> c_uint;
    g_bus_get_sync: unsafe extern "C" fn(c_int, Object, *mut GError) -> Object;
    g_dbus_connection_call_sync: unsafe extern "C" fn(Object, *const c_char, *const c_char, *const c_char, *const c_char, Object, Object, c_int, c_int, Object, *mut GError) -> Object;
    g_variant_new: unsafe extern "C" fn(*const c_char, ...) -> Object;
    g_variant_get: unsafe extern "C" fn(Object, *const c_char, ...);
    g_variant_unref: unsafe extern "C" fn(Object);
    gdk_event_get_keyval: unsafe extern "C" fn(Object, *mut c_uint) -> c_int;
    gdk_event_get_state: unsafe extern "C" fn(Object, *mut c_uint) -> c_int;
    gtk_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int;
    gtk_window_new: unsafe extern "C" fn(c_int) -> Object;
    gtk_window_set_title: unsafe extern "C" fn(Object, *const c_char);
    gtk_window_set_default_size: unsafe extern "C" fn(Object, c_int, c_int);
    gtk_window_iconify: unsafe extern "C" fn(Object);
    gtk_window_present: unsafe extern "C" fn(Object);
    gtk_container_add: unsafe extern "C" fn(Object, Object);
    gtk_widget_show_all: unsafe extern "C" fn(Object);
    gtk_widget_hide: unsafe extern "C" fn(Object);
    gtk_widget_destroy: unsafe extern "C" fn(Object);
    gtk_main: unsafe extern "C" fn();
    gtk_main_quit: unsafe extern "C" fn();
    gtk_file_chooser_native_new: unsafe extern "C" fn(*const c_char, Object, c_int, *const c_char, *const c_char) -> Object;
    gtk_file_chooser_set_do_overwrite_confirmation: unsafe extern "C" fn(Object, c_int);
    gtk_file_chooser_set_current_name: unsafe extern "C" fn(Object, *const c_char);
    gtk_file_chooser_set_current_folder: unsafe extern "C" fn(Object, *const c_char) -> c_int;
    gtk_file_chooser_get_uri: unsafe extern "C" fn(Object) -> *mut c_char;
    gtk_native_dialog_run: unsafe extern "C" fn(Object) -> c_int;
    gtk_menu_new: unsafe extern "C" fn() -> Object;
    gtk_menu_item_new_with_label: unsafe extern "C" fn(*const c_char) -> Object;
    gtk_check_menu_item_new_with_label: unsafe extern "C" fn(*const c_char) -> Object;
    gtk_check_menu_item_set_active: unsafe extern "C" fn(Object, c_int);
    gtk_menu_shell_append: unsafe extern "C" fn(Object, Object);
    gtk_container_foreach: unsafe extern "C" fn(Object, Option<unsafe extern "C" fn(Object, Object)>, Object);
    gtk_message_dialog_new: unsafe extern "C" fn(Object, c_int, c_int, c_int, *const c_char, ...) -> Object;
    gtk_dialog_run: unsafe extern "C" fn(Object) -> c_int;
    webkit_website_data_manager_new: unsafe extern "C" fn(*const c_char, ...) -> Object;
    webkit_web_context_new_with_website_data_manager: unsafe extern "C" fn(Object) -> Object;
    webkit_web_context_get_cookie_manager: unsafe extern "C" fn(Object) -> Object;
    webkit_cookie_manager_set_persistent_storage: unsafe extern "C" fn(Object, *const c_char, c_int);
    webkit_user_content_manager_register_script_message_handler: unsafe extern "C" fn(Object, *const c_char) -> c_int;
    webkit_user_content_manager_add_script: unsafe extern "C" fn(Object, Object);
    webkit_user_script_new: unsafe extern "C" fn(*const c_char, c_int, c_int, *const c_char, *const c_char) -> Object;
    webkit_user_script_unref: unsafe extern "C" fn(Object);
    webkit_web_view_new_with_context: unsafe extern "C" fn(Object) -> Object;
    webkit_web_view_get_user_content_manager: unsafe extern "C" fn(Object) -> Object;
    webkit_network_error_quark: unsafe extern "C" fn() -> c_uint;
    webkit_policy_error_quark: unsafe extern "C" fn() -> c_uint;
    webkit_web_view_get_settings: unsafe extern "C" fn(Object) -> Object;
    webkit_settings_set_javascript_can_open_windows_automatically: unsafe extern "C" fn(Object, c_int);
    webkit_settings_set_javascript_can_access_clipboard: unsafe extern "C" fn(Object, c_int);
    webkit_web_view_load_uri: unsafe extern "C" fn(Object, *const c_char);
    webkit_web_view_load_html: unsafe extern "C" fn(Object, *const c_char, *const c_char);
    webkit_web_view_get_uri: unsafe extern "C" fn(Object) -> *const c_char;
    webkit_web_view_run_javascript: unsafe extern "C" fn(Object, *const c_char, Object, Object, Object);
    webkit_navigation_action_get_request: unsafe extern "C" fn(Object) -> Object;
    webkit_uri_request_get_uri: unsafe extern "C" fn(Object) -> *const c_char;
    webkit_download_set_allow_overwrite: unsafe extern "C" fn(Object, c_int);
    webkit_download_set_destination: unsafe extern "C" fn(Object, *const c_char);
    webkit_download_cancel: unsafe extern "C" fn(Object);
    jsc_value_to_string: unsafe extern "C" fn(Object) -> *mut c_char;
    webkit_javascript_result_get_js_value: unsafe extern "C" fn(Object) -> Object;
}

static API: LazyLock<Result<Api, String>> = LazyLock::new(|| unsafe {
    let library = libc::dlopen(c"libwebkit2gtk-4.1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
    if library.is_null() {
        return Err(CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned());
    }
    Api::load(library)
});

#[repr(C)]
struct GErrorValue {
    domain: c_uint,
    code: c_int,
    message: *mut c_char,
}

struct WindowState {
    /// The tray menu; null when there is no tray.
    menu: Object,
    app: &'static App,
    window: Object,
    view: Object,
    instance: Instance,
    timer: c_uint,
    html_page: bool,
    hidden_once: bool,
}

struct Instance {
    listener: UnixListener,
    path: PathBuf,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}


struct IndicatorApi {
    new: unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> Object,
    set_status: unsafe extern "C" fn(Object, c_int),
    set_menu: unsafe extern "C" fn(Object, Object),
    set_icon_full: unsafe extern "C" fn(Object, *const c_char, *const c_char),
}

static INDICATOR_API: LazyLock<Option<IndicatorApi>> = LazyLock::new(|| unsafe {
    for name in [c"libayatana-appindicator3.so.1", c"libappindicator3.so.1"] {
        let library = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
        if library.is_null() {
            continue;
        }
        let find = |symbol: &CStr| libc::dlsym(library, symbol.as_ptr());
        let (new, status, menu, icon) = (
            find(c"app_indicator_new"),
            find(c"app_indicator_set_status"),
            find(c"app_indicator_set_menu"),
            find(c"app_indicator_set_icon_full"),
        );
        if new.is_null() || status.is_null() || menu.is_null() || icon.is_null() {
            continue;
        }
        return Some(IndicatorApi {
            new: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> Object>(new),
            set_status: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Object, c_int)>(status),
            set_menu: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Object, Object)>(menu),
            set_icon_full: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Object, *const c_char, *const c_char)>(icon),
        });
    }
    None
});

static SECRET: LazyLock<Option<SecretApi>> = LazyLock::new(|| unsafe {
    let library = libc::dlopen(c"libsecret-1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
    if library.is_null() {
        return None;
    }
    let store = libc::dlsym(library, c"secret_password_store_sync".as_ptr());
    let lookup = libc::dlsym(library, c"secret_password_lookup_sync".as_ptr());
    let clear = libc::dlsym(library, c"secret_password_clear_sync".as_ptr());
    let free = libc::dlsym(library, c"secret_password_free".as_ptr());
    if store.is_null() || lookup.is_null() || clear.is_null() || free.is_null() {
        return None;
    }
    Some(SecretApi {
        store: std::mem::transmute::<*mut c_void, SecretStore>(store),
        lookup: std::mem::transmute::<*mut c_void, SecretLookup>(lookup),
        clear: std::mem::transmute::<*mut c_void, SecretClear>(clear),
        free: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_char)>(free),
    })
});

#[repr(C)]
struct SecretSchemaAttribute {
    name: *const c_char,
    kind: c_int,
}

#[repr(C)]
struct SecretSchema {
    name: *const c_char,
    flags: c_int,
    attributes: [SecretSchemaAttribute; 32],
    reserved: [*mut c_void; 8],
}

type SecretStore = unsafe extern "C" fn(*const SecretSchema, *const c_char, *const c_char, *const c_char, Object, *mut GError, ...) -> c_int;
type SecretLookup = unsafe extern "C" fn(*const SecretSchema, Object, *mut GError, ...) -> *mut c_char;
type SecretClear = unsafe extern "C" fn(*const SecretSchema, Object, *mut GError, ...) -> c_int;

struct SecretApi {
    store: SecretStore,
    lookup: SecretLookup,
    clear: SecretClear,
    free: unsafe extern "C" fn(*mut c_char),
}

unsafe impl Sync for SecretSchema {}

static SECRET_SCHEMA: SecretSchema = SecretSchema {
    name: c"com.busbar.Desktop".as_ptr(),
    flags: 0,
    attributes: [
        SecretSchemaAttribute { name: c"server".as_ptr(), kind: 0 },
        SecretSchemaAttribute { name: c"key".as_ptr(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
        SecretSchemaAttribute { name: null(), kind: 0 },
    ],
    reserved: [null_mut(); 8],
};

/// Shows the app's current page until its quit action runs.
pub fn show(app: &'static App) -> Result<(), Error> {
    let data = data_dir().map_err(|e| Error::Failed(format!("cannot create the app's data directory: {e}")))?;
    if activate_running(app) { return Ok(()); }
    let api = API.as_ref().map_err(|reason| Error::NoEngine(reason.clone()))?;
    let instance = match instance_listener(&data, app) {
        Ok(instance) => instance,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(Error::Failed(format!("cannot start the single-instance listener: {error}"))),
    };

    const SAFE_RENDERER: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
    if std::path::Path::new("/proc/driver/nvidia").exists() && std::env::var_os(SAFE_RENDERER).is_none() {
        unsafe { std::env::set_var(SAFE_RENDERER, "1") };
    }

    let data_path = c_path(data.clone())?;
    let cache_path = c_path(data.join("cache"))?;
    let cookies_path = c_path(data.join("cookies.sqlite"))?;
    let icon_path = write_icon(&data).map_err(|e| Error::Failed(format!("cannot write tray icon: {e}")))?;
    if let Err(error) = write_launcher(&data, &icon_path, app.is_remote()) {
        eprintln!("busbar-app: cannot write the launcher, the dock may show a generic icon: {error}");
    }
    let icon_path_c = c_path(icon_path).map_err(|e| Error::Failed(error_text(e)))?;

    unsafe {
        (api.g_set_prgname)(c"busbar".as_ptr());
        if (api.gtk_init_check)(null_mut(), null_mut()) == 0 {
            return Err(Error::Failed("no display: DISPLAY or WAYLAND_DISPLAY must name a running desktop".into()));
        }

        let manager = (api.webkit_website_data_manager_new)(
            c"base-data-directory".as_ptr(), data_path.as_ptr(),
            c"base-cache-directory".as_ptr(), cache_path.as_ptr(),
            null::<c_char>(),
        );
        let context = (api.webkit_web_context_new_with_website_data_manager)(manager);
        (api.webkit_cookie_manager_set_persistent_storage)(
            (api.webkit_web_context_get_cookie_manager)(context), cookies_path.as_ptr(), 1,
        );

        // The view must be made from this context, or cookies and storage go to the default one.
        let view = (api.webkit_web_view_new_with_context)(context);
        let user_content = (api.webkit_web_view_get_user_content_manager)(view);
        (api.webkit_user_content_manager_register_script_message_handler)(user_content, c"busbar".as_ptr());
        add_user_script(api, user_content, c"window.busbarPost = message => window.webkit.messageHandlers.busbar.postMessage(message);");
        add_user_script(api, user_content, c"window.busbarLoginResult = result => window.webkit.messageHandlers.busbar.postMessage(JSON.stringify({type:'login-result',...result}));");
        let settings = (api.webkit_web_view_get_settings)(view);
        (api.webkit_settings_set_javascript_can_open_windows_automatically)(settings, 1);
        (api.webkit_settings_set_javascript_can_access_clipboard)(settings, 1);
        connect(api, view, c"create", on_new_window as *const c_void, null_mut());

        let window = (api.gtk_window_new)(0);
        (api.gtk_window_set_title)(window, c"Busbar".as_ptr());
        (api.gtk_window_set_default_size)(window, 1280, 860);
        (api.gtk_container_add)(window, view);

        let mut state = Box::new(WindowState {
            menu: null_mut(), app, window, view,
            instance, timer: 0, html_page: false, hidden_once: false,
        });
        let state_ptr = &mut *state as *mut WindowState;
        create_tray(api, state_ptr, &icon_path_c);
        connect(api, window, c"key-press-event", on_key as *const c_void, null_mut());
        (api.g_unix_signal_add)(libc::SIGTERM, Some(on_terminate), null_mut());
        connect(api, window, c"delete-event", on_delete as *const c_void, state_ptr.cast());
        connect(api, window, c"destroy", on_destroy as *const c_void, state_ptr.cast());
        connect(api, view, c"load-changed", on_load_changed as *const c_void, state_ptr.cast());
        connect(api, view, c"load-failed", on_load_failed as *const c_void, state_ptr.cast());
        connect(api, user_content, c"script-message-received::busbar", on_script_message as *const c_void, state_ptr.cast());
        connect(api, context, c"download-started", on_download as *const c_void, window);
        state.timer = (api.g_timeout_add)(100, Some(on_instance_message), state_ptr.cast());

        match app.start_page() {
            Page::Url(url) => load_url(api, &mut state, &url),
            Page::Html(html) => load_html(api, &mut state, &html),
        }
        (api.gtk_widget_show_all)(window);
        (api.gtk_main)();
        if state.timer != 0 {
            (api.g_source_remove)(state.timer);
        }
        (api.g_object_unref)(context);
        (api.g_object_unref)(manager);
    }
    Ok(())
}

fn activate_running(app: &App) -> bool {
    let message = if app.is_choosing_server() { CHOOSE_SERVER } else { b"open" };
    instance_path().ok().and_then(|path| UnixStream::connect(path).ok()).is_some_and(|mut stream| {
        stream.write_all(message).is_ok()
    })
}

/// Sent by a second start that asks for the connect page.
const CHOOSE_SERVER: &[u8; 4] = b"form";

unsafe fn add_user_script(api: &Api, manager: Object, source: &CStr) {
    unsafe {
        let script = (api.webkit_user_script_new)(source.as_ptr(), 0, 0, null(), null());
        (api.webkit_user_content_manager_add_script)(manager, script);
        // A boxed type, not a GObject.
        (api.webkit_user_script_unref)(script);
    }
}

unsafe extern "C" fn on_terminate(_data: *mut c_void) -> c_int {
    if let Ok(api) = &*API {
        unsafe { (api.gtk_main_quit)() };
    }
    0
}

/// Ctrl+Q quits: without a tray there is no menu to quit from.
extern "C" fn on_key(_window: Object, event: Object, _data: *mut c_void) -> c_int {
    const CONTROL: c_uint = 1 << 2;
    let Ok(api) = &*API else { return 0 };
    let (mut key, mut modifiers) = (0, 0);
    unsafe {
        (api.gdk_event_get_keyval)(event, &mut key);
        (api.gdk_event_get_state)(event, &mut modifiers);
    }
    if modifiers & CONTROL == 0 || (key != c_uint::from(b'q') && key != c_uint::from(b'Q')) {
        return 0;
    }
    unsafe { (api.gtk_main_quit)() };
    1
}

fn instance_listener(data: &std::path::Path, app: &App) -> std::io::Result<Instance> {
    let path = instance_path_from(data);
    match UnixListener::bind(&path) {
        Ok(listener) => {
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(Instance { listener, path })
        }
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            if activate_running(app) {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "another Busbar window is already running"));
            }
            if UnixStream::connect(&path).is_err() {
                std::fs::remove_file(&path)?;
                let listener = UnixListener::bind(&path)?;
                std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
                listener.set_nonblocking(true)?;
                return Ok(Instance { listener, path });
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

fn instance_path() -> std::io::Result<PathBuf> {
    let data = data_dir()?;
    Ok(instance_path_from(&data))
}

fn instance_path_from(data: &std::path::Path) -> PathBuf {
    data.join(format!("instance-{}.sock", unsafe { libc::geteuid() }))
}

unsafe extern "C" fn on_instance_message(data: *mut c_void) -> c_int {
    let state = unsafe { &mut *data.cast::<WindowState>() };
    match state.instance.listener.accept() {
        Ok((mut stream, _)) => {
            let mut message = [0; 4];
            if stream.read(&mut message).is_ok_and(|count| count > 0) {
                if &message == CHOOSE_SERVER {
                    let effect = state.app.choose_server();
                    apply_effect(state, effect);
                    if !state.menu.is_null() {
                        let api = API.as_ref().expect("WebKit API loaded");
                        unsafe { fill_menu(api, state) };
                    }
                }
                apply_effect(state, Effect::Open);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(_) => {}
    }
    1
}

extern "C" fn on_delete(_window: Object, _event: Object, data: *mut c_void) -> c_int {
    let state = unsafe { &mut *data.cast::<WindowState>() };
    let action = state.app.close_action();
    let actual = if action == CloseAction::Tray && state.menu.is_null() { CloseAction::Minimize } else { action };
    let api = API.as_ref().expect("WebKit API loaded");
    unsafe {
        match actual {
            CloseAction::Tray => {
                if !state.hidden_once {
                    state.hidden_once = true;
                    if let Some(notice) = state.app.first_hide_notice() {
                        show_notice(api, state.window, notice);
                    }
                }
                (api.gtk_widget_hide)(state.window);
            }
            CloseAction::Minimize => (api.gtk_window_iconify)(state.window),
            CloseAction::Quit => (api.gtk_main_quit)(),
        }
    }
    1
}

extern "C" fn on_destroy(_window: Object, _data: *mut c_void) {
    if let Ok(api) = &*API {
        unsafe { (api.gtk_main_quit)() };
    }
}

extern "C" fn on_load_changed(view: Object, event: c_int, data: *mut c_void) {
    const LOAD_FINISHED: c_int = 3;
    let state = unsafe { &mut *data.cast::<WindowState>() };
    // The app's own pages take no login script, and a failed load also ends in "finished".
    if event != LOAD_FINISHED || state.html_page {
        return;
    }
    let api = API.as_ref().expect("WebKit API loaded");
    let url = unsafe { (api.webkit_web_view_get_uri)(view) };
    if url.is_null() {
        return;
    }
    let url = unsafe { CStr::from_ptr(url) }.to_string_lossy();
    if let Some(script) = state.app.on_loaded(&url)
        && let Ok(script) = CString::new(script)
    {
        unsafe { (api.webkit_web_view_run_javascript)(view, script.as_ptr(), null_mut(), null_mut(), null_mut()) };
    }
}

extern "C" fn on_script_message(_manager: Object, result: Object, data: *mut c_void) {
    let state = unsafe { &mut *data.cast::<WindowState>() };
    let api = API.as_ref().expect("WebKit API loaded");
    let source = unsafe { (api.webkit_web_view_get_uri)(state.view) };
    let source = if source.is_null() { "about:blank" } else { unsafe { CStr::from_ptr(source) }.to_str().unwrap_or("") };
    let accepts_source = state.app.accepts_message_source(source);
    if !accepts_source { return; }
    unsafe {
        let value = (api.webkit_javascript_result_get_js_value)(result);
        let json = (api.jsc_value_to_string)(value);
        if !json.is_null() {
            let message = CStr::from_ptr(json).to_string_lossy().into_owned();
            let effect = if state.html_page {
                state.app.on_message(&message)
            } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(&message)
                && matches!(value.get("type").and_then(serde_json::Value::as_str), Some("login-result" | "busbarLoginResult"))
                && state.app.accepts_message_source(source)
            {
                state.app.on_message(&message)
            } else {
                Effect::None
            };
            apply_effect(state, effect);
            (api.g_free)(json.cast());
        }
    }
}

fn load_url(api: &Api, state: &mut WindowState, url: &str) {
    state.html_page = false;
    if let Ok(url) = CString::new(url) {
        unsafe { (api.webkit_web_view_load_uri)(state.view, url.as_ptr()) };
    }
}

fn load_html(api: &Api, state: &mut WindowState, html: &str) {
    state.html_page = true;
    if let Ok(html) = CString::new(html) {
        unsafe { (api.webkit_web_view_load_html)(state.view, html.as_ptr(), null()) };
    }
}

extern "C" fn on_load_failed(_view: Object, _event: c_int, failing_uri: *const c_char, error: GError, data: *mut c_void) -> c_int {
    let state = unsafe { &mut *data.cast::<WindowState>() };
    let Some(url) = (!failing_uri.is_null()).then(|| unsafe { CStr::from_ptr(failing_uri) }.to_string_lossy()) else { return 0 };
    let reason = if error.is_null() { "Could not load server." } else {
        let error = unsafe { &*error.cast::<GErrorValue>() };
        const CANCELLED: c_int = 302;
        let api = API.as_ref().expect("WebKit API loaded");
        // A replaced load, or one that became a download, is not an unreachable server.
        if error.domain == unsafe { (api.webkit_policy_error_quark)() }
            || (error.code == CANCELLED && error.domain == unsafe { (api.webkit_network_error_quark)() })
        {
            return 0;
        }
        if error.message.is_null() { "Could not load server." } else { unsafe { CStr::from_ptr(error.message) }.to_str().unwrap_or("Could not load server.") }
    };
    match state.app.on_load_failed(&url, reason) {
        Effect::Load(page) => { apply_effect(state, Effect::Load(page)); 1 }
        _ => 0,
    }
}

fn apply_effect(state: &mut WindowState, effect: Effect) {
    let api = API.as_ref().expect("WebKit API loaded");
    match effect {
        Effect::None => {}
        Effect::Open => unsafe { (api.gtk_window_present)(state.window) },
        Effect::Load(Page::Url(url)) => load_url(api, state, &url),
        Effect::Load(Page::Html(html)) => load_html(api, state, &html),
        Effect::Quit => unsafe { (api.gtk_main_quit)() },
    }
}

fn show_notice(api: &Api, window: Object, message: &str) {
    let Ok(message) = CString::new(message) else { return };
    unsafe {
        let dialog = (api.gtk_message_dialog_new)(window, 0, 0, 2, c"%s".as_ptr(), message.as_ptr());
        (api.gtk_dialog_run)(dialog);
        (api.gtk_widget_destroy)(dialog);
    }
}

fn create_tray(api: &Api, state: *mut WindowState, icon_path: &CStr) {
    if !status_notifier_watcher_present(api) {
        return;
    }
    let Some(tray) = INDICATOR_API.as_ref() else { return };
    unsafe {
        let indicator = (tray.new)(c"busbar".as_ptr(), c"application-x-executable".as_ptr(), 0);
        (tray.set_status)(indicator, 1);
        (tray.set_icon_full)(indicator, icon_path.as_ptr(), c"Busbar".as_ptr());
        (*state).menu = (api.gtk_menu_new)();
        fill_menu(api, state);
        (tray.set_menu)(indicator, (*state).menu);
    }
}

fn status_notifier_watcher_present(api: &Api) -> bool {
    const SESSION_BUS: c_int = 2;
    unsafe {
        let connection = (api.g_bus_get_sync)(SESSION_BUS, null_mut(), null_mut());
        if connection.is_null() {
            return false;
        }
        // The floating argument tuple is consumed by the call.
        let args = (api.g_variant_new)(c"(s)".as_ptr(), c"org.kde.StatusNotifierWatcher".as_ptr());
        let reply = (api.g_dbus_connection_call_sync)(
            connection, c"org.freedesktop.DBus".as_ptr(), c"/org/freedesktop/DBus".as_ptr(),
            c"org.freedesktop.DBus".as_ptr(), c"NameHasOwner".as_ptr(), args,
            null_mut(), 0, -1, null_mut(), null_mut(),
        );
        let mut has_owner: c_int = 0;
        if !reply.is_null() {
            (api.g_variant_get)(reply, c"(b)".as_ptr(), &mut has_owner);
            (api.g_variant_unref)(reply);
        }
        (api.g_object_unref)(connection);
        has_owner != 0
    }
}

/// The tray host draws the menu itself and GTK never "shows" it, so it is refilled on every change.
unsafe fn fill_menu(api: &Api, state: *mut WindowState) {
    unsafe {
        let (menu, app) = ((*state).menu, (*state).app);
        (api.gtk_container_foreach)(menu, Some(destroy_menu_child), null_mut());
        for item in app.menu() {
            let label = CString::new(item.label).expect("menu labels have no NUL");
            let widget = match item.command {
                Command::OnClose(_) => {
                    let check = (api.gtk_check_menu_item_new_with_label)(label.as_ptr());
                    (api.gtk_check_menu_item_set_active)(check, i32::from(item.checked));
                    check
                }
                _ => (api.gtk_menu_item_new_with_label)(label.as_ptr()),
            };
            let context = Box::new(MenuContext { state, command: item.command });
            (api.g_signal_connect_data)(widget, c"activate".as_ptr(), on_menu_activate as *const c_void, Box::into_raw(context).cast(), Some(drop_menu_context), 0);
            (api.gtk_menu_shell_append)(menu, widget);
        }
        (api.gtk_widget_show_all)(menu);
    }
}

extern "C" fn destroy_menu_child(child: Object, _data: Object) {
    if let Ok(api) = &*API {
        unsafe { (api.gtk_widget_destroy)(child) };
    }
}

struct MenuContext {
    state: *mut WindowState,
    command: Command,
}

unsafe extern "C" fn drop_menu_context(data: *mut c_void, _closure: Object) {
    drop(unsafe { Box::from_raw(data.cast::<MenuContext>()) });
}

extern "C" fn on_menu_activate(_item: Object, data: *mut c_void) {
    // Copied out: refilling the menu destroys the item that owns `data`.
    let &MenuContext { state, command } = unsafe { &*data.cast::<MenuContext>() };
    let window = unsafe { &mut *state };
    let effect = window.app.handle(command);
    apply_effect(window, effect);
    if matches!(command, Command::OnClose(_)) {
        let api = API.as_ref().expect("WebKit API loaded");
        unsafe { fill_menu(api, state) };
    }
}

/// Opens external links in the user's browser; OAuth providers can refuse embedded engines.
extern "C" fn on_new_window(_view: Object, action: Object, _data: *mut c_void) -> Object {
    if let Ok(api) = &*API {
        unsafe {
            let uri = (api.webkit_uri_request_get_uri)((api.webkit_navigation_action_get_request)(action));
            if !uri.is_null() && CStr::from_ptr(uri).to_str().is_ok_and(crate::is_web_url) {
                (api.g_app_info_launch_default_for_uri)(uri, null_mut(), null_mut());
            }
        }
    }
    null_mut()
}

extern "C" fn on_download(_context: Object, download: Object, window: *mut c_void) {
    if let Ok(api) = &*API {
        unsafe { connect(api, download, c"decide-destination", on_save_as as *const c_void, window) };
    }
}

extern "C" fn on_save_as(download: Object, name: *const c_char, window: *mut c_void) -> c_int {
    const SAVE: c_int = 1;
    const ACCEPT: c_int = -3;
    const DOWNLOADS: c_int = 2;
    let Ok(api) = &*API else { return 0 };
    unsafe {
        let dialog = (api.gtk_file_chooser_native_new)(c"Save as".as_ptr(), window, SAVE, null(), null());
        (api.gtk_file_chooser_set_do_overwrite_confirmation)(dialog, 1);
        (api.gtk_file_chooser_set_current_name)(dialog, name);
        let downloads = (api.g_get_user_special_dir)(DOWNLOADS);
        if !downloads.is_null() { (api.gtk_file_chooser_set_current_folder)(dialog, downloads); }
        let uri = if (api.gtk_native_dialog_run)(dialog) == ACCEPT { (api.gtk_file_chooser_get_uri)(dialog) } else { null_mut() };
        if uri.is_null() {
            (api.webkit_download_cancel)(download);
        } else {
            (api.webkit_download_set_allow_overwrite)(download, 1);
            (api.webkit_download_set_destination)(download, uri);
            (api.g_free)(uri.cast());
        }
        (api.g_object_unref)(dialog);
    }
    1
}

unsafe fn connect(api: &Api, object: Object, signal: &CStr, handler: *const c_void, data: *mut c_void) {
    unsafe { (api.g_signal_connect_data)(object, signal.as_ptr(), handler, data, None, 0) };
}


pub fn secret_set(server: &str, password: &str) -> Result<(), String> {
    let api = SECRET.as_ref().ok_or_else(|| "libsecret is unavailable".to_owned())?;
    let server = CString::new(server).map_err(|e| e.to_string())?;
    let password = CString::new(password).map_err(|e| e.to_string())?;
    let mut error = null_mut();
    let result = unsafe {
        (api.store)(&SECRET_SCHEMA, c"default".as_ptr(), c"Busbar dashboard password".as_ptr(), password.as_ptr(), null_mut(), &mut error, c"server".as_ptr(), server.as_ptr(), c"key".as_ptr(), c"password".as_ptr(), null::<c_char>())
    };
    if result != 0 { return Ok(()); }
    Err(take_gerror(error).unwrap_or_else(|| "could not store password in the system keyring".into()))
}

pub fn secret_get(server: &str) -> Option<String> {
    let api = SECRET.as_ref()?;
    let server = CString::new(server).ok()?;
    let mut error = null_mut();
    let value = unsafe { (api.lookup)(&SECRET_SCHEMA, null_mut(), &mut error, c"server".as_ptr(), server.as_ptr(), c"key".as_ptr(), c"password".as_ptr(), null::<c_char>()) };
    if !error.is_null() { let _ = take_gerror(error); }
    if value.is_null() { return None; }
    let result = unsafe { CStr::from_ptr(value).to_string_lossy().into_owned() };
    unsafe { (api.free)(value) };
    Some(result)
}

pub fn secret_delete(server: &str) {
    let (Some(api), Ok(server)) = (SECRET.as_ref(), CString::new(server)) else { return };
    let mut error = null_mut();
    unsafe {
        (api.clear)(&SECRET_SCHEMA, null_mut(), &mut error, c"server".as_ptr(), server.as_ptr(), c"key".as_ptr(), c"password".as_ptr(), null::<c_char>());
    }
    if !error.is_null() { let _ = take_gerror(error); }
}

fn take_gerror(error: GError) -> Option<String> {
    if error.is_null() { return None; }
    let api = API.as_ref().ok()?;
    let value = unsafe { &*error.cast::<GErrorValue>() };
    let message = if value.message.is_null() { "system keyring error".into() } else { unsafe { CStr::from_ptr(value.message).to_string_lossy().into_owned() } };
    unsafe { (api.g_error_free)(error) };
    Some(message)
}

fn data_dir() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")))
        .ok_or_else(|| std::io::Error::other("HOME is not set"))?;
    let dir = base.join("busbar-app");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

fn write_icon(data: &std::path::Path) -> std::io::Result<PathBuf> {
    const ICON: &[u8] = include_bytes!("../../../web/public/icons/icon-192.png");
    let path = data.join("busbar.png");
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
        Ok(mut file) => file.write_all(ICON)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    Ok(path)
}

/// Wayland docks take a window's icon from the launcher named after its app id, which GTK sets to
/// the program name. A launcher the user made is left alone.
fn write_launcher(data: &std::path::Path, icon: &std::path::Path, remote: bool) -> std::io::Result<()> {
    const MARKER: &str = "X-Busbar-App=true";
    let command = std::env::current_exe()?.with_file_name("busbar");
    let (Some(command), Some(icon), Some(base)) = (command.to_str(), icon.to_str(), data.parent()) else { return Ok(()) };
    // shortcut: no launcher for a path Exec would need escapes for, add them if someone has one.
    if command.contains(['"', '`', '$', '\\', '%', '\n']) {
        return Ok(());
    }
    let remote = if remote { " --remote" } else { "" };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Busbar\nComment=Busbar dashboard\nExec=\"{command}\" --app{remote}\n\
         TryExec={command}\nIcon={icon}\nTerminal=false\nCategories=Development;\nStartupWMClass=busbar\n{MARKER}\n"
    );
    let path = base.join("applications/busbar.desktop");
    match std::fs::read_to_string(&path) {
        Ok(current) if current == entry || !current.contains(MARKER) => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(base.join("applications"))?,
        Err(error) => return Err(error),
    }
    std::fs::write(path, entry)
}

fn c_path(path: PathBuf) -> Result<CString, Error> {
    CString::new(path.into_os_string().into_encoded_bytes()).map_err(|e| Error::Failed(e.to_string()))
}

fn error_text(error: Error) -> String {
    match error { Error::NoEngine(reason) | Error::Failed(reason) => reason }
}

