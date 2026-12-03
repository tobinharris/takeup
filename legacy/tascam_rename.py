#!/usr/bin/env python3
"""
tascam_rename.py — Fix TASCAM Model track filenames to match their song folder.

Background
----------
Each song on a TASCAM Model card lives in its own folder under MTR/ and holds 12
track files named:

    01_<MIDDLE>_TR01.wav ... 01_<MIDDLE>_TR12.wav

The TASCAM "Audio File Manager" app renamed the song *folders* but in many cases
did NOT rename the <MIDDLE> part of the track files to match. This script makes
<MIDDLE> equal the folder name, e.g. for folder "Lane":

    01_001015_0001_TR01.wav  ->  01_Lane_TR01.wav

Three situations are handled per folder:
  * SIMPLE   — tracks use an old name; renamed to the folder name.
  * OK       — tracks already match the folder name; left untouched.
  * DUAL     — folder contains BOTH the real audio (old name) AND a full set of
               already-correctly-named placeholder files (typically empty/silent,
               ~5548 bytes from a botched rename). The placeholders are moved into
               a backup folder, then the real audio is renamed into place.

Files on the card are usually locked (macOS `uchg` immutable flag). The script
clears the lock to make changes and, by default, re-applies it to the renamed
files afterwards so they end up locked like the originals.

Safety
------
  * Dry-run by default. Nothing changes until you pass --apply.
  * Never overwrites an existing file during a rename.
  * song.sys and tempTr*.bin are never touched (they contain no track filenames).
  * On --apply, an undo script is written that reverses every action.

Usage
-----
    python3 tascam_rename.py                 # dry-run on /Volumes/TASCAM_M/MTR
    python3 tascam_rename.py --apply         # do it (writes an undo script)
    python3 tascam_rename.py --root /path    # use a different MTR path
    python3 tascam_rename.py --apply --no-relock   # leave files unlocked
"""

import argparse
import datetime as _dt
import os
import re
import shlex
import stat
import sys

DEFAULT_ROOT = "/Volumes/TASCAM_M/MTR"
BACKUP_DIRNAME = "_rename_backup"

# 01_<middle>_TR<nn>.wav  — middle may contain spaces and underscores.
TRACK_RE = re.compile(r"^(?P<prefix>01)_(?P<middle>.+)_(?P<tr>TR\d{2})\.wav$")


def is_locked(path):
    """True if the file has the macOS user-immutable (uchg) flag set."""
    try:
        return bool(os.stat(path).st_flags & stat.UF_IMMUTABLE)
    except (OSError, AttributeError):
        return False


def set_locked(path, locked):
    """Set or clear the uchg flag. Returns True on success."""
    try:
        flags = os.stat(path).st_flags
        if locked:
            flags |= stat.UF_IMMUTABLE
        else:
            flags &= ~stat.UF_IMMUTABLE
        os.chflags(path, flags)
        return True
    except (OSError, AttributeError) as e:
        print(f"    ! could not change lock on {path}: {e}", file=sys.stderr)
        return False


def scan_folder(folder):
    """
    Return a plan dict for one song folder:
      {status, folder, target, renames:[(src,dst,had_lock)], moves:[(src,dst,had_lock)], note}
    status in: ok, simple, dual, skip, empty
    """
    target = os.path.basename(folder)
    by_middle = {}  # middle -> list of (full_name, tr)
    for name in sorted(os.listdir(folder)):
        m = TRACK_RE.match(name)
        if not m:
            continue
        by_middle.setdefault(m.group("middle"), []).append((name, m.group("tr")))

    if not by_middle:
        return {"status": "empty", "folder": folder, "target": target,
                "renames": [], "moves": [], "note": "no 01_*_TRnn.wav files"}

    middles = list(by_middle)

    # Already correct: the only middle present equals the folder name.
    if middles == [target]:
        return {"status": "ok", "folder": folder, "target": target,
                "renames": [], "moves": [], "note": "tracks already match folder"}

    non_target = [mi for mi in middles if mi != target]

    # Ambiguous: more than one non-target name present — don't guess.
    if len(non_target) > 1:
        return {"status": "skip", "folder": folder, "target": target,
                "renames": [], "moves": [],
                "note": f"multiple old names present: {non_target!r} — skipped, handle by hand"}

    old_middle = non_target[0]
    renames, moves = [], []

    # DUAL: folder already has a set named after itself (placeholders) + real audio.
    if target in by_middle:
        backup = os.path.join(folder, BACKUP_DIRNAME)
        for name, _tr in by_middle[target]:
            src = os.path.join(folder, name)
            moves.append((src, os.path.join(backup, name), is_locked(src)))
        for name, tr in by_middle[old_middle]:
            src = os.path.join(folder, name)
            dst = os.path.join(folder, f"01_{target}_{tr}.wav")
            renames.append((src, dst, is_locked(src)))
        total = sum(os.path.getsize(os.path.join(folder, n)) for n, _ in by_middle[target])
        return {"status": "dual", "folder": folder, "target": target,
                "renames": renames, "moves": moves,
                "note": f"moving {len(moves)} placeholder files aside "
                        f"({total} bytes total) then renaming real audio"}

    # SIMPLE: one old name, rename each track to the folder name.
    for name, tr in by_middle[old_middle]:
        src = os.path.join(folder, name)
        dst = os.path.join(folder, f"01_{target}_{tr}.wav")
        if os.path.exists(dst):
            return {"status": "skip", "folder": folder, "target": target,
                    "renames": [], "moves": [],
                    "note": f"target {os.path.basename(dst)} already exists — skipped"}
        renames.append((src, dst, is_locked(src)))
    return {"status": "simple", "folder": folder, "target": target,
            "renames": renames, "moves": moves,
            "note": f"rename {len(renames)} tracks from {old_middle!r}"}


def human(plan):
    s = plan["status"]
    tag = {"ok": "OK   ", "simple": "RENAME", "dual": "DUAL ",
           "skip": "SKIP ", "empty": "EMPTY"}[s]
    print(f"[{tag}] {os.path.basename(plan['folder'])}  — {plan['note']}")
    for src, dst, _ in plan["moves"]:
        print(f"         move   {os.path.basename(src)}  ->  {BACKUP_DIRNAME}/")
    for src, dst, _ in plan["renames"]:
        print(f"         rename {os.path.basename(src)}  ->  {os.path.basename(dst)}")


def apply_plan(plan, relock, undo_lines):
    """Execute one folder's plan. Append reversing commands to undo_lines.

    Undo must reverse the apply order: within a folder we move placeholders
    aside (1) then rename the real tracks into place (2). Rolling back therefore
    has to undo the renames FIRST (freeing the folder-name slots), THEN restore
    the placeholders into them. So we emit the rename-undo block before the
    placeholder-restore block.
    """
    folder = plan["folder"]
    undo_rename, undo_move = [], []

    # 1) Move placeholder files into the backup dir.
    if plan["moves"]:
        backup = os.path.join(folder, BACKUP_DIRNAME)
        os.makedirs(backup, exist_ok=True)
        undo_move.append(f"# {os.path.basename(folder)}: restore placeholders")
        for src, dst, had_lock in plan["moves"]:
            if had_lock:
                set_locked(src, False)
            os.rename(src, dst)
            # undo: move back (and re-lock if it was locked)
            undo_move.append(f"mv -n {shlex.quote(dst)} {shlex.quote(src)}")
            if had_lock:
                undo_move.append(f"chflags uchg {shlex.quote(src)}")

    # 2) Rename the real tracks into place.
    if plan["renames"]:
        undo_rename.append(f"# {os.path.basename(folder)}: undo renames")
        for src, dst, had_lock in plan["renames"]:
            if had_lock:
                set_locked(src, False)
            os.rename(src, dst)
            if relock:
                set_locked(dst, True)
            # undo: unlock dst, move back to src, restore original lock state
            if relock:
                undo_rename.append(f"chflags nouchg {shlex.quote(dst)}")
            undo_rename.append(f"mv -n {shlex.quote(dst)} {shlex.quote(src)}")
            if had_lock:
                undo_rename.append(f"chflags uchg {shlex.quote(src)}")

    # Emit rename-undo first, then placeholder-restore (reverse of apply order).
    undo_lines.extend(undo_rename)
    undo_lines.extend(undo_move)


def main():
    ap = argparse.ArgumentParser(description="Rename TASCAM Model track files to match their folder.")
    ap.add_argument("--root", default=DEFAULT_ROOT, help=f"MTR path (default: {DEFAULT_ROOT})")
    ap.add_argument("--apply", action="store_true", help="actually make changes (default: dry-run)")
    ap.add_argument("--no-relock", action="store_true", help="leave renamed files unlocked")
    ap.add_argument("--undo-dir", default=os.path.dirname(os.path.abspath(__file__)),
                    help="where to write the undo script (default: next to this script)")
    args = ap.parse_args()

    root = args.root
    if not os.path.isdir(root):
        print(f"error: root not found: {root}", file=sys.stderr)
        sys.exit(2)

    folders = sorted(
        os.path.join(root, d) for d in os.listdir(root)
        if os.path.isdir(os.path.join(root, d)) and not d.startswith(".")
    )

    plans = [scan_folder(f) for f in folders]

    print(f"Scanning: {root}\n")
    for p in plans:
        human(p)

    changing = [p for p in plans if p["renames"] or p["moves"]]
    n_ren = sum(len(p["renames"]) for p in plans)
    n_mov = sum(len(p["moves"]) for p in plans)
    print(f"\nSummary: {len(changing)} folder(s) to change — "
          f"{n_ren} file rename(s), {n_mov} placeholder move(s).")
    skipped = [p for p in plans if p["status"] == "skip"]
    if skipped:
        print(f"         {len(skipped)} folder(s) skipped (see SKIP lines above).")

    if not args.apply:
        print("\nDRY RUN — nothing changed. Re-run with --apply to perform the renames.")
        return

    if not changing:
        print("\nNothing to do.")
        return

    relock = not args.no_relock
    stamp = _dt.datetime.now().strftime("%Y%m%d_%H%M%S")
    undo_path = os.path.join(args.undo_dir, f"tascam_undo_{stamp}.sh")
    undo_lines = [
        "#!/bin/bash",
        "# Undo script generated by tascam_rename.py",
        f"# Reverses changes made at {stamp} under: {root}",
        "set -e",
        "",
    ]

    print(f"\nApplying changes (re-lock renamed files: {relock}) ...\n")
    for p in changing:
        apply_plan(p, relock, undo_lines)
        print(f"  done: {os.path.basename(p['folder'])}")

    undo_lines.append("")
    undo_lines.append('echo "Undo complete."')
    with open(undo_path, "w") as fh:
        fh.write("\n".join(undo_lines) + "\n")
    os.chmod(undo_path, 0o755)

    print(f"\nDone. Undo script written to:\n  {undo_path}")
    print(f"Run it to roll everything back:\n  bash {shlex.quote(undo_path)}")


if __name__ == "__main__":
    main()
