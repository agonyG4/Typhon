"""Package lifecycle regression tests; no real systemd or daemon required."""
import importlib.machinery
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

loader = importlib.machinery.SourceFileLoader(
    "wallpaper_plugin", str(Path(__file__).resolve().parents[1] / "bin/astrea-wallpaper-plugin")
)
spec = importlib.util.spec_from_loader(loader.name, loader)
plugin = importlib.util.module_from_spec(spec)
loader.exec_module(plugin)


class PackageTests(unittest.TestCase):
    def test_install_update_and_remove_preserve_unrelated_files(self):
        with tempfile.TemporaryDirectory() as path:
            base = Path(path)
            root = base / "plugins" / plugin.PLUGIN_ID
            unit = base / "units" / plugin.UNIT
            app = base / "source.AppImage"
            app.write_bytes(b"\x7fELF" + bytes(4) + b"AI\x02")
            app.chmod(0o700)
            with patch.object(plugin, "systemctl", side_effect=lambda *a, **k: 3 if a[0] == "is-active" else 0) as control:
                plugin.install(app, root, unit)
                self.assertEqual((root / plugin.MANIFEST["executable"]).read_bytes(), app.read_bytes())
                self.assertIn("--no-ui --no-display --no-tray", unit.read_text())
                self.assertTrue((root / "manifest.json").exists())
                self.assertTrue((root / plugin.AUTOSTART_DISABLED).exists())
                self.assertTrue((root / plugin.CONTROL).is_file())
                plugin.start_provider(root)
                self.assertFalse((root / plugin.AUTOSTART_DISABLED).exists())
                plugin.stop_provider(root)
                self.assertTrue((root / plugin.AUTOSTART_DISABLED).exists())
                plugin.start_provider(root)

                keep = root / "keep.txt"
                keep.write_text("preserve")
                plugin.install(app, root, unit)
                self.assertFalse((root / plugin.AUTOSTART_DISABLED).exists())
                plugin.uninstall(root, unit)
                self.assertFalse((root / plugin.CONTROL).exists())
                self.assertFalse(unit.exists())
                self.assertFalse((root / "manifest.json").exists())
                self.assertFalse((root / plugin.MANIFEST["executable"]).exists())
                self.assertEqual(keep.read_text(), "preserve")
                control.assert_any_call("stop", plugin.UNIT)

    def test_extracted_provider_and_rollback(self):
        with tempfile.TemporaryDirectory() as path:
            base = Path(path)
            root = base / "plugins" / plugin.PLUGIN_ID
            unit = base / "units" / plugin.UNIT
            app = base / "source.AppImage"
            app.write_bytes(b"\x7fELF" + bytes(4) + b"AI\x02")
            app.chmod(0o700)
            def extract(args, **kwargs):
                self.assertEqual(args[1], "--appimage-extract")
                payload = Path(kwargs["cwd"]) / "squashfs-root"
                for name in ("AppRun", "usr/bin/waywallen", "usr/bin/waywallen-switch"):
                    binary = payload / name
                    binary.parent.mkdir(parents=True, exist_ok=True)
                    binary.write_text("#!/bin/sh\n")
                    binary.chmod(0o700)
            with patch.object(plugin, "systemctl", side_effect=lambda *a, **k: 3 if a[0] == "is-active" else 0):
                plugin.install(app, root, unit)
                with patch.object(plugin.subprocess, "run", side_effect=extract):
                    plugin.switch_native(root, unit, True)
                self.assertIn("native/AppRun", unit.read_text())
                self.assertTrue((root / plugin.NATIVE / plugin.NATIVE_MARKER).is_file())
                self.assertTrue((root / plugin.MANIFEST["executable"]).is_file())
                plugin.switch_native(root, unit, False)
                self.assertIn("bin/waywallen.AppImage", unit.read_text())
                plugin.uninstall(root, unit)
                self.assertFalse((root / plugin.NATIVE).exists())

    def test_explicit_apply_disables_recall_only_for_that_start(self):
        with tempfile.TemporaryDirectory() as path:
            base = Path(path)
            root = base / "plugin"
            unit = base / plugin.UNIT
            unit.write_text(plugin.unit_text(root / "AppRun"))
            override = base / "systemd/user" / (plugin.UNIT + ".d") / "90-astrea-explicit-apply.conf"
            calls = []
            def systemctl(*args, **kwargs):
                calls.append(args[0])
                if args[0] == "is-active":
                    return 3
                if args[0] == "start":
                    self.assertIn("--no-restore", override.read_text())
                return 0
            with patch.dict(plugin.os.environ, {"XDG_RUNTIME_DIR": path}), patch.object(plugin, "systemctl", side_effect=systemctl):
                plugin.start_for_apply(root, unit)
            self.assertFalse(override.exists())
            self.assertNotIn("--no-restore", unit.read_text())
            self.assertEqual(calls, ["is-active", "daemon-reload", "start", "daemon-reload"])

    def test_refuses_unrecognized_installation(self):
        with tempfile.TemporaryDirectory() as path:
            root = Path(path) / "unmanaged"
            root.mkdir()
            with self.assertRaises(ValueError):
                plugin.check_managed(root, Path(path) / plugin.UNIT)

    def test_systemd_path_escaping(self):
        text = plugin.unit_text(Path('/home/user/name "100% $PATH"/wallpaper.AppImage'))
        self.assertIn('100%% $$PATH', text)
        self.assertIn('\\"', text)
        with self.assertRaises(ValueError):
            plugin.unit_text(Path("/home/user/invalid\npath"))


if __name__ == "__main__":
    unittest.main()
