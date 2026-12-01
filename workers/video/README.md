# Typhon native video worker

The video backend is part of Typhon, not a separately installed Astrea plugin.
The decoder runs in a subprocess and feeds the compositor's direct producer host.
No Waywallen daemon, database, Qt UI or CEF process is necessary.

The current qualification build reuses the signed v0.6.3 Waywallen video
renderer (upstream tag object a433861a0e552148875feef73e664797cbc379be)
from the locally signed Astrea provider release 0.4.2+astrea.1. It copies only
the decoder and its verified shared-library closure into an independent
directory. It does **not** depend on a plugin installed at runtime.

```sh
python3 workers/video/package.py --bundle /path/to/signed-bundle \
  --publisher-key /path/to/trusted-publisher.pem --output /path/to/worker
```

Install the resulting directory alongside Typhon or configure the absolute
launcher path through TYPHON_WALLPAPER_VIDEO_WORKER. Source builds and release
distribution (including third-party dependency license notices) remain to be
qualified; this is an internal qualification artifact, not a release package.
The video renderer source is upstream MIT code, and the original FFmpeg and
other library licenses still apply.

The host protocol is upstream Wallframe producer IPC v3 / spawn ABI v10.
The generated Rust codec derives from the exact v0.6.3 XML schema using
upstream tools/wayproto-gen. See the MIT notice next to the codec.
