//! The edge's check in the full tests (step 2 of "Agent readers: the existing slots made general", Plugin principles
//! 2): no agent crate depends on another crate of ours but `agent-slots` (never another agent's, `host` or `wire`), read
//! from `cargo metadata` by `checks/agent_crates.py`, the one place the rule is written. `cargo test` fails with its
//! report when it does.

#[test]
fn no_agent_crate_depends_on_another_or_on_wire() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../checks/agent_crates.py");
    if !script.is_file() {
        // Public exports omit the repo-internal `checks/` directory; skip cleanly there.
        return;
    }
    let out = std::process::Command::new("python3").arg(&script).output().expect("python3 runs checks/agent_crates.py");
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "checks/agent_crates.py:\n{report}{}", String::from_utf8_lossy(&out.stderr));
    assert!(report.lines().filter(|l| l.starts_with("PASS")).count() >= 3, "no agent crate was checked:\n{report}");
}
