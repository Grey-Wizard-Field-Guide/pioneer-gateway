//! Code's file tree: the lines that show which folder each file sits in, and an icon per folder and file
//! type. Pure, so it is tested natively; the tree draws what these say.
//!
//! File heat is not part of this: it will sit behind a row (the row is `relative`, its guides,
//! icon and name are above it), so these lines and icons stay as they are when heat is on.

/// One column of a row's guides, left to right: one per folder it sits in, then its own joint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Guide {
    /// A folder above it that has more below: a line straight down (│).
    Pass,
    /// A folder above it that was its folder's last: nothing.
    Blank,
    /// This row, with more in its folder after it (├).
    Tee,
    /// This row, its folder's last (└).
    Elbow,
}

impl Guide {
    pub fn css(self) -> &'static str {
        match self {
            Guide::Pass => "pass",
            Guide::Blank => "blank",
            Guide::Tee => "tee",
            Guide::Elbow => "elbow",
        }
    }
}

/// Each row's guides, from the rows' depths in reading order (each folder's rows right under it, as the
/// tree lists them): a row at depth `d` gets `d + 1` columns.
pub fn guides(depths: &[usize]) -> Vec<Vec<Guide>> {
    let n = depths.len();
    // Whether each row is its folder's last: no later row at its depth before one shallower.
    let mut last = vec![true; n];
    let mut below: Vec<bool> = Vec::new();
    for i in (0..n).rev() {
        let d = depths[i];
        if below.len() <= d {
            below.resize(d + 1, false);
        }
        last[i] = !below[d];
        below[d] = true;
        below.truncate(d + 1);
    }
    // Each column above a row: whether the folder at that depth it sits in was its own folder's last.
    let mut open_last: Vec<bool> = Vec::new();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let d = depths[i];
        open_last.truncate(d);
        let mut g: Vec<Guide> = (0..d).map(|k| if open_last.get(k).copied().unwrap_or(true) { Guide::Blank } else { Guide::Pass }).collect();
        g.push(if last[i] { Guide::Elbow } else { Guide::Tee });
        out.push(g);
        open_last.resize(d, true);
        open_last.push(last[i]);
    }
    out
}

/// A file's icon: a short label on its type's colour (`kind` names it for the checks), or `None` for a
/// file of no known type (a plain page icon).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileIcon {
    pub kind: &'static str,
    pub label: &'static str,
    /// The badge's colour, a theme class.
    pub tone: &'static str,
}

const fn icon(kind: &'static str, label: &'static str, tone: &'static str) -> FileIcon {
    FileIcon { kind, label, tone }
}

/// The icon for a file name (its type by its extension, or its whole name for a few).
pub fn file_icon(name: &str) -> Option<FileIcon> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "uv.lock" | "poetry.lock" | "flake.lock" => {
            return Some(icon("lock", "LK", "bg-faint"));
        }
        "dockerfile" | "containerfile" => return Some(icon("docker", "DK", "bg-cyan")),
        "makefile" | "justfile" => return Some(icon("make", "MK", "bg-faint")),
        ".gitignore" | ".gitattributes" | ".gitmodules" => return Some(icon("git", "GIT", "bg-orange")),
        "license" | "licence" | "copying" => return Some(icon("text", "TXT", "bg-faint")),
        _ => {}
    }
    let ext = lower.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "rs" => icon("rust", "RS", "bg-orange"),
        "py" | "pyi" => icon("python", "PY", "bg-yellow"),
        "md" | "markdown" | "mdx" => icon("markdown", "M↓", "bg-blue"),
        "html" | "htm" => icon("html", "<>", "bg-red"),
        "css" | "scss" | "sass" | "less" => icon("css", "CSS", "bg-cyan"),
        "js" | "mjs" | "cjs" | "jsx" => icon("javascript", "JS", "bg-yellow"),
        "ts" | "tsx" | "mts" | "cts" => icon("typescript", "TS", "bg-blue"),
        "svelte" => icon("svelte", "SV", "bg-orange"),
        "json" | "jsonl" | "json5" => icon("json", "{}", "bg-yellow"),
        "toml" => icon("toml", "TM", "bg-green"),
        "yaml" | "yml" => icon("yaml", "YML", "bg-green"),
        "ini" | "cfg" | "conf" | "env" => icon("config", "CFG", "bg-green"),
        "lock" => icon("lock", "LK", "bg-faint"),
        "sh" | "bash" | "zsh" | "fish" => icon("shell", "SH", "bg-green"),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "avif" => icon("image", "IMG", "bg-purple"),
        "svg" => icon("svg", "SVG", "bg-purple"),
        "pdf" => icon("pdf", "PDF", "bg-red"),
        "txt" | "log" => icon("text", "TXT", "bg-faint"),
        "csv" | "tsv" => icon("csv", "CSV", "bg-green"),
        "sql" => icon("sql", "SQL", "bg-yellow"),
        "xml" => icon("xml", "<>", "bg-orange"),
        "c" | "h" => icon("c", "C", "bg-blue"),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => icon("cpp", "C++", "bg-blue"),
        "go" => icon("go", "GO", "bg-cyan"),
        "java" | "kt" | "kts" => icon("jvm", "JV", "bg-orange"),
        "rb" => icon("ruby", "RB", "bg-red"),
        "lua" => icon("lua", "LUA", "bg-blue"),
        "ron" => icon("ron", "RON", "bg-orange"),
        "wgsl" | "glsl" | "hlsl" | "frag" | "vert" => icon("shader", "GL", "bg-purple"),
        "wasm" => icon("wasm", "WA", "bg-purple"),
        "ipynb" => icon("notebook", "NB", "bg-orange"),
        "glb" | "gltf" | "obj" | "fbx" | "stl" => icon("model", "3D", "bg-purple"),
        "wav" | "mp3" | "ogg" | "flac" | "mp4" | "webm" | "mov" | "mkv" => icon("media", "AV", "bg-purple"),
        "ttf" | "otf" | "woff" | "woff2" => icon("font", "FNT", "bg-faint"),
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "zst" => icon("archive", "ZIP", "bg-faint"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::Guide::{Blank as B, Elbow as L, Pass as P, Tee as T};
    use super::*;

    #[test]
    fn each_row_is_joined_to_its_folder_and_the_folders_above_run_down_while_they_have_more() {
        // docs/            (has more after: skills, Cargo.toml)
        //   build_site.py
        //   site/
        //     assets/
        //     index.html   (site's last)
        //   tools/         (docs's last)
        // skills/
        // Cargo.toml       (the top's last)
        let d = [0, 1, 1, 2, 2, 1, 0, 0];
        assert_eq!(
            guides(&d),
            vec![
                vec![T],
                vec![P, T],
                vec![P, T],
                vec![P, P, T],
                vec![P, P, L],
                vec![P, L],
                vec![T],
                vec![L],
            ]
        );
        // Under a folder that was its folder's last, nothing runs down.
        assert_eq!(guides(&[0, 1, 2, 1]), vec![vec![L], vec![B, T], vec![B, P, L], vec![B, L]]);
        assert_eq!(guides(&[0]), vec![vec![L]]);
        assert!(guides(&[]).is_empty());
    }

    #[test]
    fn each_file_type_has_its_icon_and_an_unknown_one_none() {
        let k = |n: &str| file_icon(n).map(|i| (i.kind, i.label));
        assert_eq!(k("main.rs"), Some(("rust", "RS")));
        assert_eq!(k("build_site.py"), Some(("python", "PY")));
        assert_eq!(k("README.md"), Some(("markdown", "M↓")));
        assert_eq!(k("index.HTML"), Some(("html", "<>")));
        assert_eq!(k("Cargo.toml"), Some(("toml", "TM")));
        assert_eq!(k("Cargo.lock"), Some(("lock", "LK")));
        assert_eq!(k("uv.lock"), Some(("lock", "LK")));
        assert_eq!(k("package-lock.json"), Some(("lock", "LK")));
        assert_eq!(k("deck-pilot-01.png"), Some(("image", "IMG")));
        assert_eq!(k(".gitignore"), Some(("git", "GIT")));
        assert_eq!(k("Makefile"), Some(("make", "MK")));
        assert_eq!(k("notes"), None);
        assert_eq!(k("thing.unknownext"), None);
    }
}
