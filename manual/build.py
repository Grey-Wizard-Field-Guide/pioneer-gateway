#!/usr/bin/env python3
"""Render the manual as a documentation site: python3 manual/build.py [out-dir]  (default: manual/_site).

Needs pandoc. Each chapter becomes one page with the chapter list on the left and its sections on the right;
README.md becomes the front page. The look (manual/site/) is the Editor's own theme and fonts.
"""
import hashlib
import html
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else HERE / "_site"
VERSION = "0.1.1"

NAMED_KEYS = {
    "Ctrl", "Alt", "Shift", "Super", "Esc", "Enter", "Tab", "Space", "Backspace", "Delete", "Home", "End",
    "↑", "↓", "←", "→", "?", *(f"F{n}" for n in range(1, 13)),
}
MODIFIERS = {"Ctrl", "Alt", "Shift", "Super"}


def is_keys(text: str) -> bool:
    parts = text.split(" ")
    if not parts or any(not p for p in parts):
        return False
    if len(parts) == 1:
        p = parts[0]
        return p in NAMED_KEYS or (len(p) == 1 and p.isupper())
    return parts[0] in MODIFIERS and all(p in NAMED_KEYS or len(p) == 1 for p in parts[1:])


def keys_html(m: re.Match) -> str:
    text = html.unescape(m.group(1))
    if not is_keys(text):
        return m.group(0)
    return '<span class="keys">' + "".join(f"<kbd>{html.escape(p)}</kbd>" for p in text.split(" ")) + "</span>"


HOSTED_IMAGES_BASE = "https://pioneer-engine.com/manual/images/"


def slug_links(md: str) -> str:
    md = md.replace(HOSTED_IMAGES_BASE, "images/")
    md = re.sub(r"\(README\.md([#)])", r"(index.html\1", md)
    md = re.sub(r"\(getting-started\.md([#)])", r"(getting-started.html\1", md)
    return re.sub(r"\((\d\d-[a-z0-9-]+)\.md([#)])", r"(\1.html\2", md)


def pandoc(md: str) -> str:
    return subprocess.run(
        ["pandoc", "-f", "gfm+implicit_figures", "-t", "html5", "--wrap=none"],
        input=md, capture_output=True, text=True, check=True,
    ).stdout


def split_title(md: str):
    m = re.match(r"#\s+(.+)\n", md)
    title = m.group(1).strip() if m else "Pioneer"
    body = md[m.end():] if m else md
    num = re.match(r"(\d+)\.\s+(.*)", title)
    return (num.group(1), num.group(2)) if num else (None, title), body


def polish(body: str) -> tuple[str, list[tuple[str, str]]]:
    body = re.sub(r"<code>([^<]+)</code>", keys_html, body)
    # The first paragraph is the chapter's lede.
    body = re.sub(r"^<p>", '<p class="lede">', body, count=1)
    body = re.sub(r"<table>", '<div class="table"><table>', body)
    body = body.replace("</table>", "</table></div>")
    body = re.sub(r'<img src="([^"]+)"', r'<img loading="lazy" src="\1"', body)
    toc = []

    def anchor(m: re.Match) -> str:
        level, ident, inner = m.group(1), m.group(2), m.group(3)
        if level == "2":
            toc.append((ident, html.unescape(re.sub(r"<[^>]+>", "", inner.replace("</kbd><kbd>", " ")))))
        return (f'<h{level} id="{ident}"><a class="anchor" href="#{ident}" aria-label="Link to this section">#</a>'
                f"{inner}</h{level}>")

    body = re.sub(r'<h([23]) id="([^"]+)">(.*?)</h\1>', anchor, body)
    return body, toc


def chapters():
    out = []
    gs = HERE / "getting-started.md"
    gs_added = False
    for path in sorted(HERE.glob("[0-9][0-9]-*.md")):
        md = path.read_text()
        (num, title), body = split_title(md)
        out.append({
            "path": path,
            "num": num,
            "eyebrow": f"Chapter {num}" if num else "Guide",
            "is_guide": num is None,
            "title": title,
            "href": path.stem + ".html",
            "body_md": body,
        })
        if path.name == "02-install-and-first-run.md" and gs.is_file() and not gs_added:
            gs_md = gs.read_text()
            (_, gs_title), gs_body = split_title(gs_md)
            out.append({
                "path": gs,
                "num": "Start",
                "eyebrow": "Guide",
                "is_guide": True,
                "title": gs_title,
                "href": gs.stem + ".html",
                "body_md": gs_body,
            })
            gs_added = True
    return out


def sidebar(chs, current):
    items = []
    for c in chs:
        on = c is current
        items.append(
            f'<li><a class="ch{" on" if on else ""}" href="{c["href"]}"{" aria-current=\"page\"" if on else ""}>'
            f'<span class="n{" guide" if c.get("is_guide") else ""}">{c["num"]}</span><span>{html.escape(c["title"])}</span></a></li>')
    home = ' on" aria-current="page' if current is None else ""
    return f"""
<aside class="side" id="side">
  <nav aria-label="Chapters">
    <a class="home{home}" href="index.html">Introduction</a>
    <p class="side-label">Chapters</p>
    <ol class="chapters">{''.join(items)}</ol>
  </nav>
  <p class="side-foot">Pioneer {VERSION} · Linux x86_64</p>
</aside>"""


def asset_ver(rel: str) -> str:
    p = HERE / rel
    return hashlib.sha256(p.read_bytes()).hexdigest()[:8] if p.is_file() else VERSION


def page(title, main, side, toc_html="", body_class=""):
    css_v = asset_ver("site/style.css")
    js_v = asset_ver("site/app.js")
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta name="color-scheme" content="dark">
<link rel="icon" type="image/svg+xml" href="site/pioneer-engine-mark-only.svg">
<link rel="stylesheet" href="site/style.css?v={css_v}">
<script src="site/app.js?v={js_v}" defer></script>
</head>
<body class="{body_class}">
<header class="top">
  <button class="menu" id="menu" aria-label="Chapters" aria-controls="side" aria-expanded="false"><span></span></button>
  <a class="brand" href="index.html">{MARK}<span class="word">Pioneer Engine</span><span class="sub">Manual</span></a>
  <span class="ver">{VERSION}</span>
</header>
<div class="shell">
{side}
<main class="main" id="main">{main}</main>
{toc_html}
</div>
<div class="zoom" id="zoom" hidden><p></p></div>
</body>
</html>
"""


MARK = '<img class="mark" src="site/pioneer-engine-mark-only.svg" alt="" aria-hidden="true">'


def chapter_page(chs, i):
    c = chs[i]
    body, toc = polish(pandoc(slug_links(c["body_md"])))
    prev_c, next_c = (chs[i - 1] if i > 0 else None), (chs[i + 1] if i + 1 < len(chs) else None)
    def label(ch):
        return html.escape(ch["title"]) if ch.get("is_guide") else f'{ch["num"]}. {html.escape(ch["title"])}'
    prev_html = (f'<a class="pn prev" href="{prev_c["href"]}"><span class="pn-dir">Previous</span>'
                 f'<span class="pn-t">{label(prev_c)}</span></a>'
                 if prev_c else '<a class="pn prev" href="index.html"><span class="pn-dir">Previous</span>'
                 '<span class="pn-t">Introduction</span></a>')
    next_html = (f'<a class="pn next" href="{next_c["href"]}"><span class="pn-dir">Next</span>'
                 f'<span class="pn-t">{label(next_c)}</span></a>' if next_c else "")
    main = f"""
<article class="doc">
  <p class="eyebrow">{html.escape(c["eyebrow"])}</p>
  <h1>{html.escape(c["title"])}</h1>
  {body}
</article>
<nav class="pager" aria-label="Chapters">{prev_html}{next_html}</nav>"""
    toc_html = ""
    if toc:
        links = "".join(f'<li><a href="#{i}">{html.escape(t)}</a></li>' for i, t in toc)
        toc_html = f'<aside class="toc" aria-label="On this page"><p class="toc-label">On this page</p><ol>{links}</ol></aside>'
    return page(f"{c['title']} · Pioneer manual", main, sidebar(chs, c), toc_html)


def index_page(chs):
    md = (HERE / "README.md").read_text()
    md = re.sub(r"<!--\s*github-only-start\s*-->.*?<!--\s*github-only-end\s*-->\s*", "", md, flags=re.S)
    (_, title), body = split_title(md)
    intro_md, _, contents_md = body.partition("## Contents")
    blurbs = {}
    for m in re.finditer(r"^(?:\d+\.|-)\s+\[([^\]]+)\]\(((?:\d\d-|getting-started)[^)]*)\.md\):\s*((?:.|\n(?!(?:\d+\.|-)\s+\[))*)", contents_md, re.M):
        d = " ".join(m.group(3).split())
        blurbs[m.group(2) + ".html"] = d[:1].upper() + d[1:]
    intro, _ = polish(pandoc(slug_links(intro_md)))
    intro = intro.replace('<p class="lede">', "<p>", 1)
    first, _, rest = intro.partition("</p>")
    # Two sentences above the screenshot; the rest of the opening paragraph below it.
    sentences = re.split(r"(?<=[.!?])\s+(?=[A-Z])", first.removeprefix("<p>"))
    first = "<p>" + " ".join(sentences[:2])
    rest = "<p>" + " ".join(sentences[2:]) + "</p>" + rest if sentences[2:] else rest
    cards = "".join(
        f'<a class="card" href="{c["href"]}"><span class="card-n{" guide" if c.get("is_guide") else ""}">{c["num"]}</span>'
        f'<span class="card-t">{html.escape(c["title"])}</span>'
        f'<span class="card-d">{polish(pandoc(blurbs.get(c["href"], "")))[0].removeprefix("<p class=\"lede\">").removesuffix("</p>").strip()}</span></a>'
        for c in chs)
    main = f"""
<section class="hero">
  <p class="eyebrow">Pioneer {VERSION} · Manual</p>
  <h1>{html.escape(title)}</h1>
  <div class="hero-text">{first}</p></div>
  <div class="hero-actions">
    <a class="btn primary" href="{chs[1]["href"] if len(chs) > 1 else chs[0]["href"]}">Install Pioneer</a>
    <a class="btn" href="{next((c["href"] for c in chs if c["href"] == "getting-started.html"), chs[0]["href"])}">Getting started</a>
  </div>
</section>
<figure class="hero-shot"><img src="images/04-split.png" alt="The Editor: the list of chats on the left, a chat with Claude Code in the middle, the Code pane on the right"></figure>
<section class="doc intro-rest">{rest}</section>
<section class="contents">
  <h2 id="contents">Contents</h2>
  <div class="cards">{cards}</div>
</section>"""
    return page(f"{title}", main, sidebar(chs, None), "", "home-page")


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    if (HERE / "images").is_dir():
        shutil.copytree(HERE / "images", OUT / "images")
    if not (HERE / "site" / "fonts" / "Inter.ttf").is_file():
        print("warning: manual/site/fonts/Inter.ttf is missing; built pages will fall back from Inter", file=sys.stderr)
    shutil.copytree(HERE / "site", OUT / "site")
    chs = chapters()
    (OUT / "index.html").write_text(index_page(chs))
    for i, c in enumerate(chs):
        (OUT / c["href"]).write_text(chapter_page(chs, i))
    print(OUT)


if __name__ == "__main__":
    main()
