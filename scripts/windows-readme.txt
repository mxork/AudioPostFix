AudioPostFix @VERSION@

Cleans up voice recordings: noise, reverb, hum, clicks, tone and level.

1. Extract the whole folder. The programs need ffmpeg.exe beside them.
2. Start AudioPostFix.exe and choose a recording.

Windows may show "Windows protected your PC", because the program is not signed.
Choose "More info", then "Run anyway".

audiopostfix-cli.exe does the same from a command prompt:

    audiopostfix-cli.exe talk.m4a talk-clean.m4a
    audiopostfix-cli.exe --help

AudioPostFix is under GPL-3.0-or-later. Source: https://github.com/mxork/AudioPostFix
Licenses are in the licenses folder.
ffmpeg @FFMPEG@ is an unmodified build from https://www.gyan.dev/ffmpeg/builds
and its source is at https://ffmpeg.org.
