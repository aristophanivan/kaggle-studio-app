use crate::cookie_vault::{data_store_for_uuid, ProfileCookieVault};
use crate::objc_helpers::run_on_main;
use block2::RcBlock;
use kaggle_core::config::{
    expand_tilde, home_dir, load_accounts, load_enriched_accounts, studio_socket_path, AccountConfig,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameDarkAqua, NSBackingStoreType, NSModalResponseOK, NSOpenPanel, NSTextField,
    NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSError, NSNumber, NSObject, NSObjectProtocol, NSRect, NSString, NSURL, NSURLRequest,
    NSURLResponse,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKFrameInfo, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKOpenPanelParameters, WKUIDelegate, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use uuid::Uuid;

pub const SAFARI_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub current_url: String,
    pub page_title: String,
    pub is_loading: bool,
    pub estimated_progress: f64,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_web_signed_in: Option<bool>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            current_url: "https://www.kaggle.com/code".to_string(),
            page_title: "Kaggle".to_string(),
            is_loading: false,
            estimated_progress: 0.0,
            can_go_back: false,
            can_go_forward: false,
            is_web_signed_in: None,
        }
    }
}

pub trait WorkspaceObserver {
    fn on_session_updated(&self, account_path: &str);
    fn on_download_finished(&self, path: PathBuf);
    fn on_open_studio_requested(&self);
    fn on_reload_theme_requested(&self);
}

thread_local! {
    static SESSION_NOTIFY: RefCell<Option<Box<dyn Fn(&str, &str)>>> = RefCell::new(None);
    static DOWNLOAD_NOTIFY: RefCell<Option<Box<dyn Fn(PathBuf)>>> = RefCell::new(None);
    static NEW_TAB_NOTIFY: RefCell<Option<Box<dyn Fn(&str, &str)>>> = RefCell::new(None);
    static POPUP_WINDOWS: RefCell<Vec<(usize, Retained<NSWindow>, Retained<WKWebView>)>> = RefCell::new(Vec::new());
    static DOWNLOAD_DESTS: RefCell<HashMap<usize, PathBuf>> = RefCell::new(HashMap::new());
}

pub fn set_workspace_callbacks<F1, F2, F3>(on_session: F1, on_download: F2, on_open_tab: F3)
where
    F1: Fn(&str, &str) + 'static,
    F2: Fn(PathBuf) + 'static,
    F3: Fn(&str, &str) + 'static,
{
    SESSION_NOTIFY.with(|c| *c.borrow_mut() = Some(Box::new(on_session)));
    DOWNLOAD_NOTIFY.with(|c| *c.borrow_mut() = Some(Box::new(on_download)));
    NEW_TAB_NOTIFY.with(|c| *c.borrow_mut() = Some(Box::new(on_open_tab)));
}

fn notify_session_changed(account_path: &str, tab_id: &str) {
    SESSION_NOTIFY.with(|c| {
        if let Some(cb) = c.borrow().as_ref() {
            cb(account_path, tab_id);
        }
    });
}

fn notify_new_tab(account_path: &str, url: &str) {
    NEW_TAB_NOTIFY.with(|c| {
        if let Some(cb) = c.borrow().as_ref() {
            cb(account_path, url);
        }
    });
}

fn notify_download_done(path: PathBuf) {
    DOWNLOAD_NOTIFY.with(|c| {
        if let Some(cb) = c.borrow().as_ref() {
            cb(path);
        }
    });
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSSessionDelegate"]
    #[ivars = RefCell<DelegateState>]
    struct SessionDelegate;

    unsafe impl NSObjectProtocol for SessionDelegate {}

    unsafe impl WKNavigationDelegate for SessionDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::Block<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let should_dl = unsafe { navigation_action.shouldPerformDownload() };
            decision_handler.call((if should_dl {
                WKNavigationActionPolicy::Download
            } else {
                WKNavigationActionPolicy::Allow
            },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _web_view: &WKWebView,
            navigation_response: &WKNavigationResponse,
            decision_handler: &block2::Block<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let can_show = unsafe { navigation_response.canShowMIMEType() };
            decision_handler.call((if !can_show {
                WKNavigationResponsePolicy::Download
            } else {
                WKNavigationResponsePolicy::Allow
            },));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn nav_action_download(
            &self,
            _web_view: &WKWebView,
            _navigation_action: &WKNavigationAction,
            download: &WKDownload,
        ) {
            let proto: &ProtocolObject<dyn WKDownloadDelegate> = ProtocolObject::from_ref(self);
            unsafe { download.setDelegate(Some(proto)) };
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn nav_resp_download(
            &self,
            _web_view: &WKWebView,
            _navigation_response: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            let proto: &ProtocolObject<dyn WKDownloadDelegate> = ProtocolObject::from_ref(self);
            unsafe { download.setDelegate(Some(proto)) };
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, web_view: &WKWebView, _nav: Option<&WKNavigation>) {
            self.sync_props(web_view, true);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, web_view: &WKWebView, _nav: Option<&WKNavigation>) {
            self.sync_props(web_view, true);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, web_view: &WKWebView, _nav: Option<&WKNavigation>) {
            self.sync_props(web_view, false);
            self.refresh_login_state(web_view);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, web_view: &WKWebView, _nav: Option<&WKNavigation>, _err: &NSError) {
            self.sync_props(web_view, false);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_prov(&self, web_view: &WKWebView, _nav: Option<&WKNavigation>, _err: &NSError) {
            self.sync_props(web_view, false);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn web_content_process_did_terminate(&self, web_view: &WKWebView) {
            // macOS can terminate idle WKWebView content processes after sleep; reload automatically.
            let url_opt = unsafe { web_view.URL() };
            if url_opt.is_some() {
                unsafe {
                    let _ = web_view.reload();
                }
            } else if let Some(url) = NSURL::URLWithString(&NSString::from_str("https://www.kaggle.com/code")) {
                let req = NSURLRequest::requestWithURL(&url);
                unsafe {
                    let _ = web_view.loadRequest(&req);
                }
            }
        }
    }

    unsafe impl WKUIDelegate for SessionDelegate {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            let req = unsafe { navigation_action.request() };
            let url_str = unsafe { req.URL() }
                .and_then(|u| unsafe { u.absoluteString() })
                .map(|s| s.to_string())
                .unwrap_or_default();
            let lower = url_str.to_lowercase();
            let is_auth_or_blank = lower.is_empty()
                || lower.contains("accounts.google.")
                || lower.contains("github.com/login")
                || lower.contains("oauth")
                || lower.contains("/account/");

            if is_auth_or_blank {
                let mtm = MainThreadMarker::from(self);
                let popup_wv = unsafe {
                    WKWebView::initWithFrame_configuration(
                        mtm.alloc(),
                        NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(520.0, 660.0)),
                        configuration,
                    )
                };
                let ua = NSString::from_str(SAFARI_UA);
                unsafe {
                    popup_wv.setCustomUserAgent(Some(&ua));
                    popup_wv.setUIDelegate(Some(ProtocolObject::from_ref(self)));
                    popup_wv.setNavigationDelegate(Some(ProtocolObject::from_ref(self)));
                }
                let style = NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable;
                let win = unsafe {
                    NSWindow::initWithContentRect_styleMask_backing_defer(
                        mtm.alloc(),
                        NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(520.0, 660.0)),
                        style,
                        NSBackingStoreType::Buffered,
                        false,
                    )
                };
                let label = self.ivars().borrow().label.clone();
                let title = NSString::from_str(&format!("Sign In — {label}"));
                win.setTitle(&title);
                if let Some(app) = unsafe { NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua) } {
                    win.setAppearance(Some(&app));
                }
                win.setContentView(Some(&popup_wv));
                win.center();
                unsafe { win.setReleasedWhenClosed(false) };
                win.makeKeyAndOrderFront(None);
                let wv_ptr = (&*popup_wv) as *const WKWebView as usize;
                let ret_ptr = Retained::as_ptr(&popup_wv) as *mut WKWebView;
                POPUP_WINDOWS.with(|list| list.borrow_mut().push((wv_ptr, win, popup_wv)));
                return ret_ptr;
            }

            if !url_str.is_empty() {
                let acct_path = self.ivars().borrow().account_path.clone();
                let u = url_str.clone();
                run_on_main(move || {
                    notify_new_tab(&acct_path, &u);
                });
            }
            std::ptr::null_mut()
        }

        #[unsafe(method(webViewDidClose:))]
        fn web_view_did_close(&self, web_view: &WKWebView) {
            let ptr = web_view as *const WKWebView as usize;
            POPUP_WINDOWS.with(|list| {
                let mut l = list.borrow_mut();
                if let Some(pos) = l.iter().position(|(p, _, _)| *p == ptr) {
                    let (_, win, _) = l.remove(pos);
                    win.close();
                }
            });
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn run_open_panel(
            &self,
            _web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            completion_handler: &block2::Block<dyn Fn(*const NSArray<NSURL>)>,
        ) {
            let mtm = MainThreadMarker::from(self);
            let panel = NSOpenPanel::openPanel(mtm);
            unsafe {
                panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
                panel.setCanChooseDirectories(parameters.allowsDirectories());
                panel.setCanChooseFiles(true);
            }
            let resp = panel.runModal();
            if resp == NSModalResponseOK {
                let urls = panel.URLs();
                completion_handler.call((Retained::as_ptr(&urls),));
            } else {
                completion_handler.call((std::ptr::null(),));
            }
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn js_alert(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            _frame: &WKFrameInfo,
            completion_handler: &block2::Block<dyn Fn()>,
        ) {
            let mtm = MainThreadMarker::from(self);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str("Kaggle"));
            alert.setInformativeText(message);
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.runModal();
            completion_handler.call(());
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn js_confirm(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            _frame: &WKFrameInfo,
            completion_handler: &block2::Block<dyn Fn(Bool)>,
        ) {
            let mtm = MainThreadMarker::from(self);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str("Kaggle"));
            alert.setInformativeText(message);
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.addButtonWithTitle(&NSString::from_str("Cancel"));
            let ok = alert.runModal() == NSAlertFirstButtonReturn;
            completion_handler.call((Bool::new(ok),));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn js_prompt(
            &self,
            _web_view: &WKWebView,
            prompt: &NSString,
            default_text: Option<&NSString>,
            _frame: &WKFrameInfo,
            completion_handler: &block2::Block<dyn Fn(*const NSString)>,
        ) {
            let mtm = MainThreadMarker::from(self);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(prompt);
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.addButtonWithTitle(&NSString::from_str("Cancel"));
            let input = NSTextField::initWithFrame(
                mtm.alloc(),
                NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(280.0, 24.0)),
            );
            if let Some(dt) = default_text {
                input.setStringValue(dt);
            }
            alert.setAccessoryView(Some(&input));
            if alert.runModal() == NSAlertFirstButtonReturn {
                let s = input.stringValue();
                completion_handler.call((Retained::as_ptr(&s),));
            } else {
                completion_handler.call((std::ptr::null(),));
            }
        }
    }

    unsafe impl WKDownloadDelegate for SessionDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn decide_download_dest(
            &self,
            download: &WKDownload,
            _response: &NSURLResponse,
            suggested_filename: &NSString,
            completion_handler: &block2::Block<dyn Fn(*const NSURL)>,
        ) {
            let dl_dir = home_dir().join("Downloads");
            let name = suggested_filename.to_string();
            let mut dest = dl_dir.join(&name);
            let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("file").to_string();
            let ext = dest.extension().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let mut n = 1;
            while dest.exists() {
                let candidate = if ext.is_empty() {
                    format!("{stem}-{n}")
                } else {
                    format!("{stem}-{n}.{ext}")
                };
                dest = dl_dir.join(candidate);
                n += 1;
            }
            let key = download as *const WKDownload as usize;
            DOWNLOAD_DESTS.with(|m| m.borrow_mut().insert(key, dest.clone()));
            let ns_url = NSURL::fileURLWithPath(&NSString::from_str(&dest.to_string_lossy()));
            completion_handler.call((Retained::as_ptr(&ns_url),));
        }

        #[unsafe(method(downloadDidFinish:))]
        fn download_did_finish(&self, download: &WKDownload) {
            let key = download as *const WKDownload as usize;
            if let Some(dest) = DOWNLOAD_DESTS.with(|m| m.borrow_mut().remove(&key)) {
                notify_download_done(dest);
            }
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn download_failed(&self, download: &WKDownload, _err: &NSError, _data: Option<&objc2_foundation::NSData>) {
            let key = download as *const WKDownload as usize;
            DOWNLOAD_DESTS.with(|m| m.borrow_mut().remove(&key));
        }
    }

    impl SessionDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Retained<Self> {
            let this = this.set_ivars(RefCell::new(DelegateState::default()));
            unsafe { msg_send![super(this), init] }
        }
    }
);

#[derive(Default)]
struct DelegateState {
    account_path: String,
    tab_id: String,
    label: String,
    snapshot: SessionSnapshot,
}

impl SessionDelegate {
    fn new(mtm: MainThreadMarker, account: &AccountConfig, tab_id: &str) -> Retained<Self> {
        let state = DelegateState {
            account_path: account.path.clone(),
            tab_id: tab_id.to_string(),
            label: account.label.clone(),
            snapshot: SessionSnapshot::default(),
        };
        let obj: Retained<Self> = unsafe { msg_send![mtm.alloc::<Self>(), init] };
        *obj.ivars().borrow_mut() = state;
        obj
    }

    fn sync_props(&self, web_view: &WKWebView, loading_hint: bool) {
        let url_str = unsafe { web_view.URL() }
            .and_then(|u| unsafe { u.absoluteString() })
            .map(|s| s.to_string())
            .unwrap_or_else(|| "https://www.kaggle.com/code".to_string());
        let title_str = unsafe { web_view.title() }
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Kaggle".to_string());
        let is_loading = unsafe { web_view.isLoading() } || loading_hint;
        let progress = unsafe { web_view.estimatedProgress() };
        let can_back = unsafe { web_view.canGoBack() };
        let can_fwd = unsafe { web_view.canGoForward() };

        let (account_path, tab_id) = {
            let mut st = self.ivars().borrow_mut();
            st.snapshot.current_url = url_str;
            st.snapshot.page_title = title_str;
            st.snapshot.is_loading = is_loading;
            st.snapshot.estimated_progress = progress;
            st.snapshot.can_go_back = can_back;
            st.snapshot.can_go_forward = can_fwd;
            (st.account_path.clone(), st.tab_id.clone())
        };
        notify_session_changed(&account_path, &tab_id);
    }

    fn refresh_login_state(&self, web_view: &WKWebView) {
        let url_opt = unsafe { web_view.URL() };
        let host = url_opt
            .as_ref()
            .and_then(|u| unsafe { u.host() })
            .map(|h| h.to_string().to_lowercase())
            .unwrap_or_default();
        if !host.contains("kaggle.com") {
            return;
        }
        let store = unsafe { web_view.configuration().websiteDataStore().httpCookieStore() };
        let wv_retained = web_view.retain();
        let account_path = self.ivars().borrow().account_path.clone();
        let delegate_retained = self.retain();

        let block = RcBlock::new(move |cookies: NonNull<NSArray<objc2_foundation::NSHTTPCookie>>| {
            let arr = unsafe { cookies.as_ref() };
            let mut has_auth = false;
            for i in 0..arr.count() {
                let c = arr.objectAtIndex(i);
                let name = unsafe { c.name() }.to_string();
                if name == "__Host-KAGGLEID" {
                    has_auth = true;
                    break;
                }
            }
            let wv_raw = Retained::into_raw(wv_retained.clone()) as usize;
            let del_raw = Retained::into_raw(delegate_retained.clone()) as usize;
            let path_clone = account_path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(450));
                run_on_main(move || {
                    let wv_clone = unsafe { Retained::from_raw(wv_raw as *mut WKWebView) }.unwrap();
                    let del_clone = unsafe { Retained::from_raw(del_raw as *mut SessionDelegate) }.unwrap();
                    let js = NSString::from_str(
                        r#"(() => {
                            if (location.pathname.includes('/account/login')) return false;
                            if (document.querySelector('a[href*="/account/login"]')) return false;
                            const btn = Array.from(document.querySelectorAll('button, [role="button"]'))
                              .find(el => { const t = (el.innerText || '').trim(); return t === 'Sign In' || t === 'Login'; });
                            if (btn) return false;
                            return true;
                        })()"#,
                    );
                    let js_block = RcBlock::new(move |res: *mut AnyObject, _err: *mut NSError| {
                        let dom_signed_in = if !res.is_null() {
                            let responds: Bool = unsafe { msg_send![res, respondsToSelector: sel!(boolValue)] };
                            if responds.as_bool() {
                                let val: Bool = unsafe { msg_send![res, boolValue] };
                                val.as_bool()
                            } else {
                                has_auth
                            }
                        } else {
                            has_auth
                        };
                        let final_state = if has_auth { dom_signed_in } else { false };
                        let mut changed = false;
                        {
                            let mut st = del_clone.ivars().borrow_mut();
                            if st.snapshot.is_web_signed_in != Some(final_state) {
                                st.snapshot.is_web_signed_in = Some(final_state);
                                changed = true;
                            }
                        }
                        if changed {
                            let tab_id = del_clone.ivars().borrow().tab_id.clone();
                            notify_session_changed(&path_clone, &tab_id);
                        }
                    });
                    unsafe {
                        wv_clone.evaluateJavaScript_completionHandler(&js, Some(&js_block));
                    }
                });
            });
        });
        unsafe {
            store.getAllCookies(&block);
        }
    }
}

#[derive(Clone)]
pub struct AccountWebSession {
    pub account: AccountConfig,
    pub tab_id: String,
    pub web_view: Retained<WKWebView>,
    delegate: Retained<SessionDelegate>,
    has_loaded: bool,
}

impl AccountWebSession {
    pub fn new(mtm: MainThreadMarker, account: AccountConfig, tab_id: String) -> Self {
        let uuid = account.profile_uuid();
        ProfileCookieVault::ensure(mtm, uuid);

        let cfg = unsafe { WKWebViewConfiguration::new(mtm) };
        let store = data_store_for_uuid(mtm, uuid);
        unsafe {
            cfg.setWebsiteDataStore(&store);
            cfg.preferences().setJavaScriptCanOpenWindowsAutomatically(true);
            cfg.preferences().setElementFullscreenEnabled(true);
            cfg.defaultWebpagePreferences().setAllowsContentJavaScript(true);
        }

        let wv = unsafe {
            WKWebView::initWithFrame_configuration(
                mtm.alloc(),
                NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(800.0, 600.0)),
                &cfg,
            )
        };
        let no_num = NSNumber::new_bool(false);
        unsafe {
            wv.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
            wv.setAllowsBackForwardNavigationGestures(true);
            let _: () = msg_send![&*wv, setValue: &*no_num, forKey: &*NSString::from_str("drawsBackground")];
        }
        let delegate = SessionDelegate::new(mtm, &account, &tab_id);
        unsafe {
            wv.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            wv.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        }

        Self {
            account,
            tab_id,
            web_view: wv,
            delegate,
            has_loaded: false,
        }
    }

    pub fn teardown(&self) {
        unsafe {
            self.web_view.stopLoading();
            self.web_view.setNavigationDelegate(None);
            self.web_view.setUIDelegate(None);
        }
        self.web_view.removeFromSuperview();
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.delegate.ivars().borrow().snapshot.clone()
    }

    pub fn ensure_initial_load(&mut self, mtm: MainThreadMarker) {
        let cur_url = unsafe { self.web_view.URL() }
            .and_then(|u| unsafe { u.absoluteString() })
            .map(|s| s.to_string())
            .unwrap_or_default();
        let is_loading = unsafe { self.web_view.isLoading() };
        if self.has_loaded && (is_loading || (!cur_url.is_empty() && cur_url != "about:blank")) {
            return;
        }
        self.load_url(mtm, "https://www.kaggle.com/code");
    }

    pub fn load_url(&mut self, mtm: MainThreadMarker, url_str: &str) {
        self.has_loaded = true;
        let uuid = self.account.profile_uuid();
        let wv = self.web_view.clone();
        let url_owned = url_str.to_string();
        ProfileCookieVault::restore_if_needed(mtm, uuid, move || {
            let ns = NSString::from_str(&url_owned);
            if let Some(url) = NSURL::URLWithString(&ns) {
                let req = NSURLRequest::requestWithURL(&url);
                unsafe {
                    let _ = wv.loadRequest(&req);
                }
            }
        });
    }

    pub fn reload_or_stop(&self) {
        if self.snapshot().is_loading {
            unsafe { self.web_view.stopLoading() };
        } else {
            unsafe {
                let _ = self.web_view.reload();
            }
        }
    }

    pub fn go_back(&self) {
        unsafe {
            let _ = self.web_view.goBack();
        }
    }

    pub fn go_forward(&self) {
        unsafe {
            let _ = self.web_view.goForward();
        }
    }

    pub fn reset_cookies(&mut self, mtm: MainThreadMarker) {
        let uuid = self.account.profile_uuid();
        ProfileCookieVault::clear_backup(uuid);
        let store = unsafe { self.web_view.configuration().websiteDataStore() };
        let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
        let since = objc2_foundation::NSDate::distantPast();
        let wv = self.web_view.clone();
        let block = RcBlock::new(move || {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str("https://www.kaggle.com/account/login")) {
                let req = NSURLRequest::requestWithURL(&url);
                unsafe {
                    let _ = wv.loadRequest(&req);
                }
            }
        });
        unsafe {
            store.removeDataOfTypes_modifiedSince_completionHandler(&types, &since, &block);
        }
        let _ = mtm;
    }
}

// ============================================================================
// Headless Offscreen WebKit Automation Daemon (studio.sock)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutomationRequest {
    action: String,
    account: Option<String>,
    url: Option<String>,
    #[serde(rename = "ref")]
    kernel_ref: Option<String>,
    target: Option<String>,
    role: Option<String>,
    dry_run: Option<bool>,
    kernel_id: Option<i64>,
    session_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct AutomationResponse {
    ok: bool,
    message: Option<String>,
    data: Option<HashMap<String, String>>,
    list: Option<Vec<String>>,
}

impl AutomationResponse {
    fn ok(msg: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: Some(msg.into()),
            data: None,
            list: None,
        }
    }
    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(msg.into()),
            data: None,
            list: None,
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSOffscreenNavDelegate"]
    #[ivars = RefCell<Option<oneshot::Sender<Result<(), String>>>>]
    struct OffscreenNavDelegate;

    unsafe impl NSObjectProtocol for OffscreenNavDelegate {}

    impl OffscreenNavDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Retained<Self> {
            let this = this.set_ivars(RefCell::new(None));
            unsafe { msg_send![super(this), init] }
        }
    }

    unsafe impl WKNavigationDelegate for OffscreenNavDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _wv: &WKWebView, _nav: Option<&WKNavigation>) {
            if let Some(tx) = self.ivars().borrow_mut().take() {
                let _ = tx.send(Ok(()));
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _wv: &WKWebView, _nav: Option<&WKNavigation>, err: &NSError) {
            if err.code() == -999 {
                return;
            }
            if let Some(tx) = self.ivars().borrow_mut().take() {
                let _ = tx.send(Err(err.localizedDescription().to_string()));
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_prov(&self, _wv: &WKWebView, _nav: Option<&WKNavigation>, err: &NSError) {
            if err.code() == -999 {
                return;
            }
            if let Some(tx) = self.ivars().borrow_mut().take() {
                let _ = tx.send(Err(err.localizedDescription().to_string()));
            }
        }
    }
);

struct OffscreenLoader {
    web_view: Retained<WKWebView>,
    delegate: Retained<OffscreenNavDelegate>,
    last_used: std::time::Instant,
}

thread_local! {
    static OFFSCREEN_HOST: RefCell<Option<Retained<NSWindow>>> = RefCell::new(None);
    static OFFSCREEN_LOADERS: RefCell<HashMap<String, OffscreenLoader>> = RefCell::new(HashMap::new());
}

pub fn reap_idle_offscreen_loaders(max_idle_secs: u64) {
    let cutoff = std::time::Duration::from_secs(max_idle_secs);
    let now = std::time::Instant::now();
    let is_empty = OFFSCREEN_LOADERS.with(|map| {
        let mut m = map.borrow_mut();
        let stale: Vec<String> = m
            .iter()
            .filter(|(_, l)| now.duration_since(l.last_used) >= cutoff)
            .map(|(k, _)| k.clone())
            .collect();
        for key in stale {
            if let Some(loader) = m.remove(&key) {
                unsafe {
                    loader.web_view.stopLoading();
                    loader.web_view.setNavigationDelegate(None);
                }
                loader.web_view.removeFromSuperview();
            }
        }
        m.is_empty()
    });
    if is_empty {
        OFFSCREEN_HOST.with(|cell| {
            if let Some(w) = cell.borrow_mut().take() {
                w.orderOut(None);
            }
        });
    }
}

fn ensure_offscreen_loader(mtm: MainThreadMarker, account: &AccountConfig) -> Retained<WKWebView> {
    let host = OFFSCREEN_HOST.with(|cell| {
        if let Some(w) = cell.borrow().as_ref() {
            return w.clone();
        }
        let win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                NSRect::new(objc2_foundation::NSPoint::new(-20000.0, -20000.0), objc2_foundation::NSSize::new(1280.0, 900.0)),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        win.setAlphaValue(0.0);
        win.setIgnoresMouseEvents(true);
        unsafe {
            win.setReleasedWhenClosed(false);
            win.setCollectionBehavior(
                objc2_app_kit::NSWindowCollectionBehavior::Transient
                    | objc2_app_kit::NSWindowCollectionBehavior::IgnoresCycle,
            );
        }
        win.orderBack(None);
        *cell.borrow_mut() = Some(win.clone());
        win
    });

    let wv = OFFSCREEN_LOADERS.with(|map| {
        let mut m = map.borrow_mut();
        if let Some(loader) = m.get_mut(&account.path) {
            loader.last_used = std::time::Instant::now();
            return loader.web_view.clone();
        }
        let uuid = account.profile_uuid();
        ProfileCookieVault::ensure(mtm, uuid);
        let cfg = unsafe { WKWebViewConfiguration::new(mtm) };
        let store = data_store_for_uuid(mtm, uuid);
        unsafe {
            cfg.setWebsiteDataStore(&store);
            cfg.preferences().setJavaScriptCanOpenWindowsAutomatically(false);
            cfg.defaultWebpagePreferences().setAllowsContentJavaScript(true);
        }
        let wv = unsafe {
            WKWebView::initWithFrame_configuration(
                mtm.alloc(),
                NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(1280.0, 900.0)),
                &cfg,
            )
        };
        unsafe {
            wv.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
        }
        let del: Retained<OffscreenNavDelegate> = unsafe { msg_send![mtm.alloc::<OffscreenNavDelegate>(), init] };
        unsafe {
            wv.setNavigationDelegate(Some(ProtocolObject::from_ref(&*del)));
        }
        m.insert(
            account.path.clone(),
            OffscreenLoader {
                web_view: wv.clone(),
                delegate: del,
                last_used: std::time::Instant::now(),
            },
        );
        wv
    });

    if let Some(root) = host.contentView() {
        let current_sv = unsafe { wv.superview() };
        if current_sv.as_deref() != Some(&*root) {
            let subs = root.subviews();
            for i in (0..subs.count()).rev() {
                subs.objectAtIndex(i).removeFromSuperview();
            }
            wv.setFrame(root.bounds());
            unsafe {
                wv.setAutoresizingMask(
                    objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                        | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
                );
            }
            root.addSubview(&wv);
        }
    }
    wv
}

async fn load_offscreen(account: AccountConfig, url_str: String) -> Result<usize, String> {
    let (tx, rx) = oneshot::channel::<Result<(), String>>();
    let (wv_ptr_tx, wv_ptr_rx) = oneshot::channel::<usize>();
    let url_clone = url_str.clone();
    run_on_main(move || {
        let mtm = MainThreadMarker::new().expect("main thread");
        let wv = ensure_offscreen_loader(mtm, &account);
        let ptr = Retained::as_ptr(&wv) as usize;
        let uuid = account.profile_uuid();
        ProfileCookieVault::restore_if_needed(mtm, uuid, move || {
            OFFSCREEN_LOADERS.with(|map| {
                if let Some(loader) = map.borrow().get(&account.path) {
                    *loader.delegate.ivars().borrow_mut() = Some(tx);
                }
            });
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url_clone)) {
                let req = NSURLRequest::requestWithURL(&url);
                unsafe {
                    let _ = wv.loadRequest(&req);
                }
            }
            let _ = wv_ptr_tx.send(ptr);
        });
    });

    let wv_ptr = wv_ptr_rx.await.map_err(|_| "Cancelled".to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(25), rx)
        .await
        .map_err(|_| format!("Timed out loading {url_str}"))?
        .map_err(|_| "Navigation aborted".to_string())??;
    Ok(wv_ptr)
}

async fn eval_js_string(wv_ptr: usize, script: String) -> Result<String, String> {
    let (tx, rx) = oneshot::channel::<Result<String, String>>();
    run_on_main(move || {
        let wv = unsafe { &*(wv_ptr as *const WKWebView) };
        let ns_js = NSString::from_str(&script);
        let tx_cell = RefCell::new(Some(tx));
        let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
            let Some(tx) = tx_cell.borrow_mut().take() else { return };
            if !err.is_null() {
                let msg = unsafe { (&*err).localizedDescription().to_string() };
                let _ = tx.send(Err(msg));
                return;
            }
            if val.is_null() {
                let _ = tx.send(Ok(String::new()));
                return;
            }
            let desc: Option<Retained<NSString>> = unsafe { msg_send![val, description] };
            let _ = tx.send(Ok(desc.map(|d| d.to_string()).unwrap_or_default()));
        });
        unsafe {
            wv.evaluateJavaScript_completionHandler(&ns_js, Some(&block));
        }
    });
    rx.await.map_err(|_| "JS eval dropped".to_string())?
}

async fn eval_js_bool(wv_ptr: usize, script: String) -> bool {
    let wrapped = format!("Boolean({script}) ? 'true' : 'false'");
    matches!(eval_js_string(wv_ptr, wrapped).await.as_deref(), Ok("true"))
}

async fn wait_js_true(wv_ptr: usize, cond: &str, timeout_secs: f64) -> bool {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_secs);
    while tokio::time::Instant::now() < deadline {
        if eval_js_bool(wv_ptr, cond.to_string()).await {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    false
}

fn resolve_account_for_rpc(query: Option<&str>) -> Option<AccountConfig> {
    let enriched = load_enriched_accounts();
    let q = query.unwrap_or("").trim().to_lowercase();
    if q.is_empty() {
        return enriched.first().map(|a| a.config.clone());
    }
    for acc in &enriched {
        if acc.username.to_lowercase() == q
            || acc.config.label.to_lowercase() == q
            || expand_tilde(&acc.config.path).to_string_lossy().to_lowercase() == q
        {
            return Some(acc.config.clone());
        }
    }
    load_accounts()
        .into_iter()
        .find(|a| a.label.to_lowercase() == q || a.path.to_lowercase() == q)
}

async fn handle_automation_request(
    req: AutomationRequest,
    on_open_studio: Arc<dyn Fn(Option<String>, Option<String>) + Send + Sync>,
    on_reload_theme: Arc<dyn Fn() + Send + Sync>,
) -> AutomationResponse {
    match req.action.as_str() {
        "ping" => AutomationResponse::ok("pong"),
        "open_studio" => {
            on_open_studio(req.account, req.url);
            AutomationResponse::ok("opened")
        }
        "reload_theme" => {
            on_reload_theme();
            AutomationResponse::ok("reloaded")
        }
        "share_notebook" => {
            let Some(acc) = resolve_account_for_rpc(req.account.as_deref()) else {
                return AutomationResponse::err("Account not found");
            };
            let (Some(ref_str), Some(target)) = (req.kernel_ref, req.target) else {
                return AutomationResponse::err("Missing ref or target");
            };
            share_notebook_headless(
                acc,
                ref_str,
                target,
                req.role.unwrap_or_else(|| "writer".to_string()),
                req.dry_run.unwrap_or(false),
            )
            .await
        }
        "list_sessions" => {
            let Some(acc) = resolve_account_for_rpc(req.account.as_deref()) else {
                return AutomationResponse::err("Account not found");
            };
            list_sessions_headless(acc, req.kernel_id).await
        }
        "cancel_session" => {
            let Some(acc) = resolve_account_for_rpc(req.account.as_deref()) else {
                return AutomationResponse::err("Account not found");
            };
            let Some(sid) = req.session_id else {
                return AutomationResponse::err("Missing sessionId");
            };
            cancel_session_headless(acc, sid).await
        }
        "stop_notebook" => {
            let Some(acc) = resolve_account_for_rpc(req.account.as_deref()) else {
                return AutomationResponse::err("Account not found");
            };
            let Some(ref_str) = req.kernel_ref else {
                return AutomationResponse::err("Missing ref");
            };
            stop_notebook_headless(acc, ref_str, req.kernel_id, req.dry_run.unwrap_or(false)).await
        }
        other => AutomationResponse::err(format!("Unknown action: {other}")),
    }
}

async fn share_notebook_headless(
    account: AccountConfig,
    ref_str: String,
    target: String,
    role: String,
    dry_run: bool,
) -> AutomationResponse {
    let url = format!("https://www.kaggle.com/code/{ref_str}");
    let wv_ptr = match load_offscreen(account.clone(), url).await {
        Ok(p) => p,
        Err(e) => return AutomationResponse::err(e),
    };
    wait_js_true(
        wv_ptr,
        "document.querySelector('h1') || document.querySelector('button')",
        12.0,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;

    let logged_out = eval_js_bool(
        wv_ptr,
        r#"(() => {
            if (location.pathname.includes('/account/login')) return true;
            if (document.querySelector('a[href*="/account/login"]')) return true;
            const b = Array.from(document.querySelectorAll('button, [role="button"]'))
              .find(el => { const t = (el.innerText || '').trim(); return t === 'Sign In' || t === 'Login'; });
            return Boolean(b);
        })()"#
            .to_string(),
    )
    .await;
    if logged_out {
        return AutomationResponse::err(format!(
            "Web session for {} is not signed in. Sign in once in Kaggle Studio.",
            account.label
        ));
    }

    let clicked_share = eval_js_bool(
        wv_ptr,
        r#"(() => {
            const btn = Array.from(document.querySelectorAll('button, [role="button"]'))
              .find(el => {
                const t = (el.innerText || '').trim().replace(/\s+/g, ' ');
                return t === 'Share' || t.endsWith(' Share') || (el.getAttribute('aria-label') || '').includes('Share');
              });
            if (!btn) return false;
            btn.click();
            return true;
        })()"#
            .to_string(),
    )
    .await;
    if !clicked_share {
        return AutomationResponse::err(format!("Share button not found on {ref_str}"));
    }

    if !wait_js_true(
        wv_ptr,
        "document.querySelector('input[placeholder*=\"Share with people\"]')",
        7.0,
    )
    .await
    {
        return AutomationResponse::err("Share modal did not open");
    }
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    let esc_target = serde_json::to_string(&target).unwrap_or_else(|_| "\"\"".to_string());
    let _ = eval_js_string(
        wv_ptr,
        format!(
            r#"(() => {{
                const inp = document.querySelector('input[placeholder*="Share with people"]');
                if (!inp) return 'false';
                inp.focus();
                const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set;
                setter.call(inp, {esc_target});
                inp.dispatchEvent(new Event('input', {{ bubbles: true }}));
                inp.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return 'true';
            }})()"#
        ),
    )
    .await;

    wait_js_true(
        wv_ptr,
        "document.querySelectorAll('[role=\"option\"], [role=\"listbox\"] li').length > 0",
        6.0,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    let opts_raw = eval_js_string(
        wv_ptr,
        r#"JSON.stringify(Array.from(document.querySelectorAll('[role="option"], [role="listbox"] li')).map(el => (el.innerText || '').trim().replace(/\s+/g, ' ')).filter(Boolean))"#.to_string(),
    )
    .await
    .unwrap_or_else(|_| "[]".to_string());
    let options: Vec<String> = serde_json::from_str(&opts_raw).unwrap_or_default();

    if dry_run {
        let _ = eval_js_string(
            wv_ptr,
            "(() => { const b = Array.from(document.querySelectorAll('button')).find(x => (x.innerText||'').trim() === 'Cancel'); if (b) b.click(); return 'ok'; })()".to_string(),
        )
        .await;
        let mut resp = AutomationResponse::ok(format!("Dry run: Share modal ready for {ref_str}"));
        resp.list = Some(options);
        return resp;
    }

    let picked = eval_js_string(
        wv_ptr,
        format!(
            r#"(() => {{
                const target = {esc_target}.toLowerCase();
                const opts = Array.from(document.querySelectorAll('[role="option"], [role="listbox"] li'));
                const match = opts.find(el => (el.innerText || '').toLowerCase().includes(target)) || opts[0];
                if (!match) return '';
                const label = (match.innerText || '').trim().replace(/\s+/g, ' ');
                match.click();
                return label;
            }})()"#
        ),
    )
    .await
    .unwrap_or_default();
    if picked.is_empty() {
        let mut resp = AutomationResponse::err(format!("No matching option found for '{target}'"));
        resp.list = Some(options);
        return resp;
    }

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let rl = role.to_lowercase();
    let desired_role = if rl.contains("edit") || rl.contains("writ") {
        "Can edit"
    } else {
        "Can view"
    };
    let esc_role = serde_json::to_string(desired_role).unwrap();
    let opened_role = eval_js_bool(
        wv_ptr,
        format!(
            r#"(() => {{
                const inp = document.querySelector('input[placeholder*="Share with people"]');
                let modal = inp ? inp.parentElement : document.body;
                for (let i = 0; i < 10 && modal; i++) {{
                    if ((modal.innerText || '').includes('Save')) break;
                    modal = modal.parentElement;
                }}
                const targetText = {esc_target}.toLowerCase();
                const rows = Array.from((modal || document).querySelectorAll('div, li')).filter(el => (el.innerText || '').toLowerCase().includes(targetText));
                const row = rows[rows.length - 1];
                if (!row) return false;
                const permBtn = Array.from(row.querySelectorAll('button, [role="button"], [role="combobox"]'))
                    .find(b => /can view|can edit|viewer|editor|reader|writer/i.test(b.innerText || b.getAttribute('aria-label') || ''));
                if (!permBtn) return false;
                if ((permBtn.innerText || '').toLowerCase().includes({esc_role}.toLowerCase())) return true;
                permBtn.click();
                return true;
            }})()"#
        ),
    )
    .await;
    if opened_role {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        let _ = eval_js_string(
            wv_ptr,
            format!(
                r#"(() => {{
                    const want = {esc_role}.toLowerCase();
                    const opt = Array.from(document.querySelectorAll('[role="option"], [role="menuitem"], li'))
                        .find(el => (el.innerText || '').toLowerCase().includes(want));
                    if (opt) opt.click();
                    return 'ok';
                }})()"#
            ),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }

    let saved = eval_js_bool(
        wv_ptr,
        r#"(() => {
            const inp = document.querySelector('input[placeholder*="Share with people"]');
            let modal = inp ? inp.parentElement : document.body;
            for (let i = 0; i < 10 && modal; i++) {
                if ((modal.innerText || '').includes('Save')) break;
                modal = modal.parentElement;
            }
            const saveBtn = Array.from((modal || document).querySelectorAll('button'))
                .find(b => (b.innerText || '').trim() === 'Save');
            if (!saveBtn || saveBtn.disabled) return false;
            saveBtn.click();
            return true;
        })()"#
            .to_string(),
    )
    .await;

    if !saved {
        return AutomationResponse::err("Could not click Save in Share modal");
    }
    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
    AutomationResponse::ok(format!("Shared {ref_str} with {picked} ({desired_role})"))
}

async fn ensure_kaggle_origin_offscreen(account: AccountConfig) -> Result<usize, String> {
    // Reuse an already-loaded offscreen WKWebView on www.kaggle.com if it has XSRF-TOKEN
    let existing_ptr: Option<usize> = {
        let (tx, rx) = oneshot::channel();
        let acc_path = account.path.clone();
        run_on_main(move || {
            let ptr = OFFSCREEN_LOADERS.with(|map| {
                map.borrow_mut().get_mut(&acc_path).map(|loader| {
                    loader.last_used = std::time::Instant::now();
                    Retained::as_ptr(&loader.web_view) as usize
                })
            });
            let _ = tx.send(ptr);
        });
        rx.await.ok().flatten()
    };

    if let Some(ptr) = existing_ptr {
        let ready = eval_js_bool(
            ptr,
            r#"(() => {
                if (location.hostname !== 'www.kaggle.com') return false;
                if (location.pathname.includes('/account/login')) return false;
                return document.cookie.includes('XSRF-TOKEN=');
            })()"#
                .to_string(),
        )
        .await;
        if ready {
            return Ok(ptr);
        }
    }

    let wv_ptr = match load_offscreen(account.clone(), "https://www.kaggle.com/code".to_string()).await {
        Ok(p) => p,
        Err(e) => {
            // Even if didFinishNavigation timed out on a slow subresource, the origin & XSRF cookie may already be ready.
            let fallback_ptr: Option<usize> = {
                let (tx, rx) = oneshot::channel();
                let acc_path = account.path.clone();
                run_on_main(move || {
                    let ptr = OFFSCREEN_LOADERS.with(|map| {
                        map.borrow()
                            .get(&acc_path)
                            .map(|loader| Retained::as_ptr(&loader.web_view) as usize)
                    });
                    let _ = tx.send(ptr);
                });
                rx.await.ok().flatten()
            };
            if let Some(ptr) = fallback_ptr {
                if eval_js_bool(
                    ptr,
                    "location.hostname === 'www.kaggle.com' && document.cookie.includes('XSRF-TOKEN=')".to_string(),
                )
                .await
                {
                    ptr
                } else {
                    return Err(e);
                }
            } else {
                return Err(e);
            }
        }
    };
    wait_js_true(
        wv_ptr,
        "document.cookie.includes('XSRF-TOKEN=') || location.pathname.includes('/account/login')",
        10.0,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let logged_out = eval_js_bool(
        wv_ptr,
        r#"(() => {
            if (location.pathname.includes('/account/login')) return true;
            if (!document.cookie.includes('XSRF-TOKEN=')) return true;
            const b = Array.from(document.querySelectorAll('button, [role="button"], a'))
              .find(el => { const t = (el.innerText || '').trim(); return t === 'Sign In' || t === 'Login'; });
            return Boolean(b);
        })()"#
            .to_string(),
    )
    .await;
    if logged_out {
        return Err(format!(
            "Web session for {} is not signed in. Sign in once in Kaggle Studio.",
            account.label
        ));
    }
    Ok(wv_ptr)
}

async fn kaggle_web_rpc(wv_ptr: usize, endpoint: &str, body_json: &str) -> Result<(u16, String), String> {
    let ep_esc = serde_json::to_string(endpoint).unwrap_or_else(|_| "\"\"".to_string());
    let body_esc = serde_json::to_string(body_json).unwrap_or_else(|_| "\"{}\"".to_string());
    let key = format!("__kagRpc_{}", Uuid::new_v4().simple());
    let script = format!(
        r#"(() => {{
            window[{key:?}] = null;
            (async () => {{
                try {{
                    const xsrf = (document.cookie.match(/XSRF-TOKEN=([^;]+)/) || [])[1] || '';
                    const resp = await fetch({ep_esc}, {{
                        method: 'POST',
                        headers: {{
                            'Content-Type': 'application/json',
                            'x-xsrf-token': decodeURIComponent(xsrf)
                        }},
                        body: {body_esc}
                    }});
                    const text = await resp.text();
                    window[{key:?}] = JSON.stringify({{ ok: true, status: resp.status, body: text }});
                }} catch (e) {{
                    window[{key:?}] = JSON.stringify({{ ok: false, error: String(e) }});
                }}
            }})();
            return 'started';
        }})()"#
    );
    let _ = eval_js_string(wv_ptr, script).await?;
    let ready = wait_js_true(wv_ptr, &format!("window[{key:?}] !== null"), 15.0).await;
    if !ready {
        return Err(format!("Timed out calling {endpoint}"));
    }
    let raw = eval_js_string(
        wv_ptr,
        format!("(() => {{ const v = window[{key:?}]; delete window[{key:?}]; return v || '{{}}'; }})()"),
    )
    .await?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if parsed.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return Err(parsed
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Web RPC failed")
            .to_string());
    }
    let status = parsed.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
    let body = parsed
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok((status, body))
}

async fn list_sessions_headless(account: AccountConfig, kernel_id: Option<i64>) -> AutomationResponse {
    let wv_ptr = match ensure_kaggle_origin_offscreen(account).await {
        Ok(p) => p,
        Err(e) => return AutomationResponse::err(e),
    };

    let (status, sessions_body) = match kaggle_web_rpc(
        wv_ptr,
        "/api/i/kernels.KernelsService/ListKernelSessions",
        "{}",
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return AutomationResponse::err(e),
    };
    if !(200..300).contains(&status) {
        return AutomationResponse::err(format!(
            "ListKernelSessions HTTP {status}: {}",
            sessions_body.chars().take(240).collect::<String>()
        ));
    }

    let mut data = HashMap::new();
    data.insert("sessions".to_string(), sessions_body);

    if let Some(kid) = kernel_id {
        let req_body = serde_json::json!({ "kernelId": kid, "pageSize": 5 }).to_string();
        if let Ok((vstatus, vbody)) = kaggle_web_rpc(
            wv_ptr,
            "/api/i/kernels.KernelsService/ListKernelVersions",
            &req_body,
        )
        .await
        {
            if (200..300).contains(&vstatus) {
                data.insert("versions".to_string(), vbody);
            }
        }
    }

    let mut resp = AutomationResponse::ok("ok");
    resp.data = Some(data);
    resp
}

async fn cancel_session_headless(account: AccountConfig, session_id: i64) -> AutomationResponse {
    let wv_ptr = match ensure_kaggle_origin_offscreen(account).await {
        Ok(p) => p,
        Err(e) => return AutomationResponse::err(e),
    };
    let req_body = serde_json::json!({ "kernelSessionId": session_id }).to_string();
    match kaggle_web_rpc(
        wv_ptr,
        "/api/i/kernels.KernelsService/CancelKernelSession",
        &req_body,
    )
    .await
    {
        Ok((status, body)) if (200..300).contains(&status) => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                if let Some(err) = v
                    .get("errorMessage")
                    .and_then(|e| e.as_str())
                    .filter(|s| !s.is_empty())
                {
                    return AutomationResponse::err(format!("CancelKernelSession error: {err}"));
                }
            }
            let mut resp = AutomationResponse::ok(format!("Cancel requested for session {session_id}"));
            let mut data = HashMap::new();
            data.insert("body".to_string(), body);
            resp.data = Some(data);
            resp
        }
        Ok((status, body)) => AutomationResponse::err(format!(
            "CancelKernelSession HTTP {status}: {}",
            body.chars().take(240).collect::<String>()
        )),
        Err(e) => AutomationResponse::err(e),
    }
}

async fn stop_notebook_headless(
    account: AccountConfig,
    ref_str: String,
    kernel_id: Option<i64>,
    dry_run: bool,
) -> AutomationResponse {
    let listed = list_sessions_headless(account.clone(), kernel_id).await;
    if !listed.ok {
        return listed;
    }
    let data = listed.data.unwrap_or_default();
    let sessions_val: serde_json::Value = data
        .get("sessions")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| serde_json::json!({}));

    let slug = ref_str.rsplit('/').next().unwrap_or(&ref_str).to_lowercase();
    let mut matched_ids: Vec<i64> = Vec::new();
    if let Some(arr) = sessions_val.get("sessions").and_then(|s| s.as_array()) {
        for s in arr {
            let sid = s.get("kernelRunId").and_then(|x| x.as_i64());
            let kid = s.get("kernelId").and_then(|x| x.as_i64());
            let title = s.get("title").and_then(|x| x.as_str()).unwrap_or("").to_lowercase();
            let norm_title = title.replace([' ', '_', '|'], "-");
            let matches = (kernel_id.is_some() && kid == kernel_id)
                || (!slug.is_empty() && (title.contains(&slug) || norm_title.contains(&slug)));
            if matches {
                if let Some(id) = sid {
                    if !matched_ids.contains(&id) {
                        matched_ids.push(id);
                    }
                }
            }
        }
    }

    if matched_ids.is_empty() {
        if let Some(vraw) = data.get("versions") {
            if let Ok(vval) = serde_json::from_str::<serde_json::Value>(vraw) {
                if let Some(items) = vval.get("items").and_then(|x| x.as_array()) {
                    for item in items {
                        if let Some(run) = item.get("run") {
                            let st = run
                                .get("status")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_uppercase();
                            if matches!(st.as_str(), "QUEUED" | "RUNNING" | "NEW_SCRIPT" | "CANCEL_REQUESTED") {
                                if let Some(id) = run.get("id").and_then(|x| x.as_i64()) {
                                    if !matched_ids.contains(&id) {
                                        matched_ids.push(id);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if dry_run {
        let mut resp = AutomationResponse::ok(format!("Dry run stop probe for {ref_str}"));
        let mut out = HashMap::new();
        out.insert("matchedSessionIds".to_string(), format!("{matched_ids:?}"));
        if let Some(s) = data.get("sessions") {
            out.insert("sessions".to_string(), s.clone());
        }
        resp.data = Some(out);
        return resp;
    }

    if matched_ids.is_empty() {
        return AutomationResponse::err(format!("No active or queued session found for {ref_str}."));
    }

    let mut cancelled = Vec::new();
    for sid in matched_ids {
        let res = cancel_session_headless(account.clone(), sid).await;
        if res.ok {
            cancelled.push(sid);
        } else {
            return res;
        }
    }
    AutomationResponse::ok(format!("Cancelled {ref_str} (sessions: {cancelled:?})"))
}

pub fn start_socket_server(
    rt: &tokio::runtime::Runtime,
    on_open_studio: Arc<dyn Fn(Option<String>, Option<String>) + Send + Sync>,
    on_reload_theme: Arc<dyn Fn() + Send + Sync>,
) {
    let sock_path = studio_socket_path();
    rt.spawn(async move {
        if let Some(dir) = sock_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::remove_file(&sock_path);
        let Ok(listener) = UnixListener::bind(&sock_path) else {
            return;
        };
        let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));

        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let open_cb = on_open_studio.clone();
            let theme_cb = on_reload_theme.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut buf_reader = BufReader::new(reader);
                let mut line = String::new();
                if buf_reader.read_line(&mut line).await.is_err() || line.trim().is_empty() {
                    return;
                }
                let resp = match serde_json::from_str::<AutomationRequest>(line.trim()) {
                    Ok(req) => handle_automation_request(req, open_cb, theme_cb).await,
                    Err(_) => AutomationResponse::err("Invalid JSON request"),
                };
                if let Ok(mut json) = serde_json::to_string(&resp) {
                    json.push('\n');
                    let _ = writer.write_all(json.as_bytes()).await;
                }
            });
        }
    });
}
