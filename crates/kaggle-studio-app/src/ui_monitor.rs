use crate::objc_helpers::{
    make_flat_button, make_label, ns_color, register_callback, set_bg, set_button_checked,
    set_label_align_right, sf_image, style_box, ActionDispatcher, DraggableCardView, FlippedView,
};
use chrono::{DateTime, Utc};
use kaggle_core::config::AccountConfig;
use kaggle_core::models::{
    format_elapsed, format_hours_minutes, format_refresh_date, AcceleratorQuota, AccountSnapshot,
};
use kaggle_core::theme::{MonitorTheme, Rgba, ThemePalette};
use objc2::rc::Retained;
use objc2::sel;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions,
    NSCellImagePosition, NSImageView, NSMenu, NSMenuItem, NSPopover, NSScrollView, NSTextField,
    NSView, NSViewController,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
pub struct MonitorActions {
    pub on_open_studio: Rc<dyn Fn(Option<String>, Option<String>)>,
    pub on_refresh: Rc<dyn Fn()>,
    pub on_add_account: Rc<dyn Fn()>,
    pub on_remove_account: Rc<dyn Fn(AccountConfig)>,
    pub on_reorder_accounts: Rc<dyn Fn(usize, usize)>,
    pub on_set_theme: Rc<dyn Fn(MonitorTheme)>,
    pub on_toggle_autostart: Rc<dyn Fn()>,
    pub on_quit: Rc<dyn Fn()>,
}

pub struct MonitorPopoverController {
    pub view_controller: Retained<NSViewController>,
    host_view: Retained<NSView>,
    root_view: Retained<FlippedView>,
    theme: MonitorTheme,
    snapshots: Vec<AccountSnapshot>,
    is_refreshing: bool,
    last_updated: Option<DateTime<Utc>>,
    launch_at_login: bool,
    timer_labels: RefCell<Vec<(Retained<NSTextField>, Option<DateTime<Utc>>)>>,
    actions: MonitorActions,
}

impl MonitorPopoverController {
    pub fn new(
        mtm: MainThreadMarker,
        initial_theme: MonitorTheme,
        launch_at_login: bool,
        actions: MonitorActions,
    ) -> Rc<RefCell<Self>> {
        let vc = NSViewController::new(mtm);
        let initial_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(408.0, 420.0));
        let host = NSView::initWithFrame(mtm.alloc(), initial_rect);
        host.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let root = FlippedView::new(mtm, initial_rect);
        root.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        host.addSubview(&root);
        vc.setView(&host);
        vc.setPreferredContentSize(initial_rect.size);

        let ctrl = Rc::new(RefCell::new(Self {
            view_controller: vc,
            host_view: host,
            root_view: root,
            theme: initial_theme,
            snapshots: Vec::new(),
            is_refreshing: true,
            last_updated: None,
            launch_at_login,
            timer_labels: RefCell::new(Vec::new()),
            actions,
        }));
        ctrl.borrow().rebuild(mtm, None);
        ctrl
    }

    pub fn update_data(
        &mut self,
        mtm: MainThreadMarker,
        popover: &NSPopover,
        snapshots: Vec<AccountSnapshot>,
        is_refreshing: bool,
        last_updated: Option<DateTime<Utc>>,
        launch_at_login: bool,
    ) {
        self.snapshots = snapshots;
        self.is_refreshing = is_refreshing;
        self.last_updated = last_updated;
        self.launch_at_login = launch_at_login;
        self.rebuild(mtm, Some(popover));
    }

    pub fn set_theme(&mut self, mtm: MainThreadMarker, popover: &NSPopover, theme: MonitorTheme) {
        self.theme = theme;
        self.rebuild(mtm, Some(popover));
    }

    pub fn tick_timers(&self) {
        let now = Utc::now();
        for (lbl, started_at) in self.timer_labels.borrow().iter() {
            let txt = format_elapsed(*started_at, now);
            lbl.setStringValue(&NSString::from_str(&txt));
        }
    }

    pub fn rebuild(&self, mtm: MainThreadMarker, popover: Option<&NSPopover>) {
        crate::objc_helpers::with_callback_scope(crate::objc_helpers::CallbackScope::Monitor, || {
            self.rebuild_inner(mtm, popover);
        });
    }

    fn rebuild_inner(&self, mtm: MainThreadMarker, popover: Option<&NSPopover>) {
        let pal = self.theme.palette();
        let w = 408.0;
        self.timer_labels.borrow_mut().clear();

        // Clear root subviews
        let subs = self.root_view.subviews();
        for i in (0..subs.count()).rev() {
            subs.objectAtIndex(i).removeFromSuperview();
        }
        set_bg(&self.host_view, pal.canvas);
        set_bg(&self.root_view, pal.canvas);

        if let Some(pop) = popover {
            let app_name = unsafe {
                if pal.is_dark {
                    NSAppearanceNameDarkAqua
                } else {
                    NSAppearanceNameAqua
                }
            };
            if let Some(app) = NSAppearance::appearanceNamed(app_name) {
                pop.setAppearance(Some(&app));
            }
        }

        let running_count: usize = self.snapshots.iter().map(|s| s.active_kernels.len()).sum();
        let total_gpu_hours: f64 = self
            .snapshots
            .iter()
            .map(|s| s.quota.as_ref().and_then(|q| q.gpu.as_ref()).map(|g| g.remaining_seconds() / 3600.0).unwrap_or(0.0))
            .sum();

        // --- Header (42px) ---
        let header_h = 42.0;
        let header = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, header_h)));
        set_bg(&header, pal.canvas);

        let icon_color = if running_count > 0 { pal.green } else { pal.accent };
        if let Some(img) = sf_image("sparkles", 13.0, Some(icon_color)) {
            let iv = NSImageView::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(14.0, 13.5), NSSize::new(15.0, 15.0)),
            );
            iv.setImage(Some(&img));
            iv.setContentTintColor(Some(&ns_color(icon_color)));
            header.addSubview(&iv);
        }

        let title_lbl = make_label(mtm, "Kaggle Monitor", 13.0, "semibold", pal.text_primary, false);
        title_lbl.setFrame(NSRect::new(NSPoint::new(34.0, 12.0), NSSize::new(104.0, 18.0)));
        header.addSubview(&title_lbl);

        // Status pill
        let (pill_text, pill_fg, pill_bg, pill_border) = if running_count > 0 {
            (
                format!("{running_count} running"),
                pal.green,
                Rgba { a: 0.14, ..pal.green },
                Some((Rgba { a: 0.30, ..pal.green }, 0.8)),
            )
        } else {
            ("Idle".to_string(), pal.text_secondary, pal.pill, None)
        };
        let pill_w = if running_count > 0 { 66.0 } else { 38.0 };
        let pill_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(140.0, 11.0), NSSize::new(pill_w, 20.0)));
        style_box(&pill_box, pill_bg, 10.0, pill_border);
        let pill_lbl = make_label(mtm, &pill_text, 10.0, "semibold", pill_fg, false);
        pill_lbl.setAlignment(objc2_app_kit::NSTextAlignment::Center);
        pill_lbl.setFrame(NSRect::new(NSPoint::new(0.0, 3.0), NSSize::new(pill_w, 14.0)));
        pill_box.addSubview(&pill_lbl);
        header.addSubview(&pill_box);

        // Right controls: [Studio] [Theme] [+] [↻] [⋯]
        let studio_w = 70.0;
        let studio_btn_x = w - 180.0;
        let studio_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(studio_btn_x, 9.5), NSSize::new(studio_w, 23.0)));
        style_box(
            &studio_box,
            Rgba { a: 0.13, ..pal.accent },
            11.5,
            Some((Rgba { a: 0.35, ..pal.accent }, 0.8)),
        );
        if let Some(img) = sf_image("macwindow", 10.5, Some(pal.accent)) {
            let siv = NSImageView::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(9.0, 5.5), NSSize::new(12.0, 12.0)),
            );
            siv.setImage(Some(&img));
            siv.setContentTintColor(Some(&ns_color(pal.accent)));
            studio_box.addSubview(&siv);
        }
        let st_lbl = make_label(mtm, "Studio", 11.0, "semibold", pal.accent, false);
        st_lbl.setFrame(NSRect::new(NSPoint::new(24.0, 4.0), NSSize::new(40.0, 15.0)));
        studio_box.addSubview(&st_lbl);
        let on_open_s = self.actions.on_open_studio.clone();
        let studio_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(studio_w, 23.0)), "", move || {
            on_open_s(None, None);
        });
        studio_box.addSubview(&studio_btn);
        header.addSubview(&studio_box);

        // 1-click Theme cycle button (cycles Kaggle Dark -> Obsidian -> Light in-place)
        let on_theme_cycle = self.actions.on_set_theme.clone();
        let next_theme = self.theme.next();
        let theme_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(w - 104.0, 9.0), NSSize::new(24.0, 24.0)), "", move || {
            on_theme_cycle(next_theme);
        });
        let t_icon = match self.theme {
            MonitorTheme::KaggleDark => "moon.fill",
            MonitorTheme::Obsidian => "sparkles",
            MonitorTheme::Light => "sun.max.fill",
        };
        if let Some(img) = sf_image(t_icon, 11.5, Some(pal.text_secondary)) {
            theme_btn.setImage(Some(&img));
            theme_btn.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        theme_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        theme_btn.setToolTip(Some(&NSString::from_str(&format!(
            "Theme: {} (click to switch to {})",
            self.theme.display_name(),
            next_theme.display_name()
        ))));
        header.addSubview(&theme_btn);

        // + Add account button
        let on_add = self.actions.on_add_account.clone();
        let add_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(w - 79.0, 9.0), NSSize::new(24.0, 24.0)), "", move || {
            on_add();
        });
        if let Some(img) = sf_image("plus", 12.0, Some(pal.text_secondary)) {
            add_btn.setImage(Some(&img));
            add_btn.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        add_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        add_btn.setToolTip(Some(&NSString::from_str("Add Kaggle Account JSON")));
        header.addSubview(&add_btn);

        // Refresh button
        let on_ref = self.actions.on_refresh.clone();
        let ref_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(w - 54.0, 9.0), NSSize::new(24.0, 24.0)), "", move || {
            on_ref();
        });
        if let Some(img) = sf_image("arrow.clockwise", 11.5, Some(pal.text_secondary)) {
            ref_btn.setImage(Some(&img));
            ref_btn.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        ref_btn.setContentTintColor(Some(&ns_color(if self.is_refreshing { pal.accent } else { pal.text_secondary })));
        ref_btn.setToolTip(Some(&NSString::from_str("Refresh now")));
        header.addSubview(&ref_btn);

        // Menu button (⋯)
        let menu = self.build_more_menu(mtm);
        let menu_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(w - 30.0, 9.0), NSSize::new(24.0, 24.0)));
        let menu_ref = menu.clone();
        let menu_box_ptr = (&*menu_box) as *const FlippedView as usize;
        let more_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(24.0, 24.0)), "", move || {
            let view = unsafe { &*(menu_box_ptr as *const NSView) };
            menu_ref.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0.0, 24.0), Some(view));
        });
        if let Some(img) = sf_image("ellipsis.circle", 12.5, Some(pal.text_secondary)) {
            more_btn.setImage(Some(&img));
            more_btn.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        more_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        menu_box.addSubview(&more_btn);
        header.addSubview(&menu_box);
        self.root_view.addSubview(&header);

        let div1 = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, header_h), NSSize::new(w, 1.0)));
        set_bg(&div1, pal.border);
        self.root_view.addSubview(&div1);

        // --- Scrollable Body ---
        let doc = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, 100.0)));
        set_bg(&doc, pal.canvas);
        let mut cur_y = 12.0;

        if self.snapshots.is_empty() {
            let msg = if self.is_refreshing {
                "Loading Kaggle accounts..."
            } else {
                "No Kaggle accounts — click + to add kaggle.json"
            };
            let loading = make_label(mtm, msg, 12.0, "medium", pal.text_secondary, false);
            loading.setAlignment(objc2_app_kit::NSTextAlignment::Center);
            loading.setFrame(NSRect::new(NSPoint::new(16.0, 36.0), NSSize::new(w - 32.0, 20.0)));
            doc.addSubview(&loading);
            cur_y = 92.0;
        } else {
            let rects: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
            let total = self.snapshots.len();
            for (idx, snap) in self.snapshots.iter().enumerate() {
                let card = self.build_account_card(mtm, idx, total, snap, w - 24.0, &pal, rects.clone());
                let ch = card.frame().size.height;
                card.setFrame(NSRect::new(NSPoint::new(12.0, cur_y), NSSize::new(w - 24.0, ch)));
                rects.borrow_mut().push((cur_y, cur_y + ch));
                doc.addSubview(&card);
                cur_y += ch + 10.0;
            }
            cur_y += 2.0;
        }

        doc.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, cur_y)));
        let scroll_h = cur_y.clamp(92.0, 490.0);
        let scroll = NSScrollView::initWithFrame(
            mtm.alloc(),
            NSRect::new(NSPoint::new(0.0, header_h + 1.0), NSSize::new(w, scroll_h)),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(cur_y > scroll_h);
        scroll.setDocumentView(Some(&doc));
        self.root_view.addSubview(&scroll);

        // --- Footer (32px) ---
        let footer_y = header_h + 1.0 + scroll_h;
        let div2 = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, footer_y), NSSize::new(w, 1.0)));
        set_bg(&div2, pal.border);
        self.root_view.addSubview(&div2);

        let footer = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, footer_y + 1.0), NSSize::new(w, 32.0)));
        set_bg(&footer, pal.canvas);

        let gpu_txt = format!("Total GPU left: {}", format_hours_minutes(total_gpu_hours * 3600.0));
        let gpu_lbl = make_label(mtm, &gpu_txt, 11.0, "medium", pal.text_secondary, true);
        gpu_lbl.setFrame(NSRect::new(NSPoint::new(14.0, 8.0), NSSize::new(200.0, 16.0)));
        footer.addSubview(&gpu_lbl);

        let upd_txt = if let Some(dt) = self.last_updated {
            let local: chrono::DateTime<chrono::Local> = dt.into();
            format!("Updated {}", local.format("%H:%M:%S"))
        } else if self.is_refreshing {
            "Updating...".to_string()
        } else {
            String::new()
        };
        let upd_lbl = make_label(mtm, &upd_txt, 10.5, "regular", pal.text_muted, true);
        set_label_align_right(&upd_lbl);
        upd_lbl.setFrame(NSRect::new(NSPoint::new(w - 154.0, 8.0), NSSize::new(140.0, 16.0)));
        footer.addSubview(&upd_lbl);
        self.root_view.addSubview(&footer);

        let total_h = footer_y + 33.0;
        let content_size = NSSize::new(w, total_h);
        self.view_controller.setPreferredContentSize(content_size);
        if let Some(pop) = popover {
            pop.setContentSize(content_size);
        }
        self.root_view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), content_size));
    }

    pub fn build_more_menu(&self, mtm: MainThreadMarker) -> Retained<NSMenu> {
        let menu = NSMenu::new(mtm);
        let dispatcher = ActionDispatcher::shared(mtm);

        let add_item = |target_menu: &NSMenu, title: &str, checked: bool, cb: Box<dyn FnMut()>| {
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
            set_button_checked(&item, checked);
            target_menu.addItem(&item);
        };

        // Theme submenu (3 themes: Obsidian, Kaggle Dark, Light)
        let theme_menu = NSMenu::new(mtm);
        for candidate in [MonitorTheme::Obsidian, MonitorTheme::KaggleDark, MonitorTheme::Light] {
            let cb_set = self.actions.on_set_theme.clone();
            add_item(
                &theme_menu,
                candidate.display_name(),
                self.theme == candidate,
                Box::new(move || cb_set(candidate)),
            );
        }
        let theme_root = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str("Theme"),
                None,
                &NSString::from_str(""),
            )
        };
        theme_root.setSubmenu(Some(&theme_menu));
        menu.addItem(&theme_root);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let cb_studio = self.actions.on_open_studio.clone();
        add_item(&menu, "Open Kaggle Studio", false, Box::new(move || cb_studio(None, None)));

        let cb_add = self.actions.on_add_account.clone();
        add_item(&menu, "Add Account JSON...", false, Box::new(move || cb_add()));

        let cb_auto = self.actions.on_toggle_autostart.clone();
        add_item(&menu, "Launch at Login", self.launch_at_login, Box::new(move || cb_auto()));

        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let cb_quit = self.actions.on_quit.clone();
        add_item(&menu, "Quit Kaggle Studio", false, Box::new(move || cb_quit()));

        menu
    }

    fn build_account_card(
        &self,
        mtm: MainThreadMarker,
        idx: usize,
        total: usize,
        snap: &AccountSnapshot,
        w: f64,
        pal: &ThemePalette,
        rects: Rc<RefCell<Vec<(f64, f64)>>>,
    ) -> Retained<DraggableCardView> {
        let card = DraggableCardView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, 100.0)),
            idx,
            rects,
            None,
            self.actions.on_reorder_accounts.clone(),
        );
        let border_col = if !snap.active_kernels.is_empty() {
            Rgba { a: 0.42, ..pal.green }
        } else {
            pal.border
        };
        style_box(&card, pal.card, 10.0, Some((border_col, 1.0)));

        // Right-click context menu on account card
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
        let path_open = snap.path.clone();
        let cb_open = self.actions.on_open_studio.clone();
        add_ctx("Open in Kaggle Studio", Box::new(move || cb_open(Some(path_open.clone()), None)));
        if idx > 0 {
            let cb_up = self.actions.on_reorder_accounts.clone();
            add_ctx("Move Up", Box::new(move || cb_up(idx, idx - 1)));
        }
        if idx + 1 < total {
            let cb_dn = self.actions.on_reorder_accounts.clone();
            add_ctx("Move Down", Box::new(move || cb_dn(idx, idx + 1)));
        }
        ctx.addItem(&NSMenuItem::separatorItem(mtm));
        let cfg_rm = AccountConfig {
            label: snap.label.clone(),
            path: snap.path.clone(),
            profile_id: None,
        };
        let cb_rm = self.actions.on_remove_account.clone();
        add_ctx("Remove Account", Box::new(move || cb_rm(cfg_rm.clone())));
        unsafe { card.setMenu(Some(&ctx)) };

        let mut y = 11.0;

        // Top row: dot + username + label pill + active count + Open button
        let dot_col = if snap.error.is_some() {
            pal.red
        } else if !snap.active_kernels.is_empty() {
            pal.green
        } else {
            pal.text_muted
        };
        let dot = FlippedView::new(mtm, NSRect::new(NSPoint::new(11.0, y + 5.0), NSSize::new(7.0, 7.0)));
        style_box(&dot, dot_col, 3.5, None);
        card.addSubview(&dot);

        let name_lbl = make_label(mtm, &snap.username, 12.5, "semibold", pal.text_primary, false);
        let name_w = crate::objc_helpers::size_to_fit_width(&name_lbl, 130.0).width;
        name_lbl.setFrame(NSRect::new(NSPoint::new(24.0, y), NSSize::new(name_w, 17.0)));
        card.addSubview(&name_lbl);

        let pill_x = 24.0 + name_w + 6.0;
        let lbl_pill_text = make_label(mtm, &snap.label, 9.5, "medium", pal.text_secondary, false);
        let lp_w = (crate::objc_helpers::size_to_fit_width(&lbl_pill_text, 90.0).width + 10.0).min(100.0);
        let lbl_pill = FlippedView::new(mtm, NSRect::new(NSPoint::new(pill_x, y + 1.0), NSSize::new(lp_w, 15.0)));
        style_box(&lbl_pill, pal.pill, 4.0, None);
        lbl_pill_text.setAlignment(objc2_app_kit::NSTextAlignment::Center);
        lbl_pill_text.setFrame(NSRect::new(NSPoint::new(0.0, 1.5), NSSize::new(lp_w, 12.0)));
        lbl_pill.addSubview(&lbl_pill_text);
        card.addSubview(&lbl_pill);

        // Open button
        let open_box = FlippedView::new(mtm, NSRect::new(NSPoint::new(w - 60.0, y - 1.0), NSSize::new(49.0, 18.0)));
        style_box(&open_box, pal.pill, 5.0, None);
        let open_path = snap.path.clone();
        let cb_open2 = self.actions.on_open_studio.clone();
        let open_btn = make_flat_button(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(49.0, 18.0)), "Open ↗", move || {
            cb_open2(Some(open_path.clone()), None);
        });
        open_btn.setFont(Some(&crate::objc_helpers::font(10.0, "medium")));
        open_btn.setContentTintColor(Some(&ns_color(pal.text_secondary)));
        open_box.addSubview(&open_btn);
        card.addSubview(&open_box);

        if !snap.active_kernels.is_empty() {
            let act_lbl = make_label(
                mtm,
                &format!("{} active", snap.active_kernels.len()),
                10.5,
                "semibold",
                pal.green,
                false,
            );
            set_label_align_right(&act_lbl);
            act_lbl.setFrame(NSRect::new(NSPoint::new(w - 122.0, y + 1.0), NSSize::new(56.0, 15.0)));
            card.addSubview(&act_lbl);
        }
        y += 23.0;

        if let Some(err) = &snap.error {
            let err_lbl = make_label(mtm, err, 10.5, "medium", pal.red, false);
            err_lbl.setFrame(NSRect::new(NSPoint::new(11.0, y), NSSize::new(w - 22.0, 16.0)));
            card.addSubview(&err_lbl);
            y += 20.0;
        }

        if let Some(quota) = &snap.quota {
            if let Some(gpu) = &quota.gpu {
                let q_col = quota_color(gpu, pal);
                let gpu_tag = make_label(mtm, "GPU", 10.0, "semibold", pal.text_secondary, false);
                gpu_tag.setFrame(NSRect::new(NSPoint::new(11.0, y + 1.0), NSSize::new(34.0, 14.0)));
                card.addSubview(&gpu_tag);

                let rem_str = format!("{} left", format_hours_minutes(gpu.remaining_seconds()));
                let rem_lbl = make_label(mtm, &rem_str, 11.5, "semibold", q_col, true);
                let rem_w = crate::objc_helpers::size_to_fit_width(&rem_lbl, 94.0).width;
                rem_lbl.setFrame(NSRect::new(NSPoint::new(45.0, y), NSSize::new(rem_w, 15.0)));
                card.addSubview(&rem_lbl);

                let tot_str = format!("/ {}", format_hours_minutes(gpu.total_seconds));
                let tot_lbl = make_label(mtm, &tot_str, 10.5, "regular", pal.text_secondary, true);
                let tot_w = crate::objc_helpers::size_to_fit_width(&tot_lbl, 84.0).width;
                tot_lbl.setFrame(NSRect::new(NSPoint::new(47.0 + rem_w, y + 1.0), NSSize::new(tot_w, 14.0)));
                card.addSubview(&tot_lbl);

                if gpu.reserved_seconds > 60.0 {
                    let res_str = format!("(+{} res)", format_hours_minutes(gpu.reserved_seconds));
                    let res_lbl = make_label(mtm, &res_str, 9.5, "medium", pal.amber, true);
                    res_lbl.setFrame(NSRect::new(
                        NSPoint::new(50.0 + rem_w + tot_w, y + 1.5),
                        NSSize::new(88.0, 13.0),
                    ));
                    card.addSubview(&res_lbl);
                }

                let reset_str = format_refresh_date(quota.refresh_time);
                let reset_lbl = make_label(mtm, &reset_str, 9.5, "regular", pal.text_muted, false);
                set_label_align_right(&reset_lbl);
                reset_lbl.setFrame(NSRect::new(NSPoint::new(w - 102.0, y + 1.5), NSSize::new(91.0, 13.0)));
                card.addSubview(&reset_lbl);
                y += 19.0;

                // Progress bar
                let bar_w = w - 22.0;
                let track = FlippedView::new(mtm, NSRect::new(NSPoint::new(11.0, y), NSSize::new(bar_w, 5.0)));
                style_box(&track, pal.track, 2.5, None);
                let fill_w = (bar_w * gpu.remaining_fraction()).max(4.0);
                let fill = FlippedView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(fill_w, 5.0)));
                style_box(&fill, q_col, 2.5, None);
                track.addSubview(&fill);
                card.addSubview(&track);
                y += 10.0;
            }

            if let Some(tpu) = &quota.tpu {
                if tpu.total_seconds > 0.0 {
                    let tpu_str = format!(
                        "TPU: {} left / {}",
                        format_hours_minutes(tpu.remaining_seconds()),
                        format_hours_minutes(tpu.total_seconds)
                    );
                    let tpu_lbl = make_label(mtm, &tpu_str, 10.0, "regular", pal.text_secondary, true);
                    tpu_lbl.setFrame(NSRect::new(NSPoint::new(11.0, y), NSSize::new(w - 22.0, 14.0)));
                    card.addSubview(&tpu_lbl);
                    y += 18.0;
                }
            }
        }

        // Divider
        let div = FlippedView::new(mtm, NSRect::new(NSPoint::new(11.0, y), NSSize::new(w - 22.0, 1.0)));
        set_bg(&div, pal.border);
        card.addSubview(&div);
        y += 8.0;

        if snap.active_kernels.is_empty() {
            let idle_lbl = make_label(mtm, "No running kernels", 10.5, "regular", pal.text_muted, false);
            idle_lbl.setFrame(NSRect::new(NSPoint::new(11.0, y), NSSize::new(w - 22.0, 15.0)));
            card.addSubview(&idle_lbl);
            y += 20.0;
        } else {
            let now = Utc::now();
            for kernel in &snap.active_kernels {
                let row_h = 40.0;
                let row = FlippedView::new(
                    mtm,
                    NSRect::new(NSPoint::new(11.0, y), NSSize::new(w - 22.0, row_h)),
                );
                let rw = w - 22.0;
                style_box(&row, pal.row, 7.0, Some((pal.border, 0.8)));

                let status_col = if matches!(kernel.status, kaggle_core::models::KernelSessionStatus::Queued) {
                    pal.amber
                } else {
                    pal.green
                };
                let kdot = FlippedView::new(mtm, NSRect::new(NSPoint::new(9.0, 17.0), NSSize::new(6.0, 6.0)));
                style_box(&kdot, status_col, 3.0, None);
                row.addSubview(&kdot);

                let ktitle = make_label(mtm, &kernel.title, 11.5, "medium", pal.text_primary, false);
                ktitle.setFrame(NSRect::new(NSPoint::new(22.0, 5.0), NSSize::new(rw - 110.0, 15.0)));
                row.addSubview(&ktitle);

                let kst = make_label(mtm, kernel.status.display_label(), 9.0, "bold", status_col, false);
                let st_w = crate::objc_helpers::size_to_fit_width(&kst, 70.0).width;
                kst.setFrame(NSRect::new(NSPoint::new(22.0, 22.0), NSSize::new(st_w, 12.0)));
                row.addSubview(&kst);

                let hw_text = kernel.hardware_label();
                let hw_lbl = make_label(mtm, &hw_text, 9.0, "semibold", pal.text_secondary, false);
                let hw_w = crate::objc_helpers::size_to_fit_width(&hw_lbl, 60.0).width + 8.0;
                let hw_pill = FlippedView::new(
                    mtm,
                    NSRect::new(NSPoint::new(22.0 + st_w + 5.0, 21.0), NSSize::new(hw_w, 14.0)),
                );
                style_box(&hw_pill, pal.pill, 3.0, None);
                hw_lbl.setAlignment(objc2_app_kit::NSTextAlignment::Center);
                hw_lbl.setFrame(NSRect::new(NSPoint::new(0.0, 1.0), NSSize::new(hw_w, 12.0)));
                hw_pill.addSubview(&hw_lbl);
                row.addSubview(&hw_pill);

                let arrow_lbl = make_label(mtm, "↗", 9.5, "semibold", pal.text_muted, false);
                arrow_lbl.setFrame(NSRect::new(NSPoint::new(22.0 + st_w + 5.0 + hw_w + 4.0, 21.0), NSSize::new(14.0, 13.0)));
                row.addSubview(&arrow_lbl);

                let elapsed_str = format_elapsed(kernel.started_at, now);
                let t_lbl = make_label(mtm, &elapsed_str, 11.5, "semibold", pal.text_primary, true);
                set_label_align_right(&t_lbl);
                t_lbl.setFrame(NSRect::new(NSPoint::new(rw - 88.0, 5.0), NSSize::new(80.0, 15.0)));
                row.addSubview(&t_lbl);
                self.timer_labels.borrow_mut().push((t_lbl, kernel.started_at));

                let sub_lbl = make_label(mtm, "running", 9.0, "regular", pal.text_muted, false);
                set_label_align_right(&sub_lbl);
                sub_lbl.setFrame(NSRect::new(NSPoint::new(rw - 68.0, 22.0), NSSize::new(60.0, 12.0)));
                row.addSubview(&sub_lbl);

                // Transparent click overlay button
                let acc_path = snap.path.clone();
                let kurl = kernel.web_url();
                let cb_k = self.actions.on_open_studio.clone();
                let click_btn = make_flat_button(
                    mtm,
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(rw, row_h)),
                    "",
                    move || {
                        cb_k(Some(acc_path.clone()), Some(kurl.clone()));
                    },
                );
                click_btn.setToolTip(Some(&NSString::from_str(&format!("Open {} in Kaggle Studio", kernel.kernel_ref))));
                row.addSubview(&click_btn);

                card.addSubview(&row);
                y += row_h + 6.0;
            }
            y += 2.0;
        }

        card.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, y)));
        card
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
