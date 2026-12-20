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

![RigelCut workspace showing a layered observatory sign design](docs/screenshots/workspace.png)

![RigelCut toolpath preview showing engraving progress and a job time estimate](docs/screenshots/toolpath-preview.png)
