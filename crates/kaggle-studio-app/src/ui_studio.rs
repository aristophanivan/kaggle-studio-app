use crate::objc_helpers::{
    make_flat_button, make_label, ns_color, register_callback, set_bg, set_label_align_right,
    sf_image, style_box, with_callback_scope, ActionDispatcher, CallbackScope, DraggableCardView,
    FlippedView,
};
use crate::web_workspace::AccountWebSession;
use chrono::{DateTime, Utc};
use kaggle_core::config::{AccountConfig, ProfileTabsState};
use kaggle_core::models::{format_elapsed, format_hours_minutes, AcceleratorQuota, AccountSnapshot};
use kaggle_core::theme::{Rgba, StudioTheme, ThemePalette};
use objc2::rc::Retained;
use objc2::sel;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSImageView, NSMenu, NSMenuItem, NSScreen,
    NSScrollView, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

const SIDEBAR_WIDTH: f64 = 248.0;
const TOPBAR_HEIGHT: f64 = 42.0;
const TABBAR_HEIGHT: f64 = 32.0;

#[derive(Clone)]
pub struct StudioActions {
    pub on_select_account: Rc<dyn Fn(String, Option<String>)>,
    pub on_select_tab: Rc<dyn Fn(String)>,
    pub on_new_tab: Rc<dyn Fn()>,
    pub on_close_tab: Rc<dyn Fn(String)>,
    pub on_add_account: Rc<dyn Fn()>,
    pub on_remove_account: Rc<dyn Fn(AccountConfig)>,
    pub on_reorder_accounts: Rc<dyn Fn(usize, usize)>,
    pub on_refresh_api: Rc<dyn Fn()>,
    pub on_toggle_sidebar: Rc<dyn Fn()>,
    pub on_toggle_theme: Rc<dyn Fn()>,
    pub on_nav_back: Rc<dyn Fn()>,
    pub on_nav_forward: Rc<dyn Fn()>,
    pub on_nav_reload: Rc<dyn Fn()>,
    pub on_go_login: Rc<dyn Fn()>,
    pub on_copy_url: Rc<dyn Fn()>,
    pub on_open_external: Rc<dyn Fn()>,
    pub on_reset_cookies: Rc<dyn Fn()>,
    pub on_reveal_download: Rc<dyn Fn(PathBuf)>,
}

pub struct StudioWindowController {
    pub window: Retained<NSWindow>,
    root_view: Retained<FlippedView>,
    sidebar_view: Retained<FlippedView>,
    main_view: Retained<FlippedView>,
    topbar_view: Retained<FlippedView>,
    tabbar_view: Retained<FlippedView>,
    web_host_view: Retained<FlippedView>,
    progress_bar: Retained<FlippedView>,
    pub theme: StudioTheme,
    pub sidebar_visible: bool,
    pub selected_path: String,
    pub accounts: Vec<AccountConfig>,
    pub snapshots: Vec<AccountSnapshot>,
    pub is_refreshing: bool,
    pub last_updated: Option<DateTime<Utc>>,
    pub download_notice: Option<(String, PathBuf)>,
    timer_labels: RefCell<Vec<(Retained<NSTextField>, Option<DateTime<Utc>>)>>,
    actions: StudioActions,
}

impl StudioWindowController {
    pub fn new(
        mtm: MainThreadMarker,
        initial_theme: StudioTheme,
        accounts: Vec<AccountConfig>,
        actions: StudioActions,
    ) -> Rc<RefCell<Self>> {
        let initial_frame = NSScreen::mainScreen(mtm)
            .map(|s| s.visibleFrame())
            .unwrap_or_else(|| NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)));

        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;

        let win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                initial_frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        win.setTitle(&NSString::from_str("Kaggle Studio"));
        win.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
        win.setTitlebarAppearsTransparent(true);
        win.setMinSize(NSSize::new(920.0, 600.0));
        unsafe {
            win.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
            win.setReleasedWhenClosed(false);
        }
        win.setFrameAutosaveName(&NSString::from_str("KaggleStudioMainWindow"));

        let bounds = win
            .contentView()
            .map(|v| v.bounds())
            .unwrap_or_else(|| NSRect::new(NSPoint::new(0.0, 0.0), initial_frame.size));

        let root = FlippedView::new(mtm, bounds);
        unsafe {
            root.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
        }
        let sidebar = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH, bounds.size.height)));
        unsafe {
            sidebar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        }
        let main = FlippedView::new(
            mtm,
            NSRect::new(
                NSPoint::new(SIDEBAR_WIDTH, 0.0),
                NSSize::new(bounds.size.width - SIDEBAR_WIDTH, bounds.size.height),
            ),
        );
        unsafe {
            main.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
        }

        let topbar = FlippedView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(main.bounds().size.width, TOPBAR_HEIGHT)),
        );
        topbar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        let tabbar = FlippedView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, TOPBAR_HEIGHT), NSSize::new(main.bounds().size.width, TABBAR_HEIGHT)),
        );
        tabbar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        let top_total = TOPBAR_HEIGHT + TABBAR_HEIGHT;
        let web_host = FlippedView::new(
            mtm,
            NSRect::new(
                NSPoint::new(0.0, top_total),
                NSSize::new(main.bounds().size.width, main.bounds().size.height - top_total),
            ),
        );
        web_host.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );

        let progress = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, top_total), NSSize::new(0.0, 2.0)));

        main.addSubview(&topbar);
        main.addSubview(&tabbar);
        main.addSubview(&web_host);
        main.addSubview(&progress);
        root.addSubview(&sidebar);
        root.addSubview(&main);
        win.setContentView(Some(&root));

        let selected_path = accounts.first().map(|a| a.path.clone()).unwrap_or_default();
        let ctrl = Rc::new(RefCell::new(Self {
            window: win,
            root_view: root,
            sidebar_view: sidebar,
            main_view: main,
            topbar_view: topbar,
            tabbar_view: tabbar,
            web_host_view: web_host,
            progress_bar: progress,
            theme: initial_theme,
            sidebar_visible: true,
            selected_path,
            accounts,
            snapshots: Vec::new(),
            is_refreshing: true,
            last_updated: None,
            download_notice: None,
            timer_labels: RefCell::new(Vec::new()),
            actions,
        }));
        ctrl.borrow().apply_theme_chrome();
        ctrl
    }

    pub fn apply_theme_chrome(&self) {
        let pal = self.theme.palette();
        let app_name = unsafe {
            if pal.is_dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(app) = NSAppearance::appearanceNamed(app_name) {
            self.window.setAppearance(Some(&app));
        }
        self.window.setBackgroundColor(Some(&ns_color(pal.canvas)));
        set_bg(&self.root_view, pal.canvas);
        set_bg(&self.sidebar_view, pal.sidebar);
        set_bg(&self.main_view, pal.canvas);
        set_bg(&self.topbar_view, pal.canvas);
        set_bg(&self.tabbar_view, pal.sidebar);
        set_bg(&self.web_host_view, pal.canvas);
    }

    pub fn detach_webview(&self) {
        let subs = self.web_host_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
    }

    pub fn tick_timers(&self) {
        let now = Utc::now();
        for (lbl, started_at) in self.timer_labels.borrow().iter() {
            lbl.setStringValue(&NSString::from_str(&format_elapsed(*started_at, now)));
        }
    }

    pub fn attach_webview(&self, session: &AccountWebSession) {
        let wv = &session.web_view;
        let current_sv = unsafe { wv.superview() };
        if current_sv.as_deref() == Some(&*self.web_host_view) {
            return;
        }
        let subs = self.web_host_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
        wv.setFrame(self.web_host_view.bounds());
        unsafe {
            wv.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
        }
        self.web_host_view.addSubview(wv);
    }

    pub fn render(
        &self,
        mtm: MainThreadMarker,
        active_session: Option<&AccountWebSession>,
        tabs_state: Option<&ProfileTabsState>,
    ) {
        with_callback_scope(CallbackScope::Studio, || {
            self.render_inner(mtm, active_session, tabs_state);
        });
    }

    fn render_inner(
        &self,
        mtm: MainThreadMarker,
        active_session: Option<&AccountWebSession>,
        tabs_state: Option<&ProfileTabsState>,
    ) {
        let pal = self.theme.palette();
        self.apply_theme_chrome();
        self.timer_labels.borrow_mut().clear();

        let total_bounds = self.root_view.bounds();
        let total_w = total_bounds.size.width;
        let total_h = total_bounds.size.height;

        if self.sidebar_visible {
            self.sidebar_view.setHidden(false);
            self.sidebar_view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH, total_h)));
            self.main_view.setFrame(NSRect::new(
                NSPoint::new(SIDEBAR_WIDTH, 0.0),
                NSSize::new((total_w - SIDEBAR_WIDTH).max(400.0), total_h),
            ));
            self.render_sidebar(mtm, &pal, total_h);
        } else {
            self.sidebar_view.setHidden(true);
            self.main_view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(total_w, total_h)));
        }

        let main_w = self.main_view.bounds().size.width;
        let main_h = self.main_view.bounds().size.height;
        self.topbar_view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(main_w, TOPBAR_HEIGHT)));
        self.render_topbar(mtm, &pal, main_w, active_session);

        self.tabbar_view.setFrame(NSRect::new(
            NSPoint::new(0.0, TOPBAR_HEIGHT),
            NSSize::new(main_w, TABBAR_HEIGHT),
        ));
        self.render_tabbar(mtm, &pal, main_w, tabs_state);

        // Web host below topbar + tabbar + optional sign-in banner
        let mut content_y = TOPBAR_HEIGHT + TABBAR_HEIGHT;
        if let Some(sess) = active_session {
            let snap = sess.snapshot();
            if snap.is_web_signed_in == Some(false) && !snap.current_url.contains("/account/login") {
                let banner_h = 32.0;
                self.render_signin_banner(mtm, &pal, main_w, content_y, banner_h, sess);
                content_y += banner_h + 1.0;
            } else {
                self.remove_signin_banner();
            }
        } else {
            self.remove_signin_banner();
        }

        self.web_host_view.setFrame(NSRect::new(
            NSPoint::new(0.0, content_y),
            NSSize::new(main_w, (main_h - content_y).max(100.0)),
        ));
        if let Some(sess) = active_session {
            self.attach_webview(sess);
            let s = sess.snapshot();
            if s.is_loading {
                self.progress_bar.setHidden(false);
                let pw = (main_w * s.estimated_progress.max(0.08)).min(main_w);
                self.progress_bar.setFrame(NSRect::new(NSPoint::new(0.0, content_y), NSSize::new(pw, 2.0)));
                set_bg(&self.progress_bar, pal.accent);
            } else {
                self.progress_bar.setHidden(true);
            }
        } else {
            self.detach_webview();
            self.progress_bar.setHidden(true);
        }
    }

    fn render_tabbar(
        &self,
        mtm: MainThreadMarker,
        pal: &ThemePalette,
        main_w: f64,
        tabs_state: Option<&ProfileTabsState>,
    ) {
        let subs = self.tabbar_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
        set_bg(&self.tabbar_view, pal.sidebar);

        let bottom_border = FlippedView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, TABBAR_HEIGHT - 1.0), NSSize::new(main_w, 1.0)),
        );
        set_bg(&bottom_border, pal.border);
        self.tabbar_view.addSubview(&bottom_border);

        let Some(state) = tabs_state else {
            return;
        };

        let plus_w = 26.0;
        let pad_x = 8.0;
        let gap = 4.0;
        let avail_w = (main_w - pad_x * 2.0 - plus_w - gap).max(120.0);
        let count = state.tabs.len().max(1);
        let tab_w = ((avail_w - gap * (count.saturating_sub(1) as f64)) / (count as f64)).clamp(84.0, 210.0);

        let mut x = pad_x;
        for tab in &state.tabs {
            if x + 60.0 > main_w - plus_w - pad_x {
                break;
            }
            let is_active = tab.id == state.active_tab_id;
            let pill = FlippedView::new(
                mtm,
                NSRect::new(NSPoint::new(x, 4.0), NSSize::new(tab_w, TABBAR_HEIGHT - 8.0)),
            );
            style_box(
                &pill,
                if is_active { pal.card_active } else { pal.card },
                6.0,
                Some((
                    if is_active {
                        Rgba { a: 0.55, ..pal.accent }
                    } else {
                        pal.border
                    },
                    1.0,
                )),
            );

            // Title text (strip trailing " | Kaggle" for cleaner tab labels)
            let raw_title = tab.title.trim();
            let clean_title = raw_title
                .strip_suffix(" | Kaggle")
                .or_else(|| raw_title.strip_suffix(" - Kaggle"))
                .unwrap_or(raw_title);
            let display_title = if clean_title.is_empty() { "Kaggle" } else { clean_title };

            let close_w = 18.0;
            let title_w = (tab_w - close_w - 14.0).max(32.0);
            let lbl = make_label(
                mtm,
                display_title,
                11.0,
                if is_active { "semibold" } else { "regular" },
                if is_active { pal.text_primary } else { pal.text_secondary },
                false,
            );
            lbl.setFrame(NSRect::new(NSPoint::new(8.0, 4.0), NSSize::new(title_w, 15.0)));
            pill.addSubview(&lbl);

            // Click overlay for selecting tab
            let tid_sel = tab.id.clone();
            let cb_sel = self.actions.on_select_tab.clone();
            let sel_btn = make_flat_button(
                mtm,
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(tab_w - close_w - 4.0, TABBAR_HEIGHT - 8.0)),
                "",
                move || cb_sel(tid_sel.clone()),
            );
            sel_btn.setToolTip(Some(&NSString::from_str(&format!("{display_title}\n{}", tab.url))));
            pill.addSubview(&sel_btn);

            // Close button (×)
            let tid_close = tab.id.clone();
            let cb_close = self.actions.on_close_tab.clone();
            let close_btn = make_flat_button(
                mtm,
                NSRect::new(NSPoint::new(tab_w - close_w - 3.0, 3.0), NSSize::new(close_w, 18.0)),
                "",
                move || cb_close(tid_close.clone()),
            );
            if let Some(img) = sf_image("xmark", 8.5, Some(pal.text_muted)) {
                close_btn.setImage(Some(&img));
                close_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
            }
            close_btn.setContentTintColor(Some(&ns_color(pal.text_muted)));
            close_btn.setToolTip(Some(&NSString::from_str("Close Tab (⌘W)")));
            pill.addSubview(&close_btn);

            self.tabbar_view.addSubview(&pill);
            x += tab_w + gap;
        }

        // New tab (+) button
        let plus_box = FlippedView::new(
            mtm,
            NSRect::new(NSPoint::new(x, 5.0), NSSize::new(22.0, 22.0)),
        );
        style_box(&plus_box, pal.pill, 5.0, None);
        let cb_new = self.actions.on_new_tab.clone();
        let plus_btn = make_flat_button(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(22.0, 22.0)),
            "",
            move || cb_new(),
        );
        if let Some(img) = sf_image("plus", 10.5, Some(pal.text_secondary)) {
            plus_btn.setImage(Some(&img));
            plus_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        plus_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        plus_btn.setToolTip(Some(&NSString::from_str("New Tab (⌘T)")));
        plus_box.addSubview(&plus_btn);
        self.tabbar_view.addSubview(&plus_box);
    }

    fn remove_signin_banner(&self) {
        let subs = self.main_view.subviews();
        let p_top = &**self.topbar_view as *const NSView;
        let p_tab = &**self.tabbar_view as *const NSView;
        let p_web = &**self.web_host_view as *const NSView;
        let p_prog = &**self.progress_bar as *const NSView;
        for i in (0..subs.count()).rev() {
            let v = subs.objectAtIndex(i);
            let pv = &*v as *const NSView;
            if pv != p_top && pv != p_tab && pv != p_web && pv != p_prog {
                v.removeFromSuperview();
            }
        }
    }

    fn render_signin_banner(
        &self,
        mtm: MainThreadMarker,
        pal: &ThemePalette,
        main_w: f64,
        y: f64,
        h: f64,
        _sess: &AccountWebSession,
    ) {
        self.remove_signin_banner();
        let banner = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, y), NSSize::new(main_w, h)));
        unsafe {
            banner.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        }
        set_bg(&banner, pal.card);

        let name = self
            .snapshots
            .iter()
            .find(|s| s.path == self.selected_path)
            .map(|s| s.username.as_str())
            .unwrap_or("account");
        let msg = format!(
            "Web session for {name} isn't signed in yet (API keys only read quotas/kernels). Sign in once — this tab keeps its own session."
        );
        let lbl = make_label(mtm, &msg, 11.0, "regular", pal.text_secondary, false);
        lbl.setFrame(NSRect::new(NSPoint::new(14.0, 8.0), NSSize::new((main_w - 110.0).max(120.0), 16.0)));
        banner.addSubview(&lbl);

        let sign_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(main_w - 82.0, 5.0), NSSize::new(68.0, 22.0)));
        style_box(&sign_box, pal.amber, 11.0, None);
        let cb_login = self.actions.on_go_login.clone();
        let sign_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(68.0, 22.0)), "Sign In", move || {
            cb_login();
        });
        sign_btn.setFont(Some(&crate::objc_helpers::font(11.0, "semibold")));
        sign_btn.setContentTintColor(Some(&ns_color(pal.badge_fg)));
        sign_box.addSubview(&sign_btn);
        banner.addSubview(&sign_box);

        let div = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, h - 1.0), NSSize::new(main_w, 1.0)));
        set_bg(&div, pal.border);
        banner.addSubview(&div);

        self.main_view.addSubview(&banner);
    }

    fn render_sidebar(&self, mtm: MainThreadMarker, pal: &ThemePalette, total_h: f64) {
        let subs = self.sidebar_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
        set_bg(&self.sidebar_view, pal.sidebar);

        // Right border line
        let rborder = FlippedView::new(mtm, NSRect::new(NSPoint::new(SIDEBAR_WIDTH - 1.0, 0.0), NSSize::new(1.0, total_h)));
        set_bg(&rborder, pal.border);
        self.sidebar_view.addSubview(&rborder);

        // Top header aligned with traffic lights
        if let Some(img) = sf_image("sparkles", 11.5, Some(pal.accent)) {
            let iv = NSImageView::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(78.0, 14.0), NSSize::new(14.0, 14.0)),
            );
            iv.setImage(Some(&img));
            iv.setContentTintColor(Some(&ns_color(pal.accent)));
            self.sidebar_view.addSubview(&iv);
        }
        let title = make_label(mtm, "Kaggle Studio", 12.5, "semibold", pal.text_primary, false);
        title.setFrame(NSRect::new(NSPoint::new(96.0, 13.0), NSSize::new(110.0, 17.0)));
        self.sidebar_view.addSubview(&title);

        let running_count: usize = self.snapshots.iter().map(|s| s.active_kernels.len()).sum();
        if running_count > 0 {
            let badge = FlippedView::new(mtm, NSRect::new(NSPoint::new(SIDEBAR_WIDTH - 36.0, 12.0), NSSize::new(24.0, 18.0)));
            style_box(&badge, Rgba { a: 0.16, ..pal.green }, 9.0, None);
            let blbl = make_label(mtm, &running_count.to_string(), 10.0, "bold", pal.green, true);
            blbl.setAlignment(objc2_app_kit::NSTextAlignment::Center);
            blbl.setFrame(NSRect::new(NSPoint::new(0.0, 2.0), NSSize::new(24.0, 14.0)));
            badge.addSubview(&blbl);
            self.sidebar_view.addSubview(&badge);
        }

        let div1 = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, TOPBAR_HEIGHT), NSSize::new(SIDEBAR_WIDTH - 1.0, 1.0)));
        set_bg(&div1, pal.border);
        self.sidebar_view.addSubview(&div1);

        // Scrollable Accounts List (NO redundant Workspace links!)
        let footer_h = 34.0;
        let scroll_h = (total_h - TOPBAR_HEIGHT - 1.0 - footer_h - 1.0).max(80.0);
        let doc = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH - 1.0, 100.0)));
        set_bg(&doc, pal.sidebar);

        let mut y = 12.0;
        let sec_lbl = make_label(mtm, "ACCOUNTS", 10.0, "bold", pal.text_muted, false);
        sec_lbl.setFrame(NSRect::new(NSPoint::new(14.0, y + 1.0), NSSize::new(120.0, 14.0)));
        doc.addSubview(&sec_lbl);

        // + button
        let add_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(SIDEBAR_WIDTH - 56.0, y - 1.0), NSSize::new(18.0, 18.0)));
        style_box(&add_box, pal.pill, 4.0, None);
        let cb_add = self.actions.on_add_account.clone();
        let add_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(18.0, 18.0)), "", move || cb_add());
        if let Some(img) = sf_image("plus", 10.5, Some(pal.text_secondary)) {
            add_btn.setImage(Some(&img));
            add_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        add_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        add_btn.setToolTip(Some(&NSString::from_str("Add Kaggle Account JSON")));
        add_box.addSubview(&add_btn);
        doc.addSubview(&add_box);

        // Refresh button
        let cb_ref = self.actions.on_refresh_api.clone();
        let ref_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(SIDEBAR_WIDTH - 32.0, y - 1.0), NSSize::new(18.0, 18.0)), "", move || cb_ref());
        if let Some(img) = sf_image("arrow.clockwise", 10.5, Some(pal.text_muted)) {
            ref_btn.setImage(Some(&img));
            ref_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        ref_btn.setContentTintColor(Some(&ns_color(if self.is_refreshing { pal.accent } else { pal.text_muted })));
        ref_btn.setToolTip(Some(&NSString::from_str("Refresh quotas and kernels")));
        doc.addSubview(&ref_btn);

        y += 24.0;

        let card_w = SIDEBAR_WIDTH - 25.0;
        let rects: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
        let total = self.accounts.len();
        for (idx, acc) in self.accounts.iter().enumerate() {
            let snap = self.snapshots.iter().find(|s| s.path == acc.path);
            let card = self.build_sidebar_account_card(mtm, idx, total, acc, snap, card_w, pal, rects.clone());
            let ch = card.frame().size.height;
            card.setFrame(NSRect::new(NSPoint::new(12.0, y), NSSize::new(card_w, ch)));
            rects.borrow_mut().push((y, y + ch));
            doc.addSubview(&card);
            y += ch + 8.0;
        }
        y += 8.0;
        doc.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH - 1.0, y)));

        let scroll = NSScrollView::initWithFrame(
            mtm.alloc(),
            NSRect::new(NSPoint::new(0.0, TOPBAR_HEIGHT + 1.0), NSSize::new(SIDEBAR_WIDTH - 1.0, scroll_h)),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(y > scroll_h);
        scroll.setDocumentView(Some(&doc));
        self.sidebar_view.addSubview(&scroll);

        // Footer
        let fy = total_h - footer_h;
        let div2 = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, fy - 1.0), NSSize::new(SIDEBAR_WIDTH - 1.0, 1.0)));
        set_bg(&div2, pal.border);
        self.sidebar_view.addSubview(&div2);

        let fdot = FlippedView::new(mtm, NSRect::new(NSPoint::new(12.0, fy + 14.0), NSSize::new(6.0, 6.0)));
        style_box(&fdot, if running_count > 0 { pal.green } else { pal.text_muted }, 3.0, None);
        self.sidebar_view.addSubview(&fdot);

        let total_gpu_secs: f64 = self
            .snapshots
            .iter()
            .map(|s| s.quota.as_ref().and_then(|q| q.gpu.as_ref()).map(|g| g.remaining_seconds()).unwrap_or(0.0))
            .sum();
        let pool_str = format!("GPU Pool: {}", format_hours_minutes(total_gpu_secs));
        let pool_lbl = make_label(mtm, &pool_str, 11.0, "medium", pal.text_secondary, true);
        pool_lbl.setFrame(NSRect::new(NSPoint::new(23.0, fy + 10.0), NSSize::new(150.0, 15.0)));
        self.sidebar_view.addSubview(&pool_lbl);

        if let Some(dt) = self.last_updated {
            let local: chrono::DateTime<chrono::Local> = dt.into();
            let t_lbl = make_label(mtm, &local.format("%H:%M").to_string(), 10.0, "regular", pal.text_muted, true);
            set_label_align_right(&t_lbl);
            t_lbl.setFrame(NSRect::new(NSPoint::new(SIDEBAR_WIDTH - 62.0, fy + 10.0), NSSize::new(50.0, 14.0)));
            self.sidebar_view.addSubview(&t_lbl);
        }
    }

    fn build_sidebar_account_card(
        &self,
        mtm: MainThreadMarker,
        idx: usize,
        total: usize,
        acc: &AccountConfig,
        snap: Option<&AccountSnapshot>,
        w: f64,
        pal: &ThemePalette,
        rects: Rc<RefCell<Vec<(f64, f64)>>>,
    ) -> Retained<DraggableCardView> {
        let is_selected = self.selected_path == acc.path;
        let sel_path = acc.path.clone();
        let cb_sel = self.actions.on_select_account.clone();
        let card = DraggableCardView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, 80.0)),
            idx,
            rects,
            Some(Rc::new(move || cb_sel(sel_path.clone(), None))),
            self.actions.on_reorder_accounts.clone(),
        );
        let avatar_col = match idx % 3 {
            0 => pal.accent,
            1 => if pal.is_dark { Rgba::hex(0x818CF8, 1.0) } else { Rgba::hex(0x4F46E5, 1.0) },
            _ => pal.green,
        };
        let border_col = if is_selected {
            Rgba { a: 0.65, ..avatar_col }
        } else {
            pal.border
        };
        style_box(&card, if is_selected { pal.card_active } else { pal.card }, 9.0, Some((border_col, 1.0)));

        // Context menu
        let ctx = NSMenu::new(mtm);
        let dispatcher = ActionDispatcher::shared(mtm);
        let add_ctx = |title: &str, cb: Box<dyn FnMut()>| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(sel!(handleAction:)),
                    &NSString::from_str(""),
                )
            };
            let tag = register_callback(cb);
            unsafe {
                item.setTarget(Some(&dispatcher));
                item.setTag(tag);
            }
            ctx.addItem(&item);
        };
        if idx > 0 {
            let cb_up = self.actions.on_reorder_accounts.clone();
            add_ctx("Move Up", Box::new(move || cb_up(idx, idx - 1)));
        }
        if idx + 1 < total {
            let cb_dn = self.actions.on_reorder_accounts.clone();
            add_ctx("Move Down", Box::new(move || cb_dn(idx, idx + 1)));
        }
        if idx > 0 || idx + 1 < total {
            ctx.addItem(&NSMenuItem::separatorItem(mtm));
        }
        let acc_rm = acc.clone();
        let cb_rm = self.actions.on_remove_account.clone();
        add_ctx("Remove Account", Box::new(move || cb_rm(acc_rm.clone())));
        unsafe { card.setMenu(Some(&ctx)) };

        let username = snap.map(|s| s.username.as_str()).unwrap_or(&acc.label);
        let active_kernels = snap.map(|s| s.active_kernels.as_slice()).unwrap_or(&[]);

        // Header area (click selects account, drag reorders via DraggableCardView)
        let av = FlippedView::new(mtm, NSRect::new(NSPoint::new(9.0, 10.0), NSSize::new(22.0, 22.0)));
        style_box(&av, Rgba { a: if is_selected { 0.24 } else { 0.14 }, ..avatar_col }, 11.0, None);
        let initial = username.chars().next().unwrap_or('K').to_uppercase().to_string();
        let av_lbl = make_label(mtm, &initial, 10.5, "bold", avatar_col, false);
        av_lbl.setAlignment(objc2_app_kit::NSTextAlignment::Center);
        av_lbl.setFrame(NSRect::new(NSPoint::new(0.0, 4.0), NSSize::new(22.0, 14.0)));
        av.addSubview(&av_lbl);
        card.addSubview(&av);

        let name_lbl = make_label(
            mtm,
            username,
            11.5,
            if is_selected { "semibold" } else { "medium" },
            pal.text_primary,
            false,
        );
        name_lbl.setFrame(NSRect::new(NSPoint::new(38.0, 8.0), NSSize::new(w - 82.0, 15.0)));
        card.addSubview(&name_lbl);

        let sub_str = format!("⌘{} · {}", idx + 1, acc.label);
        let sub_lbl = make_label(mtm, &sub_str, 9.5, "regular", pal.text_muted, false);
        sub_lbl.setFrame(NSRect::new(NSPoint::new(38.0, 23.0), NSSize::new(w - 82.0, 12.0)));
        card.addSubview(&sub_lbl);

        if !active_kernels.is_empty() {
            let badge = FlippedView::new(mtm, NSRect::new(NSPoint::new(w - 38.0, 12.0), NSSize::new(28.0, 17.0)));
            style_box(&badge, Rgba { a: 0.16, ..pal.green }, 8.5, None);
            let blbl = make_label(mtm, &active_kernels.len().to_string(), 9.5, "bold", pal.green, true);
            blbl.setAlignment(objc2_app_kit::NSTextAlignment::Center);
            blbl.setFrame(NSRect::new(NSPoint::new(0.0, 2.0), NSSize::new(28.0, 13.0)));
            badge.addSubview(&blbl);
            card.addSubview(&badge);
        }

        let mut y = 41.0;

        if let Some(gpu) = snap.and_then(|s| s.quota.as_ref()).and_then(|q| q.gpu.as_ref()) {
            let qc = quota_color(gpu, pal);
            let rem_lbl = make_label(
                mtm,
                &format!("GPU {}", format_hours_minutes(gpu.remaining_seconds())),
                10.0,
                "semibold",
                qc,
                true,
            );
            let rw = crate::objc_helpers::size_to_fit_width(&rem_lbl, 110.0).width;
            rem_lbl.setFrame(NSRect::new(NSPoint::new(9.0, y), NSSize::new(rw, 13.0)));
            card.addSubview(&rem_lbl);

            let tot_lbl = make_label(
                mtm,
                &format!("/ {}", format_hours_minutes(gpu.total_seconds)),
                9.5,
                "regular",
                pal.text_muted,
                true,
            );
            tot_lbl.setFrame(NSRect::new(NSPoint::new(13.0 + rw, y + 0.5), NSSize::new(70.0, 12.0)));
            card.addSubview(&tot_lbl);
            y += 16.0;

            let bw = w - 18.0;
            let track = FlippedView::new(mtm, NSRect::new(NSPoint::new(9.0, y), NSSize::new(bw, 3.5)));
            style_box(&track, pal.track, 1.75, None);
            let fw = (bw * gpu.remaining_fraction()).max(4.0);
            let fill = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(fw, 3.5)));
            style_box(&fill, qc, 1.75, None);
            track.addSubview(&fill);
            card.addSubview(&track);
            y += 9.0;
        }

        for kernel in active_kernels {
            let row_h = 22.0;
            let row = FlippedView::new(mtm, NSRect::new(NSPoint::new(9.0, y), NSSize::new(w - 18.0, row_h)));
            style_box(&row, pal.row, 5.0, None);
            let rw = w - 18.0;

            let kcol = if matches!(kernel.status, kaggle_core::models::KernelSessionStatus::Queued) {
                pal.amber
            } else {
                pal.green
            };
            let kdot = FlippedView::new(mtm, NSRect::new(NSPoint::new(6.0, 8.5), NSSize::new(5.0, 5.0)));
            style_box(&kdot, kcol, 2.5, None);
            row.addSubview(&kdot);

            let kt = make_label(mtm, &kernel.title, 10.0, "medium", pal.text_primary, false);
            kt.setFrame(NSRect::new(NSPoint::new(15.0, 4.0), NSSize::new(rw - 86.0, 13.0)));
            row.addSubview(&kt);

            let tlbl = make_label(mtm, &format_elapsed(kernel.started_at, Utc::now()), 9.5, "semibold", pal.green, true);
            set_label_align_right(&tlbl);
            tlbl.setFrame(NSRect::new(NSPoint::new(rw - 72.0, 4.5), NSSize::new(66.0, 13.0)));
            row.addSubview(&tlbl);
            self.timer_labels.borrow_mut().push((tlbl, kernel.started_at));

            let k_acc = acc.path.clone();
            let k_url = kernel.web_url();
            let cb_k = self.actions.on_select_account.clone();
            let kbtn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(rw, row_h)), "", move || {
                cb_k(k_acc.clone(), Some(k_url.clone()));
            });
            row.addSubview(&kbtn);

            card.addSubview(&row);
            y += row_h + 4.0;
        }

        card.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, y + 5.0)));
        card
    }

    fn render_topbar(
        &self,
        mtm: MainThreadMarker,
        pal: &ThemePalette,
        w: f64,
        session: Option<&AccountWebSession>,
    ) {
        let subs = self.topbar_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
        set_bg(&self.topbar_view, pal.canvas);

        let bdiv = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, TOPBAR_HEIGHT - 1.0), NSSize::new(w, 1.0)));
        set_bg(&bdiv, pal.border);
        self.topbar_view.addSubview(&bdiv);

        let mut x = if self.sidebar_visible { 12.0 } else { 78.0 };

        // Sidebar toggle
        let sb_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(x, 8.0), NSSize::new(26.0, 26.0)));
        style_box(&sb_box, pal.pill, 6.0, None);
        let cb_sb = self.actions.on_toggle_sidebar.clone();
        let sb_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(26.0, 26.0)), "", move || cb_sb());
        if let Some(img) = sf_image("sidebar.left", 12.0, Some(pal.text_secondary)) {
            sb_btn.setImage(Some(&img));
            sb_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        sb_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        sb_btn.setToolTip(Some(&NSString::from_str("Toggle Sidebar (⌘B)")));
        sb_box.addSubview(&sb_btn);
        self.topbar_view.addSubview(&sb_box);
        x += 34.0;

        let snap = session.map(|s| s.snapshot()).unwrap_or_default();

        // Back / Forward / Reload
        let cb_back = self.actions.on_nav_back.clone();
        let back_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(x, 9.0), NSSize::new(24.0, 24.0)), "", move || cb_back());
        if let Some(img) = sf_image("chevron.left", 11.5, Some(pal.text_secondary)) {
            back_btn.setImage(Some(&img));
            back_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        back_btn.setContentTintColor(Some(&ns_color(if snap.can_go_back { pal.text_secondary } else { pal.text_muted })));
        back_btn.setEnabled(snap.can_go_back);
        self.topbar_view.addSubview(&back_btn);
        x += 24.0;

        let cb_fwd = self.actions.on_nav_forward.clone();
        let fwd_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(x, 9.0), NSSize::new(24.0, 24.0)), "", move || cb_fwd());
        if let Some(img) = sf_image("chevron.right", 11.5, Some(pal.text_secondary)) {
            fwd_btn.setImage(Some(&img));
            fwd_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        fwd_btn.setContentTintColor(Some(&ns_color(if snap.can_go_forward { pal.text_secondary } else { pal.text_muted })));
        fwd_btn.setEnabled(snap.can_go_forward);
        self.topbar_view.addSubview(&fwd_btn);
        x += 24.0;

        let cb_rel = self.actions.on_nav_reload.clone();
        let rel_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(x, 9.0), NSSize::new(24.0, 24.0)), "", move || cb_rel());
        let rel_icon = if snap.is_loading { "xmark" } else { "arrow.clockwise" };
        if let Some(img) = sf_image(rel_icon, 11.0, Some(pal.text_secondary)) {
            rel_btn.setImage(Some(&img));
            rel_btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        }
        rel_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        self.topbar_view.addSubview(&rel_btn);
        x += 34.0;

        // Right-side controls: [Theme Toggle] [Account Menu] (and optional Download pill)
        let acc_label = self
            .snapshots
            .iter()
            .find(|s| s.path == self.selected_path)
            .map(|s| s.username.clone())
            .or_else(|| session.map(|s| s.account.label.clone()))
            .unwrap_or_else(|| "Account".to_string());

        let acc_pill_txt = if snap.is_web_signed_in == Some(false) {
            format!("{acc_label} · Sign in")
        } else {
            acc_label.clone()
        };
        let acc_lbl_probe = make_label(mtm, &acc_pill_txt, 11.0, "medium", pal.text_primary, false);
        let acc_w = (crate::objc_helpers::size_to_fit_width(&acc_lbl_probe, 200.0).width + 38.0).max(96.0);
        let acc_x = w - acc_w - 12.0;

        // Account menu
        let acc_menu = NSMenu::new(mtm);
        let dispatcher = ActionDispatcher::shared(mtm);
        let add_acc_item = |title: &str, cb: Box<dyn FnMut()>| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(sel!(handleAction:)),
                    &NSString::from_str(""),
                )
            };
            let tag = register_callback(cb);
            unsafe {
                item.setTarget(Some(&dispatcher));
                item.setTag(tag);
            }
            acc_menu.addItem(&item);
        };
        let cb_login = self.actions.on_go_login.clone();
        add_acc_item("Go to Login Page", Box::new(move || cb_login()));
        let cb_copy = self.actions.on_copy_url.clone();
        add_acc_item("Copy Page Link", Box::new(move || cb_copy()));
        let cb_ext = self.actions.on_open_external.clone();
        add_acc_item("Open in Default Browser", Box::new(move || cb_ext()));
        acc_menu.addItem(&NSMenuItem::separatorItem(mtm));
        let cb_rst = self.actions.on_reset_cookies.clone();
        add_acc_item(&format!("Reset Session Cookies for {acc_label}"), Box::new(move || cb_rst()));

        let acc_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(acc_x, 8.0), NSSize::new(acc_w, 26.0)));
        style_box(&acc_box, pal.pill, 7.0, Some((pal.border, 1.0)));
        let acc_dot_col = match snap.is_web_signed_in {
            Some(true) => pal.green,
            Some(false) => pal.amber,
            None => pal.accent,
        };
        let adot = FlippedView::new(mtm, NSRect::new(NSPoint::new(9.0, 10.0), NSSize::new(6.0, 6.0)));
        style_box(&adot, acc_dot_col, 3.0, None);
        acc_box.addSubview(&adot);

        let albl = make_label(mtm, &acc_pill_txt, 11.0, "medium", pal.text_primary, false);
        albl.setFrame(NSRect::new(NSPoint::new(19.0, 6.0), NSSize::new(acc_w - 34.0, 14.0)));
        acc_box.addSubview(&albl);

        let chev = make_label(mtm, "⌄", 11.0, "semibold", pal.text_muted, false);
        chev.setFrame(NSRect::new(NSPoint::new(acc_w - 16.0, 4.0), NSSize::new(12.0, 15.0)));
        acc_box.addSubview(&chev);

        let acc_box_ptr = (&*acc_box) as *const FlippedView as usize;
        let acc_menu_ref = acc_menu.clone();
        let acc_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(acc_w, 26.0)), "", move || {
            let v = unsafe { &*(acc_box_ptr as *const NSView) };
            acc_menu_ref.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0.0, 26.0), Some(v));
        });
        acc_box.addSubview(&acc_btn);
        self.topbar_view.addSubview(&acc_box);

        // Theme toggle button (ONLY Kaggle Dark <-> Light in Studio!)
        let theme_w = 108.0;
        let theme_x = acc_x - theme_w - 8.0;
        let theme_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(theme_x, 8.0), NSSize::new(theme_w, 26.0)));
        style_box(&theme_box, pal.pill, 7.0, Some((pal.border, 1.0)));
        let t_icon = match self.theme {
            StudioTheme::KaggleDark => "moon.fill",
            StudioTheme::Light => "sun.max.fill",
        };
        if let Some(img) = sf_image(t_icon, 11.0, Some(pal.accent)) {
            let tiv = NSImageView::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(10.0, 7.0), NSSize::new(12.0, 12.0)),
            );
            tiv.setImage(Some(&img));
            tiv.setContentTintColor(Some(&ns_color(pal.accent)));
            theme_box.addSubview(&tiv);
        }
        let t_lbl = make_label(mtm, self.theme.display_name(), 11.0, "medium", pal.text_primary, false);
        t_lbl.setFrame(NSRect::new(NSPoint::new(26.0, 5.5), NSSize::new(theme_w - 32.0, 15.0)));
        theme_box.addSubview(&t_lbl);
        let cb_theme = self.actions.on_toggle_theme.clone();
        let theme_btn = make_flat_button(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(theme_w, 26.0)),
            "",
            move || cb_theme(),
        );
        theme_btn.setToolTip(Some(&NSString::from_str("Switch Studio theme (Kaggle Dark / Light)")));
        theme_box.addSubview(&theme_btn);
        self.topbar_view.addSubview(&theme_box);

        let mut title_right = theme_x - 10.0;
        if let Some((banner_txt, dl_path)) = &self.download_notice {
            let dl_w = 150.0;
            let dl_x = theme_x - dl_w - 8.0;
            title_right = dl_x - 10.0;
            let dl_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(dl_x, 9.0), NSSize::new(dl_w, 24.0)));
            style_box(&dl_box, Rgba { a: 0.14, ..pal.green }, 12.0, None);
            let p_clone = dl_path.clone();
            let cb_dl = self.actions.on_reveal_download.clone();
            let dl_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(dl_w, 24.0)), banner_txt, move || {
                cb_dl(p_clone.clone());
            });
            dl_btn.setFont(Some(&crate::objc_helpers::font(10.5, "medium")));
            dl_btn.setContentTintColor(Some(&ns_color(pal.green)));
            dl_box.addSubview(&dl_btn);
            self.topbar_view.addSubview(&dl_box);
        }

        // Page title (no address bar!)
        let title_w = (title_right - x).max(60.0);
        let page_title = make_label(mtm, &snap.page_title, 12.0, "medium", pal.text_secondary, false);
        page_title.setFrame(NSRect::new(NSPoint::new(x, 13.0), NSSize::new(title_w, 16.0)));
        self.topbar_view.addSubview(&page_title);
    }
}

fn quota_color(quota: &AcceleratorQuota, pal: &ThemePalette) -> Rgba {
    let frac = quota.remaining_fraction();
    if frac <= 0.12 {
        pal.red
    } else if frac <= 0.30 {
        pal.amber
    } else {
        pal.green
    }
}
