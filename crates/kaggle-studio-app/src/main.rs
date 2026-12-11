mod app;
mod cookie_vault;
mod objc_helpers;
mod ui_monitor;
mod ui_studio;
mod web_workspace;

use objc2::runtime::ProtocolObject;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let start_background = args.iter().any(|a| a == "--background");

    let mtm = MainThreadMarker::new().expect("AppKit must run on main thread");
    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setActivationPolicy(if start_background {
        NSApplicationActivationPolicy::Accessory
    } else {
        NSApplicationActivationPolicy::Regular
    });

    let delegate = app::AppDelegate::new(mtm, start_background);
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    ns_app.run();
}
