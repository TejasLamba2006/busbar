//! An NSWindow around WKWebView, both part of macOS.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
};

use block2::DynBlock;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, ProtocolObject, Sel},
    sel,
    DefinedClass,
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationOptions,
    NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType,
    NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSModalResponseOK, NSOpenPanel, NSRunningApplication,
    NSStatusBar, NSStatusItem, NSSavePanel, NSTextField, NSWindow, NSWindowDelegate,
    NSWindowStyleMask, NSWorkspace, NSControlStateValueOn,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSFileManager, NSHTTPURLResponse, NSObject, NSObjectProtocol, NSNumber,
    NSPoint, NSProcessInfo, NSRect, NSSearchPathDirectory, NSSearchPathDomainMask, NSSize, NSString, NSURL,
    NSURLRequest,
    NSURLResponse, ns_string,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKFrameInfo, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy,
    WKOpenPanelParameters, WKScriptMessage, WKScriptMessageHandler, WKUIDelegate, WKUserContentController,
    WKUserScript, WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};
use crate::app::{App, CloseAction, Command, Effect, MenuItem as AppMenuItem, Page};

/// The property list an app bundle would carry, embedded because the binary has no bundle. The
/// identifier names the folder under `~/Library/WebKit` that keeps the login; the transport
/// setting lets a remote gateway be opened over plain http, as on the other systems.
const PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>ai.busbar.app</string>
<key>CFBundleName</key><string>Busbar</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsArbitraryLoadsInWebContent</key><true/></dict>
</dict></plist>
"#;

// SAFETY: a read-only byte array in the section where Mach-O loaders look for the property list;
// no code refers to it, and nothing else is placed there.
#[used]
#[unsafe(link_section = "__TEXT,__info_plist")]
static INFO_PLIST: [u8; PLIST.len()] = *PLIST.first_chunk().expect("same length");

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the signature matches the protocol's.
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, window: &NSWindow) -> bool {
            match self.ivars().app.close_action() {
                CloseAction::Tray => {
                    window.orderOut(None);
                    if let Some(text) = self.ivars().app.first_hide_notice() {
                        self.message_box(&NSString::from_str(text), false).runModal();
                    }
                    false
                }
                CloseAction::Minimize => {
                    window.miniaturize(None);
                    false
                }
                CloseAction::Quit => {
                    self.apply_effect(self.ivars().app.handle(Command::Quit));
                    false
                }
            }
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            self.rebuild_status_menu(menu);
        }
    }

    // SAFETY: script messages arrive on the main thread; frame/body are valid for callback duration.
    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn receive_message(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: WebKit passes live message objects.
            let frame = unsafe { message.frameInfo() };
            if !unsafe { frame.isMainFrame() } { return; }
            let body = unsafe { message.body() };
            let Some(json) = body.downcast_ref::<NSString>() else { return; };
            let url = self.ivars().view.borrow().as_ref().and_then(|view| unsafe { view.URL() })
                .and_then(|url| url.absoluteString()).map_or_else(String::new, |value| value.to_string());
            if !self.ivars().app.accepts_message_source(&url) { return; }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&json.to_string()) else { return; };
            if value.get("type").and_then(serde_json::Value::as_str) == Some("login-result")
                || self.ivars().html_shown.get()
            {
                self.apply_effect(self.ivars().app.on_message(&json.to_string()));
            }
        }
    }

    // SAFETY: the signatures match the application delegate protocol.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn keep_running_after_last_window(&self, _app: &NSApplication) -> bool { false }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, visible: bool) -> bool {
            if !visible { self.open_window(); }
            true
        }
    }

    impl Delegate {
        #[unsafe(method(menuCommand:))]
        fn menu_command(&self, item: &NSMenuItem) {
            let index = item.tag();
            if index < 0 { return; }
            let Some(command) = self.ivars().commands.borrow().get(index as usize).copied() else { return; };
            self.apply_effect(self.ivars().app.handle(command));
        }

        #[unsafe(method(openFromStatus:))]
        fn open_from_status(&self, _sender: &AnyObject) { self.open_window(); }
    }

    // SAFETY: the signatures match the protocol's, and every completion handler is called once.
    unsafe impl WKUIDelegate for Delegate {
        /// A link or popup that wants a window of its own goes to the user's browser. Provider
        /// logins need that: Google refuses embedded engines.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(
            &self,
            _view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            // SAFETY: WebKit passes a live action.
            let url = unsafe { action.request() }.URL();
            if let Some(url) = url
                && url.absoluteString().is_some_and(|text| crate::is_web_url(&text.to_string()))
            {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            None
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, _view: &WKWebView, message: &NSString, _frame: &WKFrameInfo, done: &DynBlock<dyn Fn()>) {
            self.message_box(message, false).runModal();
            done.call(());
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, _view: &WKWebView, message: &NSString, _frame: &WKFrameInfo, done: &DynBlock<dyn Fn(Bool)>) {
            let answer = self.message_box(message, true).runModal() == NSAlertFirstButtonReturn;
            done.call((Bool::new(answer),));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(
            &self,
            _view: &WKWebView,
            prompt: &NSString,
            default: Option<&NSString>,
            _frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let alert = self.message_box(prompt, true);
            let field = NSTextField::textFieldWithString(default.unwrap_or(ns_string!("")), self.mtm());
            field.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 24.0)));
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            if alert.runModal() == NSAlertFirstButtonReturn {
                let text = field.stringValue();
                done.call((Retained::as_ptr(&text).cast_mut(),));
            } else {
                done.call((std::ptr::null_mut(),));
            }
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_file(
            &self,
            _view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            // SAFETY: WebKit passes live parameters.
            unsafe {
                panel.setCanChooseDirectories(parameters.allowsDirectories());
                panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
            }
            if panel.runModal() == NSModalResponseOK {
                let urls = panel.URLs();
                done.call((Retained::as_ptr(&urls).cast_mut(),));
            } else {
                done.call((std::ptr::null_mut(),));
            }
        }
    }

    // SAFETY: the signatures match the protocol's, and every decision handler is called once.
    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn action_policy(
            &self,
            _view: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // A link with a `download` attribute, blob: URLs included.
            // SAFETY: WebKit passes a live action.
            let download = unsafe { action.shouldPerformDownload() };
            decide.call((if download { WKNavigationActionPolicy::Download } else { WKNavigationActionPolicy::Allow },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn response_policy(
            &self,
            _view: &WKWebView,
            navigation: &WKNavigationResponse,
            decide: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            // SAFETY: WebKit passes a live response.
            let (shown, response) = unsafe { (navigation.canShowMIMEType(), navigation.response()) };
            let attachment = response
                .downcast_ref::<NSHTTPURLResponse>()
                .and_then(|http| http.valueForHTTPHeaderField(ns_string!("Content-Disposition")))
                .is_some_and(|value| value.to_string().trim_start().starts_with("attachment"));
            let policy = if shown && !attachment {
                WKNavigationResponsePolicy::Allow
            } else {
                WKNavigationResponsePolicy::Download
            };
            decide.call((policy,));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn action_download(&self, _view: &WKWebView, _action: &WKNavigationAction, download: &WKDownload) {
            self.adopt(download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn response_download(&self, _view: &WKWebView, _response: &WKNavigationResponse, download: &WKDownload) {
            self.adopt(download);
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        unsafe fn did_start_navigation(&self, _view: &WKWebView, _navigation: Option<&WKNavigation>) {
            if !self.ivars().loading_html.get() { self.ivars().html_shown.set(false); }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn did_fail_provisional_navigation(
            &self,
            view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &objc2_foundation::NSError,
        ) {
            self.handle_load_failure(view, error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn did_fail_navigation(
            &self,
            view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &objc2_foundation::NSError,
        ) {
            self.handle_load_failure(view, error);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        unsafe fn did_finish_navigation(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            // SAFETY: WebKit invokes this callback with the navigated view alive.
            let Some(url) = (unsafe { view.URL() }) else { return; };
            let was_connect_page = self.ivars().loading_html.replace(false);
            self.ivars().html_shown.set(was_connect_page);
            if let Some(script) = self.ivars().app.on_loaded(&url.absoluteString().map_or_else(String::new, |s| s.to_string())) {
                // SAFETY: evaluate JavaScript in the just-loaded page with an empty completion handler.
                unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(&script), None) };
            }
        }
    }

    // SAFETY: the signature matches the protocol's, and the handler is called once.
    unsafe impl WKDownloadDelegate for Delegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn save_as(
            &self,
            _download: &WKDownload,
            _response: &NSURLResponse,
            name: &NSString,
            done: &DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            match ask_destination(name, self.mtm()) {
                Some(url) => done.call((Retained::as_ptr(&url).cast_mut(),)),
                // A null destination cancels the download.
                None => done.call((std::ptr::null_mut(),)),
            }
        }
    }
);

struct Ivars {
    app: &'static App,
    window: RefCell<Option<Retained<NSWindow>>>,
    view: RefCell<Option<Retained<WKWebView>>>,
    status_item: RefCell<Option<Retained<NSStatusItem>>>,
    status_menu: RefCell<Option<Retained<NSMenu>>>,
    commands: RefCell<Vec<Command>>,
    html_shown: Cell<bool>,
    loading_html: Cell<bool>,
}

impl Delegate {
    fn new(mtm: MainThreadMarker, app: &'static App) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            app,
            window: RefCell::new(None),
            view: RefCell::new(None),
            status_item: RefCell::new(None),
            status_menu: RefCell::new(None),
            commands: RefCell::new(Vec::new()),
            html_shown: Cell::new(false),
            loading_html: Cell::new(false),
        });
        // SAFETY: NSObject's init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn message_box(&self, message: &NSString, cancel: bool) -> Retained<NSAlert> {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("Busbar"));
        alert.setInformativeText(message);
        alert.addButtonWithTitle(ns_string!("OK"));
        if cancel {
            alert.addButtonWithTitle(ns_string!("Cancel"));
        }
        alert
    }

    fn adopt(&self, download: &WKDownload) {
        // SAFETY: the delegate lives as long as the application, and the download holds it weakly.
        unsafe { download.setDelegate(Some(ProtocolObject::from_ref(self))) };
    }

    fn handle_load_failure(&self, view: &WKWebView, error: &objc2_foundation::NSError) {
        // SAFETY: WebKit invokes this callback with the navigated view alive.
        let url = (unsafe { view.URL() })
            .and_then(|url| url.absoluteString())
            .map_or_else(String::new, |value| value.to_string());
        self.ivars().html_shown.set(false);
        self.ivars().loading_html.set(false);
        self.apply_effect(self.ivars().app.on_load_failed(&url, &error.localizedDescription().to_string()));
    }
}

/// Asks where to save, starting in Downloads. WebKit refuses to write over a file, so one the user
/// agreed to replace in the dialog goes to the Trash first and can still be got back.
fn ask_destination(name: &NSString, mtm: MainThreadMarker) -> Option<Retained<NSURL>> {
    let files = NSFileManager::defaultManager();
    let panel = NSSavePanel::savePanel(mtm);
    let downloads = files
        .URLsForDirectory_inDomains(NSSearchPathDirectory::DownloadsDirectory, NSSearchPathDomainMask::UserDomainMask)
        .firstObject();
    panel.setDirectoryURL(downloads.as_deref());
    panel.setNameFieldStringValue(name);
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let url = panel.URL()?;
    let exists = url.path().is_some_and(|path| files.fileExistsAtPath(&path));
    if exists && let Err(error) = files.trashItemAtURL_resultingItemURL_error(&url, None) {
        eprintln!("busbar-app: not saved, the old file cannot be moved to the Trash: {error}");
        return None;
    }
    Some(url)
}

/// Without an Edit menu macOS delivers no copy or paste shortcut to the page.
fn menu_bar(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let submenu = |title: &str, items: &[(&str, Sel, &str)]| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for &(label, action, key) in items {
            // SAFETY: standard responder-chain actions, sent to whatever has the focus.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(label),
                    Some(action),
                    &NSString::from_str(key),
                )
            };
            // An upper-case key already implies Shift.
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
            menu.addItem(&item);
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    };
    submenu("Busbar", &[("Quit Busbar", sel!(terminate:), "q")]);
    submenu("File", &[("Close Window", sel!(performClose:), "w")]);
    submenu(
        "Edit",
        &[
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
        ],
    );
    bar
}

/// Shows the dashboard in a native window and keeps the process alive while hidden in the tray.
pub fn show(app_core: &'static App) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("the window must be opened on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm, app_core);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&menu_bar(mtm)));

    let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);
    let status_button = status_item.button(mtm).ok_or("status item has no button")?;
    status_button.setTitle(ns_string!("Busbar"));
    status_button.setToolTip(Some(ns_string!("Busbar")));
    // SAFETY: the target is the retained application delegate and selector is defined below.
    unsafe {
        status_button.setTarget(Some(&*delegate as &AnyObject));
        status_button.setAction(Some(sel!(openFromStatus:)));
    }
    let status_menu = NSMenu::new(mtm);
    status_menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    status_item.setMenu(Some(&status_menu));
    *delegate.ivars().status_item.borrow_mut() = Some(status_item);
    *delegate.ivars().status_menu.borrow_mut() = Some(status_menu);

    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1280.0, 860.0));
    // SAFETY: plain initialisers on the main thread; the window is kept alive by `window`, so it
    // must not release itself on close.
    let (window, view) = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        let configuration = WKWebViewConfiguration::new(mtm);
        // The dashboard opens provider logins after a request, when the click no longer counts.
        configuration.preferences().setJavaScriptCanOpenWindowsAutomatically(true);
        let content = WKUserContentController::new(mtm);
        // SAFETY: the delegate is retained for the application lifetime.
        content.addScriptMessageHandler_name(ProtocolObject::from_ref(&*delegate), ns_string!("busbar"));
        let bridge = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            WKUserScript::alloc(mtm),
            &NSString::from_str("window.busbarLoginResult = result => window.webkit.messageHandlers.busbar.postMessage(JSON.stringify({type:'login-result',...result}));"),
            WKUserScriptInjectionTime::AtDocumentStart,
            true,
        );
        content.addUserScript(&bridge);
        configuration.setUserContentController(&content);
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &configuration);
        view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        *delegate.ivars().window.borrow_mut() = Some(window.clone());
        *delegate.ivars().view.borrow_mut() = Some(view.clone());
        delegate.load_page(view.as_ref(), app_core.start_page());
        (window, view)
    };
    window.setTitle(ns_string!("Busbar"));
    window.setContentView(Some(&view));
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    window.center();
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    // `activate` needs macOS 14.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
    Ok(())
}

impl Delegate {
    fn apply_effect(&self, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Open => self.open_window(),
            Effect::Load(page) => {
                if let Some(view) = self.ivars().view.borrow().as_ref() { self.load_page(view, page); }
                self.open_window();
            }
            Effect::Quit => NSApplication::sharedApplication(self.mtm()).terminate(None),
        }
    }

    fn open_window(&self) {
        if let Some(window) = self.ivars().window.borrow().as_ref() {
            if window.isMiniaturized() { window.deminiaturize(None); }
            window.makeKeyAndOrderFront(None);
            #[allow(deprecated)]
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        }
    }

    fn load_page(&self, view: &WKWebView, page: Page) {
        match page {
            Page::Url(raw) => {
                self.ivars().loading_html.set(false);
                self.ivars().html_shown.set(false);
                let Some(url) = NSURL::URLWithString(&NSString::from_str(&raw)) else {
                    self.message_box(&NSString::from_str("Invalid server address."), false).runModal();
                    return;
                };
                unsafe { view.loadRequest(&NSURLRequest::requestWithURL(&url)); }
            }
            Page::Html(html) => {
                self.ivars().loading_html.set(true);
                self.ivars().html_shown.set(false);
                let bridge = r#"<script>window.busbarPost=function(s){window.webkit.messageHandlers.busbar.postMessage(s)};</script>"#;
                let html = if let Some(index) = html.find("</head>") {
                    let mut document = String::with_capacity(html.len() + bridge.len());
                    document.push_str(&html[..index]);
                    document.push_str(bridge);
                    document.push_str(&html[index..]);
                    document
                } else {
                    format!("{bridge}{html}")
                };
                // SAFETY: loadHTMLString retains the source before returning.
                unsafe { view.loadHTMLString_baseURL(&NSString::from_str(&html), None) };
            }
        }
    }

    fn rebuild_status_menu(&self, menu: &NSMenu) {
        menu.removeAllItems();
        let items: Vec<AppMenuItem> = self.ivars().app.menu();
        let mut commands = self.ivars().commands.borrow_mut();
        commands.clear();
        for (index, item) in items.iter().enumerate() {
            let title = NSString::from_str(item.label);
            // SAFETY: no action until target/action are assigned below.
            let native = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm()), &title, None, ns_string!(""),
                )
            };
            native.setTag(index as _);
            native.setState(if item.checked { NSControlStateValueOn } else { 0 });
            // SAFETY: the delegate is retained for the application lifetime.
            unsafe {
                native.setTarget(Some(self as &AnyObject));
                native.setAction(Some(sel!(menuCommand:)));
            }
            menu.addItem(&native);
            commands.push(item.command);
        }
    }
}

/// Raises an existing Busbar process when a second copy starts. To choose a server, the existing
/// one is asked to quit instead and this copy takes over.
pub fn activate_running(switch_server: bool) -> bool {
    let current = NSProcessInfo::processInfo().processIdentifier();
    let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!("ai.busbar.app"));
    if let Some(first) = running
        .to_vec()
        .into_iter()
        .find(|candidate| candidate.processIdentifier() != current)
    {
        if switch_server {
            first.terminate();
            return false;
        }
        return first.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    }
    false
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: *const NSString;
    static kSecAttrService: *const NSString;
    static kSecAttrAccount: *const NSString;
    static kSecValueData: *const NSString;
    static kSecReturnData: *const NSString;
    static kSecMatchLimit: *const NSString;
    static kSecMatchLimitOne: *const NSString;
    static kSecClassGenericPassword: *const NSString;
    fn SecItemAdd(attributes: *const c_void, result: *mut *mut c_void) -> i32;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *mut c_void) -> i32;
    fn SecItemUpdate(query: *const c_void, attributes: *const c_void) -> i32;
    fn SecItemDelete(query: *const c_void) -> i32;
}

fn keychain_class() -> Retained<NSString> {
    // SAFETY: Security exports a live CFString constant, toll-free bridged with NSString.
    let raw = unsafe { kSecClassGenericPassword.cast_mut() };
    unsafe { Retained::retain(raw) }.expect("Keychain class constant")
}

fn keychain_query(server: &str) -> Retained<NSDictionary<NSString, NSObject>> {
    // SAFETY: Security exports these live CFString constants, toll-free bridged with NSString.
    let keys = unsafe { [&*kSecClass, &*kSecAttrService, &*kSecAttrAccount] };
    let values: [Retained<NSObject>; 3] = [
        keychain_class().into_super(),
        NSString::from_str("ai.busbar.app").into_super(),
        NSString::from_str(server).into_super(),
    ];
    NSDictionary::from_retained_objects(&keys, &values)
}

pub fn secret_set(server: &str, password: &str) -> Result<(), String> {
    let query = keychain_query(server);
    let values: [Retained<NSObject>; 1] = [NSData::with_bytes(password.as_bytes()).into_super()];
    let value_key = unsafe { &*kSecValueData };
    let attrs = NSDictionary::from_retained_objects(&[value_key], &values);
    // SAFETY: Security consumes both Foundation dictionaries synchronously.
    let status = unsafe { SecItemUpdate(Retained::as_ptr(&query).cast(), Retained::as_ptr(&attrs).cast()) };
    if status == 0 { return Ok(()); }
    if status != -25300 { return Err(format!("Keychain error: {status}")); }

    let keys = unsafe { [&*kSecClass, &*kSecAttrService, &*kSecAttrAccount, &*kSecValueData] };
    let values: [Retained<NSObject>; 4] = [
        keychain_class().into_super(),
        NSString::from_str("ai.busbar.app").into_super(),
        NSString::from_str(server).into_super(),
        NSData::with_bytes(password.as_bytes()).into_super(),
    ];
    let attrs = NSDictionary::from_retained_objects(&keys, &values);
    // SAFETY: Security consumes a live Foundation dictionary synchronously; SecItemAdd permits null result.
    let status = unsafe { SecItemAdd(Retained::as_ptr(&attrs).cast(), ptr::null_mut()) };
    if status == 0 { Ok(()) } else { Err(format!("Keychain error: {status}")) }
}

pub fn secret_get(server: &str) -> Option<String> {
    let keys = unsafe { [&*kSecClass, &*kSecAttrService, &*kSecAttrAccount, &*kSecReturnData, &*kSecMatchLimit] };
    let values: [Retained<NSObject>; 5] = [
        keychain_class().into_super(),
        NSString::from_str("ai.busbar.app").into_super(),
        NSString::from_str(server).into_super(),
        NSNumber::new_bool(true).into_super().into_super(),
        unsafe { Retained::<NSString>::retain(kSecMatchLimitOne.cast_mut()) }?.into_super(),
    ];
    let query = NSDictionary::from_retained_objects(&keys, &values);
    let mut raw = ptr::null_mut();
    // SAFETY: Security returns a retained NSData object for kSecReturnData.
    let status = unsafe { SecItemCopyMatching(Retained::as_ptr(&query).cast(), &mut raw) };
    if status != 0 { return None; }
    let data = unsafe { Retained::<NSObject>::retain(raw.cast()) }?.downcast::<NSData>().ok()?;
    String::from_utf8(data.to_vec()).ok()
}

pub fn secret_delete(server: &str) {
    let query = keychain_query(server);
    // SAFETY: Security reads the query synchronously.
    unsafe { SecItemDelete(Retained::as_ptr(&query).cast()); }
}
