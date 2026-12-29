use super::*;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    project_id: String,
    #[serde(default)]
    key: String,
    goals: BTreeMap<String, String>,
}

pub(in crate::http) struct ProjectAccess {
    pub(in crate::http) hash: [u8; 32],
    pub goals: BTreeMap<String, String>,
}
impl HubState {
    pub fn enable_ranking(&mut self, path: Option<PathBuf>) -> Result<(), ServerError> {
        let bad = || ServerError::Projection("Invalid private ranking configuration".into());
        let mut config = Config::new();
        if let Some(path) = path {
            let settings: Vec<Settings> = private_file(&path)?;
            let mut used = BTreeSet::new();
            for s in settings {
                if !line(&s.project_id)
                    || (!s.key.is_empty() && (s.key.len() < 32
                    || !s.key.bytes().all(|b| b.is_ascii_graphic())
                    || self
                        .creation_key
                        .as_ref()
                        .is_some_and(|k| k.as_str() == s.key)
                    || !used.insert(hash(&s.key))))
                    || config.contains_key(&s.project_id)
                    || s.goals.iter().any(|(k, v)| !line(k) || !line(v))
                {
                    return Err(bad());
                }
                config.insert(
                    s.project_id,
                    ProjectAccess {
                        hash: Sha256::digest(s.key.as_bytes()).into(),
                        goals: s.goals,
                    },
                );
            }
        }
        let (ds, _) = self.snapshot()?;
        if config.keys().any(|id| {
            !ds.projects
                .iter()
                .any(|project| project.id.as_str() == id && project.archived_at.is_none())
        }) {
            return Err(bad());
        }
        for entry in self.projects.read().map_err(|_| bad())?.values() {
            let _lock = entry.write_lock.lock().map_err(|_| bad())?;
            let mut h = entry.inner.write().map_err(|_| bad())?;
            if let Err(e) = h.load_priorities() {
                tracing::error!(%e, "Project ranking unavailable until restart");
            }
        }
        self.ranking = Some(Arc::new(config));
        Ok(())
    }
}

pub fn one<'a>(h: &'a HeaderMap, k: &str) -> Option<&'a str> {
    let mut v = h.get_all(k).iter();
    let first = v.next()?.to_str().ok()?;
    v.next().is_none().then_some(first)
}
pub fn allowed(
    state: &HubState,
    project: &str,
    peer: Option<&ConnectInfo<SocketAddr>>,
    h: &HeaderMap,
) -> bool {
    let Some(c) = state.ranking.as_ref().and_then(|m| m.get(project)) else {
        return false;
    };
    !c.goals.is_empty() && browser(&c.hash, peer, h)
}
pub(in crate::http) fn browser(
    hash: &[u8; 32],
    peer: Option<&ConnectInfo<SocketAddr>>,
    h: &HeaderMap,
) -> bool {
    if !local_request(peer,h,false) { return false; }
    // Older clients may still present credentials. Reject invalid or duplicate credentials.
    if !h.contains_key("authorization") {return true;}
    one(h,"authorization").and_then(|s|s.strip_prefix("Bearer "))
        .is_some_and(|k|k.len()>=32 && bool::from(hash.ct_eq(Sha256::digest(k.as_bytes()).as_slice())))
}

pub(in crate::http) fn local_request(peer: Option<&ConnectInfo<SocketAddr>>,h:&HeaderMap,cli:bool)->bool{
    let Some(host) = one(h, "host") else {
        return false;
    };
    let originless_cli = cli && !h.contains_key("origin") && !h.contains_key("referer")
        && !h.keys().any(|n|n.as_str().starts_with("sec-fetch-"));
    // The outer origin guard already checks the listener port and loopback aliases.
    peer.is_some_and(|p| p.0.ip().is_loopback())
        && h.get_all("authorization").iter().count() <= 1
        && (originless_cli || (one(h, "origin") == Some(format!("http://{host}").as_str())
        && one(h, "sec-fetch-site") == Some("same-origin")
        && matches!(one(h, "sec-fetch-mode"), Some("cors" | "same-origin"))
        && one(h, "sec-fetch-dest") == Some("empty")))
        && !h.keys().any(|name| {
            let n = name.as_str();
            n.contains("forward")
                || n.contains("proxy")
                || n.starts_with("x-original-")
                || matches!(
                    n,
                    "via" | "x-real-ip" | "true-client-ip" | "cf-connecting-ip"
                )
                || (n.starts_with("sec-fetch-") && one(h, n).is_none())
        })

}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn private_config_and_socket_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        crate::seed::seed_pioneer_0_1_0(d).unwrap();
        let (mut state, _) = HubState::open(d, LiveProbeConfig::default()).unwrap();
        let file = d.join("fixture");
        let key = "fixture-only-not-a-real-credential-99";
        let save = |k: &str| {
            fs::write(
                &file,
                serde_json::to_vec(&json!([{"project_id":"pioneer","key":k,"goals":{"g":"Goal"}}]))
                    .unwrap(),
            )
            .unwrap()
        };
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        mode(d, 0o700);
        save(key);
        mode(&file, 0o644);
        let try_key = |s: &mut HubState| s.enable_ranking(Some(file.clone()));
        assert!(try_key(&mut state).is_err());
        mode(&file, 0o600);
        mode(d, 0o755);
        assert!(try_key(&mut state).is_err());
        mode(d, 0o700);
        symlink(&file, d.join("link")).unwrap();
        assert!(state.enable_ranking(Some(d.join("link"))).is_err());
        state.enable_project_creation(key.into()).unwrap();
        assert!(try_key(&mut state).is_err());
        save("short");
        assert!(try_key(&mut state).is_err());
        let other = "different-inert-fixture-only-credential";
        save(other);
        try_key(&mut state).unwrap();
        let request = Request::builder()
            .header("host", "localhost:8495")
            .header("origin", "http://localhost:8495")
            .header("authorization", format!("Bearer {other}"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty")
            .body(())
            .unwrap();
        let check = |ip: &str| {
            allowed(
                &state,
                "pioneer",
                Some(&ConnectInfo(ip.parse().unwrap())),
                request.headers(),
            )
        };
        assert!(check("127.0.0.1:5656"));
        assert!(!check("192.0.2.5:5656"));
        assert!(!allowed(&state, "pioneer", None, request.headers()));
    }
}

pub(in crate::http) fn private_file<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<T, ServerError> {
    let bad = || ServerError::Projection("Invalid private Hub configuration".into());
    let uid = rustix::process::geteuid().as_raw();
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(bad());
    }
    let parent = path.parent().ok_or_else(bad)?.symlink_metadata()?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path)?;
    let m = file.metadata()?;
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o7777 != 0o700
        || m.len() > 65536
        || !m.is_file()
        || m.nlink() != 1
        || m.uid() != uid
        || m.mode() & 0o7777 != 0o600
    {
        return Err(bad());
    }
    serde_json::from_reader(file.take(65536)).map_err(|_| bad())
}

#[test]
fn local_browser_requires_exact_fetch_context(){
    let peer = ConnectInfo("127.0.0.1:54321".parse().unwrap());
    let mut h = HeaderMap::new();
    for (k,v) in [("host","localhost:8450"),("origin","http://localhost:8450"),("sec-fetch-site","same-origin"),("sec-fetch-mode","cors"),("sec-fetch-dest","empty")] {
        h.insert(k,v.parse().unwrap());
    }
    assert!(local_request(Some(&peer),&h,false));
    for k in h.keys(){
        let mut bad=h.clone();
        bad.append(k.clone(),h[k].clone());
        assert!(!local_request(Some(&peer),&bad,false));
        bad.remove(k);
        assert!(!local_request(Some(&peer),&bad,false));
    }
    h.insert("sec-fetch-site","cross-site".parse().unwrap());
    assert!(!local_request(Some(&peer),&h,false));
}
