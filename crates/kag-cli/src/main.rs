use chrono::Utc;
use futures::future::join_all;
use kaggle_core::api::KaggleApiClient;
use kaggle_core::config::{
    add_account_file, config_dir, expand_tilde, load_accounts, load_enriched_accounts,
    load_settings, remove_account_by_path, resolve_account, resolve_owner_account, save_settings,
    studio_socket_path, AuthKind, EnrichedAccount,
};
use kaggle_core::models::{
    format_elapsed, format_hours_minutes, is_standard_accelerator, normalize_accelerator_alias,
    short_accelerator_label,
};
use kaggle_core::theme::{MonitorTheme, StudioTheme};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const STUDIO_BIN: &str = "/Applications/Kaggle Studio.app/Contents/MacOS/KaggleStudio";

fn resolve_kaggle_python() -> String {
    if let Ok(custom) = std::env::var("KAG_PYTHON") {
        if !custom.trim().is_empty() {
            return custom;
        }
    }
    let uv_default = kaggle_core::config::home_dir()
        .join(".local/share/uv/tools/kaggle/bin/python");
    if uv_default.exists() {
        return uv_default.to_string_lossy().into_owned();
    }
    "python3".to_string()
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let code = run().await;
    std::process::exit(code);
}

async fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return 0;
    }

    let mut account_query: Option<String> = None;
    let mut use_all = false;
    let mut as_json = false;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if (arg == "-a" || arg == "--account") && i + 1 < argv.len() {
            account_query = Some(argv[i + 1].clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--account=") {
            account_query = Some(val.to_string());
            i += 1;
        } else if arg == "--all" && rest.is_empty() {
            use_all = true;
            i += 1;
        } else if arg == "--json" && rest.is_empty() {
            as_json = true;
            i += 1;
        } else {
            rest = argv[i..].to_vec();
            break;
        }
    }

    if rest.is_empty() {
        print_help();
        return 0;
    }

    let cmd = rest[0].as_str();
    let mut sub_args: Vec<String> = rest[1..].to_vec();

    if matches!(cmd, "accounts" | "status" | "running" | "quota" | "groups" | "which" | "theme" | "autosubmit")
        || matches!(
            (cmd, sub_args.first().map(|s| s.as_str())),
            (
                "kernels",
                Some("shared" | "list" | "status" | "logs")
            ) | ("datasets", Some("list" | "metadata"))
                | ("competitions", Some("list" | "submissions" | "leaderboard" | "autosubmit"))
                | ("models", Some("list"))
        )
    {
        if sub_args.iter().any(|a| a == "--json") {
            as_json = true;
            sub_args.retain(|a| a != "--json");
        }
        if sub_args.iter().any(|a| a == "--all") {
            use_all = true;
            sub_args.retain(|a| a != "--all");
        }
    }

    let accounts = load_enriched_accounts();
    let api = KaggleApiClient::new();

    match cmd {
        "accounts" => cmd_accounts(&accounts, &sub_args, as_json),
        "which" => match resolve_account(&accounts, account_query.as_deref()) {
            Ok(acc) => {
                println!("{}. {} ({}) -> {}", acc.index, acc.username, acc.config.label, acc.config.path);
                0
            }
            Err(e) => die(&e),
        },
        "theme" => cmd_theme(&sub_args),
        "open" => cmd_open(&accounts, &sub_args),
        "status" | "running" | "quota" => {
            let selected: Vec<EnrichedAccount> = if account_query.is_some() && !use_all {
                match resolve_account(&accounts, account_query.as_deref()) {
                    Ok(a) => vec![a.clone()],
                    Err(e) => return die(&e),
                }
            } else {
                accounts
            };
            cmd_status(&api, &selected, as_json, cmd == "running", cmd == "quota").await
        }
        "groups" => cmd_groups(&api, &accounts, account_query.as_deref(), &sub_args, as_json).await,
        "autosubmit" => cmd_autosubmit(&api, &accounts, account_query.as_deref(), &sub_args, as_json).await,
        "datasets" => match sub_args.first().map(|s| s.as_str()) {
            Some("share") => cmd_datasets_share(&api, &accounts, account_query.as_deref(), &sub_args[1..], false).await,
            Some("unshare") => cmd_datasets_share(&api, &accounts, account_query.as_deref(), &sub_args[1..], true).await,
            Some("list") => cmd_datasets_list(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("metadata") => cmd_datasets_meta(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            _ => run_python_kaggle_passthrough(&accounts, account_query.as_deref(), &rest),
        },
        "__cleanup-worker" => cmd_cleanup_worker(&api, &accounts, &sub_args).await,
        "kernels" => match sub_args.first().map(|s| s.as_str()) {
            Some("shared") => cmd_kernels_shared(&api, &accounts, account_query.as_deref(), use_all, as_json).await,
            Some("share") => cmd_kernels_share(&accounts, account_query.as_deref(), &sub_args[1..]),
            Some("stop" | "cancel") => {
                cmd_kernels_stop(&api, &accounts, account_query.as_deref(), &sub_args[1..], use_all, as_json).await
            }
            Some("delete" | "rm") => cmd_kernels_delete(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("list") => cmd_kernels_list(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("status") => cmd_kernels_status(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("logs") => cmd_kernels_logs(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("pull") => cmd_kernels_pull(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("output") => cmd_kernels_output(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("push") => cmd_kernels_push(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("run") => cmd_kernels_run(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            _ => run_python_kaggle_passthrough(&accounts, account_query.as_deref(), &rest),
        },
        "competitions" => match sub_args.first().map(|s| s.as_str()) {
            Some("list") => cmd_competitions_list(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("submissions") => cmd_competitions_submissions(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("leaderboard") => cmd_competitions_leaderboard(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("accelerators" | "accel") => cmd_competitions_accelerators(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            Some("bridge") => cmd_competitions_bridge(&api, &accounts, account_query.as_deref(), &sub_args[1..]).await,
            Some("autosubmit") => cmd_autosubmit(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            _ => run_python_kaggle_passthrough(&accounts, account_query.as_deref(), &rest),
        },
        "models" => match sub_args.first().map(|s| s.as_str()) {
            Some("list") => cmd_models_list(&api, &accounts, account_query.as_deref(), &sub_args[1..], as_json).await,
            _ => run_python_kaggle_passthrough(&accounts, account_query.as_deref(), &rest),
        },
        _ => run_python_kaggle_passthrough(&accounts, account_query.as_deref(), &rest),
    }
}

fn die(msg: &str) -> i32 {
    eprintln!("{msg}");
    1
}

fn require_auth(acc: &EnrichedAccount) -> Result<&AuthKind, String> {
    acc.auth.as_ref().map_err(|e| format!("{}: {e}", acc.username))
}

async fn cmd_status(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    as_json: bool,
    only_running: bool,
    only_quota: bool,
) -> i32 {
    let snaps = api.fetch_all_snapshots(accounts).await;
    let now = Utc::now();

    if as_json {
        if only_running {
            let out: Vec<Value> = snaps
                .iter()
                .flat_map(|s| {
                    s.active_kernels.iter().map(move |k| {
                        json!({
                            "username": s.username,
                            "label": s.label,
                            "ref": k.kernel_ref,
                            "title": k.title,
                            "status": k.status.display_label(),
                            "hardware": k.hardware_label(),
                            "started_at": k.started_at,
                            "elapsed_seconds": k.started_at.map(|st| (now - st).num_seconds().max(0)),
                            "elapsed_human": format_elapsed(k.started_at, now),
                            "url": k.web_url(),
                        })
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
            return 0;
        }
        let out: Vec<Value> = snaps
            .iter()
            .map(|s| {
                let q = s.quota.as_ref().map(|qs| {
                    let fmt_q = |aq: &kaggle_core::models::AcceleratorQuota| {
                        json!({
                            "used_seconds": (aq.used_seconds * 100.0).round() / 100.0,
                            "reserved_seconds": (aq.reserved_seconds * 100.0).round() / 100.0,
                            "remaining_seconds": (aq.remaining_seconds() * 100.0).round() / 100.0,
                            "total_seconds": (aq.total_seconds * 100.0).round() / 100.0,
                            "remaining_human": format_hours_minutes(aq.remaining_seconds()),
                            "total_human": format_hours_minutes(aq.total_seconds),
                        })
                    };
                    json!({
                        "refresh_time": qs.refresh_time,
                        "gpu": qs.gpu.as_ref().map(fmt_q),
                        "tpu": qs.tpu.as_ref().map(fmt_q),
                    })
                });
                let ks: Vec<Value> = s
                    .active_kernels
                    .iter()
                    .map(|k| {
                        json!({
                            "ref": k.kernel_ref,
                            "title": k.title,
                            "status": k.status.display_label(),
                            "hardware": k.hardware_label(),
                            "started_at": k.started_at,
                            "elapsed_seconds": k.started_at.map(|st| (now - st).num_seconds().max(0)),
                            "elapsed_human": format_elapsed(k.started_at, now),
                            "url": k.web_url(),
                        })
                    })
                    .collect();
                json!({
                    "index": s.index,
                    "username": s.username,
                    "label": s.label,
                    "path": s.path,
                    "error": s.error,
                    "quota": q,
                    "active_kernels": ks,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return 0;
    }

    if only_running {
        let mut found = false;
        for s in &snaps {
            for k in &s.active_kernels {
                found = true;
                println!(
                    "[{}] {} | {} | {} | {} ({})",
                    s.username,
                    k.status.display_label(),
                    k.hardware_label(),
                    format_elapsed(k.started_at, now),
                    k.kernel_ref,
                    k.title
                );
            }
        }
        if !found {
            println!("No running kernels.");
        }
        return 0;
    }

    for s in &snaps {
        println!("=== {}. {} ({}) ===", s.index, s.username, s.label);
        if let Some(err) = &s.error {
            println!("  ERROR: {err}");
            continue;
        }
        if let Some(q) = &s.quota {
            if let Some(gpu) = &q.gpu {
                let res_note = if gpu.reserved_seconds > 60.0 {
                    format!(", +{} res", format_hours_minutes(gpu.reserved_seconds))
                } else {
                    String::new()
                };
                let reset_str = q
                    .refresh_time
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_default();
                println!(
                    "  GPU: {} left / {}  (used {}{}, resets {})",
                    format_hours_minutes(gpu.remaining_seconds()),
                    format_hours_minutes(gpu.total_seconds),
                    format_hours_minutes(gpu.used_seconds),
                    res_note,
                    reset_str
                );
            }
            if let Some(tpu) = &q.tpu {
                println!(
                    "  TPU: {} left / {}",
                    format_hours_minutes(tpu.remaining_seconds()),
                    format_hours_minutes(tpu.total_seconds)
                );
            }
        }
        if !only_quota {
            if s.active_kernels.is_empty() {
                println!("  * No running kernels");
            } else {
                for k in &s.active_kernels {
                    println!(
                        "  * [{}] {} | {} | running {}",
                        k.status.display_label(),
                        k.kernel_ref,
                        k.hardware_label(),
                        format_elapsed(k.started_at, now)
                    );
                }
            }
        }
    }
    0
}

fn cmd_accounts(accounts: &[EnrichedAccount], args: &[String], as_json: bool) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let default_acc = resolve_account(accounts, None).ok();

    match sub {
        "list" | "ls" => {
            if as_json {
                let list: Vec<Value> = accounts
                    .iter()
                    .map(|a| {
                        json!({
                            "index": a.index,
                            "username": a.username,
                            "label": a.config.label,
                            "path": a.config.path,
                            "is_default": default_acc.map(|d| d.config.path == a.config.path).unwrap_or(false),
                            "error": a.auth.as_ref().err(),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
                return 0;
            }
            for a in accounts {
                let mark = if default_acc.map(|d| d.config.path == a.config.path).unwrap_or(false) {
                    "*"
                } else {
                    " "
                };
                let err = a.auth.as_ref().err().map(|e| format!(" [ERR: {e}]")).unwrap_or_default();
                println!("{mark} {}. {} ({}) -> {}{err}", a.index, a.username, a.config.label, a.config.path);
            }
            0
        }
        "add" => {
            if rest.is_empty() {
                return die("Usage: kag accounts add <path/to/kaggle.json> [--label <name>]");
            }
            let file_path = expand_tilde(&rest[0]);
            let mut label: Option<&str> = None;
            if let Some(pos) = rest.iter().position(|x| x == "--label") {
                if pos + 1 < rest.len() {
                    label = Some(rest[pos + 1].as_str());
                }
            }
            match add_account_file(&file_path, label) {
                Ok(added) => {
                    println!("Added {} ({})", added.label, added.path);
                    0
                }
                Err(e) => die(&e),
            }
        }
        "remove" | "rm" => {
            if rest.is_empty() {
                return die("Usage: kag accounts remove <name_or_index>");
            }
            match resolve_account(accounts, Some(&rest[0])) {
                Ok(target) => match remove_account_by_path(&target.config.path) {
                    Ok(()) => {
                        println!("Removed {} ({})", target.username, target.config.label);
                        0
                    }
                    Err(e) => die(&e),
                },
                Err(e) => die(&e),
            }
        }
        "default" => {
            if rest.is_empty() {
                if let Some(d) = default_acc {
                    println!("{} ({})", d.username, d.config.label);
                }
                return 0;
            }
            match resolve_account(accounts, Some(&rest[0])) {
                Ok(target) => {
                    let mut settings = load_settings();
                    settings.default_account = Some(target.username.clone());
                    if let Err(e) = save_settings(&settings) {
                        return die(&e);
                    }
                    println!("Default account set to {} ({})", target.username, target.config.label);
                    0
                }
                Err(e) => die(&e),
            }
        }
        _ => die(&format!("Unknown accounts subcommand '{sub}'. Use: list, add, remove, default")),
    }
}

fn cmd_theme(args: &[String]) -> i32 {
    let mut settings = load_settings();
    if args.is_empty() {
        println!(
            "monitor: {}\nstudio:  {}",
            settings.monitor_theme.display_name(),
            settings.studio_theme.display_name()
        );
        return 0;
    }
    if args.len() < 2 {
        return die("Usage: kag theme monitor <obsidian|kaggle|light> | kag theme studio <kaggle|light>");
    }
    let target = args[0].to_lowercase();
    let val = args[1].to_lowercase();
    match target.as_str() {
        "monitor" => {
            settings.monitor_theme = match val.as_str() {
                "obsidian" | "dark" | "antigravity" => MonitorTheme::Obsidian,
                "kaggle" | "kaggle_dark" | "kaggle-dark" => MonitorTheme::KaggleDark,
                "light" => MonitorTheme::Light,
                _ => return die("Monitor themes: obsidian, kaggle, light"),
            };
        }
        "studio" => {
            settings.studio_theme = match val.as_str() {
                "kaggle" | "kaggle_dark" | "kaggle-dark" | "dark" => StudioTheme::KaggleDark,
                "light" => StudioTheme::Light,
                _ => return die("Studio themes: kaggle, light"),
            };
        }
        _ => return die("Target must be 'monitor' or 'studio'."),
    }
    if let Err(e) = save_settings(&settings) {
        return die(&e);
    }
    let _ = studio_rpc_optional(&json!({ "action": "reload_theme" }));
    println!(
        "Updated themes — monitor: {}, studio: {}",
        settings.monitor_theme.display_name(),
        settings.studio_theme.display_name()
    );
    0
}

async fn cmd_groups(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] groups <group-slug> [--json]\nExample: kag groups my-team");
        return 0;
    }
    let slug = &args[0];
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.list_group_memberships(auth, slug).await {
        Ok(v) => {
            let empty = vec![];
            let members = v.get("memberships").and_then(|m| m.as_array()).unwrap_or(&empty);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "group": slug, "memberships": members })).unwrap()
                );
                return 0;
            }
            println!("Group '{slug}' ({} members):", members.len());
            for m in members {
                let u = m.get("username").and_then(|x| x.as_str()).unwrap_or("");
                let uid = m.get("userId").and_then(|x| x.as_i64()).unwrap_or(0);
                println!("  - {u} (userId={uid})");
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_datasets_share(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    unshare: bool,
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        let verb = if unshare { "unshare" } else { "share" };
        println!(
            "Usage: kag datasets {verb} <owner/dataset-slug> [options]\n\nOptions:\n  --group <slug>        Share/unshare with a Kaggle group (e.g. my-team)\n  --user <username>     Share/unshare with a username (repeatable)\n  --all-accounts        Share/unshare with all configured accounts\n  --role <role>         READER | WRITER | ADMIN (default: WRITER)\n  --private / --public  Optionally toggle privacy"
        );
        return 0;
    }
    let dataset_ref = &args[0];
    let Some((owner, slug)) = dataset_ref.split_once('/') else {
        return die("Dataset must be in '<owner>/<dataset-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    let mut groups: Vec<String> = Vec::new();
    let mut users: Vec<String> = Vec::new();
    let mut role = "WRITER".to_string();
    let mut all_accounts = false;
    let mut set_private: Option<bool> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--group" | "-g" if i + 1 < args.len() => {
                groups.push(args[i + 1].clone());
                i += 2;
            }
            "--user" | "-u" if i + 1 < args.len() => {
                users.push(args[i + 1].clone());
                i += 2;
            }
            "--role" | "-r" if i + 1 < args.len() => {
                role = args[i + 1].to_uppercase();
                if !matches!(role.as_str(), "READER" | "WRITER" | "ADMIN") {
                    return die("Role must be READER, WRITER, or ADMIN.");
                }
                i += 2;
            }
            "--all-accounts" => {
                all_accounts = true;
                i += 1;
            }
            "--private" => {
                set_private = Some(true);
                i += 1;
            }
            "--public" => {
                set_private = Some(false);
                i += 1;
            }
            other => return die(&format!("Unknown option: {other}")),
        }
    }

    if all_accounts {
        for a in accounts {
            if !a.username.eq_ignore_ascii_case(owner) {
                users.push(a.username.clone());
            }
        }
    }
    if groups.is_empty() && users.is_empty() && set_private.is_none() {
        return die("Specify --group <slug>, --user <username>, or --all-accounts.");
    }

    let meta = match api.get_dataset_metadata(auth, owner, slug).await {
        Ok(v) => v,
        Err(e) => return die(&format!("GetDatasetMetadata failed: {e}")),
    };
    let info = meta.get("info").cloned().unwrap_or_else(|| json!({}));

    let mut existing: HashMap<(String, String), Value> = HashMap::new();
    if let Some(arr) = info.get("collaborators").and_then(|c| c.as_array()) {
        for c in arr {
            if let Some(g) = c.get("groupSlug").and_then(|s| s.as_str()) {
                existing.insert(("group".into(), g.to_lowercase()), c.clone());
            } else if let Some(u) = c.get("username").and_then(|s| s.as_str()) {
                existing.insert(("user".into(), u.to_lowercase()), c.clone());
            }
        }
    }

    if unshare {
        for g in &groups {
            existing.remove(&("group".into(), g.to_lowercase()));
        }
        for u in &users {
            existing.remove(&("user".into(), u.to_lowercase()));
        }
    } else {
        for g in &groups {
            existing.insert(("group".into(), g.to_lowercase()), json!({ "groupSlug": g, "role": role }));
        }
        for u in &users {
            existing.insert(("user".into(), u.to_lowercase()), json!({ "username": u, "role": role }));
        }
    }

    let collaborators: Vec<Value> = existing.into_values().collect();
    let licenses: Vec<Value> = info
        .get("licenses")
        .and_then(|l| l.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.get("name").map(|n| json!({ "name": n })))
                .collect()
        })
        .unwrap_or_default();

    let mut settings = json!({
        "title": info.get("title").and_then(|x| x.as_str()).unwrap_or(""),
        "subtitle": info.get("subtitle").and_then(|x| x.as_str()).unwrap_or(""),
        "description": info.get("description").and_then(|x| x.as_str()).unwrap_or(""),
        "isPrivate": set_private.unwrap_or_else(|| info.get("isPrivate").and_then(|x| x.as_bool()).unwrap_or(false)),
        "keywords": info.get("keywords").cloned().unwrap_or_else(|| json!([])),
        "licenses": licenses,
        "collaborators": collaborators,
    });
    if let Some(freq) = info.get("expectedUpdateFrequency") {
        settings["expectedUpdateFrequency"] = freq.clone();
    }
    if let Some(src) = info.get("userSpecifiedSources") {
        settings["userSpecifiedSources"] = src.clone();
    }
    if let Some(data) = info.get("data") {
        settings["data"] = data.clone();
    }

    match api.update_dataset_metadata(auth, owner, slug, settings.clone()).await {
        Ok(resp) => {
            if let Some(errs) = resp.get("errors").and_then(|e| e.as_array()) {
                if !errs.is_empty() {
                    let msg = errs
                        .iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    return die(&format!("Errors: {msg}"));
                }
            }
            println!("Updated collaborators on {dataset_ref} (as {}):", acc.username);
            let collabs = settings.get("collaborators").and_then(|c| c.as_array()).unwrap();
            if collabs.is_empty() {
                println!("  (none)");
            } else {
                for c in collabs {
                    let target = if let Some(g) = c.get("groupSlug").and_then(|x| x.as_str()) {
                        format!("group:{g}")
                    } else {
                        format!("user:{}", c.get("username").and_then(|x| x.as_str()).unwrap_or(""))
                    };
                    let r = c.get("role").and_then(|x| x.as_str()).unwrap_or("");
                    println!("  - {target} ({r})");
                }
            }
            0
        }
        Err(e) => die(&format!("UpdateDatasetMetadata failed: {e}")),
    }
}

async fn cmd_datasets_list(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return run_python_kaggle_passthrough(accounts, account_query, &["datasets".into(), "list".into(), "--help".into()]);
    }
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let mine = args.iter().any(|a| a == "--mine" || a == "-m");
    let mut search: Option<String> = None;
    let mut page_size = 20u32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--search" | "-s" if i + 1 < args.len() => {
                search = Some(args[i + 1].clone());
                i += 2;
            }
            "--page-size" if i + 1 < args.len() => {
                page_size = args[i + 1].parse().unwrap_or(20);
                i += 2;
            }
            _ => i += 1,
        }
    }
    match api.list_datasets(auth, mine, search.as_deref(), page_size).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let items = v.get("datasets").and_then(|d| d.as_array()).unwrap_or(&empty);
            for d in items {
                let r = d.get("ref").and_then(|x| x.as_str()).unwrap_or("");
                let t = d.get("title").and_then(|x| x.as_str()).unwrap_or("");
                println!("{r:<48} | {t}");
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_datasets_meta(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    _as_json: bool,
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        return run_python_kaggle_passthrough(accounts, account_query, &["datasets".into(), "metadata".into(), "--help".into()]);
    }
    let Some((owner, slug)) = args[0].split_once('/') else {
        return die("Dataset must be in '<owner>/<dataset-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.get_dataset_metadata(auth, owner, slug).await {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_shared(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    use_all: bool,
    as_json: bool,
) -> i32 {
    let selected: Vec<&EnrichedAccount> = if account_query.is_some() && !use_all {
        match resolve_account(accounts, account_query) {
            Ok(a) => vec![a],
            Err(e) => return die(&e),
        }
    } else {
        accounts.iter().collect()
    };

    let futs = selected.iter().map(|acc| async move {
        let ks = match &acc.auth {
            Ok(auth) => api
                .list_kernels(auth, "COLLABORATION", "DATE_RUN", 25, None, None)
                .await
                .ok()
                .and_then(|v| v.get("kernels").cloned())
                .unwrap_or_else(|| json!([])),
            Err(_) => json!([]),
        };
        json!({ "username": acc.username, "kernels": ks })
    });
    let results = join_all(futs).await;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&results).unwrap());
        return 0;
    }
    for item in results {
        let uname = item.get("username").and_then(|x| x.as_str()).unwrap_or("");
        println!("=== Shared with {uname} ===");
        let empty = vec![];
        let ks = item.get("kernels").and_then(|x| x.as_array()).unwrap_or(&empty);
        if ks.is_empty() {
            println!("  (none)");
        }
        for k in ks {
            let r = k.get("ref").and_then(|x| x.as_str()).unwrap_or("");
            let t = k.get("title").and_then(|x| x.as_str()).unwrap_or("");
            let lr = k.get("lastRunTime").and_then(|x| x.as_str()).unwrap_or("");
            println!("  - {r} | {t} | lastRun={lr}");
        }
    }
    0
}

async fn cmd_kernels_list(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return run_python_kaggle_passthrough(accounts, account_query, &["kernels".into(), "list".into(), "--help".into()]);
    }
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let mine = args.iter().any(|a| a == "--mine" || a == "-m");
    let mut search: Option<String> = None;
    let mut user: Option<String> = None;
    let mut sort_by = "DATE_RUN".to_string();
    let mut page_size = 20u32;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--search" | "-s" if i + 1 < args.len() => {
                search = Some(args[i + 1].clone());
                i += 2;
            }
            "--user" if i + 1 < args.len() => {
                user = Some(args[i + 1].clone());
                i += 2;
            }
            "--sort-by" if i + 1 < args.len() => {
                sort_by = match args[i + 1].to_lowercase().as_str() {
                    "daterun" | "date_run" => "DATE_RUN",
                    "datecreated" | "date_created" => "DATE_CREATED",
                    "votecount" | "vote_count" => "VOTE_COUNT",
                    "viewcount" | "view_count" => "VIEW_COUNT",
                    "relevance" => "RELEVANCE",
                    _ => "HOTNESS",
                }
                .to_string();
                i += 2;
            }
            "--page-size" if i + 1 < args.len() => {
                page_size = args[i + 1].parse().unwrap_or(20);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let group = if mine { "PROFILE" } else { "EVERYONE" };
    match api
        .list_kernels(auth, group, &sort_by, page_size, search.as_deref(), user.as_deref())
        .await
    {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let ks = v.get("kernels").and_then(|k| k.as_array()).unwrap_or(&empty);
            if ks.is_empty() {
                println!("Not found");
                return 0;
            }
            for k in ks {
                let r = k.get("ref").and_then(|x| x.as_str()).unwrap_or("");
                let t = k.get("title").and_then(|x| x.as_str()).unwrap_or("");
                let lr = k.get("lastRunTime").and_then(|x| x.as_str()).unwrap_or("");
                println!("{r:<50} | {t:<38} | {lr}");
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_status(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] kernels status <owner/kernel-slug> [--json]");
        return 0;
    }
    let Some((owner, slug)) = args[0].split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.get_kernel_status(auth, owner, slug).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
            } else {
                let st = v.get("status").and_then(|x| x.as_str()).unwrap_or("UNKNOWN");
                println!("{} has status \"{}\"", args[0], st);
                if let Some(msg) = v.get("failureMessage").and_then(|x| x.as_str()).filter(|m| !m.is_empty()) {
                    println!("Failure message: \"{msg}\"");
                }
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_logs(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] kernels logs <owner/kernel-slug>");
        return 0;
    }
    let Some((owner, slug)) = args[0].split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.list_kernel_output(auth, owner, slug).await {
        Ok(v) => {
            let log = v.get("log").and_then(|x| x.as_str()).unwrap_or("");
            print!("{log}");
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_pull(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] kernels pull <owner/kernel-slug> [-p <dir>] [-m]");
        return 0;
    }
    let Some((owner, slug)) = args[0].split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let mut out_dir = PathBuf::from(".");
    let mut write_meta = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-p" | "--path" if i + 1 < args.len() => {
                out_dir = expand_tilde(&args[i + 1]);
                i += 2;
            }
            "-m" | "--metadata" => {
                write_meta = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let resp = match api.get_kernel(auth, owner, slug).await {
        Ok(v) => v,
        Err(e) => return die(&e),
    };
    let meta = resp.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let blob = resp.get("blob").cloned().unwrap_or_else(|| json!({}));
    let ktype = blob.get("kernelType").and_then(|x| x.as_str()).unwrap_or("notebook");
    let lang = blob.get("language").and_then(|x| x.as_str()).unwrap_or("python");
    let ext = match (ktype, lang) {
        ("notebook", _) => "ipynb",
        (_, "r") => "R",
        (_, "rmarkdown") => "Rmd",
        _ => "py",
    };
    let source = blob.get("source").and_then(|x| x.as_str()).unwrap_or("");
    if let Err(e) = fs::create_dir_all(&out_dir) {
        return die(&e.to_string());
    }
    let code_path = out_dir.join(format!("{slug}.{ext}"));
    if let Err(e) = fs::write(&code_path, source) {
        return die(&e.to_string());
    }
    println!("Source code downloaded to {}", code_path.display());

    if write_meta {
        let md = json!({
            "id": meta.get("ref").and_then(|x| x.as_str()).unwrap_or(args[0].as_str()),
            "title": meta.get("title").and_then(|x| x.as_str()).unwrap_or(slug),
            "code_file": format!("{slug}.{ext}"),
            "language": meta.get("language").and_then(|x| x.as_str()).unwrap_or(lang),
            "kernel_type": meta.get("kernelType").and_then(|x| x.as_str()).unwrap_or(ktype),
            "is_private": meta.get("isPrivate").and_then(|x| x.as_bool()).unwrap_or(true),
            "enable_gpu": meta.get("enableGpu").and_then(|x| x.as_bool()).unwrap_or(false),
            "enable_tpu": meta.get("enableTpu").and_then(|x| x.as_bool()).unwrap_or(false),
            "enable_internet": meta.get("enableInternet").and_then(|x| x.as_bool()).unwrap_or(true),
            "dataset_sources": meta.get("datasetDataSources").cloned().unwrap_or_else(|| json!([])),
            "competition_sources": meta.get("competitionDataSources").cloned().unwrap_or_else(|| json!([])),
            "kernel_sources": meta.get("kernelDataSources").cloned().unwrap_or_else(|| json!([])),
            "model_sources": meta.get("modelDataSources").cloned().unwrap_or_else(|| json!([])),
        });
        let md_path = out_dir.join("kernel-metadata.json");
        if let Err(e) = fs::write(&md_path, serde_json::to_string_pretty(&md).unwrap()) {
            return die(&e.to_string());
        }
        println!("Metadata downloaded to {}", md_path.display());
    }
    0
}

async fn cmd_kernels_output(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] kernels output <owner/kernel-slug> [-p <dir>]");
        return 0;
    }
    let Some((owner, slug)) = args[0].split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let mut out_dir = PathBuf::from(".");
    let mut i = 1;
    while i < args.len() {
        if (args[i] == "-p" || args[i] == "--path") && i + 1 < args.len() {
            out_dir = expand_tilde(&args[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let out = match api.list_kernel_output(auth, owner, slug).await {
        Ok(v) => v,
        Err(e) => return die(&e),
    };
    let empty = vec![];
    let files = out.get("files").and_then(|f| f.as_array()).unwrap_or(&empty);
    if let Err(e) = fs::create_dir_all(&out_dir) {
        return die(&e.to_string());
    }
    let futs = files.iter().filter_map(|f| {
        let url = f.get("url").and_then(|u| u.as_str())?;
        let name = f.get("fileName").and_then(|n| n.as_str())?;
        let dest = out_dir.join(name);
        Some(async move {
            let res = api.download_url_to_file(auth, url, &dest).await;
            (dest, res)
        })
    });
    for (dest, res) in join_all(futs).await {
        match res {
            Ok(bytes) => println!("Output file downloaded to {} ({bytes} bytes)", dest.display()),
            Err(e) => eprintln!("Failed {}: {e}", dest.display()),
        }
    }
    if let Some(log) = out.get("log").and_then(|l| l.as_str()).filter(|l| !l.is_empty()) {
        let log_path = out_dir.join(format!("{slug}.log"));
        let _ = fs::write(&log_path, log);
        println!("Kernel log downloaded to {}", log_path.display());
    }
    0
}

fn normalize_notebook_json(raw: &str) -> Result<String, String> {
    let mut doc: Value = serde_json::from_str(raw).map_err(|e| format!("Invalid notebook JSON: {e}"))?;
    if let Some(cells) = doc.get_mut("cells").and_then(|c| c.as_array_mut()) {
        for cell in cells {
            if cell.get("cell_type").and_then(|t| t.as_str()) == Some("code") {
                if cell.get("outputs").is_some() {
                    cell["outputs"] = json!([]);
                }
            }
            if let Some(arr) = cell.get("source").and_then(|s| s.as_array()) {
                let joined: String = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("");
                cell["source"] = json!(joined);
            }
        }
    }
    serde_json::to_string(&doc).map_err(|e| e.to_string())
}

fn slugify_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.len() < 5 {
        format!("{trimmed}-run-nb")
    } else {
        trimmed
    }
}

fn clean_comp_slug(raw: &str) -> String {
    raw.trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_string()
}

async fn resolve_accelerator_choice(
    api: &KaggleApiClient,
    auth: &AuthKind,
    requested: Option<&str>,
    competition: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(req) = requested.map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if req.eq_ignore_ascii_case("auto") {
        let Some(comp) = competition else {
            return Err("--accelerator auto requires a competition dataset (--competition <slug>).".to_string());
        };
        let detected = api.detect_competition_accelerators(auth, comp, 20).await?;
        if let Some(best) = detected.first() {
            eprintln!(
                "Auto-detected accelerator for '{comp}': {} ({}, seen in {} recent kernels)",
                best.machine_shape, best.label, best.count
            );
            return Ok(Some(best.machine_shape.clone()));
        }
        return Err(format!(
            "Could not auto-detect an accelerator from recent kernels in '{comp}'. Specify one explicitly with --accelerator <shape> (e.g. pro6000, h100, l4x4, t4)."
        ));
    }
    Ok(Some(normalize_accelerator_alias(req)))
}

fn bridge_slug_for_comp(comp_slug: &str) -> String {
    let mut s = format!("comp-data-{}", slugify_name(comp_slug));
    if s.len() > 50 {
        s.truncate(50);
        s = s.trim_end_matches('-').to_string();
    }
    s
}

/// Converts a secondary competition dataset into a CPU notebook's output (`<owner>/comp-data-<comp>`)
/// so it can be attached via `kernelDataSources` without adding a 2nd competition to `competitionDataSources`
/// (which would disable competition-exclusive accelerators like NvidiaRtxPro6000 / H100).
async fn ensure_competition_bridge(
    api: &KaggleApiClient,
    auth: &AuthKind,
    username: &str,
    comp_slug: &str,
    rebuild: bool,
    dry_run: bool,
) -> Result<String, String> {
    let bridge_slug = bridge_slug_for_comp(comp_slug);
    let kernel_ref = format!("{username}/{bridge_slug}");
    if dry_run {
        eprintln!(
            "[dry-run] Would bridge secondary competition '{comp_slug}' via CPU output notebook '{kernel_ref}' (mounted at /kaggle/input/{bridge_slug}/)"
        );
        return Ok(kernel_ref);
    }

    if !rebuild {
        if let Ok(st) = api.get_kernel_status(auth, username, &bridge_slug).await {
            let status = st.get("status").and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
            if status == "COMPLETE" {
                eprintln!(
                    "Reusing existing CPU data-bridge notebook '{kernel_ref}' for competition '{comp_slug}' (mounted at /kaggle/input/{bridge_slug}/)"
                );
                return Ok(kernel_ref);
            }
            if status == "RUNNING" || status == "QUEUED" {
                eprintln!("Waiting for already-running bridge notebook '{kernel_ref}' ({status})...");
                return wait_for_bridge_completion(api, auth, username, &bridge_slug, &kernel_ref).await;
            }
        }
    }

    let script = format!(
        r#"import pathlib, shutil, sys

comp = {comp_json}
src_root = pathlib.Path("/kaggle/input")
dst_root = pathlib.Path("/kaggle/working")
candidates = [
    src_root / comp,
    src_root / "competitions" / comp,
]
src = next((p for p in candidates if p.exists()), None)
if src is None:
    print(f"Warning: {{candidates}} not found, falling back to {{src_root}}")
    src = src_root

print(f"Bridging competition dataset '{{comp}}' from {{src}} -> {{dst_root}}")
count = 0
for item in sorted(src.iterdir()):
    target = dst_root / item.name
    if item.is_dir():
        shutil.copytree(item, target, dirs_exist_ok=True)
    else:
        shutil.copy2(item, target)
    count += 1
    print(f"  copied {{item.name}}")
print(f"Done: copied {{count}} top-level entries to {{dst_root}}")
"#,
        comp_json = serde_json::to_string(comp_slug).unwrap()
    );

    let title = format!("Comp Data {}", comp_slug.replace('-', " "));
    let payload = json!({
        "slug": kernel_ref,
        "newTitle": title,
        "text": script,
        "language": "python",
        "kernelType": "script",
        "isPrivate": true,
        "enableGpu": false,
        "enableTpu": false,
        "enableInternet": false,
        "datasetDataSources": [],
        "kernelDataSources": [],
        "competitionDataSources": [comp_slug],
        "modelDataSources": [],
        "categoryIds": [],
    });

    eprintln!(
        "Launching CPU bridge notebook '{kernel_ref}' to copy competition '{comp_slug}' into notebook output..."
    );
    let resp = api.save_kernel(auth, payload).await?;
    if let Some(err) = resp.get("error").and_then(|x| x.as_str()).filter(|e| !e.is_empty()) {
        return Err(format!("Failed to push bridge notebook '{kernel_ref}': {err}"));
    }

    wait_for_bridge_completion(api, auth, username, &bridge_slug, &kernel_ref).await
}

async fn wait_for_bridge_completion(
    api: &KaggleApiClient,
    auth: &AuthKind,
    username: &str,
    bridge_slug: &str,
    kernel_ref: &str,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut last_status = String::new();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if let Ok(st) = api.get_kernel_status(auth, username, bridge_slug).await {
            let status = st.get("status").and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
            if status != last_status && !status.is_empty() {
                eprintln!("  bridge '{kernel_ref}': {status}");
                last_status = status.clone();
            }
            match status.as_str() {
                "COMPLETE" => {
                    eprintln!(
                        "Bridge notebook '{kernel_ref}' ready! Input path inside GPU notebook: /kaggle/input/{bridge_slug}/"
                    );
                    return Ok(kernel_ref.to_string());
                }
                "ERROR" | "CANCELLED" => {
                    let msg = st.get("failureMessage").and_then(|x| x.as_str()).unwrap_or("");
                    return Err(format!("Bridge notebook '{kernel_ref}' failed ({status}): {msg}"));
                }
                _ => {}
            }
        }
    }
    Err(format!("Timed out waiting for bridge notebook '{kernel_ref}' to finish."))
}

async fn cmd_competitions_bridge(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: kag [-a <acc>] competitions bridge <comp-slug> [--rebuild] [--share-group <group>] [--dry-run]\n\n\
             Copies a competition dataset into a private CPU notebook's output (<owner>/comp-data-<comp>)\n\
             so it can be attached via --kernel / kernel_sources alongside a DIFFERENT competition's GPU accelerator."
        );
        return 0;
    }
    let comp_slug = clean_comp_slug(&args[0]);
    let rebuild = args.iter().any(|a| a == "--rebuild");
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let share_group = args
        .iter()
        .position(|a| a == "--share-group")
        .and_then(|i| args.get(i + 1))
        .cloned();

    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    match ensure_competition_bridge(api, auth, &acc.username, &comp_slug, rebuild, dry_run).await {
        Ok(kref) => {
            println!("{kref}");
            if !dry_run {
                if let Some(grp) = share_group {
                    let share_args = vec![
                        kref,
                        "--group".to_string(),
                        grp,
                        "--role".to_string(),
                        "reader".to_string(),
                    ];
                    let _ = cmd_kernels_share(accounts, Some(&acc.username), &share_args);
                }
            }
            0
        }
        Err(e) => die(&e),
    }
}

enum AutoDeleteSpec {
    AfterFinish,
    AfterSeconds(u64),
}

fn parse_auto_delete_spec(raw: &str) -> Result<AutoDeleteSpec, String> {
    let s = raw.trim().to_lowercase();
    if matches!(s.as_str(), "after-finish" | "finish" | "on-finish" | "done") {
        return Ok(AutoDeleteSpec::AfterFinish);
    }
    if let Some(m) = s.strip_suffix('m') {
        let mins: u64 = m
            .parse()
            .map_err(|_| format!("Invalid --auto-delete duration: '{raw}' (use e.g. 5m, 300s, 1h, or after-finish)"))?;
        return Ok(AutoDeleteSpec::AfterSeconds(mins.saturating_mul(60)));
    }
    if let Some(h) = s.strip_suffix('h') {
        let hrs: u64 = h
            .parse()
            .map_err(|_| format!("Invalid --auto-delete duration: '{raw}'"))?;
        return Ok(AutoDeleteSpec::AfterSeconds(hrs.saturating_mul(3600)));
    }
    let sec_str = s.strip_suffix('s').unwrap_or(&s);
    let secs: u64 = sec_str
        .parse()
        .map_err(|_| format!("Invalid --auto-delete duration: '{raw}' (use e.g. 5m, 300s, 1h, or after-finish)"))?;
    Ok(AutoDeleteSpec::AfterSeconds(secs))
}

async fn save_kernel_artifacts(
    api: &KaggleApiClient,
    auth: &AuthKind,
    owner: &str,
    slug: &str,
    save_dir: &Path,
) -> Result<(usize, bool), String> {
    fs::create_dir_all(save_dir).map_err(|e| format!("Cannot create {}: {e}", save_dir.display()))?;
    if let Ok(st) = api.get_kernel_status(auth, owner, slug).await {
        let _ = fs::write(
            save_dir.join("status.json"),
            serde_json::to_string_pretty(&st).unwrap_or_default(),
        );
    }
    let mut file_count = 0usize;
    let mut has_log = false;
    if let Ok(out) = api.list_kernel_output(auth, owner, slug).await {
        if let Some(log) = out.get("log").and_then(|l| l.as_str()).filter(|l| !l.is_empty()) {
            let _ = fs::write(save_dir.join("logs.txt"), log);
            has_log = true;
        }
        if let Some(files) = out.get("files").and_then(|f| f.as_array()) {
            if !files.is_empty() {
                let out_sub = save_dir.join("output");
                let _ = fs::create_dir_all(&out_sub);
                let futs = files.iter().filter_map(|f| {
                    let url = f.get("url").and_then(|u| u.as_str())?;
                    let name = f.get("fileName").and_then(|n| n.as_str())?;
                    let dest = out_sub.join(name);
                    Some(async move { api.download_url_to_file(auth, url, &dest).await })
                });
                for res in join_all(futs).await {
                    if res.is_ok() {
                        file_count += 1;
                    }
                }
            }
        }
    }
    Ok((file_count, has_log))
}

fn spawn_cleanup_worker(
    username: &str,
    kernel_ref: &str,
    spec_raw: &str,
    save_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let slug = kernel_ref.split_once('/').map(|(_, s)| s).unwrap_or(kernel_ref);
    let log_dir = save_dir
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| config_dir().join("runs").join(slug));
    fs::create_dir_all(&log_dir).map_err(|e| e.to_string())?;
    let log_path = log_dir.join("cleanup.log");
    let log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let log_file_err = log_file.try_clone().map_err(|e| e.to_string())?;

    let save_arg = save_dir
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "__NONE__".to_string());

    Command::new(exe)
        .args([
            "__cleanup-worker",
            username,
            kernel_ref,
            spec_raw,
            &save_arg,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_file_err))
        .spawn()
        .map_err(|e| format!("Failed to spawn auto-delete worker: {e}"))?;

    Ok(log_path)
}

async fn cmd_cleanup_worker(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    args: &[String],
) -> i32 {
    if args.len() < 4 {
        return 1;
    }
    let username = &args[0];
    let kernel_ref = &args[1];
    let spec_raw = &args[2];
    let save_arg = &args[3];
    let save_dir = if save_arg == "__NONE__" {
        None
    } else {
        Some(PathBuf::from(save_arg))
    };

    let Some((owner, slug)) = kernel_ref.split_once('/') else {
        return 1;
    };
    let Ok(acc) = resolve_owner_account(accounts, Some(username), Some(owner)) else {
        return 1;
    };
    let Ok(auth) = require_auth(acc) else {
        return 1;
    };
    let Ok(spec) = parse_auto_delete_spec(spec_raw) else {
        return 1;
    };

    let ts = || Utc::now().format("%H:%M:%S").to_string();
    println!(
        "[{}] Cleanup worker started for {kernel_ref} (mode: {spec_raw}, save_dir: {})",
        ts(),
        save_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_string())
    );

    let mut artifacts_saved = false;
    match spec {
        AutoDeleteSpec::AfterFinish => {
            let max_wait = Instant::now() + Duration::from_secs(12 * 3600);
            // Give Kaggle a few seconds to register the newly pushed session
            tokio::time::sleep(Duration::from_secs(10)).await;
            while Instant::now() < max_wait {
                if let Ok(st) = api.get_kernel_status(auth, owner, slug).await {
                    let status = st.get("status").and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
                    if matches!(status.as_str(), "COMPLETE" | "ERROR" | "CANCELLED" | "CANCEL_ACKNOWLEDGED") {
                        println!("[{}] Kernel reached terminal state: {status}", ts());
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(6)).await;
            }
        }
        AutoDeleteSpec::AfterSeconds(secs) => {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let sleep_for = remaining.min(Duration::from_secs(6));
                tokio::time::sleep(sleep_for).await;
                if !artifacts_saved {
                    if let Ok(st) = api.get_kernel_status(auth, owner, slug).await {
                        let status = st.get("status").and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
                        if matches!(status.as_str(), "COMPLETE" | "ERROR" | "CANCELLED" | "CANCEL_ACKNOWLEDGED") {
                            if let Some(dir) = &save_dir {
                                if let Ok((files, has_log)) =
                                    save_kernel_artifacts(api, auth, owner, slug, dir).await
                                {
                                    println!(
                                        "[{}] Kernel finished ({status}); saved {files} output files (log={has_log}) to {}",
                                        ts(),
                                        dir.display()
                                    );
                                    artifacts_saved = true;
                                }
                            }
                        }
                    }
                }
            }
            // If still running at deadline, stop it cleanly first
            if let Ok(st) = api.get_kernel_status(auth, owner, slug).await {
                let status = st.get("status").and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
                if matches!(status.as_str(), "RUNNING" | "QUEUED") {
                    println!("[{}] Deadline reached while {status}; stopping kernel before deletion...", ts());
                    let stop_args = vec![kernel_ref.to_string()];
                    let _ = cmd_kernels_stop(api, accounts, Some(username), &stop_args, false, false).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    // Final artifact capture before deletion
    if let Some(dir) = &save_dir {
        if let Ok((files, has_log)) = save_kernel_artifacts(api, auth, owner, slug, dir).await {
            println!(
                "[{}] Final artifact capture: {files} output files (log={has_log}) -> {}",
                ts(),
                dir.display()
            );
        }
    }

    match api.delete_kernel(auth, owner, slug).await {
        Ok(_) => {
            println!("[{}] Auto-deleted kernel {kernel_ref} from Kaggle.", ts());
            0
        }
        Err(e) => {
            eprintln!("[{}] Failed to delete {kernel_ref}: {e}", ts());
            1
        }
    }
}

async fn cmd_kernels_delete(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("Usage: kag [-a <acc>] kernels delete <owner/kernel-slug> [--save-dir <dir>]");
        return 0;
    }
    let ref_str = &args[0];
    let Some((owner, slug)) = ref_str.split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let save_dir = args
        .iter()
        .position(|a| a == "--save-dir" || a == "-p")
        .and_then(|i| args.get(i + 1))
        .map(|s| expand_tilde(s));

    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    if let Some(dir) = save_dir {
        match save_kernel_artifacts(api, auth, owner, slug, &dir).await {
            Ok((files, has_log)) => {
                println!(
                    "Saved {files} output files (log={has_log}) to {} before deletion.",
                    dir.display()
                );
            }
            Err(e) => eprintln!("Warning: could not save artifacts before deletion: {e}"),
        }
    }

    match api.delete_kernel(auth, owner, slug).await {
        Ok(_) => {
            println!("Deleted kernel {ref_str} from Kaggle (account: {}).", acc.username);
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_push(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: kag [-a <acc>] kernels push [-p <dir>] [options]\n\n\
             Options:\n  \
               -p, --path <dir>             Directory containing kernel-metadata.json (default: .)\n  \
               -c, --competition <slug>     Attach EXACTLY ONE competition dataset (replaces competition_sources)\n  \
               --accelerator, --acc <val>   Machine shape (e.g. pro6000, h100, l4x4, t4, NvidiaRtxPro6000, or 'auto')\n  \
               --dataset <owner/slug>       Add extra dataset_sources (repeatable)\n  \
               --kernel <owner/slug>        Add extra kernel_sources (repeatable)\n  \
               --model <ref>                Add extra model_sources (repeatable)\n  \
               --timeout <secs>             Session timeout in seconds\n  \
               --no-run                     Quick Save without running\n  \
               --dry-run                    Validate and print payload without pushing\n  \
               --allow-multi-comp           Override the safety check against >1 competition datasets"
        );
        return 0;
    }
    let mut dir = PathBuf::from(".");
    let mut comp_override: Vec<String> = Vec::new();
    let mut data_comps: Vec<String> = Vec::new();
    let mut acc_override: Option<String> = None;
    let mut extra_datasets: Vec<String> = Vec::new();
    let mut extra_kernels: Vec<String> = Vec::new();
    let mut extra_models: Vec<String> = Vec::new();
    let mut timeout_secs: Option<i64> = None;
    let mut no_run = false;
    let mut dry_run = false;
    let mut rebuild_bridge = false;
    let mut allow_multi_comp = false;
    let mut auto_delete: Option<String> = None;
    let mut save_dir_opt: Option<PathBuf> = None;
    let mut no_save = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-p" | "--path" if i + 1 < args.len() => {
                dir = expand_tilde(&args[i + 1]);
                i += 2;
            }
            "-c" | "--competition" if i + 1 < args.len() => {
                comp_override.push(clean_comp_slug(&args[i + 1]));
                i += 2;
            }
            "--data-competition" | "--data-comp" if i + 1 < args.len() => {
                data_comps.push(clean_comp_slug(&args[i + 1]));
                i += 2;
            }
            "--accelerator" | "--acc" | "-x" if i + 1 < args.len() => {
                acc_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--dataset" | "-d" if i + 1 < args.len() => {
                extra_datasets.push(args[i + 1].clone());
                i += 2;
            }
            "--kernel" | "-k" if i + 1 < args.len() => {
                extra_kernels.push(args[i + 1].clone());
                i += 2;
            }
            "--model" | "-m" if i + 1 < args.len() => {
                extra_models.push(args[i + 1].clone());
                i += 2;
            }
            "--timeout" if i + 1 < args.len() => {
                timeout_secs = args[i + 1].parse::<i64>().ok();
                i += 2;
            }
            "--auto-delete" if i + 1 < args.len() => {
                auto_delete = Some(args[i + 1].clone());
                i += 2;
            }
            "--save-dir" if i + 1 < args.len() => {
                save_dir_opt = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--no-save" => {
                no_save = true;
                i += 1;
            }
            "--no-run" => {
                no_run = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--rebuild-bridge" => {
                rebuild_bridge = true;
                i += 1;
            }
            "--allow-multi-comp" => {
                allow_multi_comp = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if let Some(ref spec) = auto_delete {
        if let Err(e) = parse_auto_delete_spec(spec) {
            return die(&e);
        }
    }

    let md_path = dir.join("kernel-metadata.json");
    let raw_md = match fs::read_to_string(&md_path) {
        Ok(s) => s,
        Err(e) => return die(&format!("Cannot read {}: {e}", md_path.display())),
    };
    let md: Value = match serde_json::from_str(&raw_md) {
        Ok(v) => v,
        Err(e) => return die(&format!("Invalid kernel-metadata.json: {e}")),
    };
    let kernel_id = md.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let owner_hint = kernel_id.split_once('/').map(|(o, _)| o);
    let acc = match resolve_owner_account(accounts, account_query, owner_hint) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let code_file = md.get("code_file").and_then(|x| x.as_str()).unwrap_or("");
    let code_path = dir.join(code_file);
    let raw_source = match fs::read_to_string(&code_path) {
        Ok(s) => s,
        Err(e) => return die(&format!("Cannot read {}: {e}", code_path.display())),
    };
    let kernel_type = md.get("kernel_type").and_then(|x| x.as_str()).unwrap_or("notebook");
    let source = if kernel_type == "notebook" {
        match normalize_notebook_json(&raw_source) {
            Ok(s) => s,
            Err(e) => return die(&e),
        }
    } else {
        raw_source
    };

    let mut comp_sources: Vec<String> = if !comp_override.is_empty() {
        comp_override
    } else {
        md.get("competition_sources")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(clean_comp_slug)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    comp_sources.dedup();

    let mut ds_sources: Vec<String> = md
        .get("dataset_sources")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    for d in extra_datasets {
        if !ds_sources.contains(&d) {
            ds_sources.push(d);
        }
    }

    let mut kr_sources: Vec<String> = md
        .get("kernel_sources")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    for k in extra_kernels {
        if !kr_sources.contains(&k) {
            kr_sources.push(k);
        }
    }

    let mut md_sources: Vec<String> = md
        .get("model_sources")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    for m in extra_models {
        if !md_sources.contains(&m) {
            md_sources.push(m);
        }
    }

    let md_shape = md
        .get("machine_shape")
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty());
    let requested_shape = acc_override.as_deref().or(md_shape);

    let resolved_shape = match resolve_accelerator_choice(
        api,
        auth,
        requested_shape,
        comp_sources.first().map(|s| s.as_str()),
    )
    .await
    {
        Ok(s) => s,
        Err(e) => return die(&e),
    };

    let mut enable_gpu = md.get("enable_gpu").and_then(|x| x.as_bool()).unwrap_or(false);
    let mut enable_tpu = md.get("enable_tpu").and_then(|x| x.as_bool()).unwrap_or(false);
    if let Some(ref shape) = resolved_shape {
        if shape.to_lowercase().starts_with("tpu") {
            enable_tpu = true;
            enable_gpu = false;
        } else {
            enable_gpu = true;
            enable_tpu = false;
        }
    }

    // Auto-bridge secondary competitions into CPU notebook outputs so competitionDataSources stays strictly 1
    let mut to_bridge: Vec<String> = Vec::new();
    if comp_sources.len() > 1 && (resolved_shape.is_some() || enable_gpu || enable_tpu) && !allow_multi_comp {
        let primary = comp_sources[0].clone();
        for extra in comp_sources.drain(1..) {
            if extra != primary && !to_bridge.contains(&extra) {
                to_bridge.push(extra);
            }
        }
    }
    let primary_comp = comp_sources.first().cloned().unwrap_or_default();
    for dc in data_comps {
        if !dc.is_empty() && dc != primary_comp && !to_bridge.contains(&dc) {
            to_bridge.push(dc);
        }
    }
    for secondary_comp in &to_bridge {
        match ensure_competition_bridge(api, auth, &acc.username, secondary_comp, rebuild_bridge, dry_run).await {
            Ok(bridge_ref) => {
                if !kr_sources.contains(&bridge_ref) {
                    kr_sources.push(bridge_ref);
                }
            }
            Err(e) => return die(&e),
        }
    }

    let mut payload = json!({
        "slug": kernel_id,
        "newTitle": md.get("title").and_then(|x| x.as_str()).unwrap_or(""),
        "text": source,
        "language": md.get("language").and_then(|x| x.as_str()).unwrap_or("python"),
        "kernelType": kernel_type,
        "isPrivate": md.get("is_private").and_then(|x| x.as_bool()).unwrap_or(true),
        "enableGpu": enable_gpu,
        "enableTpu": enable_tpu,
        "enableInternet": md.get("enable_internet").and_then(|x| x.as_bool()).unwrap_or(true),
        "datasetDataSources": ds_sources,
        "kernelDataSources": kr_sources,
        "competitionDataSources": comp_sources,
        "modelDataSources": md_sources,
        "categoryIds": md.get("keywords").cloned().unwrap_or_else(|| json!([])),
    });
    if let Some(shape) = &resolved_shape {
        payload["machineShape"] = json!(shape);
    }
    if let Some(img) = md.get("docker_image").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        payload["dockerImage"] = json!(img);
    }
    if let Some(pin) = md.get("docker_image_pinning_type").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
        payload["dockerImagePinningType"] = json!(pin);
    }
    if let Some(t) = timeout_secs {
        payload["sessionTimeoutSeconds"] = json!(t);
    }
    if no_run {
        payload["kernelExecutionType"] = json!("QUICK_SAVE");
    }

    if dry_run {
        let mut preview = payload.clone();
        if let Some(obj) = preview.as_object_mut() {
            obj.insert("text".to_string(), json!(format!("<{} bytes>", source.len())));
        }
        println!("Dry run (account: {}):", acc.username);
        println!("{}", serde_json::to_string_pretty(&preview).unwrap());
        return 0;
    }

    match api.save_kernel(auth, payload).await {
        Ok(resp) => {
            if let Some(err) = resp.get("error").and_then(|x| x.as_str()).filter(|e| !e.is_empty()) {
                return die(&format!("Push error: {err}"));
            }
            let r_raw = resp.get("ref").and_then(|x| x.as_str()).unwrap_or(kernel_id);
            let r = r_raw.trim_start_matches("/code/").trim_start_matches('/');
            let ver = resp.get("versionNumber").and_then(|x| x.as_i64()).unwrap_or(0);
            let url = resp.get("url").and_then(|x| x.as_str()).unwrap_or("");
            let shape_note = resolved_shape
                .as_deref()
                .map(|s| format!(" [{} / {}]", s, short_accelerator_label(s)))
                .unwrap_or_default();
            println!("Kernel version {ver} successfully pushed as {} ({r}){shape_note}\n{url}", acc.username);
            if let Some(spec) = &auto_delete {
                let slug_only = r.split_once('/').map(|(_, s)| s).unwrap_or(r);
                let effective_save = if no_save {
                    None
                } else {
                    Some(
                        save_dir_opt
                            .clone()
                            .unwrap_or_else(|| config_dir().join("runs").join(slug_only)),
                    )
                };
                match spawn_cleanup_worker(&acc.username, r, spec, effective_save.as_deref()) {
                    Ok(log_p) => println!(
                        "Auto-delete scheduled ({spec}); artifacts -> {} (worker log: {})",
                        effective_save
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "disabled".to_string()),
                        log_p.display()
                    ),
                    Err(e) => eprintln!("Warning: {e}"),
                }
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_kernels_run(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: kag [-a <acc>] kernels run <file.py|file.ipynb|dir> [options]\n\n\
             One-shot push & run with competition-exclusive accelerator support.\n\
             Enforces Kaggle's rule: strictly ONE competition dataset when using an accelerator.\n\n\
             Options:\n  \
               -c, --competition <slug>     Competition dataset providing the accelerator (max 1)\n  \
               --accelerator, --acc <val>   pro6000 | h100 | l4x4 | t4 | NvidiaRtxPro6000 | auto (default: auto if -c set)\n  \
               --slug <slug>                Kernel slug (default: derived from filename)\n  \
               --title <title>              Kernel title (default: derived from slug)\n  \
               --dataset <owner/slug>       Mount dataset source (repeatable)\n  \
               --kernel <owner/slug>        Mount kernel output source (repeatable)\n  \
               --model <ref>                Mount model source (repeatable)\n  \
               --docker-image <uri>         Optional custom Docker image\n  \
               --no-internet                Disable internet access\n  \
               --public                     Make notebook public (default: private)\n  \
               --timeout <secs>             Session timeout in seconds\n  \
               --no-run                     Quick Save without executing\n  \
               --share-group <group>        Share pushed notebook with group (e.g. my-team)\n  \
               --dry-run                    Validate & print payload without pushing"
        );
        return 0;
    }

    let target_path = expand_tilde(&args[0]);
    if target_path.is_dir() && target_path.join("kernel-metadata.json").exists() {
        let mut forward = vec!["-p".to_string(), target_path.to_string_lossy().to_string()];
        forward.extend_from_slice(&args[1..]);
        return cmd_kernels_push(api, accounts, account_query, &forward).await;
    }

    let mut comps: Vec<String> = Vec::new();
    let mut data_comps: Vec<String> = Vec::new();
    let mut acc_req: Option<String> = None;
    let mut slug_opt: Option<String> = None;
    let mut title_opt: Option<String> = None;
    let mut datasets: Vec<String> = Vec::new();
    let mut kernels: Vec<String> = Vec::new();
    let mut models: Vec<String> = Vec::new();
    let mut docker_image: Option<String> = None;
    let mut enable_internet_override: Option<bool> = None;
    let mut is_private = true;
    let mut timeout_secs: Option<i64> = None;
    let mut no_run = false;
    let mut dry_run = false;
    let mut rebuild_bridge = false;
    let mut share_group: Option<String> = None;
    let mut auto_delete: Option<String> = None;
    let mut save_dir_opt: Option<PathBuf> = None;
    let mut no_save = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-c" | "--competition" if i + 1 < args.len() => {
                comps.push(clean_comp_slug(&args[i + 1]));
                i += 2;
            }
            "--data-competition" | "--data-comp" if i + 1 < args.len() => {
                data_comps.push(clean_comp_slug(&args[i + 1]));
                i += 2;
            }
            "--accelerator" | "--acc" | "-x" if i + 1 < args.len() => {
                acc_req = Some(args[i + 1].clone());
                i += 2;
            }
            "--slug" if i + 1 < args.len() => {
                slug_opt = Some(args[i + 1].clone());
                i += 2;
            }
            "--title" if i + 1 < args.len() => {
                title_opt = Some(args[i + 1].clone());
                i += 2;
            }
            "--dataset" | "-d" if i + 1 < args.len() => {
                datasets.push(args[i + 1].clone());
                i += 2;
            }
            "--kernel" | "-k" if i + 1 < args.len() => {
                kernels.push(args[i + 1].clone());
                i += 2;
            }
            "--model" | "-m" if i + 1 < args.len() => {
                models.push(args[i + 1].clone());
                i += 2;
            }
            "--docker-image" if i + 1 < args.len() => {
                docker_image = Some(args[i + 1].clone());
                i += 2;
            }
            "--timeout" if i + 1 < args.len() => {
                timeout_secs = args[i + 1].parse::<i64>().ok();
                i += 2;
            }
            "--share-group" if i + 1 < args.len() => {
                share_group = Some(args[i + 1].clone());
                i += 2;
            }
            "--auto-delete" if i + 1 < args.len() => {
                auto_delete = Some(args[i + 1].clone());
                i += 2;
            }
            "--save-dir" if i + 1 < args.len() => {
                save_dir_opt = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--no-save" => {
                no_save = true;
                i += 1;
            }
            "--internet" => {
                enable_internet_override = Some(true);
                i += 1;
            }
            "--no-internet" => {
                enable_internet_override = Some(false);
                i += 1;
            }
            "--public" => {
                is_private = false;
                i += 1;
            }
            "--no-run" => {
                no_run = true;
                i += 1;
            }
            "--rebuild-bridge" => {
                rebuild_bridge = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            other => return die(&format!("Unknown option for kernels run: {other}")),
        }
    }
    if let Some(ref spec) = auto_delete {
        if let Err(e) = parse_auto_delete_spec(spec) {
            return die(&e);
        }
    }

    comps.dedup();
    let mut to_bridge: Vec<String> = Vec::new();
    if comps.len() > 1 {
        let primary = comps[0].clone();
        for extra in comps.drain(1..) {
            if extra != primary && !to_bridge.contains(&extra) {
                to_bridge.push(extra);
            }
        }
    }
    let primary_comp = comps.first().cloned().unwrap_or_default();
    for dc in data_comps {
        if !dc.is_empty() && dc != primary_comp && !to_bridge.contains(&dc) {
            to_bridge.push(dc);
        }
    }

    let raw_source = match fs::read_to_string(&target_path) {
        Ok(s) => s,
        Err(e) => return die(&format!("Cannot read {}: {e}", target_path.display())),
    };
    let ext = target_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let (kernel_type, source) = if ext == "ipynb" {
        match normalize_notebook_json(&raw_source) {
            Ok(s) => ("notebook", s),
            Err(e) => return die(&e),
        }
    } else {
        ("script", raw_source)
    };

    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    let stem = target_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("kaggle-run");
    let slug = slug_opt.map(|s| slugify_name(&s)).unwrap_or_else(|| slugify_name(stem));
    let title = title_opt.unwrap_or_else(|| slug.replace('-', " "));
    let kernel_id = format!("{}/{slug}", acc.username);

    // Default to --accelerator auto if --competition is provided without explicit --accelerator
    let effective_acc_req = acc_req.or_else(|| {
        if !comps.is_empty() {
            Some("auto".to_string())
        } else {
            None
        }
    });

    let resolved_shape = match resolve_accelerator_choice(
        api,
        auth,
        effective_acc_req.as_deref(),
        comps.first().map(|s| s.as_str()),
    )
    .await
    {
        Ok(s) => s,
        Err(e) => return die(&e),
    };

    let (enable_gpu, enable_tpu) = match resolved_shape.as_deref() {
        Some(s) if s.to_lowercase().starts_with("tpu") => (false, true),
        Some(_) => (true, false),
        None => (false, false),
    };

    // Competition-exclusive accelerators (e.g. NvidiaRtxPro6000) require internet disabled on Kaggle
    let enable_internet = enable_internet_override.unwrap_or_else(|| {
        !resolved_shape
            .as_deref()
            .map(|s| !is_standard_accelerator(s))
            .unwrap_or(false)
    });

    for secondary_comp in &to_bridge {
        match ensure_competition_bridge(api, auth, &acc.username, secondary_comp, rebuild_bridge, dry_run).await {
            Ok(bridge_ref) => {
                if !kernels.contains(&bridge_ref) {
                    kernels.push(bridge_ref);
                }
            }
            Err(e) => return die(&e),
        }
    }

    let mut payload = json!({
        "slug": kernel_id,
        "newTitle": title,
        "text": source,
        "language": "python",
        "kernelType": kernel_type,
        "isPrivate": is_private,
        "enableGpu": enable_gpu,
        "enableTpu": enable_tpu,
        "enableInternet": enable_internet,
        "datasetDataSources": datasets,
        "kernelDataSources": kernels,
        "competitionDataSources": comps,
        "modelDataSources": models,
        "categoryIds": [],
    });
    if let Some(shape) = &resolved_shape {
        payload["machineShape"] = json!(shape);
    }
    if let Some(img) = &docker_image {
        payload["dockerImage"] = json!(img);
    }
    if let Some(t) = timeout_secs {
        payload["sessionTimeoutSeconds"] = json!(t);
    }
    if no_run {
        payload["kernelExecutionType"] = json!("QUICK_SAVE");
    }

    if dry_run {
        let mut preview = payload.clone();
        if let Some(obj) = preview.as_object_mut() {
            obj.insert("text".to_string(), json!(format!("<{} bytes>", source.len())));
        }
        println!("Dry run (account: {}):", acc.username);
        println!("{}", serde_json::to_string_pretty(&preview).unwrap());
        return 0;
    }

    match api.save_kernel(auth, payload).await {
        Ok(resp) => {
            if let Some(err) = resp.get("error").and_then(|x| x.as_str()).filter(|e| !e.is_empty()) {
                return die(&format!("Push error: {err}"));
            }
            let r_raw = resp.get("ref").and_then(|x| x.as_str()).unwrap_or(&kernel_id);
            let r = r_raw.trim_start_matches("/code/").trim_start_matches('/');
            let ver = resp.get("versionNumber").and_then(|x| x.as_i64()).unwrap_or(0);
            let url = resp.get("url").and_then(|x| x.as_str()).unwrap_or("");
            let shape_note = resolved_shape
                .as_deref()
                .map(|s| format!(" [{} / {}]", s, short_accelerator_label(s)))
                .unwrap_or_default();
            println!("Kernel version {ver} successfully pushed as {} ({r}){shape_note}\n{url}", acc.username);

            if let Some(grp) = share_group {
                let share_args = vec![
                    r.to_string(),
                    "--group".to_string(),
                    grp,
                    "--role".to_string(),
                    "writer".to_string(),
                ];
                let _ = cmd_kernels_share(accounts, Some(&acc.username), &share_args);
            }
            if let Some(spec) = &auto_delete {
                let slug_only = r.split_once('/').map(|(_, s)| s).unwrap_or(r);
                let effective_save = if no_save {
                    None
                } else {
                    Some(
                        save_dir_opt
                            .clone()
                            .unwrap_or_else(|| config_dir().join("runs").join(slug_only)),
                    )
                };
                match spawn_cleanup_worker(&acc.username, r, spec, effective_save.as_deref()) {
                    Ok(log_p) => println!(
                        "Auto-delete scheduled ({spec}); artifacts -> {} (worker log: {})",
                        effective_save
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "disabled".to_string()),
                        log_p.display()
                    ),
                    Err(e) => eprintln!("Warning: {e}"),
                }
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_competitions_accelerators(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    let comp = args
        .iter()
        .position(|a| a == "-c" || a == "--competition")
        .and_then(|i| args.get(i + 1))
        .or_else(|| args.first().filter(|a| !a.starts_with('-')));
    let Some(comp) = comp else {
        println!("Usage: kag competitions accelerators <competition-slug> [--json]");
        return 0;
    };
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let slug = clean_comp_slug(comp);
    match api.detect_competition_accelerators(auth, &slug, 20).await {
        Ok(list) => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "competition": slug,
                        "recommended": list.first().map(|x| &x.machine_shape),
                        "accelerators": list,
                    }))
                    .unwrap()
                );
                return 0;
            }
            println!("Competition: {slug}");
            if list.is_empty() {
                println!("  No GPU/TPU machineShape detected in recent kernels (CPU-only or no recent GPU runs).");
                return 0;
            }
            println!("Detected accelerators (from recent kernels):");
            for (idx, item) in list.iter().enumerate() {
                let mark = if idx == 0 { "*" } else { " " };
                let tag = if item.is_exclusive {
                    "competition-exclusive"
                } else {
                    "standard"
                };
                println!(
                    "  {mark} {:<20} ({:<8}) | {:>2} kernels | [{}] | e.g. {}",
                    item.machine_shape, item.label, item.count, tag, item.sample_kernel
                );
            }
            if let Some(best) = list.first() {
                println!("Recommended: --competition {slug} --accelerator {}", best.machine_shape);
            }
            0
        }
        Err(e) => die(&e),
    }
}

#[derive(Debug, Clone)]
struct DiscoveredSession {
    account: String,
    session_id: i64,
    kernel_id: Option<i64>,
    title: String,
    session_type: String,
    accelerator: String,
    status: String,
    version_number: Option<i64>,
}

fn parse_studio_sessions_payload(
    account_name: &str,
    resp: &Value,
) -> (Vec<DiscoveredSession>, Vec<(i64, String, Option<i64>)>) {
    let mut sessions = Vec::new();
    let mut version_runs = Vec::new();

    if let Some(s_raw) = resp
        .get("data")
        .and_then(|d| d.get("sessions"))
        .and_then(|x| x.as_str())
    {
        if let Ok(s_val) = serde_json::from_str::<Value>(s_raw) {
            if let Some(arr) = s_val.get("sessions").and_then(|x| x.as_array()) {
                for item in arr {
                    let Some(sid) = item.get("kernelRunId").and_then(|x| x.as_i64()) else {
                        continue;
                    };
                    let kid = item.get("kernelId").and_then(|x| x.as_i64());
                    let title = item
                        .get("title")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let stype = item
                        .get("type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("BATCH")
                        .to_string();
                    let accel_raw = item
                        .get("accelerator")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    let accel = short_accelerator_label(accel_raw);
                    let ver = item.get("versionNumber").and_then(|x| x.as_i64());
                    sessions.push(DiscoveredSession {
                        account: account_name.to_string(),
                        session_id: sid,
                        kernel_id: kid,
                        title,
                        session_type: stype,
                        accelerator: accel,
                        status: "ACTIVE".to_string(),
                        version_number: ver,
                    });
                }
            }
        }
    }

    if let Some(v_raw) = resp
        .get("data")
        .and_then(|d| d.get("versions"))
        .and_then(|x| x.as_str())
    {
        if let Ok(v_val) = serde_json::from_str::<Value>(v_raw) {
            if let Some(items) = v_val.get("items").and_then(|x| x.as_array()) {
                for item in items {
                    if let Some(run) = item.get("run") {
                        let st = run
                            .get("status")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_uppercase();
                        let ver = item
                            .get("version")
                            .and_then(|v| v.get("versionNumber"))
                            .and_then(|x| x.as_i64());
                        if let Some(rid) = run.get("id").and_then(|x| x.as_i64()) {
                            version_runs.push((rid, st, ver));
                        }
                    }
                }
            }
        }
    }

    (sessions, version_runs)
}

async fn cancel_session_with_fallback(
    api: &KaggleApiClient,
    acc: &EnrichedAccount,
    session_id: i64,
) -> Result<&'static str, String> {
    let mut v1_err: Option<String> = None;
    if let Ok(auth) = require_auth(acc) {
        match api.cancel_kernel_session(auth, session_id).await {
            Ok(resp) => {
                if let Some(err) = resp
                    .get("errorMessage")
                    .and_then(|e| e.as_str())
                    .filter(|s| !s.is_empty())
                {
                    v1_err = Some(err.to_string());
                } else {
                    return Ok("v1 API");
                }
            }
            Err(e) => v1_err = Some(e),
        }
    }

    match studio_rpc(&json!({
        "action": "cancel_session",
        "account": acc.config.path,
        "sessionId": session_id,
    })) {
        Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => Ok("web API"),
        Ok(resp) => {
            let msg = resp
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Web cancel failed");
            match v1_err {
                Some(e1) => Err(format!("v1 API: {e1}; web API: {msg}")),
                None => Err(msg.to_string()),
            }
        }
        Err(e2) => match v1_err {
            Some(e1) => Err(format!("v1 API: {e1}; web API: {e2}")),
            None => Err(e2),
        },
    }
}

async fn discover_all_sessions_for_account(
    api: &KaggleApiClient,
    acc: &EnrichedAccount,
    queued_only: bool,
) -> Result<Vec<DiscoveredSession>, String> {
    let studio_res = studio_rpc(&json!({
        "action": "list_sessions",
        "account": acc.config.path,
    }));

    let mut sessions: Vec<DiscoveredSession> = match studio_res {
        Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
            parse_studio_sessions_payload(&acc.username, &resp).0
        }
        Ok(resp) => {
            return Err(resp
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Failed to list sessions via Kaggle Studio")
                .to_string());
        }
        Err(e) => return Err(e),
    };

    // Enrich with status from v1 snapshot (identifies QUEUED vs RUNNING and catches brand-new QUEUED runs)
    let snap = api.fetch_snapshot(acc).await;
    let mut title_status: HashMap<String, String> = HashMap::new();
    for k in &snap.active_kernels {
        title_status.insert(k.title.to_lowercase(), k.status.display_label().to_string());
    }
    for s in &mut sessions {
        if let Some(st) = title_status.get(&s.title.to_lowercase()) {
            s.status = st.clone();
        }
    }

    // For any QUEUED/RUNNING kernel in v1 snapshot that wasn't returned by ListKernelSessions yet,
    // query ListKernelVersions via Studio using its kernelId to grab the queued run.id.
    if let Ok(auth) = require_auth(acc) {
        for k in &snap.active_kernels {
            let already = sessions
                .iter()
                .any(|s| !s.title.is_empty() && s.title.eq_ignore_ascii_case(&k.title));
            if already {
                continue;
            }
            if let Some((owner, slug)) = k.kernel_ref.split_once('/') {
                if let Ok(det) = api.get_kernel(auth, owner, slug).await {
                    if let Some(kid) = det
                        .get("metadata")
                        .and_then(|m| m.get("id"))
                        .and_then(|id| id.as_i64())
                    {
                        if let Ok(vresp) = studio_rpc(&json!({
                            "action": "list_sessions",
                            "account": acc.config.path,
                            "kernelId": kid,
                        })) {
                            let (_, vruns) = parse_studio_sessions_payload(&acc.username, &vresp);
                            for (rid, st, ver) in vruns {
                                if matches!(st.as_str(), "QUEUED" | "RUNNING" | "NEW_SCRIPT" | "CANCEL_REQUESTED")
                                    && !sessions.iter().any(|s| s.session_id == rid)
                                {
                                    sessions.push(DiscoveredSession {
                                        account: acc.username.clone(),
                                        session_id: rid,
                                        kernel_id: Some(kid),
                                        title: k.title.clone(),
                                        session_type: "BATCH".to_string(),
                                        accelerator: k.hardware_label(),
                                        status: st,
                                        version_number: ver,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // If --queued filter is requested, resolve exact status via ListKernelVersions for any session still marked ACTIVE
    if queued_only {
        for s in &mut sessions {
            if s.status == "ACTIVE" {
                if let Some(kid) = s.kernel_id {
                    if let Ok(vresp) = studio_rpc(&json!({
                        "action": "list_sessions",
                        "account": acc.config.path,
                        "kernelId": kid,
                    })) {
                        let (_, vruns) = parse_studio_sessions_payload(&acc.username, &vresp);
                        if let Some((_, st, _)) = vruns.into_iter().find(|(rid, _, _)| *rid == s.session_id) {
                            s.status = st;
                        }
                    }
                }
            }
        }
        sessions.retain(|s| matches!(s.status.as_str(), "QUEUED" | "NEW_SCRIPT"));
    }

    Ok(sessions)
}

async fn cmd_kernels_stop(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    global_all: bool,
    global_json: bool,
) -> i32 {
    if args.is_empty() && !global_all {
        println!(
            "Usage:\n  \
               kag [-a <acc>] kernels stop|cancel <owner/kernel-slug> [--session-id <id>] [--dry-run] [--open]\n  \
               kag [-a <acc>] kernels stop|cancel --all [--queued] [--all-accounts] [--dry-run] [--json]\n  \
               kag kernels stop|cancel --all-accounts [--queued] [--dry-run] [--json]\n\n\
             Options:\n  \
               --all            Cancel all active & queued kernels on the target account\n  \
               --all-accounts   Cancel across all configured Kaggle accounts (implies --all)\n  \
               --queued         Only cancel queued / not-yet-started kernels\n  \
               --session-id ID  Cancel a specific Kaggle kernelSessionId directly\n  \
               --dry-run        Show matching sessions without cancelling\n  \
               --json           Output structured JSON\n  \
               --open           Open notebook in Kaggle Studio instead"
        );
        return 0;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage:\n  \
               kag [-a <acc>] kernels stop|cancel <owner/kernel-slug> [--session-id <id>] [--dry-run] [--open]\n  \
               kag [-a <acc>] kernels stop|cancel --all [--queued] [--all-accounts] [--dry-run] [--json]\n  \
               kag kernels stop|cancel --all-accounts [--queued] [--dry-run] [--json]"
        );
        return 0;
    }

    let open_ui = args.iter().any(|a| a == "--open");
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let as_json = global_json || args.iter().any(|a| a == "--json");
    let queued_only = args.iter().any(|a| a == "--queued");
    let all_accounts = global_all || args.iter().any(|a| a == "--all-accounts");
    let cancel_all = all_accounts || queued_only || args.iter().any(|a| a == "--all");
    let mut session_id: Option<i64> = args
        .iter()
        .position(|a| a == "--session-id")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse::<i64>().ok());

    let positional_ref: Option<&str> = args
        .iter()
        .enumerate()
        .find(|(idx, a)| {
            !a.starts_with('-')
                && !(*idx > 0 && args[*idx - 1] == "--session-id")
        })
        .map(|(_, a)| a.as_str());

    // Bulk mode: --all / --all-accounts / --queued (without a single kernel ref)
    if cancel_all && positional_ref.is_none() {
        let target_accounts: Vec<&EnrichedAccount> = if all_accounts {
            accounts.iter().collect()
        } else {
            match resolve_account(accounts, account_query) {
                Ok(a) => vec![a],
                Err(e) => return die(&e),
            }
        };

        let mut all_discovered: Vec<(&EnrichedAccount, DiscoveredSession)> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        for acc in &target_accounts {
            match discover_all_sessions_for_account(api, acc, queued_only).await {
                Ok(list) => {
                    for s in list {
                        all_discovered.push((*acc, s));
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", acc.username)),
            }
        }

        if dry_run {
            if as_json {
                let items: Vec<Value> = all_discovered
                    .iter()
                    .map(|(_, s)| {
                        json!({
                            "account": s.account,
                            "session_id": s.session_id,
                            "kernel_id": s.kernel_id,
                            "title": s.title,
                            "type": s.session_type,
                            "accelerator": s.accelerator,
                            "status": s.status,
                            "version_number": s.version_number,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": true,
                        "queued_only": queued_only,
                        "sessions": items,
                        "errors": errors,
                    }))
                    .unwrap()
                );
            } else {
                if all_discovered.is_empty() {
                    println!(
                        "No {} kernels found across {}.",
                        if queued_only { "queued" } else { "active or queued" },
                        if all_accounts { "all accounts" } else { &target_accounts[0].username }
                    );
                } else {
                    println!(
                        "Dry run — would cancel {} session(s):",
                        all_discovered.len()
                    );
                    for (_, s) in &all_discovered {
                        println!(
                            "  [{}] session={} | {} | {} | {} | {}",
                            s.account, s.session_id, s.status, s.session_type, s.accelerator, s.title
                        );
                    }
                }
                for e in &errors {
                    eprintln!("Warning: {e}");
                }
            }
            return if errors.is_empty() { 0 } else { 1 };
        }

        if all_discovered.is_empty() {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "cancelled": [],
                        "errors": errors,
                    }))
                    .unwrap()
                );
            } else {
                println!(
                    "No {} kernels to cancel ({}).",
                    if queued_only { "queued" } else { "active or queued" },
                    if all_accounts {
                        "all accounts".to_string()
                    } else {
                        format!(
                            "account: {}; use --all-accounts to include all accounts",
                            target_accounts[0].username
                        )
                    }
                );
                for e in &errors {
                    eprintln!("Warning: {e}");
                }
            }
            return if errors.is_empty() { 0 } else { 1 };
        }

        let mut cancelled_json = Vec::new();
        for (acc, s) in &all_discovered {
            match cancel_session_with_fallback(api, acc, s.session_id).await {
                Ok(via) => {
                    if !as_json {
                        println!(
                            "Cancelled [{}] session={} ({} | {} | {}) via {via}.",
                            s.account, s.session_id, s.status, s.accelerator, s.title
                        );
                    }
                    cancelled_json.push(json!({
                        "account": s.account,
                        "session_id": s.session_id,
                        "title": s.title,
                        "status": s.status,
                        "via": via,
                    }));
                }
                Err(e) => {
                    let msg = format!("[{}] session={} ({}): {e}", s.account, s.session_id, s.title);
                    if !as_json {
                        eprintln!("Failed to cancel {msg}");
                    }
                    errors.push(msg);
                }
            }
        }

        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "cancelled": cancelled_json,
                    "errors": errors,
                }))
                .unwrap()
            );
        }
        return if errors.is_empty() { 0 } else { 1 };
    }

    // Single kernel mode
    let Some(ref_str) = positional_ref else {
        return die("Specify '<owner>/<kernel-slug>' or '--all' / '--all-accounts'.");
    };
    let Some((owner, slug)) = ref_str.split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    if open_ui {
        return cmd_open(accounts, &[acc.username.clone(), format!("https://www.kaggle.com/code/{ref_str}")]);
    }

    // Fast path: explicit --session-id
    if let (Some(sid), false) = (session_id, dry_run) {
        return match cancel_session_with_fallback(api, acc, sid).await {
            Ok(via) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "ref": ref_str,
                            "session_id": sid,
                            "via": via,
                        }))
                        .unwrap()
                    );
                } else {
                    println!("Cancel requested for session {sid} ({ref_str}) via {via}.");
                }
                0
            }
            Err(e) => die(&format!("Cancel error: {e}")),
        };
    }

    // Resolve kernelId + title from v1 GetKernel
    let mut kernel_id: Option<i64> = None;
    let mut kernel_title = String::new();
    if let Ok(auth) = require_auth(acc) {
        if let Ok(det) = api.get_kernel(auth, owner, slug).await {
            kernel_id = det
                .get("metadata")
                .and_then(|m| m.get("id"))
                .and_then(|id| id.as_i64());
            kernel_title = det
                .get("metadata")
                .and_then(|m| m.get("title"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
        }
    }

    let mut matched_ids: Vec<(i64, String)> = Vec::new();
    let mut studio_err: Option<String> = None;

    match studio_rpc(&json!({
        "action": "list_sessions",
        "account": acc.config.path,
        "kernelId": kernel_id,
    })) {
        Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
            let (sessions, version_runs) = parse_studio_sessions_payload(&acc.username, &resp);
            let slug_low = slug.to_lowercase();
            let title_low = kernel_title.to_lowercase();
            for s in &sessions {
                let st_low = s.title.to_lowercase();
                let norm = st_low.replace([' ', '_', '|'], "-");
                let is_match = (kernel_id.is_some() && s.kernel_id == kernel_id)
                    || (!title_low.is_empty() && st_low == title_low)
                    || (!slug_low.is_empty() && (st_low.contains(&slug_low) || norm.contains(&slug_low)));
                if is_match && !matched_ids.iter().any(|(id, _)| *id == s.session_id) {
                    // Check exact run status from version_runs if available
                    let st = version_runs
                        .iter()
                        .find(|(rid, _, _)| *rid == s.session_id)
                        .map(|(_, st, _)| st.clone())
                        .unwrap_or_else(|| s.status.clone());
                    matched_ids.push((s.session_id, st));
                }
            }
            // Also check ListKernelVersions for any QUEUED/RUNNING/NEW_SCRIPT run not yet in ListKernelSessions
            for (rid, st, _) in &version_runs {
                if matches!(st.as_str(), "QUEUED" | "RUNNING" | "NEW_SCRIPT" | "CANCEL_REQUESTED")
                    && !matched_ids.iter().any(|(id, _)| *id == *rid)
                {
                    matched_ids.push((*rid, st.clone()));
                }
            }
        }
        Ok(resp) => {
            studio_err = resp
                .get("message")
                .and_then(|m| m.as_str())
                .map(|s| s.to_string());
        }
        Err(e) => studio_err = Some(e),
    }

    // Fallback to SearchApiService if Studio didn't find a session
    if matched_ids.is_empty() && session_id.is_none() {
        if let Ok(auth) = require_auth(acc) {
            if let Some(sid) = api.search_kernel_session_id(auth, slug).await {
                session_id = Some(sid);
            }
        }
    }
    if let Some(sid) = session_id {
        if !matched_ids.iter().any(|(id, _)| *id == sid) {
            matched_ids.push((sid, "ACTIVE".to_string()));
        }
    }

    if dry_run {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "ref": ref_str,
                    "kernel_id": kernel_id,
                    "matched_sessions": matched_ids.iter().map(|(id, st)| json!({"session_id": id, "status": st})).collect::<Vec<_>>(),
                    "studio_warning": studio_err,
                }))
                .unwrap()
            );
        } else if matched_ids.is_empty() {
            println!("Dry run: no active or queued session found for {ref_str}.");
            if let Some(err) = studio_err {
                eprintln!("Note: {err}");
            }
        } else {
            println!("Dry run: would cancel {ref_str}:");
            for (sid, st) in &matched_ids {
                println!("  session={sid} | status={st}");
            }
        }
        return 0;
    }

    if matched_ids.is_empty() {
        let mut status_hint = String::new();
        if let Ok(auth) = require_auth(acc) {
            if let Ok(v) = api.get_kernel_status(auth, owner, slug).await {
                if let Some(st) = v.get("status").and_then(|x| x.as_str()) {
                    status_hint = format!(" (current status: {st})");
                }
            }
        }
        let extra = studio_err
            .map(|e| format!(" [{e}]"))
            .unwrap_or_default();
        return die(&format!(
            "No active or queued session found for {ref_str}{status_hint}.{extra}"
        ));
    }

    let mut exit_code = 0;
    let mut results = Vec::new();
    for (sid, st) in matched_ids {
        match cancel_session_with_fallback(api, acc, sid).await {
            Ok(via) => {
                if !as_json {
                    println!("Cancel requested for session {sid} ({ref_str}, was {st}) via {via}.");
                }
                results.push(json!({"session_id": sid, "previous_status": st, "ok": true, "via": via}));
            }
            Err(e) => {
                exit_code = 1;
                if !as_json {
                    eprintln!("Cancel error for session {sid} ({ref_str}): {e}");
                }
                results.push(json!({"session_id": sid, "previous_status": st, "ok": false, "error": e}));
            }
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ref": ref_str,
                "results": results,
            }))
            .unwrap()
        );
    }
    exit_code
}

fn cmd_kernels_share(accounts: &[EnrichedAccount], account_query: Option<&str>, args: &[String]) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!(
            "Usage: kag kernels share <owner/kernel-slug> [options]\n\nOptions:\n  --group <slug>      Share with a Kaggle group (e.g. my-team)\n  --user <username>   Share with a specific username (repeatable)\n  --all-accounts      Share with all configured accounts\n  --role <role>       writer | reader | edit | view (default: writer)\n  --dry-run           Open Share modal invisibly, list matching options, cancel\n  --open              Open notebook in visible Kaggle Studio instead"
        );
        return 0;
    }
    let ref_str = &args[0];
    let Some((owner, _)) = ref_str.split_once('/') else {
        return die("Kernel must be in '<owner>/<kernel-slug>' format.");
    };
    let acc = match resolve_owner_account(accounts, account_query, Some(owner)) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    if args.iter().any(|a| a == "--open") {
        return cmd_open(accounts, &[acc.username.clone(), format!("https://www.kaggle.com/code/{ref_str}")]);
    }

    let mut targets: Vec<String> = Vec::new();
    let mut role = "writer".to_string();
    let mut all_accounts = false;
    let dry_run = args.iter().any(|a| a == "--dry-run");

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--group" | "-g" | "--user" | "-u" if i + 1 < args.len() => {
                targets.push(args[i + 1].clone());
                i += 2;
            }
            "--role" | "-r" if i + 1 < args.len() => {
                role = args[i + 1].clone();
                i += 2;
            }
            "--all-accounts" => {
                all_accounts = true;
                i += 1;
            }
            "--dry-run" => i += 1,
            other => return die(&format!("Unknown option: {other}")),
        }
    }
    if all_accounts {
        for a in accounts {
            if !a.username.eq_ignore_ascii_case(owner) {
                targets.push(a.username.clone());
            }
        }
    }
    if targets.is_empty() {
        return die("Specify --group <slug>, --user <username>, or --all-accounts.");
    }

    for target in targets {
        match studio_rpc(&json!({
            "action": "share_notebook",
            "account": acc.config.path,
            "ref": ref_str,
            "target": target,
            "role": role,
            "dryRun": dry_run,
        })) {
            Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
                println!("{}", resp.get("message").and_then(|m| m.as_str()).unwrap_or("Shared"));
                if let Some(opts) = resp.get("list").and_then(|l| l.as_array()) {
                    let s: Vec<&str> = opts.iter().filter_map(|x| x.as_str()).collect();
                    if !s.is_empty() {
                        println!("  Options: {}", s.join(", "));
                    }
                }
            }
            Ok(resp) => return die(resp.get("message").and_then(|m| m.as_str()).unwrap_or("Failed to share")),
            Err(e) => return die(&e),
        }
    }
    0
}

async fn cmd_competitions_list(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return run_python_kaggle_passthrough(accounts, account_query, &["competitions".into(), "list".into(), "--help".into()]);
    }
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let mut search: Option<String> = None;
    let mut page_size = 20u32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--search" | "-s" if i + 1 < args.len() => {
                search = Some(args[i + 1].clone());
                i += 2;
            }
            "--page-size" if i + 1 < args.len() => {
                page_size = args[i + 1].parse().unwrap_or(20);
                i += 2;
            }
            _ => i += 1,
        }
    }
    match api.list_competitions(auth, search.as_deref(), page_size).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let items = v.get("competitions").and_then(|c| c.as_array()).unwrap_or(&empty);
            for c in items {
                let r = c.get("ref").and_then(|x| x.as_str()).unwrap_or("");
                let t = c.get("title").and_then(|x| x.as_str()).unwrap_or("");
                println!("{r:<42} | {t}");
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_competitions_submissions(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    let comp = args
        .iter()
        .position(|a| a == "-c" || a == "--competition")
        .and_then(|i| args.get(i + 1))
        .or_else(|| args.first().filter(|a| !a.starts_with('-')));
    let Some(comp) = comp else {
        return run_python_kaggle_passthrough(accounts, account_query, &["competitions".into(), "submissions".into(), "--help".into()]);
    };
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.list_submissions(auth, comp).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let items = v.get("submissions").and_then(|s| s.as_array()).unwrap_or(&empty);
            for s in items {
                let fname = s.get("fileName").and_then(|x| x.as_str()).unwrap_or("");
                let st = s.get("status").and_then(|x| x.as_str()).unwrap_or("");
                let pub_s = s.get("publicScore").and_then(|x| x.as_str()).unwrap_or("");
                let date = s.get("date").and_then(|x| x.as_str()).unwrap_or("");
                println!("{date:<24} | {st:<10} | {pub_s:<10} | {fname}");
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_competitions_leaderboard(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    let comp = args
        .iter()
        .position(|a| a == "-c" || a == "--competition")
        .and_then(|i| args.get(i + 1))
        .or_else(|| args.first().filter(|a| !a.starts_with('-')));
    let Some(comp) = comp else {
        return run_python_kaggle_passthrough(accounts, account_query, &["competitions".into(), "leaderboard".into(), "--help".into()]);
    };
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    match api.list_leaderboard(auth, comp, 30).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let items = v.get("submissions").and_then(|s| s.as_array()).unwrap_or(&empty);
            for (idx, s) in items.iter().enumerate() {
                let team = s.get("teamName").and_then(|x| x.as_str()).unwrap_or("");
                let score = s.get("score").and_then(|x| x.as_str()).unwrap_or("");
                println!("{:>3}. {:<36} | {score}", idx + 1, team);
            }
            0
        }
        Err(e) => die(&e),
    }
}

async fn cmd_models_list(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return run_python_kaggle_passthrough(accounts, account_query, &["models".into(), "list".into(), "--help".into()]);
    }
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let owner = if args.iter().any(|a| a == "--mine" || a == "-m") {
        Some(acc.username.clone())
    } else {
        args.iter()
            .position(|a| a == "--owner")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let search = args
        .iter()
        .position(|a| a == "--search" || a == "-s")
        .and_then(|i| args.get(i + 1))
        .cloned();
    match api.list_models(auth, owner.as_deref(), search.as_deref(), 20).await {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                return 0;
            }
            let empty = vec![];
            let items = v.get("models").and_then(|m| m.as_array()).unwrap_or(&empty);
            for m in items {
                let r = m.get("ref").and_then(|x| x.as_str()).unwrap_or("");
                let t = m.get("title").and_then(|x| x.as_str()).unwrap_or("");
                println!("{r:<48} | {t}");
            }
            0
        }
        Err(e) => die(&e),
    }
}

fn cmd_open(accounts: &[EnrichedAccount], args: &[String]) -> i32 {
    let mut acc_query: Option<&str> = None;
    let mut target_url: Option<&str> = None;
    for a in args {
        if a.starts_with("http://") || a.starts_with("https://") {
            target_url = Some(a.as_str());
        } else if acc_query.is_none() {
            acc_query = Some(a.as_str());
        } else {
            target_url = Some(a.as_str());
        }
    }

    let mut resolved_account_path: Option<String> = None;
    let mut pairs: Vec<String> = Vec::new();
    if let Some(q) = acc_query {
        match resolve_account(accounts, Some(q)) {
            Ok(acc) => {
                resolved_account_path = Some(acc.config.path.clone());
                pairs.push(format!("account={}", urlencoding::encode(&acc.config.path)));
            }
            Err(e) => return die(&e),
        }
    }
    if let Some(u) = target_url {
        pairs.push(format!("url={}", urlencoding::encode(u)));
    }
    if studio_rpc_optional(&json!({
        "action": "open_studio",
        "account": resolved_account_path,
        "url": target_url,
    }))
    .is_ok()
    {
        return 0;
    }
    if pairs.is_empty() {
        let _ = Command::new("open").args(["-a", "Kaggle Studio"]).status();
    } else {
        let uri = format!("kagglestudio://open?{}", pairs.join("&"));
        let _ = Command::new("open").arg(uri).status();
    }
    0
}

fn studio_rpc_optional(payload: &Value) -> Result<Value, String> {
    let sock_path = studio_socket_path();
    let mut stream = UnixStream::connect(&sock_path).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    let line = format!("{payload}\n");
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).map_err(|e| e.to_string())?;
    serde_json::from_str(&resp_line).map_err(|e| e.to_string())
}

fn ensure_studio_daemon() -> Result<(), String> {
    let sock_path = studio_socket_path();
    if sock_path.exists() {
        if studio_rpc_optional(&json!({ "action": "ping" })).is_ok() {
            return Ok(());
        }
    }
    let bin = Path::new(STUDIO_BIN);
    if !bin.exists() {
        return Err(format!("Kaggle Studio binary not found at {}", bin.display()));
    }
    Command::new(bin)
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to start Kaggle Studio daemon: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if sock_path.exists() && studio_rpc_optional(&json!({ "action": "ping" })).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("Timed out waiting for Kaggle Studio background daemon socket.".to_string())
}

fn studio_rpc(payload: &Value) -> Result<Value, String> {
    ensure_studio_daemon()?;
    let sock_path = studio_socket_path();
    let mut stream = UnixStream::connect(&sock_path).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(45))).ok();
    let line = format!("{payload}\n");
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).map_err(|e| e.to_string())?;
    if resp_line.trim().is_empty() {
        return Err("Empty response from Kaggle Studio automation daemon.".to_string());
    }
    serde_json::from_str(&resp_line).map_err(|e| e.to_string())
}

fn run_python_kaggle_passthrough(
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    passthrough_args: &[String],
) -> i32 {
    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let py_bin = resolve_kaggle_python();
    if py_bin.contains('/') && !Path::new(&py_bin).exists() {
        return die(&format!(
            "Fallback Kaggle CLI Python environment not found at '{py_bin}'. Install kaggle CLI or set KAG_PYTHON."
        ));
    }

    let script = r#"
import json, os, sys
from pathlib import Path

cred_path = sys.argv[1]
args = json.loads(sys.argv[2])
cred = json.loads(Path(cred_path).read_text(encoding="utf-8"))
for k in [k for k in os.environ if k.startswith("KAGGLE_")]:
    del os.environ[k]

token = cred.get("token")
if token:
    os.environ["KAGGLE_API_TOKEN"] = token
    tok_fn = lambda: (token, "kaggle-studio")
    key_fn = lambda: None
else:
    os.environ["KAGGLE_USERNAME"] = cred["username"]
    os.environ["KAGGLE_KEY"] = cred["key"]
    tok_fn = lambda: (None, None)
    key_fn = lambda: (cred["username"], cred["key"])

import kagglesdk.kaggle_env as k_env
import kagglesdk.kaggle_http_client as k_http
k_env.get_access_token_from_env = tok_fn
k_http.get_access_token_from_env = tok_fn
k_http._get_apikey_creds = key_fn

import kaggle
import kaggle.cli as k_cli
k_ext = sys.modules["kaggle.api.kaggle_api_extended"]
k_ext.get_access_token_from_env = tok_fn
kaggle.api.config = cred_path
kaggle.api.authenticate()
sys.argv = ["kaggle", *args]
sys.exit(int(k_cli.main() or 0))
"#;

    let mut cmd = Command::new(resolve_kaggle_python());
    cmd.arg("-c")
        .arg(script)
        .arg(&acc.config.path)
        .arg(serde_json::to_string(passthrough_args).unwrap());
    // Clear inherited KAGGLE_* env vars cleanly
    for (k, _) in std::env::vars() {
        if k.starts_with("KAGGLE_") {
            cmd.env_remove(&k);
        }
    }
    let _ = auth;
    match cmd.status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => die(&format!("Failed to run fallback kaggle CLI: {e}")),
    }
}

fn parse_duration_secs(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_lowercase();
    if let Some(v) = s.strip_suffix('h') {
        return v
            .parse::<u64>()
            .map(|n| n * 3600)
            .map_err(|_| format!("Invalid duration '{raw}'"));
    }
    if let Some(v) = s.strip_suffix('m') {
        return v
            .parse::<u64>()
            .map(|n| n * 60)
            .map_err(|_| format!("Invalid duration '{raw}'"));
    }
    if let Some(v) = s.strip_suffix('s') {
        return v
            .parse::<u64>()
            .map_err(|_| format!("Invalid duration '{raw}'"));
    }
    s.parse::<u64>()
        .map_err(|_| format!("Invalid duration '{raw}' (use e.g. 30s, 15m, 2h)"))
}

fn autosubmit_state_path() -> PathBuf {
    kaggle_core::config::config_dir().join("autosubmit-state.json")
}

fn load_autosubmit_state() -> HashMap<String, Value> {
    let path = autosubmit_state_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_autosubmit_state(state: &HashMap<String, Value>) {
    let path = autosubmit_state_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(s) = serde_json::to_string_pretty(state) {
        let _ = fs::write(path, s);
    }
}

fn sanitize_kaggle_slug_part(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn pick_submission_file(files: &[Value], override_name: Option<&str>) -> Option<(String, String)> {
    let extract = |f: &Value| -> Option<(String, String)> {
        let name = f.get("fileName").and_then(|x| x.as_str())?.to_string();
        let url = f.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
        Some((name, url))
    };

    let list: Vec<(String, String)> = files.iter().filter_map(extract).collect();
    if let Some(wanted) = override_name {
        if let Some(found) = list
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(wanted) || n.ends_with(&format!("/{wanted}")))
        {
            return Some(found.clone());
        }
    }
    for exact in ["submission.parquet", "submission.csv", "submission.zip"] {
        if let Some(found) = list
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(exact) || n.ends_with(&format!("/{exact}")))
        {
            return Some(found.clone());
        }
    }
    if let Some(found) = list.iter().find(|(n, _)| {
        let low = n.to_lowercase();
        low.contains("submission")
            && (low.ends_with(".parquet") || low.ends_with(".csv") || low.ends_with(".zip") || low.ends_with(".json"))
    }) {
        return Some(found.clone());
    }
    let data_files: Vec<(String, String)> = list
        .into_iter()
        .filter(|(n, _)| {
            let low = n.to_lowercase();
            low.ends_with(".parquet") || low.ends_with(".csv")
        })
        .collect();
    if data_files.len() == 1 {
        return Some(data_files[0].clone());
    }
    None
}

async fn detect_higher_is_better(
    api: &KaggleApiClient,
    auth: &AuthKind,
    comp: &str,
    metric_hint: Option<&str>,
    direction_override: &str,
) -> bool {
    match direction_override {
        "higher" | "max" | "desc" => return true,
        "lower" | "min" | "asc" => return false,
        _ => {}
    }
    if let Ok(lb) = api.list_leaderboard(auth, comp, 20).await {
        if let Some(arr) = lb.get("submissions").and_then(|x| x.as_array()) {
            let scores: Vec<f64> = arr
                .iter()
                .filter_map(|s| {
                    s.get("score")
                        .and_then(|v| v.as_str().and_then(|t| t.trim().parse::<f64>().ok()).or_else(|| v.as_f64()))
                })
                .filter(|x| x.is_finite())
                .collect();
            if scores.len() >= 2 {
                let first = scores[0];
                let last = *scores.last().unwrap();
                if (first - last).abs() > 1e-12 {
                    return first > last;
                }
            }
        }
    }
    if let Some(m) = metric_hint {
        let low = m.to_lowercase();
        if ["error", "loss", "rmse", "rmsle", "mae", "mse", "logloss", "brier", "pinball"]
            .iter()
            .any(|k| low.contains(k))
        {
            return false;
        }
    }
    true
}

fn is_better_score(candidate: f64, current: Option<f64>, higher_is_better: bool, min_delta: f64) -> bool {
    let Some(cur) = current else {
        return true;
    };
    if higher_is_better {
        candidate > cur + min_delta
    } else {
        candidate < cur - min_delta
    }
}

async fn cmd_autosubmit(
    api: &KaggleApiClient,
    accounts: &[EnrichedAccount],
    account_query: Option<&str>,
    args: &[String],
    as_json: bool,
) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage:\n  \
               kag [-a <acc>] autosubmit -c <comp> [-c <comp2> ...] [options]\n  \
               kag [-a <acc>] autosubmit --all-entered [options]\n  \
               kag [-a <acc>] competitions autosubmit -c <comp> [options]\n\n\
             Automatically scans public notebooks on competitions the selected account has entered.\n\
             If a public notebook has a strictly better public LB score than the account's current best\n\
             submission, clones it to the account, runs it, waits for completion, and submits the output.\n\n\
             Options:\n  \
               -c, --competition <slug>   Competition slug (repeatable or comma-separated)\n  \
               --all-entered              Scan all competitions the selected account has entered\n  \
               --watch <duration>         Keep scanning in a loop (e.g. 15m, 30m, 1h)\n  \
               --min-delta <float>        Minimum score improvement over owner's best (default: 1e-6)\n  \
               --direction <auto|higher|lower>  Metric direction (default: auto from leaderboard)\n  \
               --submission-file <name>   Expected output filename (default: auto-detect)\n  \
               --max-wait <duration>      Max wait for cloned kernel to finish (default: 9h)\n  \
               --force-unentered          Allow scanning competitions not in account's entered list\n  \
               --no-submit                Clone & run better kernel without submitting\n  \
               --dry-run                  Scan & report only; do not clone, run, or submit\n  \
               --json                     Output structured JSON (one-shot / dry-run)"
        );
        return 0;
    }

    let mut requested_comps: Vec<String> = Vec::new();
    let mut all_entered = false;
    let mut watch_secs: Option<u64> = None;
    let mut min_delta: f64 = 1e-6;
    let mut direction = "auto".to_string();
    let mut submission_file: Option<String> = None;
    let mut max_wait_secs: u64 = 9 * 3600;
    let mut force_unentered = false;
    let mut no_submit = false;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-c" | "--competition" if i + 1 < args.len() => {
                for part in args[i + 1].split(',') {
                    let s = clean_comp_slug(part);
                    if !s.is_empty() && !requested_comps.contains(&s) {
                        requested_comps.push(s);
                    }
                }
                i += 2;
            }
            "--all-entered" => {
                all_entered = true;
                i += 1;
            }
            "--watch" if i + 1 < args.len() => {
                match parse_duration_secs(&args[i + 1]) {
                    Ok(secs) if secs >= 30 => watch_secs = Some(secs),
                    Ok(_) => return die("--watch interval must be at least 30s."),
                    Err(e) => return die(&e),
                }
                i += 2;
            }
            "--min-delta" if i + 1 < args.len() => {
                min_delta = args[i + 1].parse::<f64>().unwrap_or(1e-6);
                i += 2;
            }
            "--direction" if i + 1 < args.len() => {
                direction = args[i + 1].to_lowercase();
                i += 2;
            }
            "--submission-file" if i + 1 < args.len() => {
                submission_file = Some(args[i + 1].clone());
                i += 2;
            }
            "--max-wait" if i + 1 < args.len() => {
                match parse_duration_secs(&args[i + 1]) {
                    Ok(secs) => max_wait_secs = secs,
                    Err(e) => return die(&e),
                }
                i += 2;
            }
            "--force-unentered" => {
                force_unentered = true;
                i += 1;
            }
            "--no-submit" => {
                no_submit = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            other if !other.starts_with('-') => {
                let s = clean_comp_slug(other);
                if !s.is_empty() && !requested_comps.contains(&s) {
                    requested_comps.push(s);
                }
                i += 1;
            }
            other => return die(&format!("Unknown option: {other}")),
        }
    }

    if requested_comps.is_empty() && !all_entered {
        return die("Specify at least one competition with -c <slug> or pass --all-entered.");
    }

    let acc = match resolve_account(accounts, account_query) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };
    let auth = match require_auth(acc) {
        Ok(a) => a,
        Err(e) => return die(&e),
    };

    let ts = || Utc::now().format("%H:%M:%S").to_string();

    loop {
        // 1. Fetch competitions this account is entered in
        let mut entered_map: HashMap<String, (Option<i64>, Option<String>)> = HashMap::new();
        match api.list_entered_competitions(auth, 50).await {
            Ok(v) => {
                if let Some(arr) = v.get("competitions").and_then(|x| x.as_array()) {
                    for c in arr {
                        let ref_url = c.get("ref").and_then(|x| x.as_str()).unwrap_or("");
                        let slug = clean_comp_slug(ref_url);
                        if slug.is_empty() {
                            continue;
                        }
                        let cid = c.get("id").and_then(|x| x.as_i64());
                        let metric = c
                            .get("evaluationMetric")
                            .and_then(|x| x.as_str())
                            .map(|s| s.to_string());
                        entered_map.insert(slug, (cid, metric));
                    }
                }
            }
            Err(e) => {
                if all_entered {
                    return die(&format!("Failed to list entered competitions: {e}"));
                }
                if !as_json {
                    eprintln!("[{}] Warning: could not verify entered competitions ({e})", ts());
                }
            }
        }

        let target_comps: Vec<String> = if all_entered {
            let mut keys: Vec<String> = entered_map.keys().cloned().collect();
            keys.sort();
            keys
        } else {
            let mut filtered = Vec::new();
            for comp in &requested_comps {
                if !entered_map.is_empty() && !entered_map.contains_key(comp) && !force_unentered {
                    if !as_json {
                        println!(
                            "[{}] [{}] Skipped: account '{}' has not entered this competition (pass --force-unentered to override).",
                            ts(),
                            comp,
                            acc.username
                        );
                    }
                    continue;
                }
                filtered.push(comp.clone());
            }
            filtered
        };

        let mut state = load_autosubmit_state();
        let mut report: Vec<Value> = Vec::new();

        for comp in &target_comps {
            let (comp_id_hint, metric_hint) = entered_map
                .get(comp)
                .cloned()
                .unwrap_or((None, None));
            let higher_is_better = detect_higher_is_better(
                api,
                auth,
                comp,
                metric_hint.as_deref(),
                &direction,
            )
            .await;

            // 2. Owner's current best public score on this competition
            let mut owner_best: Option<f64> = None;
            if let Ok(subs_val) = api.list_submissions(auth, comp).await {
                if let Some(arr) = subs_val.get("submissions").and_then(|x| x.as_array()) {
                    for s in arr {
                        let status = s
                            .get("status")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_uppercase();
                        let has_err = s
                            .get("errorDescription")
                            .and_then(|x| x.as_str())
                            .map(|e| !e.trim().is_empty())
                            .unwrap_or(false);
                        if status != "COMPLETE" || has_err {
                            continue;
                        }
                        let score_opt = s.get("publicScore").and_then(|v| {
                            v.as_f64()
                                .or_else(|| v.as_str().and_then(|t| t.trim().parse::<f64>().ok()))
                        });
                        if let Some(sc) = score_opt.filter(|x| x.is_finite()) {
                            owner_best = Some(match owner_best {
                                None => sc,
                                Some(cur) => {
                                    if higher_is_better {
                                        cur.max(sc)
                                    } else {
                                        cur.min(sc)
                                    }
                                }
                            });
                        }
                    }
                }
            }

            // 3. Scan public scored kernels
            let public_kernels = match api
                .list_public_scored_kernels(comp, comp_id_hint, higher_is_better, 25)
                .await
            {
                Ok(list) => list,
                Err(e) => {
                    if !as_json {
                        eprintln!("[{}] [{}] Failed to scan public kernels: {e}", ts(), comp);
                    }
                    report.push(json!({
                        "competition": comp,
                        "account": acc.username,
                        "error": e,
                    }));
                    continue;
                }
            };

            let best_candidate = public_kernels
                .iter()
                .filter(|k| {
                    let owner = k.kernel_ref.split('/').next().unwrap_or("");
                    !owner.eq_ignore_ascii_case(&acc.username)
                })
                .filter(|k| k.has_linked_submission || k.has_data_output_files)
                .filter(|k| {
                    let state_key = format!(
                        "{}::{}::{}::{}",
                        acc.username.to_lowercase(),
                        comp,
                        k.kernel_ref.to_lowercase(),
                        k.script_version_id.unwrap_or(0)
                    );
                    !state.contains_key(&state_key)
                })
                .find(|k| is_better_score(k.best_public_score, owner_best, higher_is_better, min_delta));

            let top_public = public_kernels.first();
            let dir_label = if higher_is_better { "higher" } else { "lower" };

            let Some(cand) = best_candidate else {
                if !as_json {
                    println!(
                        "[{}] [{}] No better public kernel (dir={}, owner_best={}, top_public={}).",
                        ts(),
                        comp,
                        dir_label,
                        owner_best
                            .map(|x| format!("{x:.5}"))
                            .unwrap_or_else(|| "none".to_string()),
                        top_public
                            .map(|k| format!("{:.5} ({})", k.best_public_score, k.kernel_ref))
                            .unwrap_or_else(|| "none".to_string()),
                    );
                }
                report.push(json!({
                    "competition": comp,
                    "account": acc.username,
                    "direction": dir_label,
                    "owner_best": owner_best,
                    "top_public": top_public.map(|k| json!({
                        "ref": k.kernel_ref,
                        "score": k.best_public_score,
                        "title": k.title,
                    })),
                    "action": "none",
                }));
                continue;
            };

            if !as_json {
                println!(
                    "[{}] [{}] Found better public kernel: {} (score={:.5} vs owner_best={}, dir={})",
                    ts(),
                    comp,
                    cand.kernel_ref,
                    cand.best_public_score,
                    owner_best
                        .map(|x| format!("{x:.5}"))
                        .unwrap_or_else(|| "none".to_string()),
                    dir_label
                );
            }

            if dry_run {
                report.push(json!({
                    "competition": comp,
                    "account": acc.username,
                    "direction": dir_label,
                    "owner_best": owner_best,
                    "candidate": {
                        "ref": cand.kernel_ref,
                        "title": cand.title,
                        "score": cand.best_public_score,
                        "script_version_id": cand.script_version_id,
                        "has_linked_submission": cand.has_linked_submission,
                        "is_gpu_enabled": cand.is_gpu_enabled,
                    },
                    "action": "would_clone_run_submit",
                }));
                continue;
            }

            // Check daily submission limit before burning GPU quota
            if !no_submit {
                if let Ok(lim) = api.get_submission_limits(auth, comp).await {
                    let allowed = lim
                        .get("numAllowedNow")
                        .and_then(|x| x.as_i64())
                        .unwrap_or(1);
                    if allowed <= 0 {
                        if !as_json {
                            println!(
                                "[{}] [{}] Daily submission limit reached (numAllowedNow=0); skipping for now.",
                                ts(),
                                comp
                            );
                        }
                        report.push(json!({
                            "competition": comp,
                            "account": acc.username,
                            "candidate": cand.kernel_ref,
                            "action": "skipped_submission_limit",
                        }));
                        continue;
                    }
                }
            }

            // 4. Fetch source & metadata of the winning public kernel
            let Some((pub_owner, pub_slug)) = cand.kernel_ref.split_once('/') else {
                continue;
            };
            let det = match api.get_kernel(auth, pub_owner, pub_slug).await {
                Ok(v) => v,
                Err(e) => {
                    if !as_json {
                        eprintln!("[{}] [{}] Failed to fetch kernel {}: {e}", ts(), comp, cand.kernel_ref);
                    }
                    continue;
                }
            };
            let meta = det.get("metadata").cloned().unwrap_or_else(|| json!({}));
            let blob = det.get("blob").cloned().unwrap_or_else(|| json!({}));
            let raw_source = blob
                .get("source")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if raw_source.is_empty() {
                if !as_json {
                    eprintln!("[{}] [{}] Empty source for {}; skipping.", ts(), comp, cand.kernel_ref);
                }
                continue;
            }
            let kernel_type = blob
                .get("kernelType")
                .or_else(|| meta.get("kernelType"))
                .and_then(|x| x.as_str())
                .unwrap_or("notebook");
            let language = blob
                .get("language")
                .or_else(|| meta.get("language"))
                .and_then(|x| x.as_str())
                .unwrap_or("python");
            let source = if kernel_type.eq_ignore_ascii_case("notebook") {
                normalize_notebook_json(&raw_source).unwrap_or(raw_source)
            } else {
                raw_source
            };

            let comp_short = sanitize_kaggle_slug_part(comp, 16);
            let src_short = sanitize_kaggle_slug_part(pub_slug, 24);
            let dest_slug = format!("auto-{comp_short}-{src_short}");
            let dest_ref = format!("{}/{dest_slug}", acc.username);
            let dest_title = format!(
                "Auto {} ({:.4})",
                cand.title.chars().take(36).collect::<String>(),
                cand.best_public_score
            );

            let mut comp_sources: Vec<String> = meta
                .get("competitionDataSources")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(clean_comp_slug))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if !comp_sources.iter().any(|c| c == comp) {
                comp_sources.push(comp.clone());
            }

            let ds_sources = meta
                .get("datasetDataSources")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let k_sources = meta
                .get("kernelDataSources")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let m_sources = meta
                .get("modelDataSources")
                .cloned()
                .unwrap_or_else(|| json!([]));

            let mut payload = json!({
                "slug": dest_ref,
                "newTitle": dest_title,
                "text": source,
                "language": language,
                "kernelType": kernel_type,
                "isPrivate": true,
                "enableGpu": meta.get("enableGpu").and_then(|x| x.as_bool()).unwrap_or(cand.is_gpu_enabled),
                "enableTpu": meta.get("enableTpu").and_then(|x| x.as_bool()).unwrap_or(false),
                "enableInternet": meta.get("enableInternet").and_then(|x| x.as_bool()).unwrap_or(false),
                "datasetDataSources": ds_sources,
                "competitionDataSources": comp_sources,
                "kernelDataSources": k_sources,
                "modelDataSources": m_sources,
                "categoryIds": [],
            });
            if let Some(shape) = meta
                .get("machineShape")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
            {
                payload["machineShape"] = json!(shape);
            }
            if let Some(docker) = meta
                .get("dockerImage")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                payload["dockerImage"] = json!(docker);
            }

            if !as_json {
                println!("[{}] [{}] Cloning {} -> {} and starting run...", ts(), comp, cand.kernel_ref, dest_ref);
            }
            let save_resp = match api.save_kernel(auth, payload).await {
                Ok(v) => v,
                Err(e) => {
                    if !as_json {
                        eprintln!("[{}] [{}] Failed to push cloned kernel {dest_ref}: {e}", ts(), comp);
                    }
                    report.push(json!({
                        "competition": comp,
                        "candidate": cand.kernel_ref,
                        "dest_ref": dest_ref,
                        "error": e,
                    }));
                    continue;
                }
            };
            if let Some(err) = save_resp
                .get("error")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                if !as_json {
                    eprintln!("[{}] [{}] Push error for {dest_ref}: {err}", ts(), comp);
                }
                report.push(json!({
                    "competition": comp,
                    "candidate": cand.kernel_ref,
                    "dest_ref": dest_ref,
                    "error": err,
                }));
                continue;
            }
            let version_number = save_resp
                .get("versionNumber")
                .and_then(|x| x.as_i64())
                .unwrap_or(1);

            // 5. Wait for cloned kernel run to finish
            if !as_json {
                println!("[{}] [{}] Pushed {dest_ref} v{version_number}; waiting for completion...", ts(), comp);
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            let deadline = Instant::now() + Duration::from_secs(max_wait_secs);
            let mut last_status = String::new();
            let mut final_status = "TIMEOUT".to_string();
            while Instant::now() < deadline {
                if let Ok(st) = api.get_kernel_status(auth, &acc.username, &dest_slug).await {
                    let cur = st
                        .get("status")
                        .and_then(|x| x.as_str())
                        .unwrap_or("UNKNOWN")
                        .to_uppercase();
                    if cur != last_status {
                        if !as_json {
                            println!("[{}] [{}] {dest_ref} status: {cur}", ts(), comp);
                        }
                        last_status = cur.clone();
                    }
                    if matches!(
                        cur.as_str(),
                        "COMPLETE" | "ERROR" | "CANCELLED" | "CANCEL_ACKNOWLEDGED"
                    ) {
                        final_status = cur;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(15)).await;
            }

            let state_key = format!(
                "{}::{}::{}::{}",
                acc.username.to_lowercase(),
                comp,
                cand.kernel_ref.to_lowercase(),
                cand.script_version_id.unwrap_or(0)
            );

            if final_status != "COMPLETE" {
                if !as_json {
                    eprintln!("[{}] [{}] Cloned kernel {dest_ref} ended with status {final_status}; skipping submission.", ts(), comp);
                }
                state.insert(
                    state_key,
                    json!({
                        "status": final_status,
                        "dest_ref": dest_ref,
                        "score": cand.best_public_score,
                        "updated_at": Utc::now().to_rfc3339(),
                    }),
                );
                save_autosubmit_state(&state);
                report.push(json!({
                    "competition": comp,
                    "candidate": cand.kernel_ref,
                    "dest_ref": dest_ref,
                    "run_status": final_status,
                    "submitted": false,
                }));
                continue;
            }

            if no_submit {
                state.insert(
                    state_key,
                    json!({
                        "status": "COMPLETE_NO_SUBMIT",
                        "dest_ref": dest_ref,
                        "score": cand.best_public_score,
                        "updated_at": Utc::now().to_rfc3339(),
                    }),
                );
                save_autosubmit_state(&state);
                report.push(json!({
                    "competition": comp,
                    "candidate": cand.kernel_ref,
                    "dest_ref": dest_ref,
                    "run_status": "COMPLETE",
                    "submitted": false,
                }));
                continue;
            }

            // 6. Inspect output files and submit
            let out_val = api.list_kernel_output(auth, &acc.username, &dest_slug).await;
            let empty_files = vec![];
            let files = out_val
                .as_ref()
                .ok()
                .and_then(|v| v.get("files"))
                .and_then(|x| x.as_array())
                .unwrap_or(&empty_files);

            let Some((sub_file, sub_url)) = pick_submission_file(files, submission_file.as_deref()) else {
                if !as_json {
                    eprintln!(
                        "[{}] [{}] Kernel {dest_ref} finished COMPLETE, but no submission file found in output.",
                        ts(),
                        comp
                    );
                }
                report.push(json!({
                    "competition": comp,
                    "candidate": cand.kernel_ref,
                    "dest_ref": dest_ref,
                    "run_status": "COMPLETE",
                    "submitted": false,
                    "error": "No submission file found in kernel output",
                }));
                continue;
            };

            let desc = format!(
                "Auto-submitted via kag from {} (public LB {:.5})",
                cand.kernel_ref, cand.best_public_score
            );
            if !as_json {
                println!(
                    "[{}] [{}] Submitting {dest_ref} v{version_number} ({sub_file})...",
                    ts(),
                    comp
                );
            }

            let mut submitted_ok = false;
            let mut submit_msg = String::new();
            match api
                .create_code_submission(
                    auth,
                    comp,
                    &acc.username,
                    &dest_slug,
                    version_number,
                    &sub_file,
                    &desc,
                )
                .await
            {
                Ok(resp) => {
                    submitted_ok = true;
                    submit_msg = resp
                        .get("message")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Code submission accepted")
                        .to_string();
                }
                Err(code_err) => {
                    // Fallback for regular (non-code) competitions: download output file & submit via file upload
                    if !sub_url.is_empty() {
                        let tmp_dir = kaggle_core::config::config_dir()
                            .join("autosubmit-tmp")
                            .join(comp);
                        let local_file = tmp_dir.join(
                            Path::new(&sub_file)
                                .file_name()
                                .unwrap_or_else(|| std::ffi::OsStr::new("submission.csv")),
                        );
                        if api.download_url_to_file(auth, &sub_url, &local_file).await.is_ok() {
                            let pass_args = vec![
                                "competitions".to_string(),
                                "submit".to_string(),
                                "-c".to_string(),
                                comp.clone(),
                                "-f".to_string(),
                                local_file.to_string_lossy().to_string(),
                                "-m".to_string(),
                                desc.clone(),
                            ];
                            let rc = run_python_kaggle_passthrough(accounts, Some(&acc.username), &pass_args);
                            let _ = fs::remove_file(&local_file);
                            if rc == 0 {
                                submitted_ok = true;
                                submit_msg = format!("Submitted file {sub_file} via upload fallback");
                            } else {
                                submit_msg = format!("Code submit failed ({code_err}); file submit exit {rc}");
                            }
                        } else {
                            submit_msg = format!("Code submit failed ({code_err}); output download failed");
                        }
                    } else {
                        submit_msg = code_err;
                    }
                }
            }

            if !as_json {
                if submitted_ok {
                    println!("[{}] [{}] SUCCESS: {submit_msg}", ts(), comp);
                } else {
                    eprintln!("[{}] [{}] Submission failed: {submit_msg}", ts(), comp);
                }
            }

            state.insert(
                state_key,
                json!({
                    "status": if submitted_ok { "SUBMITTED" } else { "SUBMIT_FAILED" },
                    "dest_ref": dest_ref,
                    "version": version_number,
                    "file": sub_file,
                    "score": cand.best_public_score,
                    "message": submit_msg,
                    "updated_at": Utc::now().to_rfc3339(),
                }),
            );
            save_autosubmit_state(&state);

            report.push(json!({
                "competition": comp,
                "account": acc.username,
                "candidate": cand.kernel_ref,
                "candidate_score": cand.best_public_score,
                "owner_best": owner_best,
                "dest_ref": dest_ref,
                "version": version_number,
                "file": sub_file,
                "submitted": submitted_ok,
                "message": submit_msg,
            }));
        }

        if as_json && watch_secs.is_none() {
            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        }

        match watch_secs {
            Some(secs) => {
                if !as_json {
                    println!("[{}] Sleeping {}s before next scan...", ts(), secs);
                }
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
            None => break,
        }
    }

    0
}

fn print_help() {
    let accounts_count = load_accounts().len();
    println!(
        "kag (Rust v2.0, {accounts_count} accounts) — Multi-account Kaggle CLI tied to Kaggle Studio\n\n\
Monitoring & App:\n  \
  kag status [--json]                  Quotas & running kernels across all accounts\n  \
  kag running [--json]                 Currently running/queued kernels\n  \
  kag quota [--json]                   GPU/TPU quota across accounts\n  \
  kag open [account] [url]             Open Kaggle Studio window on account/url\n  \
  kag accounts list|add|remove|default Manage accounts shared with Kaggle Studio\n  \
  kag groups <group-slug> [--json]     List members of a Kaggle group (e.g. my-team)\n  \
  kag theme monitor <obsidian|kaggle|light> | studio <kaggle|light>\n  \
  kag which                            Show resolved default account\n\n\
Notebooks & Datasets (Native Rust + Headless Studio):\n  \
  kag datasets share <owner/slug> --group <slug> [--role writer|reader]\n  \
  kag datasets share <owner/slug> --all-accounts [--role writer|reader]\n  \
  kag datasets unshare <owner/slug> --group <slug> | --user <user>\n  \
  kag kernels shared [-a <acc>]        List notebooks shared with account\n  \
  kag kernels share <owner/slug> --group <slug> [--role writer|reader]\n  \
  kag kernels stop|cancel <owner/slug> [--dry-run]   Cancel a queued or running kernel\n  \
  kag kernels cancel --all [--queued] [--all-accounts] [--dry-run]  Cancel all active/queued kernels\n  \
  kag kernels delete <owner/slug> [--save-dir <dir>]  Save artifacts & delete kernel\n  \
  kag [-a <acc>] kernels run <file> -c <comp> [--data-competition <c2>] [--accelerator auto|pro6000] [--auto-delete 5m|after-finish]\n  \
  kag [-a <acc>] kernels push [-p <dir>] [-c <comp>] [--data-competition <c2>] [--accelerator auto] [--auto-delete 5m|after-finish]\n  \
  kag competitions accelerators <comp> [--json]  Detect competition-exclusive accelerators\n  \
  kag competitions bridge <comp> [--rebuild]     Copy competition data to CPU notebook output\n  \
  kag [-a <acc>] autosubmit -c <comp> [--watch 30m] [--dry-run]  Auto-clone, run & submit better public kernels\n  \
  kag [-a <acc>] kernels list|status|logs|pull|output ...\n\n\
Full Kaggle CLI Pass-Through:\n  \
  kag [-a <acc>] competitions|datasets|kernels|models|files|benchmarks ...\n\n\
Account selector (-a / --account):\n  \
  Index (1, 2, 3), username (alice), prefix (ali), or label (work.json)"
    );
}
