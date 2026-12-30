# M50 Rushes

Opens the RAW clips that a Canon EOS M50 records with the camera module of
[m50-raw-video](https://github.com/bcarlsson/m50-raw-video), and turns them into finished video. For Linux. Not affiliated with Canon.

![The window with a clip open: the picture, waveform and histogram, and the adjustments](docs/screenshot.png)

Made for one person's own clips and shared as it is: don't expect support or regular updates.

    ./scripts/build.sh                       # needs only podman; makes build/m50-rushes
    ./build/m50-rushes                       # the window
    ./build/m50-rushes CLIP.MMR FOLDER ...
    ./build/m50-rushes export --exposure 0.5 CLIP.MMR OUT.mp4     # without the window; `help` shows all

- Opens `RAWnnnA.MMR`; `B` to `E` are found by themselves. Clips are only read. Exports never replace a file.
- Exports MP4 (H.264, or H.265 with 10 bits; by quality or with your own bitrate) and MOV (ProRes 422 LT, 422, 422 HQ, 4444), with sound.
  Needs `ffmpeg` on the computer.
- Exports CinemaDNG for grading elsewhere: a folder with a DNG per picture and the sound as WAV. The RAW values go in
  unchanged, compressed without loss or not at all; of the adjustments only the white balance goes along.
- ProRes can be flat, for grading elsewhere: ARRI LogC3 (Wide Gamut 3), Canon Log 3 (Cinema Gamut) or Sony S-Log3 (S-Gamut3.Cine).
  Of the adjustments only light and exposure go along; the file's name ends in the log's name. White lies well below the top
  of the log, because the camera has only about 3 stops above middle grey.
- The window shows a flat picture as the file will have it. Under it a waveform and a histogram (S), with a line where white lies that the camera
  itself has blown. "Show in picture" (C) paints what is lost: red in the camera, yellow only in this picture, blue black.
- An own LUT (`.cube`). The app brings the picture into the form the LUT expects: a finished Rec. 709 picture, ARRI LogC3 or
  Sony S-Log3, whichever it was made for.
- Where one or two colours are blown, they are worked out from the ones that are left, in the colour of the bright things nearby: a wall in lamp
  light stays yellow, a window white. Where all three are blown it is white. CinemaDNG has the RAW values as they are.
- 1920 x 1080 cuts 4 columns off each side of a Full HD clip (2000 x 1120). 4K clips keep their wide shape.
- White balance isn't stored in the clips: it is guessed. "Pick grey" takes it from a grey or white place in the picture.
- Adjustments are kept per clip in `~/.local/share/m50-rushes`, and found again when the clip has moved.
- Keys: Space plays, arrows step (Shift: a second), B shows the picture before the adjustments. A click shows every pixel.

Not there yet: a curve, film grain.

## Licences

Copyright 2026 Björn Carlsson, except for the parts named below.

GPL-3.0-or-later (`LICENSE`), because of librtprocess (`core/rtprocess`, version 0.12.0,
https://github.com/CarVac/librtprocess), which has the debayers AMaZE, RCD, LMMSE and IGV.
`core/cr3` is copied from m50-raw-video (`scripts/sync-core.sh ../m50-raw-video`), where it is GPL-2.0-or-later; it is partly
translated from LibRaw (https://github.com/LibRaw/LibRaw). `ffmpeg` isn't included.

ARRI, Sony and Canon are trademarks of their owners, named only to say which log a file is in.
