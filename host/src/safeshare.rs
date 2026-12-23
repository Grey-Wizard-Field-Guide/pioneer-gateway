//! Safe-Share on the Gateway's side (`docs/local docs): what it found on
//! this machine (the username, the home folder, this machine's name, the tailnet's and its machines'
//! names), and the owner's own files it sends to the browser pane of a window that is on, masked with
//! the same function the page uses (`wire::safeshare`).

use std::process::Command;

use wire::safeshare::{Found, Masker};

/// The words found on this machine: asked once at start and again when a window is turned on.
pub fn found_now(homes: &[String]) -> Found {
    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default();
    let mut machines: Vec<String> = vec![];
    let mut add = |m: &str| {
        let m = m.trim().trim_end_matches('.').to_owned();
        if m.len() > 1 && m != "localhost" && !machines.contains(&m) {
            machines.push(m);
        }
    };
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        add(&h);
    } else if let Ok(o) = Command::new("hostname").output() {
        add(&String::from_utf8_lossy(&o.stdout));
    }
    // Tailscale, if it is installed: the tailnet's name and its machines' names.
    if let Some(v) = tailscale_status() {
        for k in ["MagicDNSSuffix"] {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                add(s);
            }
        }
        if let Some(s) = v.pointer("/CurrentTailnet/Name").and_then(|x| x.as_str()) {
            add(s);
        }
        let mut node = |n: &serde_json::Value| {
            for k in ["HostName", "DNSName"] {
                if let Some(s) = n.get(k).and_then(|x| x.as_str()) {
                    add(s);
                }
            }
        };
        if let Some(n) = v.get("Self") {
            node(n);
        }
        if let Some(peers) = v.get("Peer").and_then(|p| p.as_object()) {
            for n in peers.values() {
                node(n);
            }
        }
    }
    Found { user, homes: homes.to_vec(), machines, any_on: false }
}

fn run_command_with_timeout(cmd: &mut Command, timeout: std::time::Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout on a helper thread so large outputs (>64 KiB pipe buffer) never deadlock `try_wait`.
    let stdout_reader = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = stdout_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let st = status?;
    if !st.success() {
        return None;
    }
    Some(out)
}

fn tailscale_status() -> Option<serde_json::Value> {
    // A stuck or sandbox-blocked daemon never holds the Gateway or leaks a zombie: 2 seconds at most.
    let out = run_command_with_timeout(
        Command::new("tailscale").args(["status", "--json"]),
        std::time::Duration::from_secs(2),
    )?;
    serde_json::from_slice(&out).ok()
}

/// An own file as a window that is on is sent it: the text of a text file; the text between the tags of
/// an HTML page (its own addresses and code left alone, so the page still works). `None`: sent as it is
/// (pictures, videos, PDFs: not reached).
pub fn mask_file(m: &Masker, content_type: &str, bytes: &[u8]) -> Option<String> {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    let text = std::str::from_utf8(bytes).ok()?;
    if ct == "text/html" || ct == "application/xhtml+xml" || ct == "image/svg+xml" {
        Some(mask_html(m, text))
    } else if ct.starts_with("text/") || ct == "application/json" {
        Some(m.mask(text).into_owned())
    } else {
        None
    }
}

/// The text between an HTML page's tags masked; tags, `<script>` and `<style>` left as they are.
pub fn mask_html(m: &Masker, html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    let lower = html.to_ascii_lowercase();
    while i < html.len() {
        match html[i..].find('<') {
            None => {
                out.push_str(&m.mask(&html[i..]));
                break;
            }
            Some(j) => {
                out.push_str(&m.mask(&html[i..i + j]));
                let t = i + j;
                let end = html[t..].find('>').map_or(html.len(), |k| t + k + 1);
                out.push_str(&html[t..end]);
                i = end;
                for raw in ["script", "style"] {
                    if lower[t..].starts_with(&format!("<{raw}")) {
                        let close = format!("</{raw}");
                        let stop = lower[i..].find(&close).map_or(html.len(), |k| i + k);
                        out.push_str(&html[i..stop]);
                        i = stop;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::safeshare::{SafeShareSettings, ShareWord};

    #[test]
    fn an_own_page_is_masked_between_its_tags_only() {
        let s = SafeShareSettings { words: vec![ShareWord { word: "Northwind".into(), shows_as: "Acme".into() }], copy_real: false };
        let m = Masker::new(&s, &Found { user: "alex".into(), ..Default::default() }, &[]);
        let page = r#"<html><head><style>.northwind{color:red}</style><script>var k="sk-test-0123456789abcdef";</script></head><body class="northwind"><h1>Northwind for alex</h1><p>mail jordan@example.com</p><a href="/home/alex/x.md">open</a></body></html>"#;
        let got = mask_file(&m, "text/html; charset=utf-8", page.as_bytes()).unwrap();
        assert!(got.contains("<h1>Acme for ‹user›</h1>") && got.contains("<p>mail ‹email›</p>"), "{got}");
        assert!(got.contains(r#".northwind{color:red}"#) && got.contains("sk-test-0123456789abcdef") && got.contains(r#"href="/home/alex/x.md""#), "{got}");
        assert_eq!(mask_file(&m, "text/plain", b"Northwind sk-test-0123456789abcdefABC").unwrap(), "Acme ‹key›");
        assert!(mask_file(&m, "image/png", b"\x89PNG").is_none());
    }

    #[test]
    fn run_command_with_timeout_reaps_killed_child_without_zombie() {
        // Spawn `sleep` directly (no `sh -c` wrapper, zero orphaned grandchild) and verify timeout
        // both kills and reaps the child so no zombie remains attached to this process.
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let before = std::fs::read_dir("/proc")
            .ok()
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
                    .collect::<std::collections::HashSet<u32>>()
            })
            .unwrap_or_default();
        let res = run_command_with_timeout(&mut cmd, std::time::Duration::from_millis(50));
        assert!(res.is_none(), "timed-out sleep must return None");
        // Confirm no direct child of ours named `sleep` remains (not even as a Z zombie).
        let my_pid = std::process::id();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for e in entries.flatten() {
                let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
                if before.contains(&pid) {
                    continue;
                }
                let Ok(status) = std::fs::read_to_string(e.path().join("status")) else { continue };
                let ppid = status.lines().find_map(|l| l.strip_prefix("PPid:\t")?.trim().parse::<u32>().ok());
                let name = status.lines().find_map(|l| l.strip_prefix("Name:\t").map(|s| s.trim()));
                if ppid == Some(my_pid) && name == Some("sleep") {
                    panic!("leaked unreaped sleep child/zombie pid={pid}: {status}");
                }
            }
        }
        // Non-zero exit must also return None; zero exit returns stdout bytes.
        assert!(run_command_with_timeout(&mut Command::new("false"), std::time::Duration::from_secs(2)).is_none());
        let ok = run_command_with_timeout(Command::new("printf").arg("hello-safeshare"), std::time::Duration::from_secs(2));
        assert_eq!(ok.as_deref(), Some(b"hello-safeshare".as_slice()));
    }
}
