//! An NSWindow around WKWebView, both part of macOS.

use block2::DynBlock;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSBackingStoreType, NSEventModifierFlags, NSMenu, NSMenuItem, NSModalResponseOK, NSOpenPanel, NSSavePanel,
    NSTextField, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSFileManager, NSHTTPURLResponse, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSearchPathDirectory,
    NSSearchPathDomainMask, NSSize, NSString, NSURL, NSURLRequest, NSURLResponse, ns_string,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKFrameInfo, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKOpenPanelParameters, WKUIDelegate,
    WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};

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
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the signature matches the protocol's.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_with_the_window(&self, _app: &NSApplication) -> bool {
            true
        }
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

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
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

/// Shows `url`. Closing the window or quitting ends the process with status 0 from inside AppKit.
pub fn show(url: &str) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("the window must be opened on the main thread")?;
    let url = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(|| format!("not a valid url: {url}"))?;

    let app = NSApplication::sharedApplication(mtm);
    // An unbundled program gets no Dock icon or menu bar without this.
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&menu_bar(mtm)));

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
        // The default configuration uses the persistent data store.
        let configuration = WKWebViewConfiguration::new(mtm);
        // The dashboard opens provider logins after a request, when the click no longer counts.
        configuration.preferences().setJavaScriptCanOpenWindowsAutomatically(true);
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &configuration);
        view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        view.loadRequest(&NSURLRequest::requestWithURL(&url));
        (window, view)
    };
    window.setTitle(ns_string!("Busbar"));
    window.setContentView(Some(&view));
    window.center();
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    // `activate` needs macOS 14.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
    Ok(())
}
