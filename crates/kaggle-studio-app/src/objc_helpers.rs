use kaggle_core::theme::Rgba;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezelStyle, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSEvent,
    NSFont, NSFontWeightBold, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSImage, NSLineBreakMode, NSTextAlignment, NSTextField, NSView,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSObject, NSObjectProtocol, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

extern "C" fn execute_boxed_closure(ctx: *mut c_void) {
    let boxed: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(ctx as *mut _) };
    boxed();
}

pub fn run_on_main<F: FnOnce() + Send + 'static>(f: F) {
    let inner: Box<dyn FnOnce() + Send> = Box::new(f);
    let outer = Box::new(inner);
    let ptr = Box::into_raw(outer) as *mut c_void;
    unsafe {
        dispatch_async_f(&_dispatch_main_q as *const c_void, ptr, execute_boxed_closure);
    }
}

pub fn ns_color(c: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.r, c.g, c.b, c.a)
}

pub fn set_bg(view: &NSView, color: Rgba) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        let cg = ns_color(color).CGColor();
        layer.setBackgroundColor(Some(&cg));
    }
}

pub fn style_box(view: &NSView, bg: Rgba, radius: f64, border: Option<(Rgba, f64)>) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        let bg_cg = ns_color(bg).CGColor();
        layer.setBackgroundColor(Some(&bg_cg));
        layer.setCornerRadius(radius);
        if let Some((bcol, bw)) = border {
            let b_cg = ns_color(bcol).CGColor();
            layer.setBorderColor(Some(&b_cg));
            layer.setBorderWidth(bw);
        } else {
            layer.setBorderWidth(0.0);
        }
        layer.setMasksToBounds(true);
    }
}

pub fn font(size: f64, weight: &str) -> Retained<NSFont> {
    let w = unsafe {
        match weight {
            "bold" => NSFontWeightBold,
            "semibold" => NSFontWeightSemibold,
            "medium" => NSFontWeightMedium,
            _ => NSFontWeightRegular,
        }
    };
    NSFont::systemFontOfSize_weight(size, w)
}

pub fn mono_font(size: f64, weight: &str) -> Retained<NSFont> {
    let w = unsafe {
        match weight {
            "bold" => NSFontWeightBold,
            "semibold" => NSFontWeightSemibold,
            "medium" => NSFontWeightMedium,
            _ => NSFontWeightRegular,
        }
    };
    NSFont::monospacedDigitSystemFontOfSize_weight(size, w)
}

pub fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    weight: &str,
    color: Rgba,
    mono: bool,
) -> Retained<NSTextField> {
    let ns = NSString::from_str(text);
    let tf = NSTextField::labelWithString(&ns, mtm);
    let f = if mono {
        mono_font(size, weight)
    } else {
        font(size, weight)
    };
    tf.setFont(Some(&f));
    tf.setTextColor(Some(&ns_color(color)));
    tf.setDrawsBackground(false);
    tf.setBezeled(false);
    tf.setEditable(false);
    tf.setSelectable(false);
    if let Some(cell) = tf.cell() {
        let _: () = unsafe { msg_send![&*cell, setLineBreakMode: NSLineBreakMode::ByTruncatingTail.0] };
    }
    tf
}

pub fn set_label_align_right(tf: &NSTextField) {
    tf.setAlignment(NSTextAlignment::Right);
}

pub fn make_view(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSView> {
    let v = NSView::initWithFrame(mtm.alloc(), frame);
    v
}

pub fn sf_image(name: &str, size: f64, tint: Option<Rgba>) -> Option<Retained<NSImage>> {
    let ns_name = NSString::from_str(name);
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_name, None)?;
    let cfg = unsafe {
        objc2_app_kit::NSImageSymbolConfiguration::configurationWithPointSize_weight(
            size,
            NSFontWeightSemibold,
        )
    };
    let configured = img.imageWithSymbolConfiguration(&cfg)?;
    if let Some(c) = tint {
        // Note: on template images NSButton.contentTintColor handles tinting cleanly;
        // for standalone NSImageView we can set template = true + contentTintColor.
        let _ = c;
    }
    Some(configured)
}

// --- Callback Registry for Native AppKit Buttons/Menu Items ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallbackScope {
    Persistent,
    Monitor,
    Studio,
}

thread_local! {
    static ACTION_CALLBACKS: RefCell<HashMap<u64, Rc<RefCell<Box<dyn FnMut()>>>>> = RefCell::new(HashMap::new());
    static SCOPED_TAGS: RefCell<HashMap<CallbackScope, Vec<u64>>> = RefCell::new(HashMap::new());
    static CURRENT_SCOPE: std::cell::Cell<CallbackScope> = const { std::cell::Cell::new(CallbackScope::Persistent) };
}
static NEXT_TAG: AtomicU64 = AtomicU64::new(1);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSActionDispatcher"]
    pub struct ActionDispatcher;

    unsafe impl NSObjectProtocol for ActionDispatcher {}

    impl ActionDispatcher {
        #[unsafe(method(handleAction:))]
        fn handle_action(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            if tag <= 0 {
                return;
            }
            let key = tag as u64;
            let cb_opt = ACTION_CALLBACKS.with(|map| map.borrow().get(&key).cloned());
            if let Some(cb) = cb_opt {
                if let Ok(mut f) = cb.try_borrow_mut() {
                    f();
                }
            }
        }
    }
);

impl ActionDispatcher {
    pub fn shared(mtm: MainThreadMarker) -> Retained<Self> {
        thread_local! {
            static INSTANCE: RefCell<Option<Retained<ActionDispatcher>>> = RefCell::new(None);
        }
        INSTANCE.with(|cell| {
            if let Some(existing) = cell.borrow().as_ref() {
                return existing.clone();
            }
            let obj: Retained<ActionDispatcher> = unsafe { msg_send![mtm.alloc::<ActionDispatcher>(), init] };
            *cell.borrow_mut() = Some(obj.clone());
            obj
        })
    }
}

pub fn clear_callback_scope(scope: CallbackScope) {
    if scope == CallbackScope::Persistent {
        return;
    }
    let tags = SCOPED_TAGS.with(|m| m.borrow_mut().remove(&scope).unwrap_or_default());
    if !tags.is_empty() {
        ACTION_CALLBACKS.with(|map| {
            let mut m = map.borrow_mut();
            for t in tags {
                m.remove(&t);
            }
        });
    }
}

pub fn with_callback_scope<R, F: FnOnce() -> R>(scope: CallbackScope, f: F) -> R {
    clear_callback_scope(scope);
    let prev = CURRENT_SCOPE.with(|c| c.replace(scope));
    let res = f();
    CURRENT_SCOPE.with(|c| c.set(prev));
    res
}

pub fn register_callback<F: FnMut() + 'static>(cb: F) -> isize {
    let id = NEXT_TAG.fetch_add(1, Ordering::Relaxed);
    let scope = CURRENT_SCOPE.with(|c| c.get());
    ACTION_CALLBACKS.with(|map| {
        map.borrow_mut().insert(id, Rc::new(RefCell::new(Box::new(cb))));
    });
    if scope != CallbackScope::Persistent {
        SCOPED_TAGS.with(|m| {
            m.borrow_mut().entry(scope).or_default().push(id);
        });
    }
    id as isize
}

pub fn bind_button<F: FnMut() + 'static>(mtm: MainThreadMarker, btn: &NSButton, cb: F) {
    let dispatcher = ActionDispatcher::shared(mtm);
    let tag = register_callback(cb);
    unsafe {
        btn.setTarget(Some(&dispatcher));
        btn.setAction(Some(sel!(handleAction:)));
        btn.setTag(tag);
    }
}

pub fn make_flat_button<F: FnMut() + 'static>(
    mtm: MainThreadMarker,
    frame: NSRect,
    title: &str,
    cb: F,
) -> Retained<NSButton> {
    let btn = NSButton::initWithFrame(mtm.alloc(), frame);
    btn.setBordered(false);
    #[allow(deprecated)]
    btn.setBezelStyle(NSBezelStyle::RegularSquare);
    let ns = NSString::from_str(title);
    btn.setTitle(&ns);
    bind_button(mtm, &btn, cb);
    btn
}

pub fn set_button_checked(item: &objc2_app_kit::NSMenuItem, checked: bool) {
    item.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
}

// Flipped NSView so top-to-bottom coordinates (y = 0 at top) work naturally like SwiftUI/HTML.
define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSFlippedView"]
    pub struct FlippedView;

    unsafe impl NSObjectProtocol for FlippedView {}

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        unsafe { msg_send![mtm.alloc::<Self>(), initWithFrame: frame] }
    }
}

pub fn size_to_fit_width(tf: &NSTextField, max_w: f64) -> CGSize {
    let sz = tf.sizeThatFits(NSSize::new(max_w, 1000.0));
    CGSize::new((sz.width + 4.0).min(max_w), sz.height)
}

#[derive(Default)]
pub struct DragCardState {
    index: usize,
    rects: Rc<RefCell<Vec<(f64, f64)>>>,
    start_y: f64,
    orig_y: f64,
    dragging: bool,
    on_click: Option<Rc<dyn Fn()>>,
    on_reorder: Option<Rc<dyn Fn(usize, usize)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSDraggableCardView"]
    #[ivars = RefCell<DragCardState>]
    pub struct DraggableCardView;

    unsafe impl NSObjectProtocol for DraggableCardView {}

    impl DraggableCardView {
        #[unsafe(method_id(initWithFrame:))]
        fn init_with_frame(this: Allocated<Self>, frame: NSRect) -> Retained<Self> {
            let this = this.set_ivars(RefCell::new(DragCardState::default()));
            unsafe { msg_send![super(this), initWithFrame: frame] }
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let Some(sv) = (unsafe { self.superview() }) else {
                return;
            };
            let pt = sv.convertPoint_fromView(event.locationInWindow(), None);
            let orig_y = self.frame().origin.y;
            let mut st = self.ivars().borrow_mut();
            st.start_y = pt.y;
            st.orig_y = orig_y;
            st.dragging = false;
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let Some(sv) = (unsafe { self.superview() }) else {
                return;
            };
            let pt = sv.convertPoint_fromView(event.locationInWindow(), None);
            let (orig_y, dy, entered_drag) = {
                let mut st = self.ivars().borrow_mut();
                let dy = pt.y - st.start_y;
                let mut entered = false;
                if !st.dragging && dy.abs() > 4.0 {
                    st.dragging = true;
                    entered = true;
                }
                if !st.dragging {
                    return;
                }
                (st.orig_y, dy, entered)
            };
            if entered_drag {
                self.setAlphaValue(0.86);
                if let Some(layer) = self.layer() {
                    layer.setZPosition(100.0);
                }
            }
            let mut fr = self.frame();
            fr.origin.y = (orig_y + dy).max(0.0);
            self.setFrame(fr);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            let (was_drag, index, orig_y, rects, on_click, on_reorder) = {
                let mut st = self.ivars().borrow_mut();
                let d = st.dragging;
                st.dragging = false;
                (
                    d,
                    st.index,
                    st.orig_y,
                    st.rects.clone(),
                    st.on_click.clone(),
                    st.on_reorder.clone(),
                )
            };

            if !was_drag {
                if let Some(cb) = on_click {
                    cb();
                }
                return;
            }

            self.setAlphaValue(1.0);
            if let Some(layer) = self.layer() {
                layer.setZPosition(0.0);
            }

            let fr = self.frame();
            let mid_y = fr.origin.y + fr.size.height * 0.5;
            let list = rects.borrow();
            let mut target = 0usize;
            for (i, (y0, y1)) in list.iter().enumerate() {
                let c_mid = (y0 + y1) * 0.5;
                if mid_y > c_mid {
                    target = i;
                }
            }
            // Refine target when dragging upward vs downward
            if !list.is_empty() {
                let mut best_idx = 0usize;
                let mut best_dist = f64::INFINITY;
                for (i, (y0, y1)) in list.iter().enumerate() {
                    let c_mid = (y0 + y1) * 0.5;
                    let dist = (mid_y - c_mid).abs();
                    if dist < best_dist {
                        best_dist = dist;
                        best_idx = i;
                    }
                }
                target = best_idx;
            }
            drop(list);

            if target != index {
                if let Some(cb) = on_reorder {
                    cb(index, target);
                    return;
                }
            }

            let mut reset = self.frame();
            reset.origin.y = orig_y;
            self.setFrame(reset);
        }
    }
);

impl DraggableCardView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        index: usize,
        rects: Rc<RefCell<Vec<(f64, f64)>>>,
        on_click: Option<Rc<dyn Fn()>>,
        on_reorder: Rc<dyn Fn(usize, usize)>,
    ) -> Retained<Self> {
        let obj: Retained<Self> = unsafe { msg_send![mtm.alloc::<Self>(), initWithFrame: frame] };
        {
            let mut st = obj.ivars().borrow_mut();
            st.index = index;
            st.rects = rects;
            st.on_click = on_click;
            st.on_reorder = Some(on_reorder);
        }
        obj
    }
}
