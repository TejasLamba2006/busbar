//! A Win32 window around the Microsoft Edge WebView2 runtime that Windows ships. The loader is
//! linked statically, so only the runtime has to be present.

// `Result` is named so the one in `webview2_com`'s glob does not take its place.
use std::{
    cell::RefCell,
    collections::VecDeque,
    mem,
    path::Path,
    ptr::{null, null_mut},
    result::Result,
    sync::LazyLock,
    time::Duration,
};

use crate::app::{App, CloseAction, Command, Effect, Page};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use webview2_com::take_pwstr;
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_POINTER, GetLastError, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM, ERROR_ALREADY_EXISTS},
        Graphics::Gdi::{COLOR_WINDOW, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        Security::Credentials::{
            CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CredDeleteW, CredFree, CredReadW, CredWriteW,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            Console::{ATTACH_PARENT_PROCESS, AttachConsole},
            LibraryLoader::{EnumResourceNamesW, FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource},
            Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
            WindowsProgramming::GetUserNameW,
        },
        UI::{
            HiDpi::{
                AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetProcessDpiAwarenessContext,
            },
            Shell::{
                FileSaveDialog, IFileSaveDialog, IShellItem, NOTIFYICONDATAW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIIF_INFO,
                NIM_ADD, NIM_DELETE, NIM_MODIFY, ShellExecuteW, Shell_NotifyIconW, SHCreateItemFromParsingName,
                SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
                DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, IDC_ARROW, IsIconic, IsWindowVisible,
                LoadCursorW, MSG, MF_CHECKED, MF_STRING, PostMessageW, PostQuitMessage, RegisterClassW,
                RegisterWindowMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, TrackPopupMenu,
                TranslateMessage, CW_USEDEFAULT, LR_DEFAULTSIZE, SW_RESTORE,
                SW_SHOWNORMAL, SW_MINIMIZE, SWP_NOACTIVATE, SWP_NOZORDER, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
                WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_LBUTTONUP, WM_MOVE, WM_NULL, WM_RBUTTONUP,
                WM_SETFOCUS, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW, SW_HIDE,
            },
        },
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
};

pub enum Error {
    /// The WebView2 runtime is not installed.
    NoEngine(String),
    Failed(String),
}

impl From<windows::core::Error> for Error {
    fn from(error: windows::core::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<webview2_com::Error> for Error {
    fn from(error: webview2_com::Error) -> Self {
        Self::Failed(format!("WebView2 failed to start: {error}"))
    }
}

thread_local! {
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<WindowState>> = const { RefCell::new(None) };
    static INSTANCE_MUTEX: RefCell<Option<windows::Win32::Foundation::HANDLE>> = const { RefCell::new(None) };
    /// Downloads waiting for their Save dialog.
    static SAVES: RefCell<VecDeque<(ICoreWebView2DownloadStartingEventArgs, ICoreWebView2Deferral)>> =
        const { RefCell::new(VecDeque::new()) };
}

struct WindowState {
    app: &'static App,
    window: HWND,
    html_page: bool,
    html_pending: bool,
    tray_added: bool,
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
}

static ACTIVATE_MESSAGE: LazyLock<u32> = LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("Busbar.Activate.2")) });
static TASKBAR_CREATED: LazyLock<u32> = LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });

/// The program has no console of its own (no window flashes from a shortcut). Started from a
/// terminal, it borrows that one so errors are still printed; redirected handles are kept.
pub fn attach_console() {
    // SAFETY: takes no pointers; failure (no parent console) leaves the process as it was.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Shows the app-owned start page and returns when the window quits.
pub fn show(app: &'static App) -> Result<(), Error> {
    let mutex_name = HSTRING::from(format!("Local\\Busbar-{}", current_username()?));
    // SAFETY: the mutex name is valid for this call and its handle remains open for the app lifetime.
    let mutex = unsafe { CreateMutexW(None, false, &mutex_name)? };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { let _ = CloseHandle(mutex); }
        if activate_window(app.is_choosing_server()) { return Ok(()); }
        return Err(Error::Failed("another Busbar instance is starting".into()));
    }
    check_runtime()?;
    INSTANCE_MUTEX.with_borrow_mut(|slot| *slot = Some(mutex));
    let data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| Error::Failed("LOCALAPPDATA is not set".into()))?;
    let data = HSTRING::from(Path::new(&data).join("busbar-app").as_os_str());
    let page = app.start_page();
    let _ = *ACTIVATE_MESSAGE;
    let _ = *TASKBAR_CREATED;
    let icon = load_app_icon()?;
    let window = unsafe {
        // Fails only when the manifest or an earlier call already chose a mode.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        create_window(icon)?
    };
    STATE.with_borrow_mut(|state| *state = Some(WindowState {
        app,
        window,
        html_page: false,
        html_pending: matches!(&page, Page::Html(_)),
        tray_added: add_tray(window, icon),
        icon,
    }));
    let controller = create_controller(window, data)?;
    // SAFETY: the controller and its view are live COM objects used on their own thread; the
    // handlers own their captures, and the strings outlive the calls.
    unsafe {
        let view = controller.CoreWebView2()?;
        let mut token = 0;
        view.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut source = PWSTR::null();
                args.Source(&mut source)?;
                let source = take_pwstr(source);
                let app = STATE.with_borrow(|state| state.as_ref().map(|state| state.app));
                let active = STATE.with_borrow(|state| state.as_ref().is_some_and(|state| {
                    IsWindowVisible(state.window).as_bool() && !IsIconic(state.window).as_bool()
                        && state.app.accepts_message_source(&source)
                }));
                if !active { return Ok(()) }
                let mut json = PWSTR::null();
                args.TryGetWebMessageAsString(&mut json)?;
                let json = take_pwstr(json);
                if let Some(app) = app { apply_effect(app.on_message(&json), window); }
                Ok(())
            })),
            &mut token,
        )?;
        let navigation_view = view.clone();
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut succeeded = windows::core::BOOL(0);
                args.IsSuccess(&mut succeeded)?;
                let mut url = PWSTR::null();
                navigation_view.Source(&mut url)?;
                let url = take_pwstr(url);
                let app = STATE.with_borrow(|state| state.as_ref().map(|state| state.app));
                if !succeeded.as_bool() {
                    let mut status = 0;
                    if let Ok(details) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                        details.HttpStatusCode(&mut status)?;
                    }
                    if let Some(app) = app {
                        let reason = if status > 0 { format!("Server returned HTTP {status}.") } else { "The server could not be reached.".to_owned() };
                        apply_effect(app.on_load_failed(&url, &reason), window);
                    }
                    return Ok(());
                }
                if let Some(script) = app.and_then(|app| app.on_loaded(&url)) {
                    let bridge = "window.busbarLoginResult = result => window.chrome.webview.postMessage(JSON.stringify({type:'busbarLoginResult',...result}));";
                    let bridge = CoTaskMemPWSTR::from(bridge);
                    navigation_view.ExecuteScript(*bridge.as_ref().as_pcwstr(), &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))))?;
                    let javascript = CoTaskMemPWSTR::from(script.as_str());
                    navigation_view.ExecuteScript(*javascript.as_ref().as_pcwstr(), &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))))?;
                }
                let html = STATE.with_borrow_mut(|state| state.as_mut().is_some_and(|state| {
                    if state.html_pending && url == "about:blank" {
                        state.html_page = true;
                        state.html_pending = false;
                    }
                    state.html_page
                }));
                if html {
                    let javascript = CoTaskMemPWSTR::from("window.busbarPost = json => window.chrome.webview.postMessage(json);");
                    navigation_view.ExecuteScript(*javascript.as_ref().as_pcwstr(), &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))))?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                // A link or popup that wants a window of its own goes to the user's browser.
                // Provider logins need that: Google refuses embedded engines.
                args.SetHandled(true)?;
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if crate::is_web_url(&uri) {
                    ShellExecuteW(Some(window), w!("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                // Replaces the built-in download flyout with our Save dialog. The dialog runs a
                // message loop, which WebView2 forbids inside its callbacks, so it opens later.
                args.SetHandled(true)?;
                let deferral = args.GetDeferral()?;
                SAVES.with_borrow_mut(|saves| saves.push_back((args, deferral)));
                PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0))
            })),
            &mut token,
        )?;
        CONTROLLER.set(Some(controller.clone()));
        fit(window);
        match page {
            Page::Url(url) => { view.Navigate(&HSTRING::from(url))?; }
            Page::Html(html) => {
                STATE.with_borrow_mut(|state| if let Some(state) = state { state.html_page = false; state.html_pending = true });
                view.NavigateToString(&HSTRING::from(html))?;
            }
        }
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        controller.SetIsVisible(true)?;
        controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?;

        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, None, 0, 0).0 {
                0 => break,
                -1 => return Err(windows::core::Error::from_thread().into()),
                _ => {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        CONTROLLER.set(None);
        STATE.with_borrow_mut(|state| *state = None);
        INSTANCE_MUTEX.with_borrow_mut(|mutex| if let Some(mutex) = mutex.take() { let _ = CloseHandle(mutex); });
        let _ = controller.Close();
    }
    Ok(())
}

fn check_runtime() -> Result<(), Error> {
    let mut version = PWSTR::null();
    // SAFETY: a null folder asks for the installed runtime; `version` receives a string that
    // take_pwstr frees.
    let found = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::from_raw(null()), &mut version) };
    let version = take_pwstr(version);
    match found {
        Ok(()) if !version.is_empty() => Ok(()),
        Ok(()) => Err(Error::NoEngine("the Microsoft Edge WebView2 runtime is not installed".into())),
        Err(error) => Err(Error::NoEngine(format!("the Microsoft Edge WebView2 runtime is not installed: {error}"))),
    }
}

/// A hidden window, 1280x860 at 100 % scaling, inside the work area of its monitor.
///
/// # Safety
/// Call once, on the thread that pumps the messages.
unsafe fn create_window(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> windows::core::Result<HWND> {
    // SAFETY: the class name and procedure are static, and the rectangles are locals.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
            lpszClassName: w!("BusbarApp"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!("Busbar"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )?;

        let dpi = GetDpiForWindow(window);
        let scaled = |length: i32| (i64::from(length) * i64::from(dpi) / 96) as i32;
        let mut frame = RECT { left: 0, top: 0, right: scaled(1280), bottom: scaled(860) };
        AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), dpi)?;
        let mut monitor = MONITORINFO { cbSize: mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut monitor).ok()?;
        let work = monitor.rcWork;
        let width = (frame.right - frame.left).min(work.right - work.left);
        let height = (frame.bottom - frame.top).min(work.bottom - work.top);
        SetWindowPos(
            window,
            None,
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
        Ok(window)
    }
}

fn create_controller(window: HWND, data: HSTRING) -> Result<ICoreWebView2Controller, Error> {
    let (sender, receiver) = std::sync::mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: the folder string lives in this closure for the whole call.
            unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data, None, &handler) }
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |status, environment| {
            status?;
            let _ = sender.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )?;
    let environment = receiver.recv().map_err(|_| Error::from(webview2_com::Error::SendError))??;

    let (sender, receiver) = std::sync::mpsc::channel();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: the window is live and belongs to this thread.
            unsafe { environment.CreateCoreWebView2Controller(window, &handler) }
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |status, controller| {
            status?;
            let _ = sender.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )?;
    Ok(receiver.recv().map_err(|_| Error::from(webview2_com::Error::SendError))??)
}

/// The controller, taken out of its cell so a re-entrant message finds the cell free.
fn controller() -> Option<ICoreWebView2Controller> {
    CONTROLLER.with_borrow(Clone::clone)
}

fn fit(window: HWND) {
    if let Some(controller) = controller() {
        let mut client = RECT::default();
        // SAFETY: the window and controller are live on this thread.
        unsafe {
            if GetClientRect(window, &mut client).is_ok() {
                let _ = controller.SetBounds(client);
            }
        }
    }
}

extern "system" fn window_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if *ACTIVATE_MESSAGE != 0 && message == *ACTIVATE_MESSAGE {
        let app = STATE.with_borrow(|state| state.as_ref().map(|state| state.app));
        if wparam.0 == CHOOSE_SERVER && let Some(app) = app {
            apply_effect(app.choose_server(), window);
        }
        open_from_command(window);
        return LRESULT(0);
    }
    if *TASKBAR_CREATED != 0 && message == *TASKBAR_CREATED {
        let icon = STATE.with_borrow(|state| state.as_ref().map(|state| state.icon));
        if let Some(icon) = icon {
            let added = add_tray(window, icon);
            STATE.with_borrow_mut(|state| if let Some(state) = state { state.tray_added = added });
        }
        return LRESULT(0);
    }
    match message {
        WM_CLOSE => close_window(window),
        WM_APP_TRAY => match lparam.0 as u32 {
            WM_LBUTTONUP => open_from_command(window),
            WM_RBUTTONUP => show_tray_menu(window),
            _ => {}
        },
        WM_SIZE => {
            let visible = unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() };
            if let Some(controller) = controller() { let _ = unsafe { controller.SetIsVisible(visible) }; }
            if visible { fit(window); }
        }
        WM_MOVE => {
            if let Some(controller) = controller() {
                // SAFETY: a live controller on its own thread.
                let _ = unsafe { controller.NotifyParentWindowPositionChanged() };
            }
        }
        WM_SETFOCUS => {
            if let Some(controller) = controller() {
                // SAFETY: a live controller on its own thread.
                let _ = unsafe { controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
            }
        }
        WM_DPICHANGED => {
            // SAFETY: for this message Windows passes a pointer to the suggested rectangle.
            unsafe {
                let suggested = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    window,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        WM_APP => {
            while let Some((args, deferral)) = SAVES.with_borrow_mut(VecDeque::pop_front) {
                // SAFETY: the args stay valid until the deferral completes, on this thread.
                unsafe {
                    if save_as(window, &args).is_err() {
                        let _ = args.SetCancel(true);
                    }
                    let _ = deferral.Complete();
                }
            }
        }
        // SAFETY: ends this thread's message loop.
        WM_DESTROY => {
            remove_tray(window);
            if let Some(controller) = controller() { let _ = unsafe { controller.SetIsVisible(false) }; }
            if let Some(icon) = STATE.with_borrow(|state| state.as_ref().map(|state| state.icon)) {
                let _ = unsafe { DestroyIcon(icon) };
            }
            INSTANCE_MUTEX.with_borrow_mut(|mutex| if let Some(mutex) = mutex.take() { unsafe { let _ = CloseHandle(mutex); } });
            unsafe { PostQuitMessage(0) }
        }
        // SAFETY: forwards the message exactly as received.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

const WM_APP_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
/// `wparam` of the activate message when the second start asks for the connect page.
const CHOOSE_SERVER: usize = 1;

fn current_username() -> Result<String, Error> {
    let mut name = [0u16; 257];
    let mut length = name.len() as u32;
    // SAFETY: the buffer is writable for its reported length.
    unsafe { GetUserNameW(Some(PWSTR(name.as_mut_ptr())), &mut length)?; }
    String::from_utf16(&name[..length.saturating_sub(1) as usize])
        .map_err(|error| Error::Failed(format!("Windows returned an invalid username: {error}")))
}

fn activate_window(choose_server: bool) -> bool {
    let name = match current_username() {
        Ok(name) => HSTRING::from(format!("Local\\Busbar-{name}")),
        Err(_) => return false,
    };
    // SAFETY: the mutex is only probed by name and closed immediately.
    let Ok(mutex) = (unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) }) else { return false };
    unsafe { let _ = CloseHandle(mutex); }
    let message = *ACTIVATE_MESSAGE;
    // The first process can own the mutex briefly before CreateWindowExW publishes its HWND.
    for _ in 0..40 {
        let window = unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowW(w!("BusbarApp"), w!("Busbar")) };
        if let Ok(window) = window {
            let choose = if choose_server { CHOOSE_SERVER } else { 0 };
            unsafe { let _ = PostMessageW(Some(window), message, WPARAM(choose), LPARAM(0)); }
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn close_window(window: HWND) {
    let Some((app, tray_added)) = STATE.with_borrow(|state| state.as_ref().map(|state| (state.app, state.tray_added))) else { return };
    let configured = app.close_action();
    let action = match configured {
        CloseAction::Tray if !tray_added => CloseAction::Minimize,
        action => action,
    };
    match action {
        CloseAction::Tray => {
            if let Some(controller) = controller() { let _ = unsafe { controller.SetIsVisible(false) }; }
            unsafe { let _ = ShowWindow(window, SW_HIDE); }
            if let Some(notice) = app.first_hide_notice() { show_balloon(window, notice); }
        }
        CloseAction::Minimize => { unsafe { let _ = ShowWindow(window, SW_MINIMIZE); } }
        CloseAction::Quit => apply_effect(Effect::Quit, window),
    }
}

fn open_from_command(window: HWND) {
    let Some(app) = STATE.with_borrow(|state| state.as_ref().map(|state| state.app)) else { return };
    let effect = app.handle(Command::Open);
    apply_effect(effect, window);
}

fn open_window(window: HWND) {
    unsafe {
        let _ = ShowWindow(window, SW_RESTORE);
        let _ = SetForegroundWindow(window);
    }
    if let Some(controller) = controller() { let _ = unsafe { controller.SetIsVisible(true) }; }
    fit(window);
}

fn apply_effect(effect: Effect, window: HWND) {
    match effect {
        Effect::None => {}
        Effect::Open => open_window(window),
        Effect::Load(page) => {
            let Some(view) = controller().and_then(|controller| unsafe { controller.CoreWebView2().ok() }) else { return };
            let result = match page {
                Page::Url(url) => {
                    STATE.with_borrow_mut(|state| if let Some(state) = state { state.html_page = false; state.html_pending = false });
                    unsafe { view.Navigate(&HSTRING::from(url)) }
                }
                Page::Html(html) => {
                    STATE.with_borrow_mut(|state| if let Some(state) = state { state.html_page = false; state.html_pending = true });
                    unsafe { view.NavigateToString(&HSTRING::from(html)) }
                }
            };
            if let Err(error) = result { eprintln!("busbar-app: WebView2 navigation failed: {error}"); }
        }
        Effect::Quit => {
            remove_tray(window);
            unsafe { let _ = DestroyWindow(window); }
        }
    }
}

fn show_tray_menu(window: HWND) {
    let Some(app) = STATE.with_borrow(|state| state.as_ref().map(|state| state.app)) else { return };
    let items = app.menu();
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    for (index, item) in items.iter().enumerate() {
        let label = HSTRING::from(item.label);
        let flags = MF_STRING | if item.checked { MF_CHECKED } else { Default::default() };
        if unsafe { AppendMenuW(menu, flags, index + 1, &label) }.is_err() { unsafe { let _ = DestroyMenu(menu); } return; }
    }
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(window);
        let selected = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, window, None).0;
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if selected > 0 && let Some(item) = items.get(selected as usize - 1) {
            let effect = app.handle(item.command);
            apply_effect(effect, window);
        }
    }
}

fn tray_data(window: HWND, icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: TRAY_ID,
        uFlags: NIF_MESSAGE | NIF_ICON,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tooltip = "Busbar".encode_utf16().chain(std::iter::once(0));
    for (destination, value) in data.szTip.iter_mut().zip(tooltip) { *destination = value; }
    data
}

fn add_tray(window: HWND, icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> bool {
    let data = tray_data(window, icon);
    unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
}

fn remove_tray(window: HWND) {
    let icon = STATE.with_borrow(|state| state.as_ref().map(|state| state.icon));
    if let Some(icon) = icon {
        let data = tray_data(window, icon);
        unsafe { let _ = Shell_NotifyIconW(NIM_DELETE, &data); }
        STATE.with_borrow_mut(|state| if let Some(state) = state { state.tray_added = false });
    }
}

fn show_balloon(window: HWND, message: &str) {
    let Some(icon) = STATE.with_borrow(|state| state.as_ref().map(|state| state.icon)) else { return };
    let mut data = tray_data(window, icon);
    data.uFlags |= NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    for (destination, value) in data.szInfo.iter_mut().zip(message.encode_utf16().chain(std::iter::once(0))) { *destination = value; }
    for (destination, value) in data.szInfoTitle.iter_mut().zip("Busbar".encode_utf16().chain(std::iter::once(0))) { *destination = value; }
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &data); }
}

fn load_app_icon() -> Result<windows::Win32::UI::WindowsAndMessaging::HICON, Error> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, HICON, RT_GROUP_ICON};
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
    let mut icon = None;
    unsafe {
        let _ = EnumResourceNamesW(
            Some(instance.into()),
            RT_GROUP_ICON,
            Some(first_group_icon),
            (&mut icon as *mut Option<HICON>) as isize,
        );
    }
    if let Some(icon) = icon { return Ok(icon); }
    let ico = include_bytes!("../../../web/public/favicon.ico");
    if ico.len() < 22 || ico[..4] != [0, 0, 1, 0] { return Err(Error::Failed("embedded Busbar icon is invalid".into())); }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let entries = ico.get(6..6 + count.checked_mul(16).ok_or_else(|| Error::Failed("embedded Busbar icon is invalid".into()))?).ok_or_else(|| Error::Failed("embedded Busbar icon is truncated".into()))?;
    for entry in entries.as_chunks::<16>().0 {
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        let bytes = ico.get(offset..offset.checked_add(size).ok_or_else(|| Error::Failed("embedded Busbar icon is invalid".into()))?).ok_or_else(|| Error::Failed("embedded Busbar icon is truncated".into()))?;
        if let Ok(icon) = unsafe { CreateIconFromResourceEx(bytes, true, 0x0003_0000, 0, 0, LR_DEFAULTSIZE) } { return Ok(icon); }
    }
    Err(Error::Failed("could not load the Busbar icon".into()))
}

unsafe extern "system" fn first_group_icon(module: HMODULE, kind: PCWSTR, name: PCWSTR, context: isize) -> BOOL {
    let icon = load_group_icon_resource(module, kind, name);
    if let Some(icon) = icon {
        unsafe { *(context as *mut Option<windows::Win32::UI::WindowsAndMessaging::HICON>) = Some(icon); }
        BOOL(0)
    } else {
        BOOL(1)
    }
}

fn load_group_icon_resource(module: HMODULE, kind: PCWSTR, name: PCWSTR) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    let resource = unsafe { FindResourceW(Some(module), name, kind) };
    if resource.is_invalid() { return None; }
    let loaded = unsafe { LoadResource(Some(module), resource).ok()? };
    let length = unsafe { SizeofResource(Some(module), resource) } as usize;
    let pointer = unsafe { LockResource(loaded) }.cast::<u8>();
    if pointer.is_null() || length == 0 { return None; }
    let bytes = unsafe { std::slice::from_raw_parts(pointer, length) };
    load_group_icon(bytes, module.into())
}

fn load_group_icon(bytes: &[u8], instance: HINSTANCE) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, RT_ICON};
    if bytes.len() < 6 || u16::from_le_bytes(bytes[..2].try_into().ok()?) != 0 || u16::from_le_bytes(bytes[2..4].try_into().ok()?) != 1 {
        return None;
    }
    let count = u16::from_le_bytes(bytes[4..6].try_into().ok()?) as usize;
    if count == 0 { return None; }
    let entries = bytes.get(6..6usize.checked_add(count.checked_mul(14)?)?)?;
    for entry in entries.as_chunks::<14>().0 {
        let resource_id = u16::from_le_bytes(entry[12..14].try_into().ok()?);
        let resource_name = PCWSTR(resource_id as usize as *const u16);
        let resource = unsafe { FindResourceW(Some(instance.into()), resource_name, RT_ICON) };
        if resource.is_invalid() { continue; }
        let loaded = unsafe { LoadResource(Some(instance.into()), resource).ok()? };
        let length = unsafe { SizeofResource(Some(instance.into()), resource) } as usize;
        let pointer = unsafe { LockResource(loaded) }.cast::<u8>();
        if pointer.is_null() || length == 0 { continue; }
        let icon = unsafe { CreateIconFromResourceEx(std::slice::from_raw_parts(pointer, length), true, 0x0003_0000, 0, 0, LR_DEFAULTSIZE) };
        if let Ok(icon) = icon { return Some(icon); }
    }
    None
}

pub fn secret_set(server: &str, password: &str) -> Result<(), String> {
    let target = HSTRING::from(format!("Busbar:{server}"));
    let mut blob = password.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr() as *mut u16),
        CredentialBlobSize: blob.len().try_into().map_err(|_| "password is too large".to_owned())?,
        CredentialBlob: if blob.is_empty() { null_mut() } else { blob.as_mut_ptr() },
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&credential, 0).map_err(|error| error.to_string()) }
}

pub fn secret_get(server: &str) -> Option<String> {
    let target = HSTRING::from(format!("Busbar:{server}"));
    let mut credential = null_mut();
    // SAFETY: output pointer remains valid for the call and the returned allocation is released below.
    unsafe { CredReadW(&target, CRED_TYPE_GENERIC, None, &mut credential).ok()?; }
    let credential_ref = unsafe { &*credential };
    let password = if credential_ref.CredentialBlobSize == 0 {
        Some(Vec::new())
    } else if credential_ref.CredentialBlob.is_null() {
        None
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(credential_ref.CredentialBlob, credential_ref.CredentialBlobSize as usize) };
        Some(bytes.to_vec())
    };
    unsafe { CredFree(credential.cast()); }
    String::from_utf8(password?).ok()
}

pub fn secret_delete(server: &str) {
    let target = HSTRING::from(format!("Busbar:{server}"));
    unsafe { let _ = CredDeleteW(&target, CRED_TYPE_GENERIC, None); }
}

/// Asks where to save, starting in the folder WebView2 chose (Downloads). The dialog itself asks
/// before an existing file is replaced. An error, including Cancel, means nothing is saved.
///
/// # Safety
/// `args` must be a download whose deferral is still open, on the window's thread.
unsafe fn save_as(owner: HWND, args: &ICoreWebView2DownloadStartingEventArgs) -> windows::core::Result<()> {
    // SAFETY: COM is initialised on this thread; every string is copied by its callee, and
    // take_pwstr frees the ones returned to us.
    unsafe {
        let mut suggested = PWSTR::null();
        args.ResultFilePath(&mut suggested)?;
        let suggested = take_pwstr(suggested);
        let suggested = Path::new(&suggested);

        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        if let Some(name) = suggested.file_name() {
            dialog.SetFileName(&HSTRING::from(name))?;
        }
        if let Some(folder) = suggested.parent() {
            let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None)?;
            dialog.SetFolder(&folder)?;
        }
        dialog.Show(Some(owner))?;
        let chosen = take_pwstr(dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?);
        args.SetResultFilePath(&HSTRING::from(chosen))
    }
}
