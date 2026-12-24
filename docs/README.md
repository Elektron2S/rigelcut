# RigelCut setup and technical reference

<img src="../assets/rigelcut.svg" alt="RigelCut split-star logo" width="96">

RigelCut is **laser engraving software compatible with FluidNC and GRBL**, written in Rust.
Draw in Inkscape (or any program that makes SVG), then set up cuts, preview and burn in RigelCut, over USB or WiFi.

- Import SVG, DXF and bitmaps. Each colour is a layer, and each layer is set to **Cut** (cut through, constant power), **Mark** (score outlines, dynamic power), **Fill** (engrave) or **Image** (photo raster).
- Preview the burn with a time estimate, frame the job, then start, pause or stop it.
- Connect over USB serial or, on compatible controllers, over WiFi. RigelCut can discover controllers on the network and can upload and run jobs on controllers that support SD jobs.
- A two-way live link with Inkscape: save in Inkscape and RigelCut reloads.
- A built-in **material test generator** for engraving, scoring and cutting tests.
- A built-in **Simulator**, for trying everything without a laser.

---

## Setup guide

### 1. What you need

| | |
| --- | --- |
| Computer | Linux x86-64, Windows x86-64, or macOS (Apple silicon or Intel) |
| Laser controller | FluidNC v3.7 or newer with a `Laser:` section (v4.x recommended), or GRBL with laser mode enabled (`$32=1`) |
| Inkscape | optional, 1.1 or newer, for the Inkscape link. The distro package, Snap (App Center) and Flatpak all work. |

### 2. Install

Follow the [standalone installer instructions](../README.md). The notes below cover installation details, building from source, and packaging the Linux installer.

#### Windows

Setup installs for your account (by default in `%LOCALAPPDATA%\RigelCut`), puts the extension in `%APPDATA%\inkscape\extensions\rigelcut` and registers `rigelcut://` links. The installer is unsigned, so SmartScreen may warn. If a CH340 controller does not appear as a COM port in Device Manager, install the CH340 driver from your controller or chip vendor.

#### macOS

Choose **Install for me only** if prompted. Setup puts the app in `~/Applications` and the extension in `~/Library/Application Support/org.inkscape.Inkscape/config/inkscape/extensions/rigelcut`. Opening the app registers `rigelcut://` links. The installer and app are not notarized.

#### Linux

Setup may offer to enable USB serial access; skip this if you only use WiFi, or log out and back in after enabling it. If neither Zenity nor KDialog is available, Setup guides you in the terminal instead. Without a display or a terminal, Setup installs without prompts and leaves USB permissions unchanged. Add `--terminal` to force the terminal wizard, or `-y` to skip the wizard and accept all prompts.

There's nothing to build, and no Rust or compiler is needed. The installer contains the ready-made program. It needs a 64-bit PC with Linux from 2018 or later (Ubuntu 20.04, Debian 10, Fedora 29, RHEL 8 or newer); on an older system it tells you so. If you install Inkscape first, the installer adds **Send to RigelCut** to it straight away. If you install Inkscape later, run the installer again.

With Inkscape from Snap (Ubuntu App Center), start Inkscape once before you run the installer, because its extension folder is only created on the first start.

To remove it later, run `~/.local/share/rigelcut/uninstall.sh` (add `--purge` to also delete your settings).

**From source.** Open a terminal in the RigelCut folder (the one that contains `install.sh`) and run:

```bash
./install.sh
```

The installer:

1. Checks for a C compiler, `pkg-config` and `libudev`. If any are missing, it offers to install them with your package manager (apt, dnf, pacman or zypper).
2. Checks for Rust 1.96.0 or newer. If Rust is missing, it offers to install it with [rustup](https://rustup.rs) (no root needed).
3. Builds RigelCut. The first build takes a few minutes.
4. Installs:
   - `~/.local/bin/rigelcut`
   - an app-menu entry **RigelCut**, with its icon
   - the Inkscape extension **Extensions → Laser → Send to RigelCut**
5. Adds you to the `dialout` group (with your permission), so RigelCut can open the USB serial port.
   **If it does this, log out and back in before you connect over USB.**

Run `./install.sh -y` to answer yes to every question. To remove RigelCut:

```bash
./install.sh --uninstall           # keeps your settings
```

```bash
./install.sh --uninstall --purge   # also deletes the settings directory
```

To **update**, run the new installer (or get the new source and run `./install.sh`) again.

**Making the standalone installer** (for whoever publishes releases): run

```bash
packaging/make-installer.sh
```

It builds a release, then writes `dist/RigelCut-<version>-linux-x86_64.run`. The release workflow publishes standalone installers for Linux, Windows and macOS, with their checksums in `SHA256SUMS`.

A Linux program only runs where the system glibc is at least as new as the one it was linked against, so the script builds with [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) against glibc 2.28, whatever system you build on. Set it up once with `cargo install --locked cargo-zigbuild` and put [zig](https://ziglang.org) on your PATH. Without them the script falls back to a plain build, which only runs on systems as new as yours. `GLIBC=2.31 packaging/make-installer.sh` picks a different minimum.

### 3. First start: machine settings

Start **RigelCut** from the app menu (or run `rigelcut`). When you first connect to a controller, RigelCut can read the bed size and Max S value from its settings (see step 4). Check **File → Machine settings…** against your controller's configuration:

| Setting | Set it to | Default |
| --- | --- | --- |
| Bed width / height | your work area | 400 × 400 mm |
| Max S value | the top of `Laser: speed_map` (for example `speed_map: 0=0% 1000=100%` → **1000**) | 1000 |
| Frame laser power | 0 (laser off while framing), or a very low % to see a dot | 0 % |
| Return to origin after job | your choice | off |

RigelCut uses machine coordinates with **X0 Y0 at the front-left corner** and **Y+ towards the back**. If designs come out mirrored, check the axis direction or homing in your controller's configuration.

To get familiar with the controls first, pick **🖥 Simulator** in the port list and click **Connect**.

### 4. Connect over USB

1. Plug in the controller. In the **Laser** tab, select its port: `COMx` on Windows (CH340 ports are listed first), a `cu.*` port on macOS, or a stable `usb-1a86_USB_Serial…` by-ID port on Linux if available (prefer it over `ttyUSB0`).
2. Click **Connect**. On ESP32 boards, opening the port often **reboots** the controller. RigelCut waits until it answers (a few seconds) before showing **Idle** or **Alarm**.
3. The first time you connect to a controller, RigelCut opens **Machine setup** and probes it: `$I` for the firmware, then `$Config/Dump` (FluidNC), or `$$` (GRBL and older firmware) if the dump isn't available. It lists each detected value next to the current one: bed width and height (`max_travel_mm` / `$130`, `$131`), **Max S value** (`Laser: speed_map` / `$30`) and, when the controller's max rate is lower than your travel speed, the travel speed (`max_rate_mm_per_min` / `$110`, `$111`). Tick the values to apply, tick **I confirm the ticked values match my laser**, then click **Apply**. **Skip** keeps your settings. Nothing is changed without the confirmation, and it won't ask again for that port (or for any new machine if you tick **Don't ask when a new machine is connected**). Run it again from **File → Machine setup from controller…** or **Machine settings… → Probe machine…**.
4. Click **🏠 Home**. The red crosshair on the canvas should move to where the laser head really is. If the state shows **Alarm**, home first, or click **🔓 Unlock**.
5. In the **Move** tab, jog a few millimetres to check that the directions match the arrows.

### 5. Connect over WiFi (optional)

If your controller supports a WiFi telnet connection, join it to your network first. For controllers that support configuration over USB, you can do this in RigelCut:

1. Connect over **USB**, as in step 4.
2. In the **Laser** tab, open **📶 WiFi setup (over USB)**. Enter your network name, password and a hostname (for example `laser-controller`), then click **Apply & restart controller**. The controller restarts and joins your network. If it can't join, it falls back to its own hotspot.
3. Wait about 15 seconds, then click **Disconnect** and **📶 Search WiFi**. The controller appears with its hostname and IP address. If it doesn't, type its IP address and click **Add**.
4. Pick it and click **Connect**. Everything works as it does over USB.

**Running jobs over WiFi:** if your controller supports SD jobs and has an SD card, leave **"Upload job to SD card, then run it"** ticked. The whole job is copied to the card first, so a WiFi dropout can't ruin the burn. Otherwise, untick it to stream the job line by line over WiFi.

You can also check from a terminal whether the controller is visible:

```bash
rigelcut --search
```

### 6. Inkscape link (optional)

**From Inkscape:**

1. Save your drawing as `.svg`.
2. Choose **Extensions → Laser → Send to RigelCut**. If you don't see it, restart Inkscape.

RigelCut opens with the drawing, or reuses its window if it's already open. From then on, every **Ctrl+S** in Inkscape reloads the drawing in RigelCut. The status bar shows `🔗 drawing.svg`.

**From RigelCut:** click **✏ Edit in Inkscape** (Ctrl+E). RigelCut opens the linked SVG in Inkscape. If you drew the design in RigelCut, it first saves it as an SVG, with one Inkscape layer per RigelCut layer.

If Inkscape isn't on your PATH, set **Inkscape command** in **File → Machine settings…** to its executable path. For example: `C:\Program Files\Inkscape\bin\inkscape.exe` on Windows or `/Applications/Inkscape.app/Contents/MacOS/inkscape` on macOS.

**Colour and paint type determine the layer.** Stroked objects go on Cut layers and fill-only objects go on Fill layers, even if they share a colour. Use different colours to give objects of the same paint type separate settings. RigelCut remembers each layer's settings across reloads.

The **Snap/Flatpak** versions of Inkscape are sandboxed and can't start other programs directly. For those, the extension asks the desktop to open a `rigelcut://` link instead, and the installer registers RigelCut for that link type. The first time, your desktop may ask which app to use: pick RigelCut.

### 7. Find your settings with a material test

Run a material test for every new material:

1. Click **🧪 Material test** in the toolbar (or **Tools → Material test generator…**).
2. Choose the test:
   - **Engrave (fill):** filled squares. Use it to find the speed and power that give the darkness you want.
   - **Fill (letters & logo):** "AaBbCc" at three sizes and the RigelCut logo in each cell, vector filled. Use it to find fill settings that keep small letters crisp.
   - **Image (towers):** a grayscale picture of the Leaning Tower of Pisa in each cell, raster engraved with the chosen **Dither**. Use it to find image settings that keep the gray tones apart and the arches sharp. **Tower height** sets the cell size.
   - **Score (line):** outlines at low power. Use it to find settings that mark without cutting.
     For this test, **Cell shape** picks what each cell draws: the default **Square outline**, or a **Little spiral** centred in the cell.
   - **Cut (line):** outlines at high power. Use it to find the fastest setting that cuts through. For thick material, set **Rows vary** to **Passes**.
3. Set the ranges:
   - **Columns** always vary **power**.
   - **Rows** vary **speed**, **passes**, or, for engraving, the **line interval**.
   - The defaults are sensible starting points for a CO2 laser on plywood or MDF.
4. Optional settings:
   - **Labels:** engraves the power and speed values next to the grid, so the piece documents itself.
   - **Cut out border:** cuts the finished test free (it runs last).
5. Choose where the result goes:
   - **Add to design** puts the test on the canvas, ready to Preview, Frame and Start. It is added to what is already there: tick **Replace the whole design** to start a new design instead (this can be undone).
     You can add as many tests as you like, for example an Engrave test and a Cut test on the same sheet, and burn them in one job. Each test has its own layers (**T1…**, **T2…**, with their own labels and border), so their speeds and powers never mix, and you can select, move, edit or delete each test on its own. While **Put it on a free spot if that position is taken** is ticked, a new test goes beside what is already on the bed instead of on top of it.
   - **Save G-code…** writes a file you can run later or from the SD card.
   - **Save SVG…** writes the layout for Inkscape. An SVG keeps the colours but **not** the speed and power settings, so use Add to design or G-code to burn it.
6. Burn the test on a scrap of the same material, with the same focus and air assist you'll use for real work.
7. Pick the best square and copy its speed and power into your layer settings.

Without the GUI, `rigelcut --test engrave|fill|image|score|cut out.gcode` writes a default test (`score-spiral` writes a Score test with little spirals). List several kinds separated by commas, e.g. `rigelcut --test engrave,cut out.gcode`, to put them side by side in one job.

### 8. Before every job

- [ ] Material flat, and focus set.
- [ ] Lid closed, extraction and air assist running.
- [ ] **👁 Preview** checked: everything inside the bed, layers in the right order (engrave first, cut last).
- [ ] **⬚ Frame** run: the outline matches where the material is.
- [ ] Hand near **■ Stop**. Stop pauses the motion first and then resets the controller, so the homed position is kept.

**Start** shows a confirmation with the estimated time. It warns you if the job leaves the bed, or if the controller is in ALARM.

### Troubleshooting

| Problem | Fix |
| --- | --- |
| `Permission denied` on the USB port | Run `sudo usermod -aG dialout $USER`, then log out and back in (the installer offers this). |
| No 🔌 port in the list | Check the cable, then click **↻**. Look under **Ports (COM & LPT)** in Windows Device Manager, run `ls /dev/cu.*` on macOS, or run `ls /dev/serial/by-id` on Linux. |
| "Connecting…" for several seconds | Normal: the ESP32 is rebooting because the port was opened. |
| State **Alarm** after connecting | Click **🏠 Home**, or **🔓 Unlock** if you know the position is right. |
| Laser moves but doesn't fire | Check that laser mode is enabled and **Max S value** matches the controller's configured maximum (`Laser: speed_map` or `$30`). Dynamic power only fires the laser while it is moving. |
| WiFi search finds nothing | Is the controller on the same network? Check with **Show WiFi status** if your controller supports WiFi setup over USB. In hotspot mode, join the controller's hotspot and check its IP address. |
| "Upload failed" over WiFi | There's no SD card, or it's full. Untick "Upload job to SD card" to stream instead. |
| No "Send to RigelCut" in Inkscape | Restart Inkscape. If you installed Inkscape after RigelCut (or never started a Snap Inkscape), start Inkscape once and run the installer again. |
| Output is mirrored, or Y is upside down | Check the axis direction or homing in the controller's configuration. RigelCut expects X0 Y0 at the front-left. |

---

## Feature reference

- **Workspace**: the bed is drawn with its origin at the front-left. Scroll to zoom, middle- or right-drag to pan, and click **⛶ Fit** to show the whole bed.
- **Import**: SVG and SVGZ (text is converted to outlines with system fonts), DXF, and PNG, JPG, BMP, GIF, WebP and TIFF. You can drag and drop files onto the window.
  - **DXF** (ASCII, any AutoCAD release from R12): LINE, LWPOLYLINE, POLYLINE (arc segments and closed shapes), CIRCLE, ARC, ELLIPSE, SPLINE and block references (INSERT, including nested blocks and arrays). Text, dimensions, hatches and other non-geometry entities are skipped; the status bar says how many. Units come from the file ($INSUNITS: mm, cm, m, inches, feet and others; no unit means mm). The drawing's lower-left corner is moved to the bed origin. Each DXF layer becomes a **Cut** layer with the DXF layer's name and colour (ACI or true colour; ACI 7 is drawn black); frozen or switched-off layers are imported hidden and not output. Lines and arcs that meet end to end are joined into one contour, and a closed shape and the shapes inside it (holes) are kept together as one object. DXF files are imported once; they are not live-linked like SVG.
- **Cuts / Layers**:
  - Stroked shapes become **Cut** layers (switch a layer to **Mark** to score instead) and fill-only shapes become **Fill** layers. Same-colour Cut and Fill layers have separate settings. Bitmaps go on **Image** layers. Near-white colours are set to not output.
  - For each layer you can set the speed, max/min power, passes, air assist (M8), interval/DPI, overscan, bi-directional scanning, dither (Threshold / Floyd–Steinberg / Grayscale), invert, output and show.
  - Layers run in list order; reorder them with ▲▼.
- **Palette**: select objects, then click a colour to move them to that layer.
- **Editing**:
  - select, rubber-band select, shift-click to add, and drag to move
  - corner handles to scale (shift toggles the aspect lock), and numeric X/Y/W/H
  - rotate, mirror, center on bed, duplicate (Ctrl+D), delete, undo/redo (Ctrl+Z/Y), and arrow-key nudge (shift = 10 mm)
  - draw rectangles and ellipses
- **Fill empty space with SVG** (Arrange menu or ▣ on the toolbar): pick one SVG and RigelCut adds as many moved and rotated copies of it as fit in the free space of the bed, so the rest of the sheet gets used.
  - Options: gap to other art and between copies, edge margin, rotations (0° only up to every 15°), max copies, **Use holes inside cut-out parts** (the window of a part cut on a Cut layer can take copies), and **Only inside the selected outline** (a selected closed shape is the material edge instead of the bed).
  - It works on the true outlines, not bounding boxes: copies avoid every output object and the bed edge, with the gap measured from the real shapes. It runs on a fine grid (about 0.25 mm on a 400 mm bed), so gaps can come out a fraction of a millimetre larger than set. Placement is greedy from the front-left corner, and the result is the same every time.
  - Copies keep the SVG's colours (layers), are added as one undo step, and the existing art isn't changed. Fill layers and images count as solid, and the filler's own holes are not used.
- **Preview**: a rendered burn preview with a progress scrubber, travel moves, and the time, distance and line count.
- **Laser tab**: port selection (🔌 USB, 📶 WiFi, 🖥 Simulator), Home, Unlock, Frame, Start, Pause/Resume and Stop. Jobs start from absolute coordinates or from the current head position.
- **Move tab**: jog pad, set/clear the work origin (G54), go to origin, and an alignment **Pulse** button (short stationary test fire, adjustable power and time) for aligning mirrors and the lens.
- **Console tab**: send raw G-code or `$` commands. Passwords are masked in the log.
- **Projects**: `.rcut` files (JSON, with bitmaps embedded).
- **Settings**: RigelCut uses `~/.config/rigelcut/settings.json` (or under `XDG_CONFIG_HOME`) on Linux, `%APPDATA%\rigelcut\settings.json` on Windows, and `~/Library/Application Support/rigelcut/settings.json` on macOS.

### Command line

```text
rigelcut [FILE...]                          open/import files (reuses a running window)
rigelcut --link DRAWING.svg [--from COPY]   live-link an SVG (used by the Inkscape extension)
rigelcut --export OUT.gcode FILE...         write G-code without opening the GUI (FILE: SVG, DXF, image or project)
rigelcut --preview-png OUT.png FILE...      render a toolpath preview PNG + OUT.stats.json
                                             (--width N, --bed, --stats-json J, --default-settings)
rigelcut --test engrave|fill|image|score|score-spiral|cut[,KIND...] OUT.gcode|OUT.svg   write default material test(s)
rigelcut --fill-svg OUT.rcut FILLER.svg FILE...    fill the free bed space around FILE... with copies
                                             of FILLER.svg (--gap MM, --margin MM, --rot-step DEG,
                                             --max N, --no-holes, --default-settings)
rigelcut --search                           find laser controllers on WiFi
rigelcut 'rigelcut://link?watch=A.svg&from=B.svg'   same as --link (used by Snap/Flatpak Inkscape)
```

Preview widths must be between 1 and 8192 pixels (values below 200 render at 200).
The output height and the 256 MiB pixel buffer limit may require a smaller width.

### G-code and protocol details

- Cut layers run with **M3 constant power**, so the cut stays even through the material. Mark, Fill and Image layers use **M4 dynamic power**, which lowers the power as the head slows so corners and line ends don't over-burn. The job switches mode only between layers that need a different one.
- Rapids use `G0` (laser off). Burns use `G1 … S… F…`, with S and F written only when they change.
- Cut and Mark jobs trace inner shapes before the shapes that contain them, then follow a nearest-neighbour path. Regular rows of parallel strokes are traced in sequence, and the Nearest seam can start anywhere along a closed outline. Fill uses even-odd scanlines with overscan, so holes in letters stay unburned.
- USB and telnet jobs stream with GRBL character counting (127-byte window), and status is polled every 200 ms.
- On connect, RigelCut only asks for status (`?`). It never sends a reset, so a job that is already running is not interrupted.
- On controllers that support SD jobs, the WebUI endpoint `POST /upload` receives the file with its size declared so the firmware rejects truncated uploads. Jobs then run with `$SD/Run=` and report progress through the `|SD:` field of the status reports.
- WiFi discovery browses mDNS for `_telnet._tcp` and `_http._tcp`. It also probes port 23 on the real LAN subnets (container and VPN interfaces are skipped, and the scan is capped at /22) and on `192.168.0.1`. A host is listed only if it answers `?` with a GRBL status report.

### Source layout

| Path | Purpose |
| --- | --- |
| `src/app.rs` | egui user interface |
| `src/model.rs` | project, layers, objects, settings |
| `src/import.rs` | SVG (usvg) and bitmap import |
| `src/dxf.rs` | DXF import (parser, curve flattening, units, layers) |
| `src/gcode.rs` | job planning, G-code, preview interpreter and time estimate |
| `src/testgen.rs` | material test generator |
| `src/nest.rs` | "Fill empty space": places copies of one SVG around the design |
| `src/machine.rs` | probes the controller (`$I`, `$Config/Dump`, `$`) and maps the reply onto settings for first-connection machine setup |
| `src/device.rs` | connection worker (USB serial and WiFi telnet), streaming, SD jobs, simulator |
| `src/discover.rs` | WiFi discovery |
| `src/upload.rs` | SD-card upload |
| `src/svg_export.rs` | design → Inkscape SVG |
| `src/ipc.rs` | single-instance hand-off |
| `inkscape/` | "Send to RigelCut" Inkscape extension |
| `install.sh` | installer and uninstaller (builds from source, or installs a prebuilt bundle) |
| `packaging/make-installer.sh` | builds the standalone `.run` installer into `dist/` |

To build without installing, run `cargo build --release`; the result is `target/release/rigelcut`. Run the test suite with `cargo test`.

### Using the Rust core in another application

```toml
[dependencies]
rigelcut = { git = "https://github.com/Elektron2S/rigelcut.git", default-features = false }
```

The default `desktop` feature builds the existing desktop binary and includes
`serial`. Enable `serial` explicitly for native serial ports without the GUI.
The library includes SVG, DXF and bitmap import, project and layout tools,
G-code generation and preview, material tests, and the controller simulator and
protocol. SVG import uses system fonts when available and can fall back to
bundled Hack Regular. Material test labels and toolpath preview labels use
Hack Regular.

To use a platform connection, implement `device::Transport` and send
`DevCmd::ConnectTransport` with the open connection. Use `device::spawn` on native
platforms, or call `device::PolledWorker::poll` regularly with a non-blocking
transport on a browser event loop. Native WiFi discovery is not available in browsers.

For app-managed storage, use `Settings::load_in` / `save_in`,
`MaterialStore::load_in` / `save`, and `joblog::path_in` with the same directory.
The original methods still use the operating system's configuration directory.

## License

RigelCut and its Inkscape extension are available under the [GNU General Public License v3.0 or later](../LICENSE) or under a separate commercial agreement. See [Licensing](../LICENSING.md) for commercial inquiries and [Contributing](../CONTRIBUTING.md) for the PR contributor agreement.

Bundled libraries and fonts retain their own licenses; see [Third-party notices](../THIRD_PARTY_NOTICES.md).
