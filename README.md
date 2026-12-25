<p align="center">
  <img src="assets/rigelcut.svg" width="112" height="112" alt="RigelCut logo">
</p>

# RigelCut

RigelCut is laser engraving software compatible with FluidNC and GRBL.

## Download and install

Open [GitHub Releases](https://github.com/Elektron2S/rigelcut/releases) and choose the standalone installer for your computer from the release’s **Assets**.

### Windows (x86-64)

Run `RigelCut-<version>-windows-x86_64-setup.exe`, follow the setup wizard, then open **RigelCut** from the Start menu.

### macOS

Open `RigelCut-<version>-macos-arm64.pkg` for Apple silicon or `RigelCut-<version>-macos-x86_64.pkg` for Intel. Follow the installer, then open **RigelCut** from the **Applications** folder in your home folder. If macOS blocks the installer or app from a release you trust, go to **System Settings → Privacy & Security → Open Anyway**.

### Linux (x86-64)

In a terminal, go to the folder where you downloaded the installer and run:

```sh
sh "RigelCut-<version>-linux-x86_64.run"
```

Replace `<version>` with the version you downloaded. Follow the setup prompts, then open **RigelCut** from your app menu.

If you use Inkscape, restart it after installing and look for **Extensions → Laser → Send to RigelCut**.

For machine setup, troubleshooting, and build instructions, see the [technical documentation](docs/README.md).

## Languages and translations

RigelCut includes **English** and **Português** out of the box. Additional language packs can be downloaded and applied from **Help → Language** via GitHub Releases assets:

- **Français**, **Italiano**, **العربية**, **日本語**, **中文 (简体)**
- **Deutsch**, **Русский**, **한국어**, **हिन्दी**, **Bahasa Indonesia**, **Türkçe**, **Polski**, **Tiếng Việt**, **ไทย**, **Nederlands**

### Improving an existing translation

1. Edit the corresponding JSON file in `locales/` (for example `locales/pt.json` or `locales/fr.json`).
2. Keep every key name and `{placeholder}` token identical to `locales/en.json`. Missing keys automatically fall back to English.
3. Run the locale validation tests and open a pull request:
   ```sh
   cargo test --locked i18n
   ```

### Adding a new language

1. Copy `locales/en.json` to `locales/<code>.json` (using its ISO 639-1 code, e.g. `es.json`), set `"code"` and `"name"` (the language's native name), and translate every entry under `"strings"`.
2. Register the new `Language` variant in `src/i18n.rs` (add it to `Language::DOWNLOADABLE`, `Language::ALL`, `code`, `native_name`, `english_name`, `asset_name`, and `from_code`) and add its flag in `src/app/lang_ui.rs` (`draw_flag`). If the default fonts do not cover the language, also add system fallback font candidates in `src/uiutil.rs`.
3. Add the language code to the `Stage language packs` loop in `.github/workflows/release.yml` so releases publish `rigelcut-lang-<code>.json`.
4. Verify all keys and placeholders match with `cargo test --locked` and open a pull request (see `CONTRIBUTING.md`).

![RigelCut workspace showing a layered observatory sign design](docs/screenshots/workspace.png)

![RigelCut toolpath preview showing engraving progress and a job time estimate](docs/screenshots/toolpath-preview.png)
