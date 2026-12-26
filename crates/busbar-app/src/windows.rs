//! A Win32 window around the Microsoft Edge WebView2 runtime that Windows ships. The loader is
//! linked statically, so only the runtime has to be present.

// `Result` is named so the one in `webview2_com`'s glob does not take its place.
use std::{cell::RefCell, collections::VecDeque, mem, path::Path, ptr::null, result::Result};

use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            Console::{ATTACH_PARENT_PROCESS, AttachConsole},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{
                AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetProcessDpiAwarenessContext,
            },
            Shell::{FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, ShellExecuteW},
            WindowsAndMessaging::{
                CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
                IDC_ARROW, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNORMAL,
                SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_APP,
                WM_DESTROY, WM_DPICHANGED, WM_MOVE, WM_SETFOCUS, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            },
        },
    },
    core::{HSTRING, Interface, PCWSTR, PWSTR, w},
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
    /// Downloads waiting for their Save dialog.
    static SAVES: RefCell<VecDeque<(ICoreWebView2DownloadStartingEventArgs, ICoreWebView2Deferral)>> =
        const { RefCell::new(VecDeque::new()) };
}

/// The program has no console of its own (no window flashes from a shortcut). Started from a
/// terminal, it borrows that one so errors are still printed; redirected handles are kept.
pub fn attach_console() {
    // SAFETY: takes no pointers; failure (no parent console) leaves the process as it was.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Shows `url` and returns when the window is closed.
pub fn show(url: &str) -> Result<(), Error> {
    check_runtime()?;
    let data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| Error::Failed("LOCALAPPDATA is not set".into()))?;
    let data = HSTRING::from(Path::new(&data).join("busbar-app").as_os_str());
    // SAFETY: first COM and window calls of the process, both on this thread, which pumps messages.
    let window = unsafe {
        // Fails only when the manifest or an earlier call already chose a mode.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        create_window()?
    };
    let controller = create_controller(window, data)?;
    // SAFETY: the controller and its view are live COM objects used on their own thread; the
    // handlers own their captures, and the strings outlive the calls.
    unsafe {
        let view = controller.CoreWebView2()?;
        let mut token = 0;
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
        controller.SetIsVisible(true)?;
        CONTROLLER.set(Some(controller.clone()));
        fit(window);
        view.Navigate(&HSTRING::from(url))?;
        let _ = ShowWindow(window, SW_SHOWNORMAL);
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
unsafe fn create_window() -> windows::core::Result<HWND> {
    // SAFETY: the class name and procedure are static, and the rectangles are locals.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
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
    match message {
        WM_SIZE => fit(window),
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
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        // SAFETY: forwards the message exactly as received.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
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
