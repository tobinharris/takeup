#!/usr/bin/env bash
#
# Build a throwaway, anonymized TASCAM MTR card layout for safe testing.
#
# Point the app (or the CLI) at the generated MTR folder instead of a real card,
# so apply / undo / re-time can be exercised without risking real recordings.
#
# Tracks are *device-shaped* WAVs (make_wav.py): empty slots are faithful
# 5548-byte Model-12 templates, "recorded" slots carry real 24-bit/44.1k mono
# audio. None of the bytes come from a real card — they are synthetic, so the
# song loads in the mixer AND a dropped WAV can be imported onto a slot (the
# template-splice needs a parseable 24-bit header to preserve), all on a
# throwaway card per the real-card-safety rule.
#
# Usage:
#   fixtures/make_fixture_card.sh [TARGET_DIR]
# Defaults to a fresh dir under $TMPDIR. Prints the MTR path to point the app at.
#
# Cases covered (one folder each): Ok, NeedsRename, Dual, Empty, Ambiguous —
# the same real-world shapes the core's unit tests encode on the in-memory FS.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkwav="$here/make_wav.py"   # emits device-shaped WAVs (empty 5548B / recorded PCM)

target="${1:-$(mktemp -d "${TMPDIR:-/tmp}/tascam_fixture.XXXXXX")}"
mtr="$target/MTR"
rm -rf "$mtr"
mkdir -p "$mtr"

# lay_song FOLDER MIDDLE "REC_TRS" [MTIME]
#   REC_TRS: space-separated TR numbers that hold real audio; the rest are empty
#            5548-byte templates. Recorded tracks get a distinct tone per channel
#            (so auditioning them is audible), 1 second each to keep fixtures small.
#   MTIME:   optional touch -t stamp (YYYYMMDDhhmm) to drive recency ordering.
lay_song() {
  local folder="$1" middle="$2" rec="$3" mtime="${4:-}"
  mkdir -p "$folder"
  : > "$folder/song.sys"   # present on real cards; the scanner ignores it
  for tr in $(seq -w 1 12); do
    local n=$((10#$tr))
    local f="$folder/01_${middle}_TR${tr}.wav"
    local is_rec=0
    for r in $rec; do [ "$r" = "$n" ] && is_rec=1; done
    if [ "$is_rec" = 1 ]; then
      python3 "$mkwav" REC "$f" 1 "$((110 + n * 30))"   # tone rises with track no.
    else
      python3 "$mkwav" EMPTY "$f"
    fi
    [ -n "$mtime" ] && touch -t "$mtime" "$f"
  done
  [ -n "$mtime" ] && touch -t "$mtime" "$folder"
}

# Ok — tracks already match the folder name.
lay_song "$mtr/Two Can"        "Two Can"       "1 2 3 4 11 12" 202401150930

# NeedsRename — auto numeric name, folder already given a real name.
lay_song "$mtr/Lane"           "001015_0001"   "1 2 11 12"     202403021400

# Dual — real audio under the old name PLUS empty placeholders already renamed.
lay_song "$mtr/Robber"         "001031_0001"   "1 2 3 11 12"   202406101015
lay_song "$mtr/Robber"         "Robber"        ""              202406101015  # placeholders

# Empty — a folder with no track WAVs at all.
mkdir -p "$mtr/Empty Take"; : > "$mtr/Empty Take/song.sys"

# Ambiguous — two different old names present; the tool must refuse to guess.
lay_song "$mtr/Messy"          "takeone"       "1"             202402010800
lay_song "$mtr/Messy"          "taketwo"       "1"             202402010800

echo "Fixture card ready. Point the app's 'MTR folder' at:"
echo "  $mtr"
