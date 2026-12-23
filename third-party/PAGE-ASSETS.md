# Third-party page assets and native runtime libraries in the Editor

This file records the non-crate assets, stylesheets, colour palettes, data tables, and native
runtime libraries bundled with or used to generate the Pioneer Engine Editor page and Gateway Service.
Each item's licence text is included under `licences/<folder>/` in every release archive (and under
`third-party/licences/<folder>/` in the source tree).

| Asset / Runtime | Version | Licence | Source | Where used | Licence file |
|--|--|--|--|--|--|
| ONNX Runtime (static lib via `ort`) | 1.28.0 | MIT | https://github.com/microsoft/onnxruntime | Gateway Service local speech-to-text (`host/src/speech.rs`) | `licences/onnxruntime-1.28.0/LICENSE` |
| Unicode Emoji Data (`emoji-test.txt`) | 17.0 | Unicode-3.0 | https://unicode.org/Public/17.0.0/emoji/emoji-test.txt | Bundled chat icon picker table (`wire/data/emoji.tsv`) | `licences/unicode-emoji-17.0/LICENSE` |
| Tailwind CSS (Preflight + generated CSS) | 4.3.3 | MIT | https://github.com/tailwindlabs/tailwindcss | Build-time CSS compiler generating `chat/assets/tailwind.css` | `licences/tailwindcss-4.3.3/LICENSE` |
| Noctis colour palette | — | MIT | https://github.com/liviuschera/noctis | Optional `noctis` colour tokens in `chat/tailwind.input.css` | `licences/noctis/LICENSE` |
| Tokyo Night colour palette | — | MIT | https://github.com/enkia/tokyo-night-vscode-theme | Default `tokyo-night` (`Pioneer Dark`) & `tokyo-night-storm` tokens in `chat/tailwind.input.css` | `licences/tokyo-night/LICENSE` |
| Catppuccin colour palettes | — | MIT | https://github.com/catppuccin/catppuccin | `catppuccin-mocha`, `catppuccin-macchiato`, and `catppuccin-latte` tokens in `chat/tailwind.input.css` | `licences/catppuccin/LICENSE` |
| Gruvbox colour palettes | — | MIT | https://github.com/morhetz/gruvbox | `gruvbox-dark` and `gruvbox-light` tokens in `chat/tailwind.input.css` | `licences/gruvbox/LICENSE` |
| Nord colour palette | — | MIT | https://github.com/nordtheme/nord | `nord` colour tokens in `chat/tailwind.input.css` | `licences/nord/LICENSE` |
| Dracula colour palette | — | MIT | https://github.com/dracula/dracula-theme | `dracula` colour tokens in `chat/tailwind.input.css` | `licences/dracula/LICENSE` |
| One Dark Pro colour palette | — | MIT | https://github.com/Binaryify/OneDark-Pro | `one-dark-pro` colour tokens in `chat/tailwind.input.css` | `licences/one-dark-pro/LICENSE` |
| Solarized colour palettes | — | MIT | https://github.com/altercation/solarized | `solarized-dark` and `solarized-light` tokens in `chat/tailwind.input.css` | `licences/solarized/LICENSE` |
| Rosé Pine colour palettes | — | MIT | https://github.com/rose-pine/rose-pine-theme | `rose-pine` and `rose-pine-dawn` tokens in `chat/tailwind.input.css` | `licences/rose-pine/LICENSE` |
| Kanagawa colour palette | — | MIT | https://github.com/rebelot/kanagawa.nvim | `kanagawa` colour tokens in `chat/tailwind.input.css` | `licences/kanagawa/LICENSE` |
| Everforest colour palette | — | MIT | https://github.com/sainnhe/everforest | `everforest-dark` colour tokens in `chat/tailwind.input.css` | `licences/everforest/LICENSE` |
| GitHub Light colour palette | — | MIT | https://github.com/primer/github-vscode-theme | `github-light` colour tokens in `chat/tailwind.input.css` | `licences/github-light/LICENSE` |

## Fonts and icons audit

- **Fonts:** None bundled. `chat/tailwind.input.css` specifies CSS system font stacks only (`Inter, ui-sans-serif, system-ui, ...` and `"JetBrains Mono", "SF Mono", ui-monospace, ...`). Zero `.woff`, `.woff2`, `.ttf`, or `.otf` font files ship with the Editor.
- **Icons:** All UI icons and agent marks in `chat/src/components/` are original inline SVGs authored for Pioneer Engine (licensed under Apache-2.0 with the rest of this repository); emoji glyphs render via the user's operating system colour emoji font.
