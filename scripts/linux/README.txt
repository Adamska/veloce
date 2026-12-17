Veloce for Linux (x86_64)
=========================

Run it directly:

    ./veloce
    ./veloce /path/to/video.mkv

Or install it for your user (application menu entry, icon, "Open With" for media files):

    ./install.sh

Requirements
------------
- A 64-bit x86 Linux released since 2022 (glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+,
  Fedora 36+, Mint 21+, Pop!_OS 22.04+, Arch, ...).
- A GPU driver with Vulkan or OpenGL ES 3 (Mesa, NVIDIA or AMD drivers all qualify).
- ALSA, PipeWire or PulseAudio for sound (libasound2 is installed on every desktop distribution).
- The file chooser uses the desktop portal (xdg-desktop-portal), present on GNOME, KDE and most
  other desktops. Drag and drop works everywhere.

FFmpeg is built in, nothing else needs to be installed. Video is decoded on the CPU, or with
NVDEC on NVIDIA GPUs. VAAPI (Intel and AMD hardware decoding) is not included in this build.

Subtitle sync listens to the dialogue with a speech model (57 MB), downloaded once with curl or
wget into ~/.local/share/veloce/models the first time a subtitle file is loaded. That needs a
processor with AVX2 (most made since 2015); on older ones subtitles are synced by timing only.

Shortcuts: Space play/pause, Left/Right jump 5 s (Shift for 30 s), [ and ] change speed,
Shift+[ and Shift+] by 0.05, Ctrl+O open a file, Shift+S sync the subtitles. Full list:
https://github.com/Adamska/veloce#getting-started

Settings, recent files and playback positions are kept in ~/.local/share/veloce.
The log is ~/.local/state/veloce/veloce.log (Ctrl+Shift+L opens its folder); please send it
along with any bug report.
To uninstall: rm ~/.local/bin/veloce ~/.local/share/applications/veloce.desktop
              ~/.local/share/icons/hicolor/256x256/apps/veloce.png
