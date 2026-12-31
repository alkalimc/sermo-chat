"""Combine a voice draft with facts and attributed examples from the current folio."""

import json
import sqlite3

from .evidence import Material
from .generator import Generator
from .material import HOST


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
