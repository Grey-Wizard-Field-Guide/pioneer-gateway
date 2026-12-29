#!/usr/bin/env python3
"""Collect third-party licences, NOTICE, and page-asset attributions for the Editor release archive.

Bundles Rust crate licence texts, ONNX Runtime licence, and Editor page asset attributions
(fonts, icons, Unicode 17.0 emoji table, Tailwind CSS, theme palettes) into `licences/`,
`THIRD-PARTY-RUST.md`, `THIRD-PARTY-PAGE.md`, `LICENSE`, and `NOTICE`. Fails closed if any
required licence text is missing.

Usage:
    deploy/collect-licences.py --repo <pioneer-chat> --target <rust-triple> --out <gateway-dir>
        [--licence-texts <dir>]
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

LICENCE_FILE_RE = re.compile(
    r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE|COPYRIGHT|AUTHORS)([-._].*)?$", re.I
)


def repo_key(url: str) -> str:
    m = re.match(r"(?:https?://|git\+https?://)?(?:www\.)?([^/]+)/([^/]+)/([^/#?]+)", url or "")
    return "__".join([m[1], m[2], m[3].removesuffix(".git")]) if m else "-"


def copy_licence_files(src_dir: Path, dest: Path) -> list[str]:
    found: list[str] = []
    if not src_dir.is_dir():
        return found
    for f in sorted(src_dir.iterdir()):
        if f.is_file() and LICENCE_FILE_RE.match(f.name):
            dest.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, dest / f.name)
            found.append(f.name)
    return found


def cargo_linked_crates(repo: Path, target: str) -> dict[tuple[str, str], dict]:
    out: dict[tuple[str, str], dict] = {}
    roots = (
        (repo, target, "host"),
        (repo, "wasm32-unknown-unknown", "chat"),
        (repo / "crates" / "pioneer-hub-ui", "wasm32-unknown-unknown", "pioneer-hub-ui"),
    )
    for workdir, triple, root in roots:
        raw = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", triple],
            cwd=workdir,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        meta = json.loads(raw)
        pk = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        start = next(i for i, p in pk.items() if p["name"] == root and p["source"] is None)
        seen, todo = set(), [start]
        while todo:
            i = todo.pop()
            if i in seen:
                continue
            seen.add(i)
            for d in nodes[i]["deps"]:
                if any(k["kind"] is None for k in d["dep_kinds"]):
                    todo.append(d["pkg"])
        for i in seen:
            p = pk[i]
            if p["source"] is None:
                continue
            key = (p["name"], p["version"])
            out.setdefault(
                key,
                {
                    "name": p["name"],
                    "version": p["version"],
                    "licence": p.get("license")
                    or ("see " + p["license_file"] if p.get("license_file") else "not declared"),
                    "source": p.get("repository") or "",
                    "dir": Path(p["manifest_path"]).parent,
                },
            )
    return out


def resolve_licence_texts_dir(repo: Path, explicit: Path | None) -> Path | None:
    if explicit is not None:
        if not explicit.is_dir():
            raise FileNotFoundError(f"missing --licence-texts directory: {explicit}")
        return explicit
    repo_abs = repo.resolve()
    for candidate in (
        repo_abs.parent / "installer" / "tools" / "licence-texts",
        repo_abs.parent / "pioneer-install" / "tools" / "licence-texts",
        repo_abs.parent.parent / "pioneer-install" / "tools" / "licence-texts",
    ):
        if candidate.is_dir():
            return candidate
    return None


def collect(repo: Path, target: str, out_dir: Path, licence_texts_dir: Path | None = None) -> dict:
    resolved_lt = resolve_licence_texts_dir(repo, licence_texts_dir)

    out_dir.mkdir(parents=True, exist_ok=True)
    lic_dir = out_dir / "licences"
    if lic_dir.exists():
        shutil.rmtree(lic_dir)
    lic_dir.mkdir(parents=True)

    # 1. Root Apache-2.0 LICENSE, page assets inventory, and non-crate licences (ONNX Runtime, Unicode, Tailwind, themes).
    root_license = repo / "LICENSE"
    if not root_license.is_file():
        raise FileNotFoundError(f"missing root LICENSE at {root_license}")
    shutil.copyfile(root_license, out_dir / "LICENSE")

    page_assets_md = repo / "third-party" / "PAGE-ASSETS.md"
    if not page_assets_md.is_file():
        raise FileNotFoundError(f"missing third-party/PAGE-ASSETS.md at {page_assets_md}")
    shutil.copyfile(page_assets_md, out_dir / "THIRD-PARTY-PAGE.md")

    tp_lic = repo / "third-party" / "licences"
    if not tp_lic.is_dir():
        raise FileNotFoundError(f"missing third-party/licences directory at {tp_lic}")
    asset_dirs = 0
    for sub in sorted(tp_lic.iterdir()):
        if sub.is_dir():
            files = [f for f in sorted(sub.iterdir()) if f.is_file()]
            if not files:
                raise FileNotFoundError(f"empty third-party licence directory: {sub}")
            dest = lic_dir / sub.name
            dest.mkdir(parents=True, exist_ok=True)
            for f in files:
                shutil.copyfile(f, dest / f.name)
            asset_dirs += 1
    if asset_dirs == 0:
        raise FileNotFoundError(f"no third-party licence directories found under {tp_lic}")

    # 2. Linked Rust crates (host target + wasm32 page).
    crates = cargo_linked_crates(repo, target)
    notices: list[tuple[dict, Path]] = []
    mpl: list[dict] = []
    missing_crates: list[str] = []
    with_files = 0
    for (name, ver), info in sorted(crates.items()):
        dest = lic_dir / f"{name}-{ver}"
        found = copy_licence_files(info["dir"], dest)
        if not found and resolved_lt is not None:
            rk = repo_key(info["source"])
            for candidate in (resolved_lt / rk, resolved_lt / rk.lower()):
                if candidate.is_dir():
                    found = copy_licence_files(candidate, dest)
                    if found:
                        break
        info["files"] = found
        if found:
            with_files += 1
        else:
            missing_crates.append(f"{name} {ver} ({info['source'] or 'no repository'})")
        for fname in found:
            if fname.upper().startswith("NOTICE"):
                notices.append((info, dest / fname))
        if "MPL-2.0" in info["licence"]:
            mpl.append(info)

    if missing_crates:
        sample = ", ".join(missing_crates[:10])
        more = f" (+{len(missing_crates) - 10} more)" if len(missing_crates) > 10 else ""
        raise RuntimeError(
            f"missing licence file(s) for {len(missing_crates)} linked crate(s): {sample}{more}; "
            "pass --licence-texts <dir> or add the missing texts"
        )

    # 3. THIRD-PARTY-RUST.md
    rows = [
        "# Third-party Rust crates in the Gateway Service and the Editor page\n",
        "Every crate linked into `bin/agent-chat-host` (for this machine type), the page (`page/`, WebAssembly), and the embedded Pioneer Hub UI (`hub-ui/`, WebAssembly),",
        "by name, version and the licence it declares. Each crate's licence text is in `licences/<crate>-<version>/`.",
        "Non-crate page assets and ONNX Runtime 1.28.0 (MIT, Microsoft) are listed in `THIRD-PARTY-PAGE.md`",
        "with their licence texts under `licences/`.\n",
        "| Crate | Version | Licence | Licence file |",
        "|--|--|--|--|",
    ]
    for (name, ver), info in sorted(crates.items()):
        rows.append(f"| {name} | {ver} | {info['licence']} | {'yes' if info['files'] else 'see repository'} |")
    (out_dir / "THIRD-PARTY-RUST.md").write_text("\n".join(rows) + "\n", encoding="utf-8")

    # 4. NOTICE (Pioneer Engine Apache-2.0 + upstream NOTICE files + MPL-2.0 source pointers).
    notice_lines = [
        "Pioneer Engine: Editor & Gateway Service",
        "Copyright 2026 the Pioneer Engine authors.",
        "Licensed under the Apache License, Version 2.0 (see LICENSE).",
        "",
        "This distribution includes third-party software listed in THIRD-PARTY-RUST.md and THIRD-PARTY-PAGE.md,",
        "with licence texts carried under licences/.",
        "",
    ]
    for info, npath in notices:
        notice_lines += [
            "-" * 78,
            f"{info['name']} {info['version']} — its NOTICE file:",
            "",
            npath.read_text(encoding="utf-8", errors="replace").rstrip(),
            "",
        ]
    if mpl:
        notice_lines += [
            "-" * 78,
            "Parts under the Mozilla Public License 2.0, shipped unchanged. Their source is available at:",
            "",
        ]
        for info in mpl:
            src = info["source"] or f"https://crates.io/crates/{info['name']}"
            notice_lines.append(f"  {info['name']} {info['version']}: {src}")
        notice_lines.append("")
    (out_dir / "NOTICE").write_text("\n".join(notice_lines) + "\n", encoding="utf-8")

    return {
        "crates": len(crates),
        "crates_with_files": with_files,
        "asset_dirs": asset_dirs,
        "notices": len(notices),
        "mpl": len(mpl),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--target", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--licence-texts", default="")
    args = ap.parse_args()
    lt = Path(args.licence_texts) if args.licence_texts else None
    try:
        stats = collect(Path(args.repo), args.target, Path(args.out), lt)
    except (FileNotFoundError, RuntimeError) as exc:
        print(f"collect-licences: STOP: {exc}", file=sys.stderr)
        return 2
    print(
        f"collect-licences: {stats['crates']} crates ({stats['crates_with_files']} with files), "
        f"{stats['asset_dirs']} page/runtime licence dirs, {stats['notices']} NOTICEs, {stats['mpl']} MPL-2.0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
