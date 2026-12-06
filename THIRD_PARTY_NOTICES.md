# Third-party software bundled with MakerMon

## FFmpeg

MakerMon's installers include an `ffmpeg` executable, used to decode RTSP/ONVIF camera streams. MakerMon runs it as a separate program and does not link to it.

- License: GNU Lesser General Public License v2.1 or later (LGPL-2.1+). It is built without any GPL or non-free components. License text: https://ffmpeg.org/legal.html
- Source: the official release tarball named in [`scripts/ffmpeg.env`](scripts/ffmpeg.env), from https://ffmpeg.org/releases/ (signed by the FFmpeg release key, checked against the SHA-256 in that file).
- Build: [`scripts/build-ffmpeg.sh`](scripts/build-ffmpeg.sh) lists the exact `configure` options. No changes are made to the FFmpeg source.

You can replace the bundled binary with your own build of FFmpeg. It sits next to the MakerMon executable as `ffmpeg` (`ffmpeg.exe` on Windows; on macOS in `MakerMon.app/Contents/MacOS/`, where replacing it invalidates the app's code signature).
