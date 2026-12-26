//! A GTK 3 window around WebKitGTK 4.1, called through its C API. The library is opened at run
//! time, so a machine without it gets a message instead of a loader error.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::LazyLock,
};

type Object = *mut c_void;

pub enum Error {
    /// WebKitGTK is not installed.
    NoEngine(String),
    Failed(String),
}

macro_rules! api {
    ($($name:ident: $signature:ty;)*) => {
        struct Api { $($name: $signature,)* }

        impl Api {
            /// `library` must stay open for the life of the process.
            unsafe fn load(library: *mut c_void) -> Result<Self, String> {
                Ok(Self { $($name: {
                    let name = concat!(stringify!($name), "\0");
                    // dlsym also searches the libraries WebKitGTK depends on (GTK, GLib).
                    let symbol = unsafe { libc::dlsym(library, name.as_ptr().cast()) };
                    if symbol.is_null() {
                        return Err(format!("WebKitGTK has no {}", stringify!($name)));
                    }
                    // SAFETY: the signature is the one the library's headers declare.
                    unsafe { std::mem::transmute::<*mut c_void, $signature>(symbol) }
                },)* })
            }
        }
    };
}

api! {
    g_set_prgname: unsafe extern "C" fn(*const c_char);
    g_signal_connect_data: unsafe extern "C" fn(Object, *const c_char, *const c_void, *mut c_void, *const c_void, c_uint) -> c_ulong;
    g_app_info_launch_default_for_uri: unsafe extern "C" fn(*const c_char, Object, *mut Object) -> c_int;
    g_free: unsafe extern "C" fn(*mut c_void);
    g_get_user_special_dir: unsafe extern "C" fn(c_int) -> *const c_char;
    g_object_unref: unsafe extern "C" fn(Object);
    gtk_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int;
    gtk_window_new: unsafe extern "C" fn(c_int) -> Object;
    gtk_window_set_title: unsafe extern "C" fn(Object, *const c_char);
    gtk_window_set_default_size: unsafe extern "C" fn(Object, c_int, c_int);
    gtk_container_add: unsafe extern "C" fn(Object, Object);
    gtk_widget_show_all: unsafe extern "C" fn(Object);
    gtk_main: unsafe extern "C" fn();
    gtk_main_quit: unsafe extern "C" fn();
    gtk_file_chooser_native_new: unsafe extern "C" fn(*const c_char, Object, c_int, *const c_char, *const c_char) -> Object;
    gtk_file_chooser_set_do_overwrite_confirmation: unsafe extern "C" fn(Object, c_int);
    gtk_file_chooser_set_current_name: unsafe extern "C" fn(Object, *const c_char);
    gtk_file_chooser_set_current_folder: unsafe extern "C" fn(Object, *const c_char) -> c_int;
    gtk_file_chooser_get_uri: unsafe extern "C" fn(Object) -> *mut c_char;
    gtk_native_dialog_run: unsafe extern "C" fn(Object) -> c_int;
    webkit_website_data_manager_new: unsafe extern "C" fn(*const c_char, ...) -> Object;
    webkit_web_context_new_with_website_data_manager: unsafe extern "C" fn(Object) -> Object;
    webkit_web_context_get_cookie_manager: unsafe extern "C" fn(Object) -> Object;
    webkit_cookie_manager_set_persistent_storage: unsafe extern "C" fn(Object, *const c_char, c_int);
    webkit_web_view_new_with_context: unsafe extern "C" fn(Object) -> Object;
    webkit_web_view_get_settings: unsafe extern "C" fn(Object) -> Object;
    webkit_settings_set_javascript_can_open_windows_automatically: unsafe extern "C" fn(Object, c_int);
    webkit_settings_set_javascript_can_access_clipboard: unsafe extern "C" fn(Object, c_int);
    webkit_web_view_load_uri: unsafe extern "C" fn(Object, *const c_char);
    webkit_navigation_action_get_request: unsafe extern "C" fn(Object) -> Object;
    webkit_uri_request_get_uri: unsafe extern "C" fn(Object) -> *const c_char;
    webkit_download_set_allow_overwrite: unsafe extern "C" fn(Object, c_int);
    webkit_download_set_destination: unsafe extern "C" fn(Object, *const c_char);
    webkit_download_cancel: unsafe extern "C" fn(Object);
}

static API: LazyLock<Result<Api, String>> = LazyLock::new(|| {
    // SAFETY: the library is never closed, and dlerror's text is copied at once.
    unsafe {
        let library = libc::dlopen(c"libwebkit2gtk-4.1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
        if library.is_null() {
            return Err(CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned());
        }
        Api::load(library)
    }
});

/// Shows `url` and returns when the window is closed.
pub fn show(url: &str) -> Result<(), Error> {
    let url = CString::new(url).map_err(|e| Error::Failed(e.to_string()))?;
    let data = data_dir().map_err(|e| Error::Failed(format!("cannot create the app's data directory: {e}")))?;
    let cache = c_path(data.join("cache"))?;
    let cookies = c_path(data.join("cookies.sqlite"))?;
    let data = c_path(data)?;
    let api = API.as_ref().map_err(|reason| Error::NoEngine(reason.clone()))?;

    const SAFE_RENDERER: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
    if std::path::Path::new("/proc/driver/nvidia").exists() && std::env::var_os(SAFE_RENDERER).is_none() {
        // With NVIDIA's driver under X11 WebKitGTK cannot allocate its buffers and the window stays blank.
        // SAFETY: no other thread exists before gtk_init_check.
        unsafe { std::env::set_var(SAFE_RENDERER, "1") };
    }

    // SAFETY: every call below follows the C API's contract; all of them run on this thread, the
    // strings outlive the calls, and GTK owns the widgets once they are added to the window.
    unsafe {
        // Names the window for the desktop: the .desktop file and its icon are found by it.
        (api.g_set_prgname)(c"busbar".as_ptr());
        if (api.gtk_init_check)(null_mut(), null_mut()) == 0 {
            return Err(Error::Failed("no display: DISPLAY or WAYLAND_DISPLAY must name a running desktop".into()));
        }

        let manager = (api.webkit_website_data_manager_new)(
            c"base-data-directory".as_ptr(),
            data.as_ptr(),
            c"base-cache-directory".as_ptr(),
            cache.as_ptr(),
            null::<c_char>(),
        );
        let context = (api.webkit_web_context_new_with_website_data_manager)(manager);
        const SQLITE: c_int = 1;
        // Without this the login cookie is gone at every start.
        (api.webkit_cookie_manager_set_persistent_storage)(
            (api.webkit_web_context_get_cookie_manager)(context),
            cookies.as_ptr(),
            SQLITE,
        );

        let view = (api.webkit_web_view_new_with_context)(context);
        let settings = (api.webkit_web_view_get_settings)(view);
        // The dashboard opens provider logins after a request, when the click no longer counts.
        (api.webkit_settings_set_javascript_can_open_windows_automatically)(settings, 1);
        (api.webkit_settings_set_javascript_can_access_clipboard)(settings, 1);
        connect(api, view, c"create", on_new_window as *const c_void, null_mut());

        const TOPLEVEL: c_int = 0;
        let window = (api.gtk_window_new)(TOPLEVEL);
        (api.gtk_window_set_title)(window, c"Busbar".as_ptr());
        (api.gtk_window_set_default_size)(window, 1280, 860);
        (api.gtk_container_add)(window, view);
        connect(api, window, c"destroy", on_destroy as *const c_void, null_mut());
        connect(api, context, c"download-started", on_download as *const c_void, window);
        (api.webkit_web_view_load_uri)(view, url.as_ptr());
        (api.gtk_widget_show_all)(window);
        (api.gtk_main)();
    }
    Ok(())
}

unsafe fn connect(api: &Api, object: Object, signal: &CStr, handler: *const c_void, data: *mut c_void) {
    unsafe { (api.g_signal_connect_data)(object, signal.as_ptr(), handler, data, null(), 0) };
}

/// A link or popup that wants a window of its own goes to the user's browser. Provider logins need
/// that: Google refuses embedded engines, and the dashboard polls the gateway for the result.
extern "C" fn on_new_window(_view: Object, action: Object, _data: *mut c_void) -> Object {
    if let Ok(api) = &*API {
        // SAFETY: WebKit passes a live navigation action; the URI is copied by the callee.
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
        // SAFETY: the download is live, and the window outlives the main loop that runs this.
        unsafe { connect(api, download, c"decide-destination", on_save_as as *const c_void, window) };
    }
}

/// Asks where to save. WebKit's own handler replaces a file of the same name without a word, and an
/// exported API key file cannot be made again.
extern "C" fn on_save_as(download: Object, name: *const c_char, window: *mut c_void) -> c_int {
    const SAVE: c_int = 1;
    const ACCEPT: c_int = -3;
    const DOWNLOADS: c_int = 2;
    let Ok(api) = &*API else { return 0 };
    // SAFETY: WebKit passes a live download and name; the dialog and its URI are released here.
    unsafe {
        let dialog = (api.gtk_file_chooser_native_new)(c"Save as".as_ptr(), window, SAVE, null(), null());
        (api.gtk_file_chooser_set_do_overwrite_confirmation)(dialog, 1);
        (api.gtk_file_chooser_set_current_name)(dialog, name);
        let downloads = (api.g_get_user_special_dir)(DOWNLOADS);
        if !downloads.is_null() {
            (api.gtk_file_chooser_set_current_folder)(dialog, downloads);
        }
        let uri = if (api.gtk_native_dialog_run)(dialog) == ACCEPT {
            (api.gtk_file_chooser_get_uri)(dialog)
        } else {
            null_mut()
        };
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

extern "C" fn on_destroy(_window: Object, _data: *mut c_void) {
    if let Ok(api) = &*API {
        // SAFETY: called from the main loop this quits.
        unsafe { (api.gtk_main_quit)() };
    }
}

/// `$XDG_DATA_HOME/busbar-app`, private because it holds the login cookie.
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

fn c_path(path: PathBuf) -> Result<CString, Error> {
    CString::new(path.into_os_string().into_encoded_bytes()).map_err(|e| Error::Failed(e.to_string()))
}
