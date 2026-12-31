"""One `forge persona` run: choose subjects, resume, call, gate, write, report.

Resume rule, per subject, in order:

1. A verified same-version cache is the recovery record, including a replacement
   interrupted before the database commit. Reassemble and recheck it locally.
2. Without that record, recheck the current folio rows. A matching projection
   can be resumed without a write.
3. Otherwise generate a draft and, when configured, review it against the same evidence.
   A person with no material is not called at all: a generator
   given nothing will invent someone.

Before all of that, a roster person with fewer than `persona.min_own_units` voice and
dialogue units is skipped, with no material assembled and no call, and any rows they
hold are removed: with no words of their own there is no voice to write down, only a
card to embellish. The probe set and `--only` apply the same rule.

`--force` skips 1 and 2. Failed replacements leave previously validated rows and
the last good reply intact. The report records the failed attempt.

Figures (`persona.meta_leak`, `prescriptive.rate`) are measured over every subject's
current output, written or not: over written rows alone they would be zero by
construction. They are written to the run report beside the folio, not into the
folio's manifest, which the build fingerprint covers.

With `jobs` above 1 the model calls of different subjects overlap, in threads. Only the
call itself runs off the main thread; reading the folio, assembling material and every
write (prompts rows, the raw cache) stay on the main thread, because a sqlite connection
belongs to the thread that made it. Outcomes are reported in subject order, so the report
is the one a serial run gives.
"""

from __future__ import annotations

import json
import sqlite3
from collections.abc import Callable
from concurrent.futures import FIRST_COMPLETED, Future, ThreadPoolExecutor, wait
from dataclasses import dataclass, field
from functools import cached_property
from pathlib import Path
from typing import Any

from . import gates, stale, store
from .client import CallError, Client, Reply, Usage
from .generator import Generator, fill
from .grounding import assemble, references, review_passages
from .material import HOST, Counter, Material, Source, speech_units
from .params import Persona

PROBE_THICK = 3
PROBE_THIN = 2

WRITTEN, RESUMED, RESTORED, FAILED, ERROR, EMPTY, SKIPPED = (
    "written", "resumed", "restored", "failed", "error", "no material", "skipped")


@dataclass
class Outcome:
    subject: str
    status: str
    reasons: list[str] = field(default_factory=list)
    output: dict[str, Any] | None = None
    verdict: gates.Verdict | None = None
    material: Material | None = None
    usage: Usage = field(default_factory=Usage)
    attempts: int = 0
    raw_path: Path | None = None
    prompt: tuple[str, str] | None = None
    #: The example lines stored with the subject's rows.
    lines: list[str] = field(default_factory=list)
    #: In lines order. Kept for the report even after discarding the large inputs.
    example_units: tuple[str, ...] = ()


@dataclass
class Report:
    version: str
    counter: str
    placeholder: str = ""
    outcomes: list[Outcome] = field(default_factory=list)
    #: Roster persons with no rows after the run, whatever the reason.
    missing: list[str] = field(default_factory=list)
    host_version: str | None = None

    @property
    def skipped(self) -> list[Outcome]:
        return [o for o in self.outcomes if o.status == SKIPPED]

    def by_status(self) -> dict[str, int]:
        out: dict[str, int] = {}
        for o in self.outcomes:
            out[o.status] = out.get(o.status, 0) + 1
        return out

    @property
    def judged(self) -> list[Outcome]:
        return [o for o in self.outcomes if o.verdict is not None]

    @property
    def meta_leak(self) -> int:
        return sum(o.verdict.count(gates.META) for o in self.judged if o.verdict)

    @property
    def prescriptive_rate(self) -> float:
        judged = self.judged
        if not judged:
            return 0.0
        hit = sum(1 for o in judged if o.verdict and o.verdict.count(gates.PRESCRIPTIVE))
        return round(hit / len(judged), 4)

    @property
    def usage(self) -> Usage:
        total = Usage()
        for o in self.outcomes:
            total = total + o.usage
        return total

    def figures(self) -> dict[str, Any]:
        """The run's measured keys, as written to the report JSON."""
        return {"generator_version": self.version, "meta_leak": self.meta_leak,
                "prescriptive_rate": self.prescriptive_rate, "judged": len(self.judged),
                "missing": len(self.missing), "skipped": len(self.skipped),
                "counter": self.counter}


# --------------------------------------------------------------------------- #
# Choosing subjects
# --------------------------------------------------------------------------- #


def roster(db: sqlite3.Connection) -> list[str]:
    return [r[0] for r in db.execute("SELECT person_id FROM persons ORDER BY person_id")]


def resolve_subject(db: sqlite3.Connection, name: str) -> str | None:
    """A person id, a display name or an alias; `host` names the host."""
    if name == HOST:
        return HOST
    row = db.execute("SELECT person_id FROM persons WHERE person_id=? OR display=? "
                     "ORDER BY person_id=? DESC LIMIT 1", (name, name, name)).fetchone()
    if row:
        return row[0]
    row = db.execute("SELECT a.target FROM aliases a JOIN persons p ON p.person_id=a.target "
                     "WHERE a.alias=? AND a.kind<>'disambig' LIMIT 1", (name,)).fetchone()
    return row[0] if row else None


def ineligible(db: sqlite3.Connection, p: Persona, gen: Generator | None = None,
               sep: str = "") -> dict[str, str]:
    """Roster persons below `persona.min_own_units`, each with the reason."""
    if not p.min_own_units:
        return {}
    units = speech_units(db, gen, sep, enough=p.min_own_units)
    return {person: (f"{units.get(person, 0)} voice or dialogue unit(s) of their own, fewer "
                     f"than persona.min_own_units {p.min_own_units}")
            for person in roster(db) if units.get(person, 0) < p.min_own_units}


def probe_set(db: sqlite3.Connection, p: Persona, gen: Generator | None = None,
              sep: str = "") -> list[str]:
    """Among eligible persons, the thickest three by material, then the thinnest two by
    `persona_confidence`. The thin end is where prescriptive phrasing shows up first: the
    less a generator has, the more it reaches for "you talk little".
    """
    skip = ineligible(db, p, gen, sep)
    ranked = [r[0] for r in db.execute(
        "SELECT person_id FROM persons WHERE material > 0 "
        "ORDER BY material DESC, person_id")]
    eligible = [person for person in ranked if person not in skip]
    thick = eligible[:PROBE_THICK]
    thin = [r[0] for r in db.execute(
        "SELECT person_id FROM persons WHERE material > 0 "
        "ORDER BY persona_confidence, material, person_id")
        if r[0] not in skip and r[0] not in thick][:PROBE_THIN]
    return thick + thin


# --------------------------------------------------------------------------- #
# Running
# --------------------------------------------------------------------------- #


@dataclass
class Context:
    db: sqlite3.Connection
    gen: Generator
    params: Persona
    version: str
    count: Counter
    sep: str
    cache: store.RawCache
    connect: Callable[[], Client]
    #: The corpus's user-name placeholder (manifest `user_placeholder`), or empty.
    placeholder: str = ""
    force: bool = False
    progress: Callable[[str], None] | None = None
    #: Subjects whose model call may be in flight at once.
    jobs: int = 1
    _client: Client | None = None
    host_version: str | None = None
    retain_inputs: bool = True
    adopt: str | None = None

    @cached_property
    def source(self) -> Source:
        return Source(self.db, self.gen, self.params, self.count, self.sep)

    def version_for(self, subject: str) -> str:
        return self.host_version if subject == HOST and self.host_version else self.version

    def client(self) -> Client:
        if self._client is None:
            self._client = self.connect()
        return self._client

    def close(self) -> None:
        if self._client is not None:
            self._client.close()

    def say(self, message: str) -> None:
        if self.progress is not None:
            self.progress(message)


def prompts_for(ctx: Context, mat: Material, host: bool, *,
                params: Persona | None = None) -> tuple[str, str]:
    values: dict[str, object] = {
        "name": mat.display, "forms": ctx.sep.join(mat.forms) if host else " / ".join(mat.forms),
        "material": mat.render(ctx.gen, ctx.sep), **(params or ctx.params).prompt_values(),
        "user_rule": ctx.gen.user_line(ctx.placeholder), "user_placeholder": ctx.placeholder,
    }
    system = ctx.gen.host_system if host else ctx.gen.system
    user = (ctx.gen.host_user or ctx.gen.user) if host else ctx.gen.user
    if caps := ctx.gen.character_limits(host):
        hint = ("每段或每条的字符上限（含空格，勿凑满）" if ctx.gen.language.startswith("zh")
                else "Character limits including spaces, per string or array item")
        system += f"\n{hint} {json.dumps(caps)}"
    return fill(system, values), fill(user, values)


@dataclass
class Pending:
    """A subject that needs a model call: everything the call and the settling need."""

    out: Outcome
    system: str
    user: str
    schema: dict
    host: bool
    fields: tuple[str, ...]
    judge: Callable[[dict[str, Any]], gates.Verdict]


def one(ctx: Context, subject: str, lex: gates.Lexicons,
        skip: dict[str, str] | None = None) -> Outcome:
    step = prepare(ctx, subject, lex, skip)
    if isinstance(step, Outcome):
        return step
    return conclude(ctx, step, call(ctx, step))


def prepare(ctx: Context, subject: str, lex: gates.Lexicons,
            skip: dict[str, str] | None = None) -> Outcome | Pending:
    """Everything up to the model call: an outcome when the subject needs none, else the
    call to make. Touches the folio, so it runs on the thread that owns the connection."""
    host = subject == HOST
    fields = ctx.gen.fields(host)
    if skip and subject in skip:
        store.remove(ctx.db, subject, fields)
        return Outcome(subject, SKIPPED, reasons=[skip[subject]])

    # Rebuild deterministic fields from today's folio even when the model reply is reused.
    local = bool(ctx.gen.identity_fields) and not host
    try:
        # All generators can lose attribution between builds. Keep generation,
        # resumption and adoption on the same source path.
        mat = ctx.source.read(subject)
    except ValueError as exc:
        return Outcome(subject, ERROR, reasons=[str(exc)])
    limits = ctx.params
    if local:
        if mat.speech_units is not None and mat.speech_units < limits.min_own_units:
            store.remove(ctx.db, subject, fields)
            return Outcome(subject, SKIPPED, reasons=["insufficient attributed speech before budgeting"])
        available = mat.speech_count
        if not available and limits.min_own_units:
            return Outcome(subject, SKIPPED, reasons=["no attributed speech fits the material budget"])
        limits = limits.for_speech(available, contexts=mat.speech_contexts)

    def judge(output: dict[str, Any]) -> gates.Verdict:
        return gates.check(output, host=host, gen=ctx.gen, lex=lex, p=limits, count=ctx.count,
                           material=mat)

    if not ctx.force:
        version = ctx.adopt or ctx.version_for(subject)
        stored = store.read(ctx.db, subject, fields)
        if ctx.adopt:
            # A version migration cannot certify someone else's speech. Never
            # restamp the folio alone, or promote an untraceable cached draft.
            entry = ctx.cache.entry(subject)
            if (not entry or entry.get("generator_version") != version
                    or not isinstance(draft := entry.get("output"), dict)
                    or entry.get("source") != stale.source_of(mat)):
                return Outcome(subject, ERROR, reasons=["missing or changed evidence for adoption"])
            out = Outcome(subject, RESUMED if stored else RESTORED, output=draft,
                          raw_path=ctx.cache.path(subject), lines=ctx.cache.lines(subject, version))
            return _settle(ctx, out, judge, fields, material=mat)
        if (entry := ctx.cache.entry(subject)) and entry.get("generator_version") == version:
            source = entry.get("source")
            if source is not None:
                diff = stale.compare(source, mat)
                if diff is None or diff.changed:
                    return Outcome(subject, ERROR, reasons=["changed evidence, check --stale before restoring"])
                if isinstance(cached := entry.get("output"), dict):
                    lines = [] if local or (host and ctx.gen.assistant_brief) else ctx.cache.lines(subject, version)
                    out = Outcome(subject, RESTORED, output=cached, raw_path=ctx.cache.path(subject), lines=lines)
                    return _settle(ctx, out, judge, fields, material=mat)
        if stored is not None and stored[0] == version:
            lines = store.read_lines(ctx.db, subject)
            out = Outcome(subject, RESUMED, output=stored[1], lines=lines)
            prior = _settle(ctx, out, judge, fields, material=mat)
            if prior.status != FAILED:
                return prior
        cached = ctx.cache.load(subject, version)
        if cached is not None:
            lines = [] if local or (host and ctx.gen.assistant_brief) else ctx.cache.lines(subject, version)
            out = Outcome(subject, RESTORED, output=cached, raw_path=ctx.cache.path(subject), lines=lines)
            return _settle(ctx, out, judge, fields, material=mat)

    if ctx.adopt:
        return Outcome(subject, ERROR, reasons=["no compatible roster reply to adopt"])
    out = Outcome(subject, WRITTEN, material=mat, lines=references(mat))
    if mat.empty:
        out.status, out.reasons = EMPTY, ["no material to generate from"]
        return out
    system, user = out.prompt = prompts_for(ctx, mat, host, params=limits)
    ctx.say(f"{subject}: calling ({mat.tokens:,} material tokens)")
    return Pending(out, system, user, ctx.gen.schema(host), host, fields, judge)


def call(ctx: Context, p: Pending) -> Reply | CallError:
    """One worker owns both passes. Neither touches the database or writes a draft."""
    client = ctx.client()
    instructions, schema = ctx.gen.draft(p.host, p.system, p.schema)
    p.out.prompt = instructions, p.user
    try:
        draft = client.call(instructions, p.user, schema)
    except CallError as exc:
        return exc
    review = ctx.gen.reviewer(p.host)
    if not review:
        return draft
    # Only the model-facing fields can enter review. Never forward raw API data,
    # reasoning, runtime fields or an unbounded response into the second request.
    spent = draft.usage + draft.wasted
    study = None if p.host else ctx.gen.study
    if study:
        # Compose independently. A model's hypothesis is not a source.
        mat = p.out.material
        sources = review_passages(mat, draft.output.get("anchors")) if mat else []
        members = mat.members if mat else ()
        contexts = mat.speech_contexts if mat else 0
        review += study.guidance(members=members, contexts=contexts)
        candidate = {"members": members, "contexts": contexts, "excerpts": sources}
    else:
        candidate = {k: draft.output.get(k) for k in p.schema["properties"]}
    text = json.dumps(candidate, ensure_ascii=False, separators=(",", ":"))
    if not study and len(text) > 8 * ctx.params.prompt_tokens + 512:
        return CallError("draft too long to review", usage=spent, attempts=draft.attempts)
    system, user = p.system + "\n\n" + review, p.user + "\n\n" + text
    if not study and (caps := ctx.gen.character_limits(p.host)):
        lengths = {k: [len(v) for v in gates.texts(candidate, k)] for k in caps}
        hint = "初稿各项实际字符数" if ctx.gen.language.startswith("zh") else "Draft character counts"
        system += f"\n{hint} {json.dumps(lengths)}"
    p.out.prompt = system, user
    try:
        final = client.call(system, user, p.schema)
    except CallError as exc:
        return CallError(str(exc), exc.raw, spent + exc.usage, draft.attempts + exc.attempts)
    return Reply(final.output, final.raw, spent + final.usage,
                 draft.attempts + final.attempts, final.wasted)


def conclude(ctx: Context, p: Pending, result: Reply | CallError) -> Outcome:
    out = p.out
    if isinstance(result, CallError):
        out.attempts = result.attempts
        out.status, out.reasons, out.usage = ERROR, [f"call: {result}"], result.usage
        return out
    out.output, out.attempts = result.output, result.attempts
    out.usage = result.usage + result.wasted
    assert out.material is not None
    return _settle(ctx, out, p.judge, p.fields, material=out.material, reply=result)


def _settle(ctx: Context, out: Outcome, judge: Callable[[dict], gates.Verdict],
            fields: tuple[str, ...], *, material: Material,
            reply: Reply | None = None) -> Outcome:
    assert out.output is not None
    local_material = material if ctx.gen.identity_fields and out.subject != HOST else None
    original, lines = out.output, out.lines
    out.output, out.lines = assemble(ctx.db, ctx.gen, out.subject, original, lines,
                                     local_material, ctx.params.capability_chars)
    if local_material is not None:
        out.example_units = tuple(example.unit for example in local_material.examples)
    out.verdict = judge(out.output)
    version = ctx.version_for(out.subject)
    if not out.verdict.passed:
        out.status, out.reasons = FAILED, out.verdict.reasons()
        return out
    if reply is not None:
        assert out.material is not None
        out.raw_path = ctx.cache.save(out.subject, version, reply.output, reply.raw,
                                      out.usage.as_dict(), stale.source_of(out.material), lines)
    relations = material.relations
    if out.status in (RESUMED, RESTORED) and not ctx.adopt:
        if (store.read(ctx.db, out.subject, fields) == (version, out.output)
                and store.read_lines(ctx.db, out.subject) == out.lines
                and store.read_relations(ctx.db, out.subject) == relations):
            out.status = RESUMED
            return out
        out.status = RESTORED
    # Like a new reply, commit the recoverable cache first. If SQLite is
    # interrupted, the normal restore path can finish without a paid call.
    if ctx.adopt and not ctx.cache.restamp(out.subject, ctx.adopt, version, out.lines):
        return Outcome(out.subject, ERROR, reasons=["cached reply changed during adoption"])
    store.write(ctx.db, out.subject, out.output, fields, version, out.lines, relations=relations)
    return out


def _pooled(ctx: Context, subjects: list[str], lex: gates.Lexicons, skip: dict[str, str],
            outcomes: dict[int, Outcome], finish: Callable[[Outcome], None]) -> None:
    """Prepare and settle on this thread; only the calls go to the pool, `jobs` at a time."""
    flying: dict[Future, tuple[int, Pending]] = {}

    def settle() -> None:
        ready, _ = wait(flying, return_when=FIRST_COMPLETED)
        for fut in ready:
            i, pending = flying.pop(fut)
            outcomes[i] = conclude(ctx, pending, fut.result())
            finish(outcomes[i])

    pool = ThreadPoolExecutor(max_workers=ctx.jobs, thread_name_prefix="persona")
    try:
        for i, subject in enumerate(subjects):
            step = prepare(ctx, subject, lex, skip)
            if isinstance(step, Outcome):
                outcomes[i] = step
                finish(step)
                continue
            ctx.client()  # made here: a missing key must fail the run, not a worker
            while len(flying) >= ctx.jobs:
                settle()
            flying[pool.submit(call, ctx, step)] = (i, step)
        while flying:
            settle()
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def run(ctx: Context, subjects: list[str], counter_name: str) -> Report:
    rep = Report(version=ctx.version, counter=counter_name, placeholder=ctx.placeholder,
                 host_version=ctx.host_version)
    lex = gates.Lexicons(ctx.gen, ctx.placeholder)
    skip = ineligible(ctx.db, ctx.params, ctx.gen, ctx.sep)
    done = 0

    def finish(out: Outcome) -> None:
        nonlocal done
        done += 1
        if not ctx.retain_inputs:
            # Full CLI runs need only the summary. Keep large evidence blocks in
            # memory only while their calls are in flight.
            out.material = out.prompt = None
        ctx.say(f"[{done}/{len(subjects)}] {out.subject}: {out.status}"
                + (f" — {out.reasons[0]}" if out.reasons else ""))

    # Outcomes by position, so completion order never shows in the report.
    outcomes: dict[int, Outcome] = {}
    try:
        if ctx.jobs <= 1:
            for i, subject in enumerate(subjects):
                outcomes[i] = one(ctx, subject, lex, skip)
                finish(outcomes[i])
        else:
            _pooled(ctx, subjects, lex, skip, outcomes, finish)
    finally:
        ctx.close()
    rep.outcomes = [outcomes[i] for i in range(len(subjects))]
    have = {r[0] for r in ctx.db.execute("SELECT DISTINCT subject FROM prompts WHERE slot='system'")}
    rep.missing = [p for p in roster(ctx.db) if p not in have]
    return rep
