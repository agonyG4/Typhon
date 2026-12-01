# Native wallpaper audio monitor

Optional separate PipeWire worker, built only when native audio response
is needed. The compositor does not link against PipeWire.

    ./build.sh /absolute/output/directory

Build requirements: C compiler, pkg-config, PipeWire development headers
and libraries. Place the resulting typhon-audio-monitor next to the
compositor executable or set TYPHON_WALLPAPER_AUDIO_WORKER to its absolute
path in a development session.

The monitor requests sink-output capture, 48 kHz stereo interleaved
float32le. It never selects the microphone. It writes bounded nonblocking
chunks to stdout (a pipe owned by the wallpaper host). The host starts it
only when the user enables audio response and a visible renderer subscribes,
shares one capture across subscribers and terminates it when the last
subscriber leaves. No audio recording or file output is implemented.
