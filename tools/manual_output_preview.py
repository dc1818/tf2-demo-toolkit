"""Read-only C06/R04 proposal. No output is ever marked recorded."""
import argparse
import hashlib
import json
import re
from pathlib import Path, PureWindowsPath as Win

FORMATS = {"MP4 - Standard": "mp4", "MP4 - Compatible": "mp4", "MP4 - Lossless": "mp4",
           "MOV - DNxHR": "mov", "AVI - Raw": "avi",
           "TGA Image Sequence": "tga", "JPG Image Sequence": "jpg"}
CAMERA = "__camera_path.xml"


def populated(row, *names):
    return all(isinstance(row.get(k), str) and row[k].strip() for k in names)


def ticks(row, start, end):
    return (type(row.get(start)) is int and type(row.get(end)) is int
            and 0 <= row[start] < row[end])


def classify(row):
    """Identify source schema independently of the media or completion state."""
    if not isinstance(row, dict):
        return "unknown"
    manual = (row.get("schema_version") == 7
              and populated(row, "candidate_id", "demo_file", "output_directory",
                            "campath_file", "telemetry_log")
              and ticks(row, "start_tick", "end_tick")
              and Win(row["campath_file"]).parent == Win(row["output_directory"])
              and Win(row["campath_file"]).name.endswith(CAMERA))
    batch = (populated(row, "candidate_id", "recording_key", "output_path",
                       "output_fingerprint", "demo_signature")
             and re.fullmatch("[0-9a-f]{64}", row["recording_key"])
             and ticks(row, "clip_start_tick", "clip_end_tick")
             and (populated(row, "completed_utc") or populated(row, "recorded_utc")))
    if manual and "recording_key" not in row and "output_path" not in row:
        kind = "manual"
    elif batch and "campath_file" not in row and "schema_version" not in row:
        kind = "automatic"
    else:
        return "unknown"
    return kind if row.get("recording_kind", kind) == kind else "unknown"


def inventory(root):
    """Reserve even empty files or folders, including stale metadata."""
    reserved = set()
    for folder in ("Videos/Manual HLAE", "Manual Sessions"):
        directory = root / folder
        if directory.exists():
            reserved.update(Win(folder) / item.name for item in directory.iterdir())
    return reserved


def plan(session, fmt, count, reserved):
    if classify(session) != "manual" or fmt not in FORMATS or not 1 <= count <= 9999:
        raise ValueError("Expected Director v7, a supported format and 1 to 9999 takes")
    ext = FORMATS[fmt]
    sequence = ext in ("jpg", "tga")
    demo = Win(session["demo_file"]).stem
    slug = re.sub("[^a-zA-Z0-9_-]+", "_", demo).strip("_")[:40] or "demo"
    identity = [session[k] for k in ("candidate_id", "demo_file", "start_tick",
                                     "end_tick", "campath_file")]
    digest = hashlib.sha256(json.dumps(identity).encode()).hexdigest()[:12]
    base = f"manual_{slug}_t{session['start_tick']}_{digest}"
    retry = 1
    while True:
        stem = base if retry == 1 else f"{base}_{retry}"
        support = Win("Manual Sessions") / stem
        suffix = f"__{ext}_sequence" if sequence else "." + ext
        paths = [Win("Videos/Manual HLAE") / f"{stem}__take_{i:02d}{suffix}"
                 for i in range(1, count + 1)]
        if support not in reserved and reserved.isdisjoint(paths):
            break
        retry += 1
    reserved.update([support, *paths])
    return dict(recording_kind="manual", candidate_id=session["candidate_id"],
                recording_format=fmt, artifact="sequence_directory" if sequence else "video",
                takes=[str(p) for p in paths],
                support={name: str(support / name) for name in
                         ("director_session.json", "camera_path.xml", "recording.log")})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="existing recording output root")
    parser.add_argument("--session", type=Path, action="append", default=[])
    parser.add_argument("--index", type=Path, help="recorded_clip_index.ndjson")
    parser.add_argument("--format", choices=FORMATS, default="MP4 - Standard")
    parser.add_argument("--takes", type=int, default=1)
    args = parser.parse_args()
    if not args.root.is_dir() or not (args.session or args.index):
        parser.error("Supply an existing root and --session or --index")
    reserved = inventory(args.root)
    report = {"preview_only": True, "sessions": [], "index_counts": {}}
    if args.index:
        with args.index.open("rb") as source:
            for line in source:
                try:
                    kind = classify(json.loads(line))
                except (ValueError, RecursionError):
                    kind = "unknown"
                counts = report["index_counts"]
                counts[kind] = counts.get(kind, 0) + 1
    for path in args.session:
        row = json.loads(path.read_text(encoding="utf-8-sig"))
        report["sessions"].append(plan(row, args.format, args.takes, reserved))
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
