"""C04 read-only demo date and match association review. Python 3.10+."""
import argparse
from collections import defaultdict
from datetime import datetime, timezone, timedelta
import hashlib
import json
from pathlib import Path
import re


def offset(value):
    if not re.fullmatch(r"[+-](?:0\d|1\d|2[0-3]):[0-5]\d", value) or value == "-00:00":
        raise ValueError("Use an explicit UTC offset such as +00:00 or -03:00")
    delta = timedelta(hours=int(value[1:3]), minutes=int(value[4:]))
    return timezone(delta if value.startswith("+") else -delta)


def associations(rows):
    result = defaultdict(list)
    for digest, kind, name, season, when, source in rows:
        if not re.fullmatch(r"[0-9a-fA-F]{64}", digest):
            raise ValueError("Expected the full SHA-256 from --identify")
        if kind not in ("match", "scrim") or not name.strip() or not source.strip():
            raise ValueError("Supply match or scrim, an event name and a verification source")
        if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d\d:\d\d", when):
            raise ValueError("Match time needs YYYY-MM-DDTHH:MM:SS and signed UTC offset")
        offset(when[-6:])
        event = dict(kind=kind, name=name, season=None if season == "-" else season,
                     start=datetime.fromisoformat(when).isoformat(), source=source)
        if event not in result[digest.lower()]:
            result[digest.lower()].append(event)
    return result


def review(path, links, zone=None, identify=False):
    if path.suffix.lower() != ".dem":
        raise ValueError(f"Expected a .dem file, got {path}")
    stat = path.stat()
    digest = None
    if identify or links:
        if not stat.st_size:
            raise ValueError(f"Cannot associate empty demo {path}")
        sha = hashlib.sha256()
        with path.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                sha.update(block)
        after = path.stat()
        if (stat.st_size, stat.st_mtime_ns, stat.st_ino) != (after.st_size, after.st_mtime_ns, after.st_ino):
            raise ValueError(f"File changed while hashing {path}")
        digest = sha.hexdigest()

    modified = datetime.fromtimestamp(stat.st_mtime, timezone.utc)
    events = links.get(digest, [])
    inferred = None
    warnings = []
    if re.fullmatch(r"\d{4}-\d\d-\d\d_\d\d-\d\d-\d\d", path.stem):
        try:
            inferred = datetime.strptime(path.stem, "%Y-%m-%d_%H-%M-%S").replace(tzinfo=zone)
        except ValueError:
            warnings.append("invalid_filename_timestamp")

    if len({(e["kind"], e["name"], e["season"], e["start"]) for e in events}) > 1:
        warnings.append("conflicting_associations")
    for event in events:
        start = datetime.fromisoformat(event["start"])
        if modified < start:
            warnings.append("modified_before_match")
        if inferred:
            local = start.astimezone(zone) if zone else start
            if inferred.date() != local.date():
                warnings.append("different_calendar_dates" if zone else "possible_date_conflict_unknown_zone")
    if inferred and zone and modified < inferred:
        warnings.append("modified_before_filename_time")

    status = "uncertain" if warnings else "user_verified" if events else "inferred" if inferred else "unknown"
    return dict(path=str(path), sha256=digest, modified_utc=modified.isoformat(),
                filename_time=inferred.isoformat() if inferred else None,
                filename_zone="explicit_offset" if zone else "unknown",
                associations=events, status=status, warnings=sorted(set(warnings)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", type=Path, nargs="+", help="Demo files or flat demo folders")
    parser.add_argument("--filename-offset", help="Recording clock offset, e.g. --filename-offset=-03:00")
    parser.add_argument("--identify", action="store_true", help="Read each file to compute SHA-256")
    parser.add_argument("--associate", nargs=6, action="append", default=[],
                        metavar=("SHA256", "KIND", "NAME", "SEASON", "START", "SOURCE"),
                        help="Add a user-verified association for this run. Implies --identify")
    args = parser.parse_args()
    try:
        zone = offset(args.filename_offset) if args.filename_offset is not None else None
        links = associations(args.associate)
        paths = []
        for path in args.paths:
            if path.is_dir():
                paths.extend(sorted(p for p in path.iterdir() if p.suffix.lower() == ".dem" and p.is_file()))
            else:
                paths.append(path)
        if not paths:
            parser.error("No demo files found")
        results = [review(p, links, zone, args.identify) for p in dict.fromkeys(paths)]
        missing = links.keys() - {r["sha256"] for r in results}
        if missing:
            parser.error("No matching file for " + ", ".join(sorted(missing)))
    except (OSError, ValueError, OverflowError) as error:
        parser.error(str(error))
    for row in results:
        print(json.dumps(row, sort_keys=True))


if __name__ == "__main__":
    main()
