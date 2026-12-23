//! One-time load seam for Pioneer's agent list: combines built-in Pure TOML manifests (`crate::AGENTS`)
//! with any user drop-in manifests in `~/.pioneer/agents/*.toml` (or `$PIONEER_AGENTS_DIR`) and applies
//! declared entry change flags once at Gateway startup.

use std::sync::OnceLock;

use agent_slots::AgentDef;

/// Apply declared change flags onto `list`, returning newly allocated entries only where a flag changed them.
pub fn with_changes(list: &[&'static AgentDef], on: impl Fn(&str) -> bool) -> Vec<&'static AgentDef> {
    list.iter()
        .map(|&d| {
            let declared = d.change_flags();
            let mut picked = d.changes.iter().filter(|c| declared.contains(&c.flag) && on(c.flag)).peekable();
            if picked.peek().is_none() {
                return d;
            }
            let mut changed = *d;
            for c in picked {
                (c.apply)(&mut changed);
            }
            &*Box::leak(Box::new(changed))
        })
        .collect()
}

fn load_with_drop_ins(on: impl Fn(&str) -> bool) -> Vec<&'static AgentDef> {
    let mut all: Vec<&'static AgentDef> = crate::AGENTS.to_vec();
    if let Some(dir) = crate::manifest::user_manifests_dir() {
        let existing: Vec<&str> = all.iter().map(|d| d.id).collect();
        all.extend(crate::manifest::load_drop_in_dir(&dir, &existing));
    }
    with_changes(&all, on)
}

static PICKED: OnceLock<Vec<&'static AgentDef>> = OnceLock::new();

/// Loads the agent list once (built-in Pure TOML manifests + user drop-ins in `~/.pioneer/agents/*.toml`).
pub fn load(on: impl Fn(&str) -> bool) -> Result<(), String> {
    let mut fresh = false;
    PICKED.get_or_init(|| {
        fresh = true;
        load_with_drop_ins(on)
    });
    if fresh { Ok(()) } else { Err("the agent list was read before it was loaded: its entries' changes stay off".into()) }
}

/// The loaded agent list (`LOADED`).
#[derive(Clone, Copy)]
pub struct Loaded;

pub static LOADED: Loaded = Loaded;

impl std::ops::Deref for Loaded {
    type Target = [&'static AgentDef];
    fn deref(&self) -> &Self::Target {
        PICKED.get_or_init(|| load_with_drop_ins(|_| false))
    }
}

impl<'a> IntoIterator for &'a Loaded {
    type Item = &'a &'static AgentDef;
    type IntoIter = std::slice::Iter<'a, &'static AgentDef>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for Loaded {
    type Item = &'static &'static AgentDef;
    type IntoIter = std::slice::Iter<'static, &'static AgentDef>;
    fn into_iter(self) -> Self::IntoIter {
        let all: &'static [&'static AgentDef] = PICKED.get_or_init(|| load_with_drop_ins(|_| false));
        all.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_apply_only_by_their_declared_flags() {
        let off = with_changes(&crate::AGENTS, |_| false);
        assert!(off.iter().zip(crate::AGENTS.iter()).all(|(a, b)| std::ptr::eq(*a, *b)));
        let made_up = with_changes(&crate::AGENTS, |f| f == "no-such-change");
        assert!(made_up.iter().zip(crate::AGENTS.iter()).all(|(a, b)| std::ptr::eq(*a, *b)));
        for d in &crate::AGENTS {
            for c in d.changes {
                let on = with_changes(&crate::AGENTS, |f| f == c.flag);
                for (a, b) in on.iter().zip(crate::AGENTS.iter()) {
                    assert_eq!(std::ptr::eq(*a, *b), !b.changes.iter().any(|x| x.flag == c.flag), "{} under {}", b.id, c.flag);
                    assert_eq!((a.id, a.pin.map(str::as_ptr)), (b.id, b.pin.map(str::as_ptr)));
                }
            }
        }
    }
}
