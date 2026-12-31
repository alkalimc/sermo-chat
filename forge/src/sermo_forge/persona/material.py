"""One person's material, read from the folio, tagged with the form it comes from.

The union over every form of the person: the identity card, dossier sections and
archive quotes, character notes, voice lines (as text), and a bounded sample of their
own story lines. Each item carries `form_page`, so the generator can see that a second
form speaks differently rather than averaging the two.

What a unit is comes from the folio's own declarations: the builder shape of its
template (`template_shapes`) and the suffix of its span container (`#card`, `#dossier`,
`#ref`, `#voice`), both written by the chunk builders.

The input is bounded by `persona.material_tokens`, of which `persona.story_tokens` is the
story sample. Kinds are filled in priority order; within a kind, canonical form first,
then corpus order. Whatever does not fit is counted, not silently lost.
"""

from __future__ import annotations

import json
import re
import sqlite3
from collections.abc import Iterable
from dataclasses import replace

from . import bylines
from .evidence import Counter, Example, Item, Line, Material
from .evidence import KINDS as KINDS, estimate_tokens as estimate_tokens
from .generator import Generator, HostSource
from .params import Persona
from .relations import Contacts
from .sampling import budget, select_examples

HOST = "host"
SPEECH_SHAPES = ("voice", "dialogue")


def _shapes(db: sqlite3.Connection) -> dict[str, str]:
    row = db.execute("SELECT value FROM manifest WHERE key='template_shapes'").fetchone()
    return json.loads(row[0]) if row else {}


def speech_units(db: sqlite3.Connection, gen: Generator | None = None,
                 sep: str = "", *, enough: int | None = None) -> dict[str, int]:
    """Count attributed units. Eligibility only needs a lower bound for passing subjects."""
    if gen and sep and (gen.excluded_speakers or gen.line_drops or gen.dialogue_voice):
        # A whole-unit association can survive even if every relevant turn was
        # removed. Use the same filtering as synthesis, stopping at the threshold.
        source = Source(db, gen, Persona(), lambda _: 0, sep, attribution_only=True)
        return {person: _person(source, person, enough=enough).speech_units or 0
                for (person,) in db.execute("SELECT person_id FROM persons")}
    shapes = _shapes(db)
    templates = [t for (t,) in db.execute("SELECT DISTINCT template FROM chunks")
                 if shapes.get(t, t) in SPEECH_SHAPES]
    counts: dict[str, int] = {}
    if gen and gen.evidence:
        signed = bylines.index(db, shapes, gen.evidence.signed)
        counts = {person: len({q.unit for q in items if q.spoken}) for person, items in signed.items()}
    if not templates:
        return counts
    marks = ",".join("?" * len(templates))
    for person, count in db.execute(
        "SELECT u.person_id, COUNT(*) FROM unit_persons u JOIN chunks c ON c.id = u.chunk_id "
        f"WHERE c.template IN ({marks}) GROUP BY u.person_id", templates):
        counts[person] = counts.get(person, 0) + count
    return counts


def _kind(shape: str, span_of: str | None) -> str | None:
    suffix = (span_of or "").rpartition("#")[2]
    if shape == "profile":
        return {"card": "card", "ref": "char_ref"}.get(suffix, "dossier")
    if shape == "voice":
        return "voice"
    if shape == "lore":
        return "lore"
    return None  # dialogue is sampled line by line; letters are not persona material


class _Rules:
    """The generator's reclassification and line-drop rules, compiled once per run."""

    def __init__(self, gen: Generator) -> None:
        self.kinds = [(src, re.compile(rx), dst) for src, rx, dst in gen.title_kinds]
        self.drops = [re.compile(rx) for rx in gen.line_drops]
        self.host_drops = [*self.drops, *map(re.compile, gen.host_line_drops)]
        self.dialogue_voice = re.compile(gen.dialogue_voice) if gen.dialogue_voice else None
        self.groups = [(re.compile(rx), label) for rx, label in gen.evidence.scene_groups] if gen.evidence else []
        self.background = gen.evidence
        self.skip_titles = tuple(map(re.compile, gen.evidence.skip_titles)) if gen.evidence else ()
        self.skip_lines = tuple(map(re.compile, gen.evidence.skip_lines)) if gen.evidence else ()
        self.features = tuple(map(re.compile, gen.example_features))
        self.address = re.compile(gen.example_address) if gen.example_address else None
        if self.address and not self.address.groups:
            raise ValueError("An example address must capture its addressee")
        self.example_titles = tuple(map(re.compile, gen.example_titles))
        self.example_drops = tuple(map(re.compile, gen.example_drops))

    def kind(self, kind: str | None, title: str) -> str | None:
        if kind is None:
            return None
        for src, rx, dst in self.kinds:
            if src == kind and rx.fullmatch(title or ""):
                return None if dst == "drop" else dst
        return kind

    def background_text(self, kind: str, title: str, text: str) -> str:
        """Filter only background narration, never change attributed words."""
        if not self.background or kind in ("card", "voice"):
            return text
        if kind not in self.background.background or any(r.fullmatch(title) for r in self.skip_titles):
            return ""
        return "\n".join(line for line in text.splitlines()
                         if not any(rx.fullmatch(line.strip()) for rx in self.skip_lines)).strip()

    @staticmethod
    def clean(text: str) -> str:
        # Verbatim, placeholder included: the user's name is substituted only when the
        # runtime assembles a session.
        return text.strip()

    def body(self, text: str, *, host: bool = False) -> str:
        """A unit body without the lines the generator drops (a stat row on an identity
        card, a provenance note), otherwise verbatim."""
        drops = self.host_drops if host else self.drops
        if not drops:
            return self.clean(text)
        kept = [ln for ln in text.splitlines()
                if not any(rx.fullmatch(ln.strip()) for rx in drops)]
        return self.clean("\n".join(kept))


def _speaker_lines(text: str, names: set[str],
                   sep: str) -> Iterable[tuple[int, str, str, str]]:
    """(speaker, words, before) for each line of a dialogue unit spoken by one of `names`;
    `before` is the preceding line unless that one is theirs too."""
    before = ""
    for position, raw in enumerate(text.splitlines(), 1):
        raw = raw.strip()
        if not raw:
            continue
        speaker, found, words = raw.partition(sep)
        if found and speaker in names and words.strip():
            yield position, speaker, words.strip(), before
            before = ""
        else:
            before = raw


def _speaker_labels(text: str, sep: str) -> Iterable[str]:
    """Only explicit bylines in this unit, including non-roster interlocutors."""
    for raw in text.splitlines():
        label, found, words = raw.strip().partition(sep)
        if found and label and words.strip():
            yield label


def _sentences(text: str, sentence: re.Pattern[str],
               quotes: tuple[tuple[str, str], ...]) -> Iterable[str]:
    """An interior sentence of a quotation may contain no quotation marks."""
    pairs = dict(quotes)
    marks = re.compile("|".join(re.escape(q) for pair in quotes for q in pair)) if pairs else None
    closing: list[str] = []
    for match in sentence.finditer(text):
        part = match.group().strip()
        if marks and (found := marks.findall(part)):
            for mark in found:
                if closing and mark == closing[-1]:
                    closing.pop()
                elif mark in pairs:
                    closing.append(pairs[mark])
                else:
                    return  # Unbalanced source. Do not guess where the quotation ends.
        elif not closing and part.isprintable():
            yield part


class Source:
    """Compiled selectors and attribution metadata for one read of a folio."""

    def __init__(self, db: sqlite3.Connection, gen: Generator, p: Persona, count: Counter, sep: str,
                 *, attribution_only: bool = False):
        self.db, self.gen, self.params, self.count, self.sep = db, gen, p, count, sep
        self.attribution_only = attribution_only
        self.rules = _Rules(gen)
        self.shapes = _shapes(db)
        self.roster = {n for row in db.execute("SELECT person_id,display FROM persons") for n in row
                       if len(n) > 1} if self.rules.address and not attribution_only else set()
        self.contacts = Contacts(db, gen.addressing) if gen.addressing and not attribution_only else None
        self.signed = bylines.index(db, self.shapes, gen.evidence.signed) if gen.evidence else {}
        row = db.execute("SELECT value FROM manifest WHERE key='scoped_speakers'").fetchone()
        self.scoped = json.loads(row[0]) if row else {}
        # Preserve distinct member voices when several local labels share a
        # roster entry. They are display labels, never global aliases.
        labels: dict[str, set[str]] = {}
        for mapping in self.scoped.values():
            for label, person in mapping.items():
                if person is not None:
                    labels.setdefault(person, set()).add(label)
        self.groups = {person: sorted(group) for person, group in labels.items() if len(group) > 1}

    def read(self, subject: str) -> Material:
        if subject != HOST:
            return _person(self, subject)
        if self.gen.host is None:
            raise ValueError("No assistant source configured")
        return _host(self, self.gen.host)


class _Speech:
    """One pass over attributed dialogue, shared by roster and assistant selectors."""

    def __init__(self, source: Source, primary: str, rank: dict[str, int], *, examples: bool = True):
        self.source, self.primary, self.rank = source, primary, rank
        self.attributed: set[str] = set()
        self.story: list[Line] = []
        self.candidates: list[Example] = []
        self.scenes: list[str] = []
        self.rejected: list[tuple[Example, str, frozenset[str]]] = []
        self.seen: set[tuple[str, str]] = set()
        self.examples = examples
        self.omitted: dict[str, list[str]] = {}

    def _blocked(self, text: str, speakers: frozenset[str]) -> bool:
        rules = self.source.rules
        if rules.address and any(not m[1] or m[1] in self.source.roster or m[1] in speakers
                                 for m in rules.address.finditer(text)):
            return True
        return any(rx.fullmatch(text) for rx in rules.example_drops)

    def add_example(self, uid: str, form: str, kind: str, scene: str, text: str, *,
                    reply: bool = False, speakers: frozenset[str] = frozenset()) -> None:
        if not self.examples or self.source.attribution_only:
            return
        quote = " ".join(text.split())
        blocked = self._blocked(quote, speakers)
        gen = self.source.gen
        if gen.example_ends and (blocked or any(term in quote for term in gen.listener_terms)):
            # Defer splitting and tokenizing until we know there are no whole lines.
            self.rejected.append((Example(form, kind, text, 0, uid, reply), scene, speakers))
        if not blocked:
            self.candidates.append(Example(form, kind, quote, self.source.count(quote), uid, reply))
            self.scenes.append(scene)

    def dialogue(self, uid: str, scene: str, text: str, names: set[str], span: str | None,
                 header: str = "") -> None:
        if span and (excluded := self.source.gen.excluded_speakers.get(span)):
            overlap = names.intersection(excluded)
            if overlap:
                present = {label for _, label, _, _ in _speaker_lines(text, overlap, self.source.sep)}
                if present:
                    self.omitted[uid] = sorted(present)
                names = names.difference(overlap)
        rules = self.source.rules
        drops = rules.drops if self.examples else rules.host_drops
        group = next((label for rx, label in rules.groups if rx.search(header)), "")
        speakers: frozenset[str] = frozenset()
        if rules.address and self.examples and not self.source.attribution_only:
            speakers = frozenset(_speaker_labels(text, self.source.sep))
        for position, speaker, words, before in _speaker_lines(text, names, self.source.sep):
            if any(rx.fullmatch(words) for rx in drops):
                continue
            if before and any(rx.fullmatch(before) or rx.fullmatch(before.partition(self.source.sep)[2].strip())
                              for rx in drops):
                before = ""
            self.attributed.add(uid)
            form = speaker if speaker in self.rank else self.primary
            key = (form, words)
            if key in self.seen:
                continue
            self.seen.add(key)
            tokens = self.source.count(before + words)
            line = Line(form, scene, words, tokens, before, uid, group, position)
            self.story.append(line)
            self.add_example(uid, form, "story", line.occasion, words,
                             reply=bool(before and self.source.sep in before), speakers=speakers)

    def references(self, subject: str) -> list[Example]:
        gen, params = self.source.gen, self.source.params
        correction = gen.corrections.get(subject)
        if gen.identity_fields and correction and correction.lines:
            # Editors can select a verbatim excerpt, with the same size and listener limits.
            picked = []
            remaining = params.example_tokens
            for text in correction.lines:
                match = next((ex for ex in self.candidates if text and text in ex.text), None)
                if not match:
                    raise ValueError(f"{subject}: example has no attributed source")
                if (any(term in text for term in gen.listener_terms)
                        or any(rx.fullmatch(text) for rx in self.source.rules.example_drops)):
                    continue
                size = self.source.count(text)
                if size <= remaining and len(picked) < params.example_lines:
                    picked.append(Example(match.form_page, match.kind, text, size, match.unit))
                    remaining -= size
            return picked
        drops = self.source.rules.drops
        picked = select_examples(self.candidates, self.scenes, self.rank, params,
                                 drops, exclude=gen.listener_terms, prefer=self.source.rules.example_titles,
                                 features=self.source.rules.features)
        if picked or not gen.example_ends or not params.example_lines:
            return picked
        # A single attributed line may open with an address. Keep whole sentences
        # verbatim, never stitch pieces across the omitted address or speaker.
        ends = re.escape(gen.example_ends)
        sentence = re.compile(rf"[^{ends}]+[{ends}]+")
        excerpts, scenes = [], []
        for ex, scene, speakers in self.rejected:
            if any(rx.fullmatch(ex.text) for rx in drops):
                continue
            for text in _sentences(ex.text, sentence, gen.quotes):
                if self._blocked(text, speakers):
                    continue
                excerpts.append(replace(ex, text=text, tokens=self.source.count(text)))
                scenes.append(scene)
        return select_examples(excerpts, scenes, self.rank, params, drops,
                               exclude=gen.listener_terms, prefer=self.source.rules.example_titles)


def for_person(db: sqlite3.Connection, person_id: str, gen: Generator, p: Persona,
               count: Counter, sep: str) -> Material:
    return _person(Source(db, gen, p, count, sep), person_id)


def _person(src: Source, person_id: str, *, enough: int | None = None) -> Material:
    db, rules, shapes = src.db, src.rules, src.shapes
    row = db.execute("SELECT display, primary_page, forms FROM persons WHERE person_id=?",
                     (person_id,)).fetchone()
    if row is None:
        raise KeyError(person_id)
    display, primary, forms_json = row
    forms = [f["page"] for f in json.loads(forms_json)] or [primary]
    names = {person_id, display, *forms} | {
        a for (a,) in db.execute(
            "SELECT alias FROM aliases WHERE target=? AND kind<>'disambig'", (person_id,))}
    forms.extend(label for label in src.groups.get(person_id, ()) if label not in forms)
    rank = {page: i for i, page in enumerate(forms)}
    speech = _Speech(src, primary, rank)
    items: list[Item] = []
    for quote in src.signed.get(person_id, ()):
        title = src.sep.join((quote.page, quote.title))
        kind = "voice" if quote.spoken else "letter"
        items.append(Item(kind, primary, title, quote.words, src.count(title + quote.words), quote.unit))
        if quote.spoken:
            speech.add_example(quote.unit, primary, "voice", title, quote.words)
        speech.attributed.add(quote.unit)
    signed = speech.attributed.copy()
    spoken = {i.unit for i in items if i.kind == "voice"}
    order = " ORDER BY c.ord" if enough is None else ""
    units = db.execute(
        "SELECT c.id, c.template, c.page, c.title, c.text, c.span_of, c.header FROM unit_persons u "
        "JOIN chunks c ON c.id = u.chunk_id WHERE u.person_id=?" + order, (person_id,))
    for uid, template, page, title, text, span_of, header in units:
        if enough is not None and len(spoken) >= enough:
            break
        shape = shapes.get(template, template)
        if shape == "dialogue":
            speakers = names
            if local := src.scoped.get(span_of):
                speakers = (names - local.keys()) | {k for k, owner in local.items() if owner == person_id}
            speech.dialogue(uid, title or page, text, speakers, span_of, header or "")
            if uid in speech.attributed:
                spoken.add(uid)
            continue
        kind = rules.kind(_kind(shape, span_of), title)
        if kind is None or uid in signed:
            continue
        if kind == "voice" and rules.dialogue_voice and rules.dialogue_voice.search(text):
            # The source is still searchable, but is not a single speaker's line.
            continue
        body = rules.background_text(kind, title or "", rules.body(text))
        if not body:
            continue
        form = span_of.partition("#")[0] if kind in ("voice", "char_ref") and span_of else page
        shown = "" if kind == "card" else (title or "")
        speech.attributed.add(uid)
        items.append(Item(kind, form, shown, body, src.count(shown + body), uid))
        if kind == "voice":
            spoken.add(uid)
            speech.add_example(uid, form, "voice", title or "", body)
    mat = Material(person_id, display, forms, attributed=speech.attributed, omitted=speech.omitted,
                   speech_units=len(spoken), members=tuple(src.groups.get(person_id, ())))
    for quote in src.signed.get(person_id, ()):
        start, end = quote.span
        mat.signed.setdefault(quote.unit, []).append(f"{start}:{end}")
    if src.gen.study:
        origins = Material(person_id, display, forms, items, speech.story)
        mat.single_context_source = origins.speech_contexts == 1
    if src.attribution_only:
        mat.items, mat.story = items, speech.story
        return mat
    if not src.gen.evidence and src.gen.identity_fields and len(speech.story) < src.params.tone_rules[0]:
        # A handful of first-person lines can be swamped by unattributed dialogue
        # from a dossier. Keep narration, but do not borrow another person's voice.
        available = Material(person_id, display, forms, items, speech.story).speech_count
        if 0 < available < src.params.tone_rules[0]:
            items = [i for i in items if i.kind in ("card", "voice") or (
                i.kind == "dossier" and not any(a in i.text or b in i.text for a, b in src.gen.quotes)
            )]
    # Within a kind, alternate between forms (canonical first) so a budget cut leaves every
    # form some voice, not the first page's whole list: the brief must hear how they differ.
    nth: dict[tuple[str, str], int] = {}
    keyed = []
    for i in items:
        k = nth.get((i.kind, i.form_page), 0)
        nth[(i.kind, i.form_page)] = k + 1
        keyed.append(((k, rank.get(i.form_page, len(rank))), i))
    items = [i for _, i in sorted(keyed, key=lambda t: t[0])]

    if src.contacts:
        mat.relations = src.contacts.collect(
            person_id, items, speech.story, src.signed.get(person_id, ()),
            members=tuple(src.groups.get(person_id, ())), sep=src.sep)
    budget(mat, items, speech.story, src.params, src.gen, src.count, src.sep)
    mat.examples = speech.references(person_id)
    return mat


def for_host(db: sqlite3.Connection, src: HostSource, gen: Generator, p: Persona,
             count: Counter, sep: str) -> Material:
    return _host(Source(db, gen, p, count, sep), src)


def _host(source: Source, src: HostSource) -> Material:
    """Only exact speaker aliases and titles selected by the adapter are evidence."""
    db, rules, shapes = source.db, source.rules, source.shapes
    gen, count, sep = source.gen, source.count, source.sep
    dialogue = [t for t, s in shapes.items() if s == "dialogue"]
    names = set(src.names)
    display = src.names[0] if src.names else HOST
    brief = None
    if gen.assistant_brief:
        display = json.loads(gen.assistant_brief)["host.name"]
        brief = Item("card", display, "", gen.assistant_brief, count(gen.assistant_brief))
    speech = _Speech(source, display, {display: 0}, examples=brief is None)
    if dialogue and names:
        marks = ",".join("?" * len(dialogue))
        likes = " OR ".join("instr(text, ?) > 0" for _ in names)
        for uid, title, page, text, span_of in db.execute(
            f"SELECT id, title, page, text, span_of FROM chunks WHERE template IN ({marks}) "
            f"AND ({likes}) ORDER BY ord", [*dialogue, *(f"{n}{sep}" for n in names)],
        ):
            speech.dialogue(uid, title or page, text, names, span_of)
    items: list[Item] = []
    # Restrict projections to matching titles. A full scan must not load every body into Python.
    clauses = " OR ".join("(title=? OR substr(title, -length(?))=?)" for _ in src.titles)
    args = [value for title in src.titles for value in (title, " › " + title, " › " + title)]
    candidates = db.execute(
        "SELECT id, template, page, title, text, span_of FROM chunks WHERE " + clauses + " ORDER BY ord",
        args,
    ) if src.titles else ()
    for uid, template, page, title, text, span_of in candidates:
        kind = rules.kind(_kind(shapes.get(template, template), span_of), title)
        if kind is None:
            continue
        body = rules.body(text, host=True)
        if body:
            speech.attributed.add(uid)
            items.append(Item(kind, page, title, body, count(title + body), uid))
    mat = Material(subject=HOST, display=display, forms=list(src.names), attributed=speech.attributed,
                   omitted=speech.omitted)
    if source.attribution_only:
        mat.items, mat.story = ([brief] if brief else []) + items, speech.story
        return mat
    budget(mat, items, speech.story, source.params, gen, count, sep, brief)
    if not brief:
        mat.examples = speech.references(HOST)
    return mat
