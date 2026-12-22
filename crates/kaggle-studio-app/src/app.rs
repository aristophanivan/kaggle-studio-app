use crate::objc_helpers::{register_callback, run_on_main, sf_image, ActionDispatcher};
use crate::ui_monitor::{MonitorActions, MonitorPopoverController};
use crate::ui_studio::{StudioActions, StudioWindowController};
use crate::web_workspace::{
    reap_idle_offscreen_loaders, set_workspace_callbacks, start_socket_server, AccountWebSession,
};
use block2::RcBlock;
use chrono::{DateTime, Utc};
use kaggle_core::api::KaggleApiClient;
use kaggle_core::config::{
    add_account_file, delete_profile_tabs, launch_agent_path, load_accounts,
    load_enriched_accounts, load_profile_tabs, load_settings, remove_account_by_path,
    reorder_accounts as persist_reorder_accounts, save_profile_tabs, save_settings,
    studio_socket_path, AccountConfig, ProfileTabsState, TabRecord,
};
use kaggle_core::models::AccountSnapshot;
use kaggle_core::theme::{MonitorTheme, StudioTheme};
use uuid::Uuid;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSCellImagePosition,
    NSEventMask, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSModalResponseOK,
    NSOpenPanel, NSPopover, NSPopoverBehavior, NSRunningApplication, NSStatusBar, NSStatusItem,
    NSWindowDelegate, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRectEdge, NSString, NSTimer,
    NSURL,
};
use objc2_uniform_type_identifiers::UTType;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

thread_local! {
    static APP_STATE: RefCell<Option<Rc<RefCell<AppState>>>> = RefCell::new(None);
}

pub fn with_app<F: FnOnce(&mut AppState)>(f: F) {
    let rc_opt = APP_STATE.with(|cell| cell.borrow().as_ref().cloned());
    if let Some(rc) = rc_opt {
        if let Ok(mut guard) = rc.try_borrow_mut() {
            f(&mut guard);
        }
    }
}

pub struct AppState {
    mtm: MainThreadMarker,
    rt: Arc<tokio::runtime::Runtime>,
    api: Arc<KaggleApiClient>,
    status_item: Retained<NSStatusItem>,
    popover: Retained<NSPopover>,
    monitor: Rc<RefCell<MonitorPopoverController>>,
    studio: Option<Rc<RefCell<StudioWindowController>>>,
    studio_delegate: Option<Retained<StudioWinDelegate>>,
    active_profile_path: Option<String>,
    active_profile_uuid: Option<Uuid>,
    active_tabs_state: Option<ProfileTabsState>,
    active_tab_views: HashMap<String, AccountWebSession>,
    accounts: Vec<AccountConfig>,
    snapshots: Vec<AccountSnapshot>,
    is_refreshing: bool,
    last_updated: Option<DateTime<Utc>>,
    tick_counter: u64,
    timer: Option<Retained<NSTimer>>,
}

impl AppState {
    pub fn init(mtm: MainThreadMarker, start_background: bool) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let api = Arc::new(KaggleApiClient::new());
        let settings = load_settings();
        let accounts = load_accounts();
        let launch_at_login = launch_agent_path().exists();

        // Status item
        let status_bar = NSStatusBar::systemStatusBar();
        let status_item = status_bar.statusItemWithLength(-1.0); // NSVariableStatusItemLength
        if let Some(btn) = status_item.button(mtm) {
            if let Some(img) = sf_image("bolt.fill", 13.0, None) {
                img.setTemplate(true);
                btn.setImage(Some(&img));
            }
            btn.setImagePosition(NSCellImagePosition::ImageLeading);
            btn.setToolTip(Some(&NSString::from_str("Kaggle Studio Monitor")));
            let tag = register_callback(|| {
                with_app(|st| st.on_status_item_clicked());
            });
            unsafe {
                btn.setTarget(Some(&ActionDispatcher::shared(mtm)));
                btn.setAction(Some(sel!(handleAction:)));
                btn.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            }
            btn.setTag(tag);
        }

        // Popover
        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setAnimates(true);

        let monitor_actions = MonitorActions {
            on_open_studio: Rc::new(|acct_path, url| {
                run_on_main(move || {
                    with_app(|st| {
                        unsafe { st.popover.performClose(None) };
                        st.open_studio(acct_path, url);
                    });
                });
            }),
            on_refresh: Rc::new(|| {
                with_app(|st| st.trigger_refresh(false));
            }),
            on_add_account: Rc::new(|| {
                with_app(|st| {
                    unsafe { st.popover.performClose(None) };
                    st.add_account_dialog();
                });
            }),
            on_remove_account: Rc::new(|acct| {
                with_app(|st| st.remove_account(acct));
            }),
            on_reorder_accounts: Rc::new(|from, to| {
                run_on_main(move || {
                    with_app(|st| st.reorder_accounts(from, to));
                });
            }),
            on_set_theme: Rc::new(|theme| {
                with_app(|st| st.set_monitor_theme(theme));
            }),
            on_toggle_autostart: Rc::new(|| {
                with_app(|st| st.toggle_autostart());
            }),
            on_quit: Rc::new(|| {
                let mtm = MainThreadMarker::new().unwrap();
                let app = NSApplication::sharedApplication(mtm);
                unsafe { app.terminate(None) };
            }),
        };

        let monitor = MonitorPopoverController::new(
            mtm,
            settings.monitor_theme,
            launch_at_login,
            monitor_actions,
        );
        popover.setContentViewController(Some(&monitor.borrow().view_controller));
        monitor.borrow().rebuild(mtm, Some(&popover));

        let state = Rc::new(RefCell::new(Self {
            mtm,
            rt: rt.clone(),
            api,
            status_item,
            popover,
            monitor,
            studio: None,
            studio_delegate: None,
            active_profile_path: None,
            active_profile_uuid: None,
            active_tabs_state: None,
            active_tab_views: HashMap::new(),
            accounts,
            snapshots: Vec::new(),
            is_refreshing: false,
            last_updated: None,
            tick_counter: 0,
            timer: None,
        }));

        APP_STATE.with(|c| *c.borrow_mut() = Some(state.clone()));

        // Wire WebWorkspace session, download, & new-tab notifications
        set_workspace_callbacks(
            |acct_path, tab_id| {
                let p = acct_path.to_string();
                let t = tab_id.to_string();
                run_on_main(move || {
                    with_app(|st| st.on_web_session_changed(&p, &t));
                });
            },
            |dl_path| {
                run_on_main(move || {
                    with_app(|st| st.on_download_finished(dl_path));
                });
            },
            |acct_path, url| {
                let p = acct_path.to_string();
                let u = url.to_string();
                run_on_main(move || {
                    with_app(|st| st.on_open_new_tab_requested(&p, &u));
                });
            },
        );

        // Build main application menu for shortcuts
        setup_main_menu(mtm);

        // Start headless/IPC socket server
        start_socket_server(
            &rt,
            Arc::new(|acc, url| {
                run_on_main(move || {
                    with_app(|st| st.open_studio(acc, url));
                });
            }),
            Arc::new(|| {
                run_on_main(|| {
                    with_app(|st| st.reload_themes_from_settings());
                });
            }),
        );

        // Start 1s timer for UI elapsed clocks + 60s API polling
        let timer_block = RcBlock::new(|_t: std::ptr::NonNull<NSTimer>| {
            with_app(|st| st.on_second_tick());
        });
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &timer_block)
        };
        state.borrow_mut().timer = Some(timer);

        // Initial poll
        state.borrow_mut().trigger_refresh(false);

        if !start_background {
            state.borrow_mut().open_studio(None, None);
        }
    }

    fn on_status_item_clicked(&mut self) {
        let app = NSApplication::sharedApplication(self.mtm);
        if let Some(s) = self.status_item.button(self.mtm).map(|b| (b,)) {
            let _ = s;
        }
        let is_right_click = app
            .currentEvent()
            .map(|e| {
                let t = e.r#type();
                t == NSEventType::RightMouseUp
                    || t == NSEventType::RightMouseDown
                    || e.modifierFlags().contains(NSEventModifierFlags::Control)
            })
            .unwrap_or(false);

        if is_right_click {
            if let Some(btn) = self.status_item.button(self.mtm) {
                let menu = self.monitor.borrow().build_more_menu(self.mtm);
                unsafe {
                    menu.popUpMenuPositioningItem_atLocation_inView(
                        None,
                        NSPoint::new(0.0, btn.bounds().size.height + 4.0),
                        Some(&btn),
                    );
                }
            }
            return;
        }

        if self.popover.isShown() {
            unsafe { self.popover.performClose(None) };
        } else if let Some(btn) = self.status_item.button(self.mtm) {
            self.popover.showRelativeToRect_ofView_preferredEdge(
                btn.bounds(),
                &btn,
                NSRectEdge::MinY,
            );
            // Make popover window key so Escape/transient dismissal works cleanly
            if let Some(w) = self.popover.contentViewController().and_then(|vc| vc.view().window()) {
                w.makeKeyWindow();
            }
            self.monitor.borrow().tick_timers();
        }
    }

    fn on_second_tick(&mut self) {
        self.tick_counter = self.tick_counter.wrapping_add(1);
        if self.popover.isShown() {
            self.monitor.borrow().tick_timers();
        }
        if let Some(studio) = &self.studio {
            if studio.borrow().window.isVisible() {
                studio.borrow().tick_timers();
            }
        }
        if self.tick_counter % 30 == 0 {
            reap_idle_offscreen_loaders(60);
        }
        if self.tick_counter % 60 == 0 {
            self.trigger_refresh(true);
        }
    }

    pub fn trigger_refresh(&mut self, quiet: bool) {
        if self.is_refreshing && quiet {
            return;
        }
        self.accounts = load_accounts();
        self.is_refreshing = true;
        self.sync_views();

        let enriched = load_enriched_accounts();
        let api = self.api.clone();
        self.rt.spawn(async move {
            let snaps = api.fetch_all_snapshots(&enriched).await;
            run_on_main(move || {
                with_app(|st| {
                    let mut merged = snaps;
                    for s in &mut merged {
                        if s.error.is_some() && s.active_kernels.is_empty() {
                            if let Some(prev) = st.snapshots.iter().find(|p| p.path == s.path) {
                                s.active_kernels = prev.active_kernels.clone();
                            }
                        }
                    }
                    st.snapshots = merged;
                    st.is_refreshing = false;
                    st.last_updated = Some(Utc::now());
                    st.update_status_badge();
                    st.sync_views();
                });
            });
        });
    }

    fn update_status_badge(&self) {
        let running_count: usize = self
            .snapshots
            .iter()
            .flat_map(|s| s.active_kernels.iter())
            .filter(|k| k.status.is_active())
            .count();

        if let Some(btn) = self.status_item.button(self.mtm) {
            if running_count > 0 {
                btn.setTitle(&NSString::from_str(&format!(" {running_count}")));
            } else {
                btn.setTitle(&NSString::from_str(""));
            }
        }
    }

    fn sync_views(&self) {
        let launch_at_login = launch_agent_path().exists();
        self.monitor.borrow_mut().update_data(
            self.mtm,
            &self.popover,
            self.snapshots.clone(),
            self.is_refreshing,
            self.last_updated,
            launch_at_login,
        );

        if let Some(studio) = &self.studio {
            {
                let mut sc = studio.borrow_mut();
                sc.accounts = self.accounts.clone();
                sc.snapshots = self.snapshots.clone();
                sc.is_refreshing = self.is_refreshing;
                sc.last_updated = self.last_updated;
                if !sc.accounts.iter().any(|a| a.path == sc.selected_path) {
                    sc.selected_path = sc.accounts.first().map(|a| a.path.clone()).unwrap_or_default();
                }
            }
            if studio.borrow().window.isVisible() {
                self.render_studio();
            }
        }
    }

    fn active_session(&self) -> Option<&AccountWebSession> {
        let tid = self.active_tabs_state.as_ref()?.active_tab_id.as_str();
        self.active_tab_views.get(tid)
    }

    fn render_studio(&self) {
        if let Some(studio) = &self.studio {
            studio.borrow().render(
                self.mtm,
                self.active_session(),
                self.active_tabs_state.as_ref(),
            );
        }
    }

    fn persist_active_tabs(&mut self) {
        let Some(uuid) = self.active_profile_uuid else {
            return;
        };
        if let Some(ref mut state) = self.active_tabs_state {
            for tab in &mut state.tabs {
                if let Some(sess) = self.active_tab_views.get(&tab.id) {
                    let snap = sess.snapshot();
                    if !snap.current_url.is_empty() && snap.current_url != "about:blank" {
                        tab.url = snap.current_url;
                    }
                    if !snap.page_title.is_empty() {
                        tab.title = snap.page_title;
                    }
                }
            }
            let _ = save_profile_tabs(uuid, state);
        }
    }

    fn teardown_all_active_tab_views(&mut self) {
        self.persist_active_tabs();
        if let Some(studio) = &self.studio {
            studio.borrow().detach_webview();
        }
        for (_, sess) in self.active_tab_views.drain() {
            sess.teardown();
        }
    }

    fn ensure_studio(&mut self) -> Rc<RefCell<StudioWindowController>> {
        if let Some(s) = &self.studio {
            return s.clone();
        }
        let settings = load_settings();
        let actions = StudioActions {
            on_select_account: Rc::new(|path, url| {
                run_on_main(move || {
                    with_app(|st| st.select_studio_account(&path, url.as_deref()));
                });
            }),
            on_select_tab: Rc::new(|tab_id| {
                run_on_main(move || {
                    with_app(|st| st.select_tab(&tab_id));
                });
            }),
            on_new_tab: Rc::new(|| {
                run_on_main(|| {
                    with_app(|st| st.new_tab(None));
                });
            }),
            on_close_tab: Rc::new(|tab_id| {
                run_on_main(move || {
                    with_app(|st| st.close_tab(&tab_id, false));
                });
            }),
            on_add_account: Rc::new(|| {
                with_app(|st| st.add_account_dialog());
            }),
            on_remove_account: Rc::new(|acct| {
                with_app(|st| st.remove_account(acct));
            }),
            on_reorder_accounts: Rc::new(|from, to| {
                run_on_main(move || {
                    with_app(|st| st.reorder_accounts(from, to));
                });
            }),
            on_refresh_api: Rc::new(|| {
                with_app(|st| st.trigger_refresh(false));
            }),
            on_toggle_sidebar: Rc::new(|| {
                with_app(|st| st.toggle_studio_sidebar());
            }),
            on_toggle_theme: Rc::new(|| {
                with_app(|st| st.toggle_studio_theme());
            }),
            on_nav_back: Rc::new(|| {
                with_app(|st| st.with_active_session(|s| s.go_back()));
            }),
            on_nav_forward: Rc::new(|| {
                with_app(|st| st.with_active_session(|s| s.go_forward()));
            }),
            on_nav_reload: Rc::new(|| {
                with_app(|st| st.with_active_session(|s| s.reload_or_stop()));
            }),
            on_go_login: Rc::new(|| {
                let mtm = MainThreadMarker::new().unwrap();
                with_app(|st| st.with_active_session_mut(|s| s.load_url(mtm, "https://www.kaggle.com/account/login")));
            }),
            on_copy_url: Rc::new(|| {
                with_app(|st| st.copy_active_url());
            }),
            on_open_external: Rc::new(|| {
                with_app(|st| st.open_active_external());
            }),
            on_reset_cookies: Rc::new(|| {
                let mtm = MainThreadMarker::new().unwrap();
                with_app(|st| st.with_active_session_mut(|s| s.reset_cookies(mtm)));
            }),
            on_reveal_download: Rc::new(|path| {
                reveal_in_finder(&path.to_string_lossy());
            }),
        };

        let ctrl = StudioWindowController::new(
            self.mtm,
            settings.studio_theme,
            self.accounts.clone(),
            actions,
        );
        {
            let mut sc = ctrl.borrow_mut();
            sc.snapshots = self.snapshots.clone();
            sc.is_refreshing = self.is_refreshing;
            sc.last_updated = self.last_updated;
        }
        let del = StudioWinDelegate::new(self.mtm);
        ctrl.borrow()
            .window
            .setDelegate(Some(ProtocolObject::from_ref(&*del)));
        self.studio_delegate = Some(del);
        self.studio = Some(ctrl.clone());
        ctrl
    }

    pub fn open_studio(&mut self, account_path: Option<String>, url: Option<String>) {
        let ctrl = self.ensure_studio();
        let target_path = account_path.unwrap_or_else(|| {
            let cur = ctrl.borrow().selected_path.clone();
            if !cur.is_empty() && self.accounts.iter().any(|a| a.path == cur) {
                cur
            } else {
                self.accounts.first().map(|a| a.path.clone()).unwrap_or_default()
            }
        });

        let app = NSApplication::sharedApplication(self.mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        {
            let win = ctrl.borrow().window.clone();
            win.makeKeyAndOrderFront(None);
        }

        if !target_path.is_empty() {
            self.select_studio_account(&target_path, url.as_deref());
        } else {
            self.render_studio();
        }
    }

    fn ensure_tab_webview_loaded(&mut self, acct: &AccountConfig, tab_id: &str, url: &str) {
        let mtm = self.mtm;
        if !self.active_tab_views.contains_key(tab_id) {
            let mut session = AccountWebSession::new(mtm, acct.clone(), tab_id.to_string());
            session.load_url(mtm, url);
            self.active_tab_views.insert(tab_id.to_string(), session);
        } else if let Some(sess) = self.active_tab_views.get_mut(tab_id) {
            sess.ensure_initial_load(mtm);
        }
    }

    fn select_studio_account(&mut self, path: &str, url: Option<&str>) {
        let Some(acct) = self.accounts.iter().find(|a| a.path == path).cloned() else {
            return;
        };
        let switching_profile = self.active_profile_path.as_deref() != Some(path);
        if switching_profile {
            // Persist previous profile's tabs to disk and destroy ALL its WKWebViews to free RAM!
            self.teardown_all_active_tab_views();
            let uuid = acct.profile_uuid();
            let loaded_tabs = load_profile_tabs(uuid);
            self.active_profile_path = Some(path.to_string());
            self.active_profile_uuid = Some(uuid);
            self.active_tabs_state = Some(loaded_tabs);
        }

        // If a specific URL was requested (e.g. clicking a running kernel or `kag open`),
        // focus matching tab or open a new tab for it.
        if let Some(u) = url {
            if let Some(ref mut state) = self.active_tabs_state {
                if let Some(existing) = state.tabs.iter().find(|t| t.url == u).cloned() {
                    state.active_tab_id = existing.id.clone();
                } else if state.tabs.len() == 1
                    && state.tabs[0].url == "https://www.kaggle.com/code"
                    && !self.active_tab_views.contains_key(&state.tabs[0].id)
                {
                    state.tabs[0].url = u.to_string();
                    state.active_tab_id = state.tabs[0].id.clone();
                } else {
                    let new_id = Uuid::new_v4().to_string();
                    state.tabs.push(TabRecord {
                        id: new_id.clone(),
                        url: u.to_string(),
                        title: "Kaggle".to_string(),
                    });
                    state.active_tab_id = new_id;
                }
            }
        }

        if let Some((active_id, active_url)) = self.active_tabs_state.as_ref().and_then(|st| {
            st.tabs
                .iter()
                .find(|t| t.id == st.active_tab_id)
                .map(|t| (t.id.clone(), t.url.clone()))
        }) {
            self.ensure_tab_webview_loaded(&acct, &active_id, &active_url);
        }

        self.persist_active_tabs();

        if let Some(studio) = &self.studio {
            studio.borrow_mut().selected_path = path.to_string();
            self.render_studio();
        }
    }

    fn select_tab(&mut self, tab_id: &str) {
        let Some(acct_path) = self.active_profile_path.clone() else {
            return;
        };
        let Some(acct) = self.accounts.iter().find(|a| a.path == acct_path).cloned() else {
            return;
        };
        let target_url = {
            let Some(ref mut state) = self.active_tabs_state else {
                return;
            };
            let Some(found) = state.tabs.iter().find(|t| t.id == tab_id) else {
                return;
            };
            state.active_tab_id = tab_id.to_string();
            found.url.clone()
        };
        self.ensure_tab_webview_loaded(&acct, tab_id, &target_url);
        self.persist_active_tabs();
        self.render_studio();
    }

    fn new_tab(&mut self, url: Option<&str>) {
        let Some(acct_path) = self.active_profile_path.clone() else {
            return;
        };
        let Some(acct) = self.accounts.iter().find(|a| a.path == acct_path).cloned() else {
            return;
        };
        let target_url = url.unwrap_or("https://www.kaggle.com/code").to_string();
        let new_id = Uuid::new_v4().to_string();
        if let Some(ref mut state) = self.active_tabs_state {
            state.tabs.push(TabRecord {
                id: new_id.clone(),
                url: target_url.clone(),
                title: "Kaggle".to_string(),
            });
            state.active_tab_id = new_id.clone();
        } else {
            self.active_tabs_state = Some(ProfileTabsState {
                active_tab_id: new_id.clone(),
                tabs: vec![TabRecord {
                    id: new_id.clone(),
                    url: target_url.clone(),
                    title: "Kaggle".to_string(),
                }],
            });
        }
        self.ensure_tab_webview_loaded(&acct, &new_id, &target_url);
        self.persist_active_tabs();
        self.render_studio();
    }

    fn close_tab(&mut self, tab_id: &str, close_window_if_last: bool) {
        let Some(acct_path) = self.active_profile_path.clone() else {
            return;
        };
        let Some(acct) = self.accounts.iter().find(|a| a.path == acct_path).cloned() else {
            return;
        };
        let should_close_window = {
            let Some(ref mut state) = self.active_tabs_state else {
                return;
            };
            if state.tabs.len() <= 1 && close_window_if_last {
                true
            } else {
                if let Some(sess) = self.active_tab_views.remove(tab_id) {
                    sess.teardown();
                }
                let removed_idx = state.tabs.iter().position(|t| t.id == tab_id);
                state.tabs.retain(|t| t.id != tab_id);
                if state.tabs.is_empty() {
                    let fresh_id = Uuid::new_v4().to_string();
                    state.tabs.push(TabRecord {
                        id: fresh_id.clone(),
                        url: "https://www.kaggle.com/code".to_string(),
                        title: "Kaggle".to_string(),
                    });
                    state.active_tab_id = fresh_id;
                } else if state.active_tab_id == tab_id {
                    let next_idx = removed_idx.unwrap_or(0).min(state.tabs.len() - 1);
                    state.active_tab_id = state.tabs[next_idx].id.clone();
                }
                false
            }
        };

        if should_close_window {
            if let Some(studio) = &self.studio {
                let win = studio.borrow().window.clone();
                win.performClose(None);
            }
            return;
        }

        if let Some((active_id, active_url)) = self.active_tabs_state.as_ref().and_then(|st| {
            st.tabs
                .iter()
                .find(|t| t.id == st.active_tab_id)
                .map(|t| (t.id.clone(), t.url.clone()))
        }) {
            self.ensure_tab_webview_loaded(&acct, &active_id, &active_url);
        }
        self.persist_active_tabs();
        self.render_studio();
    }

    fn close_active_tab(&mut self) {
        if let Some(tid) = self.active_tabs_state.as_ref().map(|s| s.active_tab_id.clone()) {
            self.close_tab(&tid, true);
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        let next_id = {
            let Some(st) = self.active_tabs_state.as_ref() else {
                return;
            };
            if st.tabs.len() <= 1 {
                return;
            }
            let cur = st.tabs.iter().position(|t| t.id == st.active_tab_id).unwrap_or(0) as isize;
            let len = st.tabs.len() as isize;
            let next = ((cur + delta) % len + len) % len;
            st.tabs[next as usize].id.clone()
        };
        self.select_tab(&next_id);
    }

    fn on_open_new_tab_requested(&mut self, acct_path: &str, url: &str) {
        if self.active_profile_path.as_deref() == Some(acct_path) {
            self.new_tab(Some(url));
        }
    }

    fn select_studio_index(&mut self, idx: usize) {
        if let Some(acct) = self.accounts.get(idx) {
            let p = acct.path.clone();
            self.select_studio_account(&p, None);
        }
    }

    fn toggle_studio_sidebar(&mut self) {
        if let Some(studio) = &self.studio {
            {
                let mut sc = studio.borrow_mut();
                sc.sidebar_visible = !sc.sidebar_visible;
            }
            self.render_studio();
        }
    }

    fn toggle_studio_theme(&mut self) {
        let next = if let Some(studio) = &self.studio {
            studio.borrow().theme.toggled()
        } else {
            StudioTheme::KaggleDark
        };
        let mut settings = load_settings();
        settings.studio_theme = next;
        let _ = save_settings(&settings);
        if let Some(studio) = &self.studio {
            studio.borrow_mut().theme = next;
            self.render_studio();
        }
    }

    fn set_monitor_theme(&mut self, theme: MonitorTheme) {
        let mut settings = load_settings();
        settings.monitor_theme = theme;
        let _ = save_settings(&settings);
        self.monitor
            .borrow_mut()
            .set_theme(self.mtm, &self.popover, theme);
        if !self.popover.isShown() {
            if let Some(btn) = self.status_item.button(self.mtm) {
                self.popover.showRelativeToRect_ofView_preferredEdge(
                    btn.bounds(),
                    &btn,
                    NSRectEdge::MinY,
                );
            }
        }
    }

    fn reload_themes_from_settings(&mut self) {
        let settings = load_settings();
        self.monitor
            .borrow_mut()
            .set_theme(self.mtm, &self.popover, settings.monitor_theme);
        if let Some(studio) = &self.studio {
            studio.borrow_mut().theme = settings.studio_theme;
            if studio.borrow().window.isVisible() {
                self.render_studio();
            }
        }
    }

    fn on_web_session_changed(&mut self, acct_path: &str, tab_id: &str) {
        if self.active_profile_path.as_deref() != Some(acct_path) {
            return;
        }
        let mut metadata_changed = false;
        if let (Some(sess), Some(ref mut state)) = (
            self.active_tab_views.get(tab_id),
            self.active_tabs_state.as_mut(),
        ) {
            let snap = sess.snapshot();
            if let Some(tab) = state.tabs.iter_mut().find(|t| t.id == tab_id) {
                if !snap.current_url.is_empty()
                    && snap.current_url != "about:blank"
                    && tab.url != snap.current_url
                {
                    tab.url = snap.current_url;
                    metadata_changed = true;
                }
                if !snap.page_title.is_empty() && tab.title != snap.page_title {
                    tab.title = snap.page_title;
                    metadata_changed = true;
                }
            }
        }
        if metadata_changed {
            if let (Some(uuid), Some(ref state)) = (self.active_profile_uuid, &self.active_tabs_state) {
                let _ = save_profile_tabs(uuid, state);
            }
        }
        let is_active_tab = self
            .active_tabs_state
            .as_ref()
            .map(|s| s.active_tab_id == tab_id)
            .unwrap_or(false);
        if is_active_tab || metadata_changed {
            self.render_studio();
        }
    }

    fn on_download_finished(&mut self, dl_path: PathBuf) {
        let Some(studio) = &self.studio else { return };
        let name = dl_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download")
            .to_string();
        studio.borrow_mut().download_notice = Some((name, dl_path));
        self.render_studio();
    }

    fn with_active_session<F: FnOnce(&AccountWebSession)>(&self, f: F) {
        if let Some(s) = self.active_session() {
            f(s);
        }
    }

    fn with_active_session_mut<F: FnOnce(&mut AccountWebSession)>(&mut self, f: F) {
        let Some(tid) = self.active_tabs_state.as_ref().map(|s| s.active_tab_id.clone()) else {
            return;
        };
        if let Some(s) = self.active_tab_views.get_mut(&tid) {
            f(s);
        }
    }

    fn copy_active_url(&self) {
        self.with_active_session(|s| {
            let url = s.snapshot().current_url;
            let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
            pb.clearContents();
            let ns = NSString::from_str(&url);
            pb.setString_forType(&ns, unsafe { objc2_app_kit::NSPasteboardTypeString });
        });
    }

    fn open_active_external(&self) {
        self.with_active_session(|s| {
            let url_str = s.snapshot().current_url;
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url_str)) {
                let ws = NSWorkspace::sharedWorkspace();
                ws.openURL(&url);
            }
        });
    }

    fn add_account_dialog(&mut self) {
        let app = NSApplication::sharedApplication(self.mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        let panel = NSOpenPanel::openPanel(self.mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setTitle(Some(&NSString::from_str("Select kaggle.json Credential File")));
        panel.setPrompt(Some(&NSString::from_str("Add Account")));
        if let Some(json_ut) = UTType::typeWithFilenameExtension(&NSString::from_str("json")) {
            let types = NSArray::from_retained_slice(&[json_ut]);
            let _: () = unsafe { msg_send![&*panel, setAllowedContentTypes: &*types] };
        }

        let resp = panel.runModal();
        if resp == NSModalResponseOK {
            if let Some(url) = panel.URL() {
                if let Some(path_ns) = url.path() {
                    let path_buf = PathBuf::from(path_ns.to_string());
                    match add_account_file(&path_buf, None) {
                        Ok(new_acct) => {
                            let new_path = new_acct.path.clone();
                            self.accounts = load_accounts();
                            self.trigger_refresh(false);
                            if self.studio.is_some() {
                                self.open_studio(Some(new_path), None);
                            }
                        }
                        Err(e) => {
                            let alert = objc2_app_kit::NSAlert::new(self.mtm);
                            alert.setMessageText(&NSString::from_str("Could Not Add Kaggle Account"));
                            alert.setInformativeText(&NSString::from_str(&e));
                            alert.runModal();
                        }
                    }
                }
            }
        }
    }

    fn remove_account(&mut self, acct: AccountConfig) {
        let _ = remove_account_by_path(&acct.path);
        delete_profile_tabs(acct.profile_uuid());
        if self.active_profile_path.as_deref() == Some(acct.path.as_str()) {
            self.teardown_all_active_tab_views();
            self.active_profile_path = None;
            self.active_profile_uuid = None;
            self.active_tabs_state = None;
        }
        self.accounts = load_accounts();
        self.snapshots.retain(|s| s.path != acct.path);
        self.trigger_refresh(false);
    }

    fn reorder_accounts(&mut self, from_idx: usize, to_idx: usize) {
        if let Ok(updated) = persist_reorder_accounts(from_idx, to_idx) {
            self.accounts = updated;
            let mut ordered_snaps = Vec::with_capacity(self.accounts.len());
            for (i, acc) in self.accounts.iter().enumerate() {
                if let Some(pos) = self.snapshots.iter().position(|s| s.path == acc.path) {
                    let mut snap = self.snapshots.remove(pos);
                    snap.index = i + 1;
                    ordered_snaps.push(snap);
                }
            }
            ordered_snaps.extend(self.snapshots.drain(..));
            self.snapshots = ordered_snaps;
            self.sync_views();
        }
    }

    fn toggle_autostart(&mut self) {
        let plist_path = launch_agent_path();
        if plist_path.exists() {
            let _ = std::process::Command::new("/bin/launchctl")
                .args(["unload", &plist_path.to_string_lossy()])
                .status();
            let _ = std::fs::remove_file(&plist_path);
        } else {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| "/Applications/Kaggle Studio.app/Contents/MacOS/KaggleStudio".to_string());
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.ivan.kagglebar</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>--background</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
</dict>
</plist>
"#
            );
            if let Some(dir) = plist_path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&plist_path, plist).is_ok() {
                let _ = std::process::Command::new("/bin/launchctl")
                    .args(["load", &plist_path.to_string_lossy()])
                    .status();
            }
        }
        self.sync_views();
    }

    fn on_window_closed(&mut self) {
        // Persist active profile's tabs to disk and destroy ALL WKWebViews so background
        // menu bar mode uses 0 WebKit.WebContent processes!
        self.teardown_all_active_tab_views();
        self.active_profile_path = None;
        self.active_profile_uuid = None;
        self.active_tabs_state = None;
        crate::objc_helpers::clear_callback_scope(crate::objc_helpers::CallbackScope::Studio);
        let app = NSApplication::sharedApplication(self.mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }

    fn on_window_resized(&self) {
        self.render_studio();
    }

    fn handle_deep_link(&mut self, url_str: &str) {
        let Ok(parsed) = url::Url::parse(url_str) else { return };
        if parsed.scheme() != "kagglestudio" {
            return;
        }
        let mut target_acct: Option<String> = None;
        let mut target_url: Option<String> = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "account" | "a" => {
                    let q = v.to_lowercase();
                    if let Some(snap) = self.snapshots.iter().find(|s| {
                        s.username.to_lowercase() == q
                            || s.label.to_lowercase() == q
                            || s.path.to_lowercase() == q
                    }) {
                        target_acct = Some(snap.path.clone());
                    } else if let Some(found) = self.accounts.iter().find(|a| {
                        a.label.to_lowercase() == q || a.path.to_lowercase() == q
                    }) {
                        target_acct = Some(found.path.clone());
                    }
                }
                "url" => {
                    target_url = Some(v.to_string());
                }
                _ => {}
            }
        }
        self.open_studio(target_acct, target_url);
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = std::cell::Cell<bool>]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    impl AppDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Retained<Self> {
            let this = this.set_ivars(std::cell::Cell::new(false));
            unsafe { msg_send![super(this), init] }
        }
    }

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, _notification: &NSNotification) {
            let mtm = MainThreadMarker::from(self);
            let start_background = self.ivars().get();
            if !check_single_instance_or_forward(start_background) {
                let app = NSApplication::sharedApplication(mtm);
                app.terminate(None);
                return;
            }
            AppState::init(mtm, start_background);
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn application_should_handle_reopen(
            &self,
            _sender: &NSApplication,
            has_visible_windows: bool,
        ) -> bool {
            if !has_visible_windows {
                with_app(|st| st.open_studio(None, None));
            }
            true
        }

        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            for i in 0..urls.count() {
                let u = urls.objectAtIndex(i);
                if let Some(s) = u.absoluteString() {
                    let link = s.to_string();
                    with_app(|st| st.handle_deep_link(&link));
                }
            }
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            if APP_STATE.with(|c| c.borrow().is_some()) {
                with_app(|st| st.persist_active_tabs());
                let sock = studio_socket_path();
                let _ = std::fs::remove_file(sock);
            }
        }
    }
);

impl AppDelegate {
    pub fn new(mtm: MainThreadMarker, start_background: bool) -> Retained<Self> {
        let obj: Retained<Self> = unsafe { msg_send![mtm.alloc::<Self>(), init] };
        obj.ivars().set(start_background);
        obj
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct StudioWinDelegate;

    unsafe impl NSObjectProtocol for StudioWinDelegate {}

    unsafe impl NSWindowDelegate for StudioWinDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            with_app(|st| st.on_window_closed());
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            with_app(|st| st.on_window_resized());
        }
    }
);

impl StudioWinDelegate {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![mtm.alloc::<Self>(), init] }
    }
}

fn reveal_in_finder(raw_path: &str) {
    let expanded = kaggle_core::config::expand_tilde(raw_path);
    let url = NSURL::fileURLWithPath(&NSString::from_str(&expanded.to_string_lossy()));
    let arr = NSArray::from_retained_slice(&[url]);
    let ws = NSWorkspace::sharedWorkspace();
    ws.activateFileViewerSelectingURLs(&arr);
}

fn setup_main_menu(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let main_menu = NSMenu::new(mtm);

    // App Menu
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    add_std_item(mtm, &app_menu, "Open Studio", sel!(handleAction:), "0", 0, Some(Box::new(|| {
        with_app(|st| st.open_studio(None, None));
    })));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let hide_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Hide Kaggle Studio"),
            Some(sel!(hide:)),
            &NSString::from_str("h"),
        )
    };
    app_menu.addItem(&hide_item);
    let quit_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Quit Kaggle Studio"),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        )
    };
    app_menu.addItem(&quit_item);
    app_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_item);

    // Edit Menu (standard responder chain so WKWebView copy/paste/undo work)
    let edit_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Edit"));
    unsafe {
        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
        ] {
            let it = NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            );
            edit_menu.addItem(&it);
        }
    }
    edit_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_item);

    // View & Navigation Menu
    let view_item = NSMenuItem::new(mtm);
    let view_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("View"));
    add_std_item(mtm, &view_menu, "New Tab", sel!(handleAction:), "t", 0, Some(Box::new(|| {
        with_app(|st| st.new_tab(None));
    })));
    add_std_item(mtm, &view_menu, "Close Tab", sel!(handleAction:), "w", 0, Some(Box::new(|| {
        with_app(|st| st.close_active_tab());
    })));
    add_std_item(mtm, &view_menu, "Previous Tab", sel!(handleAction:), "{", 0, Some(Box::new(|| {
        with_app(|st| st.cycle_tab(-1));
    })));
    add_std_item(mtm, &view_menu, "Next Tab", sel!(handleAction:), "}", 0, Some(Box::new(|| {
        with_app(|st| st.cycle_tab(1));
    })));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_std_item(mtm, &view_menu, "Toggle Sidebar", sel!(handleAction:), "b", 0, Some(Box::new(|| {
        with_app(|st| st.toggle_studio_sidebar());
    })));
    add_std_item(mtm, &view_menu, "Reload Page", sel!(handleAction:), "r", 0, Some(Box::new(|| {
        with_app(|st| st.with_active_session(|s| s.reload_or_stop()));
    })));
    add_std_item(mtm, &view_menu, "Back", sel!(handleAction:), "[", 0, Some(Box::new(|| {
        with_app(|st| st.with_active_session(|s| s.go_back()));
    })));
    add_std_item(mtm, &view_menu, "Forward", sel!(handleAction:), "]", 0, Some(Box::new(|| {
        with_app(|st| st.with_active_session(|s| s.go_forward()));
    })));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    for idx in 0..9usize {
        let key = format!("{}", idx + 1);
        let title = format!("Switch to Account {}", idx + 1);
        add_std_item(
            mtm,
            &view_menu,
            &title,
            sel!(handleAction:),
            &key,
            0,
            Some(Box::new(move || {
                with_app(|st| st.select_studio_index(idx));
            })),
        );
    }
    view_item.setSubmenu(Some(&view_menu));
    main_menu.addItem(&view_item);

    // Window Menu
    let win_item = NSMenuItem::new(mtm);
    let win_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Window"));
    unsafe {
        let min_it = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Minimize"),
            Some(sel!(performMiniaturize:)),
            &NSString::from_str("m"),
        );
        win_menu.addItem(&min_it);
    }
    win_item.setSubmenu(Some(&win_menu));
    main_menu.addItem(&win_item);

    app.setMainMenu(Some(&main_menu));
}

fn add_std_item(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    title: &str,
    _sel: objc2::runtime::Sel,
    key: &str,
    _mods: usize,
    cb: Option<Box<dyn FnMut()>>,
) {
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            Some(sel!(handleAction:)),
            &NSString::from_str(key),
        )
    };
    if let Some(mut c) = cb {
        let tag = register_callback(move || c());
        unsafe {
            it.setTarget(Some(&ActionDispatcher::shared(mtm)));
        }
        it.setTag(tag);
    }
    menu.addItem(&it);
}

pub fn check_single_instance_or_forward(start_background: bool) -> bool {
    let bid = NSString::from_str("com.ivan.kagglestudio");
    let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(&bid);
    let my_pid = std::process::id() as i32;
    let mut other_exists = false;
    for i in 0..running.count() {
        let app = running.objectAtIndex(i);
        if app.processIdentifier() != my_pid {
            other_exists = true;
            break;
        }
    }
    if !other_exists {
        return true; // Continue launching
    }

    if !start_background {
        let sock = studio_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let _ = stream.write_all(b"{\"action\":\"open_studio\"}\n");
            let _ = stream.flush();
        }
    }
    false
}
