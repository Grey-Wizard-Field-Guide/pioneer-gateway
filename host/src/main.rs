//! `agent-chat-host [--port <n>] [--root <dir>] [--page <dir>] [--state <dir>] [--dev] [--harness-repo <dir>] [--folder <dir>]… [--no-memory]`
//! (`agent-chat-host --agents-json` prints every agent's entry and exits.)
//!
//! Serves the built chat page and the one WebSocket. With no flags it runs as the release does: what
//! `~/.pioneer/config` says (`bootstrap.rs`: the port, `<data>/gateway` for its data, the "reachable"
//! switch, where the Datalake Service is), keys from the environment (the service file loads
//! `~/.pioneer/secrets`). A flag wins over the file. Each `--folder` is offered as a recent folder in
//! the new-session picker (newest first, as given), ahead of the folders kept in the state.
//!
//! - `--port`: where it listens (`gateway.port`, else 8700).
//! - `--root`: the app's folder, holding `page/` (a release) or `chat/dist/public` (a working tree),
//!   and the program folders entries name (`harness-acp/`). By default the folder above the binary's `bin/` when it holds `page/` (a
//!   release, or the release archive's `gateway/`); a debug build falls back to its working tree.
//! - `--state`: the host's data (`<data>/gateway`, `data` from `~/.pioneer/config`, by default
//!   `~/.pioneer/data/gateway`). Production and test keep theirs in `~/.local/share/pioneer-chat/<env>/state`.
//! - `--dev` (or `PIONEER_DEV=on` in the environment): the development flag. The native
//!   harness, our agents builder and agent1, is offered only with it; without it they are not listed or
//!   started and nothing of theirs is read (harness-acp, the checkout's `talks/`). Off by default.
//! - `--harness-repo`: the checkout agents run from, with `--dev` (the option and its default are their entries'
//!   `checkout`, B15: our harness's, whose `talks/` hold terminal harness runs, for Recent). By default the one this
//!   build was made for (`PIONEER_HARNESS_REPO` when it was compiled: build.sh and deploy/release set it; the release
//!   archive's build does not).
//! - `--no-memory`: capture nothing into the memory, whatever the instance's store
//!   (`PIONEER_CHAT_MEMORY` in its env file; turn 55). Scratch and dev hosts
//!   pass it (their chats are checks); production and test don't.

use std::{net::SocketAddr, path::PathBuf};

use host::{AgentRegistry, HostConfig, folder, serve};

/// The development flag in the environment (for a service file that loads an env file, as ours do).
const DEV_ENV: &str = "PIONEER_DEV";

fn main() -> std::io::Result<()> {
    // Wall 1 OS Disk Guard helper (`agent-chat-host --sandbox-exec <profile.json> -- <cmd> ...`):
    // runs before any threads or Tokio runtime start, enforces Landlock in-process, and execvp's the agent.
    host::sandbox::maybe_run_sandbox_exec();
    // Declarative pre-tool security guard (`agent-chat-host --pre-tool-guard`):
    // runs before Tokio/logging (<5ms, zero stray stdout, always exits 0 with strict protojson).
    host::sandbox::maybe_run_pre_tool_guard();
    // Harden the Gateway process on Linux (`PR_SET_DUMPABLE=0`) so same-uid sandboxed agent children
    // cannot inspect `/proc/<gateway_pid>/environ` or `/proc/<gateway_pid>/mem`.
    host::sandbox::harden_gateway_process();
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async_main())
}

async fn async_main() -> std::io::Result<()> {
    let mut port = None;
    let mut page = None;
    let mut folders = Vec::new();
    let mut state = None;
    let mut root = None;
    let mut dev = std::env::var(DEV_ENV).is_ok_and(|v| v.trim() == "on");
    // The checkout agents run from (their entries' `checkout`, B15): its own option, else the one the build names.
    let checkout_option = host::agent::checkout_option();
    let mut checkout = checkout_option.and_then(|(_, built_in)| built_in).map(PathBuf::from);
    let mut memory = true;
    let mut memory_check = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = Some(args.next().and_then(|p| p.parse::<u16>().ok()).expect("--port <n>")),
            "--page" => page = args.next().map(PathBuf::from),
            "--folder" => folders.push(PathBuf::from(args.next().expect("--folder <dir>"))),
            "--state" => state = args.next().map(PathBuf::from),
            "--root" => root = args.next().map(PathBuf::from),
            o if checkout_option.is_some_and(|(option, _)| option == o) => checkout = Some(PathBuf::from(args.next().unwrap_or_else(|| panic!("{o} <dir>")))),
            "--dev" => dev = true,
            "--no-memory" => memory = false,
            // The after-switch check for this instance's store (`PIONEER_CHAT_MEMORY`) and its
            // `--state`: every Claude and Codex conversation on disk and every harness chat in the
            // store up to its end, or listed; read only, then exits (turn 60). Exit 1 if any is not.
            "--memory-check" => memory_check = true,
            // Every agent's entry as JSON, for the checks generated from them; nothing starts.
            "--agents-json" => {
                println!("{}", serde_json::to_string_pretty(&host::agent::describe_all()).unwrap_or_default());
                return Ok(());
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    let boot = host::bootstrap::Bootstrap::load(&home).unwrap_or_else(|e| {
        eprintln!("agent-chat-host: {e}");
        std::process::exit(2)
    });
    if let Some(f) = &boot.file {
        eprintln!("bootstrap: {} (port {}, data {}, {}, Datalake Service {})", f.display(), boot.port, boot.data.display(), if boot.reachable { "reachable from other machines" } else { "this machine only" }, boot.datalake.as_deref().unwrap_or("none"));
    }
    let hosts_env = std::env::var("PIONEER_CHAT_ALLOWED_HOSTS").ok();
    let allowed_hosts = boot.allowed_hosts_with(hosts_env.as_deref()).unwrap_or_else(|e| {
        eprintln!("agent-chat-host: {e}");
        std::process::exit(2)
    });
    if !allowed_hosts.is_empty() {
        eprintln!("allowed hosts: {}", allowed_hosts.join(", "));
    }
    // Development flags (rule 8): `[dev_flags]`, or the instance's own `PIONEER_CHAT_DEV_FLAGS`; all off unless set.
    let (dev_flags, flag_notes) = boot.dev_flags_with(std::env::var("PIONEER_CHAT_DEV_FLAGS").ok().as_deref());
    for n in &flag_notes {
        eprintln!("{n}");
    }
    eprintln!("{}", dev_flags.log_line());
    // The agents' list, loaded once with the changes of their entries whose flags are on (the route,: the one
    // seam, `agents::load`); nothing before this reads it but the flags the build knows.
    if let Err(e) = host::agent::load_list(&dev_flags) {
        eprintln!("agent-chat-host: {e}");
    }
    let spike = match root {
        Some(r) => r,
        None => default_root()?,
    };
    let spike = spike.canonicalize()?;
    let page_dir = page.unwrap_or_else(|| if spike.join("page").is_dir() { spike.join("page") } else { spike.join("chat/dist/public") });
    // The host's own state (recent folders, kept answers, start modes, review snapshots).
    let state_dir = state.unwrap_or_else(|| boot.state_dir());
    std::fs::create_dir_all(&state_dir)?;
    let state_dir = state_dir.canonicalize()?;
    if memory_check {
        let mem = host::memory::Memory::starting(boot.datalake.as_deref());
        match host::sweep::m1::takes(&mem).await {
            Ok(()) => {
                let entries = host::memory::entries_in(&state_dir);
                let labels = host::sweep::spool_labels(&mem, &dev_flags, &entries).await;
                let folders = host::agent::folder::Folders::from_env(&state_dir);
                let g = host::agent::SlotGuard::new_with(Some(host::agent::index::Store::of_instance(&state_dir)));
                let asked = host::sweep::ask_every_agent(&g, &dev_flags, &folders, &state_dir, &entries, &labels);
                for f in &asked.faulty {
                    eprintln!("memory-check: left out {f}");
                }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                let c = host::sweep::caught_up_of(host::rfc3339(now), host::sweep::m1::behind(&mem, &asked.conversations).await);
                print!("{}", host::memory::caught_up_lines_of(&c, &host::memory::store_name(mem.store.as_deref()), host::sweep::CHECK_WHAT));
                std::process::exit(if c.error.is_none() && c.behind.is_empty() && asked.faulty.is_empty() { 0 } else { 1 });
            }
            Err(why) => {
                eprintln!("memory-check: could not run: {why}");
                std::process::exit(1);
            }
        }
    }
    let recent_file = state_dir.join("recent-folders.json");
    let kept: Vec<PathBuf> = std::fs::read_to_string(&recent_file)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut recent: Vec<PathBuf> = Vec::new();
    for f in folders.iter().chain(kept.iter()) {
        if let Ok(f) = f.canonicalize() {
            if f.is_dir() && !recent.contains(&f) {
                recent.push(f);
            }
        }
    }
    if !memory {
        eprintln!("memory: off (--no-memory): no chat is captured");
    }
    let mut memory_store = host::memory::Memory::starting(boot.datalake.as_deref());
    // `memory-structured-roles`: non-human inputs emit (mail, mail) / (system, task_notification | system_notice) with merge=false.
    memory_store.structured_roles = dev_flags.on(wire::devflags::MEMORY_STRUCTURED_ROLES);
    if memory {
        match memory_store.why_not() {
            Some(why) => eprintln!("memory: not capturing: {why}"),
            None => eprintln!("memory: capturing to {} through {}", host::memory::store_name(memory_store.store.as_deref()), memory_store.client().map(|p| p.display().to_string()).unwrap_or_default()),
        }
    }
    // The agents that run from a checkout (their entries' `checkout`: our harness's) only with the development flag;
    // its checkout only then.
    let checkout = if dev { checkout.unwrap_or_default() } else { PathBuf::new() };
    if let Some(line) = host::agent::checkout_line(dev, &checkout) {
        eprintln!("{line}");
    }
    let labs_dir = boot.labs_dir_with(std::env::var("PIONEER_CHAT_LABS_DIR").ok().as_deref(), &home);
    if let Some(dir) = &labs_dir {
        eprintln!("labs: {} (/lab/<name>/)", dir.display());
    }
    let native_ws_token = boot.native_ws_token_with(std::env::var("PIONEER_CHAT_NATIVE_WS_TOKEN").ok().as_deref());
    if native_ws_token {
        eprintln!("native ws token: enabled (<state>/ws-key)");
    }
    serve(HostConfig {
        addr: SocketAddr::new(boot.ip(), port.unwrap_or(boot.port)),
        allowed_hosts,
        config_home: home.clone(),
        allowed_hosts_override: hosts_env.is_some(),
        page_dir,
        registry: AgentRegistry::starting(&spike, &state_dir, dev, &dev_flags),
        recent_folders: recent.iter().map(|f| folder(f)).collect(),
        recent_file: Some(recent_file),
        state_dir,
        checkout,
        memory,
        memory_store,
        root: spike.clone(),
        mail: host::mail::MailConfig::from_env(&boot, &home),
        // The services pool: `gateway.service_ports`, or `PIONEER_CHAT_SERVICE_PORTS` for a dev host (a test
        // range of its own); where instances list their catalogs: `<data>/services`, or
        // `PIONEER_CHAT_SERVICE_SHARED` for a dev host (so it stays out of the machine's own list).
        service_pool: std::env::var("PIONEER_CHAT_SERVICE_PORTS").ok().and_then(|v| wire::PortBlock::parse(&v)).unwrap_or(boot.service_ports),
        service_shared: std::env::var_os("PIONEER_CHAT_SERVICE_SHARED").map(PathBuf::from).unwrap_or_else(|| boot.data.join("services")),
        labs_dir,
        native_ws_token,
        stack: boot.stack.clone(),
        dictation: boot.dictation.clone(),
        dev,
        dev_flags,
    })
    .await
}

/// The app's folder when `--root` is not given: the folder above the binary's `bin/` when it holds
/// `page/` (a release, the release archive's `gateway/`); else, for a debug build, the working tree it
/// was built from; else the folder above `bin/` anyway.
fn default_root() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let above = exe.parent().and_then(|b| b.parent()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if above.join("page").is_dir() {
        return Ok(above);
    }
    #[cfg(debug_assertions)]
    return Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
    #[cfg(not(debug_assertions))]
    Ok(above)
}
