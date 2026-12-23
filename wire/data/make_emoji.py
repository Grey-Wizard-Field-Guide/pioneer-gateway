"""The emoji list the Editor bundles (the session icon's picker, turn 108): from the Unicode
Consortium's `emoji-test.txt`, its fully-qualified emoji only, in its own order and groups.

    python3 wire/data/make_emoji.py <emoji-test.txt> > wire/data/emoji.tsv

Each line: group, the emoji, its name. The "Component" group (skin tones and hair alone) is left out.
The source's version and date go on the first line, as `#` lines.
"""
import sys

GROUPS = {
    "Smileys & Emotion": "Smileys", "People & Body": "People", "Animals & Nature": "Animals",
    "Food & Drink": "Food", "Travel & Places": "Travel", "Activities": "Activities",
    "Objects": "Objects", "Symbols": "Symbols", "Flags": "Flags",
}

group = None
out = []
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.rstrip("\n")
    if line.startswith("# Version:") or line.startswith("# Date:"):
        out.append(line)
    elif line.startswith("# group:"):
        group = GROUPS.get(line.split(":", 1)[1].strip())
    elif group and "; fully-qualified" in line and "#" in line:
        _, rest = line.split("#", 1)
        parts = rest.strip().split(" ", 2)
        # "<emoji> E<version> <name>"
        out.append(f"{group}\t{parts[0]}\t{parts[2]}")
print("\n".join(out))
