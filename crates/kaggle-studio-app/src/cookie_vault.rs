use crate::objc_helpers::run_on_main;
use block2::RcBlock;
use kaggle_core::config::cookies_dir;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{
    NSArray, NSDate, NSDictionary, NSHTTPCookie, NSHTTPCookieDomain, NSHTTPCookieExpires,
    NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookiePropertyKey, NSHTTPCookieSecure,
    NSHTTPCookieValue, NSObject, NSObjectProtocol, NSString, NSUUID,
};
use objc2_web_kit::{WKHTTPCookieStore, WKHTTPCookieStoreObserver, WKWebsiteDataStore};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    expires_timestamp: Option<f64>,
    is_secure: bool,
    #[serde(rename = "isHTTPOnly")]
    is_http_only: bool,
    same_site: Option<String>,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn data_store_for_uuid(mtm: MainThreadMarker, profile_uuid: Uuid) -> Retained<WKWebsiteDataStore> {
    let uuid_str = NSString::from_str(&profile_uuid.to_string());
    let ns_uuid = NSUUID::initWithUUIDString(NSUUID::alloc(), &uuid_str)
        .expect("valid profile UUID");
    unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&ns_uuid, mtm) }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KSCookieObserver"]
    #[ivars = std::cell::Cell<Uuid>]
    struct CookieObserver;

    unsafe impl NSObjectProtocol for CookieObserver {}

    impl CookieObserver {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Retained<Self> {
            let this = this.set_ivars(std::cell::Cell::new(Uuid::nil()));
            unsafe { msg_send![super(this), init] }
        }
    }

    unsafe impl WKHTTPCookieStoreObserver for CookieObserver {
        #[unsafe(method(cookiesDidChangeInCookieStore:))]
        fn cookies_did_change(&self, _cookie_store: &WKHTTPCookieStore) {
            let uuid = self.ivars().get();
            ProfileCookieVault::schedule_save(uuid);
        }
    }
);

pub struct ProfileCookieVault {
    profile_uuid: Uuid,
    data_store: Retained<WKWebsiteDataStore>,
    backup_path: PathBuf,
    has_restored: bool,
    is_restoring: bool,
    save_seq: u64,
    _observer: Retained<CookieObserver>,
}

thread_local! {
    static VAULTS: RefCell<HashMap<Uuid, ProfileCookieVault>> = RefCell::new(HashMap::new());
}

impl ProfileCookieVault {
    pub fn ensure(mtm: MainThreadMarker, profile_uuid: Uuid) {
        VAULTS.with(|map| {
            if map.borrow().contains_key(&profile_uuid) {
                return;
            }
            let data_store = data_store_for_uuid(mtm, profile_uuid);
            let backup_path = cookies_dir().join(format!("{}.json", profile_uuid.to_string().to_lowercase()));
            let observer: Retained<CookieObserver> = unsafe { msg_send![mtm.alloc::<CookieObserver>(), init] };
            observer.ivars().set(profile_uuid);
            let proto: &ProtocolObject<dyn WKHTTPCookieStoreObserver> = ProtocolObject::from_ref(&*observer);
            unsafe {
                data_store.httpCookieStore().addObserver(proto);
            }
            map.borrow_mut().insert(
                profile_uuid,
                ProfileCookieVault {
                    profile_uuid,
                    data_store,
                    backup_path,
                    has_restored: false,
                    is_restoring: false,
                    save_seq: 0,
                    _observer: observer,
                },
            );
        });
    }

    pub fn restore_if_needed<F: FnOnce() + 'static>(mtm: MainThreadMarker, profile_uuid: Uuid, then: F) {
        Self::ensure(mtm, profile_uuid);
        let (already_done, store, backup_path) = VAULTS.with(|map| {
            let mut m = map.borrow_mut();
            let v = m.get_mut(&profile_uuid).unwrap();
            let done = v.has_restored;
            v.has_restored = true;
            (done, v.data_store.clone(), v.backup_path.clone())
        });
        if already_done {
            then();
            return;
        }

        let then_cell = RefCell::new(Some(then));
        let store_clone = store.clone();
        let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
            let cookies_ref: &NSArray<NSHTTPCookie> = unsafe { cookies.as_ref() };
            let list = extract_cookies(cookies_ref);
            let has_auth = list.iter().any(|c| {
                c.name == "__Host-KAGGLEID" && c.expires_timestamp.map(|t| t > now_secs()).unwrap_or(true)
            });

            if has_auth {
                persist_snapshot(&backup_path, &list);
                if let Some(cb) = then_cell.borrow_mut().take() {
                    cb();
                }
                return;
            }

            let saved = fs::read_to_string(&backup_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<StoredCookie>>(&s).ok())
                .unwrap_or_default();

            if saved.is_empty() {
                if let Some(cb) = then_cell.borrow_mut().take() {
                    cb();
                }
                return;
            }

            let existing_keys: HashSet<String> = list
                .iter()
                .map(|c| format!("{}|{}|{}", c.domain, c.path, c.name))
                .collect();

            VAULTS.with(|map| {
                if let Some(v) = map.borrow_mut().get_mut(&profile_uuid) {
                    v.is_restoring = true;
                }
            });

            let http_store = unsafe { store_clone.httpCookieStore() };
            let to_restore: Vec<Retained<NSHTTPCookie>> = saved
                .into_iter()
                .filter(|item| {
                    let key = format!("{}|{}|{}", item.domain, item.path, item.name);
                    !existing_keys.contains(&key)
                })
                .filter_map(|item| build_ns_cookie(&item))
                .collect();

            if to_restore.is_empty() {
                VAULTS.with(|map| {
                    if let Some(v) = map.borrow_mut().get_mut(&profile_uuid) {
                        v.is_restoring = false;
                    }
                });
                if let Some(cb) = then_cell.borrow_mut().take() {
                    cb();
                }
                return;
            }

            let remaining = std::rc::Rc::new(std::cell::Cell::new(to_restore.len()));
            let then_rc = std::rc::Rc::new(RefCell::new(then_cell.borrow_mut().take()));
            for cookie in to_restore {
                let rem_c = remaining.clone();
                let then_c = then_rc.clone();
                let done_block = RcBlock::new(move || {
                    let left = rem_c.get().saturating_sub(1);
                    rem_c.set(left);
                    if left == 0 {
                        VAULTS.with(|map| {
                            if let Some(v) = map.borrow_mut().get_mut(&profile_uuid) {
                                v.is_restoring = false;
                            }
                        });
                        if let Some(cb) = then_c.borrow_mut().take() {
                            cb();
                        }
                    }
                });
                unsafe {
                    http_store.setCookie_completionHandler(&cookie, Some(&done_block));
                }
            }
        });

        unsafe {
            store.httpCookieStore().getAllCookies(&block);
        }
    }

    pub fn clear_backup(profile_uuid: Uuid) {
        VAULTS.with(|map| {
            if let Some(v) = map.borrow().get(&profile_uuid) {
                let _ = fs::remove_file(&v.backup_path);
            }
        });
    }

    fn schedule_save(profile_uuid: Uuid) {
        let (should_run, seq) = VAULTS.with(|map| {
            let mut m = map.borrow_mut();
            let Some(v) = m.get_mut(&profile_uuid) else {
                return (false, 0);
            };
            if v.is_restoring {
                return (false, 0);
            }
            v.save_seq += 1;
            (true, v.save_seq)
        });
        if !should_run {
            return;
        }

        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(450));
            run_on_main(move || {
                let (matches, store, backup_path) = VAULTS.with(|map| {
                    let m = map.borrow();
                    let Some(v) = m.get(&profile_uuid) else {
                        return (false, None, PathBuf::new());
                    };
                    (v.save_seq == seq && !v.is_restoring, Some(v.data_store.clone()), v.backup_path.clone())
                });
                if !matches {
                    return;
                }
                let Some(store) = store else { return };
                let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
                    let cookies_ref: &NSArray<NSHTTPCookie> = unsafe { cookies.as_ref() };
                    let list = extract_cookies(cookies_ref);
                    persist_snapshot(&backup_path, &list);
                });
                unsafe {
                    store.httpCookieStore().getAllCookies(&block);
                }
            });
        });
    }
}

fn extract_cookies(arr: &NSArray<NSHTTPCookie>) -> Vec<StoredCookie> {
    let now = now_secs();
    let count = arr.count();
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let c = arr.objectAtIndex(i);
        let dom = unsafe { c.domain() }.to_string().to_lowercase();
        if !dom.contains("kaggle.com") && !dom.contains("google.com") {
            continue;
        }
        let expires_ts = unsafe { c.expiresDate() }.map(|d| d.timeIntervalSince1970());
        if let Some(ts) = expires_ts {
            if ts <= now {
                continue;
            }
        }
        let same_site = unsafe { c.sameSitePolicy() }.map(|s| s.to_string());
        out.push(StoredCookie {
            name: unsafe { c.name() }.to_string(),
            value: unsafe { c.value() }.to_string(),
            domain: unsafe { c.domain() }.to_string(),
            path: unsafe { c.path() }.to_string(),
            expires_timestamp: expires_ts,
            is_secure: unsafe { c.isSecure() },
            is_http_only: unsafe { c.isHTTPOnly() },
            same_site,
        });
    }
    out
}

fn build_ns_cookie(item: &StoredCookie) -> Option<Retained<NSHTTPCookie>> {
    if let Some(ts) = item.expires_timestamp {
        if ts <= now_secs() {
            return None;
        }
    }
    unsafe {
        let mut keys: Vec<&NSHTTPCookiePropertyKey> = vec![
            NSHTTPCookieName,
            NSHTTPCookieValue,
            NSHTTPCookieDomain,
            NSHTTPCookiePath,
        ];
        let mut objs: Vec<Retained<objc2::runtime::AnyObject>> = vec![
            Retained::cast_unchecked(NSString::from_str(&item.name)),
            Retained::cast_unchecked(NSString::from_str(&item.value)),
            Retained::cast_unchecked(NSString::from_str(&item.domain)),
            Retained::cast_unchecked(NSString::from_str(&item.path)),
        ];
        if let Some(ts) = item.expires_timestamp {
            keys.push(NSHTTPCookieExpires);
            objs.push(Retained::cast_unchecked(NSDate::dateWithTimeIntervalSince1970(ts)));
        }
        if item.is_secure {
            keys.push(NSHTTPCookieSecure);
            objs.push(Retained::cast_unchecked(NSString::from_str("TRUE")));
        }
        let http_only_key = NSString::from_str("HttpOnly");
        if item.is_http_only {
            keys.push(&*(&*http_only_key as *const NSString as *const NSHTTPCookiePropertyKey));
            objs.push(Retained::cast_unchecked(NSString::from_str("TRUE")));
        }
        let obj_refs: Vec<&objc2::runtime::AnyObject> = objs.iter().map(|o| &**o).collect();
        let dict: Retained<NSDictionary<NSHTTPCookiePropertyKey, objc2::runtime::AnyObject>> =
            NSDictionary::from_slices(&keys, &obj_refs);
        let _ = http_only_key;
        unsafe { NSHTTPCookie::cookieWithProperties(&dict) }
    }
}

fn persist_snapshot(backup_path: &PathBuf, cookies: &[StoredCookie]) {
    if cookies.is_empty() {
        return;
    }
    let has_auth = cookies.iter().any(|c| c.name == "__Host-KAGGLEID");
    if !has_auth && backup_path.exists() {
        if let Ok(old_raw) = fs::read_to_string(backup_path) {
            if let Ok(old) = serde_json::from_str::<Vec<StoredCookie>>(&old_raw) {
                let now = now_secs();
                if old
                    .iter()
                    .any(|c| c.name == "__Host-KAGGLEID" && c.expires_timestamp.unwrap_or(0.0) > now)
                {
                    return;
                }
            }
        }
    }
    if let Some(dir) = backup_path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string(cookies) {
        if fs::write(backup_path, json).is_ok() {
            let _ = fs::set_permissions(backup_path, fs::Permissions::from_mode(0o600));
        }
    }
}
