"""Resolve signed passages once, without changing a retrieval unit's owner."""

from __future__ import annotations

import json
import re
import sqlite3
from collections import defaultdict
from dataclasses import dataclass

from .generator import SignedText


@dataclass(frozen=True)
class Passage:
    unit: str
    page: str
    title: str
    words: str
    spoken: bool
    span: tuple[int, int]


def names(db: sqlite3.Connection) -> dict[str, str]:
    owners: dict[str, set[str]] = defaultdict(set)
    roster: set[str] = set()
    for person, display, primary, forms in db.execute(
        "SELECT person_id, display, primary_page, forms FROM persons"
    ):
        roster.add(person)
        for name in (person, display, primary, *(f["page"] for f in json.loads(forms))):
            owners[name].add(person)
    for label, owner, kind in db.execute("SELECT alias, target, kind FROM aliases"):
        owners[label].add("" if kind == "disambig" or owner not in roster else owner)
    return {name: next(iter(ids)) for name, ids in owners.items() if len(ids) == 1 and "" not in ids}


class _Selector:
    def __init__(self, rule: SignedText):
        self.spoken = rule.spoken
        self.reject = re.compile(rule.reject) if rule.reject else None
        self.title = re.compile(rule.title)
        self.header = re.compile(rule.header or ".*", re.S)
        self.passage = re.compile(rule.passage, re.M) if rule.passage else None
        patterns = [self.title, self.header] + ([self.passage] if self.passage else [])
        if sum("owner" in rx.groupindex for rx in patterns) > 1:
            raise ValueError("Signed text may specify only one owner")
        if (sum("speaker" in rx.groupindex for rx in patterns) != 1
                or self.passage and "words" not in self.passage.groupindex):
            raise ValueError("Signed text needs one speaker capture and a words capture for excerpts")

    def extract(self, title: str, header: str, body: str):
        a, b = self.title.fullmatch(title), self.header.fullmatch(header)
        if not a or not b or (self.reject and self.reject.search(body)):
            return
        fields = a.groupdict(default="") | b.groupdict(default="")
        if not self.passage:
            yield fields.get("speaker"), (0, len(body)), fields.get("owner")
            return
        for match in self.passage.finditer(body):
            captures = fields | match.groupdict(default="")
            yield captures.get("speaker"), match.span("words"), captures.get("owner")


def index(db: sqlite3.Connection, shapes: dict[str, str],
          rules: tuple[SignedText, ...]) -> dict[str, list[Passage]]:
    if not rules:
        return {}
    selectors: dict[str, list[_Selector]] = defaultdict(list)
    for rule in rules:
        if rule.shape not in {"profile", "lore", "letter"}:
            raise ValueError("Only background records may supply additional signed text")
        selectors[rule.shape].append(_Selector(rule))
    people = names(db)
    templates = [t for (t,) in db.execute("SELECT DISTINCT template FROM chunks")
                 if shapes.get(t, t) in selectors]
    if not templates:
        return {}
    rows = db.execute(
        "SELECT id,template,page,title,header,text FROM chunks WHERE template IN "
        f"({','.join('?' * len(templates))}) ORDER BY ord", templates)
    result: dict[str, list[Passage]] = defaultdict(list)
    for unit, template, page, title, header, text in rows:
        # Exact duplicates coalesce. Conflicting bylines or partially
        # overlapping excerpts cannot establish an unambiguous speaker.
        spans: dict[tuple[int, int], set[tuple[str, bool]]] = defaultdict(set)
        for selector in selectors[shapes.get(template, template)]:
            for label, span, required in selector.extract(title or "", header or "", text):
                owner = people.get((label or "").strip())
                if not owner or (required is not None and people.get(required) != owner):
                    continue
                start, end = span
                if start >= 0 and text[start:end].strip():
                    spans[span].add((owner, selector.spoken))
        previous_end = 0
        ordered = sorted(spans)
        for i, span in enumerate(ordered):
            start, end = span
            overlap = start < previous_end or (i + 1 < len(ordered) and ordered[i + 1][0] < end)
            previous_end = max(previous_end, end)
            if not overlap and len(spans[span]) == 1:
                (owner, spoken), = spans[span]
                result[owner].append(Passage(unit, page, title, text[start:end].strip(), spoken, span))
    return dict(result)
