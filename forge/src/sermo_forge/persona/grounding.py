"""Combine a voice draft with facts and attributed examples from the current folio."""

import json
import sqlite3

from .evidence import Material
from .generator import Generator
from .material import HOST


def review_passages(material: Material, anchors: object) -> list[dict[str, str]]:
    """Resolve a small set of literal draft fragments against attributed speech only.

    Ambiguous or invented fragments supply no evidence. Only source text is
    carried into the review. The editor cannot set the shipped example lines.
    """
    if not isinstance(anchors, list):
        return []
    wanted = dict.fromkeys(a.strip() for a in anchors[:8]
                           if isinstance(a, str) and 4 <= len(a.strip()) <= 48)
    if not wanted:
        return []
    sources = [(i.form_page, i.title, "", i.text) for i in material.items if i.kind == "voice"]
    sources.extend((s.form_page, s.scene, s.before, s.text) for s in material.story)
    result: list[dict[str, str]] = []
    room = 680
    for fragment in wanted:
        matches = [s for s in sources if fragment in s[-1]]
        if len(matches) != 1:
            continue
        form, scene, before, line = matches[0]
        if len(line) > 180 or len(before) > 120:
            continue
        row = dict(speaker=form, scene=scene, before=before, speech=line)
        size = sum(map(len, row.values()))
        if size <= room and row not in result:
            result.append(row)
            room -= size
    return result


def references(material: Material) -> list[str]:
    return [f"[{ex.form_page}] {ex.text}" if ex.form_page in material.members else ex.text
            for ex in material.examples]


def identity_line(db: sqlite3.Connection, gen: Generator, subject: str, limit: int) -> str:
    row = db.execute(
        "SELECT display, facets FROM persons WHERE person_id=?", (subject,),
    ).fetchone()
    if row is None:
        return gen.host.names[0][:limit] if subject == HOST and gen.host and gen.host.names else subject
    facets = json.loads(row[1])
    excluded = {row[0], "", *gen.identity_omissions}
    values = (str(facets[key]).strip() for key in gen.identity_fields if facets.get(key))
    fields = list(dict.fromkeys(value for value in values if value not in excluded))
    return (" · ".join(fields) or row[0])[:limit]


def assemble(db: sqlite3.Connection, gen: Generator, subject: str, output: dict, lines: list[str],
             material: Material | None, limit: int) -> tuple[dict, list[str]]:
    """Local identity and exact speech take precedence over both drafts and cached rows."""
    corrected = gen.corrected(subject, output)
    if gen.identity_fields and "capability_line" in gen.fields(subject == HOST):
        corrected = {**corrected, "capability_line": identity_line(db, gen, subject, limit)}
    return corrected, references(material) if material else gen.corrected_lines(subject, lines)
