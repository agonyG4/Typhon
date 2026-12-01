#!/usr/bin/env python3
"""Create an independent Typhon video worker from the signed, pinned provider release.

This temporary binary packaging path intentionally excludes the Waywallen daemon,
CEF, Qt, the catalog and plugin manifests. No dependency on a registered plugin.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

SOURCE_VERSION = "0.4.2+astrea.1"
VIDEO_HASH = "5c6eb929be9e2ab58fa960900d1ae4c69098c3e0d6a9f96512bbb27bc7b6c050"
LIBS = (
    "libwaywallen-bridge.so", "libavcodec.so.61", "libavformat.so.61",
    "libavutil.so.59", "libswresample.so.5", "libswscale.so.8",
    "libva.so.2", "libva-drm.so.2", "libstdc++.so.6", "libiconv.so.2",
    "libdav1d.so.7", "libjxl.so.0.13", "libjxl_threads.so.0.13",
    "libjxl_cms.so.0.13", "libhwy.so.1", "libbrotlidec.so.1",
    "libbrotlienc.so.1", "libbrotlicommon.so.1",
)
LAUNCHER = """#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
# Keep the private FFmpeg/bridge dependencies confined to this subprocess.
LD_LIBRARY_PATH="$dir/lib" exec "$dir/typhon-video-worker.bin" "$@"
"""

def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()

def copy_verified(root, assets, relative, dst, expected=None):
    src = root / "assets" / relative
    item = assets.get(relative)
    if not item or not src.is_file() or src.is_symlink():
        raise ValueError(f"missing regular signed asset: {relative}")
    actual = digest(src)
    if actual != item["sha256"] or (expected is not None and actual != expected):
        raise ValueError(f"asset hash mismatch: {relative}")
    shutil.copyfile(src, dst)
    dst.chmod(0o755 if item["executable"] else 0o644)

def package(bundle, key, destination):
    if destination.exists():
        raise FileExistsError(f"refusing to overwrite {destination}")
    manifest = bundle / "manifest.json"
    subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(key),
                    "-signature", str(bundle / "manifest.sig"), str(manifest)],
                   check=True)
    metadata = json.loads(manifest.read_bytes())
    if metadata["id"] != "org.astrea.wallpaper.provider" or metadata["version"] != SOURCE_VERSION:
        raise ValueError("unsupported upstream provider release")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".typhon-video-", dir=destination.parent) as tmp:
        stage = Path(tmp) / "package"
        stage.mkdir(mode=0o755)
        (stage / "lib").mkdir()
        copy_verified(bundle, metadata["assets"], "native/usr/bin/waywallen-video-renderer",
                      stage / "typhon-video-worker.bin", VIDEO_HASH)
        for lib in LIBS:
            copy_verified(bundle, metadata["assets"], f"native/usr/lib/{lib}", stage / "lib" / lib)
        (stage / "typhon-video-worker").write_text(LAUNCHER)
        (stage / "typhon-video-worker").chmod(0o755)
        # Preserve source and asset provenance for future source-based packaging.
        shutil.copyfile(manifest, stage / "source-manifest.json")
        shutil.copyfile(bundle / "manifest.sig", stage / "source-manifest.sig")
        shutil.copyfile(Path(__file__).with_name("LICENSE-MIT"), stage / "LICENSE-MIT")
        env = dict(os.environ, LD_LIBRARY_PATH=str(stage / "lib"))
        result = subprocess.run(["ldd", str(stage / "typhon-video-worker.bin")],
                                env=env, text=True, capture_output=True, check=True)
        if "not found" in result.stdout:
            raise ValueError(result.stdout)
        stage.rename(destination)
    print(f"Video worker: {destination / 'typhon-video-worker'}")

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", required=True, type=Path)
    parser.add_argument("--publisher-key", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    package(args.bundle.resolve(), args.publisher_key.resolve(), args.output.absolute())
