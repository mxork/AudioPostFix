AudioPostFix @VERSION@

Cleans up voice recordings: noise, reverb, hum, clicks, tone and level.

Start AudioPostFix and choose a recording. audiopostfix-cli does the same in a terminal:

    ./audiopostfix-cli talk.m4a talk-clean.m4a
    ./audiopostfix-cli --help

Needs a 64-bit system with glibc @GLIBC@ or newer, and ALSA.
Saving anything but wav needs ffmpeg, from your distribution.

AudioPostFix is under GPL-3.0-or-later. Source: https://github.com/mxork/AudioPostFix
Licenses are in the licenses folder.
