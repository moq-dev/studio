#!/usr/bin/env bash
# Check a packaged smoke test's recording of `clip.mkv` with FFmpeg: it
# decodes without errors, its picture is not all black and changes, as the
# clip's test pattern does over the empty scene, and its sound holds the
# clip's 440 Hz tone.
set -euo pipefail

mp4=$1

fail() {
    echo "the recording $mp4: $1" >&2
    exit 1
}

errors=$(ffmpeg -nostdin -hide_banner -v error -i "$mp4" -f null - 2>&1) || fail "does not decode: $errors"
[[ -z $errors ]] || fail "decodes with errors: $errors"
streams=$(ffprobe -v error -show_entries stream=codec_type -of csv=p=0 "$mp4")
[[ $streams == *video* ]] || fail "has no picture"
[[ $streams == *audio* ]] || fail "has no sound"

# The brightest pixel of the brightest frame: the empty scene is black, at
# most 16 in limited range, and the test pattern holds white.
brightest=$(ffmpeg -nostdin -hide_banner -v error -i "$mp4" -map 0:v:0 \
    -vf signalstats,metadata=print:key=lavfi.signalstats.YMAX:file=- -f null - |
    sed -n 's/^lavfi.signalstats.YMAX=//p' | sort -n | tail -n1)
((${brightest:-0} > 128)) || fail "its picture is black (brightest ${brightest:-none})"

# Black alone draws one picture, and the clip's pattern moves every frame.
pictures=$(ffmpeg -nostdin -hide_banner -v error -i "$mp4" -map 0:v:0 -f framemd5 - |
    awk -F, '!/^#/ { print $NF }' | sort -u | wc -l | tr -d " ")
((pictures > 2)) || fail "its picture never changes ($pictures distinct frames)"

# The sound's level near 440 Hz, and above 1 kHz, where a pure tone has
# none: a tone, not silence or noise. A band of digital silence reads -999.
level() {
    ffmpeg -nostdin -hide_banner -i "$mp4" -map 0:a:0 -af "$1,volumedetect" -f null - 2>&1 |
        sed -n 's/.*mean_volume: \(-\{0,1\}[0-9.]*\) dB/\1/p; s/.*mean_volume: -inf dB/-999/p'
}
tone=$(level bandpass=f=440:width_type=q:w=10) || fail "cannot measure its sound near 440 Hz"
rest=$(level highpass=f=1000,highpass=f=1000,highpass=f=1000) || fail "cannot measure its sound above 1 kHz"
[[ -n $tone && -n $rest ]] || fail "has no sound level"
awk -v tone="$tone" -v rest="$rest" 'BEGIN { exit !(tone > -50 && tone > rest + 20) }' ||
    fail "holds no 440 Hz tone (${tone} dB at 440 Hz, ${rest} dB above 1 kHz)"
echo "the recording holds a changing picture (brightest $brightest, $pictures distinct frames) and the tone ($tone dB, $rest dB above 1 kHz)"
