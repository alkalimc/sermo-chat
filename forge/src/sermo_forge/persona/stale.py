"""Which personas were written from material that has since changed.

A reply's raw cache entry records its `source`: the ids of the units whose text was sent
and the ids of every unit that could have been (before the budget). Unit ids are content
hashes, so after a sync and rebuild the two sets can be compared with the new folio
without a network call:

* stale: a unit used for this subject disappeared or lost its attribution.
* new material only: every sent unit is still there, but units now attributed to the
  person were not before. Weaker, since the budget may never have picked them up, so it
  is listed apart.
* never generated: no cache entry and the person has material.
* no record: an entry written before sources were recorded; nothing to compare.

Entries of an older generator version are only counted: a normal run regenerates them.
Regeneration stays a choice: `forge persona --stale` lists, `--regenerate` calls again
for the stale ones only.
"""

from __future__ import annotations

import sqlite3
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from pathlib import Path

from .generator import Generator
from .material import HOST, Material, Source
from .params import Persona
from .store import RawCache, SourceRecord

#: Budgets large enough to keep everything, so a material pass reports every unit.
_ALL = Persona(material_tokens=10**9, story_tokens=10**9)


def source_of(mat: Material) -> SourceRecord:
    sent = mat.prompt_units
    omitted = {uid: labels for uid, labels in mat.omitted.items() if uid in sent}
    signed = {uid: spans for uid, spans in mat.signed.items() if uid in sent}
    return {"sent": sorted(sent), "attributed": sorted(mat.attributed),
            **({"members": list(mat.members)} if mat.members else {}),
            **({"single_context": True} if mat.single_context_source else {}),
            **({"omitted": omitted} if omitted else {}), **({"signed": signed} if signed else {})}


def current_material(db: sqlite3.Connection, gen: Generator, sep: str
                     ) -> Callable[[str], Material]:
    """Material of a subject from the folio as it is now, unbudgeted. Token counts are
    not needed here, so none are taken."""
    return Source(db, gen, _ALL, lambda _t: 0, sep, attribution_only=True).read


@dataclass(frozen=True)
class Row:
    subject: str
    sent: int
    #: Sent units no longer in the folio.
    changed: int
    #: Units attributed now that were not when the persona was written.
    new: int


@dataclass
class Result:
    version: str
    stale: list[Row] = field(default_factory=list)
    new_only: list[Row] = field(default_factory=list)
    never: list[str] = field(default_factory=list)
    no_record: list[str] = field(default_factory=list)
    older_version: int = 0
    current: int = 0
    #: Existing rows that lost eligibility. The next write clears them offline.
    retired: list[str] = field(default_factory=list)

    @property
    def to_regenerate(self) -> list[str]:
        return [r.subject for r in self.stale]


def compare(source: object, material: Material) -> Row | None:
    """One attribution comparison for the audit and the restore path."""
    if not isinstance(source, dict) or not all(
        isinstance(source.get(field), list) and all(isinstance(uid, str) for uid in source[field])
        for field in ("sent", "attributed")
    ):
        return None
    sent, before = set(source["sent"]), set(source["attributed"])
    current = material.attributed
    omitted = source.get("omitted", {})
    signed = source.get("signed", {})
    if not isinstance(omitted, dict) or not isinstance(signed, dict):
        return None
    # The chunk id is unchanged when another voice in the same turn is
    # reattributed. Compare only affected units that the model actually saw.
    # A change of speaker grouping changes the interpretation of every
    # previously supplied passage, even when no unit id has changed.
    changed = sent - current
    if (source.get("members", []) != list(material.members)
            or source.get("single_context", False) != material.single_context_source):
        changed.update(sent)
    if omitted or material.omitted:
        changed.update(uid for uid in sent if omitted.get(uid) != material.omitted.get(uid))
    if signed or material.signed:
        changed.update(uid for uid in sent if signed.get(uid) != material.signed.get(uid))
    return Row(material.subject, len(sent), len(changed), len(current - before))


def check(db: sqlite3.Connection, cache: RawCache, version: str, subjects: Iterable[str],
          material_of: Callable[[str], Material], *, host_version: str | None = None) -> Result:
    res = Result(version=version)
    for subject in subjects:
        entry = cache.entry(subject)
        if entry is None:
            if not material_of(subject).empty:
                res.never.append(subject)
            continue
        expected = host_version if subject == HOST and host_version else version
        if entry.get("generator_version") != expected:
            res.older_version += 1
            continue
        source = entry.get("source")
        row = compare(source, material_of(subject))
        if row is None:
            res.no_record.append(subject)
            continue
        if row.changed:
            res.stale.append(row)
        elif row.new:
            res.new_only.append(row)
        else:
            res.current += 1
    return res


def _table(rows: list[Row]) -> list[str]:
    out = ["| subject | sent units | changed or removed | new units |", "| --- | ---: | ---: | ---: |"]
    out += [f"| {r.subject} | {r.sent} | {r.changed} | {r.new} |"
            for r in sorted(rows, key=lambda r: (-r.changed, -r.new, r.subject))]
    return out


def markdown(res: Result) -> str:
    out = [
        "# forge persona --stale", "",
        f"- generator version: `{res.version}`",
        f"- stale: {len(res.stale)} · new material only: {len(res.new_only)} · "
        f"never generated: {len(res.never)} · no source record: {len(res.no_record)} · "
        f"up to date: {res.current}",
        f"- written by an older generator version (a normal run regenerates them): "
        f"{res.older_version}", "",
        "## Stale", "",
        "A source unit disappeared or is no longer attributed to this speaker. "
        "`forge persona --stale --regenerate` calls the endpoint again for these.", "",
    ]
    out += _table(res.stale) if res.stale else ["None."]
    if res.retired:
        out += ["", "## No longer eligible", "",
                "With --regenerate these stored voices are removed without a model call.", ""]
        out += [f"- {s}" for s in res.retired]
    out += ["", "## New material only", "",
            "Every sent unit is unchanged; units attributed to the person now were not "
            "when the persona was written. Regenerate one with "
            "`forge persona --only <subject> --force`.", ""]
    out += _table(res.new_only) if res.new_only else ["None."]
    out += ["", "## Never generated", ""]
    out += [f"- {s}" for s in res.never] or ["None."]
    out += ["", "## No source record", "",
            "Written before sources were recorded; they cannot be compared.", ""]
    out += [f"- {s}" for s in res.no_record] or ["None."]
    return "\n".join(out) + "\n"


def write(res: Result, root: Path) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    path = root / "STALE.md"
    path.write_text(markdown(res), encoding="utf-8")
    return path
