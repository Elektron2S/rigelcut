#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Commercial
"""Inkscape extension: Extensions > Laser > Send to RigelCut.

Writes the current drawing (including unsaved changes) to a copy and hands it
to RigelCut, live-linked to the saved .svg file when there is one, so every
Ctrl+S in Inkscape reloads the design in RigelCut. The drawing itself is not
modified.
"""
from copy import deepcopy
import os
from pathlib import Path
import shutil
import urllib.parse
from urllib.request import url2pathname
import subprocess
import sys
import warnings

import inkex


def find_rigelcut():
    env = os.environ.get("RIGELCUT")
    candidates = [env] if env else []
    home = os.path.expanduser("~")
    if sys.platform == "win32":
        local = os.environ.get("LOCALAPPDATA") or os.path.join(home, "AppData", "Local")
        candidates += [os.path.join(local, "RigelCut", "rigelcut.exe"), shutil.which("rigelcut.exe")]
    elif sys.platform == "darwin":
        for directory in (os.path.join(home, "Applications"), "/Applications"):
            candidates.append(os.path.join(directory, "RigelCut.app", "Contents", "MacOS", "rigelcut"))
        candidates += [shutil.which("rigelcut"), os.path.join(home, ".cargo", "bin", "rigelcut")]
    else:
        candidates += [shutil.which("rigelcut"), os.path.join(home, ".local", "bin", "rigelcut"),
                       os.path.join(home, ".cargo", "bin", "rigelcut")]
    for c in candidates:
        if c and os.path.isfile(c) and os.access(c, os.X_OK):
            return c
    return None


def sandboxed():
    """Snap / Flatpak Inkscape can't start programs outside its sandbox."""
    return sys.platform.startswith("linux") and bool(
        os.environ.get("SNAP") or os.environ.get("FLATPAK_ID") or os.path.exists("/.flatpak-info")
    )


def cache_dir():
    # Inside a sandbox $XDG_CACHE_HOME / $HOME point at the app's own folder
    # (~/snap/inkscape/…, ~/.var/app/org.inkscape.Inkscape/…), which is a real
    # path outside the sandbox too, so RigelCut can read the copy from there.
    home = os.path.expanduser("~")
    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA") or os.path.join(home, "AppData", "Local")
    elif sys.platform == "darwin":
        base = os.path.join(home, "Library", "Caches")
    else:
        base = os.environ.get("XDG_CACHE_HOME") or os.path.join(home, ".cache")
    return os.path.join(base, "rigelcut", "inkscape")


def open_uri(uri):
    """Ask the desktop to open `uri` (the RigelCut installer registers the
    rigelcut:// scheme). Goes through the xdg-desktop-portal, which works from
    inside Snap and Flatpak. Returns True if some route accepted it."""
    if sys.platform == "win32":
        try:
            os.startfile(uri)
            return True
        except OSError:
            return False
    if sys.platform == "darwin":
        try:
            return subprocess.run(
                ["/usr/bin/open", uri], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=15,
            ).returncode == 0
        except (OSError, subprocess.TimeoutExpired):
            return False

    try:
        from gi.repository import Gio, GLib

        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        bus.call_sync(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.OpenURI",
            "OpenURI",
            GLib.Variant("(ssa{sv})", ("", uri, {})),
            None,
            Gio.DBusCallFlags.NONE,
            10000,
            None,
        )
        return True
    except Exception:
        pass
    try:
        from gi.repository import Gio

        if Gio.AppInfo.launch_default_for_uri(uri, None):
            return True
    except Exception:
        pass
    for tool in ("xdg-open", "gio"):
        exe = shutil.which(tool)
        if exe:
            args = [exe, "open", uri] if tool == "gio" else [exe, uri]
            try:
                if subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL, timeout=15).returncode == 0:
                    return True
            except Exception:
                pass
    return False


class SendToRigelCut(inkex.EffectExtension):
    def snapshot(self):
        input_file = self.options.input_file
        if not isinstance(input_file, str):
            return self.document
        base = Path(input_file).absolute().parent
        document = deepcopy(self.document)
        for image in document.iter("{http://www.w3.org/2000/svg}image"):
            for attr in ("href", "{http://www.w3.org/1999/xlink}href"):
                href = image.get(attr)
                if not href:
                    continue
                try:
                    uri = urllib.parse.urlsplit(href)
                    if uri.scheme or uri.netloc or not uri.path:
                        continue
                    path = Path(url2pathname(uri.path))
                    if path.anchor:
                        continue
                    image.set(attr, (base / path).resolve().as_uri())
                except (ValueError, OSError, RuntimeError):
                    continue
        return document

    def effect(self):
        exe = None if sandboxed() else find_rigelcut()
        doc_path = ""
        try:
            doc_path = self.document_path() or ""
        except Exception:
            pass
        name = os.path.splitext(os.path.basename(doc_path))[0] if doc_path else "untitled"
        cache = cache_dir()
        os.makedirs(cache, exist_ok=True)
        copy = os.path.join(cache, name + ".svg")
        with open(copy, "wb") as f:
            self.snapshot().write(f)
        # Follow the real file when the drawing has been saved; otherwise the copy.
        watch = doc_path if doc_path and os.path.isfile(doc_path) else copy
        if exe:
            # Detached child keeps running after we exit; don't let Python warn about it
            # (Inkscape would show any stderr text as an error dialog).
            warnings.simplefilter("ignore", ResourceWarning)
            detach = {"creationflags": subprocess.CREATE_NO_WINDOW} if sys.platform == "win32" else {"start_new_session": True}
            subprocess.Popen(
                [exe, "--link", watch, "--from", copy],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                close_fds=True,
                **detach,
            )
        else:
            q = urllib.parse.urlencode({"watch": watch, "from": copy}, quote_via=urllib.parse.quote)
            if not open_uri("rigelcut://link?" + q):
                raise inkex.AbortExtension(
                    "RigelCut was not found. Install the RigelCut release for your operating system, then try again."
                )
        if watch == copy:
            inkex.errormsg(
                "Sent to RigelCut. Tip: save this drawing as .svg first; then every Ctrl+S here "
                "updates RigelCut automatically."
            )
        return False  # document unchanged: Inkscape keeps it as is


if __name__ == "__main__":
    SendToRigelCut().run()
