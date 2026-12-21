import importlib.util
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import types
import unittest
from unittest.mock import patch
from xml.etree import ElementTree as ET


spec = importlib.util.spec_from_file_location(
    "rigelcut_send", Path(__file__).resolve().parents[1] / "inkscape" / "rigelcut_send.py"
)
extension = importlib.util.module_from_spec(spec)
with patch.dict("sys.modules", {"inkex": types.SimpleNamespace(EffectExtension=object)}):
    spec.loader.exec_module(extension)


class LaunchTests(unittest.TestCase):
    def test_handoff_rebases_relative_image_from_temporary_input(self):
        xlink_href = "{http://www.w3.org/1999/xlink}href"
        with TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "source"
            source.mkdir()
            saved = source / "drawing.svg"
            saved.touch()
            bitmap = source / "linked bitmap.png"
            bitmap.touch()
            sender = extension.SendToRigelCut()
            sender.document_path = lambda: str(saved)
            sender.options = types.SimpleNamespace(input_file=str(root / "ink_ext.svg"))
            sender.document = ET.ElementTree(ET.fromstring(
                '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">'
                '<image xlink:href="source/linked%20bitmap.png"/></svg>'
            ))
            cache = root / "cache"
            with (
                patch.object(extension, "sandboxed", return_value=False),
                patch.object(extension, "find_rigelcut", return_value="rigelcut"),
                patch.object(extension, "cache_dir", return_value=cache),
                patch.object(extension.subprocess, "Popen"),
            ):
                sender.effect()
            snapshot = ET.parse(cache / "drawing.svg")
            self.assertEqual(snapshot.getroot()[0].get(xlink_href), bitmap.resolve().as_uri())
            self.assertEqual(sender.document.getroot()[0].get(xlink_href), "source/linked%20bitmap.png")

    def check_binary(self, platform, expected, env, locations=None):
        with (
            patch.object(extension.sys, "platform", platform),
            patch.dict(os.environ, env, clear=True),
            patch.object(extension.os.path, "expanduser", return_value="home"),
            patch.object(extension.os.path, "isfile", side_effect=lambda path: path in (locations or [expected])),
            patch.object(extension.os, "access", return_value=True),
            patch.object(extension.shutil, "which", return_value=None),
        ):
            self.assertEqual(extension.find_rigelcut(), expected)

    def test_binary_locations(self):
        self.check_binary("win32", os.path.join("local", "RigelCut", "rigelcut.exe"), {"LOCALAPPDATA": "local"})
        for app_dir in (os.path.join("home", "Applications"), "/Applications"):
            self.check_binary("darwin", os.path.join(app_dir, "RigelCut.app", "Contents", "MacOS", "rigelcut"), {})
        self.check_binary("linux", os.path.join("home", ".local", "bin", "rigelcut"), {})

    def test_binary_override(self):
        installed = os.path.join("local", "RigelCut", "rigelcut.exe")
        self.check_binary("win32", "override.exe", {"LOCALAPPDATA": "local", "RIGELCUT": "override.exe"},
                          locations=[installed, "override.exe"])

    def test_native_url_dispatch(self):
        uri = "rigelcut://open?path=Drawing%20A.svg"
        with (
            patch.object(extension.sys, "platform", "win32"),
            patch.object(extension.os, "startfile", create=True) as startfile,
        ):
            self.assertTrue(extension.open_uri(uri))
            startfile.assert_called_once_with(uri)
            startfile.side_effect = OSError
            self.assertFalse(extension.open_uri(uri))
        with (
            patch.object(extension.sys, "platform", "darwin"),
            patch.object(extension.subprocess, "run", return_value=types.SimpleNamespace(returncode=0)) as run,
        ):
            self.assertTrue(extension.open_uri(uri))
            self.assertEqual(run.call_args.args[0], ["/usr/bin/open", uri])


if __name__ == "__main__":
    unittest.main()
