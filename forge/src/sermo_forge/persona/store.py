"""Where outputs go: the folio's `prompts` rows, and a raw cache beside the folio.

Rows: one per slot, all stamped with the generator version. A subject's slots are
replaced together in one transaction, so a subject is either fully written by one
version or not at all.

The raw cache (`<pack dir>/persona/raw/<subject>.json`) holds each subject's last approved reply
with its version. `forge build` creates the folio afresh, which drops every prompt row;
the cache lets the next `forge persona` restore rows for the same version without
calling the endpoint again.

The entry also holds the subject's example lines, so a rebuilt folio gets them back too.
Each entry also records what the reply was generated from (`source`: the ids of the units
whose text was sent, and of every unit that could have been), which `stale` compares with
a rebuilt folio.
"""

from __future__ import annotations

import hashlib
import json
import re
import sqlite3
from pathlib import Path
from typing import Any

from .generator import HOST_FIELDS

SourceRecord = dict[str, list[str] | dict[str, list[str]] | bool]

#: Output field -> prompts slot.
SLOTS = {
    "system_prompt": "system",
    "tone_rules": "tone",
    "capability_line": "capability",
    "in_world": "in_world",
    "meta": "meta",
}
FIELDS = {slot: name for name, slot in SLOTS.items()}
#: Not a generated field: the person's own lines, picked from the material (see
#: `material.select_examples`) and stored with the subject's other rows, one per line.
LINES = "lines"
RELATIONS = "relations.v1"


def tone_body(rules: list[str]) -> str:
    """One rule per line; a rule's own line breaks are folded so the split is exact."""
    return "\n".join(" ".join(r.split()) for r in rules)


def to_rows(output: dict[str, Any], fields: tuple[str, ...]) -> list[tuple[str, str]]:
    rows = []
    for name in fields:
        value = output[name]
        rows.append((SLOTS[name], tone_body(value) if name == "tone_rules" else value.strip()))
    return rows


def read(db: sqlite3.Connection, subject: str,
         fields: tuple[str, ...]) -> tuple[str, dict[str, Any]] | None:
    """(version, output) of a subject's stored rows, or None unless every slot is there
    and all of them carry one version."""
    rows = {slot: (body, version) for slot, body, version in db.execute(
        "SELECT slot, body, generator_version FROM prompts WHERE subject=?", (subject,))}
    wanted = [SLOTS[name] for name in fields]
    if not all(slot in rows for slot in wanted):
        return None
    versions = {rows[slot][1] for slot in wanted}
    if len(versions) != 1:
        return None
    output: dict[str, Any] = {}
    for slot in wanted:
        body = rows[slot][0]
        output[FIELDS[slot]] = [ln for ln in body.split("\n") if ln] if slot == "tone" else body
    return versions.pop(), output


def read_lines(db: sqlite3.Connection, subject: str) -> list[str]:
    row = db.execute("SELECT body FROM prompts WHERE subject=? AND slot=?",
                     (subject, LINES)).fetchone()
    return [ln for ln in row[0].split("\n") if ln] if row else []


def _has_extras(db: sqlite3.Connection) -> bool:
    return db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='prompt_extras'").fetchone() is not None


def read_relations(db: sqlite3.Connection, subject: str) -> str:
    if not _has_extras(db):
        return ""
    row = db.execute("SELECT body FROM prompt_extras WHERE subject=? AND slot=?", (subject, RELATIONS)).fetchone()
    return row[0] if row else ""


def _relations(db: sqlite3.Connection, subject: str, body: str) -> None:
    # The v2 prompts table has a closed slot vocabulary. Keep legacy clients
    # and folios usable, and update the optional index in the same transaction.
    if body:
        db.execute("CREATE TABLE IF NOT EXISTS prompt_extras (subject TEXT NOT NULL, "
                   "slot TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(subject, slot)) WITHOUT ROWID")
        db.execute("INSERT OR REPLACE INTO prompt_extras(subject,slot,body) VALUES(?,?,?)", (subject, RELATIONS, body))
    elif _has_extras(db):
        db.execute("DELETE FROM prompt_extras WHERE subject=? AND slot=?", (subject, RELATIONS))


def write(db: sqlite3.Connection, subject: str, output: dict[str, Any],
          fields: tuple[str, ...], version: str, lines: list[str] | None = None,
          *, relations: str = "") -> None:
    rows = to_rows(output, fields)
    if lines:
        rows.append((LINES, "\n".join(lines)))
    slots = [SLOTS[name] for name in fields] + [LINES]
    if fields == HOST_FIELDS:
        # A legacy assistant may also have unused roster slots. Replace the
        # known generated slots together, preserving coldstart and extensions.
        slots = [*SLOTS.values(), LINES]
    with db:
        _relations(db, subject, relations)
        db.execute(f"DELETE FROM prompts WHERE subject=? AND slot IN ({','.join('?' * len(slots))})",
                   (subject, *slots))
        db.executemany(
            "INSERT INTO prompts(subject, slot, body, generator_version) VALUES(?,?,?,?)",
            [(subject, slot, body, version) for slot, body in rows])


def stored_subjects(db: sqlite3.Connection, fields: tuple[str, ...]) -> set[str]:
    """Any managed slot, including orphaned examples. Leave extension slots alone."""
    slots = [SLOTS[name] for name in fields] + [LINES]
    return {row[0] for row in db.execute(
        f"SELECT DISTINCT subject FROM prompts WHERE slot IN ({','.join('?' * len(slots))})", slots)}


def remove(db: sqlite3.Connection, subject: str, fields: tuple[str, ...]) -> None:
    """Drop a subject's rows: a person whose current output fails is shown as missing,
    not as an older persona."""
    slots = [SLOTS[name] for name in fields] + [LINES]
    with db:
        _relations(db, subject, "")
        db.execute(f"DELETE FROM prompts WHERE subject=? AND slot IN ({','.join('?' * len(slots))})",
                   (subject, *slots))


def safe_name(subject: str) -> str:
    """A file name for any subject: readable where possible, unique always."""
    stem = re.sub(r'[\\/:*?"<>|\s]+', "_", subject).strip("._") or "subject"
    digest = hashlib.sha256(subject.encode()).hexdigest()[:8]
    return f"{stem[:60]}-{digest}"


class RawCache:
    def __init__(self, root: Path) -> None:
        self.root = root

    def path(self, subject: str) -> Path:
        return self.root / f"{safe_name(subject)}.json"

    def load(self, subject: str, version: str) -> dict[str, Any] | None:
        entry = self.entry(subject)
        if entry is None or entry.get("generator_version") != version:
            return None
        output = entry.get("output")
        return output if isinstance(output, dict) else None

    def lines(self, subject: str, version: str) -> list[str]:
        """The example lines saved with the reply of this version."""
        entry = self.entry(subject)
        if entry is None or entry.get("generator_version") != version:
            return []
        lines = entry.get("lines")
        if not isinstance(lines, list):
            return []
        return [ln for ln in lines if isinstance(ln, str)]

    def entry(self, subject: str) -> dict[str, Any] | None:
        """The stored entry of any version, or None."""
        path = self.path(subject)
        try:
            entry = json.loads(path.read_text(encoding="utf-8"))
        except (FileNotFoundError, UnicodeDecodeError, json.JSONDecodeError):
            return None
        return entry if isinstance(entry, dict) and entry.get("subject") == subject else None

    def restamp(self, subject: str, old: str, new: str, lines: list[str]) -> bool:
        """Migrate the validated reply and refresh its deterministic examples."""
        entry = self.entry(subject)
        if entry is None or entry.get("generator_version") != old:
            return False
        path = self.path(subject)
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps({**entry, "generator_version": new, "lines": lines},
                                  ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(path)
        return True

    def save(self, subject: str, version: str, output: dict[str, Any],
             raw: dict[str, Any], usage: dict[str, int],
             source: SourceRecord | None = None,
             lines: list[str] | None = None) -> Path:
        self.root.mkdir(parents=True, exist_ok=True)
        path = self.path(subject)
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps({"subject": subject, "generator_version": version,
                                   "source": source, "lines": lines or [], "output": output,
                                   "usage": usage,
                                   "response": raw},
                                  ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(path)
        return path
