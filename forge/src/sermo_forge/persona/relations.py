"""Local, directional address evidence. Only source pointers go in the folio."""

from __future__ import annotations

import json
import re
import sqlite3
from collections import Counter, defaultdict
from dataclasses import dataclass
from itertools import chain

from .bylines import Passage, names
from .evidence import Item, Line
from .generator import Addressing


@dataclass(frozen=True)
class _Example:
    kind: str
    unit: str
    scene: str
    text: str
    address: str = ""
    byline: str = ""


class Contacts:
    """A speaker's own address or signed assessment, never mere co-occurrence."""

    def __init__(self, db: sqlite3.Connection, policy: Addressing):
        self.db = db
        self.people = names(db)
        self.address = re.compile(policy.address)
        self.boundary = re.compile(policy.sentence_break) if policy.sentence_break else None
        self.user_address = re.compile(policy.user_address) if policy.user_address else self.address
        self.prefer = re.compile(policy.prefer) if policy.prefer else None
        if any("name" not in rx.groupindex for rx in (self.address, self.user_address)):
            raise ValueError("An address pattern must capture the name of its addressee")
        self.suffixes = tuple(filter(None, policy.suffixes))
        self.user = set(policy.user)
        self.about = set(policy.about)
        self.skip = tuple(map(re.compile, policy.skip_headers))
        self.exclude = re.compile(policy.exclude) if policy.exclude else None

    def _title(self, name: str) -> bool:
        if not name:
            return False
        return name in self.user or any(name.endswith(s) and name.removesuffix(s) in self.user
                                        for s in self.suffixes)

    def _peer(self, name: str) -> str | None:
        if not name:
            return None
        choices = {self.people.get(name)}
        for suffix in self.suffixes:
            if name.endswith(suffix):
                choices.add(self.people.get(name.removesuffix(suffix)))
        choices.discard(None)
        return choices.pop() if len(choices) == 1 else None

    def collect(self, subject: str, items: list[Item], story: list[Line],
                signed: tuple[Passage, ...] | list[Passage],
                *, members: tuple[str, ...] = (), sep: str = "") -> str:
        choices: dict[str, list[_Example]] = defaultdict(list)
        signed_units = {p.unit for p in signed}
        # Dialogue needs both an explicit vocative and a participant in that
        # very unit. A voice recording can address the player's role only.
        voices = (i for i in items if i.kind == "voice" and i.unit not in signed_units)
        for line in chain(voices, story):
            text = line.text
            if not self._usable(text):
                continue
            # Player titles can be unambiguous even after a greeting.
            # Roster names require a leading call and the other speaker.
            calls = list(self.user_address.finditer(text))
            titles = [m for m in calls if self._title(m["name"])]
            if titles:
                if len(titles) != 1 or any(self._peer(m["name"]) for m in calls):
                    continue
                address, peer = titles[0]["name"], ""
                if self.boundary and titles[0].start():
                    # Drop speech to an earlier listener, but never splice sentences.
                    offset = max((m.end() for m in self.boundary.finditer(text, 0, titles[0].start("name"))),
                                 default=0)
                    text = text[offset:]
                    if offset and (not self._usable(text) or members):
                        continue
            else:
                first = self.address.match(text)
                if not first or not isinstance(line, Line):
                    continue
                address = first["name"]
                target = self._peer(address)
                if not target or target == subject or any(
                        self._peer(a["name"]) for a in self.address.finditer(text, first.end())):
                    continue
                if not self.db.execute(
                        "SELECT 1 FROM unit_persons WHERE chunk_id=? AND person_id=?",
                        (line.unit, target)).fetchone():
                    continue
                peer = target
            scene = line.occasion if isinstance(line, Line) else line.title
            byline = ""
            if members and isinstance(line, Line):
                # An ensemble entry is not one voice. A quotation is useful
                # only with the individual member's actual speaker label.
                if line.form_page not in members:
                    continue
                byline = line.form_page + sep
            choices[peer].append(_Example("address", line.unit, scene, text, address, byline))
        for p in signed:
            peer = self.people.get(p.page)
            if peer and peer != subject and p.spoken and p.title in self.about and self._usable(p.words):
                choices[peer].append(_Example("about", p.unit, p.page, p.words))

        data = {"v": 1}
        for peer, examples in sorted(choices.items()):
            refs = self._references(examples)
            if refs:
                if peer:
                    data.setdefault("peers", {})[peer] = refs
                else:
                    data["user"] = refs
        if len(data) == 1:
            return ""
        body = json.dumps(data, ensure_ascii=False, separators=(",", ":"))
        if len(body.encode()) > 65536:
            raise ValueError(f"{subject}: relationship references exceed the folio extension limit")
        return body

    def _usable(self, text: str) -> bool:
        return (9 <= len(text) <= 90 and "[#" not in text and text.isprintable()
                and not (self.exclude and self.exclude.search(text)))

    def _references(self, examples: list[_Example]) -> list[tuple[str, str, int, int]]:
        """Prefer recurrent address and a compact turn. One example per scene."""
        freq = Counter(name for name, _ in {(e.address, e.scene) for e in examples})
        seen, scenes, refs = set(), set(), []

        def rank(e: _Example):
            personal = self.prefer and self.prefer.search(e.text)
            return -freq[e.address], not personal, abs(len(e.text) - 32)

        for e in sorted(examples, key=rank):
            if e.scene in scenes or e.text in seen:
                continue
            body, header = self.db.execute(
                "SELECT text, header FROM chunks WHERE id=?", (e.unit,)).fetchone()
            if any(rx.search(header or "") for rx in self.skip):
                continue
            start = body.find(e.text)
            if start < 0 or body.find(e.text, start + 1) >= 0:
                continue
            if e.byline:
                start -= len(e.byline)
                if start < 0 or not body.startswith(e.byline, start) or len(e.byline + e.text) > 90:
                    continue
            refs.append((e.kind, e.unit, start, len(e.byline) + len(e.text)))
            seen.add(e.text)
            scenes.add(e.scene)
            if len(refs) == 2:
                break
        return refs
