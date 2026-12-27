//! The folder list: the folders the host knows, each with its shown name and its place on the Folders
//! list. Kept in one JSON file (`state/folders.json`), read at start, written on every change.
//! Each folder's own settings (kept answers, start modes, check-in, folding) are the Gateway
//! Service's settings, `folders.<path>` (settings.rs); this file holds none.

use std::path::PathBuf;

use wire::{Folder, FolderSettings, Folders};

pub struct FolderStore {
    file: PathBuf,
    folders: Vec<FolderSettings>,
}

impl FolderStore {
    pub fn load(file: PathBuf) -> Self {
        let folders: Vec<FolderSettings> = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Folders>(&t).ok())
            .map(|f| f.folders.iter().map(crate::settings::bare).collect())
            .unwrap_or_default();
        Self { file, folders }
    }

    fn save(&self) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let all = Folders { folders: self.folders.clone(), machine_rules: vec![] };
        let _ = std::fs::write(&self.file, serde_json::to_string_pretty(&all).unwrap_or_default());
    }

    /// The list, with no folder's own settings (the caller lays them on from the settings).
    pub fn snapshot(&self) -> Folders {
        Folders { folders: self.folders.clone(), machine_rules: vec![] }
    }

    /// Folder paths explicitly listed on the Folders list (`listed == Some(true)`).
    pub fn listed_paths(&self) -> Vec<String> {
        self.folders
            .iter()
            .filter(|f| f.listed == Some(true) && !f.path.is_empty())
            .map(|f| f.path.clone())
            .collect()
    }

    fn entry(&mut self, folder: &Folder) -> &mut FolderSettings {
        if let Some(i) = self.folders.iter().position(|f| f.path == folder.path) {
            return &mut self.folders[i];
        }
        self.folders.push(FolderSettings { path: folder.path.clone(), display: folder.display.clone(), ..Default::default() });
        self.folders.last_mut().expect("just pushed")
    }

    /// Make sure a folder has an entry (so its view lists it even with nothing kept yet).
    pub fn touch(&mut self, folder: &Folder) {
        let before = self.folders.len();
        self.entry(folder);
        if self.folders.len() != before {
            self.save();
        }
    }

    /// Add a folder to the Folders list, or take it off (its conversations are untouched).
    /// Added, it comes in clean: what was found in it before now counts as archived in
    /// Everything's view. Taken off, it forgets when it was added.
    pub fn set_listed(&mut self, folder: &Folder, listed: bool) {
        let f = self.entry(folder);
        if listed && f.listed != Some(true) {
            f.listed_since = Some(crate::now_rfc3339());
        }
        if !listed {
            f.listed_since = None;
        }
        f.listed = Some(listed);
        self.save();
    }
}
